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

/// Returns the system `git --version` string.
pub async fn git_version() -> AppResult<String> {
    let output = Command::new("git")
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
fn build_network_git_cmd(config: &Config, remote_url: &str) -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GIT_ASKPASS", "echo");

    if let Some(ref cainfo) = config.git_ssl_cainfo {
        cmd.env("GIT_SSL_CAINFO", cainfo);
    }

    if config.is_http_remote(remote_url) {
        if let Some(ref token) = config.git_auth_token {
            let header_value = match config.git_auth_scheme {
                GitAuthScheme::Bearer => format!("Authorization: Bearer {token}"),
                GitAuthScheme::Basic => {
                    let encoded = if token.contains(':') {
                        BASE64.encode(token.as_bytes())
                    } else {
                        BASE64.encode(format!(":{token}").as_bytes())
                    };
                    format!("Authorization: Basic {encoded}")
                }
            };
            cmd.arg("-c")
                .arg(format!("http.extraHeader={header_value}"));
        }
    }

    cmd
}

/// Redact any accidental Authorization header values from git stderr before logging or returning.
fn sanitize_git_stderr(stderr: &str, config: &Config) -> String {
    let mut sanitized = stderr.trim().to_string();
    if let Some(ref token) = config.git_auth_token {
        if !token.is_empty() {
            sanitized = sanitized.replace(token, "<redacted>");
        }
    }
    sanitized
}

/// Clone a bare repository using `--filter=blob:limit=<max_file_bytes>` and `--no-tags`.
pub async fn clone_bare(config: &Config, remote_url: &str, dest_dir: &Path) -> AppResult<()> {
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
    Command::new("git")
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
    let output = Command::new("git")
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

/// Update a local ref in the bare repository to point to `sha`.
pub async fn update_ref(repo_dir: &Path, ref_name: &str, sha: &str) -> AppResult<()> {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(repo_dir)
        .arg("update-ref")
        .arg(ref_name)
        .arg(sha)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .await
        .map_err(|e| AppError::Internal {
            message: format!("Failed to update ref {ref_name}: {e}"),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Internal {
            message: format!("git update-ref failed: {}", stderr.trim()),
        });
    }
    Ok(())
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
    let mut cmd = Command::new("git");
    cmd.arg("--git-dir")
        .arg(repo_dir)
        .arg("ls-tree")
        .arg("-r")
        .arg("-z")
        .arg("-l")
        .arg(commit_sha);

    if let Some(prefix) = path_prefix {
        let cleaned = prefix.trim().trim_matches('/');
        if !cleaned.is_empty() {
            cmd.arg("--").arg(cleaned);
        }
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

    let shas_owned: Vec<String> = blob_shas.to_vec();
    let writer = tokio::spawn(async move {
        for sha in &shas_owned {
            if stdin.write_all(sha.as_bytes()).await.is_err() {
                break;
            }
            if stdin.write_all(b"\n").await.is_err() {
                break;
            }
        }
        let _ = stdin.shutdown().await;
    });

    let mut reader = BufReader::new(stdout);
    let mut results = HashMap::with_capacity(blob_shas.len());
    let mut header_line = String::new();

    for expected_sha in blob_shas {
        header_line.clear();
        let n = reader
            .read_line(&mut header_line)
            .await
            .map_err(|e| AppError::Internal {
                message: format!("Failed reading git cat-file --batch header: {e}"),
            })?;
        if n == 0 {
            break;
        }
        let trimmed = header_line.trim_end_matches(['\r', '\n']);
        if trimmed.ends_with(" missing") {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let size: usize = match parts[2].parse() {
            Ok(s) => s,
            Err(_) => continue,
        };

        if size > max_file_bytes {
            // Drain the oversized blob + trailing newline without storing it.
            let mut remaining = size + 1;
            let mut discard = [0u8; 8192];
            while remaining > 0 {
                let to_read = remaining.min(discard.len());
                if reader.read_exact(&mut discard[..to_read]).await.is_err() {
                    break;
                }
                remaining -= to_read;
            }
            continue;
        }

        let mut buf = vec![0u8; size];
        reader
            .read_exact(&mut buf)
            .await
            .map_err(|e| AppError::Internal {
                message: format!("Failed reading blob body for {expected_sha}: {e}"),
            })?;
        // Consume trailing LF
        let mut lf = [0u8; 1];
        let _ = reader.read_exact(&mut lf).await;

        if !is_likely_binary(&buf) {
            results.insert(expected_sha.clone(), buf);
        }
    }

    let _ = writer.await;
    let _ = child.wait().await;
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
/// Returns `Ok(Some(paths))` when `git grep` succeeded, or `Ok(None)` if the regex syntax
/// is not supported by POSIX ERE and callers should fall back to scanning blobs in Rust.
pub async fn grep_matching_files(
    repo_dir: &Path,
    commit_sha: &str,
    query: &str,
    is_regex: bool,
) -> AppResult<Option<std::collections::HashSet<String>>> {
    // Rust regex shorthands like \d, \w, \s, (?:...) are not supported by POSIX ERE; fall back cleanly.
    if is_regex
        && (query.contains("\\d")
            || query.contains("\\w")
            || query.contains("\\s")
            || query.contains("(?:")
            || query.contains("(?i)"))
    {
        return Ok(None);
    }

    let mut cmd = Command::new("git");
    cmd.arg("--git-dir")
        .arg(repo_dir)
        .arg("grep")
        .arg("-l")
        .arg("-I")
        .arg("-z");

    if is_regex {
        cmd.arg("--extended-regexp");
    } else {
        cmd.arg("--fixed-strings");
    }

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
            // If regex failed in POSIX ERE, allow graceful fallback to Rust regex engine.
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
) -> AppResult<Vec<RawDiffFile>> {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(repo_dir)
        .arg("diff")
        .arg("--no-color")
        .arg("--find-renames")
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
    Ok(parse_unified_diff(&text))
}

fn parse_unified_diff(diff_text: &str) -> Vec<RawDiffFile> {
    use crate::models::DiffFileStatus;

    let mut files: Vec<RawDiffFile> = Vec::new();
    let mut current_file: Option<RawDiffFile> = None;
    let mut current_hunk: Option<RawDiffHunk> = None;

    let flush_hunk = |file: &mut Option<RawDiffFile>, hunk: &mut Option<RawDiffHunk>| {
        if let (Some(f), Some(h)) = (file.as_mut(), hunk.take()) {
            f.hunks.push(h);
        }
    };

    for line in diff_text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_hunk(&mut current_file, &mut current_hunk);
            if let Some(f) = current_file.take() {
                files.push(f);
            }
            let (a_path, b_path) = parse_diff_git_paths(rest);
            current_file = Some(RawDiffFile {
                path: b_path.clone(),
                old_path: if a_path != b_path { Some(a_path) } else { None },
                status: DiffFileStatus::Modified,
                additions: 0,
                deletions: 0,
                hunks: Vec::new(),
            });
            continue;
        }

        let Some(file) = current_file.as_mut() else {
            continue;
        };

        if current_hunk.is_none() {
            if line.starts_with("new file mode ") {
                file.status = DiffFileStatus::Added;
                continue;
            }
            if line.starts_with("deleted file mode ") {
                file.status = DiffFileStatus::Deleted;
                continue;
            }
            if let Some(from) = line.strip_prefix("rename from ") {
                file.status = DiffFileStatus::Renamed;
                file.old_path = Some(from.to_string());
                continue;
            }
            if let Some(to) = line.strip_prefix("rename to ") {
                file.status = DiffFileStatus::Renamed;
                file.path = to.to_string();
                continue;
            }
        }

        if line.starts_with("@@ ") {
            flush_hunk(&mut current_file, &mut current_hunk);
            if let Some((old_start, old_lines, new_start, new_lines)) = parse_hunk_header(line) {
                current_hunk = Some(RawDiffHunk {
                    old_start,
                    old_lines,
                    new_start,
                    new_lines,
                    header: line.to_string(),
                    patch: line.to_string(),
                });
            }
            continue;
        }

        if let Some(hunk) = current_hunk.as_mut() {
            if line.starts_with('+') && !line.starts_with("+++") {
                if let Some(f) = current_file.as_mut() {
                    f.additions += 1;
                }
            } else if line.starts_with('-') && !line.starts_with("---") {
                if let Some(f) = current_file.as_mut() {
                    f.deletions += 1;
                }
            }
            hunk.patch.push('\n');
            hunk.patch.push_str(line);
        }
    }

    flush_hunk(&mut current_file, &mut current_hunk);
    if let Some(f) = current_file {
        files.push(f);
    }

    files
}

fn parse_diff_git_paths(rest: &str) -> (String, String) {
    // Format: "a/path/to/file b/path/to/file"
    if let Some(idx) = rest.find(" b/") {
        let a = rest[..idx].trim_start_matches("a/").to_string();
        let b = rest[idx + 3..].to_string();
        return (a, b);
    }
    let cleaned = rest.trim_start_matches("a/").to_string();
    (cleaned.clone(), cleaned)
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
pub async fn merge_base(repo_dir: &Path, base_commit: &str, head_commit: &str) -> Option<String> {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(repo_dir)
        .arg("merge-base")
        .arg(base_commit)
        .arg(head_commit)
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
    let rev_spec = match base_commit {
        Some(base) => format!("{base}..{commit_sha}"),
        None => commit_sha.to_string(),
    };

    let mut cmd = Command::new("git");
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
