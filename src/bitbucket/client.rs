use crate::git::RepoKey;
use axum::http::StatusCode;
use moka::sync::Cache;
use ring::{hmac, rand::SystemRandom};
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION};
use serde_json::{json, Value};

use crate::config::{Config, GitAuthScheme};
use crate::error::{AppError, AppResult};
use crate::models::{
    AddPrCommentRequest, AddPrCommentResponse, BranchSummary, GetPullRequestResponse,
    ListBranchesResponse, ListProjectsResponse, ListPullRequestsResponse, ListRepositoriesResponse,
    PrComment, PrReviewer, ProjectSummary, PullRequestState, PullRequestSummary, RepositorySummary,
};

struct Grants {
    secret: hmac::Key,
    entries: Cache<([u8; 32], RepoKey), ()>,
}
impl Grants {
    fn new(ttl: Duration) -> AppResult<Self> {
        let secret =
            hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new()).map_err(|_| {
                AppError::Internal {
                    message: "Failed to initialize permission cache".into(),
                }
            })?;
        Ok(Self {
            secret,
            entries: Cache::builder()
                .max_capacity(10_000)
                .time_to_live(ttl)
                .build(),
        })
    }
}

/// Bitbucket Data Center REST API 1.0 client with custom PEM CA (`GIT_SSL_CAINFO`) and PAT auth.
#[derive(Clone)]
pub struct BitbucketClient {
    grants: Arc<Grants>,
    principal: Option<[u8; 32]>,
    config: Arc<Config>,
    http: reqwest::Client,
}

impl BitbucketClient {
    pub fn new(config: Arc<Config>) -> AppResult<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

        let mut builder = reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30));

        if config.git_headers.is_some() {
            builder = builder.redirect(reqwest::redirect::Policy::none());
        }
        if let Some(ref ca_path) = config.git_ssl_cainfo {
            let pem_bytes = std::fs::read(ca_path).map_err(|e| AppError::Internal {
                message: format!(
                    "Failed to read GIT_SSL_CAINFO bundle '{}': {e}",
                    ca_path.display()
                ),
            })?;
            let certs = reqwest::Certificate::from_pem_bundle(&pem_bytes).map_err(|e| {
                AppError::Internal {
                    message: format!(
                        "Failed to parse PEM certificates in GIT_SSL_CAINFO '{}': {e}",
                        ca_path.display()
                    ),
                }
            })?;
            for cert in certs {
                builder = builder.add_root_certificate(cert);
            }
        }

        let http = builder.build().map_err(|e| AppError::Internal {
            message: format!("Failed to build Bitbucket HTTP client: {e}"),
        })?;

        Ok(Self {
            config,
            http,
            principal: None,
            grants: Arc::new(Grants::new(Duration::from_secs(30))?),
        })
    }

    pub(crate) fn scoped(&self, config: Arc<Config>) -> Self {
        let principal = config.git_auth_token.as_ref().map(|pat| {
            let tag = hmac::sign(&self.grants.secret, pat.as_bytes());
            tag.as_ref().try_into().unwrap()
        });
        Self {
            config,
            principal,
            ..self.clone()
        }
    }

    fn request(&self, req: reqwest::RequestBuilder) -> AppResult<reqwest::RequestBuilder> {
        match self.config.git_auth_token.as_deref() {
            Some(token) => {
                let value = match self.config.git_auth_scheme {
                    GitAuthScheme::Bearer => format!("Bearer {token}"),
                    GitAuthScheme::Basic => {
                        format!("Basic {}", crate::git::ops::basic_credentials(token))
                    }
                };
                let mut header =
                    HeaderValue::from_str(&value).map_err(|_| AppError::Unauthorized {
                        message: "Invalid Git credentials".into(),
                    })?;
                header.set_sensitive(true);
                Ok(req.header(AUTHORIZATION, header))
            }
            None if self.config.git_headers.is_some() => Err(AppError::Unauthorized {
                message: "Missing Git credentials".into(),
            }),
            None => Ok(req),
        }
    }

    fn grant_key(&self, key: &RepoKey) -> AppResult<([u8; 32], RepoKey)> {
        let principal = self.principal.ok_or_else(|| AppError::Unauthorized {
            message: "Missing Git credentials".into(),
        })?;
        Ok((principal, key.clone()))
    }

    pub(crate) fn has_grant(&self, key: &RepoKey) -> bool {
        self.grant_key(key)
            .is_ok_and(|k| self.grants.entries.get(&k).is_some())
    }

    pub(crate) async fn require_read(&self, key: &RepoKey) -> AppResult<()> {
        let grant = self.grant_key(key)?;
        if self.grants.entries.get(&grant).is_some() {
            return Ok(());
        }
        let url = self.rest_url(&format!(
            "/projects/{}/repos/{}",
            key.project_key, key.repo_slug
        ))?;
        let repo = self.send_get(&url, &[]).await?;
        if !repo["slug"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(&key.repo_slug))
            || !repo["project"]["key"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(&key.project_key))
        {
            return Err(AppError::UpstreamGitError {
                message: "Bitbucket did not confirm the requested repository.".into(),
                suggestion: None,
            });
        }
        self.grants.entries.insert(grant, ());
        Ok(())
    }

    /// Returns true if the configured Bitbucket REST base URL is an HTTP/HTTPS endpoint.
    pub fn is_http_configured(&self) -> bool {
        let base = self.config.bitbucket_rest_base_url();
        base.starts_with("http://") || base.starts_with("https://")
    }

    fn rest_url(&self, suffix: &str) -> AppResult<String> {
        if !self.is_http_configured() {
            return Err(AppError::UpstreamGitError {
                message: "Bitbucket REST API requires an HTTP/HTTPS GIT_BASE_URL (or BITBUCKET_API_BASE_URL).".to_string(),
                suggestion: Some("Configure GIT_BASE_URL (or BITBUCKET_API_BASE_URL) to your Bitbucket Data Center HTTPS URL.".to_string()),
            });
        }
        Ok(format!(
            "{}/rest/api/1.0{}",
            self.config.bitbucket_rest_base_url(),
            suffix
        ))
    }

    async fn send_get(&self, url: &str, query: &[(&str, String)]) -> AppResult<Value> {
        let resp = self
            .request(self.http.get(url))?
            .query(query)
            .send()
            .await
            .map_err(|e| AppError::UpstreamGitError {
                message: format!("Bitbucket REST request failed: {e}"),
                suggestion: Some(
                    "Verify GIT_BASE_URL, network reachability, and GIT_SSL_CAINFO.".to_string(),
                ),
            })?;
        parse_bitbucket_response(resp, self.config.git_headers.is_some()).await
    }

    async fn send_post(&self, url: &str, body: &Value) -> AppResult<Value> {
        let resp = self
            .request(self.http.post(url))?
            .json(body)
            .send()
            .await
            .map_err(|e| AppError::UpstreamGitError {
                message: format!("Bitbucket REST POST request failed: {e}"),
                suggestion: Some(
                    "Verify GIT_BASE_URL, GIT_AUTH_TOKEN write permissions, and GIT_SSL_CAINFO."
                        .to_string(),
                ),
            })?;
        parse_bitbucket_response(resp, self.config.git_headers.is_some()).await
    }

    /// `GET /rest/api/1.0/projects`
    pub async fn list_projects(
        &self,
        name_filter: Option<&str>,
        limit: usize,
    ) -> AppResult<ListProjectsResponse> {
        let url = self.rest_url("/projects")?;
        let mut query = vec![("limit", limit.to_string())];
        if let Some(f) = name_filter.map(str::trim).filter(|s| !s.is_empty()) {
            query.push(("name", f.to_string()));
        }

        let payload = self.send_get(&url, &query).await?;
        let truncated = !payload
            .get("isLastPage")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let projects: Vec<ProjectSummary> = payload
            .get("values")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|p| {
                        Some(ProjectSummary {
                            key: p.get("key")?.as_str()?.to_string(),
                            name: p
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            description: p
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(ListProjectsResponse {
            count: projects.len(),
            truncated,
            projects,
        })
    }

    /// `GET /rest/api/1.0/projects/{project}/repos` or `GET /rest/api/1.0/repos`
    pub async fn list_repositories(
        &self,
        project_key: Option<&str>,
        name_filter: Option<&str>,
        limit: usize,
    ) -> AppResult<ListRepositoriesResponse> {
        let suffix = match project_key {
            Some(p) => format!("/projects/{p}/repos"),
            None => "/repos".to_string(),
        };
        let url = self.rest_url(&suffix)?;
        let mut query = vec![("limit", limit.to_string())];
        if let Some(f) = name_filter.map(str::trim).filter(|s| !s.is_empty()) {
            query.push(("name", f.to_string()));
        }

        let payload = self.send_get(&url, &query).await?;
        let truncated = !payload
            .get("isLastPage")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let repositories: Vec<RepositorySummary> = payload
            .get("values")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|r| {
                        let slug = r.get("slug")?.as_str()?.to_string();
                        let proj = r
                            .get("project")
                            .and_then(|p| p.get("key"))
                            .and_then(Value::as_str)
                            .or(project_key)
                            .unwrap_or("")
                            .to_string();
                        Some(RepositorySummary {
                            project_key: proj,
                            repo_slug: slug.clone(),
                            name: r
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or(&slug)
                                .to_string(),
                            description: r
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string),
                            default_branch: r
                                .get("defaultBranch")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(ListRepositoriesResponse {
            count: repositories.len(),
            truncated,
            repositories,
        })
    }

    /// `GET /rest/api/1.0/projects/{project}/repos/{repo}/branches`
    pub async fn list_branches(
        &self,
        project_key: &str,
        repo_slug: &str,
        filter: Option<&str>,
        limit: usize,
    ) -> AppResult<ListBranchesResponse> {
        let url = self.rest_url(&format!(
            "/projects/{project_key}/repos/{repo_slug}/branches"
        ))?;
        let mut query = vec![("limit", limit.to_string())];
        if let Some(f) = filter.map(str::trim).filter(|s| !s.is_empty()) {
            query.push(("filterText", f.to_string()));
        }

        let payload = self.send_get(&url, &query).await?;
        let truncated = !payload
            .get("isLastPage")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let branches: Vec<BranchSummary> = payload
            .get("values")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|b| {
                        Some(BranchSummary {
                            name: b.get("displayId")?.as_str()?.to_string(),
                            ref_id: b
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            latest_commit: b
                                .get("latestCommit")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            is_default: b
                                .get("isDefault")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(ListBranchesResponse {
            count: branches.len(),
            truncated,
            branches,
        })
    }

    /// `GET /rest/api/1.0/projects/{project}/repos/{repo}/pull-requests`
    pub async fn list_pull_requests(
        &self,
        project_key: &str,
        repo_slug: &str,
        state: PullRequestState,
        limit: usize,
    ) -> AppResult<ListPullRequestsResponse> {
        let url = self.rest_url(&format!(
            "/projects/{project_key}/repos/{repo_slug}/pull-requests"
        ))?;
        let query = vec![
            ("state", state.as_bitbucket_param().to_string()),
            ("limit", limit.to_string()),
        ];

        let payload = self.send_get(&url, &query).await?;
        let truncated = !payload
            .get("isLastPage")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let pull_requests: Vec<PullRequestSummary> = payload
            .get("values")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(parse_pr_summary).collect())
            .unwrap_or_default();

        Ok(ListPullRequestsResponse {
            count: pull_requests.len(),
            truncated,
            pull_requests,
        })
    }

    /// `GET /rest/api/1.0/projects/{project}/repos/{repo}/pull-requests/{id}` (+ optional filtered activities)
    pub async fn get_pull_request(
        &self,
        project_key: &str,
        repo_slug: &str,
        pr_id: u64,
        include_comments: bool,
        comments_limit: usize,
    ) -> AppResult<GetPullRequestResponse> {
        let url = self.rest_url(&format!(
            "/projects/{project_key}/repos/{repo_slug}/pull-requests/{pr_id}"
        ))?;
        let pr = self.send_get(&url, &[]).await?;

        let reviewers: Vec<PrReviewer> = pr
            .get("reviewers")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|r| PrReviewer {
                        name: extract_user_name(r.get("user")),
                        status: r
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("UNAPPROVED")
                            .to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let comments = if include_comments {
            self.get_pull_request_comments(project_key, repo_slug, pr_id, comments_limit)
                .await?
        } else {
            Vec::new()
        };

        Ok(GetPullRequestResponse {
            id: pr.get("id").and_then(Value::as_u64).unwrap_or(pr_id),
            title: pr
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            description: pr
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            state: pr
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("OPEN")
                .to_string(),
            author: extract_user_name(pr.get("author").and_then(|a| a.get("user"))),
            from_branch: pr
                .get("fromRef")
                .and_then(|r| r.get("displayId"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            from_commit: pr
                .get("fromRef")
                .and_then(|r| r.get("latestCommit"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            to_branch: pr
                .get("toRef")
                .and_then(|r| r.get("displayId"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            to_commit: pr
                .get("toRef")
                .and_then(|r| r.get("latestCommit"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            reviewers,
            comments,
        })
    }

    /// Fetch and flatten only review comments from PR activities, stripping noisy RESCOPED/OPENED events.
    async fn get_pull_request_comments(
        &self,
        project_key: &str,
        repo_slug: &str,
        pr_id: u64,
        limit: usize,
    ) -> AppResult<Vec<PrComment>> {
        let url = self.rest_url(&format!(
            "/projects/{project_key}/repos/{repo_slug}/pull-requests/{pr_id}/activities"
        ))?;
        let fetch_limit = (limit * 2).clamp(25, 200);
        let mut comments = Vec::new();
        let mut start = 0;
        while comments.len() < limit {
            let payload = self
                .send_get(
                    &url,
                    &[
                        ("limit", fetch_limit.to_string()),
                        ("start", start.to_string()),
                    ],
                )
                .await?;
            if let Some(values) = payload.get("values").and_then(Value::as_array) {
                for activity in values {
                    if activity.get("action").and_then(Value::as_str) != Some("COMMENTED") {
                        continue;
                    }
                    let anchor_path = activity
                        .get("commentAnchor")
                        .and_then(|a| a.get("path"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let anchor_line = activity
                        .get("commentAnchor")
                        .and_then(|a| a.get("line"))
                        .and_then(Value::as_u64)
                        .map(|l| l as usize);

                    if let Some(comment_obj) = activity.get("comment") {
                        flatten_comment_tree(
                            comment_obj,
                            None,
                            anchor_path.as_deref(),
                            anchor_line,
                            &mut comments,
                        );
                    }
                    if comments.len() >= limit {
                        break;
                    }
                }
            }
            if comments.len() >= limit
                || payload.get("isLastPage").and_then(Value::as_bool) != Some(false)
            {
                break;
            }
            start = payload
                .get("nextPageStart")
                .and_then(Value::as_u64)
                .filter(|&next| next > start)
                .ok_or_else(|| AppError::UpstreamGitError {
                    message: "Bitbucket PR activities returned an invalid nextPageStart.".into(),
                    suggestion: None,
                })?;
        }
        comments.truncate(limit);
        Ok(comments)
    }

    pub(crate) async fn create_pull_request(
        &self,
        req: crate::changes::CreatePullRequestRequest,
    ) -> AppResult<crate::changes::CreatePullRequestResponse> {
        use crate::changes::{self, CreatePullRequestResponse};
        changes::authorize(
            &self.config,
            &req.project_key,
            &req.repo_slug,
            &req.source_branch,
            &req.source_commit,
        )?;
        changes::branch(&req.target_branch)?;
        if req.source_branch == req.target_branch
            || req.title.trim().is_empty()
            || req.title.chars().count() > 250
            || req.description.as_ref().is_some_and(|s| s.len() > 16384)
        {
            return Err(AppError::invalid_input("Use distinct branches, a title up to 250 characters and a description up to 16 KiB."));
        }
        let url = self.rest_url(&format!(
            "/projects/{}/repos/{}/pull-requests",
            req.project_key, req.repo_slug
        ))?;
        let remote = self
            .config
            .build_remote_url(&req.project_key, &req.repo_slug);
        let reviewers: Vec<_> = req
            .reviewers
            .unwrap_or_default()
            .into_iter()
            .map(|name| json!({"user":{"name":name}}))
            .collect();
        let repository = json!({"slug":req.repo_slug,"project":{"key":req.project_key}});
        let body = json!({"title":req.title,"description":req.description.unwrap_or_default(),
            "fromRef":{"id":format!("refs/heads/{}",req.source_branch),"repository":repository},
            "toRef":{"id":format!("refs/heads/{}",req.target_branch),"repository":repository},
            "reviewers":reviewers});
        changes::verify_source(
            &self.config,
            &remote,
            &req.source_branch,
            &req.source_commit,
        )
        .await?;
        let response = self
            .request(self.http.post(url))?
            .json(&body)
            .send()
            .await
            .map_err(|_| AppError::UpstreamGitError {
                message: "PR creation outcome unknown.".into(),
                suggestion: Some("Check list_pull_requests before retrying.".into()),
            })?;
        if response.status() == reqwest::StatusCode::CONFLICT {
            let duplicate = response
                .text()
                .await
                .unwrap_or_default()
                .contains("DuplicatePullRequestException");
            return Err(changes::failure(
                if duplicate {
                    "PULL_REQUEST_ALREADY_EXISTS"
                } else {
                    "PULL_REQUEST_CONFLICT"
                },
                axum::http::StatusCode::CONFLICT,
                "Bitbucket reported a conflict. Check open PRs and branch tips.",
            ));
        }
        let created = parse_bitbucket_response(response, self.config.git_headers.is_some()).await?;
        let pr_id = created["id"]
            .as_u64()
            .ok_or_else(|| AppError::UpstreamGitError {
                message: "Missing PR id in Bitbucket response.".into(),
                suggestion: Some("Check existing PRs before retrying.".into()),
            })?;
        tracing::info!(pr_id, "Created contribution pull request");
        Ok(CreatePullRequestResponse {
            pr_id,
            state: created["state"].as_str().unwrap_or("OPEN").into(),
            title: req.title,
            source_branch: req.source_branch,
            target_branch: req.target_branch,
            url: created
                .pointer("/links/self/0/href")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }

    /// `POST /rest/api/1.0/projects/{project}/repos/{repo}/pull-requests/{id}/comments`
    pub async fn add_pull_request_comment(
        &self,
        req: &AddPrCommentRequest,
    ) -> AppResult<AddPrCommentResponse> {
        let url = self.rest_url(&format!(
            "/projects/{}/repos/{}/pull-requests/{}/comments",
            req.project_key, req.repo_slug, req.pr_id
        ))?;

        let mut body = json!({ "text": req.text });
        if let Some(parent_id) = req.parent_id {
            body["parent"] = json!({ "id": parent_id });
        }
        if let Some(ref path) = req.path {
            let mut anchor = json!({
                "path": path,
                "diffType": "EFFECTIVE"
            });
            if let Some(line) = req.line {
                anchor["line"] = json!(line);
                anchor["lineType"] = json!(req.line_type.as_str());
                let file_type = match req.line_type {
                    crate::models::CommentLineType::Removed => "FROM",
                    _ => "TO",
                };
                anchor["fileType"] = json!(file_type);
            }
            body["anchor"] = anchor;
        }

        let created = self.send_post(&url, &body).await?;
        Ok(AddPrCommentResponse {
            id: created.get("id").and_then(Value::as_u64).unwrap_or(0),
            text: created
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or(&req.text)
                .to_string(),
            path: req.path.clone(),
            line: req.line,
        })
    }
}

async fn parse_bitbucket_response(resp: reqwest::Response, scoped: bool) -> AppResult<Value> {
    let status = resp.status();
    if scoped && !status.is_success() {
        return Err(match status {
            StatusCode::UNAUTHORIZED => AppError::Unauthorized {
                message: "Bitbucket rejected the request credentials.".into(),
            },
            StatusCode::FORBIDDEN => {
                crate::changes::failure("BITBUCKET_FORBIDDEN", status, "Bitbucket denied access.")
            }
            StatusCode::NOT_FOUND => AppError::RepoNotFound {
                message: "Bitbucket resource missing or inaccessible.".into(),
                suggestion: None,
            },
            _ => AppError::UpstreamGitError {
                message: format!("Bitbucket request failed (HTTP {status})."),
                suggestion: None,
            },
        });
    }
    let text = resp.text().await.unwrap_or_default();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err(AppError::RepoNotFound {
            message: format!(
                "Bitbucket resource not found (HTTP 404): {}",
                extract_bb_error(&text)
            ),
            suggestion: Some(
                "Verify project_key, repo_slug, or pr_id exists and is accessible with GIT_AUTH_TOKEN."
                    .to_string(),
            ),
        });
    }
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(AppError::UpstreamGitError {
            message: format!(
                "Bitbucket rejected credentials (HTTP {}): {}",
                status.as_u16(),
                extract_bb_error(&text)
            ),
            suggestion: Some(
                "Check GIT_AUTH_TOKEN permissions and GIT_AUTH_SCHEME (bearer/basic).".to_string(),
            ),
        });
    }
    if !status.is_success() {
        return Err(AppError::UpstreamGitError {
            message: format!(
                "Bitbucket REST API returned HTTP {}: {}",
                status.as_u16(),
                extract_bb_error(&text)
            ),
            suggestion: None,
        });
    }

    serde_json::from_str(&text).map_err(|e| AppError::UpstreamGitError {
        message: format!("Invalid JSON returned by Bitbucket REST API: {e}"),
        suggestion: None,
    })
}

fn extract_bb_error(raw: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(raw) {
        if let Some(msg) = v
            .get("errors")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
        {
            return msg.to_string();
        }
    }
    raw.chars().take(300).collect()
}

fn extract_user_name(user: Option<&Value>) -> String {
    let Some(u) = user else {
        return "unknown".to_string();
    };
    u.get("displayName")
        .and_then(Value::as_str)
        .or_else(|| u.get("name").and_then(Value::as_str))
        .or_else(|| u.get("slug").and_then(Value::as_str))
        .unwrap_or("unknown")
        .to_string()
}

fn parse_pr_summary(pr: &Value) -> Option<PullRequestSummary> {
    Some(PullRequestSummary {
        id: pr.get("id")?.as_u64()?,
        title: pr
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        state: pr
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("OPEN")
            .to_string(),
        author: extract_user_name(pr.get("author").and_then(|a| a.get("user"))),
        from_branch: pr
            .get("fromRef")
            .and_then(|r| r.get("displayId"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        to_branch: pr
            .get("toRef")
            .and_then(|r| r.get("displayId"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        updated_date_ms: pr.get("updatedDate").and_then(Value::as_i64).unwrap_or(0),
        comment_count: pr
            .get("properties")
            .and_then(|p| p.get("commentCount"))
            .and_then(Value::as_u64),
    })
}

fn flatten_comment_tree(
    comment: &Value,
    parent_id: Option<u64>,
    path: Option<&str>,
    line: Option<usize>,
    out: &mut Vec<PrComment>,
) {
    let id = comment.get("id").and_then(Value::as_u64).unwrap_or(0);
    let text = comment
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let state = comment
        .get("state")
        .and_then(Value::as_str)
        .or_else(|| comment.get("severity").and_then(Value::as_str))
        .map(str::to_string);

    if !text.is_empty() {
        out.push(PrComment {
            id,
            parent_id,
            author: extract_user_name(comment.get("author")),
            text,
            path: path.map(str::to_string),
            line,
            state,
            created_date_ms: comment
                .get("createdDate")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        });
    }

    if let Some(replies) = comment.get("comments").and_then(Value::as_array) {
        for reply in replies {
            flatten_comment_tree(reply, Some(id), path, line, out);
        }
    }
}

#[cfg(test)]
mod grant_tests {
    use super::*;

    #[test]
    fn grants_expire_and_are_bound_to_both_repository_and_credential() {
        let base = Config::default();
        let mut client = BitbucketClient::new(Arc::new(base.clone())).unwrap();
        client.grants = Arc::new(Grants::new(Duration::from_millis(100)).unwrap());
        let user = |pat: &str| {
            client.scoped(Arc::new(Config {
                git_auth_token: Some(pat.into()),
                ..base.clone()
            }))
        };
        let a = user("token-a");
        let key = RepoKey::new("P", "repo");
        client.grants.entries.insert(a.grant_key(&key).unwrap(), ());
        assert!(user("token-a").has_grant(&key));
        assert!(!user("token-b").has_grant(&key));
        assert!(!a.has_grant(&RepoKey::new("Q", "repo")));
        assert!(!a.has_grant(&RepoKey::new("P", "other")));
        std::thread::sleep(Duration::from_millis(130));
        assert!(!a.has_grant(&key));
    }
}
