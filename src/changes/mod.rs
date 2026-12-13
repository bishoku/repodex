mod edit;

use crate::{
    error::{AppError, AppResult},
    models::validate_identifier,
    Config,
};
use axum::http::StatusCode;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CommitMode {
    CreateBranch,
    AppendCommit,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EditOperation {
    CreateFile,
    ReplaceText,
    ReplaceLines,
    ReplaceSymbol,
    AppendMember,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FileChange {
    pub operation: EditOperation,
    /// Repository-relative UTF-8 text file. No symlinks or submodules.
    pub path: String,
    /// Required except for replace_text. For Java provide a complete declaration.
    pub content: Option<String>,
    /// Exact unique text to replace.
    pub old_text: Option<String>,
    /// Replacement text, possibly empty.
    pub new_text: Option<String>,
    /// One-based inclusive, in the original file.
    #[schema(minimum = 1)]
    pub start_line: Option<usize>,
    #[schema(minimum = 1)]
    pub end_line: Option<usize>,
    /// Exact Java name, e.g. Pay or Pay.save(String).
    pub symbol_name: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitChangesRequest {
    pub project_key: String,
    pub repo_slug: String,
    pub mode: CommitMode,
    /// Required for create_branch only. Use the short branch name.
    pub base_branch: Option<String>,
    /// Expected branch HEAD, full 40-character SHA.
    pub base_commit: String,
    /// Short branch name including the configured prefix.
    #[schema(max_length = 200)]
    pub branch_name: String,
    #[schema(min_length = 1, max_length = 500)]
    pub commit_message: String,
    /// At most 20 distinct files and 512 KiB of edit payload.
    #[schema(min_items = 1, max_items = 50)]
    pub changes: Vec<FileChange>,
}

#[derive(Serialize, ToSchema)]
pub struct CommitChangesResponse {
    pub branch_name: String,
    pub base_commit: String,
    pub commit_sha: String,
    pub pushed: bool,
    pub files_changed: usize,
    /// Files checked with Tree-sitter or JSON parsing. No compilation or tests.
    pub syntax_checked: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePullRequestRequest {
    pub project_key: String,
    pub repo_slug: String,
    /// Existing prefixed branch in the same repository.
    pub source_branch: String,
    #[schema(pattern = "^[0-9a-fA-F]{40}$")]
    pub source_commit: String,
    pub target_branch: String,
    #[schema(min_length = 1, max_length = 250)]
    pub title: String,
    /// Maximum 16 KiB.
    pub description: Option<String>,
    /// Bitbucket usernames.
    pub reviewers: Option<Vec<String>>,
}

#[derive(Serialize, ToSchema)]
pub struct CreatePullRequestResponse {
    pub pr_id: u64,
    pub state: String,
    pub title: String,
    pub source_branch: String,
    pub target_branch: String,
    pub url: Option<String>,
}

pub(crate) fn failure(
    code: &'static str,
    status: StatusCode,
    message: impl Into<String>,
) -> AppError {
    let hint = match code {
        "BASE_COMMIT_CHANGED" => {
            "Refresh the branch, review the new version and submit edits against its exact SHA."
        }
        "BRANCH_ALREADY_EXISTS" => {
            "Choose a fresh branch or explicitly append to the verified current HEAD."
        }
        "PUSH_REJECTED" => "Check the remote branch and permissions before retrying.",
        "PULL_REQUEST_ALREADY_EXISTS" => "Check list_pull_requests for an existing open PR.",
        "SYNTAX_ERROR" => "Review syntax in the complete file before retrying.",
        _ => "",
    };
    AppError::Contribution {
        code,
        status,
        message: message.into(),
        suggestion: (!hint.is_empty()).then(|| hint.to_owned()),
    }
}

pub(crate) fn branch(name: &str) -> AppResult<()> {
    if name.is_empty()
        || name.len() > 200
        || name.starts_with(['-', '/'])
        || name.starts_with("refs/")
        || name == "HEAD"
        || name.contains("..")
        || name.ends_with('.')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
        || name
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
    {
        return Err(AppError::invalid_input(
            "Expected a short branch name using letters, digits, dot, dash, underscore or slash.",
        ));
    }
    Ok(())
}

pub(crate) fn validate_prefix(prefix: &str) -> AppResult<()> {
    if !prefix.ends_with('/') || branch(&format!("{prefix}x")).is_err() {
        return Err(AppError::invalid_input("CODE_CONTRIBUTION_BRANCH_PREFIX must be a valid non-empty branch namespace ending with /."));
    }
    Ok(())
}

pub(crate) fn authorize(
    cfg: &Config,
    project: &str,
    repo: &str,
    name: &str,
    sha: &str,
) -> AppResult<()> {
    if !cfg.enable_code_contribution {
        return Err(failure(
            "CODE_CONTRIBUTION_DISABLED",
            StatusCode::FORBIDDEN,
            "Code contribution is disabled.",
        ));
    }
    validate_identifier(project, "project_key")?;
    validate_identifier(repo, "repo_slug")?;
    branch(name)?;
    if !name.starts_with(&cfg.code_contribution_branch_prefix) {
        return Err(failure(
            "BRANCH_PREFIX_VIOLATION",
            StatusCode::FORBIDDEN,
            format!(
                "Branch must start with {}",
                cfg.code_contribution_branch_prefix
            ),
        ));
    }
    if !crate::git::ops::is_full_sha(sha) {
        return Err(AppError::invalid_input("Expected a full commit SHA."));
    }
    Ok(())
}

mod commit;
pub(crate) use commit::{commit, verify_source};
