use std::sync::Arc;

use agent_desk_core::extensions::{
    ExtensionsError, ExtensionsManager, ImportExternalSubagentInput, MCPImportExternalInput,
    MCPImportJSONInput, MCPServerInput, MCPTestDraftInput, SkillCreateInput, SkillDuplicateInput,
    SkillOverlayInput, SkillUpdateInput, SubagentInput,
};
use agent_desk_core::models::AgentType;
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::routes::AppServerState;

const MAX_EXTENSIONS_BODY_BYTES: usize = 1024 * 1024;

/// Builds the protected `/api/extensions/*` sub-router (body-limited to 1 MiB).
pub(crate) fn build_extensions_router() -> Router<Arc<AppServerState>> {
    Router::new()
        .route("/api/extensions", get(get_extensions_snapshot_handler))
        .route("/api/extensions/rescan", post(rescan_extensions_handler))
        .route("/api/extensions/subagents", post(create_subagent_handler))
        .route(
            "/api/extensions/subagents/import",
            post(import_external_subagent_handler),
        )
        .route(
            "/api/extensions/subagents/{id}",
            put(update_subagent_handler).delete(delete_subagent_handler),
        )
        .route(
            "/api/extensions/subagents/{id}/sync",
            post(sync_subagent_handler),
        )
        .route(
            "/api/extensions/skills",
            post(create_skill_handler)
                .put(update_skill_handler)
                .delete(delete_skill_handler),
        )
        .route(
            "/api/extensions/skills/content",
            get(read_skill_content_handler),
        )
        .route(
            "/api/extensions/skills/overlay",
            put(update_skill_overlay_handler),
        )
        .route(
            "/api/extensions/skills/duplicate",
            post(duplicate_skill_handler),
        )
        .route("/api/extensions/mcp", post(create_mcp_handler))
        .route(
            "/api/extensions/mcp/import-json",
            post(import_mcp_json_handler),
        )
        .route(
            "/api/extensions/mcp/import-external",
            post(import_external_mcp_handler),
        )
        .route(
            "/api/extensions/mcp/test-draft",
            post(test_mcp_draft_handler),
        )
        .route(
            "/api/extensions/mcp/{id}",
            put(update_mcp_handler).delete(delete_mcp_handler),
        )
        .route("/api/extensions/mcp/{id}/sync", post(sync_mcp_handler))
        .route("/api/extensions/mcp/{id}/test", post(test_mcp_handler))
        .layer(DefaultBodyLimit::max(MAX_EXTENSIONS_BODY_BYTES))
}

struct ExtApiError {
    status: StatusCode,
    message: String,
}

impl ExtApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn from_ext(err: ExtensionsError) -> Self {
        let status = match err {
            ExtensionsError::StoreUnavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            ExtensionsError::ForbiddenPath(_) => StatusCode::FORBIDDEN,
            ExtensionsError::NotFound(_) => StatusCode::NOT_FOUND,
            ExtensionsError::Conflict(_) => StatusCode::CONFLICT,
            ExtensionsError::InvalidInput(_) => StatusCode::BAD_REQUEST,
            ExtensionsError::Io(_) | ExtensionsError::Probe(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, err.to_string())
    }
}

impl IntoResponse for ExtApiError {
    fn into_response(self) -> Response {
        (self.status, axum::Json(json!({ "error": self.message }))).into_response()
    }
}

fn require_extensions(state: &AppServerState) -> Result<Arc<ExtensionsManager>, ExtApiError> {
    state.extensions.clone().ok_or_else(|| {
        ExtApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "extensions service unavailable",
        )
    })
}

fn parse_json<T>(payload: Result<axum::Json<T>, JsonRejection>) -> Result<T, ExtApiError> {
    payload
        .map(|axum::Json(v)| v)
        .map_err(|err| ExtApiError::new(StatusCode::BAD_REQUEST, err.body_text()))
}

fn parse_optional_json<T: Default + serde::de::DeserializeOwned>(
    bytes: &Bytes,
) -> Result<T, ExtApiError> {
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(T::default());
    }
    serde_json::from_slice(bytes)
        .map_err(|err| ExtApiError::new(StatusCode::BAD_REQUEST, format!("invalid json: {err}")))
}

async fn get_extensions_snapshot_handler(
    State(state): State<Arc<AppServerState>>,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    let snap = tokio::task::spawn_blocking(move || mgr.snapshot())
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?;
    Ok(axum::Json(serde_json::to_value(snap).unwrap_or_default()))
}

async fn rescan_extensions_handler(
    State(state): State<Arc<AppServerState>>,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    let snap = tokio::task::spawn_blocking(move || mgr.rescan())
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?;
    Ok(axum::Json(serde_json::to_value(snap).unwrap_or_default()))
}

async fn create_subagent_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<axum::Json<SubagentInput>, JsonRejection>,
) -> Result<(StatusCode, axum::Json<Value>), ExtApiError> {
    let mgr = require_extensions(&state)?;
    let input = parse_json(payload)?;
    let created = tokio::task::spawn_blocking(move || mgr.create_subagent(input))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok((
        StatusCode::CREATED,
        axum::Json(json!({ "subagent": created })),
    ))
}

async fn import_external_subagent_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<axum::Json<ImportExternalSubagentInput>, JsonRejection>,
) -> Result<(StatusCode, axum::Json<Value>), ExtApiError> {
    let mgr = require_extensions(&state)?;
    let input = parse_json(payload)?;
    let imported = tokio::task::spawn_blocking(move || mgr.import_external_subagent(input))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok((
        StatusCode::CREATED,
        axum::Json(json!({ "subagent": imported })),
    ))
}

async fn update_subagent_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    payload: Result<axum::Json<SubagentInput>, JsonRejection>,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    let input = parse_json(payload)?;
    let updated = tokio::task::spawn_blocking(move || mgr.update_subagent(&id, input))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok(axum::Json(json!({ "subagent": updated })))
}

async fn delete_subagent_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    tokio::task::spawn_blocking(move || mgr.delete_subagent(&id))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok(axum::Json(json!({ "ok": true })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncSubagentBody {
    #[serde(default)]
    force_adopt: bool,
}

async fn sync_subagent_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    let req: SyncSubagentBody = parse_optional_json(&body)?;
    let updated =
        tokio::task::spawn_blocking(move || mgr.sync_subagent_by_id(&id, req.force_adopt))
            .await
            .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
            .map_err(ExtApiError::from_ext)?;
    Ok(axum::Json(json!({ "subagent": updated })))
}

#[derive(Debug, Default, Deserialize)]
struct SkillPathQuery {
    #[serde(default)]
    path: String,
}

async fn read_skill_content_handler(
    State(state): State<Arc<AppServerState>>,
    Query(query): Query<SkillPathQuery>,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    let skill_path = query.path.trim().to_string();
    if skill_path.is_empty() {
        return Err(ExtApiError::new(
            StatusCode::BAD_REQUEST,
            "skill path is required",
        ));
    }
    let res = tokio::task::spawn_blocking(move || mgr.read_skill_content(&skill_path))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok(axum::Json(serde_json::to_value(res).unwrap_or_default()))
}

async fn create_skill_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<axum::Json<SkillCreateInput>, JsonRejection>,
) -> Result<(StatusCode, axum::Json<Value>), ExtApiError> {
    let mgr = require_extensions(&state)?;
    let input = parse_json(payload)?;
    let created = tokio::task::spawn_blocking(move || mgr.create_skill(input))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok((StatusCode::CREATED, axum::Json(json!({ "skill": created }))))
}

async fn update_skill_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<axum::Json<SkillUpdateInput>, JsonRejection>,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    let input = parse_json(payload)?;
    let updated = tokio::task::spawn_blocking(move || mgr.update_skill(input))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok(axum::Json(json!({ "skill": updated })))
}

async fn delete_skill_handler(
    State(state): State<Arc<AppServerState>>,
    Query(query): Query<SkillPathQuery>,
    body: Bytes,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    let mut path = query.path.trim().to_string();
    if path.is_empty() {
        let req: SkillPathQuery = parse_optional_json(&body)?;
        path = req.path.trim().to_string();
    }
    if path.is_empty() {
        return Err(ExtApiError::new(
            StatusCode::BAD_REQUEST,
            "skill path is required",
        ));
    }
    tokio::task::spawn_blocking(move || mgr.delete_skill(&path))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok(axum::Json(json!({ "ok": true })))
}

async fn update_skill_overlay_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<axum::Json<SkillOverlayInput>, JsonRejection>,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    let input = parse_json(payload)?;
    let overlay = tokio::task::spawn_blocking(move || mgr.update_skill_overlay(input))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok(axum::Json(json!({ "overlay": overlay })))
}

async fn duplicate_skill_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<axum::Json<SkillDuplicateInput>, JsonRejection>,
) -> Result<(StatusCode, axum::Json<Value>), ExtApiError> {
    let mgr = require_extensions(&state)?;
    let input = parse_json(payload)?;
    let dup = tokio::task::spawn_blocking(move || mgr.duplicate_skill(input))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok((StatusCode::CREATED, axum::Json(json!({ "skill": dup }))))
}

async fn create_mcp_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<axum::Json<MCPServerInput>, JsonRejection>,
) -> Result<(StatusCode, axum::Json<Value>), ExtApiError> {
    let mgr = require_extensions(&state)?;
    let input = parse_json(payload)?;
    let created = tokio::task::spawn_blocking(move || mgr.create_mcp_server(input))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok((
        StatusCode::CREATED,
        axum::Json(json!({ "mcpServer": created })),
    ))
}

async fn update_mcp_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    payload: Result<axum::Json<MCPServerInput>, JsonRejection>,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    let input = parse_json(payload)?;
    let updated = tokio::task::spawn_blocking(move || mgr.update_mcp_server(&id, input))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok(axum::Json(json!({ "mcpServer": updated })))
}

async fn delete_mcp_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    tokio::task::spawn_blocking(move || mgr.delete_mcp_server(&id))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok(axum::Json(json!({ "ok": true })))
}

async fn import_mcp_json_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<axum::Json<MCPImportJSONInput>, JsonRejection>,
) -> Result<(StatusCode, axum::Json<Value>), ExtApiError> {
    let mgr = require_extensions(&state)?;
    let input = parse_json(payload)?;
    let is_dry_run = input.dry_run || input.preview;
    let res = tokio::task::spawn_blocking(move || mgr.import_mcp_json(input))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    let status = if is_dry_run {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((
        status,
        axum::Json(serde_json::to_value(res).unwrap_or_default()),
    ))
}

async fn import_external_mcp_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<axum::Json<MCPImportExternalInput>, JsonRejection>,
) -> Result<(StatusCode, axum::Json<Value>), ExtApiError> {
    let mgr = require_extensions(&state)?;
    let input = parse_json(payload)?;
    let imported = tokio::task::spawn_blocking(move || mgr.import_external_mcp(input))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok((
        StatusCode::CREATED,
        axum::Json(json!({ "mcpServer": imported })),
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncMcpBody {
    #[serde(default)]
    force_adopt: bool,
    #[serde(default)]
    force_adopt_cli: Option<AgentType>,
}

async fn sync_mcp_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    let req: SyncMcpBody = parse_optional_json(&body)?;
    let updated = tokio::task::spawn_blocking(move || {
        mgr.sync_mcp_by_id(&id, req.force_adopt, req.force_adopt_cli)
    })
    .await
    .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
    .map_err(ExtApiError::from_ext)?;
    Ok(axum::Json(json!({ "mcpServer": updated })))
}

async fn test_mcp_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    let (result, updated) = tokio::task::spawn_blocking(move || mgr.test_mcp(&id))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok(axum::Json(json!({
        "result": result,
        "mcpServer": updated,
    })))
}

async fn test_mcp_draft_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<axum::Json<MCPTestDraftInput>, JsonRejection>,
) -> Result<axum::Json<Value>, ExtApiError> {
    let mgr = require_extensions(&state)?;
    let input = parse_json(payload)?;
    let result = tokio::task::spawn_blocking(move || mgr.test_mcp_draft(input))
        .await
        .map_err(|err| ExtApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(ExtApiError::from_ext)?;
    Ok(axum::Json(json!({ "result": result })))
}
