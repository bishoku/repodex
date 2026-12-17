use std::env;
use std::fmt;
use std::path::PathBuf;

/// Authentication scheme used when passing `GIT_AUTH_TOKEN` to upstream Git HTTP servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitAuthScheme {
    Bearer,
    Basic,
}

impl GitAuthScheme {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "bearer" => Ok(Self::Bearer),
            "basic" => Ok(Self::Basic),
            other => Err(format!(
                "Invalid GIT_AUTH_SCHEME '{other}': expected 'bearer' or 'basic'"
            )),
        }
    }
}

/// Application configuration loaded from environment variables.
#[derive(Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub git_base_url: String,
    /// Optional separate base URL for Bitbucket DC REST API (defaults to `git_base_url`).
    pub bitbucket_api_base_url: Option<String>,
    pub git_url_template: String,
    pub git_headers: Option<GitHeaders>,
    pub git_user_name: String,
    pub git_user_email: String,
    pub git_auth_token: Option<String>,
    pub git_auth_scheme: GitAuthScheme,
    pub git_ssl_cainfo: Option<PathBuf>,
    pub data_dir: PathBuf,
    pub max_disk_budget_bytes: u64,
    pub idle_eviction_seconds: u64,
    pub sync_ttl_seconds: u64,
    pub max_file_bytes: usize,
    pub symbol_cache_max_entries: u64,
    pub api_auth_token: Option<String>,
    /// Enable PR comments via `add_pull_request_comment` (default: `false`).
    pub enable_write_tools: bool,
    pub enable_code_contribution: bool,
    pub code_contribution_branch_prefix: String,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("git_base_url", &self.git_base_url)
            .field("bitbucket_api_base_url", &self.bitbucket_api_base_url)
            .field("git_url_template", &self.git_url_template)
            .field(
                "git_auth_token",
                &self.git_auth_token.as_ref().map(|_| "<redacted>"),
            )
            .field("git_auth_scheme", &self.git_auth_scheme)
            .field("git_ssl_cainfo", &self.git_ssl_cainfo)
            .field("data_dir", &self.data_dir)
            .field("max_disk_budget_bytes", &self.max_disk_budget_bytes)
            .field("idle_eviction_seconds", &self.idle_eviction_seconds)
            .field("sync_ttl_seconds", &self.sync_ttl_seconds)
            .field("max_file_bytes", &self.max_file_bytes)
            .field("symbol_cache_max_entries", &self.symbol_cache_max_entries)
            .field(
                "api_auth_token",
                &self.api_auth_token.as_ref().map(|_| "<redacted>"),
            )
            .field("enable_write_tools", &self.enable_write_tools)
            .finish()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: 8080,
            git_base_url: "https://bitbucket.example.com".to_string(),
            bitbucket_api_base_url: None,
            git_url_template: "{base_url}/scm/{project}/{repo}.git".to_string(),
            git_headers: None,
            git_user_name: "Repodex Agent".into(),
            git_user_email: "repodex@localhost".into(),
            git_auth_token: None,
            git_auth_scheme: GitAuthScheme::Bearer,
            git_ssl_cainfo: None,
            data_dir: PathBuf::from("./data/repos"),
            max_disk_budget_bytes: 5_368_709_120, // 5 GiB
            idle_eviction_seconds: 1800,          // 30 minutes
            sync_ttl_seconds: 30,
            max_file_bytes: 524_288, // 512 KiB
            symbol_cache_max_entries: 20_000,
            api_auth_token: None,
            enable_write_tools: false,
            enable_code_contribution: false,
            code_contribution_branch_prefix: "repodex/".into(),
        }
    }
}

impl Config {
    pub(crate) fn set_identity(&mut self, name: String, email: String) -> Result<(), String> {
        if name.is_empty() || name.contains(['<', '>']) || name.chars().any(char::is_control) {
            return Err("Invalid GIT_USER_NAME. Use a plain display name.".into());
        }
        if email.contains(['<', '>'])
            || email.chars().any(|c| c.is_control() || c.is_whitespace())
            || !email.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty() && !domain.is_empty() && !domain.contains('@')
            })
        {
            return Err("Invalid GIT_USER_EMAIL. Use a plain email address.".into());
        }
        self.git_user_name = name;
        self.git_user_email = email;
        Ok(())
    }

    /// Load configuration from environment variables with sane defaults.
    pub fn from_env() -> Result<Self, String> {
        let mut cfg = Self::default();

        if let Some(v) = non_empty_env("REPODEX_HOST") {
            cfg.host = v;
        }
        if let Some(v) = non_empty_env("REPODEX_PORT") {
            cfg.port = v
                .parse()
                .map_err(|e| format!("Invalid REPODEX_PORT '{v}': {e}"))?;
        }
        if let Some(v) = non_empty_env("GIT_BASE_URL") {
            cfg.git_base_url = v.trim_end_matches('/').to_string();
        }
        cfg.bitbucket_api_base_url =
            non_empty_env("BITBUCKET_API_BASE_URL").map(|v| v.trim_end_matches('/').to_string());
        if let Some(v) = non_empty_env("GIT_URL_TEMPLATE") {
            cfg.git_url_template = v;
        }
        cfg.git_headers = GitHeaders::parse([
            non_empty_env("GIT_AUTH_TOKEN_HEADER"),
            non_empty_env("GIT_USER_NAME_HEADER"),
            non_empty_env("GIT_USER_EMAIL_HEADER"),
        ])?;
        if cfg.git_headers.is_none() {
            cfg.set_identity(
                non_empty_env("GIT_USER_NAME").unwrap_or_else(|| cfg.git_user_name.clone()),
                non_empty_env("GIT_USER_EMAIL").unwrap_or_else(|| cfg.git_user_email.clone()),
            )?;
            cfg.git_auth_token = non_empty_env("GIT_AUTH_TOKEN");
        }
        if let Some(v) = non_empty_env("GIT_AUTH_SCHEME") {
            cfg.git_auth_scheme = GitAuthScheme::parse(&v)?;
        }
        cfg.git_ssl_cainfo = non_empty_env("GIT_SSL_CAINFO").map(PathBuf::from);
        if let Some(v) = non_empty_env("DATA_DIR") {
            cfg.data_dir = PathBuf::from(v);
        }
        if let Some(v) = non_empty_env("MAX_DISK_BUDGET_BYTES") {
            cfg.max_disk_budget_bytes = v
                .parse()
                .map_err(|e| format!("Invalid MAX_DISK_BUDGET_BYTES '{v}': {e}"))?;
        }
        if let Some(v) = non_empty_env("IDLE_EVICTION_SECONDS") {
            cfg.idle_eviction_seconds = v
                .parse()
                .map_err(|e| format!("Invalid IDLE_EVICTION_SECONDS '{v}': {e}"))?;
        }
        if let Some(v) = non_empty_env("SYNC_TTL_SECONDS") {
            cfg.sync_ttl_seconds = v
                .parse()
                .map_err(|e| format!("Invalid SYNC_TTL_SECONDS '{v}': {e}"))?;
        }
        if let Some(v) = non_empty_env("MAX_FILE_BYTES") {
            cfg.max_file_bytes = v
                .parse()
                .map_err(|e| format!("Invalid MAX_FILE_BYTES '{v}': {e}"))?;
        }
        if let Some(v) = non_empty_env("SYMBOL_CACHE_MAX_ENTRIES") {
            cfg.symbol_cache_max_entries = v
                .parse()
                .map_err(|e| format!("Invalid SYMBOL_CACHE_MAX_ENTRIES '{v}': {e}"))?;
        }
        cfg.api_auth_token = non_empty_env("API_AUTH_TOKEN");
        if let Some(v) = non_empty_env("ENABLE_WRITE_TOOLS") {
            cfg.enable_write_tools =
                matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
        }

        if let Some(v) = non_empty_env("ENABLE_CODE_CONTRIBUTION") {
            cfg.enable_code_contribution =
                matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "on" | "yes");
        }
        if let Ok(prefix) = env::var("CODE_CONTRIBUTION_BRANCH_PREFIX") {
            cfg.code_contribution_branch_prefix = prefix;
        }
        Ok(cfg)
    }

    /// Build the upstream clone URL for a given `(project_key, repo_slug)`.
    pub fn build_remote_url(&self, project_key: &str, repo_slug: &str) -> String {
        self.git_url_template
            .replace("{base_url}", self.git_base_url.trim_end_matches('/'))
            .replace("{project}", project_key)
            .replace("{repo}", repo_slug)
    }

    /// Returns the base URL to use for Bitbucket Data Center REST API calls.
    pub fn bitbucket_rest_base_url(&self) -> &str {
        self.bitbucket_api_base_url
            .as_deref()
            .unwrap_or(&self.git_base_url)
            .trim_end_matches('/')
    }

    /// Returns true if the remote URL uses HTTP/HTTPS (as opposed to local `file://` or paths).
    pub fn is_http_remote(&self, url: &str) -> bool {
        url.starts_with("http://") || url.starts_with("https://")
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key).ok().and_then(|v| {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

/// Validated once at startup. Order is token, author name, author email.
#[derive(Clone, Debug)]
pub struct GitHeaders(pub(crate) [axum::http::HeaderName; 3]);

impl GitHeaders {
    pub fn parse(values: [Option<String>; 3]) -> Result<Option<Self>, String> {
        if values.iter().all(Option::is_none) {
            return Ok(None);
        }
        let mut names = Vec::new();
        for value in values {
            let name = value
                .ok_or("Configure all three Git credential headers together")?
                .parse::<axum::http::HeaderName>()
                .map_err(|_| "Invalid Git credential header name")?;
            let key = name.as_str();
            if names.contains(&name)
                || key.len() > 128
                || ["mcp-", "proxy-", "sec-", "x-forwarded-", "access-control-"]
                    .iter()
                    .any(|prefix| key.starts_with(prefix))
                || matches!(
                    key,
                    "authorization"
                        | "cookie"
                        | "set-cookie"
                        | "host"
                        | "content-length"
                        | "content-type"
                        | "content-encoding"
                        | "accept"
                        | "accept-encoding"
                        | "connection"
                        | "transfer-encoding"
                        | "upgrade"
                        | "te"
                        | "trailer"
                        | "keep-alive"
                        | "forwarded"
                        | "origin"
                        | "referer"
                        | "last-event-id"
                        | "user-agent"
                        | "traceparent"
                        | "tracestate"
                        | "baggage"
                )
            {
                return Err("Reserved or duplicate Git credential header name".into());
            }
            names.push(name);
        }
        Ok(Some(Self(names.try_into().unwrap())))
    }
}
