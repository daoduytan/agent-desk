use std::sync::Arc;

use agent_desk_core::models::CoreError;
use agent_desk_core::notifications::{
    MAX_NOTIFICATION_LIST_LIMIT, NotificationCategory, NotificationKind, NotificationListFilter,
    NotificationPreferences, NotificationPreferencesPatch, NotificationRecord,
};
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::routes::{ApiError, AppServerState, now_epoch_ms};

const MAX_NOTIFICATION_BODY_BYTES: usize = 64 * 1024;

/// Builds the PIN-protected Notification Center REST sub-router.
pub(crate) fn build_notification_router() -> Router<Arc<AppServerState>> {
    Router::new()
        .route(
            "/api/notifications",
            get(list_notifications_handler).delete(clear_notifications_handler),
        )
        .route(
            "/api/notifications/read-all",
            post(mark_all_notifications_read_handler),
        )
        .route(
            "/api/notifications/{id}/read",
            post(mark_notification_read_handler),
        )
        .route(
            "/api/notifications/{id}",
            delete(delete_notification_handler),
        )
        .route(
            "/api/settings/notifications",
            get(get_notification_preferences_handler).put(update_notification_preferences_handler),
        )
        .layer(DefaultBodyLimit::max(MAX_NOTIFICATION_BODY_BYTES))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListNotificationsQuery {
    #[serde(default)]
    unread: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    limit: Option<String>,
    #[serde(default)]
    before_created_at_ms: Option<String>,
    #[serde(default)]
    before_id: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct NotificationsListResponse {
    notifications: Vec<NotificationRecord>,
    unread_count: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MarkNotificationReadResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    notification: Option<NotificationRecord>,
    unread_count: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MarkAllNotificationsReadResponse {
    updated: usize,
    unread_count: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeleteNotificationResponse {
    ok: bool,
    unread_count: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ClearNotificationsResponse {
    deleted: usize,
    unread_count: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct NotificationPreferencesResponse {
    preferences: NotificationPreferences,
}

fn map_core_error(err: CoreError) -> ApiError {
    ApiError::internal(err.to_string())
}

fn parse_unread_param(raw: Option<&str>) -> Result<bool, ApiError> {
    let Some(value) = raw else {
        return Ok(false);
    };
    let normalized = value.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "" | "false" | "0" | "no" => Ok(false),
        "true" | "1" | "yes" => Ok(true),
        _ => Err(ApiError::bad_request(
            "invalid unread query parameter: expected true or false",
        )),
    }
}

fn parse_category_param(raw: Option<&str>) -> Result<Option<NotificationCategory>, ApiError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        return Ok(None);
    }
    NotificationCategory::parse(trimmed)
        .map(Some)
        .ok_or_else(|| {
            ApiError::bad_request(
                "invalid category query parameter: expected session, git, workflow, or update",
            )
        })
}

fn parse_kind_param(raw: Option<&str>) -> Result<Option<NotificationKind>, ApiError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    NotificationKind::parse(trimmed)
        .map(Some)
        .ok_or_else(|| ApiError::bad_request("invalid kind query parameter"))
}

fn parse_limit_param(raw: Option<&str>) -> Result<Option<usize>, ApiError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = trimmed
        .parse::<usize>()
        .map_err(|_| ApiError::bad_request("invalid limit query parameter"))?;
    Ok(Some(parsed.clamp(1, MAX_NOTIFICATION_LIST_LIMIT)))
}

fn parse_before_created_at_ms(raw: Option<&str>) -> Result<Option<i64>, ApiError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = trimmed
        .parse::<i64>()
        .map_err(|_| ApiError::bad_request("invalid beforeCreatedAtMs query parameter"))?;
    Ok(Some(parsed))
}

fn parse_list_filter(query: &ListNotificationsQuery) -> Result<NotificationListFilter, ApiError> {
    let unread_only = parse_unread_param(query.unread.as_deref())?;
    let category = parse_category_param(query.category.as_deref())?;
    let kind = parse_kind_param(query.kind.as_deref())?;
    let limit = parse_limit_param(query.limit.as_deref())?;
    let before_created_at_ms = parse_before_created_at_ms(query.before_created_at_ms.as_deref())?;
    let before_id = query
        .before_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(ToString::to_string);

    Ok(NotificationListFilter {
        category,
        kind,
        unread_only,
        limit,
        before_created_at_ms,
        before_id,
    })
}

async fn list_notifications_handler(
    State(state): State<Arc<AppServerState>>,
    query: Result<Query<ListNotificationsQuery>, QueryRejection>,
) -> Result<Json<NotificationsListResponse>, ApiError> {
    let Query(raw_query) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let filter = parse_list_filter(&raw_query)?;
    let hub = Arc::clone(&state.notifications);

    let (notifications, unread_count) = tokio::task::spawn_blocking(move || {
        let notifications = hub.list(&filter).map_err(map_core_error)?;
        let unread_count = hub.unread_count().map_err(map_core_error)?;
        Ok::<_, ApiError>((notifications, unread_count))
    })
    .await
    .map_err(|err| ApiError::internal(format!("list notifications task failed: {err}")))??;

    Ok(Json(NotificationsListResponse {
        notifications,
        unread_count,
    }))
}

async fn mark_notification_read_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<MarkNotificationReadResponse>, ApiError> {
    let trimmed = id.trim().to_string();
    if trimmed.is_empty() {
        return Err(ApiError::not_found("notification not found"));
    }
    let hub = Arc::clone(&state.notifications);
    let now_ms = now_epoch_ms();

    let (notification, unread_count) = tokio::task::spawn_blocking(move || {
        let changed = hub.mark_read(&trimmed, now_ms).map_err(map_core_error)?;
        let record = hub.get(&trimmed).map_err(map_core_error)?;
        if !changed && record.is_none() {
            return Err(ApiError::not_found("notification not found"));
        }
        let unread_count = hub.unread_count().map_err(map_core_error)?;
        Ok::<_, ApiError>((record, unread_count))
    })
    .await
    .map_err(|err| ApiError::internal(format!("mark notification read task failed: {err}")))??;

    Ok(Json(MarkNotificationReadResponse {
        ok: true,
        notification,
        unread_count,
    }))
}

async fn mark_all_notifications_read_handler(
    State(state): State<Arc<AppServerState>>,
) -> Result<Json<MarkAllNotificationsReadResponse>, ApiError> {
    let hub = Arc::clone(&state.notifications);
    let now_ms = now_epoch_ms();

    let (updated, unread_count) = tokio::task::spawn_blocking(move || {
        let updated = hub.mark_all_read(now_ms).map_err(map_core_error)?;
        let unread_count = hub.unread_count().map_err(map_core_error)?;
        Ok::<_, ApiError>((updated, unread_count))
    })
    .await
    .map_err(|err| {
        ApiError::internal(format!("mark all notifications read task failed: {err}"))
    })??;

    Ok(Json(MarkAllNotificationsReadResponse {
        updated,
        unread_count,
    }))
}

async fn delete_notification_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<DeleteNotificationResponse>, ApiError> {
    let trimmed = id.trim().to_string();
    if trimmed.is_empty() {
        return Err(ApiError::not_found("notification not found"));
    }
    let hub = Arc::clone(&state.notifications);

    let unread_count = tokio::task::spawn_blocking(move || {
        let deleted = hub.delete(&trimmed).map_err(map_core_error)?;
        if !deleted {
            return Err(ApiError::not_found("notification not found"));
        }
        hub.unread_count().map_err(map_core_error)
    })
    .await
    .map_err(|err| ApiError::internal(format!("delete notification task failed: {err}")))??;

    Ok(Json(DeleteNotificationResponse {
        ok: true,
        unread_count,
    }))
}

async fn clear_notifications_handler(
    State(state): State<Arc<AppServerState>>,
) -> Result<Json<ClearNotificationsResponse>, ApiError> {
    let hub = Arc::clone(&state.notifications);

    let (deleted, unread_count) = tokio::task::spawn_blocking(move || {
        let deleted = hub.clear().map_err(map_core_error)?;
        let unread_count = hub.unread_count().map_err(map_core_error)?;
        Ok::<_, ApiError>((deleted, unread_count))
    })
    .await
    .map_err(|err| ApiError::internal(format!("clear notifications task failed: {err}")))??;

    Ok(Json(ClearNotificationsResponse {
        deleted,
        unread_count,
    }))
}

async fn get_notification_preferences_handler(
    State(state): State<Arc<AppServerState>>,
) -> Json<NotificationPreferencesResponse> {
    Json(NotificationPreferencesResponse {
        preferences: state.notifications.preferences(),
    })
}

async fn update_notification_preferences_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<NotificationPreferencesPatch>, JsonRejection>,
) -> Result<Json<NotificationPreferencesResponse>, ApiError> {
    let Json(patch) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let hub = Arc::clone(&state.notifications);

    let preferences =
        tokio::task::spawn_blocking(move || hub.update_preferences(&patch).map_err(map_core_error))
            .await
            .map_err(|err| {
                ApiError::internal(format!("update notification prefs task failed: {err}"))
            })??;

    Ok(Json(NotificationPreferencesResponse { preferences }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    #[test]
    fn parse_unread_param_handles_booleans_and_rejects_invalid() {
        assert!(!parse_unread_param(None).unwrap());
        for raw in ["", "  ", "false", "FALSE", "0", "no"] {
            assert!(!parse_unread_param(Some(raw)).unwrap(), "raw={raw:?}");
        }
        for raw in ["true", " TRUE ", "1", "yes"] {
            assert!(parse_unread_param(Some(raw)).unwrap(), "raw={raw:?}");
        }
        let err = parse_unread_param(Some("maybe")).unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn parse_category_and_kind_params_normalize_and_validate() {
        assert_eq!(parse_category_param(None).unwrap(), None);
        assert_eq!(parse_category_param(Some("")).unwrap(), None);
        assert_eq!(parse_category_param(Some(" ALL ")).unwrap(), None);
        assert_eq!(
            parse_category_param(Some(" Session ")).unwrap(),
            Some(NotificationCategory::Session)
        );
        assert_eq!(
            parse_category_param(Some("GIT")).unwrap(),
            Some(NotificationCategory::Git)
        );
        assert_eq!(
            parse_category_param(Some("workflow")).unwrap(),
            Some(NotificationCategory::Workflow)
        );
        assert_eq!(
            parse_category_param(Some("update")).unwrap(),
            Some(NotificationCategory::Update)
        );
        assert_eq!(
            parse_category_param(Some("unknown")).unwrap_err().status,
            StatusCode::BAD_REQUEST
        );

        assert_eq!(parse_kind_param(None).unwrap(), None);
        assert_eq!(parse_kind_param(Some("   ")).unwrap(), None);
        assert_eq!(
            parse_kind_param(Some(" GIT_NEW_PR ")).unwrap(),
            Some(NotificationKind::GitNewPr)
        );
        assert_eq!(
            parse_kind_param(Some("bad_kind")).unwrap_err().status,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn parse_limit_and_cursor_params_clamp_and_validate() {
        assert_eq!(parse_limit_param(None).unwrap(), None);
        assert_eq!(parse_limit_param(Some("  ")).unwrap(), None);
        assert_eq!(parse_limit_param(Some("0")).unwrap(), Some(1));
        assert_eq!(parse_limit_param(Some("25")).unwrap(), Some(25));
        assert_eq!(
            parse_limit_param(Some("999")).unwrap(),
            Some(MAX_NOTIFICATION_LIST_LIMIT)
        );
        assert_eq!(
            parse_limit_param(Some("abc")).unwrap_err().status,
            StatusCode::BAD_REQUEST
        );

        assert_eq!(parse_before_created_at_ms(None).unwrap(), None);
        assert_eq!(parse_before_created_at_ms(Some("")).unwrap(), None);
        assert_eq!(
            parse_before_created_at_ms(Some(" 1700000000000 ")).unwrap(),
            Some(1_700_000_000_000)
        );
        assert_eq!(
            parse_before_created_at_ms(Some("not-ts"))
                .unwrap_err()
                .status,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn parse_list_filter_builds_combined_filter() {
        let query = ListNotificationsQuery {
            unread: Some("true".to_string()),
            category: Some("workflow".to_string()),
            kind: Some("workflow_checkpoint".to_string()),
            limit: Some("15".to_string()),
            before_created_at_ms: Some("1700000005000".to_string()),
            before_id: Some("  notif-abc  ".to_string()),
        };
        let filter = parse_list_filter(&query).unwrap();
        assert!(filter.unread_only);
        assert_eq!(filter.category, Some(NotificationCategory::Workflow));
        assert_eq!(filter.kind, Some(NotificationKind::WorkflowCheckpoint));
        assert_eq!(filter.limit, Some(15));
        assert_eq!(filter.before_created_at_ms, Some(1_700_000_005_000));
        assert_eq!(filter.before_id.as_deref(), Some("notif-abc"));
    }
}
