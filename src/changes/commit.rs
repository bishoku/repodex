use super::*;
use crate::{
    git::{manager::ResolvedRepo, ops, RepoKey},
    models::RepoTarget,
    AppState,
};
use std::{collections::BTreeMap, path::Path, process::Stdio};
use tokio::{io::AsyncWriteExt, process::Command};

fn git_error(_: std::io::Error) -> AppError {
    AppError::Internal {
        message: "Could not run isolated Git operation.".into(),
    }
}

fn remote_error() -> AppError {
    AppError::UpstreamGitError {
        message: "Could not verify the remote branch.".into(),
        suggestion: Some("Check remote availability and permissions.".into()),
    }
}

async fn remote_head(cfg: &Config, url: &str, branch: &str) -> AppResult<Option<String>> {
    let name = format!("refs/heads/{branch}");
    let out = ops::build_network_git_cmd(cfg, url)
        .args(["ls-remote", "--refs", "--heads", "--", url, &name])
        .output()
        .await
        .map_err(git_error)?;
    if !out.status.success() {
        return Err(remote_error());
    }
    if out.stdout.is_empty() {
        return Ok(None);
    }
    let stdout = std::str::from_utf8(&out.stdout).map_err(|_| remote_error())?;
    let (sha, reference) = stdout
        .trim_end()
        .split_once('\t')
        .ok_or_else(remote_error)?;
    if reference != name || !ops::is_full_sha(sha) {
        return Err(remote_error());
    }
    Ok(Some(sha.into()))
}

pub(crate) async fn verify_source(
    cfg: &Config,
    url: &str,
    branch: &str,
    expected: &str,
) -> AppResult<()> {
    match remote_head(cfg, url, branch).await? {
        Some(actual) if actual.eq_ignore_ascii_case(expected) => Ok(()),
        Some(_) => Err(failure(
            "BASE_COMMIT_CHANGED",
            StatusCode::CONFLICT,
            "The branch has advanced.",
        )),
        None => Err(failure(
            "BRANCH_NOT_FOUND",
            StatusCode::NOT_FOUND,
            "Branch not found.",
        )),
    }
}

struct Workspace<'a> {
    cfg: &'a Config,
    repo: &'a ResolvedRepo,
    index: &'a Path,
}

impl Workspace<'_> {
    fn git(&self) -> Command {
        let mut cmd = ops::build_network_git_cmd(self.cfg, &self.repo.remote_url);
        cmd.arg("--git-dir")
            .arg(&self.repo.repo_path)
            .env("GIT_INDEX_FILE", self.index)
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("GIT_AUTHOR_NAME", "Repodex Agent")
            .env("GIT_AUTHOR_EMAIL", "repodex@localhost")
            .env("GIT_COMMITTER_NAME", "Repodex Agent")
            .env("GIT_COMMITTER_EMAIL", "repodex@localhost");
        cmd
    }

    async fn run(&self, args: &[&str], input: Option<&str>) -> AppResult<String> {
        let mut child = self
            .git()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(git_error)?;
        if let Some(data) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(data.as_bytes())
                .await
                .map_err(git_error)?;
        }
        let out = child.wait_with_output().await.map_err(git_error)?;
        if !out.status.success() {
            return Err(AppError::invalid_input(format!(
                "Git {} failed. Check file and directory conflicts.",
                args[0]
            )));
        }
        String::from_utf8(out.stdout)
            .map_err(|_| AppError::invalid_input("Non UTF-8 Git metadata."))
    }

    async fn original(&self, path: &str) -> AppResult<(&'static str, Option<String>)> {
        let meta = self
            .run(
                &[
                    "ls-tree",
                    "-l",
                    "-z",
                    &self.repo.resolved_commit,
                    "--",
                    path,
                ],
                None,
            )
            .await?;
        if meta.is_empty() {
            return Ok(("100644", None));
        }
        let (header, file) = meta.split_once('\t').ok_or_else(remote_error)?;
        if file.strip_suffix('\0') != Some(path) {
            return Err(AppError::invalid_input("Expected an exact file path."));
        }
        let mut fields = header.split_whitespace();
        let mode = match fields.next() {
            Some("100644") => "100644",
            Some("100755") => "100755",
            _ => return Err(AppError::invalid_input("Only regular files may be edited.")),
        };
        let sha = fields.nth(1).ok_or_else(remote_error)?;
        let size = fields
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(remote_error)?;
        if size > self.cfg.max_file_bytes {
            return Err(AppError::FileTooLarge {
                message: "File exceeds MAX_FILE_BYTES.".into(),
                suggestion: None,
            });
        }
        let bytes =
            ops::read_blob_bytes(self.cfg, &self.repo.repo_path, &self.repo.remote_url, sha)
                .await?;
        Ok((
            mode,
            Some(
                String::from_utf8(bytes)
                    .map_err(|_| AppError::invalid_input("Expected UTF-8 text."))?,
            ),
        ))
    }

    async fn publish(&self, req: &CommitChangesRequest, sha: &str) -> AppResult<()> {
        let destination = format!("refs/heads/{}", req.branch_name);
        let expected = if req.mode == CommitMode::AppendCommit {
            &self.repo.resolved_commit[..]
        } else {
            ""
        };
        // Exact compare-and-swap. The only possible update is a new ref or
        // a direct child of the expected tip. Never retry without the lease.
        let out = self
            .git()
            .args([
                "push",
                "--porcelain",
                "--no-follow-tags",
                &format!("--force-with-lease={destination}:{expected}"),
                "--",
                &self.repo.remote_url,
                &format!("{sha}:{destination}"),
            ])
            .output()
            .await
            .map_err(git_error)?;
        if !out.status.success() {
            return Err(failure(
                "PUSH_REJECTED",
                StatusCode::CONFLICT,
                "Remote rejected the update or the push outcome is unknown.",
            ));
        }
        verify_source(self.cfg, &self.repo.remote_url, &req.branch_name, sha).await
    }
}

pub(crate) async fn commit(
    state: &AppState,
    req: CommitChangesRequest,
) -> AppResult<CommitChangesResponse> {
    let cfg = &state.config;
    authorize(
        cfg,
        &req.project_key,
        &req.repo_slug,
        &req.branch_name,
        &req.base_commit,
    )?;
    let base = match (req.mode, req.base_branch.as_deref()) {
        (CommitMode::CreateBranch, Some(name)) => {
            branch(name)?;
            name
        }
        (CommitMode::AppendCommit, None) => &req.branch_name,
        _ => {
            return Err(AppError::invalid_input(
                "Supply base_branch only for create_branch.",
            ))
        }
    };
    if req.commit_message.trim().is_empty()
        || req.commit_message.contains('\0')
        || req.commit_message.chars().count() > 500
        || req.changes.is_empty()
        || req.changes.len() > 50
        || serde_json::to_vec(&req.changes).unwrap().len() > 512 * 1024
    {
        return Err(AppError::invalid_input(
            "Supply a commit message (1–500 characters) and 1–50 edits up to 512 KiB.",
        ));
    }
    let mut groups: BTreeMap<String, Vec<&FileChange>> = BTreeMap::new();
    for change in &req.changes {
        edit::validate(change)?;
        groups.entry(change.path.clone()).or_default().push(change);
    }
    if groups.len() > 20 {
        return Err(AppError::invalid_input("At most 20 files per commit."));
    }
    let url = cfg.build_remote_url(&req.project_key, &req.repo_slug);
    verify_source(cfg, &url, base, &req.base_commit).await?;
    if req.mode == CommitMode::CreateBranch
        && remote_head(cfg, &url, &req.branch_name).await?.is_some()
    {
        return Err(failure(
            "BRANCH_ALREADY_EXISTS",
            StatusCode::CONFLICT,
            "Branch already exists.",
        ));
    }
    let repo = state
        .repo_manager
        .resolve_target(
            &RepoTarget {
                project_key: req.project_key.clone(),
                repo_slug: req.repo_slug.clone(),
                git_ref: Some(req.base_commit.to_ascii_lowercase()),
            },
            Some(&format!("refs/heads/{base}")),
        )
        .await?;
    let tmp = tempfile::tempdir().map_err(git_error)?;
    let ws = Workspace {
        cfg,
        repo: &repo,
        index: &tmp.path().join("index"),
    };
    let mut files = Vec::new();
    for (path, edits) in groups {
        let (mode, source) = ws.original(&path).await?;
        files.push((
            path,
            mode,
            source,
            edits.into_iter().cloned().collect::<Vec<_>>(),
        ));
    }
    let max = cfg.max_file_bytes;
    let prepared = tokio::task::spawn_blocking(move || {
        files
            .into_iter()
            .map(|(path, mode, source, edits)| {
                let (text, checked) = edit::apply(
                    &path,
                    source.as_deref(),
                    &edits.iter().collect::<Vec<_>>(),
                    max,
                )?;
                Ok((path, mode, text, checked))
            })
            .collect::<AppResult<Vec<_>>>()
    })
    .await
    .map_err(|_| AppError::Internal {
        message: "Change validation failed.".into(),
    })??;
    ws.run(&["read-tree", &repo.resolved_commit], None).await?;
    let files_changed = prepared.len();
    let mut syntax_checked = Vec::new();
    for (path, mode, text, checked) in prepared {
        let sha = ws
            .run(&["hash-object", "-w", "--stdin"], Some(&text))
            .await?;
        ws.run(
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                mode,
                sha.trim(),
                &path,
            ],
            None,
        )
        .await?;
        if checked {
            syntax_checked.push(path);
        }
    }
    let tree = ws.run(&["write-tree"], None).await?;
    let commit_sha = ws
        .run(
            &["commit-tree", tree.trim(), "-p", &repo.resolved_commit],
            Some(&req.commit_message),
        )
        .await?
        .trim()
        .to_owned();
    if !ops::is_full_sha(&commit_sha) {
        return Err(remote_error());
    }
    if req.mode == CommitMode::CreateBranch {
        verify_source(cfg, &url, base, &req.base_commit).await?;
    }
    ws.publish(&req, &commit_sha).await?;
    state
        .repo_manager
        .after_push(
            &RepoKey::new(&req.project_key, &req.repo_slug),
            &req.branch_name,
        )
        .await;
    tracing::info!(%commit_sha,files_changed,"Published contribution");
    Ok(CommitChangesResponse {
        branch_name: req.branch_name,
        base_commit: repo.resolved_commit,
        commit_sha,
        pushed: true,
        files_changed,
        syntax_checked,
    })
}
