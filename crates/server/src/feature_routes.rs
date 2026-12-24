use std::sync::Arc;

use agent_desk_core::feature::{
    CreateFeatureInput, CreateTaskInput, FeatureAdvanceMode, FeatureError, FeatureManager,
    FeatureView, UpdateFeatureInput, UpdateTaskInput,
};
use agent_desk_core::workflow::{
    CancelRunInput, CheckpointDecisionInput, ResumeRunInput, WorkflowEngine,
};
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::routes::{
    ApiError, AppServerState, MAX_WORKFLOW_BODY_BYTES, map_workflow_error, now_epoch_ms,
    parse_optional_workflow_json, parse_workflow_json, require_settings_store,
    require_workflow_engine, validate_workspace_dir,
};

/// Builds the protected `/api/features*` sub-router (body-limited to 1 MiB).
pub(crate) fn build_feature_router() -> Router<Arc<AppServerState>> {
    Router::new()
        .route(
            "/api/features",
            get(list_features_handler).post(create_feature_handler),
        )
        .route(
            "/api/features/{id}",
            get(get_feature_handler)
                .patch(update_feature_handler)
                .delete(delete_feature_handler),
        )
        .route(
            "/api/features/{id}/brainstorm",
            post(start_feature_brainstorm_handler),
        )
        .route(
            "/api/features/{id}/spec",
            patch(update_feature_spec_handler),
        )
        .route(
            "/api/features/{id}/spec/draft",
            post(draft_feature_spec_handler),
        )
        .route(
            "/api/features/{id}/spec/approve",
            post(approve_feature_spec_handler),
        )
        .route(
            "/api/features/{id}/spec/export",
            post(export_feature_spec_handler),
        )
        .route("/api/features/{id}/plan", post(plan_feature_handler))
        .route("/api/features/{id}/confirm", post(confirm_feature_handler))
        .route("/api/features/{id}/tasks", post(add_feature_task_handler))
        .route(
            "/api/features/{id}/tasks/reorder",
            post(reorder_feature_tasks_handler),
        )
        .route(
            "/api/features/{id}/tasks/{taskId}",
            patch(update_feature_task_handler).delete(delete_feature_task_handler),
        )
        .route("/api/features/{id}/run", post(run_feature_handler))
        .route(
            "/api/features/{id}/tasks/{taskId}/run",
            post(run_feature_task_handler),
        )
        .route("/api/features/{id}/pause", post(pause_feature_handler))
        .route("/api/features/{id}/resume", post(resume_feature_handler))
        .route("/api/features/{id}/cancel", post(cancel_feature_handler))
        .route(
            "/api/features/{id}/checkpoint",
            post(decide_feature_checkpoint_handler),
        )
        .layer(DefaultBodyLimit::max(MAX_WORKFLOW_BODY_BYTES))
}

fn require_feature_manager(state: &AppServerState) -> Result<Arc<FeatureManager>, ApiError> {
    let _ = require_settings_store(state)?;
    state
        .feature_manager
        .as_ref()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("feature manager is unavailable"))
}

pub(crate) fn map_feature_error(err: FeatureError) -> ApiError {
    match err {
        FeatureError::NotFound { code, message } => {
            ApiError::with_code(StatusCode::NOT_FOUND, code, message)
        }
        FeatureError::InvalidInput { code, message } => {
            ApiError::with_code(StatusCode::BAD_REQUEST, code, message)
        }
        FeatureError::Conflict { code, message }
        | FeatureError::InvalidTransition { code, message } => {
            ApiError::with_code(StatusCode::CONFLICT, code, message)
        }
        FeatureError::Workflow(wf_err) => map_workflow_error(wf_err),
        FeatureError::Storage(core_err) => ApiError::internal(core_err.to_string()),
    }
}

fn verify_run_belongs_to_feature(
    engine: &WorkflowEngine,
    run_id: &str,
    feature_id: &str,
) -> Result<(), ApiError> {
    let run = engine.get_run(run_id).map_err(map_workflow_error)?;
    if run.feature_id.trim() != feature_id.trim() {
        return Err(ApiError::with_code(
            StatusCode::CONFLICT,
            "run_feature_mismatch",
            "Workflow run does not belong to this feature",
        ));
    }
    Ok(())
}

fn active_owned_run_id(
    engine: &WorkflowEngine,
    raw_run_id: &str,
    feature_id: &str,
) -> Result<Option<String>, ApiError> {
    let run_id = raw_run_id.trim();
    if run_id.is_empty() {
        return Ok(None);
    }
    let Ok(run) = engine.get_run(run_id) else {
        return Ok(None);
    };
    if !run.status.is_active() {
        return Ok(None);
    }
    if run.feature_id.trim() != feature_id.trim() {
        return Err(ApiError::with_code(
            StatusCode::CONFLICT,
            "run_feature_mismatch",
            "Workflow run does not belong to this feature",
        ));
    }
    Ok(Some(run_id.to_string()))
}

fn active_run_id_or_conflict(
    fm: &FeatureManager,
    engine: &WorkflowEngine,
    feature_id: &str,
) -> Result<String, ApiError> {
    let view = fm.get_view(feature_id).map_err(map_feature_error)?;
    let run_id = view.feature.active_run_id.trim();
    if run_id.is_empty() {
        return Err(ApiError::with_code(
            StatusCode::CONFLICT,
            "no_active_run",
            "Feature has no active run",
        ));
    }
    verify_run_belongs_to_feature(engine, run_id, feature_id)?;
    Ok(run_id.to_string())
}

fn cancellable_run_id_or_conflict(
    fm: &FeatureManager,
    engine: &WorkflowEngine,
    feature_id: &str,
) -> Result<String, ApiError> {
    let view = fm.get_view(feature_id).map_err(map_feature_error)?;
    if let Some(run_id) = active_owned_run_id(engine, &view.feature.active_run_id, feature_id)? {
        return Ok(run_id);
    }
    if let Some(run_id) = active_owned_run_id(engine, &view.feature.planning_run_id, feature_id)? {
        return Ok(run_id);
    }
    Err(ApiError::with_code(
        StatusCode::CONFLICT,
        "no_active_run",
        "Feature has no active run",
    ))
}

#[derive(Debug, Default, Deserialize)]
struct ListFeaturesQuery {
    #[serde(default)]
    project: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FeaturesResponse {
    features: Vec<FeatureView>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanFeatureRequest {
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    skip_spec_check: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DraftSpecRequest {
    #[serde(default)]
    note: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSpecRequest {
    #[serde(default)]
    spec_markdown: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportSpecResponse {
    feature: FeatureView,
    exported_path: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReorderTasksRequest {
    #[serde(default)]
    task_ids: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunFeatureRequest {
    #[serde(default)]
    advance_mode: Option<FeatureAdvanceMode>,
    #[serde(default)]
    start_from_task_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunTaskRequest {
    #[serde(default)]
    advance_mode: Option<FeatureAdvanceMode>,
}

async fn list_features_handler(
    State(state): State<Arc<AppServerState>>,
    query: Result<Query<ListFeaturesQuery>, QueryRejection>,
) -> Result<Json<FeaturesResponse>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let Query(params) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let features = tokio::task::spawn_blocking(move || fm.list_views(params.project.as_deref()))
        .await
        .map_err(|err| ApiError::internal(format!("list features task failed: {err}")))?
        .map_err(map_feature_error)?;
    Ok(Json(FeaturesResponse { features }))
}

async fn create_feature_handler(
    State(state): State<Arc<AppServerState>>,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<FeatureView>), ApiError> {
    let fm = require_feature_manager(&state)?;
    let mut input: CreateFeatureInput = parse_workflow_json(body)?;
    let allowed_roots = state.live_allowed_roots();
    let canonical = validate_workspace_dir(&input.workspace_path, allowed_roots.as_deref())?;
    input.workspace_path = canonical.to_string_lossy().into_owned();
    let now_ms = now_epoch_ms();
    let created = tokio::task::spawn_blocking(move || fm.create_feature(input, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("create feature task failed: {err}")))?
        .map_err(map_feature_error)?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn get_feature_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let view = tokio::task::spawn_blocking(move || fm.get_view(&id))
        .await
        .map_err(|err| ApiError::internal(format!("get feature task failed: {err}")))?
        .map_err(map_feature_error)?;
    Ok(Json(view))
}

async fn update_feature_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let input: UpdateFeatureInput = parse_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let updated = tokio::task::spawn_blocking(move || fm.update_feature(&id, input, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("update feature task failed: {err}")))?
        .map_err(map_feature_error)?;
    Ok(Json(updated))
}

async fn delete_feature_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let now_ms = now_epoch_ms();
    tokio::task::spawn_blocking(move || fm.delete_feature(&id, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("delete feature task failed: {err}")))?
        .map_err(map_feature_error)?;
    Ok(Json(json!({ "ok": true })))
}

async fn start_feature_brainstorm_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let _: Value = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view = tokio::task::spawn_blocking(move || fm.start_brainstorm(&id, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("start brainstorm task failed: {err}")))?
        .map_err(map_feature_error)?;
    Ok(Json(view))
}

async fn draft_feature_spec_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let req: DraftSpecRequest = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view =
        tokio::task::spawn_blocking(move || fm.draft_spec(&id, req.note.as_deref(), now_ms))
            .await
            .map_err(|err| ApiError::internal(format!("draft spec task failed: {err}")))?
            .map_err(map_feature_error)?;
    Ok(Json(view))
}

async fn update_feature_spec_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let req: UpdateSpecRequest = parse_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view =
        tokio::task::spawn_blocking(move || fm.update_spec(&id, &req.spec_markdown, now_ms))
            .await
            .map_err(|err| ApiError::internal(format!("update spec task failed: {err}")))?
            .map_err(map_feature_error)?;
    Ok(Json(view))
}

async fn approve_feature_spec_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let _: Value = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view = tokio::task::spawn_blocking(move || fm.approve_spec(&id, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("approve spec task failed: {err}")))?
        .map_err(map_feature_error)?;
    Ok(Json(view))
}

async fn export_feature_spec_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<ExportSpecResponse>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let _: Value = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let (feature, exported_path) =
        tokio::task::spawn_blocking(move || fm.export_spec_to_repo(&id, now_ms))
            .await
            .map_err(|err| ApiError::internal(format!("export spec task failed: {err}")))?
            .map_err(map_feature_error)?;
    Ok(Json(ExportSpecResponse {
        feature,
        exported_path,
    }))
}

async fn plan_feature_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let req: PlanFeatureRequest = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view = tokio::task::spawn_blocking(move || {
        fm.trigger_plan_with_options(&id, req.note.as_deref(), req.skip_spec_check, now_ms)
    })
    .await
    .map_err(|err| ApiError::internal(format!("plan feature task failed: {err}")))?
    .map_err(map_feature_error)?;
    Ok(Json(view))
}

async fn confirm_feature_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let _: Value = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view = tokio::task::spawn_blocking(move || fm.confirm_feature(&id, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("confirm feature task failed: {err}")))?
        .map_err(map_feature_error)?;
    Ok(Json(view))
}

async fn add_feature_task_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<FeatureView>), ApiError> {
    let fm = require_feature_manager(&state)?;
    let input: CreateTaskInput = parse_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view = tokio::task::spawn_blocking(move || fm.add_task(&id, input, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("add feature task failed: {err}")))?
        .map_err(map_feature_error)?;
    Ok((StatusCode::CREATED, Json(view)))
}

async fn update_feature_task_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((id, task_id)): AxumPath<(String, String)>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let input: UpdateTaskInput = parse_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view = tokio::task::spawn_blocking(move || fm.update_task(&id, &task_id, input, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("update feature task failed: {err}")))?
        .map_err(map_feature_error)?;
    Ok(Json(view))
}

async fn delete_feature_task_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((id, task_id)): AxumPath<(String, String)>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let now_ms = now_epoch_ms();
    let view = tokio::task::spawn_blocking(move || fm.delete_task(&id, &task_id, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("delete feature task failed: {err}")))?
        .map_err(map_feature_error)?;
    Ok(Json(view))
}

async fn reorder_feature_tasks_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let req: ReorderTasksRequest = parse_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view = tokio::task::spawn_blocking(move || fm.reorder_tasks(&id, &req.task_ids, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("reorder feature tasks failed: {err}")))?
        .map_err(map_feature_error)?;
    Ok(Json(view))
}

async fn run_feature_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let req: RunFeatureRequest = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view = tokio::task::spawn_blocking(move || {
        fm.run_feature(
            &id,
            req.advance_mode,
            req.start_from_task_id.as_deref(),
            now_ms,
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("run feature task failed: {err}")))?
    .map_err(map_feature_error)?;
    Ok(Json(view))
}

async fn run_feature_task_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((id, task_id)): AxumPath<(String, String)>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let req: RunTaskRequest = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view =
        tokio::task::spawn_blocking(move || fm.run_task(&id, &task_id, req.advance_mode, now_ms))
            .await
            .map_err(|err| ApiError::internal(format!("run feature single task failed: {err}")))?
            .map_err(map_feature_error)?;
    Ok(Json(view))
}

async fn pause_feature_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let engine = require_workflow_engine(&state)?;
    let _: Value = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view = tokio::task::spawn_blocking(move || {
        let run_id = active_run_id_or_conflict(&fm, &engine, &id)?;
        engine
            .pause_run(&run_id, now_ms)
            .map_err(map_workflow_error)?;
        fm.get_view(&id).map_err(map_feature_error)
    })
    .await
    .map_err(|err| ApiError::internal(format!("pause feature task failed: {err}")))??;
    Ok(Json(view))
}

async fn resume_feature_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let engine = require_workflow_engine(&state)?;
    let input: ResumeRunInput = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view = tokio::task::spawn_blocking(move || {
        let run_id = active_run_id_or_conflict(&fm, &engine, &id)?;
        engine
            .resume_run(&run_id, input, now_ms)
            .map_err(map_workflow_error)?;
        fm.get_view(&id).map_err(map_feature_error)
    })
    .await
    .map_err(|err| ApiError::internal(format!("resume feature task failed: {err}")))??;
    Ok(Json(view))
}

async fn cancel_feature_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let engine = require_workflow_engine(&state)?;
    let input: CancelRunInput = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view = tokio::task::spawn_blocking(move || {
        let run_id = cancellable_run_id_or_conflict(&fm, &engine, &id)?;
        engine
            .cancel_run(&run_id, input, now_ms)
            .map_err(map_workflow_error)?;
        fm.get_view(&id).map_err(map_feature_error)
    })
    .await
    .map_err(|err| ApiError::internal(format!("cancel feature task failed: {err}")))??;
    Ok(Json(view))
}

async fn decide_feature_checkpoint_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<FeatureView>, ApiError> {
    let fm = require_feature_manager(&state)?;
    let engine = require_workflow_engine(&state)?;
    let input: CheckpointDecisionInput = parse_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let view = tokio::task::spawn_blocking(move || {
        let run_id = active_run_id_or_conflict(&fm, &engine, &id)?;
        fm.decide_checkpoint(&run_id, input, now_ms)
            .map_err(map_workflow_error)?;
        fm.get_view(&id).map_err(map_feature_error)
    })
    .await
    .map_err(|err| ApiError::internal(format!("decide feature checkpoint task failed: {err}")))??;
    Ok(Json(view))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, RwLock};
    use std::time::Duration;

    use agent_desk_core::AppInfo;
    use agent_desk_core::acp::{AcpConfig, AgentRuntime};
    use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveManager};
    use agent_desk_core::editors::{EditorEnv, EditorFileKind, EditorManager, LaunchCommand};
    use agent_desk_core::feature::FeatureManager;
    use agent_desk_core::keepawake::{KeepAwakeManager, SleepInhibitor};
    use agent_desk_core::projectfs::{CloneManagerConfig, ProjectCloneManager, ProjectFsService};
    use agent_desk_core::settings_store::SettingsStore;
    use agent_desk_core::workflow::{
        WorkflowEngine, WorkflowEngineConfig, WorkflowError, WorkflowSendPromptParams,
        WorkflowSessionRef, WorkflowSessionRunner, WorkflowStartSessionParams,
    };
    use agent_desk_core::workspace::WorkspacePaths;
    use agent_desk_core::workspace_files::WorkspaceFileCache;
    use reqwest::StatusCode;
    use serde_json::{Value, json};
    use tokio::sync::{broadcast, watch};

    use crate::hook_bridge::HookBridge;
    use crate::live::ServerLiveState;
    use crate::ls_poller::LsPermissionManager;
    use crate::routes::{AppServerState, build_router, now_epoch_ms};
    use crate::{
        EmbeddedServerHandle, LiveServerSettings, ServerConfig,
        start_embedded_server_on_ephemeral_port,
    };

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct NoopInhibitor;

    impl SleepInhibitor for NoopInhibitor {
        fn is_supported(&self) -> bool {
            true
        }

        fn acquire(&self) -> Result<(), String> {
            Ok(())
        }

        fn release(&self) -> Result<(), String> {
            Ok(())
        }
    }

    struct EmptyEditorEnv;

    impl EditorEnv for EmptyEditorEnv {
        fn os_name(&self) -> &str {
            std::env::consts::OS
        }

        fn home_dir(&self) -> Option<PathBuf> {
            None
        }

        fn look_path(&self, _name: &str) -> Option<PathBuf> {
            None
        }

        fn stat_kind(&self, _path: &std::path::Path) -> EditorFileKind {
            EditorFileKind::Missing
        }

        fn launch(&self, _cmd: &LaunchCommand) -> Result<(), String> {
            Ok(())
        }
    }

    struct MockFeatureRunner {
        workspace: PathBuf,
        sessions: Mutex<std::collections::HashMap<String, WorkflowSessionRef>>,
        seq: AtomicU64,
    }

    impl MockFeatureRunner {
        fn new(workspace: PathBuf) -> Self {
            Self {
                workspace,
                sessions: Mutex::new(std::collections::HashMap::new()),
                seq: AtomicU64::new(1),
            }
        }
    }

    impl WorkflowSessionRunner for MockFeatureRunner {
        fn validate_workspace_path(
            &self,
            raw_path: &str,
        ) -> Result<(String, String), WorkflowError> {
            let trimmed = raw_path.trim();
            if trimmed.is_empty() {
                return Err(WorkflowError::InvalidInput {
                    code: "invalid_workspace",
                    message: "workspace path must not be empty".to_string(),
                });
            }
            let canon = std::fs::canonicalize(trimmed).unwrap_or_else(|_| self.workspace.clone());
            let name = canon
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("ws")
                .to_string();
            Ok((canon.to_string_lossy().into_owned(), name))
        }

        fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
            self.sessions.lock().unwrap().get(session_id).cloned()
        }

        fn is_session_busy(&self, session_id: &str) -> bool {
            self.sessions
                .lock()
                .unwrap()
                .get(session_id)
                .is_some_and(|s| s.is_local_busy)
        }

        fn extract_session_output(&self, _session_id: &str) -> String {
            "Task completed cleanly.".to_string()
        }

        fn start_new_session(
            &self,
            params: WorkflowStartSessionParams,
        ) -> Result<String, WorkflowError> {
            let seq = self.seq.fetch_add(1, Ordering::Relaxed);
            let sid = format!("{}-mock-{seq}", params.agent_type.as_str());
            self.sessions.lock().unwrap().insert(
                sid.clone(),
                WorkflowSessionRef {
                    id: sid.clone(),
                    workspace_path: params.workspace_path,
                    agent_type: params.agent_type,
                    status: agent_desk_core::models::SessionStatus::Running,
                    is_local_busy: true,
                    ..WorkflowSessionRef::default()
                },
            );
            Ok(sid)
        }

        fn send_prompt(&self, params: WorkflowSendPromptParams) -> Result<(), WorkflowError> {
            if let Some(s) = self.sessions.lock().unwrap().get_mut(&params.session_id) {
                s.status = agent_desk_core::models::SessionStatus::Running;
                s.is_local_busy = true;
            }
            Ok(())
        }

        fn stop_session(&self, session_id: &str) -> bool {
            if let Some(s) = self.sessions.lock().unwrap().get_mut(session_id) {
                s.status = agent_desk_core::models::SessionStatus::Idle;
                s.is_local_busy = false;
                return true;
            }
            false
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-feature-routes-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn http_client() -> reqwest::Client {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
    }

    async fn read_json(resp: reqwest::Response) -> Value {
        let bytes = resp.bytes().await.unwrap();
        serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            panic!("invalid json ({err}): {}", String::from_utf8_lossy(&bytes))
        })
    }

    async fn req_json(
        client: &reqwest::Client,
        method: reqwest::Method,
        url: String,
        auth: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = client.request(method, url).header("Authorization", auth);
        if let Some(val) = body {
            builder = builder
                .header("Content-Type", "application/json")
                .body(serde_json::to_vec(&val).unwrap());
        }
        let resp = builder.send().await.unwrap();
        let status = resp.status();
        let json = read_json(resp).await;
        (status, json)
    }

    fn start_live_server(label: &str) -> (PathBuf, PathBuf, EmbeddedServerHandle, reqwest::Client) {
        let root = temp_dir(label);
        let home = root.join("home");
        let ws = root.join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ws).unwrap();

        let paths = WorkspacePaths::from_home(&home);
        let store =
            Arc::new(SettingsStore::open(home.join(".agent-desk").join("state.db")).unwrap());
        let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(&home)));
        let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(NoopInhibitor)));
        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
        let cfg = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            access_token: Some("feat-pin".to_string()),
            home_dir: Some(home),
            allowed_roots: Some(vec![root.clone()]),
            ..Default::default()
        };
        let handle = start_embedded_server_on_ephemeral_port(
            cfg,
            paths,
            Arc::new(acp),
            AppInfo::default(),
            keep_awake,
            Some(store),
            auto_approve,
        )
        .expect("server starts");
        (root, ws, handle, http_client())
    }

    async fn wait_for_run_condition(
        engine: &WorkflowEngine,
        run_id: &str,
        pred: impl Fn(&agent_desk_core::workflow::WorkflowRun) -> bool,
    ) -> agent_desk_core::workflow::WorkflowRun {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(run) = engine.get_run(run_id)
                && pred(&run)
            {
                return run;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for workflow run {run_id}"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    #[tokio::test]
    async fn feature_crud_plan_confirm_run_endpoints() {
        let root = temp_dir("crud");
        let home = root.join("home");
        let ws = root.join("demo-proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ws).unwrap();

        let paths = WorkspacePaths::from_home(&home);
        let store =
            Arc::new(SettingsStore::open(home.join(".agent-desk").join("state.db")).unwrap());
        let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(&home)));
        let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(NoopInhibitor)));
        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
        let runner = Arc::new(MockFeatureRunner::new(ws.clone()));
        let engine = Arc::new(WorkflowEngine::new(WorkflowEngineConfig {
            paths: paths.clone(),
            settings_store: Some(Arc::clone(&store)),
            runner: Some(Arc::clone(&runner) as Arc<dyn WorkflowSessionRunner>),
            notifier: None,
            node_id: "test-node".to_string(),
        }));
        let fm = FeatureManager::new(Arc::clone(&store), Arc::clone(&engine), None);

        let cfg = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            access_token: Some("feat-pin".to_string()),
            home_dir: Some(home.clone()),
            allowed_roots: Some(vec![root.clone()]),
            ..Default::default()
        };
        let (ws_tx, _) = broadcast::channel(16);
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let project_fs = Arc::new(ProjectFsService::new(home));
        let project_cloner = Arc::new(ProjectCloneManager::new(CloneManagerConfig {
            fs: Arc::clone(&project_fs),
            runner: None,
            timeout: None,
            on_complete: None,
            on_change: None,
        }));
        let editors = Arc::new(EditorManager::new(Arc::new(EmptyEditorEnv)));
        let state = Arc::new(AppServerState {
            live_settings: Arc::new(RwLock::new(LiveServerSettings::from_config(&cfg, None))),
            config: cfg,
            paths,
            acp: Arc::new(acp),
            app_info: AppInfo::default(),
            live: Arc::new(RwLock::new(ServerLiveState::default())),
            ws_tx,
            shutdown_rx,
            keep_awake,
            settings_store: Some(store),
            access_urls: Arc::new(RwLock::new(Vec::new())),
            ui_event_tx: Arc::new(Mutex::new(Vec::new())),
            push: None,
            push_tx: None,
            hook_bridge: Arc::new(HookBridge::new(false)),
            auto_approve,
            queued_sessions: Arc::new(RwLock::new(HashSet::new())),
            workflow_engine: Some(Arc::clone(&engine)),
            automation_engine: None,
            feature_manager: Some(Arc::clone(&fm)),
            workspace_file_cache: Arc::new(WorkspaceFileCache::new()),
            protected_attachment_ids: Arc::new(RwLock::new(HashSet::new())),
            ls_permissions: Arc::new(LsPermissionManager::new()),
            project_fs,
            project_cloner,
            editors,
            git_forge: None,
            extensions: None,
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state);
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });

        let client = http_client();
        let base = format!("http://{addr}");
        let auth = "Bearer feat-pin";

        // 404 on unknown feature.
        let (st, missing_body) = req_json(
            &client,
            reqwest::Method::GET,
            format!("{base}/api/features/feat-missing"),
            auth,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(missing_body["code"], "feature_not_found");

        // 400 on nonexistent workspace.
        let (st, _) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features"),
            auth,
            Some(json!({
                "workspacePath": root.join("does-not-exist").to_string_lossy(),
                "requirement": "Ship it",
                "autoPlan": false
            })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // 400 on empty requirement.
        let (st, bad_req) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features"),
            auth,
            Some(json!({
                "workspacePath": ws.to_string_lossy(),
                "requirement": "   ",
                "autoPlan": false
            })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(bad_req["code"], "invalid_requirement");

        // Create feature with autoPlan: false.
        let (st, feat) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features"),
            auth,
            Some(json!({
                "workspacePath": ws.to_string_lossy(),
                "projectName": "demo-proj",
                "title": "Auth Flow",
                "requirement": "Add login and logout",
                "defaultAgent": "antigravity",
                "advanceMode": "confirm",
                "autoPlan": false
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        let fid = feat["id"].as_str().unwrap().to_string();
        assert_eq!(feat["progress"]["status"], "draft");
        assert_eq!(feat["confirmed"], false);

        // List & project filter & patch.
        let (st, listed) = req_json(
            &client,
            reqwest::Method::GET,
            format!("{base}/api/features?project=demo-proj"),
            auth,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(listed["features"].as_array().unwrap().len(), 1);
        assert_eq!(listed["features"][0]["id"], fid);

        let (st, patched) = req_json(
            &client,
            reqwest::Method::PATCH,
            format!("{base}/api/features/{fid}"),
            auth,
            Some(json!({ "title": "Auth Flow v2", "autoApprove": true })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(patched["title"], "Auth Flow v2");
        assert_eq!(patched["autoApprove"], true);

        // Confirm with empty tasks -> 400.
        let (st, empty_confirm) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/confirm"),
            auth,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(empty_confirm["code"], "empty_tasks");

        // Add 3 tasks, update one, reorder, delete one.
        let (st, t1_view) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/tasks"),
            auth,
            Some(json!({ "title": "Task One", "description": "First" })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        let t1 = t1_view["tasks"][0]["id"].as_str().unwrap().to_string();

        let (st, t2_view) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/tasks"),
            auth,
            Some(json!({ "title": "Task Two" })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        let t2 = t2_view["tasks"][1]["id"].as_str().unwrap().to_string();

        let (st, t3_view) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/tasks"),
            auth,
            Some(json!({ "title": "Task Three" })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        let t3 = t3_view["tasks"][2]["id"].as_str().unwrap().to_string();

        let (st, bad_reorder) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/tasks/reorder"),
            auth,
            Some(json!({ "taskIds": [t1.clone(), t1.clone()] })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(bad_reorder["code"], "invalid_task_order");

        let (st, reordered) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/tasks/reorder"),
            auth,
            Some(json!({ "taskIds": [t2.clone(), t1.clone(), t3.clone()] })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(reordered["tasks"][0]["id"], t2);
        assert_eq!(reordered["tasks"][1]["id"], t1);

        let (st, updated_t1) = req_json(
            &client,
            reqwest::Method::PATCH,
            format!("{base}/api/features/{fid}/tasks/{t1}"),
            auth,
            Some(json!({ "title": "Task One Updated", "agentType": "codex" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(updated_t1["tasks"][1]["title"], "Task One Updated");
        assert_eq!(updated_t1["tasks"][1]["agentType"], "codex");

        let (st, cleared_t1) = req_json(
            &client,
            reqwest::Method::PATCH,
            format!("{base}/api/features/{fid}/tasks/{t1}"),
            auth,
            Some(json!({ "agentType": null })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(cleared_t1["tasks"][1].get("agentType").is_none());

        let (st, after_del) = req_json(
            &client,
            reqwest::Method::DELETE,
            format!("{base}/api/features/{fid}/tasks/{t3}"),
            auth,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(after_del["tasks"].as_array().unwrap().len(), 2);

        // Confirm feature.
        let (st, confirmed) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/confirm"),
            auth,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(confirmed["confirmed"], true);
        assert_eq!(confirmed["progress"]["status"], "ready");
        assert_eq!(confirmed["tasks"][0]["status"], "todo");

        // Re-plan after confirm -> 409.
        let (st, replan) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/plan"),
            auth,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert_eq!(replan["code"], "feature_already_confirmed");

        // No active run yet -> 409.
        let (st, no_run) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/pause"),
            auth,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert_eq!(no_run["code"], "no_active_run");

        // Run single task, verify delete blocked while busy (409 feature_busy), pause/resume/checkpoint/cancel.
        let (st, running_view) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/tasks/{t2}/run"),
            auth,
            Some(json!({ "advanceMode": "confirm" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let active_run_id = running_view["activeRunId"].as_str().unwrap().to_string();
        assert!(!active_run_id.is_empty());

        let run_started = wait_for_run_condition(&engine, &active_run_id, |r| {
            !r.current_session_id.is_empty()
        })
        .await;
        let run_sid = run_started.current_session_id.clone();

        let (st, busy_del) = req_json(
            &client,
            reqwest::Method::DELETE,
            format!("{base}/api/features/{fid}"),
            auth,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert_eq!(busy_del["code"], "feature_busy");

        let (st, paused_view) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/pause"),
            auth,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            paused_view["progress"]["status"], "paused",
            "unexpected paused_view: {paused_view}"
        );

        let (st, resumed_view) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/resume"),
            auth,
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(resumed_view["progress"]["activeRunStatus"], "running");

        // Complete the session turn so workflow moves to waiting_checkpoint, then approve checkpoint.
        runner.stop_session(&run_sid);
        engine.handle_session_completed(&run_sid, now_epoch_ms());
        let _ = wait_for_run_condition(&engine, &active_run_id, |r| {
            r.status == agent_desk_core::workflow::WorkflowRunStatus::WaitingCheckpoint
        })
        .await;
        let (st, after_cp) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/checkpoint"),
            auth,
            Some(json!({ "action": "continue" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let _ = wait_for_run_condition(&engine, &active_run_id, |r| !r.status.is_active()).await;

        // Continuing past the final checkpoint of a single-task run automatically starts the next task.
        let next_run_id = after_cp["activeRunId"].as_str().unwrap().to_string();
        assert!(!next_run_id.is_empty());
        assert_ne!(next_run_id, active_run_id);
        let _ = wait_for_run_condition(&engine, &next_run_id, |r| !r.current_session_id.is_empty())
            .await;
        let (st, _) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/cancel"),
            auth,
            Some(json!({ "stopActiveSession": true })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let _ = wait_for_run_condition(&engine, &next_run_id, |r| !r.status.is_active()).await;

        // Run full feature and cancel it cleanly.
        let (st, full_run_view) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/run"),
            auth,
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let full_run_id = full_run_view["activeRunId"].as_str().unwrap().to_string();
        let _ = wait_for_run_condition(&engine, &full_run_id, |r| !r.current_session_id.is_empty())
            .await;
        let (st, _) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/cancel"),
            auth,
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let _ = wait_for_run_condition(&engine, &full_run_id, |r| !r.status.is_active()).await;

        // Now idle -> delete succeeds.
        let (st, _) = req_json(
            &client,
            reqwest::Method::DELETE,
            format!("{base}/api/features/{fid}"),
            auth,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        engine.shutdown();
        server_task.abort();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn api_state_includes_features_list() {
        let (root, ws, handle, client) = start_live_server("state-list");
        assert!(handle.feature_manager().is_some());
        let base = format!("http://{}", handle.local_addr());
        let auth = "Bearer feat-pin";

        let (st, state_res) = req_json(
            &client,
            reqwest::Method::GET,
            format!("{base}/api/state"),
            auth,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(
            state_res
                .get("features")
                .and_then(Value::as_array)
                .is_some(),
            "GET /api/state must contain \"features\": [...], got keys: {:?}",
            state_res.as_object().map(|m| m.keys().collect::<Vec<_>>())
        );

        let (st, created) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features"),
            auth,
            Some(json!({
                "workspacePath": ws.to_string_lossy(),
                "title": "State Check",
                "requirement": "Visible in state snapshot",
                "autoPlan": false
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        let fid = created["id"].as_str().unwrap().to_string();

        let (st, state_after) = req_json(
            &client,
            reqwest::Method::GET,
            format!("{base}/api/state"),
            auth,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let features = state_after["features"].as_array().unwrap();
        assert_eq!(features.len(), 1);
        assert_eq!(features[0]["id"], fid);

        handle.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn cancel_feature_endpoint_cancels_active_planning_run_and_guards_run_owner() {
        let root = temp_dir("cancel-plan");
        let home = root.join("home");
        let ws = root.join("demo-proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ws).unwrap();

        let paths = WorkspacePaths::from_home(&home);
        let store =
            Arc::new(SettingsStore::open(home.join(".agent-desk").join("state.db")).unwrap());
        let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(&home)));
        let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(NoopInhibitor)));
        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
        let runner = Arc::new(MockFeatureRunner::new(ws.clone()));
        let engine = Arc::new(WorkflowEngine::new(WorkflowEngineConfig {
            paths: paths.clone(),
            settings_store: Some(Arc::clone(&store)),
            runner: Some(Arc::clone(&runner) as Arc<dyn WorkflowSessionRunner>),
            notifier: None,
            node_id: "test-node".to_string(),
        }));
        let fm = FeatureManager::new(Arc::clone(&store), Arc::clone(&engine), None);

        let cfg = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            access_token: Some("feat-pin".to_string()),
            home_dir: Some(home.clone()),
            allowed_roots: Some(vec![root.clone()]),
            ..Default::default()
        };
        let (ws_tx, _) = broadcast::channel(16);
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let project_fs = Arc::new(ProjectFsService::new(home));
        let project_cloner = Arc::new(ProjectCloneManager::new(CloneManagerConfig {
            fs: Arc::clone(&project_fs),
            runner: None,
            timeout: None,
            on_complete: None,
            on_change: None,
        }));
        let editors = Arc::new(EditorManager::new(Arc::new(EmptyEditorEnv)));
        let state = Arc::new(AppServerState {
            live_settings: Arc::new(RwLock::new(LiveServerSettings::from_config(&cfg, None))),
            config: cfg,
            paths,
            acp: Arc::new(acp),
            app_info: AppInfo::default(),
            live: Arc::new(RwLock::new(ServerLiveState::default())),
            ws_tx,
            shutdown_rx,
            keep_awake,
            settings_store: Some(Arc::clone(&store)),
            access_urls: Arc::new(RwLock::new(Vec::new())),
            ui_event_tx: Arc::new(Mutex::new(Vec::new())),
            push: None,
            push_tx: None,
            hook_bridge: Arc::new(HookBridge::new(false)),
            auto_approve,
            queued_sessions: Arc::new(RwLock::new(HashSet::new())),
            workflow_engine: Some(Arc::clone(&engine)),
            automation_engine: None,
            feature_manager: Some(Arc::clone(&fm)),
            workspace_file_cache: Arc::new(WorkspaceFileCache::new()),
            protected_attachment_ids: Arc::new(RwLock::new(HashSet::new())),
            ls_permissions: Arc::new(LsPermissionManager::new()),
            project_fs,
            project_cloner,
            editors,
            git_forge: None,
            extensions: None,
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state);
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });

        let client = http_client();
        let base = format!("http://{addr}");
        let auth = "Bearer feat-pin";

        // 1. Create feature with autoPlan: true and cancel the active planning run.
        let (st, created) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features"),
            auth,
            Some(json!({
                "workspacePath": ws.to_string_lossy(),
                "title": "Plan Cancel Test",
                "requirement": "Split work into tasks",
                "autoPlan": true
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        let fid = created["id"].as_str().unwrap().to_string();
        let planning_run_id = created["planningRunId"].as_str().unwrap().to_string();
        assert!(!planning_run_id.is_empty());

        let _ = wait_for_run_condition(&engine, &planning_run_id, |r| {
            !r.current_session_id.is_empty()
        })
        .await;

        let (st, cancel_res) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/cancel"),
            auth,
            Some(json!({})),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::OK,
            "expected cancel on active planning run to succeed, got: {cancel_res}"
        );
        let cancelled_run = wait_for_run_condition(&engine, &planning_run_id, |r| {
            r.status == agent_desk_core::workflow::WorkflowRunStatus::Cancelled
        })
        .await;
        assert_eq!(
            cancelled_run.status,
            agent_desk_core::workflow::WorkflowRunStatus::Cancelled
        );
        let after_cancel = fm.get_view(&fid).unwrap();
        assert!(after_cancel.feature.planning_run_id.is_empty());

        // 2. Defense-in-depth: mismatched run owner returns 409 run_feature_mismatch.
        let (st, other) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features"),
            auth,
            Some(json!({
                "workspacePath": ws.to_string_lossy(),
                "title": "Other Feature",
                "requirement": "Separate feature",
                "autoPlan": false
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        let other_fid = other["id"].as_str().unwrap().to_string();

        let foreign_run = engine
            .start_run(
                agent_desk_core::workflow::StartRunInput {
                    name: "Foreign run".to_string(),
                    workspace_path: ws.to_string_lossy().into_owned(),
                    feature_id: other_fid.clone(),
                    steps: vec![agent_desk_core::workflow::WorkflowStepSpec {
                        id: "s1".to_string(),
                        title: "Wait".to_string(),
                        kind: agent_desk_core::workflow::WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                now_epoch_ms(),
            )
            .unwrap();
        let _ = wait_for_run_condition(&engine, &foreign_run.id, |r| r.status.is_active()).await;

        let mut tampered = agent_desk_core::feature::get_feature(&store, &fid)
            .unwrap()
            .unwrap();
        tampered.active_run_id = foreign_run.id.clone();
        agent_desk_core::feature::upsert_feature(&store, &tampered).unwrap();

        for (path, body) in [
            (format!("{base}/api/features/{fid}/pause"), json!({})),
            (format!("{base}/api/features/{fid}/resume"), json!({})),
            (format!("{base}/api/features/{fid}/cancel"), json!({})),
            (
                format!("{base}/api/features/{fid}/checkpoint"),
                json!({ "action": "continue" }),
            ),
        ] {
            let (st, err_body) = req_json(
                &client,
                reqwest::Method::POST,
                path.clone(),
                auth,
                Some(body),
            )
            .await;
            assert_eq!(
                st,
                StatusCode::CONFLICT,
                "expected 409 mismatch for {path}, got {err_body}"
            );
            assert_eq!(err_body["code"], "run_feature_mismatch");
        }

        engine.shutdown();
        server_task.abort();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancel_and_owner_guard_helpers_handle_planning_and_mismatch() {
        use super::{CancelRunInput, active_run_id_or_conflict, cancellable_run_id_or_conflict};

        let root = temp_dir("helpers-plan-cancel");
        let home = root.join("home");
        let ws = root.join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ws).unwrap();

        let paths = WorkspacePaths::from_home(&home);
        let store =
            Arc::new(SettingsStore::open(home.join(".agent-desk").join("state.db")).unwrap());
        let runner = Arc::new(MockFeatureRunner::new(ws.clone()));
        let engine = Arc::new(WorkflowEngine::new(WorkflowEngineConfig {
            paths,
            settings_store: Some(Arc::clone(&store)),
            runner: Some(Arc::clone(&runner) as Arc<dyn WorkflowSessionRunner>),
            notifier: None,
            node_id: "test-node".to_string(),
        }));
        let fm = FeatureManager::new(Arc::clone(&store), Arc::clone(&engine), None);

        let created = fm
            .create_feature(
                agent_desk_core::feature::CreateFeatureInput {
                    workspace_path: ws.to_string_lossy().into_owned(),
                    title: "Plan Cancel Helper".to_string(),
                    requirement: "Break down work".to_string(),
                    auto_plan: Some(true),
                    ..Default::default()
                },
                now_epoch_ms(),
            )
            .unwrap();
        let fid = created.feature.id.clone();
        let plan_rid = created.feature.planning_run_id.clone();
        assert!(!plan_rid.is_empty());

        // Cancellable resolver falls back to active planning_run_id.
        let resolved = cancellable_run_id_or_conflict(&fm, &engine, &fid).unwrap();
        assert_eq!(resolved, plan_rid);

        // Active resolver still rejects when only planning_run_id is set.
        let active_err = active_run_id_or_conflict(&fm, &engine, &fid).unwrap_err();
        assert_eq!(active_err.status, StatusCode::CONFLICT);
        assert_eq!(active_err.code, Some("no_active_run"));

        // Cancel the planning run and verify it clears planning_run_id.
        engine
            .cancel_run(
                &resolved,
                CancelRunInput {
                    stop_active_session: true,
                },
                now_epoch_ms(),
            )
            .unwrap();
        let after_cancel = fm.get_view(&fid).unwrap();
        assert!(after_cancel.feature.planning_run_id.is_empty());
        let no_run = cancellable_run_id_or_conflict(&fm, &engine, &fid).unwrap_err();
        assert_eq!(no_run.status, StatusCode::CONFLICT);
        assert_eq!(no_run.code, Some("no_active_run"));

        // Owner guard rejects runs belonging to a different feature.
        let other = fm
            .create_feature(
                agent_desk_core::feature::CreateFeatureInput {
                    workspace_path: ws.to_string_lossy().into_owned(),
                    title: "Other".to_string(),
                    requirement: "Foreign owner".to_string(),
                    auto_plan: Some(false),
                    ..Default::default()
                },
                now_epoch_ms(),
            )
            .unwrap();
        let foreign_run = engine
            .start_run(
                agent_desk_core::workflow::StartRunInput {
                    name: "Foreign".to_string(),
                    workspace_path: ws.to_string_lossy().into_owned(),
                    feature_id: other.feature.id.clone(),
                    steps: vec![agent_desk_core::workflow::WorkflowStepSpec {
                        id: "cp".to_string(),
                        title: "Wait".to_string(),
                        kind: agent_desk_core::workflow::WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                now_epoch_ms(),
            )
            .unwrap();
        let mut tampered = agent_desk_core::feature::get_feature(&store, &fid)
            .unwrap()
            .unwrap();
        tampered.active_run_id = foreign_run.id;
        agent_desk_core::feature::upsert_feature(&store, &tampered).unwrap();

        let active_mismatch = active_run_id_or_conflict(&fm, &engine, &fid).unwrap_err();
        assert_eq!(active_mismatch.status, StatusCode::CONFLICT);
        assert_eq!(active_mismatch.code, Some("run_feature_mismatch"));

        let cancel_mismatch = cancellable_run_id_or_conflict(&fm, &engine, &fid).unwrap_err();
        assert_eq!(cancel_mismatch.status, StatusCode::CONFLICT);
        assert_eq!(cancel_mismatch.code, Some("run_feature_mismatch"));

        engine.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn feature_spec_edit_approve_export_and_plan_gating_endpoints() {
        let root = std::env::temp_dir().join(format!(
            "agent-desk-feature-spec-api-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("demo-proj");
        let home = root.join("home");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&home).unwrap();

        let paths = WorkspacePaths::from_home(&home);
        let store =
            Arc::new(SettingsStore::open(home.join(".agent-desk").join("state.db")).unwrap());
        let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(&home)));
        let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(NoopInhibitor)));
        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
        let runner = Arc::new(MockFeatureRunner::new(ws.clone()));
        let engine = Arc::new(WorkflowEngine::new(WorkflowEngineConfig {
            paths: paths.clone(),
            settings_store: Some(Arc::clone(&store)),
            runner: Some(Arc::clone(&runner) as Arc<dyn WorkflowSessionRunner>),
            notifier: None,
            node_id: "test-node".to_string(),
        }));
        let fm = FeatureManager::new(Arc::clone(&store), Arc::clone(&engine), None);

        let cfg = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            access_token: Some("spec-pin".to_string()),
            home_dir: Some(home.clone()),
            allowed_roots: Some(vec![root.clone()]),
            ..Default::default()
        };
        let (ws_tx, _) = broadcast::channel(16);
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let project_fs = Arc::new(ProjectFsService::new(home));
        let project_cloner = Arc::new(ProjectCloneManager::new(CloneManagerConfig {
            fs: Arc::clone(&project_fs),
            runner: None,
            timeout: None,
            on_complete: None,
            on_change: None,
        }));
        let editors = Arc::new(EditorManager::new(Arc::new(EmptyEditorEnv)));
        let state = Arc::new(AppServerState {
            live_settings: Arc::new(RwLock::new(LiveServerSettings::from_config(&cfg, None))),
            config: cfg,
            paths,
            acp: Arc::new(acp),
            app_info: AppInfo::default(),
            live: Arc::new(RwLock::new(ServerLiveState::default())),
            ws_tx,
            shutdown_rx,
            keep_awake,
            settings_store: Some(Arc::clone(&store)),
            access_urls: Arc::new(RwLock::new(Vec::new())),
            ui_event_tx: Arc::new(Mutex::new(Vec::new())),
            push: None,
            push_tx: None,
            hook_bridge: Arc::new(HookBridge::new(false)),
            auto_approve,
            queued_sessions: Arc::new(RwLock::new(HashSet::new())),
            workflow_engine: Some(Arc::clone(&engine)),
            automation_engine: None,
            feature_manager: Some(Arc::clone(&fm)),
            workspace_file_cache: Arc::new(WorkspaceFileCache::new()),
            protected_attachment_ids: Arc::new(RwLock::new(HashSet::new())),
            ls_permissions: Arc::new(LsPermissionManager::new()),
            project_fs,
            project_cloner,
            editors,
            git_forge: None,
            extensions: None,
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state);
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });

        let client = http_client();
        let base = format!("http://{addr}");
        let auth = "Bearer spec-pin";

        let (st, created) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features"),
            auth,
            Some(json!({
                "workspacePath": ws.to_string_lossy(),
                "title": "Brainstorm Spec API",
                "requirement": "Add spec endpoints",
                "startMode": "manual",
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        let fid = created["id"].as_str().unwrap().to_string();

        // Simulate brainstorm session linked to this feature.
        let mut raw = agent_desk_core::feature::get_feature(&store, &fid)
            .unwrap()
            .unwrap();
        raw.brainstorm_session_id = "sess-bs-http".to_string();
        agent_desk_core::feature::upsert_feature(&store, &raw).unwrap();

        // /plan without spec approval -> 409 spec_not_approved.
        let (st, blocked_body) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/plan"),
            auth,
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert_eq!(blocked_body["code"], "spec_not_approved");

        // Update spec via PATCH /api/features/{id}/spec.
        let spec_md = "# Brainstorm Spec API\n\n## Goal\nVerify endpoints.";
        let (st, patched_body) = req_json(
            &client,
            reqwest::Method::PATCH,
            format!("{base}/api/features/{fid}/spec"),
            auth,
            Some(json!({ "specMarkdown": spec_md })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(patched_body["specMarkdown"], spec_md);
        assert_eq!(patched_body["progress"]["status"], "spec_review");

        // Approve spec via POST /api/features/{id}/spec/approve.
        let (st, approved_body) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/spec/approve"),
            auth,
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(approved_body["specApproved"], true);

        // Export spec via POST /api/features/{id}/spec/export.
        let (st, exported_body) = req_json(
            &client,
            reqwest::Method::POST,
            format!("{base}/api/features/{fid}/spec/export"),
            auth,
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let rel = exported_body["exportedPath"].as_str().unwrap();
        assert!(rel.starts_with("docs/superpowers/specs/"));
        assert!(ws.join(rel).is_file());

        server_task.abort();
        engine.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }
}
