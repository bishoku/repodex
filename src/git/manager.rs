use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use dashmap::DashMap;
use moka::sync::Cache;
use tokio::sync::{Mutex, OwnedRwLockReadGuard, RwLock};
use tracing::{info, warn};

use crate::config::Config;
use crate::error::{AppError, AppResult};
use crate::git::ops::{self, TreeEntry};
use crate::models::{CachedRepoStatus, RepoTarget, StatusResponse};

/// Unique identifier for a cached bare repository.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoKey {
    pub project_key: String,
    pub repo_slug: String,
}

impl RepoKey {
    pub fn new(project_key: impl Into<String>, repo_slug: impl Into<String>) -> Self {
        Self {
            project_key: project_key.into(),
            repo_slug: repo_slug.into(),
        }
    }
}

#[derive(Debug, Clone)]
struct RepoMeta {
    path: PathBuf,
    disk_usage_bytes: u64,
    last_accessed_at: DateTime<Utc>,
    last_accessed_instant: Instant,
    ref_last_synced: HashMap<String, Instant>,
}

/// A read-locked handle to a ready bare repository at a specific resolved 40-char commit SHA.
/// Holding this guard prevents the repository from being evicted while a read operation is in flight.
pub struct ResolvedRepo {
    pub repo_path: PathBuf,
    pub remote_url: String,
    pub resolved_commit: String,
    _read_guard: OwnedRwLockReadGuard<()>,
}

/// A read-locked handle to a ready bare repository with two resolved 40-char commit SHAs (base & head).
pub struct ResolvedDiffRepos {
    pub repo_path: PathBuf,
    pub remote_url: String,
    pub base_commit: String,
    pub head_commit: String,
    _read_guard: OwnedRwLockReadGuard<()>,
}

impl ResolvedRepo {
    pub(crate) async fn into_diff(
        self,
        base: String,
        use_merge_base: bool,
    ) -> AppResult<ResolvedDiffRepos> {
        let base_commit = if use_merge_base {
            ops::merge_base(&self.repo_path, &base, &self.resolved_commit).await?
        } else {
            base
        };
        Ok(ResolvedDiffRepos {
            repo_path: self.repo_path,
            remote_url: self.remote_url,
            base_commit,
            head_commit: self.resolved_commit,
            _read_guard: self._read_guard,
        })
    }
}

type TreeKey = (PathBuf, String);
type Tree = Arc<[TreeEntry]>;
const TREE_BYTES: u64 = 32 * 1024 * 1024;

/// Manages the bare-repository disk pool, lazy cloning, singleflight fetches, and LRU eviction.
#[derive(Clone)]
pub struct RepoManager {
    access: Option<Arc<crate::bitbucket::BitbucketClient>>,
    config: Arc<Config>,
    repos: Arc<DashMap<RepoKey, RepoMeta>>,
    /// Per-repo read/write lock: readers take shared read lock; clone/evict take exclusive write lock.
    repo_rw_locks: Arc<DashMap<RepoKey, Arc<RwLock<()>>>>,
    /// Per-repo fetch mutex to coalesce concurrent clone/fetch calls for the same repository.
    fetch_locks: Arc<DashMap<RepoKey, Arc<Mutex<()>>>>,
    /// Serializes disk-budget checks and LRU evictions when introducing a new repository.
    budget_lock: Arc<Mutex<()>>,
    trees: Cache<TreeKey, Tree>,
    tree_locks: Cache<TreeKey, Arc<Mutex<()>>>,
}

impl RepoManager {
    /// Initialize the repository manager, ensuring `DATA_DIR` exists and indexing any pre-existing bare repos.
    pub fn new(config: Arc<Config>) -> AppResult<Self> {
        std::fs::create_dir_all(&config.data_dir).map_err(|e| AppError::Internal {
            message: format!(
                "Failed to create DATA_DIR '{}': {e}",
                config.data_dir.display()
            ),
        })?;

        let manager = Self {
            access: None,
            config,
            repos: Arc::new(DashMap::new()),
            repo_rw_locks: Arc::new(DashMap::new()),
            fetch_locks: Arc::new(DashMap::new()),
            budget_lock: Arc::new(Mutex::new(())),
            trees: Cache::builder()
                .max_capacity(TREE_BYTES)
                .time_to_idle(Duration::from_secs(600))
                .weigher(|key: &TreeKey, tree: &Tree| {
                    let bytes = tree.iter().fold(256 + key.0.as_os_str().len(), |n, e| {
                        n + std::mem::size_of::<TreeEntry>()
                            + e.path.capacity()
                            + e.blob_sha.capacity()
                    });
                    bytes.min(u32::MAX as usize) as u32
                })
                .build(),
            tree_locks: Cache::new(1024),
        };
        manager.scan_existing_repos();
        Ok(manager)
    }

    pub(crate) fn scoped(
        &self,
        config: Arc<Config>,
        access: Arc<crate::bitbucket::BitbucketClient>,
    ) -> Self {
        Self {
            config,
            access: Some(access),
            ..self.clone()
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    fn repo_path(&self, key: &RepoKey) -> PathBuf {
        self.config
            .data_dir
            .join(&key.project_key)
            .join(format!("{}.git", key.repo_slug))
    }

    fn get_rw_lock(&self, key: &RepoKey) -> Arc<RwLock<()>> {
        self.repo_rw_locks
            .entry(key.clone())
            .or_insert_with(|| Arc::new(RwLock::new(())))
            .clone()
    }

    fn get_fetch_lock(&self, key: &RepoKey) -> Arc<Mutex<()>> {
        self.fetch_locks
            .entry(key.clone())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Scan `DATA_DIR` on startup to recover metadata for already-cached bare repositories.
    fn scan_existing_repos(&self) {
        let Ok(projects) = std::fs::read_dir(&self.config.data_dir) else {
            return;
        };
        let now_utc = Utc::now();
        let now_inst = Instant::now();

        for proj_entry in projects.flatten() {
            let proj_path = proj_entry.path();
            if !proj_path.is_dir() {
                continue;
            }
            let Some(project_key) = proj_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Ok(repos) = std::fs::read_dir(&proj_path) else {
                continue;
            };
            for repo_entry in repos.flatten() {
                let repo_path = repo_entry.path();
                if !repo_path.is_dir() {
                    continue;
                }
                let Some(file_name) = repo_path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !file_name.ends_with(".git") || !repo_path.join("HEAD").exists() {
                    continue;
                }
                let repo_slug = file_name.trim_end_matches(".git").to_string();
                let disk_usage_bytes = ops::dir_size_bytes(&repo_path);

                let modified_utc = repo_entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .map(DateTime::<Utc>::from)
                    .unwrap_or(now_utc);
                let elapsed = SystemTime::now()
                    .duration_since(
                        repo_entry
                            .metadata()
                            .and_then(|m| m.modified())
                            .unwrap_or_else(|_| SystemTime::now()),
                    )
                    .unwrap_or_default();
                let last_accessed_instant = now_inst.checked_sub(elapsed).unwrap_or(now_inst);

                let key = RepoKey::new(project_key, repo_slug);
                self.repos.insert(
                    key,
                    RepoMeta {
                        path: repo_path,
                        disk_usage_bytes,
                        last_accessed_at: modified_utc,
                        last_accessed_instant,
                        ref_last_synced: HashMap::new(),
                    },
                );
            }
        }
    }

    /// Ensure the bare repository is present and synced (respecting `SYNC_TTL_SECONDS` and singleflight),
    /// update `last_accessed_at`, and resolve `target.git_ref` to a 40-character commit SHA.
    pub async fn ensure_repo_and_resolve(&self, target: &RepoTarget) -> AppResult<ResolvedRepo> {
        self.resolve_target(target, None).await
    }

    pub(crate) async fn resolve_target(
        &self,
        target: &RepoTarget,
        fallback: Option<&str>,
    ) -> AppResult<ResolvedRepo> {
        let _timer = crate::timing::Timer::start("git.resolve");
        target.validate()?;

        let key = RepoKey::new(&target.project_key, &target.repo_slug);
        // Authorize before consulting the disk pool, TTLs or a locally present SHA.
        if self.config.git_headers.is_some() {
            self.access
                .as_ref()
                .ok_or_else(|| AppError::Unauthorized {
                    message: "Missing request credentials".into(),
                })?
                .require_read(&key)
                .await?;
        }
        let remote_url = self
            .config
            .build_remote_url(&target.project_key, &target.repo_slug);
        let repo_path = self.repo_path(&key);

        // Step 1: Lazy clone if missing (coalesced per-repo).
        let mut just_cloned = false;
        if !self.repos.contains_key(&key) || !repo_path.join("HEAD").exists() {
            let fetch_lock = self.get_fetch_lock(&key);
            let _fetch_guard = fetch_lock.lock().await;

            if !self.repos.contains_key(&key) || !repo_path.join("HEAD").exists() {
                self.ensure_disk_budget_for_new_repo().await?;

                let rw_lock = self.get_rw_lock(&key);
                let _write_guard = rw_lock.write().await;

                if let Some(parent) = repo_path.parent() {
                    tokio::fs::create_dir_all(parent)
                        .await
                        .map_err(|e| AppError::Internal {
                            message: format!("Failed to create project directory: {e}"),
                        })?;
                }

                // Clone into a temporary directory and atomically rename on success.
                let tmp_name = format!(
                    "{}.git.tmp-{}",
                    key.repo_slug,
                    Utc::now().timestamp_nanos_opt().unwrap_or(0)
                );
                let tmp_path = repo_path
                    .parent()
                    .unwrap_or(&self.config.data_dir)
                    .join(tmp_name);
                if tmp_path.exists() {
                    let _ = tokio::fs::remove_dir_all(&tmp_path).await;
                }

                info!("Lazily cloning bare repository");
                if let Err(err) = ops::clone_bare(&self.config, &remote_url, &tmp_path).await {
                    let _ = tokio::fs::remove_dir_all(&tmp_path).await;
                    return Err(err);
                }

                if repo_path.exists() {
                    let _ = tokio::fs::remove_dir_all(&repo_path).await;
                }
                tokio::fs::rename(&tmp_path, &repo_path)
                    .await
                    .map_err(|e| AppError::Internal {
                        message: format!("Failed to move cloned bare repository into place: {e}"),
                    })?;

                let disk_usage_bytes = tokio::task::spawn_blocking({
                    let p = repo_path.clone();
                    move || ops::dir_size_bytes(&p)
                })
                .await
                .unwrap_or(0);

                let now_inst = Instant::now();
                let mut ref_last_synced = HashMap::new();
                ref_last_synced.insert("HEAD".to_string(), now_inst);

                self.repos.insert(
                    key.clone(),
                    RepoMeta {
                        path: repo_path.clone(),
                        disk_usage_bytes,
                        last_accessed_at: Utc::now(),
                        last_accessed_instant: now_inst,
                        ref_last_synced,
                    },
                );
                just_cloned = true;
            }
        }

        // Update access timestamp on every query.
        self.touch_repo(&key);

        // Step 2: Acquire a shared read lock so eviction cannot delete the repo mid-request.
        let rw_lock = self.get_rw_lock(&key);
        let read_guard = rw_lock.read_owned().await;

        // Step 3: Resolve git_ref to a 40-char commit SHA (with TTL-gated, coalesced fetch).
        let resolved_commit = self
            .resolve_git_ref(
                &key,
                &repo_path,
                &remote_url,
                target.git_ref.as_deref(),
                just_cloned,
                fallback,
            )
            .await?;

        Ok(ResolvedRepo {
            repo_path,
            remote_url,
            resolved_commit,
            _read_guard: read_guard,
        })
    }

    /// Resolve a requested `git_ref` (or `HEAD` when None) into a 40-char commit SHA.
    async fn resolve_git_ref(
        &self,
        key: &RepoKey,
        repo_path: &Path,
        remote_url: &str,
        git_ref: Option<&str>,
        just_cloned: bool,
        fallback: Option<&str>,
    ) -> AppResult<String> {
        let raw_ref = git_ref.map(str::trim).filter(|s| !s.is_empty());

        // Fast path 1: 40-char commit SHA already present locally -> 0 ms network overhead!
        if let Some(r) = raw_ref {
            if ops::is_full_sha(r) && ops::commit_exists_locally(repo_path, r).await {
                return Ok(r.to_ascii_lowercase());
            }
        }

        let (cache_key, upstream_refspec, local_candidates) = build_ref_resolution_plan(raw_ref)?;

        // Fast path 2: If within SYNC_TTL_SECONDS (or just cloned for HEAD), try local resolution first.
        let ttl = Duration::from_secs(self.config.sync_ttl_seconds);
        let is_fresh = if just_cloned && raw_ref.is_none() {
            true
        } else {
            self.repos
                .get(key)
                .and_then(|meta| meta.ref_last_synced.get(&cache_key).copied())
                .map(|last| last.elapsed() < ttl)
                .unwrap_or(false)
        };

        if is_fresh {
            if let Some(sha) = resolve_first_local(repo_path, &local_candidates).await {
                return Ok(sha);
            }
        }

        // Slow path: Coalesce upstream fetch under per-repo fetch lock.
        let fetch_lock = self.get_fetch_lock(key);
        let _fetch_guard = fetch_lock.lock().await;

        // Re-check freshness after acquiring lock (singleflight coalescing).
        let is_fresh_now = self
            .repos
            .get(key)
            .and_then(|meta| meta.ref_last_synced.get(&cache_key).copied())
            .map(|last| last.elapsed() < ttl)
            .unwrap_or(false);

        if is_fresh_now {
            if let Some(sha) = resolve_first_local(repo_path, &local_candidates).await {
                return Ok(sha);
            }
        }

        if let Some(r) = raw_ref {
            if ops::is_full_sha(r) && ops::commit_exists_locally(repo_path, r).await {
                return Ok(r.to_ascii_lowercase());
            }
        }

        // Execute upstream fetch.
        if let Err(error) =
            ops::fetch_refspec(&self.config, repo_path, remote_url, &upstream_refspec).await
        {
            // Some servers only advertise named refs. Fetch the ref under the
            // same lock, then verify the original SHA below even if it moved.
            let Some(named) = fallback.filter(|_| raw_ref.is_some_and(ops::is_full_sha)) else {
                return Err(error);
            };
            crate::models::validate_git_ref(named)?;
            let (_, spec, _) = build_ref_resolution_plan(Some(named))?;
            ops::fetch_refspec(&self.config, repo_path, remote_url, &spec).await?;
        }

        // Refresh disk usage and sync timestamp.
        let new_size = tokio::task::spawn_blocking({
            let p = repo_path.to_path_buf();
            move || ops::dir_size_bytes(&p)
        })
        .await
        .unwrap_or(0);

        if let Some(mut meta) = self.repos.get_mut(key) {
            meta.ref_last_synced.insert(cache_key, Instant::now());
            if new_size > 0 {
                meta.disk_usage_bytes = new_size;
            }
        }

        if let Some(r) = raw_ref {
            if ops::is_full_sha(r) {
                if ops::commit_exists_locally(repo_path, r).await {
                    return Ok(r.to_ascii_lowercase());
                }
                return Err(AppError::RefNotFound {
                    message: format!("Commit '{r}' was not found in repository."),
                    suggestion: Some("Verify the 40-character commit SHA.".to_string()),
                });
            }
        }

        resolve_first_local(repo_path, &local_candidates)
            .await
            .ok_or_else(|| AppError::RefNotFound {
                message: format!(
                    "Could not resolve git_ref '{}' to a commit.",
                    raw_ref.unwrap_or("HEAD")
                ),
                suggestion: Some(
                    "Check that the branch, tag, commit SHA, or PR ref exists.".to_string(),
                ),
            })
    }

    pub(crate) async fn after_push(&self, key: &RepoKey, branch: &str) {
        let lock = self.get_fetch_lock(key);
        let _guard = lock.lock().await;
        if let Some(mut repo) = self.repos.get_mut(key) {
            repo.ref_last_synced.remove(branch);
            repo.ref_last_synced.remove(&format!("refs/heads/{branch}"));
            repo.ref_last_synced.remove("HEAD");
        }
    }

    /// Enforce `MAX_DISK_BUDGET_BYTES` before cloning a new repository.
    /// Evicts oldest repositories idle for at least `IDLE_EVICTION_SECONDS`.
    /// Returns `503 DISK_BUDGET_EXHAUSTED` with `Retry-After` if budget is full and no repo is evictable.
    async fn ensure_disk_budget_for_new_repo(&self) -> AppResult<()> {
        let _budget_guard = self.budget_lock.lock().await;
        let max_budget = self.config.max_disk_budget_bytes;
        let idle_threshold = Duration::from_secs(self.config.idle_eviction_seconds);

        loop {
            let mut entries: Vec<(RepoKey, u64, Instant)> = self
                .repos
                .iter()
                .map(|r| (r.key().clone(), r.disk_usage_bytes, r.last_accessed_instant))
                .collect();

            let used_bytes: u64 = entries.iter().map(|(_, sz, _)| *sz).sum();
            let count = entries.len() as u64;
            let projected_new_repo = used_bytes.checked_div(count).unwrap_or(0);
            let projected_total = used_bytes.saturating_add(projected_new_repo);

            if used_bytes < max_budget && projected_total <= max_budget {
                return Ok(());
            }

            // Sort oldest accessed first (LRU).
            entries.sort_by_key(|(_, _, last_inst)| *last_inst);

            let mut evicted_any = false;
            for (candidate_key, size_bytes, last_inst) in &entries {
                if last_inst.elapsed() < idle_threshold {
                    continue;
                }
                // Try to acquire exclusive write lock without blocking active readers.
                let rw_lock = self.get_rw_lock(candidate_key);
                let Ok(_write_guard) = rw_lock.try_write() else {
                    continue;
                };

                if let Some((_, removed_meta)) = self.repos.remove(candidate_key) {
                    info!(
                        freed_bytes = size_bytes,
                        "Evicting idle bare repository to free disk budget"
                    );
                    if let Err(e) = tokio::fs::remove_dir_all(&removed_meta.path).await {
                        warn!(
                            path = %removed_meta.path.display(),
                            error = %e,
                            "Failed to remove evicted repository directory"
                        );
                    }
                    evicted_any = true;
                    break;
                }
            }

            if !evicted_any {
                // Compute seconds until the oldest cached repo reaches IDLE_EVICTION_SECONDS.
                let retry_after = entries
                    .first()
                    .map(|(_, _, oldest_inst)| {
                        let elapsed = oldest_inst.elapsed();
                        if elapsed >= idle_threshold {
                            1
                        } else {
                            let rem = idle_threshold - elapsed;
                            rem.as_secs().max(1)
                        }
                    })
                    .unwrap_or(self.config.idle_eviction_seconds.max(1));

                return Err(AppError::DiskBudgetExhausted {
                    message: format!(
                        "Disk budget exhausted ({used_bytes} / {max_budget} bytes used, {count} active repos). All cached repositories were accessed within the last {} seconds and cannot be evicted yet.",
                        self.config.idle_eviction_seconds
                    ),
                    suggestion: Some(format!(
                        "Retry after {retry_after} seconds once the oldest cached repository becomes eligible for LRU eviction."
                    )),
                    retry_after_seconds: retry_after,
                });
            }
        }
    }

    fn touch_repo(&self, key: &RepoKey) {
        if let Some(mut meta) = self.repos.get_mut(key) {
            meta.last_accessed_at = Utc::now();
            meta.last_accessed_instant = Instant::now();
        }
    }

    /// Return current disk budget metrics and cached repository statuses for `GET /v1/status`.
    pub fn status(&self) -> StatusResponse {
        let idle_threshold = Duration::from_secs(self.config.idle_eviction_seconds);
        let mut repos: Vec<CachedRepoStatus> = self
            .repos
            .iter()
            .filter(|entry| {
                self.config.git_headers.is_none()
                    || self
                        .access
                        .as_ref()
                        .is_some_and(|client| client.has_grant(entry.key()))
            })
            .map(|entry| {
                let key = entry.key();
                let meta = entry.value();
                CachedRepoStatus {
                    project_key: key.project_key.clone(),
                    repo_slug: key.repo_slug.clone(),
                    disk_usage_bytes: meta.disk_usage_bytes,
                    last_accessed_at: meta.last_accessed_at,
                    evictable: meta.last_accessed_instant.elapsed() >= idle_threshold,
                }
            })
            .collect();

        repos.sort_by_key(|b| std::cmp::Reverse(b.last_accessed_at));
        let used_bytes = repos.iter().map(|r| r.disk_usage_bytes).sum();

        StatusResponse {
            max_budget_bytes: self.config.max_disk_budget_bytes,
            used_bytes,
            cached_repos_count: repos.len(),
            idle_eviction_seconds: self.config.idle_eviction_seconds,
            repos,
        }
    }

    // Only full listings enter the cache. Always resolve and hold the repo
    // read guard first, even for hits. Branch names never enter the key.
    fn tree_key(repo: &ResolvedRepo) -> TreeKey {
        (repo.repo_path.clone(), repo.resolved_commit.clone())
    }

    pub(crate) async fn full_tree(&self, repo: &ResolvedRepo) -> AppResult<Tree> {
        let key = Self::tree_key(repo);
        if let Some(tree) = self.trees.get(&key) {
            tracing::debug!(cache_hit = true, files = tree.len(), "git tree");
            return Ok(tree);
        }
        let lock = self.tree_locks.get_with(key.clone(), Default::default);
        let _guard = lock.lock().await;
        if let Some(tree) = self.trees.get(&key) {
            return Ok(tree);
        }
        let started = Instant::now();
        let tree: Tree = ops::list_tree_blobs(&repo.repo_path, &repo.resolved_commit, None)
            .await?
            .into();
        tracing::debug!(
            cache_hit = false,
            files = tree.len(),
            elapsed_us = started.elapsed().as_micros() as u64,
            "git tree"
        );
        self.trees.insert(key, tree.clone());
        Ok(tree)
    }

    pub(crate) async fn usage_tree(
        &self,
        repo: &ResolvedRepo,
        paths: Option<&std::collections::HashSet<String>>,
    ) -> AppResult<Tree> {
        if let Some(paths) = paths {
            if paths.is_empty() {
                return Ok(Arc::from([]));
            }
            if let Some(tree) = self.trees.get(&Self::tree_key(repo)) {
                return Ok(tree);
            }
            // Bound both argv size and Git's pathspec matching cost.
            if paths.len() <= 64 && paths.iter().map(String::len).sum::<usize>() <= 16384 {
                let wanted: Vec<_> = paths.iter().map(String::as_str).collect();
                return Ok(
                    ops::list_tree_paths(&repo.repo_path, &repo.resolved_commit, &wanted)
                        .await?
                        .into(),
                );
            }
        }
        self.full_tree(repo).await
    }

    /// List tree blobs for a resolved repo.
    pub async fn list_tree(
        &self,
        resolved: &ResolvedRepo,
        path_prefix: Option<&str>,
    ) -> AppResult<Vec<TreeEntry>> {
        if path_prefix.is_none() {
            return Ok(self.full_tree(resolved).await?.to_vec());
        }
        ops::list_tree_blobs(&resolved.repo_path, &resolved.resolved_commit, path_prefix).await
    }

    /// Look up blob metadata for a single file path.
    pub async fn get_file_meta(
        &self,
        resolved: &ResolvedRepo,
        path: &str,
    ) -> AppResult<Option<TreeEntry>> {
        ops::get_file_blob_meta(&resolved.repo_path, &resolved.resolved_commit, path).await
    }

    /// Read a single text file's UTF-8 contents, enforcing `MAX_FILE_BYTES` and rejecting binary blobs.
    pub async fn read_text_file(
        &self,
        resolved: &ResolvedRepo,
        entry: &TreeEntry,
    ) -> AppResult<String> {
        if let Some(size) = entry.size_bytes {
            if size as usize > self.config.max_file_bytes {
                return Err(AppError::FileTooLarge {
                    message: format!(
                        "File '{}' is {} bytes, exceeding MAX_FILE_BYTES ({} bytes).",
                        entry.path, size, self.config.max_file_bytes
                    ),
                    suggestion: Some(
                        "Increase MAX_FILE_BYTES or inspect a smaller source file.".to_string(),
                    ),
                });
            }
        }

        let bytes = ops::read_blob_bytes(
            &self.config,
            &resolved.repo_path,
            &resolved.remote_url,
            &entry.blob_sha,
        )
        .await?;

        if bytes.len() > self.config.max_file_bytes {
            return Err(AppError::FileTooLarge {
                message: format!(
                    "File '{}' is {} bytes, exceeding MAX_FILE_BYTES ({} bytes).",
                    entry.path,
                    bytes.len(),
                    self.config.max_file_bytes
                ),
                suggestion: None,
            });
        }

        if ops::is_likely_binary(&bytes) {
            return Err(AppError::InvalidInput {
                message: format!("File '{}' appears to be a binary file.", entry.path),
                suggestion: Some("Select a UTF-8 text or source code file instead.".to_string()),
            });
        }

        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Batch-read multiple blobs by SHA.
    pub async fn read_blobs_batch(
        &self,
        resolved: &ResolvedRepo,
        blob_shas: &[String],
    ) -> AppResult<HashMap<String, Vec<u8>>> {
        ops::read_blobs_batch(
            &self.config,
            &resolved.repo_path,
            &resolved.remote_url,
            blob_shas,
            self.config.max_file_bytes,
        )
        .await
    }

    /// Resolve both sides of an automatic PR comparison from one REST response.
    pub(crate) async fn resolve_pr_snapshot(
        &self,
        target: &RepoTarget,
        pr: &crate::models::GetPullRequestResponse,
    ) -> AppResult<(ResolvedRepo, String)> {
        if !ops::is_full_sha(&pr.from_commit) || !ops::is_full_sha(&pr.to_commit) {
            return Err(AppError::UpstreamGitError {
                message: "Bitbucket did not return both PR commit SHAs.".into(),
                suggestion: Some("Retry after refreshing the pull request.".into()),
            });
        }
        let mut pinned = target.clone();
        pinned.git_ref = Some(pr.from_commit.clone());
        let head = self
            .resolve_target(&pinned, target.git_ref.as_deref())
            .await?;
        let key = RepoKey::new(&target.project_key, &target.repo_slug);
        let branch = (!pr.to_branch.is_empty()).then(|| format!("refs/heads/{}", pr.to_branch));
        let base = self
            .resolve_git_ref(
                &key,
                &head.repo_path,
                &head.remote_url,
                Some(&pr.to_commit),
                false,
                branch.as_deref(),
            )
            .await?;
        Ok((head, base))
    }

    pub async fn ensure_repo_and_resolve_pair(
        &self,
        project_key: &str,
        repo_slug: &str,
        base_ref: Option<&str>,
        head_ref: &str,
        use_merge_base: bool,
    ) -> AppResult<ResolvedDiffRepos> {
        let target = RepoTarget {
            project_key: project_key.to_owned(),
            repo_slug: repo_slug.to_owned(),
            git_ref: Some(head_ref.to_owned()),
        };
        if let Some(base) = base_ref {
            crate::models::validate_git_ref(base)?;
        }
        let head = self.ensure_repo_and_resolve(&target).await?;
        let key = RepoKey::new(project_key, repo_slug);
        let base = self
            .resolve_git_ref(
                &key,
                &head.repo_path,
                &head.remote_url,
                base_ref,
                false,
                None,
            )
            .await?;
        head.into_diff(base, use_merge_base).await
    }

    /// Resolve a single commit SHA and its first parent (`<sha>^`) for single-commit diffs.
    pub async fn ensure_repo_and_resolve_single_commit_diff(
        &self,
        project_key: &str,
        repo_slug: &str,
        commit_sha: &str,
    ) -> AppResult<ResolvedDiffRepos> {
        let target = RepoTarget {
            project_key: project_key.to_string(),
            repo_slug: repo_slug.to_string(),
            git_ref: Some(commit_sha.to_string()),
        };
        let resolved = self.ensure_repo_and_resolve(&target).await?;
        let parent = ops::first_parent_commit(&resolved.repo_path, &resolved.resolved_commit)
            .await
            .ok_or_else(|| AppError::RefNotFound {
                message: format!(
                    "Commit '{}' has no parent commit (root commit cannot be diffed without base_ref).",
                    resolved.resolved_commit
                ),
                suggestion: Some(
                    "Provide an explicit base_ref or inspect files via POST /v1/code/tree."
                        .to_string(),
                ),
            })?;

        Ok(ResolvedDiffRepos {
            repo_path: resolved.repo_path,
            remote_url: resolved.remote_url,
            base_commit: parent,
            head_commit: resolved.resolved_commit,
            _read_guard: resolved._read_guard,
        })
    }

    /// Resolve an additional ref on an already-locked `ResolvedRepo`.
    pub async fn resolve_additional_ref(
        &self,
        project_key: &str,
        repo_slug: &str,
        resolved: &ResolvedRepo,
        git_ref: &str,
    ) -> AppResult<String> {
        let key = RepoKey::new(project_key, repo_slug);
        self.resolve_git_ref(
            &key,
            &resolved.repo_path,
            &resolved.remote_url,
            Some(git_ref),
            false,
            None,
        )
        .await
    }

    /// Fast `git grep` pre-filter returning repository-relative paths containing `query`.
    pub async fn grep_matching_files(
        &self,
        resolved: &ResolvedRepo,
        query: &str,
        is_regex: bool,
    ) -> AppResult<Option<std::collections::HashSet<String>>> {
        ops::grep_matching_files(
            &resolved.repo_path,
            &resolved.resolved_commit,
            query,
            is_regex,
        )
        .await
    }

    /// Run a structured unified diff between `base_commit` and `head_commit`.
    pub async fn diff_commits(
        &self,
        resolved: &ResolvedDiffRepos,
        context_lines: usize,
        include_patch: bool,
    ) -> AppResult<Vec<ops::RawDiffFile>> {
        ops::diff_commits(
            &resolved.repo_path,
            &resolved.base_commit,
            &resolved.head_commit,
            context_lines,
            include_patch,
        )
        .await
    }

    /// Fetch commit history for a commit, optional base range, optional file path, or exact line range.
    pub async fn log_commits(
        &self,
        resolved: &ResolvedRepo,
        base_commit: Option<&str>,
        path: Option<&str>,
        line_range: Option<(usize, usize)>,
        limit: usize,
    ) -> AppResult<Vec<crate::models::CommitHistoryEntry>> {
        ops::log_commits(
            &resolved.repo_path,
            base_commit,
            &resolved.resolved_commit,
            path,
            line_range,
            limit,
        )
        .await
    }
}

/// Build `(sync_cache_key, upstream_fetch_refspec, local_rev_candidates)` for a requested `git_ref`.
fn build_ref_resolution_plan(raw_ref: Option<&str>) -> AppResult<(String, String, Vec<String>)> {
    let Some(r) = raw_ref else {
        return Ok((
            "HEAD".to_string(),
            "+HEAD:refs/repodex/default".to_string(),
            vec!["refs/repodex/default".to_string(), "HEAD".to_string()],
        ));
    };

    if ops::is_full_sha(r) {
        return Ok((r.to_ascii_lowercase(), r.to_string(), vec![r.to_string()]));
    }

    // Bitbucket PR shorthand: "pr:123" -> "refs/pull-requests/123/from"
    if let Some(pr_id) = r.strip_prefix("pr:") {
        if pr_id.is_empty() || !pr_id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AppError::invalid_input(format!(
                "Invalid PR shorthand '{r}': expected 'pr:<numeric_id>' (e.g. 'pr:123')."
            )));
        }
        let local_ref = format!("refs/remotes/origin/pr/{pr_id}");
        let refspec = format!("+refs/pull-requests/{pr_id}/from:{local_ref}");
        return Ok((format!("pr:{pr_id}"), refspec, vec![local_ref]));
    }

    // Full ref path (e.g. "refs/pull-requests/123/from", "refs/heads/main", "refs/tags/v1.0")
    if let Some(rest) = r.strip_prefix("refs/") {
        let local_ref = format!("refs/remotes/origin/refs/{rest}");
        let refspec = format!("+{r}:{local_ref}");
        return Ok((r.to_string(), refspec, vec![local_ref, r.to_string()]));
    }

    // Branch or tag name (e.g. "main", "feature/v2", "v1.0.0")
    let local_ref = format!("refs/remotes/origin/{r}");
    let refspec = format!("+{r}:{local_ref}");
    Ok((
        r.to_string(),
        refspec,
        vec![
            local_ref,
            format!("refs/heads/{r}"),
            format!("refs/tags/{r}"),
            r.to_string(),
        ],
    ))
}

async fn resolve_first_local(repo_path: &Path, candidates: &[String]) -> Option<String> {
    for candidate in candidates {
        if let Some(sha) = ops::rev_parse_commit(repo_path, candidate).await {
            return Some(sha);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shared_trees_are_commit_scoped_and_targeted_reads_stay_partial() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("work");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(&repo)
                .args([
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success());
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        let mgr = RepoManager::new(Arc::new(Config {
            data_dir: tmp.path().join("data"),
            ..Default::default()
        }))
        .unwrap();
        let mut resolved = ResolvedRepo {
            repo_path: repo.join(".git"),
            remote_url: String::new(),
            resolved_commit: String::new(),
            _read_guard: Arc::new(RwLock::new(())).read_owned().await,
        };
        for (n, file) in ["a.rs", "[b].rs"].iter().enumerate() {
            std::fs::write(repo.join(file), "fn a() {}").unwrap();
            git(&["add", "."]);
            git(&["commit", "-qm", "test"]);
            resolved.resolved_commit = git(&["rev-parse", "HEAD"]);
            let paths = std::collections::HashSet::from([file.to_string()]);
            let partial = mgr.usage_tree(&resolved, Some(&paths)).await.unwrap();
            assert_eq!(partial.len(), 1);
            assert_eq!(partial[0].path, *file);
            assert!(mgr.trees.get(&RepoManager::tree_key(&resolved)).is_none());
            let (a, b) = tokio::join!(mgr.full_tree(&resolved), mgr.full_tree(&resolved));
            let a = a.unwrap();
            assert_eq!(a.len(), n + 1);
            assert!(Arc::ptr_eq(&a, &b.unwrap()));
        }
    }
}
