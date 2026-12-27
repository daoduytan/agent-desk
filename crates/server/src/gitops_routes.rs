use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use agent_desk_core::gitdiff::{
    DiffFileGroup, DiffHunk, compute_workspace_file_diff_for_group, resolve_git_repo_root,
};
use agent_desk_core::gitops::{
    GitOpsError, branches, commit, discard_file, discard_hunk, read_repo_status, stage_all,
    stage_file, stage_hunk, stash, unstage_all, unstage_file, unstage_hunk,
};
use agent_desk_core::models::CoreError;
use agent_desk_core::review_prompt::{
    InlineReviewComment, MAX_COMMIT_DIFF_BYTES, MAX_REVIEW_DIFF_BYTES, ReviewFocusPreset,
    ReviewPromptInput, build_commit_message_prompt, build_review_prompt,
};
use axum::Router;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::routes::{ApiError, AppServerState, resolve_session, validate_workspace_dir};

const MAX_GITOPS_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Builds the protected `/api/sessions/{id}/git/*` sub-router (body-limited to 2 MiB).
pub(crate) fn build_gitops_router() -> Router<Arc<AppServerState>> {
    Router::new()
        .route("/api/sessions/{id}/git/status", get(get_git_status_handler))
        .route("/api/sessions/{id}/git/stage", post(stage_handler))
        .route("/api/sessions/{id}/git/unstage", post(unstage_handler))
        .route("/api/sessions/{id}/git/discard", post(discard_handler))
        .route(
            "/api/sessions/{id}/git/stage/hunk",
            post(stage_hunk_handler),
        )
        .route(
            "/api/sessions/{id}/git/unstage/hunk",
            post(unstage_hunk_handler),
        )
        .route(
            "/api/sessions/{id}/git/discard/hunk",
            post(discard_hunk_handler),
        )
        .route("/api/sessions/{id}/git/commit", post(commit_handler))
        .route("/api/sessions/{id}/git/push", post(push_handler))
        .route("/api/sessions/{id}/git/pull", post(pull_handler))
        .route(
            "/api/sessions/{id}/git/branches",
            get(list_branches_handler).post(create_branch_handler),
        )
        .route(
            "/api/sessions/{id}/git/branches/switch",
            post(switch_branch_handler),
        )
        .route("/api/sessions/{id}/git/stash", get(list_stashes_handler))
        .route(
            "/api/sessions/{id}/git/stash/push",
            post(push_stash_handler),
        )
        .route("/api/sessions/{id}/git/stash/pop", post(pop_stash_handler))
        .route("/api/sessions/{id}/git/log", get(list_commits_handler))
        .route(
            "/api/sessions/{id}/git/review-prompt",
            post(review_prompt_handler),
        )
        .route(
            "/api/sessions/{id}/git/commit-message-prompt",
            post(commit_message_prompt_handler),
        )
        .layer(DefaultBodyLimit::max(MAX_GITOPS_BODY_BYTES))
}

/// Structured HTTP error response for `/api/sessions/{id}/git/*`.
struct GitOpsApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl GitOpsApiError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    fn from_api_error(err: ApiError) -> Self {
        let code = err.code.unwrap_or_else(|| match err.status {
            StatusCode::NOT_FOUND => "not_found",
            StatusCode::UNAUTHORIZED => "unauthorized",
            StatusCode::FORBIDDEN => "forbidden",
            StatusCode::CONFLICT => "conflict",
            StatusCode::BAD_REQUEST => {
                if err.message.contains("allowed roots") {
                    "outside_allowed_roots"
                } else {
                    "bad_request"
                }
            }
            _ => "internal_error",
        });
        Self::new(err.status, code, err.message)
    }

    fn from_gitops(err: GitOpsError) -> Self {
        match err {
            GitOpsError::NotGitRepo(msg) => Self::new(StatusCode::BAD_REQUEST, "not_git_repo", msg),
            GitOpsError::InvalidPath(msg) => {
                if msg.contains("allowed roots") {
                    Self::new(StatusCode::FORBIDDEN, "outside_allowed_roots", msg)
                } else {
                    Self::new(StatusCode::BAD_REQUEST, "invalid_path", msg)
                }
            }
            GitOpsError::InvalidRef(msg) => Self::new(StatusCode::BAD_REQUEST, "invalid_ref", msg),
            GitOpsError::EmptyCommitMessage(msg) => {
                Self::new(StatusCode::BAD_REQUEST, "empty_commit_message", msg)
            }
            GitOpsError::NothingToCommit(msg) => {
                Self::new(StatusCode::CONFLICT, "nothing_to_commit", msg)
            }
            GitOpsError::NoUpstream(msg) => Self::new(StatusCode::CONFLICT, "no_upstream", msg),
            GitOpsError::NonFastForward(msg) => {
                Self::new(StatusCode::CONFLICT, "non_fast_forward", msg)
            }
            GitOpsError::Timeout(msg) => Self::new(StatusCode::GATEWAY_TIMEOUT, "git_timeout", msg),
            GitOpsError::CommandFailed(msg) => {
                Self::new(StatusCode::UNPROCESSABLE_ENTITY, "git_command_failed", msg)
            }
            GitOpsError::Parse(msg) => {
                Self::new(StatusCode::INTERNAL_SERVER_ERROR, "git_parse_error", msg)
            }
            GitOpsError::SpawnFailed(msg) | GitOpsError::Io(msg) => {
                Self::new(StatusCode::INTERNAL_SERVER_ERROR, "git_io_error", msg)
            }
        }
    }

    fn from_core(err: CoreError) -> Self {
        match err {
            CoreError::Git(msg) => {
                if msg.contains("allowed roots") {
                    Self::new(StatusCode::FORBIDDEN, "outside_allowed_roots", msg)
                } else if msg.starts_with("diff file not found") {
                    Self::new(StatusCode::NOT_FOUND, "diff_file_not_found", msg)
                } else {
                    Self::new(StatusCode::BAD_REQUEST, "git_error", msg)
                }
            }
            other => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                other.to_string(),
            ),
        }
    }
}

impl IntoResponse for GitOpsApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            axum::Json(json!({
                "error": self.message,
                "code": self.code,
            })),
        )
            .into_response()
    }
}

fn parse_json<T>(payload: Result<axum::Json<T>, JsonRejection>) -> Result<T, GitOpsApiError> {
    payload.map(|axum::Json(v)| v).map_err(|err| {
        GitOpsApiError::new(StatusCode::BAD_REQUEST, "invalid_json", err.body_text())
    })
}

fn join_err(err: tokio::task::JoinError) -> GitOpsApiError {
    GitOpsApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "task_failed",
        format!("git task failed: {err}"),
    )
}

async fn resolve_session_workspace(
    state: &Arc<AppServerState>,
    session_id: &str,
) -> Result<(PathBuf, Option<Vec<PathBuf>>), GitOpsApiError> {
    let session = resolve_session(state, session_id)
        .await
        .map_err(GitOpsApiError::from_api_error)?;
    let raw_ws = session.workspace_path.trim().to_string();
    if raw_ws.is_empty() {
        return Err(GitOpsApiError::new(
            StatusCode::BAD_REQUEST,
            "missing_workspace",
            "session does not have a workspace path",
        ));
    }

    let allowed_roots = state.live_allowed_roots();
    let roots_for_check = allowed_roots.clone();
    let workspace = tokio::task::spawn_blocking(move || {
        validate_workspace_dir(&raw_ws, roots_for_check.as_deref())
    })
    .await
    .map_err(join_err)?
    .map_err(|err| {
        if err.message.contains("allowed roots") {
            GitOpsApiError::new(StatusCode::FORBIDDEN, "outside_allowed_roots", err.message)
        } else {
            GitOpsApiError::from_api_error(err)
        }
    })?;

    Ok((workspace, allowed_roots))
}

fn resolve_repo_root_blocking(
    workspace: &Path,
    allowed_roots: Option<&[PathBuf]>,
) -> Result<PathBuf, GitOpsApiError> {
    resolve_git_repo_root(workspace, allowed_roots)
        .map_err(GitOpsApiError::from_core)?
        .ok_or_else(|| {
            GitOpsApiError::new(
                StatusCode::BAD_REQUEST,
                "not_git_repo",
                "workspace is not a Git repository",
            )
        })
}

async fn get_git_status_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let status =
        tokio::task::spawn_blocking(move || read_repo_status(&workspace, allowed_roots.as_deref()))
            .await
            .map_err(join_err)?
            .map_err(GitOpsApiError::from_gitops)?;
    Ok(axum::Json(json!(status)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StageRequest {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    all: bool,
}

async fn stage_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<axum::Json<StageRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let body = parse_json(payload)?;
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let status = tokio::task::spawn_blocking(move || {
        let repo_root = resolve_repo_root_blocking(&workspace, allowed_roots.as_deref())?;
        if body.all {
            stage_all(&repo_root).map_err(GitOpsApiError::from_gitops)?;
        } else {
            let path = body
                .path
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .ok_or_else(|| {
                    GitOpsApiError::new(
                        StatusCode::BAD_REQUEST,
                        "missing_path",
                        "path or all=true is required",
                    )
                })?;
            stage_file(&repo_root, path).map_err(GitOpsApiError::from_gitops)?;
        }
        read_repo_status(&repo_root, allowed_roots.as_deref()).map_err(GitOpsApiError::from_gitops)
    })
    .await
    .map_err(join_err)??;
    Ok(axum::Json(json!(status)))
}

async fn unstage_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<axum::Json<StageRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let body = parse_json(payload)?;
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let status = tokio::task::spawn_blocking(move || {
        let repo_root = resolve_repo_root_blocking(&workspace, allowed_roots.as_deref())?;
        if body.all {
            unstage_all(&repo_root).map_err(GitOpsApiError::from_gitops)?;
        } else {
            let path = body
                .path
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .ok_or_else(|| {
                    GitOpsApiError::new(
                        StatusCode::BAD_REQUEST,
                        "missing_path",
                        "path or all=true is required",
                    )
                })?;
            unstage_file(&repo_root, path).map_err(GitOpsApiError::from_gitops)?;
        }
        read_repo_status(&repo_root, allowed_roots.as_deref()).map_err(GitOpsApiError::from_gitops)
    })
    .await
    .map_err(join_err)??;
    Ok(axum::Json(json!(status)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscardFileRequest {
    #[serde(default)]
    path: String,
}

async fn discard_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<axum::Json<DiscardFileRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let body = parse_json(payload)?;
    if body.path.trim().is_empty() {
        return Err(GitOpsApiError::new(
            StatusCode::BAD_REQUEST,
            "missing_path",
            "path is required",
        ));
    }
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let status = tokio::task::spawn_blocking(move || {
        let repo_root = resolve_repo_root_blocking(&workspace, allowed_roots.as_deref())?;
        discard_file(&repo_root, body.path.trim()).map_err(GitOpsApiError::from_gitops)?;
        read_repo_status(&repo_root, allowed_roots.as_deref()).map_err(GitOpsApiError::from_gitops)
    })
    .await
    .map_err(join_err)??;
    Ok(axum::Json(json!(status)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HunkActionRequest {
    path: String,
    hunk: DiffHunk,
}

async fn stage_hunk_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<axum::Json<HunkActionRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    run_hunk_action(state, session_id, payload, stage_hunk).await
}

async fn unstage_hunk_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<axum::Json<HunkActionRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    run_hunk_action(state, session_id, payload, unstage_hunk).await
}

async fn discard_hunk_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<axum::Json<HunkActionRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    run_hunk_action(state, session_id, payload, discard_hunk).await
}

async fn run_hunk_action(
    state: Arc<AppServerState>,
    session_id: String,
    payload: Result<axum::Json<HunkActionRequest>, JsonRejection>,
    op: fn(&Path, &str, &DiffHunk) -> Result<(), GitOpsError>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let body = parse_json(payload)?;
    if body.path.trim().is_empty() {
        return Err(GitOpsApiError::new(
            StatusCode::BAD_REQUEST,
            "missing_path",
            "path is required",
        ));
    }
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let status = tokio::task::spawn_blocking(move || {
        let repo_root = resolve_repo_root_blocking(&workspace, allowed_roots.as_deref())?;
        op(&repo_root, body.path.trim(), &body.hunk).map_err(GitOpsApiError::from_gitops)?;
        read_repo_status(&repo_root, allowed_roots.as_deref()).map_err(GitOpsApiError::from_gitops)
    })
    .await
    .map_err(join_err)??;
    Ok(axum::Json(json!(status)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitRequest {
    #[serde(default)]
    message: String,
}

async fn commit_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<axum::Json<CommitRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let body = parse_json(payload)?;
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let outcome = tokio::task::spawn_blocking(move || {
        commit::commit_staged(&workspace, allowed_roots.as_deref(), &body.message)
    })
    .await
    .map_err(join_err)?
    .map_err(GitOpsApiError::from_gitops)?;
    Ok(axum::Json(json!(outcome)))
}

async fn push_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let outcome =
        tokio::task::spawn_blocking(move || commit::push(&workspace, allowed_roots.as_deref()))
            .await
            .map_err(join_err)?
            .map_err(GitOpsApiError::from_gitops)?;
    Ok(axum::Json(json!(outcome)))
}

async fn pull_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let outcome =
        tokio::task::spawn_blocking(move || commit::pull(&workspace, allowed_roots.as_deref()))
            .await
            .map_err(join_err)?
            .map_err(GitOpsApiError::from_gitops)?;
    Ok(axum::Json(json!(outcome)))
}

async fn list_branches_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let list = tokio::task::spawn_blocking(move || {
        branches::list_branches(&workspace, allowed_roots.as_deref())
    })
    .await
    .map_err(join_err)?
    .map_err(GitOpsApiError::from_gitops)?;
    Ok(axum::Json(json!({ "branches": list })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateBranchRequest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    start_point: Option<String>,
}

async fn create_branch_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<axum::Json<CreateBranchRequest>, JsonRejection>,
) -> Result<(StatusCode, axum::Json<Value>), GitOpsApiError> {
    let body = parse_json(payload)?;
    if body.name.trim().is_empty() {
        return Err(GitOpsApiError::new(
            StatusCode::BAD_REQUEST,
            "missing_branch_name",
            "branch name is required",
        ));
    }
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let created = tokio::task::spawn_blocking(move || {
        branches::create_branch(
            &workspace,
            allowed_roots.as_deref(),
            &body.name,
            body.start_point.as_deref(),
        )
    })
    .await
    .map_err(join_err)?
    .map_err(GitOpsApiError::from_gitops)?;
    Ok((StatusCode::CREATED, axum::Json(json!(created))))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SwitchBranchRequest {
    #[serde(default)]
    name: String,
}

async fn switch_branch_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<axum::Json<SwitchBranchRequest>, JsonRejection>,
) -> Result<Response, GitOpsApiError> {
    let body = parse_json(payload)?;
    if body.name.trim().is_empty() {
        return Err(GitOpsApiError::new(
            StatusCode::BAD_REQUEST,
            "missing_branch_name",
            "branch name is required",
        ));
    }
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let outcome = tokio::task::spawn_blocking(move || {
        branches::switch_branch(&workspace, allowed_roots.as_deref(), &body.name)
    })
    .await
    .map_err(join_err)?
    .map_err(GitOpsApiError::from_gitops)?;

    match outcome {
        branches::SwitchBranchOutcome::Switched {
            branch,
            previous_branch,
        } => Ok((
            StatusCode::OK,
            axum::Json(json!({
                "status": "switched",
                "branch": branch,
                "previousBranch": previous_branch,
            })),
        )
            .into_response()),
        branches::SwitchBranchOutcome::DirtyTree(dirty) => Ok((
            StatusCode::CONFLICT,
            axum::Json(json!({
                "error": "working tree has uncommitted changes",
                "code": "dirty_working_tree",
                "status": "dirtyTree",
                "dirty": dirty,
            })),
        )
            .into_response()),
    }
}

async fn list_stashes_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let stashes = tokio::task::spawn_blocking(move || {
        stash::list_stashes(&workspace, allowed_roots.as_deref())
    })
    .await
    .map_err(join_err)?
    .map_err(GitOpsApiError::from_gitops)?;
    Ok(axum::Json(json!({ "stashes": stashes })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PushStashRequest {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    include_untracked: bool,
}

async fn push_stash_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<axum::Json<PushStashRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let body = parse_json(payload)?;
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let entry = tokio::task::spawn_blocking(move || {
        stash::push_stash(
            &workspace,
            allowed_roots.as_deref(),
            body.message.as_deref(),
            body.include_untracked,
        )
    })
    .await
    .map_err(join_err)?
    .map_err(GitOpsApiError::from_gitops)?;
    Ok(axum::Json(json!({
        "saved": entry.is_some(),
        "stash": entry,
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PopStashRequest {
    #[serde(default, rename = "ref")]
    stash_ref: Option<String>,
}

async fn pop_stash_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    raw_body: axum::body::Bytes,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let body: PopStashRequest = if raw_body.iter().all(|b| b.is_ascii_whitespace()) {
        PopStashRequest::default()
    } else {
        serde_json::from_slice(&raw_body).map_err(|err| {
            GitOpsApiError::new(StatusCode::BAD_REQUEST, "invalid_json", err.to_string())
        })?
    };
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    tokio::task::spawn_blocking(move || {
        stash::pop_stash(
            &workspace,
            allowed_roots.as_deref(),
            body.stash_ref.as_deref(),
        )
    })
    .await
    .map_err(join_err)?
    .map_err(GitOpsApiError::from_gitops)?;
    Ok(axum::Json(json!({ "ok": true })))
}

#[derive(Debug, Default, Deserialize)]
struct CommitLogQuery {
    limit: Option<usize>,
}

async fn list_commits_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    query: Result<Query<CommitLogQuery>, QueryRejection>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let Query(params) = query.map_err(|err| {
        GitOpsApiError::new(StatusCode::BAD_REQUEST, "invalid_query", err.body_text())
    })?;
    let limit = params.limit.unwrap_or(commit::DEFAULT_COMMIT_LOG_LIMIT);
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let commits = tokio::task::spawn_blocking(move || {
        commit::list_commits(&workspace, allowed_roots.as_deref(), limit)
    })
    .await
    .map_err(join_err)?
    .map_err(GitOpsApiError::from_gitops)?;
    Ok(axum::Json(json!({ "commits": commits })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewPromptRequest {
    #[serde(default)]
    diff: Option<String>,
    #[serde(default)]
    comments: Vec<InlineReviewComment>,
    #[serde(default)]
    focus_preset: ReviewFocusPreset,
    #[serde(default)]
    custom_focus: Option<String>,
    #[serde(default)]
    overall_note: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    group: Option<DiffFileGroup>,
}

async fn review_prompt_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<axum::Json<ReviewPromptRequest>, JsonRejection>,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let body = parse_json(payload)?;
    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;

    let diff_text = if let Some(explicit) = body.diff.filter(|d| !d.trim().is_empty()) {
        explicit
    } else {
        let path_opt = body
            .path
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        let group = body.group;
        tokio::task::spawn_blocking(move || {
            collect_review_diff_text(
                &workspace,
                allowed_roots.as_deref(),
                path_opt.as_deref(),
                group,
            )
        })
        .await
        .map_err(join_err)??
    };

    let input = ReviewPromptInput {
        diff: diff_text,
        comments: body.comments,
        focus_preset: body.focus_preset,
        custom_focus: body.custom_focus,
        overall_note: body.overall_note,
    };
    let prompt = build_review_prompt(&input);

    Ok(axum::Json(json!({
        "prompt": prompt,
        "focusPreset": input.focus_preset,
        "commentCount": input.comments.len(),
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitMessagePromptRequest {
    #[serde(default)]
    diff: Option<String>,
}

async fn commit_message_prompt_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    raw_body: axum::body::Bytes,
) -> Result<axum::Json<Value>, GitOpsApiError> {
    let body: CommitMessagePromptRequest = if raw_body.iter().all(|b| b.is_ascii_whitespace()) {
        CommitMessagePromptRequest::default()
    } else {
        serde_json::from_slice(&raw_body).map_err(|err| {
            GitOpsApiError::new(StatusCode::BAD_REQUEST, "invalid_json", err.to_string())
        })?
    };

    let (workspace, allowed_roots) = resolve_session_workspace(&state, &session_id).await?;
    let staged_diff = if let Some(explicit) = body.diff.filter(|d| !d.trim().is_empty()) {
        explicit
    } else {
        tokio::task::spawn_blocking(move || {
            let repo_root = resolve_repo_root_blocking(&workspace, allowed_roots.as_deref())?;
            read_git_diff_text(
                &repo_root,
                &["diff", "--cached", "--no-color"],
                MAX_COMMIT_DIFF_BYTES,
            )
        })
        .await
        .map_err(join_err)??
    };

    let has_staged = !staged_diff.trim().is_empty();
    let prompt = build_commit_message_prompt(&staged_diff);

    Ok(axum::Json(json!({
        "prompt": prompt,
        "hasStagedDiff": has_staged,
    })))
}

fn collect_review_diff_text(
    workspace: &Path,
    allowed_roots: Option<&[PathBuf]>,
    path: Option<&str>,
    group: Option<DiffFileGroup>,
) -> Result<String, GitOpsApiError> {
    let repo_root = resolve_repo_root_blocking(workspace, allowed_roots)?;
    if let Some(rel_path) = path {
        let file_diff = compute_workspace_file_diff_for_group(
            &repo_root,
            allowed_roots,
            rel_path,
            None,
            None,
            group,
        )
        .map_err(GitOpsApiError::from_core)?;
        let mut out = String::new();
        out.push_str(&format!("diff --git a/{rel_path} b/{rel_path}\n"));
        for hunk in file_diff.hunks {
            out.push_str(&hunk.header);
            out.push('\n');
            for line in hunk.lines {
                let prefix = match line.line_type {
                    agent_desk_core::gitdiff::DiffLineType::Add => '+',
                    agent_desk_core::gitdiff::DiffLineType::Del => '-',
                    agent_desk_core::gitdiff::DiffLineType::Context => ' ',
                };
                out.push(prefix);
                out.push_str(&line.content);
                out.push('\n');
            }
        }
        return Ok(out);
    }

    let args: &[&str] = match group {
        Some(DiffFileGroup::Staged) => &["diff", "--cached", "--no-color"],
        _ => &["diff", "--no-color"],
    };
    let text = read_git_diff_text(&repo_root, args, MAX_REVIEW_DIFF_BYTES)?;
    if text.trim().is_empty() && group.is_none() {
        return read_git_diff_text(
            &repo_root,
            &["diff", "--cached", "--no-color"],
            MAX_REVIEW_DIFF_BYTES,
        );
    }
    Ok(text)
}

fn read_git_diff_text(
    repo_root: &Path,
    args: &[&str],
    max_bytes: usize,
) -> Result<String, GitOpsApiError> {
    let output = Command::new("git")
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(repo_root)
        .output()
        .map_err(|err| {
            GitOpsApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "git_io_error",
                format!("failed to run git diff: {err}"),
            )
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(GitOpsApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "git_command_failed",
            if stderr.is_empty() {
                "git diff failed".to_string()
            } else {
                stderr
            },
        ));
    }
    let cap = max_bytes.saturating_add(16);
    let slice = if output.stdout.len() > cap {
        &output.stdout[..cap]
    } else {
        &output.stdout[..]
    };
    Ok(String::from_utf8_lossy(slice).into_owned())
}
