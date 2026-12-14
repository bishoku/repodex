use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::config::{Config, GitAuthScheme};
use crate::error::{AppError, AppResult};

/// A single blob entry returned by `git ls-tree -r -z -l`.
#[derive(Debug, Clone)]
pub struct TreeEntry {
    pub path: String,
    pub blob_sha: String,
    pub size_bytes: Option<u64>,
}

// A timed-out HTTP request must not leave its Git child running.
fn git_command() -> Command {
    let mut cmd = Command::new("git");
    cmd.kill_on_drop(true);
    cmd
}

/// Returns the system `git --version` string.
pub async fn git_version() -> AppResult<String> {
    let output = git_command()
        .arg("--version")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .await
        .map_err(|e| AppError::Internal {
            message: format!("Failed to execute git binary: {e}"),
        })?;
    if !output.status.success() {
        return Err(AppError::Internal {
            message: "git --version returned non-zero status".to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Build a `git` command pre-configured with non-interactive environment and optional HTTP auth/CA.
pub(crate) fn build_network_git_cmd(config: &Config, remote_url: &str) -> Command {
    let mut cmd = git_command();
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GIT_ASKPASS", "echo");

    if let Some(ref cainfo) = config.git_ssl_cainfo {
        cmd.env("GIT_SSL_CAINFO", cainfo);
    }

    if config.git_headers.is_some() {
        cmd.env_remove("GIT_AUTH_TOKEN")
            .env_remove("GIT_USER_NAME")
            .env_remove("GIT_USER_EMAIL");
        cmd.args([
            "-c",
            "credential.helper=",
            "-c",
            "http.followRedirects=false",
            "-c",
            "http.extraHeader=",
        ]);
    }
    if config.is_http_remote(remote_url) {
        if let Some(ref token) = config.git_auth_token {
            let header_value = match config.git_auth_scheme {
                GitAuthScheme::Bearer => format!("Authorization: Bearer {token}"),
                GitAuthScheme::Basic => {
                    format!("Authorization: Basic {}", basic_credentials(token))
                }
            };
            // Bind per-request credentials to the configured repository URL,
            // even if an old cache contains an origin pointing elsewhere.
            let key = if config.git_headers.is_some() {
                format!("http.{remote_url}.extraHeader")
            } else {
                "http.extraHeader".into()
            };
            cmd.env("REPODEX_GIT_HEADER", header_value)
                .arg(format!("--config-env={key}=REPODEX_GIT_HEADER"));
        }
    }

    cmd
}

pub(crate) fn basic_credentials(token: &str) -> String {
    if token.contains(':') {
        BASE64.encode(token)
    } else {
        BASE64.encode(format!(":{token}"))
    }
}

/// Redact any accidental Authorization header values from git stderr before logging or returning.
fn sanitize_git_stderr(stderr: &str, config: &Config) -> String {
    if config.git_headers.is_some() {
        return "Upstream Git operation failed. Check request credentials and permissions.".into();
    }
    let mut sanitized = stderr.trim().to_string();
    if let Some(ref token) = config.git_auth_token {
        if !token.is_empty() {
            if config.git_auth_scheme == GitAuthScheme::Basic {
                sanitized = sanitized.replace(&basic_credentials(token), "<redacted>");
            }
            sanitized = sanitized.replace(token, "<redacted>");
        }
    }
    sanitized
}

/// Clone a bare repository using `--filter=blob:limit=<max_file_bytes>` and `--no-tags`.
pub async fn clone_bare(config: &Config, remote_url: &str, dest_dir: &Path) -> AppResult<()> {
    let _timer = crate::timing::Timer::start("git.clone_bare");
    let mut cmd = build_network_git_cmd(config, remote_url);
    cmd.arg("clone")
        .arg("--bare")
        .arg("--no-tags")
        .arg(format!("--filter=blob:limit={}", config.max_file_bytes))
        .arg("--")
        .arg(remote_url)
        .arg(dest_dir);

    let output = cmd.output().await.map_err(|e| AppError::UpstreamGitError {
        message: format!("Failed to spawn git clone: {e}"),
        suggestion: None,
    })?;

    if !output.status.success() {
        let stderr = sanitize_git_stderr(&String::from_utf8_lossy(&output.stderr), config);
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("repository not found")
            || lower.contains("does not appear to be a git repository")
            || lower.contains("could not read from remote repository")
            || lower.contains("not found")
            || lower.contains("does not exist")
        {
            return Err(AppError::RepoNotFound {
                message: format!("Upstream repository could not be found or accessed: {stderr}"),
                suggestion: Some(
                    "Verify project_key, repo_slug, GIT_BASE_URL, GIT_URL_TEMPLATE, and GIT_AUTH_TOKEN."
                        .to_string(),
                ),
            });
        }
        return Err(AppError::UpstreamGitError {
            message: format!("git clone failed: {stderr}"),
            suggestion: None,
        });
    }

    Ok(())
}

/// Fetch a specific refspec from `origin` into the bare repository.
pub async fn fetch_refspec(
    config: &Config,
    repo_dir: &Path,
    remote_url: &str,
    refspec: &str,
) -> AppResult<()> {
    let _timer = crate::timing::Timer::start("git.fetch_refspec");
    let mut cmd = build_network_git_cmd(config, remote_url);
    cmd.arg("--git-dir")
        .arg(repo_dir)
        .arg("fetch")
        .arg("--no-tags")
        .arg(format!("--filter=blob:limit={}", config.max_file_bytes))
        .arg("origin")
        .arg(refspec);

    let output = cmd.output().await.map_err(|e| AppError::UpstreamGitError {
        message: format!("Failed to spawn git fetch: {e}"),
        suggestion: None,
    })?;

    if !output.status.success() {
        let stderr = sanitize_git_stderr(&String::from_utf8_lossy(&output.stderr), config);
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("couldn't find remote ref")
            || lower.contains("not our ref")
            || lower.contains("no such ref")
        {
            return Err(AppError::RefNotFound {
                message: format!("Git ref could not be fetched from upstream: {stderr}"),
                suggestion: Some(
                    "Verify that the branch, tag, commit SHA, or PR ref exists in the upstream repository."
                        .to_string(),
                ),
            });
        }
        return Err(AppError::UpstreamGitError {
            message: format!("git fetch failed: {stderr}"),
            suggestion: None,
        });
    }

    Ok(())
}

/// Check whether a commit object already exists locally in the bare repository.
pub async fn commit_exists_locally(repo_dir: &Path, sha: &str) -> bool {
    let target = format!("{sha}^{{commit}}");
    git_command()
        .arg("--git-dir")
        .arg(repo_dir)
        .arg("cat-file")
        .arg("-e")
        .arg(target)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Resolve a Git revision to a 40-character commit SHA if it exists locally.
pub async fn rev_parse_commit(repo_dir: &Path, rev: &str) -> Option<String> {
    let target = format!("{rev}^{{commit}}");
    let output = git_command()
        .arg("--git-dir")
        .arg(repo_dir)
        .arg("rev-parse")
        .arg("--verify")
        .arg("--quiet")
        .arg(target)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if is_full_sha(&sha) {
        Some(sha)
    } else {
        None
    }
}

/// Returns true if `s` is a 40-character hexadecimal commit SHA.
pub fn is_full_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// List all blob entries in a commit tree, optionally scoped to `path_prefix`.
pub async fn list_tree_blobs(
    repo_dir: &Path,
    commit_sha: &str,
    path_prefix: Option<&str>,
) -> AppResult<Vec<TreeEntry>> {
    let prefix = path_prefix
        .map(|p| p.trim().trim_matches('/'))
        .filter(|p| !p.is_empty());
    list_tree_paths(repo_dir, commit_sha, prefix.as_slice()).await
}

/// An empty path list requests the full tree.
pub(crate) async fn list_tree_paths(
    repo_dir: &Path,
    commit_sha: &str,
    paths: &[&str],
) -> AppResult<Vec<TreeEntry>> {
    let _timer = crate::timing::Timer::start("git.list_tree_paths");
    let mut cmd = git_command();
    cmd.arg("--git-dir")
        .arg(repo_dir)
        .arg("ls-tree")
        .arg("-r")
        .arg("-z")
        .arg("-l")
        .arg(commit_sha);

    if !paths.is_empty() {
        cmd.env("GIT_LITERAL_PATHSPECS", "1").arg("--").args(paths);
    }

    cmd.env("GIT_TERMINAL_PROMPT", "0");

    let output = cmd.output().await.map_err(|e| AppError::Internal {
        message: format!("Failed to execute git ls-tree: {e}"),
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Internal {
            message: format!("git ls-tree failed: {}", stderr.trim()),
        });
    }

    let mut entries = Vec::new();
    for record in output.stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab_pos) = record.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = std::str::from_utf8(&record[..tab_pos]).unwrap_or("");
        let path = String::from_utf8_lossy(&record[tab_pos + 1..]).to_string();

        // Format: "<mode> <type> <object> <size>"
        let mut parts = meta.split_whitespace();
        let _mode = parts.next();
        let obj_type = parts.next().unwrap_or("");
        if obj_type != "blob" {
            continue;
        }
        let blob_sha = match parts.next() {
            Some(sha) => sha.to_string(),
            None => continue,
        };
        let size_bytes = parts.next().and_then(|s| s.parse::<u64>().ok());
        entries.push(TreeEntry {
            path,
            blob_sha,
            size_bytes,
        });
    }

    Ok(entries)
}

/// Look up a single file's blob metadata `(blob_sha, size_bytes)` at `commit_sha`.
pub async fn get_file_blob_meta(
    repo_dir: &Path,
    commit_sha: &str,
    path: &str,
) -> AppResult<Option<TreeEntry>> {
    let entries = list_tree_blobs(repo_dir, commit_sha, Some(path)).await?;
    Ok(entries.into_iter().find(|e| e.path == path))
}

/// Read a single blob's raw bytes by `blob_sha`.
pub async fn read_blob_bytes(
    config: &Config,
    repo_dir: &Path,
    remote_url: &str,
    blob_sha: &str,
) -> AppResult<Vec<u8>> {
    let mut cmd = build_network_git_cmd(config, remote_url);
    cmd.arg("--git-dir")
        .arg(repo_dir)
        .arg("cat-file")
        .arg("blob")
        .arg(blob_sha);

    let output = cmd.output().await.map_err(|e| AppError::Internal {
        message: format!("Failed to execute git cat-file: {e}"),
    })?;

    if !output.status.success() {
        let stderr = sanitize_git_stderr(&String::from_utf8_lossy(&output.stderr), config);
        return Err(AppError::Internal {
            message: format!("git cat-file blob failed for {blob_sha}: {stderr}"),
        });
    }

    Ok(output.stdout)
}

/// Batch-read multiple blobs in a single `git cat-file --batch` subprocess.
/// Skips missing or oversized blobs gracefully.
pub async fn read_blobs_batch(
    config: &Config,
    repo_dir: &Path,
    remote_url: &str,
    blob_shas: &[String],
    max_file_bytes: usize,
) -> AppResult<HashMap<String, Vec<u8>>> {
    let _timer = crate::timing::Timer::start("git.read_blobs_batch");
    if blob_shas.is_empty() {
        return Ok(HashMap::new());
    }

    let mut cmd = build_network_git_cmd(config, remote_url);
    cmd.arg("--git-dir")
        .arg(repo_dir)
        .arg("cat-file")
        .arg("--batch")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().map_err(|e| AppError::Internal {
        message: format!("Failed to spawn git cat-file --batch: {e}"),
    })?;

    let mut stdin = child.stdin.take().ok_or_else(|| AppError::Internal {
        message: "Failed to open stdin for git cat-file --batch".to_string(),
    })?;
    let stdout = child.stdout.take().ok_or_else(|| AppError::Internal {
        message: "Failed to open stdout for git cat-file --batch".to_string(),
    })?;

    // Drive both pipes concurrently. Dropping the writer on a read error
    // closes stdin, and kill_on_drop covers cancellation of the request.
    let write = async move {
        for sha in blob_shas {
            stdin.write_all(sha.as_bytes()).await?;
            stdin.write_all(b"\n").await?;
        }
        stdin.shutdown().await
    };
    let read = read_batch_output(BufReader::new(stdout), blob_shas, max_file_bytes);
    let (_, results) = tokio::try_join!(write, read).map_err(|e| AppError::Internal {
        message: format!("git cat-file --batch failed: {e}"),
    })?;
    let status = child.wait().await.map_err(|e| AppError::Internal {
        message: format!("Failed waiting for git cat-file: {e}"),
    })?;
    if !status.success() {
        return Err(AppError::Internal {
            message: format!("git cat-file --batch exited with {status}"),
        });
    }
    Ok(results)
}

async fn read_batch_output(
    mut reader: impl tokio::io::AsyncBufRead + Unpin,
    shas: &[String],
    max_bytes: usize,
) -> std::io::Result<HashMap<String, Vec<u8>>> {
    use std::io::{Error, ErrorKind};
    let mut results = HashMap::with_capacity(shas.len());
    let mut header = String::new();
    for sha in shas {
        let invalid = || {
            Error::new(
                ErrorKind::InvalidData,
                format!("Invalid or missing blob for {sha}"),
            )
        };
        header.clear();
        reader.read_line(&mut header).await?;
        let mut fields = header.split_whitespace();
        if fields.next() != Some(sha.as_str()) || fields.next() != Some("blob") {
            return Err(invalid());
        }
        let size: usize = fields
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(invalid)?;
        if fields.next().is_some() {
            return Err(invalid());
        }
        if size > max_bytes {
            let mut limited = (&mut reader).take(size as u64);
            if tokio::io::copy(&mut limited, &mut tokio::io::sink()).await? != size as u64 {
                return Err(invalid());
            }
        } else {
            let mut buf = vec![0; size];
            reader.read_exact(&mut buf).await?;
            if !is_likely_binary(&buf) {
                results.insert(sha.clone(), buf);
            }
        }
        if reader.read_u8().await? != b'\n' {
            return Err(invalid());
        }
    }
    Ok(results)
}

/// Heuristic binary file detection (checks for NUL bytes in the first 8 KiB).
pub fn is_likely_binary(bytes: &[u8]) -> bool {
    let check_len = bytes.len().min(8192);
    bytes[..check_len].contains(&0)
}

/// Recursively calculate the total disk usage (in bytes) of a directory.
pub fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(read_dir) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in read_dir.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            total = total.saturating_add(dir_size_bytes(&entry.path()));
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Fast pre-filter using `git grep` directly over the bare Git object store.
/// Return `None` when the query requires a Rust regex scan.
pub async fn grep_matching_files(
    repo_dir: &Path,
    commit_sha: &str,
    query: &str,
    is_regex: bool,
) -> AppResult<Option<std::collections::HashSet<String>>> {
    let _timer = crate::timing::Timer::start("git.grep_matching_files");
    // Git ERE and Rust regex differ even for valid patterns. Only prefilter
    // literal searches (including regexes containing no metacharacters).
    if query.contains(['\n', '\0']) || (is_regex && regex::escape(query) != query) {
        return Ok(None);
    }

    let mut cmd = git_command();
    cmd.arg("--git-dir")
        .arg(repo_dir)
        .arg("grep")
        .arg("-l")
        .arg("-I")
        .arg("-z");

    cmd.arg("--fixed-strings");
    cmd.arg("-e")
        .arg(query)
        .arg(commit_sha)
        .env("GIT_TERMINAL_PROMPT", "0");

    let output = cmd.output().await.map_err(|e| AppError::Internal {
        message: format!("Failed to execute git grep: {e}"),
    })?;

    match output.status.code() {
        Some(0) => {
            let prefix = format!("{commit_sha}:");
            let mut paths = std::collections::HashSet::new();
            for record in output.stdout.split(|&b| b == 0) {
                if record.is_empty() {
                    continue;
                }
                let s = String::from_utf8_lossy(record);
                let rel = s.strip_prefix(&prefix).unwrap_or(&s);
                if !rel.is_empty() {
                    paths.insert(rel.to_string());
                }
            }
            Ok(Some(paths))
        }
        // Exit code 1 means zero matches found.
        Some(1) => Ok(Some(std::collections::HashSet::new())),
        _ => {
            if is_regex {
                Ok(None)
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                Err(AppError::Internal {
                    message: format!("git grep failed: {}", stderr.trim()),
                })
            }
        }
    }
}

/// Raw parsed hunk from `git diff`.
#[derive(Debug, Clone)]
pub struct RawDiffHunk {
    pub old_start: usize,
    pub old_lines: usize,
    pub new_start: usize,
    pub new_lines: usize,
    pub header: String,
    pub patch: String,
    pub removed: Vec<(usize, usize)>,
    pub added: Vec<(usize, usize)>,
}

/// Raw parsed file diff from `git diff`.
#[derive(Debug, Clone)]
pub struct RawDiffFile {
    pub path: String,
    pub old_path: Option<String>,
    pub status: crate::models::DiffFileStatus,
    pub additions: usize,
    pub deletions: usize,
    pub hunks: Vec<RawDiffHunk>,
}

/// Run `git diff --no-color --find-renames --unified=<context_lines>` between two commits
/// and parse the unified diff into structured file/hunk entries.
pub async fn diff_commits(
    repo_dir: &Path,
    base_commit: &str,
    head_commit: &str,
    context_lines: usize,
    include_patch: bool,
) -> AppResult<Vec<RawDiffFile>> {
    let _timer = crate::timing::Timer::start("git.diff_commits");
    let output = git_command()
        .arg("--git-dir")
        .arg(repo_dir)
        .arg("diff")
        .arg("--no-color")
        .arg("--find-renames")
        .args(["--raw", "-z", "--patch", "--no-ext-diff"])
        .arg(format!("--unified={context_lines}"))
        .arg(base_commit)
        .arg(head_commit)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .await
        .map_err(|e| AppError::Internal {
            message: format!("Failed to execute git diff: {e}"),
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Internal {
            message: format!("git diff failed: {}", stderr.trim()),
        });
    }

    let text = String::from_utf8_lossy(&output.stdout);
    parse_unified_diff(&text, include_patch)
}

fn parse_unified_diff(output: &str, include_patch: bool) -> AppResult<Vec<RawDiffFile>> {
    use crate::models::DiffFileStatus;

    if output.is_empty() {
        return Ok(Vec::new());
    }
    // --raw -z --patch emits unquoted paths, followed by an empty record
    // and the patch in the same order. Header text is ambiguous even for
    // ordinary names containing " b/".
    let malformed = || AppError::Internal {
        message: "Unexpected git diff metadata or patch count.".into(),
    };
    let (metadata, diff_text) = output.split_once("\0\0").ok_or_else(malformed)?;
    let mut fields = metadata.split('\0');
    let mut files = Vec::new();
    while let Some(header) = fields.next() {
        let status = header
            .split_whitespace()
            .next_back()
            .and_then(|s| s.chars().next())
            .ok_or_else(malformed)?;
        let first = fields.next().ok_or_else(malformed)?;
        let mut push = |path: &str, old_path: Option<&str>, status| {
            files.push(RawDiffFile {
                path: path.to_owned(),
                old_path: old_path.map(str::to_owned),
                status,
                additions: 0,
                deletions: 0,
                hunks: Vec::new(),
            })
        };
        match status {
            'A' => push(first, None, DiffFileStatus::Added),
            'D' => push(first, None, DiffFileStatus::Deleted),
            'M' => push(first, None, DiffFileStatus::Modified),
            'R' => push(
                fields.next().ok_or_else(malformed)?,
                Some(first),
                DiffFileStatus::Renamed,
            ),
            // Git represents a type change as two patches.
            'T' => {
                push(first, None, DiffFileStatus::Deleted);
                push(first, None, DiffFileStatus::Added);
            }
            _ => return Err(malformed()),
        }
    }
    let mut remaining = files.iter_mut();
    let mut current_file = None;
    fn record(ranges: &mut Vec<(usize, usize)>, line: usize) {
        if let Some((_, end)) = ranges.last_mut() {
            if *end + 1 == line {
                *end = line;
                return;
            }
        }
        ranges.push((line, line));
    }
    let (mut old, mut new) = (0, 0);
    for line in diff_text.lines() {
        if line.starts_with("diff --git ") {
            current_file = Some(remaining.next().ok_or_else(malformed)?);
            continue;
        }
        let file = current_file.as_deref_mut().ok_or_else(malformed)?;
        if line.starts_with("@@ ") {
            if let Some((old_start, old_lines, new_start, new_lines)) = parse_hunk_header(line) {
                (old, new) = (old_start, new_start);
                file.hunks.push(RawDiffHunk {
                    removed: Vec::new(),
                    added: Vec::new(),
                    old_start,
                    old_lines,
                    new_start,
                    new_lines,
                    header: line.to_string(),
                    patch: if include_patch {
                        line.to_string()
                    } else {
                        String::new()
                    },
                });
            }
            continue;
        }

        if let Some(hunk) = file.hunks.last_mut() {
            match line.as_bytes().first() {
                Some(b'+') => {
                    file.additions += 1;
                    record(&mut hunk.added, new);
                    new += 1;
                }
                Some(b'-') => {
                    file.deletions += 1;
                    record(&mut hunk.removed, old);
                    old += 1;
                }
                Some(b' ') => {
                    old += 1;
                    new += 1;
                }
                _ => {} // No newline at end of file
            }
            if include_patch {
                hunk.patch.push('\n');
                hunk.patch.push_str(line);
            }
        }
    }

    if remaining.next().is_some() {
        return Err(malformed());
    }
    Ok(files)
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize, usize, usize)> {
    // Format: "@@ -old_start[,old_lines] +new_start[,new_lines] @@ ..."
    let inner = line.strip_prefix("@@ ")?;
    let end_idx = inner.find(" @@")?;
    let range_spec = &inner[..end_idx];
    let mut parts = range_spec.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;

    let (old_start, old_lines) = parse_range_pair(old_part)?;
    let (new_start, new_lines) = parse_range_pair(new_part)?;
    Some((old_start, old_lines, new_start, new_lines))
}

fn parse_range_pair(s: &str) -> Option<(usize, usize)> {
    if let Some((a, b)) = s.split_once(',') {
        Some((a.parse().ok()?, b.parse().ok()?))
    } else {
        Some((s.parse().ok()?, 1))
    }
}

/// Compute `git merge-base <base> <head>` for accurate 3-dot PR diffs.
pub async fn merge_base(
    repo_dir: &Path,
    base_commit: &str,
    head_commit: &str,
) -> AppResult<String> {
    let output = git_command()
        .arg("--git-dir")
        .arg(repo_dir)
        .arg("merge-base")
        .arg(base_commit)
        .arg(head_commit)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .await
        .map_err(|e| AppError::Internal {
            message: format!("Failed to run git merge-base: {e}"),
        })?;
    if output.status.code() == Some(1) {
        return Err(AppError::invalid_input(
            "The PR source and target have no common ancestor. Verify both refs.",
        ));
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() || !is_full_sha(&sha) {
        return Err(AppError::Internal {
            message: format!("Cannot determine the PR merge base ({})", output.status),
        });
    }
    Ok(sha)
}

/// Resolve the first parent commit (`<sha>^`) for single-commit diffs.
pub async fn first_parent_commit(repo_dir: &Path, commit_sha: &str) -> Option<String> {
    rev_parse_commit(repo_dir, &format!("{commit_sha}^")).await
}

/// Inspect commit history for a commit, optional base range (`base..head`), optional file path, or exact line range (`git log -L`).
pub async fn log_commits(
    repo_dir: &Path,
    base_commit: Option<&str>,
    commit_sha: &str,
    path: Option<&str>,
    line_range: Option<(usize, usize)>,
    limit: usize,
) -> AppResult<Vec<crate::models::CommitHistoryEntry>> {
    let _timer = crate::timing::Timer::start("git.log_commits");
    let rev_spec = match base_commit {
        Some(base) => format!("{base}..{commit_sha}"),
        None => commit_sha.to_string(),
    };

    let mut cmd = git_command();
    cmd.arg("--git-dir")
        .arg(repo_dir)
        .arg("log")
        .arg(format!("-n{limit}"))
        .arg("--format=%x1e%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%s%x1f%b%x1e");

    if let (Some(p), Some((start, end))) = (path, line_range) {
        cmd.arg("--no-patch")
            .arg("-L")
            .arg(format!("{start},{end}:{p}"))
            .arg(&rev_spec);
    } else if let Some(p) = path {
        cmd.arg("--follow").arg(&rev_spec).arg("--").arg(p);
    } else {
        cmd.arg(&rev_spec);
    }

    cmd.env("GIT_TERMINAL_PROMPT", "0");

    let output = cmd.output().await.map_err(|e| AppError::Internal {
        message: format!("Failed to execute git log: {e}"),
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Internal {
            message: format!("git log failed: {}", stderr.trim()),
        });
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut commits = Vec::new();
    for record in text.split('\x1e') {
        let trimmed = record.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields: Vec<&str> = trimmed.split('\x1f').collect();
        if fields.len() < 6 {
            continue;
        }
        let body = fields
            .get(6)
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty());
        commits.push(crate::models::CommitHistoryEntry {
            commit_sha: fields[0].to_string(),
            short_sha: fields[1].to_string(),
            author_name: fields[2].to_string(),
            author_email: fields[3].to_string(),
            authored_at: fields[4].to_string(),
            subject: fields[5].to_string(),
            body,
        });
    }

    Ok(commits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn batch_invalid_or_partial_responses_fail_the_whole_read() {
        let shas = ["a".to_string(), "b".to_string()];
        for tail in [
            "",
            "b missing\n",
            "c blob 1\nx\n",
            "b tree 1\nx\n",
            "b blob x\n",
            "b blob 2\nx",
            "b blob 1\nx!",
            "b blob 9\nx",
        ] {
            let input = format!("a blob 1\ny\n{tail}");
            assert!(
                read_batch_output(input.as_bytes(), &shas, 5).await.is_err(),
                "{tail:?}"
            );
        }
        let input = "a blob 4\nabcd\nb blob 1\nx\n";
        let blobs = read_batch_output(input.as_bytes(), &shas, 2).await.unwrap();
        assert_eq!(blobs.len(), 1);
        assert_eq!(blobs["b"], b"x");
    }

    #[test]
    fn compact_hunks_skip_patch_storage() {
        let diff = ":100644 100644 abc def M\0a\0\0diff --git a/a b/a\n@@ -1 +1 @@\n-a\n+b\n";
        let compact = parse_unified_diff(diff, false).unwrap();
        let full = parse_unified_diff(diff, true).unwrap();
        let h = &compact[0].hunks[0];
        assert_eq!(h.patch.capacity(), 0);
        assert_eq!(h.added, full[0].hunks[0].added);
        assert_eq!(h.removed, full[0].hunks[0].removed);
        assert!(full[0].hunks[0].patch.contains("+b"));
    }

    #[test]
    fn hunk_lines_with_header_like_prefixes_are_changes() {
        let files = parse_unified_diff(
            ":100644 100644 abc def M\0a\0\0diff --git a/a b/a\n@@ -1,3 +1,3 @@\n context\n---i;\n+++i;\n end\n", true,
        ).unwrap();
        let h = &files[0].hunks[0];
        assert_eq!(h.added, [(2, 2)]);
        assert_eq!(h.removed, [(2, 2)]);
    }
}

#[tokio::test]
async fn http_auth_keeps_secrets_out_of_arguments_and_errors() {
    let cfg = Config {
        git_auth_token: Some("user:test-secret".into()),
        git_auth_scheme: GitAuthScheme::Basic,
        ..Default::default()
    };
    let mut cmd = build_network_git_cmd(&cfg, "https://example.invalid");
    let encoded = basic_credentials("user:test-secret");
    let args: Vec<_> = cmd
        .as_std()
        .get_args()
        .map(|s| s.to_string_lossy())
        .collect();
    assert!(args.iter().any(|s| s.contains("--config-env=")));
    assert!(!args
        .iter()
        .any(|s| s.contains("test-secret") || s.contains(&encoded)));
    let out = cmd
        .args(["config", "--get", "http.extraHeader"])
        .output()
        .await
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim(),
        format!("Authorization: Basic {encoded}")
    );
    assert_eq!(
        sanitize_git_stderr(&format!("user:test-secret {encoded}"), &cfg),
        "<redacted> <redacted>"
    );
}
