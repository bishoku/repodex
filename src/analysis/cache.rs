use std::sync::Arc;

use moka::sync::Cache;

use crate::analysis::outline::{self, ParsedFileIndex};

/// Bounded in-memory LRU cache mapping Git `blob_sha` -> compact `ParsedFileIndex`.
///
/// Keying by `blob_sha` ensures unchanged files across branches/commits are parsed at most once,
/// while raw Tree-sitter `Tree` objects are dropped immediately after extraction.
pub struct SymbolCache {
    inner: Cache<String, Arc<ParsedFileIndex>>,
}

impl SymbolCache {
    pub fn new(max_entries: u64) -> Self {
        Self {
            inner: Cache::builder().max_capacity(max_entries).build(),
        }
    }

    /// Look up a cached `ParsedFileIndex` by `blob_sha` without reading the blob.
    pub fn get(&self, blob_sha: &str) -> Option<Arc<ParsedFileIndex>> {
        self.inner.get(blob_sha)
    }

    /// Return the cached `ParsedFileIndex` for `blob_sha`, or parse `source` and cache it.
    pub fn get_or_parse(&self, blob_sha: &str, path: &str, source: &str) -> Arc<ParsedFileIndex> {
        if let Some(cached) = self.inner.get(blob_sha) {
            return cached;
        }
        let parsed = Arc::new(outline::parse_file_index(path, source));
        self.inner.insert(blob_sha.to_string(), Arc::clone(&parsed));
        parsed
    }
}
