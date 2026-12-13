use crate::{
    changes::{self, *},
    error::{AppResult, ErrorResponse},
    AppState,
};
use axum::{extract::State, Json};
use std::sync::Arc;

/// Commit and push one atomic set of text edits. No compilation or tests.
///
/// Use create_branch with base_branch or append_commit without base_branch. Pin base_commit to the current branch HEAD. Use original file coordinates. create_file takes content, replace_text takes unique old_text and new_text, replace_lines takes start_line, end_line and content. Java replace_symbol and append_member take symbol_name and content. Check remote state before retrying.
#[utoipa::path(post,path="/v1/code/commit",operation_id="commit_code_changes",tag="Code Contribution",
request_body=CommitChangesRequest,responses(
(status=200,description="Pushed commit",body=CommitChangesResponse),
(status=400,description="Invalid edits or syntax",body=ErrorResponse),
(status=403,description="Disabled or outside namespace",body=ErrorResponse),
(status=404,description="Missing branch or file",body=ErrorResponse),
(status=409,description="Conflict or rejected push",body=ErrorResponse),
(status=413,description="File too large",body=ErrorResponse),
(status=502,description="Upstream error",body=ErrorResponse)))]
pub async fn commit_code_changes(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CommitChangesRequest>,
) -> AppResult<Json<CommitChangesResponse>> {
    changes::commit(&state, req).await.map(Json)
}

/// Open a same-repository Bitbucket pull request for a pushed contribution.
///
/// Use the returned commit_sha as source_commit. Review the diff first. State whether CI is pending and check existing PRs before retrying.
#[utoipa::path(post,path="/v1/pr/create",operation_id="create_pull_request",tag="Code Contribution",
request_body=CreatePullRequestRequest,responses(
(status=200,description="Created PR",body=CreatePullRequestResponse),
(status=400,description="Invalid request",body=ErrorResponse),
(status=403,description="Disabled or outside namespace",body=ErrorResponse),
(status=404,description="Missing branch or repository",body=ErrorResponse),
(status=409,description="Conflicting PR or stale branch",body=ErrorResponse),
(status=502,description="Bitbucket error",body=ErrorResponse)))]
pub async fn create_pull_request(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreatePullRequestRequest>,
) -> AppResult<Json<CreatePullRequestResponse>> {
    state.bitbucket.create_pull_request(req).await.map(Json)
}
