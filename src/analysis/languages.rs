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
    CSharp,
    Kotlin,
    Yaml,
    Xml,
    Sql,
    Properties,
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
            Some("cs") => Self::CSharp,
            Some("kt" | "kts") => Self::Kotlin,
            Some("yaml" | "yml") => Self::Yaml,
            Some("xml" | "csproj" | "props" | "targets" | "wsdl") => Self::Xml,
            Some("properties") => Self::Properties,
            Some("sql") => Self::Sql,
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
            Self::CSharp => "csharp",
            Self::Kotlin => "kotlin",
            Self::Yaml => "yaml",
            Self::Xml => "xml",
            Self::Sql => "sql",
            Self::PlainText | Self::Properties => "text",
        }
    }

    /// Returns true if Tree-sitter structural analysis is supported for this language.
    pub fn is_ast_supported(&self) -> bool {
        !matches!(self, Self::PlainText | Self::Properties)
    }

    pub fn supports_calls(self) -> bool {
        self.is_ast_supported() && !matches!(self, Self::Yaml | Self::Xml | Self::Sql)
    }

    pub fn supports_imports(self) -> bool {
        !matches!(
            self,
            Self::PlainText | Self::Properties | Self::Yaml | Self::Xml
        )
    }

    // Tolerant indexing must not turn unsupported syntax into a push rejection.
    pub fn validates_edits(self) -> bool {
        matches!(
            self,
            Self::Java
                | Self::Go
                | Self::Rust
                | Self::JavaScript
                | Self::TypeScript
                | Self::Tsx
                | Self::Python
        )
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
            Self::CSharp => Some(tree_sitter_c_sharp::LANGUAGE.into()),
            Self::Kotlin => Some(tree_sitter_kotlin_ng::LANGUAGE.into()),
            Self::Yaml => Some(tree_sitter_yaml::LANGUAGE.into()),
            Self::Xml => Some(tree_sitter_xml::LANGUAGE_XML.into()),
            Self::Sql => Some(tree_sitter_sequel::LANGUAGE.into()),
            Self::PlainText | Self::Properties => None,
        }
    }
}
