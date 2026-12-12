use std::path::Path;

/// Languages supported by the built-in Tree-sitter grammars, plus a plain-text fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SupportedLanguage {
    Java,
    Go,
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    PlainText,
}

impl SupportedLanguage {
    /// Detect language from a repository-relative file path extension.
    pub fn from_path(path: &str) -> Self {
        let ext = Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());

        match ext.as_deref() {
            Some("java") => Self::Java,
            Some("go") => Self::Go,
            Some("rs") => Self::Rust,
            Some("ts" | "mts" | "cts") => Self::TypeScript,
            Some("tsx") => Self::Tsx,
            Some("js" | "jsx" | "mjs" | "cjs") => Self::JavaScript,
            Some("py" | "pyi") => Self::Python,
            _ => Self::PlainText,
        }
    }

    /// Canonical lowercase language identifier returned in API responses.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Java => "java",
            Self::Go => "go",
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::JavaScript => "javascript",
            Self::Python => "python",
            Self::PlainText => "text",
        }
    }

    /// Returns true if Tree-sitter structural analysis is supported for this language.
    pub fn is_ast_supported(&self) -> bool {
        !matches!(self, Self::PlainText)
    }

    /// Returns the compiled Tree-sitter grammar for this language, if supported.
    pub fn ts_language(&self) -> Option<tree_sitter::Language> {
        match self {
            Self::Java => Some(tree_sitter_java::LANGUAGE.into()),
            Self::Go => Some(tree_sitter_go::LANGUAGE.into()),
            Self::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
            Self::TypeScript => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
            Self::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
            Self::JavaScript => Some(tree_sitter_javascript::LANGUAGE.into()),
            Self::Python => Some(tree_sitter_python::LANGUAGE.into()),
            Self::PlainText => None,
        }
    }
}
