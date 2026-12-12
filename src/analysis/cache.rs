use std::sync::Arc;

use moka::sync::Cache;

use super::languages::SupportedLanguage;
use super::outline::{self, ParsedFileIndex};

/// Identical bytes can have different grammars (including plain text).
pub struct SymbolCache {
    inner: Cache<(String, SupportedLanguage), Arc<ParsedFileIndex>>,
}

impl SymbolCache {
    pub fn new(max_entries: u64) -> Self {
        Self {
            inner: Cache::builder().max_capacity(max_entries).build(),
        }
    }

    pub fn get(&self, blob_sha: &str, path: &str) -> Option<Arc<ParsedFileIndex>> {
        self.inner
            .get(&(blob_sha.to_owned(), SupportedLanguage::from_path(path)))
    }

    /// A filtered usage scan already needs a syntax tree. Reuse it on a cache miss.
    pub(super) fn index_tree(
        &self,
        sha: &str,
        lang: SupportedLanguage,
        source: &str,
        tree: Option<&tree_sitter::Tree>,
    ) -> Arc<ParsedFileIndex> {
        self.inner.get_with((sha.to_owned(), lang), || {
            Arc::new(outline::index_tree(lang, source, tree))
        })
    }

    pub fn get_or_parse(&self, blob_sha: &str, path: &str, source: &str) -> Arc<ParsedFileIndex> {
        self.inner.get_with(
            (blob_sha.to_owned(), SupportedLanguage::from_path(path)),
            || Arc::new(outline::parse_file_index(path, source)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_parses_share_one_result_per_grammar() {
        let cache = Arc::new(SymbolCache::new(10));
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let source = "fn charge() {}";
        assert!(cache
            .get_or_parse("abc", "a.txt", source)
            .symbols
            .is_empty());
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (cache, barrier) = (cache.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    cache.get_or_parse("abc", "a.rs", source)
                })
            })
            .collect();
        let shared: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(shared[0].symbols[0].name, "charge");
        assert!(shared.iter().all(|idx| Arc::ptr_eq(idx, &shared[0])));
    }
}
