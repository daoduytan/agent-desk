use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;
use serde_json::json;

const IMMUTABLE_CACHE: &str = "public, max-age=31536000, immutable";
const NO_CACHE: &str = "no-cache";

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
struct MobilePwaAssets;

/// Serves embedded Mobile PWA static files from `web/dist/` with SPA fallback.
///
/// Reserved backend prefixes (`/api`, `/ws`, `/hook`) always return `404` JSON
/// rather than falling back to `index.html`.
pub async fn serve_static_asset(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');

    if is_reserved_backend_path(path) {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "not found" }))).into_response();
    }

    if has_unsafe_path_pattern(path) {
        return StatusCode::NOT_FOUND.into_response();
    }

    if path.is_empty() {
        return serve_index_html();
    }

    let cache_control = if path.starts_with("assets/") {
        IMMUTABLE_CACHE
    } else {
        NO_CACHE
    };

    if let Some(resp) = serve_embedded_file(path, cache_control) {
        return resp;
    }

    if looks_like_static_asset(path) {
        return StatusCode::NOT_FOUND.into_response();
    }

    serve_index_html()
}

fn has_unsafe_path_pattern(path: &str) -> bool {
    if path.contains("..") || path.contains('\0') || path.contains('\\') {
        return true;
    }
    let lower = path.to_ascii_lowercase();
    lower.contains("%2e%2e") || lower.contains("%00") || lower.contains("%5c")
}

fn is_reserved_backend_path(path: &str) -> bool {
    path == "api"
        || path.starts_with("api/")
        || path == "ws"
        || path.starts_with("ws/")
        || path == "hook"
        || path.starts_with("hook/")
}

fn looks_like_static_asset(path: &str) -> bool {
    if path.starts_with("assets/") {
        return true;
    }

    let last_segment = path.rsplit('/').next().unwrap_or(path);
    let Some((_, ext)) = last_segment.rsplit_once('.') else {
        return false;
    };

    matches!(
        ext.to_ascii_lowercase().as_str(),
        "js" | "mjs"
            | "cjs"
            | "css"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "svg"
            | "json"
            | "ico"
            | "webp"
            | "avif"
            | "map"
            | "txt"
            | "xml"
            | "woff"
            | "woff2"
            | "ttf"
            | "otf"
            | "eot"
            | "wasm"
            | "webmanifest"
            | "html"
            | "htm"
    )
}

fn serve_embedded_file(path: &str, cache_control: &'static str) -> Option<Response> {
    let file = MobilePwaAssets::get(path)?;
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let mut headers = HeaderMap::new();
    if let Ok(ct) = HeaderValue::from_str(mime.as_ref()) {
        headers.insert(header::CONTENT_TYPE, ct);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    Some((StatusCode::OK, headers, file.data).into_response())
}

fn serve_index_html() -> Response {
    serve_embedded_file("index.html", NO_CACHE).unwrap_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "mobile PWA assets are unavailable",
        )
            .into_response()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
    use serde_json::Value;

    async fn read_body_string(resp: Response) -> String {
        let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[tokio::test]
    async fn root_and_spa_routes_serve_index_html_with_no_cache() {
        for path in ["/", "/sessions/abc", "/settings"] {
            let resp = serve_static_asset(path.parse().unwrap()).await;
            assert_eq!(resp.status(), StatusCode::OK, "path={path}");
            let ct = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            assert!(
                ct.starts_with("text/html"),
                "expected text/html for {path}, got {ct:?}"
            );
            assert_eq!(
                resp.headers()
                    .get(CACHE_CONTROL)
                    .and_then(|v| v.to_str().ok()),
                Some("no-cache"),
                "path={path}"
            );
            let body = read_body_string(resp).await;
            assert!(
                body.contains(r#"<div id="root"></div>"#),
                "expected index.html root div for {path}"
            );
        }
    }

    #[tokio::test]
    async fn root_static_files_use_no_cache_and_hashed_assets_use_immutable_cache() {
        let manifest = serve_static_asset("/manifest.json".parse().unwrap()).await;
        assert_eq!(manifest.status(), StatusCode::OK);
        assert!(
            manifest
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .contains("json")
        );
        assert_eq!(
            manifest
                .headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-cache")
        );

        let sw = serve_static_asset("/sw.js".parse().unwrap()).await;
        assert_eq!(sw.status(), StatusCode::OK);
        assert!(
            sw.headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .contains("javascript")
        );
        assert_eq!(
            sw.headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-cache")
        );

        // Extract a real hashed asset path from embedded index.html and verify immutable caching.
        let index_resp = serve_static_asset("/".parse().unwrap()).await;
        let index_html = read_body_string(index_resp).await;
        let asset_start = index_html
            .find("/assets/")
            .expect("index.html should reference at least one /assets/ bundle");
        let asset_rest = &index_html[asset_start..];
        let asset_end = asset_rest
            .find('"')
            .expect("asset href/src should terminate with quote");
        let asset_path = &asset_rest[..asset_end];

        let asset_resp = serve_static_asset(asset_path.parse().unwrap()).await;
        assert_eq!(asset_resp.status(), StatusCode::OK);
        assert_eq!(
            asset_resp
                .headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("public, max-age=31536000, immutable")
        );
    }

    #[tokio::test]
    async fn reserved_api_ws_hook_paths_return_404_json_never_html() {
        for path in [
            "/api",
            "/api/nonexistent",
            "/ws",
            "/ws/extra",
            "/hook",
            "/hook/unknown",
        ] {
            let resp = serve_static_asset(path.parse().unwrap()).await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "path={path}");
            let ct = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            assert!(
                ct.contains("application/json"),
                "expected JSON 404 for {path}, got {ct:?}"
            );
            let body = read_body_string(resp).await;
            let parsed: Value = serde_json::from_str(&body).expect("404 body should be valid JSON");
            assert_eq!(parsed["error"], "not found");
        }
    }

    #[tokio::test]
    async fn api_prefix_segment_boundary_allows_spa_routes_like_apiv2() {
        let resp = serve_static_asset("/apiv2/dashboard".parse().unwrap()).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = read_body_string(resp).await;
        assert!(body.contains(r#"<div id="root"></div>"#));
    }

    #[tokio::test]
    async fn missing_static_assets_and_traversal_return_404() {
        for path in [
            "/assets/missing.js",
            "/assets/missing-no-ext",
            "/missing.css",
            "/missing.png",
            "/missing.svg",
            "/missing.json",
            "/missing.ico",
            "/missing.webp",
            "/missing.map",
            "/missing.txt",
            "/missing.woff2",
            "/../etc/passwd",
            "/assets/../index.html",
            "/%2e%2e/etc/passwd",
            "/foo%00bar",
        ] {
            let resp = serve_static_asset(path.parse().unwrap()).await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "path={path}");
        }
    }
}
