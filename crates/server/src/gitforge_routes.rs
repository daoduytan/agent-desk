use std::sync::Arc;

use agent_desk_core::gitforge::{
    CreateRemoteRepoInput, GitForgeError, GitForgeManager, GitProvider, PRCherryPickInput,
    PRMergeInput, PRReviewDraft, PRReviewInput, normalize_git_base_url, redact_token,
};
use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::pr_review_runner::{PRAgentReviewRequest, PrAgentReviewRunner};
use crate::routes::AppServerState;

const MAX_GITFORGE_BODY_BYTES: usize = 1024 * 1024;

/// Builds the protected `/api/git/*` sub-router (body-limited to 1 MiB).
pub(crate) fn build_gitforge_router() -> Router<Arc<AppServerState>> {
    Router::new()
        .route(
            "/api/git/accounts",
            get(list_git_accounts_handler).post(add_git_account_handler),
        )
        .route(
            "/api/git/accounts/{id}",
            patch(update_git_account_handler).delete(delete_git_account_handler),
        )
        .route(
            "/api/git/accounts/{id}/remote-repos",
            get(list_remote_repos_handler),
        )
        .route(
            "/api/git/accounts/{id}/namespaces",
            get(list_account_namespaces_handler),
        )
        .route(
            "/api/git/accounts/{id}/repos",
            post(create_remote_repo_handler),
        )
        .route(
            "/api/git/repos",
            get(list_watched_repos_handler).post(add_watched_repo_handler),
        )
        .route(
            "/api/git/repos/{id}",
            patch(update_watched_repo_handler).delete(delete_watched_repo_handler),
        )
        .route(
            "/api/git/repos/{id}/branches",
            get(list_repo_branches_handler),
        )
        .route("/api/git/prs", get(list_prs_handler))
        .route(
            "/api/git/prs/{repo_id}/{number}",
            get(get_pr_detail_handler),
        )
        .route(
            "/api/git/prs/{repo_id}/{number}/diff",
            get(get_pr_file_diff_handler),
        )
        .route(
            "/api/git/prs/{repo_id}/{number}/comment",
            post(comment_pr_handler),
        )
        .route("/api/git/prs/{repo_id}", post(create_pr_handler))
        .route(
            "/api/git/prs/{repo_id}/{number}/review-draft",
            get(get_pr_review_draft_handler)
                .put(save_pr_review_draft_handler)
                .delete(delete_pr_review_draft_handler),
        )
        .route(
            "/api/git/prs/{repo_id}/{number}/review-draft/revalidate",
            post(revalidate_pr_review_draft_handler),
        )
        .route(
            "/api/git/prs/{repo_id}/{number}/review",
            post(review_pr_handler),
        )
        .route(
            "/api/git/prs/{repo_id}/{number}/threads/{thread_id}/reply",
            post(reply_pr_thread_handler),
        )
        .route(
            "/api/git/prs/{repo_id}/{number}/threads/{thread_id}/resolve",
            post(resolve_pr_thread_handler),
        )
        .route(
            "/api/git/prs/{repo_id}/{number}/agent-review",
            post(start_pr_agent_review_handler),
        )
        .route(
            "/api/git/prs/{repo_id}/{number}/agent-review/cancel",
            post(cancel_pr_agent_review_handler),
        )
        .route(
            "/api/git/prs/{repo_id}/{number}/merge",
            post(merge_pr_handler),
        )
        .route(
            "/api/git/prs/{repo_id}/{number}/cherry-pick",
            post(cherry_pick_pr_handler),
        )
        .layer(DefaultBodyLimit::max(MAX_GITFORGE_BODY_BYTES))
}

/// Custom error response for `/api/git/*` supporting `Retry-After` on 429 and PAT redaction.
struct GitApiError {
    status: StatusCode,
    message: String,
    retry_after_secs: Option<u64>,
}

impl GitApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            retry_after_secs: None,
        }
    }

    fn from_gitforge(err: GitForgeError, raw_secret: Option<&str>) -> Self {
        let scrubbed = match raw_secret {
            Some(secret) if !secret.is_empty() => err.scrub_secret(secret),
            _ => err,
        };
        match scrubbed {
            GitForgeError::Unauthorized(msg) => Self::new(StatusCode::UNAUTHORIZED, msg),
            GitForgeError::Forbidden(msg) => Self::new(StatusCode::FORBIDDEN, msg),
            GitForgeError::NotFound(msg) => Self::new(StatusCode::NOT_FOUND, msg),
            GitForgeError::Conflict(msg) => Self::new(StatusCode::CONFLICT, msg),
            GitForgeError::NotSupported(msg) => Self::new(StatusCode::NOT_IMPLEMENTED, msg),
            GitForgeError::InvalidInput(msg) => Self::new(StatusCode::BAD_REQUEST, msg),
            GitForgeError::RateLimited {
                retry_after_secs,
                message,
            } => Self {
                status: StatusCode::TOO_MANY_REQUESTS,
                message: if message.is_empty() {
                    "rate limited".to_string()
                } else {
                    message
                },
                retry_after_secs: (retry_after_secs > 0).then_some(retry_after_secs),
            },
            GitForgeError::Upstream(msg) => Self::new(StatusCode::BAD_GATEWAY, msg),
            GitForgeError::Storage(msg) => Self::new(StatusCode::INTERNAL_SERVER_ERROR, msg),
        }
    }
}

impl IntoResponse for GitApiError {
    fn into_response(self) -> Response {
        let mut resp = (self.status, axum::Json(json!({ "error": self.message }))).into_response();
        if let Some(secs) = self.retry_after_secs
            && let Ok(val) = HeaderValue::from_str(&secs.max(1).to_string())
        {
            resp.headers_mut().insert(header::RETRY_AFTER, val);
        }
        resp
    }
}

fn require_git_forge(state: &AppServerState) -> Result<Arc<GitForgeManager>, GitApiError> {
    state.git_forge.clone().ok_or_else(|| {
        GitApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "git integration unavailable",
        )
    })
}

fn require_pr_review_runner(
    state: &AppServerState,
) -> Result<Arc<PrAgentReviewRunner>, GitApiError> {
    state.pr_review_runner.clone().ok_or_else(|| {
        GitApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "PR agent review unavailable",
        )
    })
}

fn validate_pr_target(repo_id: &str, number: i64) -> Result<(), GitApiError> {
    if repo_id.trim().is_empty() {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "repo id is required",
        ));
    }
    if number <= 0 {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid pull request number",
        ));
    }
    Ok(())
}

fn parse_json<T>(
    payload: Result<axum::Json<T>, JsonRejection>,
    secret: Option<&str>,
) -> Result<T, GitApiError> {
    payload.map(|axum::Json(v)| v).map_err(|err| {
        let status = if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
            StatusCode::PAYLOAD_TOO_LARGE
        } else {
            StatusCode::BAD_REQUEST
        };
        let msg = match secret {
            Some(s) if !s.is_empty() => redact_token(&err.body_text(), s),
            _ => err.body_text(),
        };
        GitApiError::new(status, msg)
    })
}

async fn list_git_accounts_handler(
    State(state): State<Arc<AppServerState>>,
) -> Result<axum::Json<Value>, GitApiError> {
    let mgr = require_git_forge(&state)?;
    let accounts = tokio::task::spawn_blocking(move || mgr.list_accounts_public())
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(axum::Json(json!({ "accounts": accounts })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddGitAccountRequest {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    token: String,
}

async fn add_git_account_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<axum::Json<AddGitAccountRequest>, JsonRejection>,
) -> Result<(StatusCode, axum::Json<Value>), GitApiError> {
    let mgr = require_git_forge(&state)?;
    let body = parse_json(payload, None)?;
    let secret = body.token.clone();
    let Some(provider) = GitProvider::parse(&body.provider) else {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "unsupported provider",
        ));
    };
    if body.token.trim().is_empty() {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "token is required",
        ));
    }
    if let Err(err) = normalize_git_base_url(provider, &body.base_url) {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            redact_token(&err, &secret),
        ));
    }
    let acc = tokio::task::spawn_blocking(move || {
        mgr.add_account(provider, &body.label, &body.base_url, &body.token)
    })
    .await
    .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| GitApiError::from_gitforge(e, Some(&secret)))?;

    Ok((StatusCode::CREATED, axum::Json(json!(acc))))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateGitAccountRequest {
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

async fn update_git_account_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(account_id): AxumPath<String>,
    payload: Result<axum::Json<UpdateGitAccountRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitApiError> {
    let mgr = require_git_forge(&state)?;
    let body = parse_json(payload, None)?;
    let secret = body.token.clone();
    let acc = tokio::task::spawn_blocking(move || {
        mgr.update_account(&account_id, body.label.as_deref(), body.token.as_deref())
    })
    .await
    .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| GitApiError::from_gitforge(e, secret.as_deref()))?;
    Ok(axum::Json(json!(acc)))
}

async fn delete_git_account_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(account_id): AxumPath<String>,
) -> Result<axum::Json<Value>, GitApiError> {
    let mgr = require_git_forge(&state)?;
    tokio::task::spawn_blocking(move || mgr.delete_account(&account_id))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!({ "ok": true })))
}

#[derive(Debug, Default, Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

async fn list_remote_repos_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(account_id): AxumPath<String>,
    Query(query): Query<SearchQuery>,
) -> Result<axum::Json<Value>, GitApiError> {
    let mgr = require_git_forge(&state)?;
    let repos = tokio::task::spawn_blocking(move || mgr.list_remote_repos(&account_id, &query.q))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!({ "repos": repos })))
}

async fn list_account_namespaces_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(account_id): AxumPath<String>,
) -> Result<axum::Json<Value>, GitApiError> {
    let mgr = require_git_forge(&state)?;
    let namespaces = tokio::task::spawn_blocking(move || mgr.list_account_namespaces(&account_id))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!({ "namespaces": namespaces })))
}

async fn create_remote_repo_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(account_id): AxumPath<String>,
    payload: Result<axum::Json<CreateRemoteRepoInput>, JsonRejection>,
) -> Result<(StatusCode, axum::Json<Value>), GitApiError> {
    let mgr = require_git_forge(&state)?;
    let input = parse_json(payload, None)?;
    if input.name.trim().is_empty() {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "repository name is required",
        ));
    }
    let created = tokio::task::spawn_blocking(move || mgr.create_remote_repo(&account_id, &input))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok((StatusCode::CREATED, axum::Json(json!(created))))
}

async fn list_watched_repos_handler(
    State(state): State<Arc<AppServerState>>,
) -> Result<axum::Json<Value>, GitApiError> {
    let mgr = require_git_forge(&state)?;
    let repos = tokio::task::spawn_blocking(move || mgr.list_watched_repos())
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(axum::Json(json!({ "repos": repos })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddWatchedRepoRequest {
    #[serde(default)]
    account_id: String,
    #[serde(default)]
    full_name: String,
    #[serde(default)]
    notify_new_pr: Option<bool>,
}

async fn add_watched_repo_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<axum::Json<AddWatchedRepoRequest>, JsonRejection>,
) -> Result<(StatusCode, axum::Json<Value>), GitApiError> {
    let mgr = require_git_forge(&state)?;
    let body = parse_json(payload, None)?;
    if body.account_id.trim().is_empty() {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "accountId is required",
        ));
    }
    if body.full_name.trim().is_empty() {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "fullName is required",
        ));
    }
    let notify = body.notify_new_pr.unwrap_or(true);
    let repo = tokio::task::spawn_blocking(move || {
        mgr.add_watched_repo(&body.account_id, &body.full_name, notify)
    })
    .await
    .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok((StatusCode::CREATED, axum::Json(json!(repo))))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateWatchedRepoRequest {
    #[serde(default)]
    notify_new_pr: Option<bool>,
}

async fn update_watched_repo_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(repo_id): AxumPath<String>,
    payload: Result<axum::Json<UpdateWatchedRepoRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitApiError> {
    let mgr = require_git_forge(&state)?;
    let body = parse_json(payload, None)?;
    let Some(notify) = body.notify_new_pr else {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "notifyNewPr is required",
        ));
    };
    let repo = tokio::task::spawn_blocking(move || mgr.update_watched_repo(&repo_id, notify))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!(repo)))
}

async fn delete_watched_repo_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(repo_id): AxumPath<String>,
) -> Result<axum::Json<Value>, GitApiError> {
    let mgr = require_git_forge(&state)?;
    tokio::task::spawn_blocking(move || mgr.delete_watched_repo(&repo_id))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!({ "ok": true })))
}

async fn list_repo_branches_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(repo_id): AxumPath<String>,
    Query(query): Query<SearchQuery>,
) -> Result<axum::Json<Value>, GitApiError> {
    let mgr = require_git_forge(&state)?;
    let branches = tokio::task::spawn_blocking(move || mgr.list_repo_branches(&repo_id, &query.q))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!({ "branches": branches })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListPrsQuery {
    #[serde(default)]
    repo_id: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    refresh: String,
}

async fn list_prs_handler(
    State(state): State<Arc<AppServerState>>,
    Query(query): Query<ListPrsQuery>,
) -> Result<axum::Json<Value>, GitApiError> {
    let mgr = require_git_forge(&state)?;
    let refresh = matches!(
        query.refresh.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes"
    );
    let repo_id = {
        let trimmed = query.repo_id.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };
    let state_filter = query.state;
    let prs = tokio::task::spawn_blocking(move || {
        mgr.list_prs(repo_id.as_deref(), &state_filter, refresh)
    })
    .await
    .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!({ "prs": prs })))
}

async fn get_pr_detail_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number)): AxumPath<(String, i64)>,
) -> Result<axum::Json<Value>, GitApiError> {
    if number <= 0 {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid pull request number",
        ));
    }
    let mgr = require_git_forge(&state)?;
    let detail = tokio::task::spawn_blocking(move || mgr.get_pr_detail(&repo_id, number))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!(detail)))
}

#[derive(Debug, Default, Deserialize)]
struct DiffFileQuery {
    #[serde(default)]
    path: String,
}

async fn get_pr_file_diff_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number)): AxumPath<(String, i64)>,
    Query(query): Query<DiffFileQuery>,
) -> Result<axum::Json<Value>, GitApiError> {
    if number <= 0 {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid pull request number",
        ));
    }
    if query.path.trim().is_empty() {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "path is required",
        ));
    }
    let mgr = require_git_forge(&state)?;
    let diff =
        tokio::task::spawn_blocking(move || mgr.get_pr_file_diff(&repo_id, number, &query.path))
            .await
            .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!(diff)))
}

#[derive(Debug, Default, Deserialize)]
struct CommentPrRequest {
    #[serde(default)]
    body: String,
}

async fn comment_pr_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number)): AxumPath<(String, i64)>,
    payload: Result<axum::Json<CommentPrRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitApiError> {
    if number <= 0 {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid pull request number",
        ));
    }
    let mgr = require_git_forge(&state)?;
    let body = parse_json(payload, None)?;
    if body.body.trim().is_empty() {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "comment body is required",
        ));
    }
    tokio::task::spawn_blocking(move || mgr.comment_pr(&repo_id, number, &body.body))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!({ "ok": true })))
}

#[derive(Debug, Default, Deserialize)]
struct ReviewDraftQuery {
    #[serde(default)]
    revalidate: String,
}

async fn get_pr_review_draft_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number)): AxumPath<(String, i64)>,
    Query(query): Query<ReviewDraftQuery>,
) -> Result<axum::Json<Value>, GitApiError> {
    validate_pr_target(&repo_id, number)?;
    let mgr = require_git_forge(&state)?;
    let revalidate = matches!(
        query.revalidate.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes"
    );
    let draft = tokio::task::spawn_blocking(move || {
        if revalidate {
            mgr.revalidate_review_draft(&repo_id, number)
        } else {
            mgr.get_review_draft(&repo_id, number)
        }
    })
    .await
    .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!(draft.unwrap_or_default())))
}

async fn save_pr_review_draft_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number)): AxumPath<(String, i64)>,
    payload: Result<axum::Json<PRReviewDraft>, JsonRejection>,
) -> Result<axum::Json<Value>, GitApiError> {
    validate_pr_target(&repo_id, number)?;
    let mgr = require_git_forge(&state)?;
    let draft = parse_json(payload, None)?;
    for comment in &draft.comments {
        if comment.body.trim().is_empty() {
            return Err(GitApiError::new(
                StatusCode::BAD_REQUEST,
                "draft comment body is required",
            ));
        }
        if !comment.out_of_diff {
            if comment.file_path.trim().is_empty() {
                return Err(GitApiError::new(
                    StatusCode::BAD_REQUEST,
                    "draft comment filePath is required",
                ));
            }
            if comment.line == 0 {
                return Err(GitApiError::new(
                    StatusCode::BAD_REQUEST,
                    "draft comment line must be greater than 0",
                ));
            }
        }
    }
    let saved = tokio::task::spawn_blocking(move || mgr.save_review_draft(&repo_id, number, draft))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!(saved)))
}

async fn delete_pr_review_draft_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number)): AxumPath<(String, i64)>,
) -> Result<axum::Json<Value>, GitApiError> {
    validate_pr_target(&repo_id, number)?;
    let mgr = require_git_forge(&state)?;
    tokio::task::spawn_blocking(move || mgr.delete_review_draft(&repo_id, number))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!({ "ok": true })))
}

async fn revalidate_pr_review_draft_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number)): AxumPath<(String, i64)>,
) -> Result<axum::Json<Value>, GitApiError> {
    validate_pr_target(&repo_id, number)?;
    let mgr = require_git_forge(&state)?;
    let draft = tokio::task::spawn_blocking(move || mgr.revalidate_review_draft(&repo_id, number))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!(draft.unwrap_or_default())))
}

async fn review_pr_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number)): AxumPath<(String, i64)>,
    payload: Result<axum::Json<PRReviewInput>, JsonRejection>,
) -> Result<axum::Json<Value>, GitApiError> {
    validate_pr_target(&repo_id, number)?;
    let mgr = require_git_forge(&state)?;
    let input = parse_json(payload, None)?;
    let action = input.action.trim().to_ascii_lowercase();
    match action.as_str() {
        "approve" => {}
        "request_changes" | "comment" => {
            if input.body.trim().is_empty() && input.comments.is_empty() {
                return Err(GitApiError::new(
                    StatusCode::BAD_REQUEST,
                    "review body or inline comments are required",
                ));
            }
        }
        _ => {
            return Err(GitApiError::new(
                StatusCode::BAD_REQUEST,
                "unsupported review action",
            ));
        }
    }
    for comment in &input.comments {
        if comment.body.trim().is_empty() {
            return Err(GitApiError::new(
                StatusCode::BAD_REQUEST,
                "inline review comment body is required",
            ));
        }
    }
    let result = tokio::task::spawn_blocking(move || mgr.review_pr(&repo_id, number, &input))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!(result)))
}

#[derive(Debug, Default, Deserialize)]
struct ReplyThreadRequest {
    #[serde(default)]
    body: String,
}

async fn reply_pr_thread_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number, thread_id)): AxumPath<(String, i64, String)>,
    payload: Result<axum::Json<ReplyThreadRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitApiError> {
    validate_pr_target(&repo_id, number)?;
    if thread_id.trim().is_empty() {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "thread_id is required",
        ));
    }
    let mgr = require_git_forge(&state)?;
    let body = parse_json(payload, None)?;
    if body.body.trim().is_empty() {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "reply body is required",
        ));
    }
    tokio::task::spawn_blocking(move || {
        mgr.reply_review_thread(&repo_id, number, &thread_id, &body.body)
    })
    .await
    .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!({ "ok": true })))
}

#[derive(Debug, Default, Deserialize)]
struct ResolveThreadRequest {
    #[serde(default)]
    resolved: Option<bool>,
}

async fn resolve_pr_thread_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number, thread_id)): AxumPath<(String, i64, String)>,
    payload: Result<axum::Json<ResolveThreadRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitApiError> {
    validate_pr_target(&repo_id, number)?;
    if thread_id.trim().is_empty() {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "thread_id is required",
        ));
    }
    let mgr = require_git_forge(&state)?;
    let body = parse_json(payload, None)?;
    let Some(resolved) = body.resolved else {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "resolved is required",
        ));
    };
    tokio::task::spawn_blocking(move || {
        mgr.resolve_review_thread(&repo_id, number, &thread_id, resolved)
    })
    .await
    .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!({ "ok": true, "resolved": resolved })))
}

async fn start_pr_agent_review_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number)): AxumPath<(String, i64)>,
    raw_body: axum::body::Bytes,
) -> Result<(StatusCode, axum::Json<Value>), GitApiError> {
    validate_pr_target(&repo_id, number)?;
    let runner = require_pr_review_runner(&state)?;
    let req: PRAgentReviewRequest = if raw_body.iter().all(|b| b.is_ascii_whitespace()) {
        PRAgentReviewRequest::default()
    } else {
        serde_json::from_slice(&raw_body)
            .map_err(|err| GitApiError::new(StatusCode::BAD_REQUEST, err.to_string()))?
    };
    let draft =
        tokio::task::spawn_blocking(move || runner.start_agent_review(&repo_id, number, req))
            .await
            .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok((StatusCode::ACCEPTED, axum::Json(json!(draft))))
}

async fn cancel_pr_agent_review_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number)): AxumPath<(String, i64)>,
) -> Result<axum::Json<Value>, GitApiError> {
    validate_pr_target(&repo_id, number)?;
    let runner = require_pr_review_runner(&state)?;
    let draft = tokio::task::spawn_blocking(move || runner.cancel_agent_review(&repo_id, number))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!(draft)))
}

async fn create_pr_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(repo_id): AxumPath<String>,
    raw_body: axum::body::Bytes,
) -> Result<axum::Json<agent_desk_core::gitforge::models::PRCreateResult>, GitApiError> {
    let mgr = require_git_forge(&state)?;
    let input: agent_desk_core::gitforge::models::PRCreateInput = serde_json::from_slice(&raw_body)
        .map_err(|_| GitApiError::new(StatusCode::BAD_REQUEST, "invalid json payload"))?;
    let result = tokio::task::spawn_blocking(move || mgr.create_pr(&repo_id, &input))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(result))
}

async fn merge_pr_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number)): AxumPath<(String, i64)>,
    raw_body: axum::body::Bytes,
) -> Result<axum::Json<Value>, GitApiError> {
    if number <= 0 {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid pull request number",
        ));
    }
    let mgr = require_git_forge(&state)?;
    let input: PRMergeInput = if raw_body.iter().all(|b| b.is_ascii_whitespace()) {
        PRMergeInput::default()
    } else {
        serde_json::from_slice(&raw_body)
            .map_err(|_| GitApiError::new(StatusCode::BAD_REQUEST, "invalid json payload"))?
    };
    let method = input.method.trim().to_ascii_lowercase();
    if !matches!(method.as_str(), "" | "merge" | "squash" | "rebase") {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "unsupported merge method",
        ));
    }
    let res = tokio::task::spawn_blocking(move || mgr.merge_pr(&repo_id, number, &input))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!(res)))
}

async fn cherry_pick_pr_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((repo_id, number)): AxumPath<(String, i64)>,
    payload: Result<axum::Json<PRCherryPickInput>, JsonRejection>,
) -> Result<axum::Json<Value>, GitApiError> {
    if number <= 0 {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid pull request number",
        ));
    }
    let mgr = require_git_forge(&state)?;
    let input = parse_json(payload, None)?;
    if input.target_branch.trim().is_empty() {
        return Err(GitApiError::new(
            StatusCode::BAD_REQUEST,
            "targetBranch is required",
        ));
    }
    let res = tokio::task::spawn_blocking(move || mgr.cherry_pick_pr(&repo_id, number, &input))
        .await
        .map_err(|e| GitApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| GitApiError::from_gitforge(e, None))?;
    Ok(axum::Json(json!(res)))
}
