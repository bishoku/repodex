use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::extract::State;
use axum::response::Html;
use axum::Json;
use globset::{Glob, GlobMatcher};
use rayon::prelude::*;
use regex::Regex;

use crate::analysis::dependencies::{matched_imports, EntityCatalog, Target};
use crate::analysis::languages::SupportedLanguage;
use crate::analysis::{search, ParsedFileIndex, SymbolCache};
use crate::api::openapi::SCALAR_DOCS_HTML;
use crate::api::{auth::ToolState, AppState};
use crate::error::{AppError, AppResult, ErrorResponse};
use crate::git::ops;
use crate::models::{
    validate_identifier, validate_repo_path, AddPrCommentRequest, AddPrCommentResponse,
    DependentFile, DependentsRequest, DependentsResponse, DiffFileEntry, DiffHunk, DiffRequest,
    DiffResponse, GetPullRequestRequest, GetPullRequestResponse, HealthResponse, HistoryRequest,
    HistoryResponse, ListBranchesRequest, ListBranchesResponse, ListProjectsRequest,
    ListProjectsResponse, ListPullRequestsRequest, ListPullRequestsResponse,
    ListRepositoriesRequest, ListRepositoriesResponse, OutlineRequest, OutlineResponse,
    OutlineSymbol, ReadBatchItemResult, ReadBatchRequest, ReadBatchResponse, ReadRequest,
    ReadResponse, StatusResponse, SymbolMatch, SymbolSearchRequest, SymbolSearchResponse,
    TreeRequest, TreeResponse, UsageSearchRequest, UsageSearchResponse,
};

const MAX_READ_LINES: usize = 400;
const MAX_BATCH_ITEMS: usize = 20;

/// Liveness and readiness probe verifying `git` availability and `DATA_DIR` write permissions.
#[utoipa::path(
    get,
    path = "/healthz",
    operation_id = "healthz",
    tag = "Health & Operations",
    responses(
        (status = 200, description = "Service is healthy and ready to serve requests.", body = HealthResponse),
        (status = 500, description = "Git binary missing or DATA_DIR is not writable.", body = ErrorResponse)
    )
)]
pub async fn healthz(State(state): State<Arc<AppState>>) -> AppResult<Json<HealthResponse>> {
    let git_version = ops::git_version().await?;

    let probe_path = state
        .config
        .data_dir
        .join(format!(".healthz-probe-{}", std::process::id()));
    tokio::fs::write(&probe_path, b"ok")
        .await
        .map_err(|e| AppError::Internal {
            message: format!(
                "DATA_DIR '{}' is not writable: {e}",
                state.config.data_dir.display()
            ),
        })?;
    let _ = tokio::fs::remove_file(&probe_path).await;

    Ok(Json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        git_version,
        uptime_seconds: state.started_at.elapsed().as_secs(),
    }))
}

/// Serve the OpenAPI 3.1 JSON specification.
pub async fn openapi_json(State(state): State<Arc<AppState>>) -> impl axum::response::IntoResponse {
    axum::response::IntoResponse::into_response(Json(state.spec.as_ref()))
}

/// Serve interactive API documentation UI powered by Scalar.
pub async fn docs_ui() -> Html<&'static str> {
    Html(SCALAR_DOCS_HTML)
}

/// Inspect bare-repository disk budget usage and cached repository eviction status.
#[utoipa::path(
    get,
    path = "/v1/status",
    operation_id = "get_status",
    tag = "Health & Operations",
    responses(
        (status = 200, description = "Current disk budget metrics and cached repositories.", body = StatusResponse),
        (status = 401, description = "Unauthorized.", body = ErrorResponse)
    )
)]
pub async fn get_status(ToolState(state): ToolState) -> AppResult<Json<StatusResponse>> {
    Ok(Json(state.repo_manager.status()))
}

// ============================================================================
// POST /v1/code/tree
// ============================================================================

/// List file paths in a Git repository at a given ref without checking out a working tree.
///
/// Scope large repositories with path_prefix and glob. Narrow the scope if truncated. Reuse the full resolved_commit SHA as git_ref across follow-up reads.
#[utoipa::path(
    post,
    path = "/v1/code/tree",
    operation_id = "get_directory_tree",
    tag = "Code Intelligence",
    request_body = TreeRequest,
    responses(
        (status = 200, description = "Filtered repository file paths and resolved commit SHA.", body = TreeResponse),
        (status = 400, description = "Invalid input parameters.", body = ErrorResponse),
        (status = 404, description = "Repository or Git ref not found.", body = ErrorResponse),
        (status = 503, description = "Disk budget exhausted; retry after Retry-After seconds.", body = ErrorResponse)
    )
)]
pub async fn get_directory_tree(
    ToolState(state): ToolState,
    Json(req): Json<TreeRequest>,
) -> AppResult<Json<TreeResponse>> {
    Ok(Json(exec_directory_tree(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_directory_tree(state: &AppState, req: TreeRequest) -> AppResult<TreeResponse> {
    let _timer = crate::timing::Timer::start("directory_tree");
    let resolved = state
        .repo_manager
        .ensure_repo_and_resolve(&req.repo_target())
        .await?;

    let prefix = req
        .path_prefix
        .as_deref()
        .map(|p| p.trim().trim_matches('/'))
        .unwrap_or("");
    if !prefix.is_empty() {
        validate_repo_path(prefix)?;
    }

    let max_depth = req.max_depth.unwrap_or(4).clamp(1, 15);
    let limit = req.limit.unwrap_or(500).clamp(1, 5000);
    let glob_matcher = compile_optional_glob(req.glob.as_deref())?;

    let raw_entries = if prefix.is_empty() {
        state.repo_manager.full_tree(&resolved).await?
    } else {
        state
            .repo_manager
            .list_tree(&resolved, Some(prefix))
            .await?
            .into()
    };

    let mut matched_paths: Vec<&str> = raw_entries
        .iter()
        .map(|e| e.path.as_str())
        .filter(|path| {
            let rel = if prefix.is_empty() {
                *path
            } else {
                path.strip_prefix(prefix)
                    .and_then(|s| s.strip_prefix('/'))
                    .unwrap_or(path)
            };
            let depth = rel.split('/').filter(|seg| !seg.is_empty()).count();
            if depth > max_depth {
                return false;
            }
            match_optional_glob(glob_matcher.as_ref(), path)
        })
        .collect();

    matched_paths.sort();
    let total_entries = matched_paths.len();
    let truncated = total_entries > limit;
    matched_paths.truncate(limit);

    Ok(TreeResponse {
        resolved_commit: resolved.resolved_commit,
        total_entries,
        truncated,
        entries: matched_paths.into_iter().map(str::to_owned).collect(),
    })
}

// ============================================================================
// POST /v1/code/outline
// ============================================================================

/// Extract a token-saving Tree-sitter AST outline of a file (imports and symbol hierarchy with bodies stripped).
///
/// Use before reading unfamiliar files. Reuse qualified_name for C#, Kotlin, YAML paths, XML elements and SQL DDL or DML. SQL imports summarize table reads and writes. Java query selectors include SQL (JDBC or native) or JPQL and refer to Java source lines. Choose exact line ranges for ambiguous Java overloads. Reuse the full resolved_commit SHA as git_ref across follow-up reads.
#[utoipa::path(
    post,
    path = "/v1/code/outline",
    operation_id = "get_file_outline",
    tag = "Code Intelligence",
    request_body = OutlineRequest,
    responses(
        (status = 200, description = "Structural AST outline of the requested file.", body = OutlineResponse),
        (status = 400, description = "Invalid input or binary file.", body = ErrorResponse),
        (status = 404, description = "Repository, Git ref, or file path not found.", body = ErrorResponse),
        (status = 413, description = "File exceeds MAX_FILE_BYTES.", body = ErrorResponse),
        (status = 503, description = "Disk budget exhausted.", body = ErrorResponse)
    )
)]
pub async fn get_file_outline(
    ToolState(state): ToolState,
    Json(req): Json<OutlineRequest>,
) -> AppResult<Json<OutlineResponse>> {
    Ok(Json(exec_file_outline(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_file_outline(
    state: &AppState,
    req: OutlineRequest,
) -> AppResult<OutlineResponse> {
    let _timer = crate::timing::Timer::start("file_outline");
    let path = validate_repo_path(&req.path)?;
    let resolved = state
        .repo_manager
        .ensure_repo_and_resolve(&req.repo_target())
        .await?;

    let meta = match state.repo_manager.get_file_meta(&resolved, &path).await? {
        Some(m) => m,
        None => {
            return Err(path_not_found_with_suggestions(state, &resolved, &path).await);
        }
    };

    let index = if let Some(cached) = state.symbol_cache.get(&meta.blob_sha, &meta.path) {
        cached
    } else {
        let source = state.repo_manager.read_text_file(&resolved, &meta).await?;
        let path_clone = path.clone();
        let sha_clone = meta.blob_sha.clone();
        let cache = Arc::clone(&state.symbol_cache);
        tokio::task::spawn_blocking(move || cache.get_or_parse(&sha_clone, &path_clone, &source))
            .await
            .map_err(|e| AppError::Internal {
                message: format!("Outline parsing task failed: {e}"),
            })?
    };

    if index.incomplete {
        return Err(AppError::invalid_input(
            "Structural index limit reached. Use line ranges or text search for this file.",
        ));
    }
    Ok(OutlineResponse {
        resolved_commit: resolved.resolved_commit,
        path,
        language: index.language.clone(),
        total_lines: index.total_lines,
        imports: index.imports.clone(),
        symbols: index.symbols.iter().map(OutlineSymbol::from_node).collect(),
    })
}

// ============================================================================
// POST /v1/code/read
// ============================================================================

/// Read a targeted code segment from a file by AST `symbol_name` or 1-based line range (max 400 lines).
///
/// symbol_name takes precedence over lines. Use Class.method(String) for Java overloads. Copy the full outline selector for embedded SQL/JPQL. Continue long reads by line without symbol_name. Reuse the full resolved_commit SHA as git_ref across follow-up reads.
#[utoipa::path(
    post,
    path = "/v1/code/read",
    operation_id = "read_code_segment",
    tag = "Code Intelligence",
    request_body = ReadRequest,
    responses(
        (status = 200, description = "Line-numbered source code segment.", body = ReadResponse),
        (status = 400, description = "Invalid input or line range.", body = ErrorResponse),
        (status = 404, description = "Repository, ref, file path, or symbol not found.", body = ErrorResponse),
        (status = 413, description = "File exceeds MAX_FILE_BYTES.", body = ErrorResponse),
        (status = 503, description = "Disk budget exhausted.", body = ErrorResponse)
    )
)]
pub async fn read_code_segment(
    ToolState(state): ToolState,
    Json(req): Json<ReadRequest>,
) -> AppResult<Json<ReadResponse>> {
    Ok(Json(exec_read_code_segment(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_read_code_segment(state: &AppState, req: ReadRequest) -> AppResult<ReadResponse> {
    let _timer = crate::timing::Timer::start("read_code_segment");
    let path = validate_repo_path(&req.path)?;
    let resolved = state
        .repo_manager
        .ensure_repo_and_resolve(&req.repo_target())
        .await?;

    let meta = match state.repo_manager.get_file_meta(&resolved, &path).await? {
        Some(m) => m,
        None => {
            return Err(path_not_found_with_suggestions(state, &resolved, &path).await);
        }
    };

    let source = state.repo_manager.read_text_file(&resolved, &meta).await?;
    let (symbol_matched, start_line, end_line, total_lines, content) = resolve_read_slice(
        &state.symbol_cache,
        &meta.blob_sha,
        &path,
        &search::IndexedSource::new(source.into()),
        req.symbol_name.as_deref(),
        req.start_line,
        req.end_line,
    )
    .await?;

    Ok(ReadResponse {
        resolved_commit: resolved.resolved_commit,
        path,
        symbol_matched,
        start_line,
        end_line,
        total_lines,
        content,
    })
}

// ============================================================================
// POST /v1/code/read_batch
// ============================================================================

/// Read up to 20 files, AST symbols, or line ranges in a single batched HTTP round-trip.
///
/// Group reads at one git_ref. Check each item’s ok and error. Use signatures for Java overloads or omit symbol_name and pass line ranges. Each read is capped at 400 lines. Reuse the full resolved_commit SHA as git_ref across follow-up reads.
#[utoipa::path(
    post,
    path = "/v1/code/read_batch",
    operation_id = "read_code_batch",
    tag = "Code Intelligence",
    request_body = ReadBatchRequest,
    responses(
        (status = 200, description = "Ordered per-item read results (supports partial success).", body = ReadBatchResponse),
        (status = 400, description = "Empty batch or exceeds 20 items.", body = ErrorResponse),
        (status = 404, description = "Repository or Git ref not found.", body = ErrorResponse),
        (status = 503, description = "Disk budget exhausted.", body = ErrorResponse)
    )
)]
pub async fn read_code_batch(
    ToolState(state): ToolState,
    Json(req): Json<ReadBatchRequest>,
) -> AppResult<Json<ReadBatchResponse>> {
    Ok(Json(exec_read_code_batch(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_read_code_batch(
    state: &AppState,
    req: ReadBatchRequest,
) -> AppResult<ReadBatchResponse> {
    let _timer = crate::timing::Timer::start("read_code_batch");
    if req.items.is_empty() || req.items.len() > MAX_BATCH_ITEMS {
        return Err(AppError::invalid_input(format!(
            "Field 'items' must contain between 1 and {MAX_BATCH_ITEMS} read requests."
        )));
    }

    let resolved = state
        .repo_manager
        .ensure_repo_and_resolve(&req.repo_target())
        .await?;

    let paths: HashSet<_> = req
        .items
        .iter()
        .filter_map(|item| validate_repo_path(&item.path).ok())
        .collect();
    let requested: Vec<_> = paths.iter().map(String::as_str).collect();
    let entries = if requested.is_empty() {
        Vec::new()
    } else {
        ops::list_tree_paths(&resolved.repo_path, &resolved.resolved_commit, &requested).await?
    };
    let entry_map: HashMap<_, _> = entries
        .into_iter()
        .filter(|file| paths.contains(&file.path))
        .map(|file| (file.path.clone(), file))
        .collect();
    let max_bytes = state.config.max_file_bytes as u64;
    let shas_to_fetch: HashSet<_> = entry_map
        .values()
        .filter(|file| file.size_bytes.is_none_or(|n| n <= max_bytes))
        .map(|file| file.blob_sha.clone())
        .collect();
    // Only missing paths require repository-wide suggestions. Share the fallback listing.
    let all_paths: Vec<_> = if entry_map.len() < paths.len() {
        state
            .repo_manager
            .list_tree(&resolved, None)
            .await?
            .into_iter()
            .map(|e| e.path)
            .collect()
    } else {
        Vec::new()
    };

    let sha_list: Vec<String> = shas_to_fetch.into_iter().collect();
    let blobs = state
        .repo_manager
        .read_blobs_batch(&resolved, &sha_list)
        .await?;

    let mut indexed = HashMap::new();
    let mut results = Vec::with_capacity(req.items.len());
    for item in req.items {
        let clean_path = match validate_repo_path(&item.path) {
            Ok(p) => p,
            Err(err) => {
                results.push(ReadBatchItemResult {
                    path: item.path,
                    ok: false,
                    symbol_matched: None,
                    start_line: None,
                    end_line: None,
                    total_lines: None,
                    content: None,
                    error: Some(err.to_response_body()),
                });
                continue;
            }
        };

        let Some(meta) = entry_map.get(&clean_path) else {
            let closest = search::suggest_paths(&all_paths, &clean_path, 3);
            let err = AppError::PathNotFound {
                message: format!(
                    "File '{clean_path}' was not found at commit '{}'.",
                    resolved.resolved_commit
                ),
                suggestion: if closest.is_empty() {
                    None
                } else {
                    Some(format!("Did you mean: {}?", closest.join(", ")))
                },
            };
            results.push(ReadBatchItemResult {
                path: clean_path,
                ok: false,
                symbol_matched: None,
                start_line: None,
                end_line: None,
                total_lines: None,
                content: None,
                error: Some(err.to_response_body()),
            });
            continue;
        };

        if let Some(sz) = meta.size_bytes {
            if sz > max_bytes {
                let err = AppError::FileTooLarge {
                    message: format!(
                        "File '{clean_path}' is {sz} bytes, exceeding MAX_FILE_BYTES ({max_bytes})."
                    ),
                    suggestion: None,
                };
                results.push(ReadBatchItemResult {
                    path: clean_path,
                    ok: false,
                    symbol_matched: None,
                    start_line: None,
                    end_line: None,
                    total_lines: None,
                    content: None,
                    error: Some(err.to_response_body()),
                });
                continue;
            }
        }

        let Some(raw_bytes) = blobs.get(&meta.blob_sha) else {
            let err = AppError::InvalidInput {
                message: format!(
                    "File '{clean_path}' could not be read as UTF-8 text (possibly binary)."
                ),
                suggestion: None,
            };
            results.push(ReadBatchItemResult {
                path: clean_path,
                ok: false,
                symbol_matched: None,
                start_line: None,
                end_line: None,
                total_lines: None,
                content: None,
                error: Some(err.to_response_body()),
            });
            continue;
        };

        let source = indexed
            .entry(meta.blob_sha.as_str())
            .or_insert_with(|| search::IndexedSource::new(String::from_utf8_lossy(raw_bytes)));
        match resolve_read_slice(
            &state.symbol_cache,
            &meta.blob_sha,
            &clean_path,
            source,
            item.symbol_name.as_deref(),
            item.start_line,
            item.end_line,
        )
        .await
        {
            Ok((symbol_matched, start_line, end_line, total_lines, content)) => {
                results.push(ReadBatchItemResult {
                    path: clean_path,
                    ok: true,
                    symbol_matched,
                    start_line: Some(start_line),
                    end_line: Some(end_line),
                    total_lines: Some(total_lines),
                    content: Some(content),
                    error: None,
                });
            }
            Err(err) => {
                results.push(ReadBatchItemResult {
                    path: clean_path,
                    ok: false,
                    symbol_matched: None,
                    start_line: None,
                    end_line: None,
                    total_lines: None,
                    content: None,
                    error: Some(err.to_response_body()),
                });
            }
        }
    }

    Ok(ReadBatchResponse {
        resolved_commit: resolved.resolved_commit,
        results,
    })
}

// ============================================================================
// POST /v1/code/symbols (Parallelized with Rayon)
// ============================================================================

/// Keep hits alive until the scan finishes, even if other parses evict them.
struct ScanEntry {
    file: ops::TreeEntry,
    hit: Option<Arc<ParsedFileIndex>>,
}

impl ScanEntry {
    fn prepare(files: Vec<ops::TreeEntry>, cache: &SymbolCache) -> (Vec<Self>, Vec<String>) {
        let mut missing = HashSet::new();
        let entries: Vec<Self> = files
            .into_iter()
            .map(|file| {
                let hit = cache.get(&file.blob_sha, &file.path);
                if hit.is_none() {
                    missing.insert(file.blob_sha.clone());
                }
                Self { file, hit }
            })
            .collect();
        tracing::debug!(
            candidate_files = entries.len(),
            cache_hits = entries.iter().filter(|e| e.hit.is_some()).count(),
            missing_blobs = missing.len(),
            "symbol cache"
        );
        (entries, missing.into_iter().collect())
    }

    fn index(
        &self,
        cache: &SymbolCache,
        blobs: &HashMap<String, Vec<u8>>,
    ) -> Option<Arc<ParsedFileIndex>> {
        self.hit.clone().or_else(|| {
            let source = String::from_utf8_lossy(blobs.get(&self.file.blob_sha)?);
            Some(cache.get_or_parse(&self.file.blob_sha, &self.file.path, &source))
        })
    }
}

/// Search AST symbol definitions across all supported source files in the repository, ignoring comments and strings.
///
/// For Java try @Transactional, /orders or GET /orders/{id} (method). Use exact for one annotation or route. Results point to declarations, not runtime routing. Search YAML/XML containers and SQL tables as struct, keys and columns as field, SQL operations and embedded Java queries such as SELECT as function. Use exact for known names, substring for discovery. For Java overloads, reuse the returned line range or specify parameter types. Narrow truncated results with kinds or path_glob. Reuse the full resolved_commit SHA as git_ref across follow-up reads.
#[utoipa::path(
    post,
    path = "/v1/code/symbols",
    operation_id = "search_symbols",
    tag = "Code Intelligence",
    request_body = SymbolSearchRequest,
    responses(
        (status = 200, description = "Matching AST symbol definitions across the repository.", body = SymbolSearchResponse),
        (status = 400, description = "Invalid query or glob.", body = ErrorResponse),
        (status = 404, description = "Repository or Git ref not found.", body = ErrorResponse),
        (status = 503, description = "Disk budget exhausted.", body = ErrorResponse)
    )
)]
pub async fn search_symbols(
    ToolState(state): ToolState,
    Json(req): Json<SymbolSearchRequest>,
) -> AppResult<Json<SymbolSearchResponse>> {
    Ok(Json(exec_search_symbols(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_search_symbols(
    state: &AppState,
    req: SymbolSearchRequest,
) -> AppResult<SymbolSearchResponse> {
    let _timer = crate::timing::Timer::start("search_symbols");
    let query = req.query.trim();
    if query.is_empty() {
        return Err(AppError::invalid_input("Field 'query' must not be empty."));
    }
    let query = query.to_owned();
    let limit = req.limit.unwrap_or(30).clamp(1, 100);
    let glob_matcher = compile_optional_glob(req.path_glob.as_deref())?;

    let resolved = state
        .repo_manager
        .ensure_repo_and_resolve(&req.repo_target())
        .await?;

    let max_bytes = state.config.max_file_bytes as u64;
    let entries = state.repo_manager.full_tree(&resolved).await?;

    let candidate_entries: Vec<_> = entries
        .iter()
        .filter(|e| {
            SupportedLanguage::from_path(&e.path).is_ast_supported()
                && e.size_bytes.map(|s| s <= max_bytes).unwrap_or(true)
                && match_optional_glob(glob_matcher.as_ref(), &e.path)
        })
        .cloned()
        .collect();

    let (candidate_entries, missing_shas) =
        ScanEntry::prepare(candidate_entries, &state.symbol_cache);
    let fetched_blobs = state
        .repo_manager
        .read_blobs_batch(&resolved, &missing_shas)
        .await?;

    let cache = Arc::clone(&state.symbol_cache);
    let kinds = req.kinds.clone();
    let match_mode = req.match_mode;

    let (total_matches, matches, incomplete) = tokio::task::spawn_blocking(move || {
        let selector = search::SymbolQuery::new(&query);
        let metadata = query.starts_with('@') || query.contains('/');
        let indexing = crate::timing::Timer::start("symbols.index");
        let mut indexed: Vec<_> = candidate_entries
            .par_iter()
            .filter_map(|item| Some((item.file.path.as_str(), item.index(&cache, &fetched_blobs)?)))
            .collect();
        // Rank by file number to avoid copying paths and metadata into every hit.
        if !indexed.is_sorted_by_key(|(path, _)| *path) {
            indexed.sort_unstable_by_key(|(path, _)| *path);
        }
        drop(indexing);
        let _ranking = crate::timing::Timer::start("symbols.rank");
        // Borrow from retained indexes. Break same-line ties in AST order,
        // matching the previous stable sort even across parallel workers.
        let mut hits: Vec<_> = indexed
            .par_iter()
            .enumerate()
            .flat_map_iter(|(file, (_, index))| {
                let name = selector.in_file(index);
                search::flatten_symbols(&index.symbols)
                    .into_iter()
                    .enumerate()
                    .filter_map(|(ordinal, sym)| {
                        if !metadata && !selector.accepts(index, sym) {
                            return None;
                        }
                        let normal =
                            || search::symbol_rank(sym, name, match_mode, kinds.as_deref());
                        let rank = if metadata {
                            search::metadata_hit(index, sym, &query, match_mode, kinds.as_deref())
                                .map(|(r, _)| r)
                                .or_else(normal)?
                        } else {
                            normal()?
                        };
                        Some(((rank, file, sym.start_line, ordinal), sym))
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        let total = hits.len();
        if total > limit {
            hits.select_nth_unstable_by_key(limit, |hit| hit.0);
            hits.truncate(limit);
        }
        hits.sort_unstable_by_key(|hit| hit.0);
        let matches = hits
            .into_iter()
            .map(|((_, file, _, _), sym)| {
                let (path, index) = &indexed[file];
                let context = if metadata {
                    search::metadata_hit(index, sym, &query, match_mode, kinds.as_deref())
                        .map(|(_, s)| s)
                } else {
                    None
                };
                SymbolMatch {
                    path: (*path).to_owned(),
                    name: sym.name.clone(),
                    qualified_name: if context.is_some() {
                        sym.lookup_name()
                    } else {
                        sym.qualified_name.clone()
                    },
                    kind: sym.kind,
                    signature: match context {
                        Some(a) if a.starts_with('@') => format!("{} {}", a, sym.lookup_name()),
                        Some(route) => route.into(),
                        None => sym.signature.clone(),
                    },
                    start_line: sym.start_line,
                    end_line: sym.end_line,
                }
            })
            .collect();
        (
            total,
            matches,
            indexed.iter().any(|(_, idx)| {
                idx.incomplete
                    || idx
                        .java
                        .as_ref()
                        .and_then(|j| j.spring.as_ref())
                        .is_some_and(|f| f.partial)
                    || idx
                        .java
                        .as_ref()
                        .and_then(|j| j.persistence.as_ref())
                        .is_some_and(|f| f.partial)
            }),
        )
    })
    .await
    .map_err(|e| AppError::Internal {
        message: format!("Symbol search task failed: {e}"),
    })?;
    tracing::debug!(
        total_matches,
        returned = total_matches.min(limit),
        truncated = total_matches > limit,
        "symbol results"
    );
    Ok(SymbolSearchResponse {
        resolved_commit: resolved.resolved_commit,
        total_matches,
        truncated: incomplete || total_matches > limit,
        matches,
    })
}

// ============================================================================
// POST /v1/code/usages (`git grep` pre-filtering + Rayon parallel AST filter)
// ============================================================================

/// Find references/usages of an identifier or regex across the repository with `git grep` pre-filtering and Tree-sitter AST scope filtering.
///
/// Prefer literal queries. Use all for text, config and comments, code_only for code, call_sites_only for supported AST calls. Hits are candidate lines, not resolved references. Narrow truncated results with path_glob. Reuse the full resolved_commit SHA as git_ref across follow-up reads.
#[utoipa::path(
    post,
    path = "/v1/code/usages",
    operation_id = "find_code_usages",
    tag = "Code Intelligence",
    request_body = UsageSearchRequest,
    responses(
        (status = 200, description = "Matching code usages with enclosing symbol context and line-numbered snippets.", body = UsageSearchResponse),
        (status = 400, description = "Invalid query, regex, or glob.", body = ErrorResponse),
        (status = 404, description = "Repository or Git ref not found.", body = ErrorResponse),
        (status = 503, description = "Disk budget exhausted.", body = ErrorResponse)
    )
)]
pub async fn find_code_usages(
    ToolState(state): ToolState,
    Json(req): Json<UsageSearchRequest>,
) -> AppResult<Json<UsageSearchResponse>> {
    Ok(Json(exec_find_code_usages(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_find_code_usages(
    state: &AppState,
    req: UsageSearchRequest,
) -> AppResult<UsageSearchResponse> {
    let _timer = crate::timing::Timer::start("find_code_usages");
    let query = req.query.trim();
    if query.is_empty() {
        return Err(AppError::invalid_input("Field 'query' must not be empty."));
    }

    let pattern = if req.is_regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    let regex = Regex::new(&pattern).map_err(|e| AppError::InvalidInput {
        message: format!("Invalid regex pattern '{query}': {e}"),
        suggestion: Some(
            "Fix the regular expression syntax or set is_regex to false for literal matching."
                .to_string(),
        ),
    })?;

    let context_lines = req.context_lines.unwrap_or(2).min(5);
    let limit = req.limit.unwrap_or(40).clamp(1, 100);
    let glob_matcher = compile_optional_glob(req.path_glob.as_deref())?;

    let resolved = state
        .repo_manager
        .ensure_repo_and_resolve(&req.repo_target())
        .await?;

    // Fast pre-filter: run `git grep -l -I -z` natively over Git packfiles to narrow down candidate files.
    let grep_candidates = state
        .repo_manager
        .grep_matching_files(&resolved, query, req.is_regex)
        .await?;

    if let Some(ref matched) = grep_candidates {
        if matched.is_empty() {
            return Ok(UsageSearchResponse {
                resolved_commit: resolved.resolved_commit,
                total_matches: 0,
                truncated: false,
                usages: Vec::new(),
            });
        }
    }

    let max_bytes = state.config.max_file_bytes as u64;
    let entries = state
        .repo_manager
        .usage_tree(&resolved, grep_candidates.as_ref())
        .await?;

    let candidate_entries: Vec<_> = entries
        .iter()
        .filter(|e| {
            if matches!(
                req.scope_filter,
                crate::models::UsageScopeFilter::CallSitesOnly
            ) && !SupportedLanguage::from_path(&e.path).supports_calls()
            {
                return false;
            }
            if let Some(ref matched) = grep_candidates {
                if !matched.contains(&e.path) {
                    return false;
                }
            }
            e.size_bytes.map(|s| s <= max_bytes).unwrap_or(true)
                && match_optional_glob(glob_matcher.as_ref(), &e.path)
        })
        .cloned()
        .collect();

    let unique_shas: Vec<String> = candidate_entries
        .iter()
        .map(|e| e.blob_sha.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let fetched_blobs = state
        .repo_manager
        .read_blobs_batch(&resolved, &unique_shas)
        .await?;

    let cache = Arc::clone(&state.symbol_cache);
    let scope_filter = req.scope_filter;

    let (total_matches, all_usages) = tokio::task::spawn_blocking(move || {
        let _scan = crate::timing::Timer::start("usages.scan");
        let query = search::UsageQuery {
            regex: &regex,
            is_regex: req.is_regex,
            scope: scope_filter,
            limit,
        };
        let mut hits: Vec<_> = candidate_entries
            .par_iter()
            .filter_map(|entry| {
                let source = String::from_utf8_lossy(fetched_blobs.get(&entry.blob_sha)?);
                let lines = query.scan(&cache, &entry.blob_sha, &entry.path, &source)?;
                Some((entry, lines))
            })
            .collect();
        hits.sort_unstable_by_key(|(entry, _)| &entry.path);
        let total = hits.iter().map(|(_, lines)| lines.total).sum::<usize>();
        let mut usages = Vec::with_capacity(limit.min(total));
        for (entry, lines) in hits {
            if usages.len() == limit {
                break;
            }
            let source = String::from_utf8_lossy(&fetched_blobs[&entry.blob_sha]);
            usages.extend(lines.render(&entry.path, &source, context_lines, limit - usages.len()));
        }
        (total, usages)
    })
    .await
    .map_err(|e| AppError::Internal {
        message: format!("Usage search task failed: {e}"),
    })?;
    let truncated = total_matches > limit;

    tracing::debug!(
        total_matches,
        returned = all_usages.len(),
        truncated,
        "usage results"
    );
    Ok(UsageSearchResponse {
        resolved_commit: resolved.resolved_commit,
        total_matches,
        truncated,
        usages: all_usages,
    })
}

// ============================================================================
// POST /v1/code/diff (AST-aware PR / Commit Diff)
// ============================================================================

/// Compare two Git refs (`base_ref` vs `head_ref`) and enrich every diff hunk with affected AST symbols.
///
/// For Bitbucket PRs set head_ref to pr:42 and omit base_ref. Start large reviews with include_patch=false. Pin git_ref to head_commit for additions or base_commit for deletions (use old_path if present). Narrow truncated diffs with path_glob, passing both returned SHAs as base_ref and head_ref. A head SHA alone compares against its parent.
#[utoipa::path(
    post,
    path = "/v1/code/diff",
    operation_id = "get_code_diff",
    tag = "Code Intelligence",
    request_body = DiffRequest,
    responses(
        (status = 200, description = "Structured diff enriched with affected AST symbols per hunk.", body = DiffResponse),
        (status = 400, description = "Invalid input parameters.", body = ErrorResponse),
        (status = 404, description = "Repository or Git ref not found.", body = ErrorResponse),
        (status = 503, description = "Disk budget exhausted.", body = ErrorResponse)
    )
)]
pub async fn get_code_diff(
    ToolState(state): ToolState,
    Json(req): Json<DiffRequest>,
) -> AppResult<Json<DiffResponse>> {
    Ok(Json(exec_code_diff(&state, req).await?))
}

async fn pr_snapshot(
    state: &AppState,
    target: &crate::models::RepoTarget,
    id: u64,
) -> AppResult<(crate::git::manager::ResolvedRepo, String)> {
    target.validate()?;
    let pr = state
        .bitbucket
        .get_pull_request(&target.project_key, &target.repo_slug, id, false, 0)
        .await?;
    state.repo_manager.resolve_pr_snapshot(target, &pr).await
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_code_diff(state: &AppState, req: DiffRequest) -> AppResult<DiffResponse> {
    let _timer = crate::timing::Timer::start("code_diff");
    let context_lines = req.context_lines.unwrap_or(3).min(10);
    let limit_files = req.limit_files.unwrap_or(50).clamp(1, 200);
    let glob_matcher = compile_optional_glob(req.path_glob.as_deref())?;

    let head_trimmed = req.head_ref.trim();
    let pr_id = parse_pr_shorthand(head_trimmed);
    let explicit_base = req
        .base_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let resolved = if let Some(base) = explicit_base {
        state
            .repo_manager
            .ensure_repo_and_resolve_pair(
                &req.project_key,
                &req.repo_slug,
                Some(&base),
                head_trimmed,
                pr_id.is_some(),
            )
            .await?
    } else if let Some(id) = pr_id.filter(|_| state.bitbucket.is_http_configured()) {
        let target = crate::models::RepoTarget {
            project_key: req.project_key.clone(),
            repo_slug: req.repo_slug.clone(),
            git_ref: Some(head_trimmed.to_owned()),
        };
        let (head, base) = pr_snapshot(state, &target, id).await?;
        head.into_diff(base, true).await?
    } else if ops::is_full_sha(head_trimmed) {
        // Single-commit diff: automatically compare `<sha>^` -> `<sha>`.
        state
            .repo_manager
            .ensure_repo_and_resolve_single_commit_diff(
                &req.project_key,
                &req.repo_slug,
                head_trimmed,
            )
            .await?
    } else {
        state
            .repo_manager
            .ensure_repo_and_resolve_pair(
                &req.project_key,
                &req.repo_slug,
                None,
                head_trimmed,
                pr_id.is_some(),
            )
            .await?
    };

    let raw_files = state
        .repo_manager
        .diff_commits(&resolved, context_lines, req.include_patch)
        .await?;

    let mut filtered: Vec<_> = raw_files
        .into_iter()
        .filter(|f| match_optional_glob(glob_matcher.as_ref(), &f.path))
        .collect();

    let total_files = filtered.len();
    let truncated = total_files > limit_files;
    filtered.truncate(limit_files);

    // Match deletions against the old path (also for renames) and additions
    // against the new path. Only retain metadata needed by the selected files.
    let mut scans = Vec::new();
    for (old, commit) in [
        (true, &resolved.base_commit),
        (false, &resolved.head_commit),
    ] {
        let wanted: Vec<_> = filtered
            .iter()
            .filter_map(|f| {
                if old && f.deletions > 0 {
                    Some(f.old_path.as_deref().unwrap_or(&f.path))
                } else if !old && f.additions > 0 {
                    Some(f.path.as_str())
                } else {
                    None
                }
            })
            .filter(|path| SupportedLanguage::from_path(path).is_ast_supported())
            .collect();
        if !wanted.is_empty() {
            let files = ops::list_tree_paths(&resolved.repo_path, commit, &wanted).await?;
            scans.extend(
                files
                    .into_iter()
                    .filter(|f| {
                        wanted.contains(&f.path.as_str())
                            && f.size_bytes
                                .is_none_or(|size| size <= state.config.max_file_bytes as u64)
                    })
                    .map(|file| (old, file)),
            );
        }
    }
    let (sides, entries): (Vec<_>, Vec<_>) = scans.into_iter().unzip();
    let (entries, missing) = ScanEntry::prepare(entries, &state.symbol_cache);
    let fetched_blobs = ops::read_blobs_batch(
        state.repo_manager.config(),
        &resolved.repo_path,
        &resolved.remote_url,
        &missing,
        state.config.max_file_bytes,
    )
    .await?;

    let cache = Arc::clone(&state.symbol_cache);
    let include_patch = req.include_patch;

    let files: Vec<DiffFileEntry> = tokio::task::spawn_blocking(move || {
        let mut base = HashMap::new();
        let mut head = HashMap::new();
        for (old, entry) in sides.into_iter().zip(entries) {
            let map = if old { &mut base } else { &mut head };
            map.insert(entry.file.path.clone(), entry);
        }
        filtered
            .into_par_iter()
            .map(|raw| {
                let before = base
                    .get(raw.old_path.as_ref().unwrap_or(&raw.path))
                    .and_then(|e| e.index(&cache, &fetched_blobs));
                let after = head
                    .get(&raw.path)
                    .and_then(|e| e.index(&cache, &fetched_blobs));
                let mut file_affected = Vec::new();
                let hunks: Vec<DiffHunk> = raw
                    .hunks
                    .into_iter()
                    .map(|h| {
                        let mut affected = Vec::new();
                        for (idx, changes) in
                            [(before.as_ref(), &h.removed), (after.as_ref(), &h.added)]
                        {
                            if let Some(index) = idx {
                                for &(start, end) in changes {
                                    affected.extend(search::find_symbols_overlapping_range(
                                        &index.symbols,
                                        start,
                                        end,
                                    ));
                                }
                            }
                        }
                        affected.sort();
                        affected.dedup();
                        file_affected.extend(affected.iter().cloned());
                        DiffHunk {
                            old_start: h.old_start,
                            old_lines: h.old_lines,
                            new_start: h.new_start,
                            new_lines: h.new_lines,
                            header: h.header,
                            affected_symbols: affected,
                            patch: if include_patch { Some(h.patch) } else { None },
                        }
                    })
                    .collect();

                file_affected.sort();
                file_affected.dedup();

                DiffFileEntry {
                    path: raw.path,
                    old_path: raw.old_path,
                    status: raw.status,
                    additions: raw.additions,
                    deletions: raw.deletions,
                    affected_symbols: file_affected,
                    hunks,
                }
            })
            .collect()
    })
    .await
    .map_err(|e| AppError::Internal {
        message: format!("Diff AST enrichment task failed: {e}"),
    })?;

    let total_additions = files.iter().map(|f| f.additions).sum();
    let total_deletions = files.iter().map(|f| f.deletions).sum();

    Ok(DiffResponse {
        base_commit: resolved.base_commit,
        head_commit: resolved.head_commit,
        total_files,
        truncated,
        total_additions,
        total_deletions,
        files,
    })
}

// ============================================================================
// POST /v1/code/history (Commit / File / AST Symbol History)
// ============================================================================

/// Inspect commit history for a repository, specific file, or exact AST symbol span (`git log -L`).
///
/// Pass path with symbol_name. Specify parameter types for overloaded Java methods. For PR-only history use git_ref=from_commit and base_ref=to_commit. Reuse the full resolved_commit SHA as git_ref across follow-up reads.
#[utoipa::path(
    post,
    path = "/v1/code/history",
    operation_id = "get_code_history",
    tag = "Code Intelligence",
    request_body = HistoryRequest,
    responses(
        (status = 200, description = "Commit history entries in reverse chronological order.", body = HistoryResponse),
        (status = 400, description = "Invalid input (e.g. symbol_name without path).", body = ErrorResponse),
        (status = 404, description = "Repository, ref, file path, or symbol not found.", body = ErrorResponse),
        (status = 503, description = "Disk budget exhausted.", body = ErrorResponse)
    )
)]
pub async fn get_code_history(
    ToolState(state): ToolState,
    Json(req): Json<HistoryRequest>,
) -> AppResult<Json<HistoryResponse>> {
    Ok(Json(exec_code_history(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_code_history(
    state: &AppState,
    req: HistoryRequest,
) -> AppResult<HistoryResponse> {
    let _timer = crate::timing::Timer::start("code_history");
    let limit = req.limit.unwrap_or(10).clamp(1, 50);

    let clean_path = match req.path.as_deref() {
        Some(p) if !p.trim().is_empty() => Some(validate_repo_path(p)?),
        _ => None,
    };

    if req.symbol_name.is_some() && clean_path.is_none() {
        return Err(AppError::invalid_input(
            "Field 'path' is required when 'symbol_name' is specified.",
        ));
    }

    let target = req.repo_target();
    let explicit = req
        .base_ref
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty());
    let auto_pr = req
        .git_ref
        .as_deref()
        .and_then(parse_pr_shorthand)
        .filter(|_| explicit.is_none() && state.bitbucket.is_http_configured());
    let (resolved, base_commit) = if let Some(id) = auto_pr {
        let (head, base) = pr_snapshot(state, &target, id).await?;
        (head, Some(base))
    } else {
        let head = state.repo_manager.ensure_repo_and_resolve(&target).await?;
        let base = match explicit {
            Some(base) => {
                crate::models::validate_git_ref(base)?;
                Some(
                    state
                        .repo_manager
                        .resolve_additional_ref(&req.project_key, &req.repo_slug, &head, base)
                        .await?,
                )
            }
            None => None,
        };
        (head, base)
    };

    let mut symbol_matched = None;
    let mut line_range = None;

    if let Some(ref path) = clean_path {
        let meta = match state.repo_manager.get_file_meta(&resolved, path).await? {
            Some(m) => m,
            None => {
                return Err(path_not_found_with_suggestions(state, &resolved, path).await);
            }
        };

        if let Some(ref sym_query) = req.symbol_name {
            let sym_query = sym_query.trim();
            if sym_query.is_empty() {
                return Err(AppError::invalid_input(
                    "Field 'symbol_name' must not be empty when provided.",
                ));
            }
            let index = if let Some(cached) = state.symbol_cache.get(&meta.blob_sha, &meta.path) {
                cached
            } else {
                let source = state.repo_manager.read_text_file(&resolved, &meta).await?;
                let path_clone = path.clone();
                let sha_clone = meta.blob_sha.clone();
                let cache = Arc::clone(&state.symbol_cache);
                tokio::task::spawn_blocking(move || {
                    cache.get_or_parse(&sha_clone, &path_clone, &source)
                })
                .await
                .map_err(|e| AppError::Internal {
                    message: format!("Symbol parsing task failed: {e}"),
                })?
            };

            match search::resolve_symbol(&index, sym_query)? {
                Some(sym) => {
                    symbol_matched = Some(sym.lookup_name());
                    line_range = Some((sym.start_line.max(1), sym.end_line.max(sym.start_line)));
                }
                None => {
                    let suggestions = search::suggest_symbols(&index.symbols, sym_query, 3);
                    return Err(AppError::SymbolNotFound {
                        message: format!("Symbol '{sym_query}' was not found in '{path}'."),
                        suggestion: if suggestions.is_empty() {
                            None
                        } else {
                            Some(format!("Did you mean: {}?", suggestions.join(", ")))
                        },
                    });
                }
            }
        }
    }

    let commits = state
        .repo_manager
        .log_commits(
            &resolved,
            base_commit.as_deref(),
            clean_path.as_deref(),
            line_range,
            limit,
        )
        .await?;

    Ok(HistoryResponse {
        resolved_commit: resolved.resolved_commit,
        path: clean_path,
        symbol_matched,
        commits,
    })
}

// ============================================================================
// POST /v1/code/dependents (Import Reverse-Index Discovery)
// ============================================================================

/// Find files whose import/use statements reference a target file, module, or symbol.
///
/// Import matching is heuristic. Includes C# using directives and Java/Kotlin imports. Use a SQL definition path, Java entity path or table query. Omit path_glob for cross-language results. Check JPA, JDBC, NATIVE_SQL and JPQL candidates against the declarations. Inspect READ and WRITE candidates in matched_imports. Try table.column, a Spring property key (including YAML and properties), or a Java type path for injection and implementation candidates. Verify candidates in source. Pass path for module context or query for token search. Use find_code_usages for dynamic references. Reuse the full resolved_commit SHA as git_ref across follow-up reads.
#[utoipa::path(
    post,
    path = "/v1/code/dependents",
    operation_id = "find_file_dependents",
    tag = "Code Intelligence",
    request_body = DependentsRequest,
    responses(
        (status = 200, description = "Files importing the target file, module, or symbol.", body = DependentsResponse),
        (status = 400, description = "Missing both path and query, or invalid glob.", body = ErrorResponse),
        (status = 404, description = "Repository, ref, or target path not found.", body = ErrorResponse),
        (status = 503, description = "Disk budget exhausted.", body = ErrorResponse)
    )
)]
pub async fn find_file_dependents(
    ToolState(state): ToolState,
    Json(req): Json<DependentsRequest>,
) -> AppResult<Json<DependentsResponse>> {
    Ok(Json(exec_find_file_dependents(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_find_file_dependents(
    state: &AppState,
    req: DependentsRequest,
) -> AppResult<DependentsResponse> {
    let _timer = crate::timing::Timer::start("find_file_dependents");
    let target_path = match req.path.as_deref() {
        Some(p) if !p.trim().is_empty() => Some(validate_repo_path(p)?),
        _ => None,
    };
    let explicit_query = req
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if target_path.is_none() && explicit_query.is_none() {
        return Err(AppError::invalid_input(
            "At least one of 'path' or 'query' must be provided.",
        ));
    }

    let limit = req.limit.unwrap_or(50).clamp(1, 200);
    let glob_matcher = compile_optional_glob(req.path_glob.as_deref())?;

    let resolved = state
        .repo_manager
        .ensure_repo_and_resolve(&req.repo_target())
        .await?;

    let mut tokens = Vec::new();
    let mut target = None;
    let mut target_index = None;
    let mut incomplete = false;
    if let Some(q) = &explicit_query {
        tokens.push(q.clone());
    }

    if let Some(ref p) = target_path {
        let meta = match state.repo_manager.get_file_meta(&resolved, p).await? {
            Some(m) => m,
            None => {
                return Err(path_not_found_with_suggestions(state, &resolved, p).await);
            }
        };
        let index = if let Some(cached) = state.symbol_cache.get(&meta.blob_sha, &meta.path) {
            cached
        } else {
            let source = state.repo_manager.read_text_file(&resolved, &meta).await?;
            let path_clone = p.clone();
            let sha_clone = meta.blob_sha.clone();
            let cache = Arc::clone(&state.symbol_cache);
            tokio::task::spawn_blocking(move || {
                cache.get_or_parse(&sha_clone, &path_clone, &source)
            })
            .await
            .map_err(|e| AppError::Internal {
                message: format!("Target file parse failed: {e}"),
            })?
        };
        target = Some(Target::new(p, &index));
        let derived = if SupportedLanguage::from_path(p) == SupportedLanguage::Sql {
            incomplete = index.incomplete;
            index
                .symbols
                .iter()
                .filter(|s| s.kind == crate::models::SymbolKind::Struct)
                .map(|s| s.qualified_name.clone())
                .collect()
        } else {
            search::derive_import_tokens(p, &index.symbols)
        };
        target_index = Some(index);
        for tok in derived {
            if !tokens.contains(&tok) {
                tokens.push(tok);
            }
        }
    }

    let max_bytes = state.config.max_file_bytes as u64;
    let entries = state.repo_manager.full_tree(&resolved).await?;

    // A Java result glob may exclude the entity file needed to resolve JPQL.
    let entries_need_mappings = glob_matcher.is_some()
        && entries.iter().any(|e| {
            e.path.ends_with(".java") && match_optional_glob(glob_matcher.as_ref(), &e.path)
        });
    let candidate_entries: Vec<_> = entries
        .iter()
        .filter(|e| {
            if target_path.as_deref() == Some(e.path.as_str()) {
                return false;
            }
            let lang = SupportedLanguage::from_path(&e.path);
            (lang.supports_imports()
                || (explicit_query.is_some()
                    && matches!(
                        lang,
                        SupportedLanguage::Yaml | SupportedLanguage::Properties
                    )))
                && (explicit_query.is_some() || target.as_ref().is_none_or(|t| t.can_import(lang)))
                && e.size_bytes.map(|s| s <= max_bytes).unwrap_or(true)
                && (match_optional_glob(glob_matcher.as_ref(), &e.path)
                    || (lang == SupportedLanguage::Java
                        && glob_matcher.is_some()
                        && entries_need_mappings))
        })
        .cloned()
        .collect();

    let (candidate_entries, missing_shas) =
        ScanEntry::prepare(candidate_entries, &state.symbol_cache);
    let fetched_blobs = state
        .repo_manager
        .read_blobs_batch(&resolved, &missing_shas)
        .await?;

    let cache = Arc::clone(&state.symbol_cache);
    let tokens_clone = tokens.clone();

    let (mut dependents, partial) = tokio::task::spawn_blocking(move || {
        use std::sync::atomic::{AtomicBool, Ordering};
        let partial = AtomicBool::new(false);
        let _scan = crate::timing::Timer::start("dependents.scan");
        let indexed: Vec<_> = candidate_entries
            .par_iter()
            .filter_map(|item| Some((&item.file, item.index(&cache, &fetched_blobs)?)))
            .collect();
        let mut catalog = EntityCatalog::default();
        if let Some(idx) = &target_index {
            catalog.add(idx)
        }
        for (_, idx) in &indexed {
            catalog.add(idx)
        }
        let files: Vec<DependentFile> = indexed
            .par_iter()
            .filter_map(|(entry, index)| {
                if !match_optional_glob(glob_matcher.as_ref(), &entry.path) {
                    return None;
                }
                if index.config_keys.len() > 2048
                    || index.sql_refs.len() > 4096
                    || index
                        .java
                        .as_ref()
                        .and_then(|j| j.spring.as_ref())
                        .is_some_and(|f| f.partial)
                    || (index.incomplete && matches!(index.language.as_str(), "sql" | "yaml"))
                    || index
                        .java
                        .as_ref()
                        .and_then(|j| j.persistence.as_ref())
                        .is_some_and(|f| f.partial)
                {
                    partial.store(true, Ordering::Relaxed);
                }
                let mut matched_imports = matched_imports(
                    &entry.path,
                    index,
                    target.as_ref(),
                    explicit_query.as_deref(),
                    &tokens_clone,
                );

                for label in catalog.matches(
                    index,
                    target.as_ref(),
                    explicit_query.as_deref(),
                    &tokens_clone,
                ) {
                    if !matched_imports.contains(&label) {
                        matched_imports.push(label)
                    }
                }
                if matched_imports.len() > 64 && matches!(index.language.as_str(), "java" | "sql") {
                    matched_imports.truncate(64);
                    partial.store(true, Ordering::Relaxed);
                }
                if matched_imports.is_empty() {
                    None
                } else {
                    Some(DependentFile {
                        path: entry.path.clone(),
                        matched_imports,
                    })
                }
            })
            .collect();
        (files, partial.into_inner())
    })
    .await
    .map_err(|e| AppError::Internal {
        message: format!("Dependents scan failed: {e}"),
    })?;

    dependents.sort_by(|a, b| a.path.cmp(&b.path));
    let total_dependents = dependents.len();
    let truncated = incomplete || partial || total_dependents > limit;
    dependents.truncate(limit);

    Ok(DependentsResponse {
        resolved_commit: resolved.resolved_commit,
        matched_tokens: tokens,
        total_dependents,
        truncated,
        dependents,
    })
}

// ============================================================================
// Shared Helpers
// ============================================================================

async fn resolve_read_slice(
    symbol_cache: &Arc<crate::analysis::SymbolCache>,
    blob_sha: &str,
    path: &str,
    file: &search::IndexedSource<'_>,
    symbol_name: Option<&str>,
    start_line_opt: Option<usize>,
    end_line_opt: Option<usize>,
) -> AppResult<(Option<String>, usize, usize, usize, String)> {
    let total_lines = file.len();
    let source = file.source.as_ref();

    let (symbol_matched, start_line, end_line) = if let Some(sym_query) = symbol_name {
        let sym_query = sym_query.trim();
        if sym_query.is_empty() {
            return Err(AppError::invalid_input(
                "Field 'symbol_name' must not be empty when provided.",
            ));
        }

        let index = if let Some(cached) = symbol_cache.get(blob_sha, path) {
            cached
        } else {
            let path_clone = path.to_string();
            let sha_clone = blob_sha.to_string();
            let source_clone = source.to_string();
            let cache = Arc::clone(symbol_cache);
            tokio::task::spawn_blocking(move || {
                cache.get_or_parse(&sha_clone, &path_clone, &source_clone)
            })
            .await
            .map_err(|e| AppError::Internal {
                message: format!("Symbol parsing task failed: {e}"),
            })?
        };

        match search::resolve_symbol(&index, sym_query)? {
            Some(sym) => {
                let start = sym.start_line.max(1);
                let end = sym
                    .end_line
                    .min(start.saturating_add(MAX_READ_LINES - 1))
                    .max(start);
                (Some(sym.lookup_name()), start, end)
            }
            None => {
                let suggestions = search::suggest_symbols(&index.symbols, sym_query, 3);
                let suggestion = if suggestions.is_empty() {
                    Some(
                        "Use get_file_outline (POST /v1/code/outline) at the same git_ref, then retry by signature or line range."
                            .to_string(),
                    )
                } else {
                    Some(format!("Did you mean: {}?", suggestions.join(", ")))
                };
                return Err(AppError::SymbolNotFound {
                    message: format!("Symbol '{sym_query}' was not found in '{path}'."),
                    suggestion,
                });
            }
        }
    } else {
        let start = start_line_opt.unwrap_or(1);
        if start == 0 {
            return Err(AppError::invalid_input(
                "Field 'start_line' is 1-based and must be >= 1.",
            ));
        }
        let requested_end = end_line_opt.unwrap_or(start.saturating_add(MAX_READ_LINES - 1));
        if requested_end < start {
            return Err(AppError::invalid_input(format!(
                "Field 'end_line' ({requested_end}) must be >= 'start_line' ({start})."
            )));
        }
        let capped_end = requested_end
            .min(start.saturating_add(MAX_READ_LINES - 1))
            .min(total_lines.max(1));
        (None, start.min(total_lines.max(1)), capped_end)
    };

    let content = file.render(start_line, end_line);
    Ok((symbol_matched, start_line, end_line, total_lines, content))
}

struct OptionalGlob {
    matcher: GlobMatcher,
    match_basename_only: bool,
}

fn compile_optional_glob(pattern: Option<&str>) -> AppResult<Option<OptionalGlob>> {
    let Some(raw) = pattern.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let glob = Glob::new(raw).map_err(|e| AppError::InvalidInput {
        message: format!("Invalid glob pattern '{raw}': {e}"),
        suggestion: Some("Use standard glob syntax such as '*.java' or 'src/**/*.rs'.".to_string()),
    })?;
    Ok(Some(OptionalGlob {
        matcher: glob.compile_matcher(),
        match_basename_only: !raw.contains('/'),
    }))
}

fn match_optional_glob(glob: Option<&OptionalGlob>, path: &str) -> bool {
    let Some(g) = glob else {
        return true;
    };
    if g.matcher.is_match(path) {
        return true;
    }
    if g.match_basename_only {
        if let Some(base) = path.rsplit('/').next() {
            return g.matcher.is_match(base);
        }
    }
    false
}

async fn path_not_found_with_suggestions(
    state: &AppState,
    resolved: &crate::git::manager::ResolvedRepo,
    requested_path: &str,
) -> AppError {
    let suggestion = match state.repo_manager.list_tree(resolved, None).await {
        Ok(entries) => {
            let paths: Vec<String> = entries.into_iter().map(|e| e.path).collect();
            let closest = search::suggest_paths(&paths, requested_path, 3);
            if closest.is_empty() {
                None
            } else {
                Some(format!("Did you mean: {}?", closest.join(", ")))
            }
        }
        Err(_) => None,
    };

    AppError::PathNotFound {
        message: format!(
            "File '{requested_path}' was not found at commit '{}'.",
            resolved.resolved_commit
        ),
        suggestion,
    }
}

fn parse_pr_shorthand(raw: &str) -> Option<u64> {
    raw.trim()
        .strip_prefix("pr:")
        .and_then(|id| id.parse::<u64>().ok())
}

// ============================================================================
// Phase 2: Bitbucket DC Discovery & Pull Request Endpoints
// ============================================================================

/// List accessible Bitbucket Data Center projects (with optional name filter).
#[utoipa::path(
    post,
    path = "/v1/scm/projects",
    operation_id = "list_projects",
    tag = "Bitbucket SCM & Pull Requests",
    request_body = ListProjectsRequest,
    responses(
        (status = 200, description = "Compact list of accessible projects.", body = ListProjectsResponse),
        (status = 502, description = "Upstream Bitbucket REST API error.", body = ErrorResponse)
    )
)]
pub async fn list_projects(
    ToolState(state): ToolState,
    Json(req): Json<ListProjectsRequest>,
) -> AppResult<Json<ListProjectsResponse>> {
    Ok(Json(exec_list_projects(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_list_projects(
    state: &AppState,
    req: ListProjectsRequest,
) -> AppResult<ListProjectsResponse> {
    let _timer = crate::timing::Timer::start("list_projects");
    let limit = req.limit.unwrap_or(25).clamp(1, 100);
    state
        .bitbucket
        .list_projects(req.name_filter.as_deref(), limit)
        .await
}

/// List repositories in a Bitbucket project (or across all accessible projects).
#[utoipa::path(
    post,
    path = "/v1/scm/repos",
    operation_id = "list_repositories",
    tag = "Bitbucket SCM & Pull Requests",
    request_body = ListRepositoriesRequest,
    responses(
        (status = 200, description = "Compact list of repositories.", body = ListRepositoriesResponse),
        (status = 400, description = "Invalid project_key.", body = ErrorResponse),
        (status = 502, description = "Upstream Bitbucket REST API error.", body = ErrorResponse)
    )
)]
pub async fn list_repositories(
    ToolState(state): ToolState,
    Json(req): Json<ListRepositoriesRequest>,
) -> AppResult<Json<ListRepositoriesResponse>> {
    Ok(Json(exec_list_repositories(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_list_repositories(
    state: &AppState,
    req: ListRepositoriesRequest,
) -> AppResult<ListRepositoriesResponse> {
    let _timer = crate::timing::Timer::start("list_repositories");
    let project_key = req
        .project_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(p) = project_key {
        validate_identifier(p, "project_key")?;
    }
    let limit = req.limit.unwrap_or(25).clamp(1, 100);
    state
        .bitbucket
        .list_repositories(project_key, req.name_filter.as_deref(), limit)
        .await
}

/// List branches of a Bitbucket repository without cloning it to disk.
///
/// Use the selected branch’s latest_commit SHA as git_ref for consistent reads.
#[utoipa::path(
    post,
    path = "/v1/scm/branches",
    operation_id = "list_branches",
    tag = "Bitbucket SCM & Pull Requests",
    request_body = ListBranchesRequest,
    responses(
        (status = 200, description = "Compact list of repository branches.", body = ListBranchesResponse),
        (status = 400, description = "Invalid project_key or repo_slug.", body = ErrorResponse),
        (status = 404, description = "Repository not found.", body = ErrorResponse),
        (status = 502, description = "Upstream Bitbucket REST API error.", body = ErrorResponse)
    )
)]
pub async fn list_branches(
    ToolState(state): ToolState,
    Json(req): Json<ListBranchesRequest>,
) -> AppResult<Json<ListBranchesResponse>> {
    Ok(Json(exec_list_branches(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_list_branches(
    state: &AppState,
    req: ListBranchesRequest,
) -> AppResult<ListBranchesResponse> {
    let _timer = crate::timing::Timer::start("list_branches");
    validate_identifier(&req.project_key, "project_key")?;
    validate_identifier(&req.repo_slug, "repo_slug")?;
    let limit = req.limit.unwrap_or(30).clamp(1, 100);
    state
        .bitbucket
        .list_branches(
            &req.project_key,
            &req.repo_slug,
            req.filter.as_deref(),
            limit,
        )
        .await
}

/// List pull requests for a Bitbucket repository (token-trimmed summary).
#[utoipa::path(
    post,
    path = "/v1/pr/list",
    operation_id = "list_pull_requests",
    tag = "Bitbucket SCM & Pull Requests",
    request_body = ListPullRequestsRequest,
    responses(
        (status = 200, description = "Compact list of pull requests.", body = ListPullRequestsResponse),
        (status = 400, description = "Invalid input.", body = ErrorResponse),
        (status = 404, description = "Repository not found.", body = ErrorResponse),
        (status = 502, description = "Upstream Bitbucket REST API error.", body = ErrorResponse)
    )
)]
pub async fn list_pull_requests(
    ToolState(state): ToolState,
    Json(req): Json<ListPullRequestsRequest>,
) -> AppResult<Json<ListPullRequestsResponse>> {
    Ok(Json(exec_list_pull_requests(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_list_pull_requests(
    state: &AppState,
    req: ListPullRequestsRequest,
) -> AppResult<ListPullRequestsResponse> {
    let _timer = crate::timing::Timer::start("list_pull_requests");
    validate_identifier(&req.project_key, "project_key")?;
    validate_identifier(&req.repo_slug, "repo_slug")?;
    let limit = req.limit.unwrap_or(20).clamp(1, 100);
    state
        .bitbucket
        .list_pull_requests(&req.project_key, &req.repo_slug, req.state, limit)
        .await
}

/// Fetch pull request metadata (title, description, source/target refs, reviewers) and optional filtered review comments.
///
/// Compare from_commit with the diff head_commit before reviewing. If they match, pin git_ref to that SHA for source reads. Otherwise refresh the PR and diff. Comments may be incomplete at comments_limit.
#[utoipa::path(
    post,
    path = "/v1/pr/get",
    operation_id = "get_pull_request",
    tag = "Bitbucket SCM & Pull Requests",
    request_body = GetPullRequestRequest,
    responses(
        (status = 200, description = "Pull request metadata and optional filtered review comments.", body = GetPullRequestResponse),
        (status = 400, description = "Invalid input.", body = ErrorResponse),
        (status = 404, description = "Repository or pull request not found.", body = ErrorResponse),
        (status = 502, description = "Upstream Bitbucket REST API error.", body = ErrorResponse)
    )
)]
pub async fn get_pull_request(
    ToolState(state): ToolState,
    Json(req): Json<GetPullRequestRequest>,
) -> AppResult<Json<GetPullRequestResponse>> {
    Ok(Json(exec_get_pull_request(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_get_pull_request(
    state: &AppState,
    req: GetPullRequestRequest,
) -> AppResult<GetPullRequestResponse> {
    let _timer = crate::timing::Timer::start("get_pull_request");
    validate_identifier(&req.project_key, "project_key")?;
    validate_identifier(&req.repo_slug, "repo_slug")?;
    let comments_limit = req.comments_limit.unwrap_or(30).clamp(1, 100);
    state
        .bitbucket
        .get_pull_request(
            &req.project_key,
            &req.repo_slug,
            req.pr_id,
            req.include_comments,
            comments_limit,
        )
        .await
}

/// Post a general, reply, or inline file/line comment on a Bitbucket pull request (requires `ENABLE_WRITE_TOOLS=true`).
///
/// Post only on explicit request after checking existing feedback and verifying the current PR head. Supply path for inline lines.
#[utoipa::path(
    post,
    path = "/v1/pr/comment",
    operation_id = "add_pull_request_comment",
    tag = "Bitbucket SCM & Pull Requests",
    request_body = AddPrCommentRequest,
    responses(
        (status = 200, description = "Comment posted successfully.", body = AddPrCommentResponse),
        (status = 400, description = "Invalid input.", body = ErrorResponse),
        (status = 403, description = "Write tools are disabled (set ENABLE_WRITE_TOOLS=true).", body = ErrorResponse),
        (status = 404, description = "Repository or pull request not found.", body = ErrorResponse),
        (status = 502, description = "Upstream Bitbucket REST API error.", body = ErrorResponse)
    )
)]
pub async fn add_pull_request_comment(
    ToolState(state): ToolState,
    Json(req): Json<AddPrCommentRequest>,
) -> AppResult<Json<AddPrCommentResponse>> {
    Ok(Json(exec_add_pull_request_comment(&state, req).await?))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn exec_add_pull_request_comment(
    state: &AppState,
    mut req: AddPrCommentRequest,
) -> AppResult<AddPrCommentResponse> {
    let _timer = crate::timing::Timer::start("add_pull_request_comment");
    if !state.config.enable_write_tools {
        return Err(AppError::WriteToolsDisabled {
            message: "Write tool 'add_pull_request_comment' is disabled on this server instance."
                .to_string(),
            suggestion: Some(
                "Present the proposed comment to the user. Do not retry while writes are disabled."
                    .to_string(),
            ),
        });
    }
    validate_identifier(&req.project_key, "project_key")?;
    validate_identifier(&req.repo_slug, "repo_slug")?;
    if req.text.trim().is_empty() {
        return Err(AppError::invalid_input("Field 'text' must not be empty."));
    }
    if req.line.is_some() && req.path.is_none() {
        return Err(AppError::invalid_input(
            "Field 'path' is required when 'line' is specified for an inline comment.",
        ));
    }
    if let Some(ref p) = req.path {
        req.path = Some(validate_repo_path(p)?);
    }
    state.bitbucket.add_pull_request_comment(&req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_scan_keeps_hits_after_cache_is_replaced() {
        let cache = SymbolCache::new(1);
        let file = ops::TreeEntry {
            path: "a.rs".into(),
            blob_sha: "abc".into(),
            size_bytes: None,
        };
        cache.get_or_parse("abc", "a.rs", "fn charge() {}");
        let (items, missing) = ScanEntry::prepare(vec![file], &cache);
        assert!(missing.is_empty());
        drop(cache);
        let index = items[0]
            .index(&SymbolCache::new(1), &HashMap::new())
            .unwrap();
        assert_eq!(index.symbols[0].name, "charge");
    }
}
