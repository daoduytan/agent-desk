use axum::http::{HeaderMap, header};

pub const AUTH_COOKIE_NAME: &str = "agent_desk_token";

/// Compares two byte slices without early-exiting on byte mismatches.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = a.len() ^ b.len();
    for i in 0..max_len {
        let ba = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(ba ^ bb);
    }
    diff == 0
}

/// Extracts a named cookie value from a `Cookie` header string, preserving any `=` inside the value.
pub fn extract_cookie_value<'a>(cookie_header: &'a str, name: &str) -> Option<&'a str> {
    for segment in cookie_header.split(';') {
        let trimmed = segment.trim();
        if let Some((cookie_name, cookie_value)) = trimmed.split_once('=')
            && cookie_name.trim() == name
        {
            return Some(cookie_value.trim());
        }
    }
    None
}

fn extract_bearer_token(header_value: &str) -> Option<&str> {
    let trimmed = header_value.trim();
    let (scheme, rest) = trimmed.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = rest.trim();
    if token.is_empty() { None } else { Some(token) }
}

/// Checks whether a request is authorized via open mode, `Authorization: Bearer`,
/// query `?token=`, or the `agent_desk_token` cookie.
pub fn is_authorized(
    expected_token: Option<&str>,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> bool {
    let Some(expected) = expected_token
        .map(str::trim)
        .filter(|token| !token.is_empty())
    else {
        return true;
    };
    let expected_bytes = expected.as_bytes();

    for value in headers.get_all(header::AUTHORIZATION) {
        if let Ok(raw) = value.to_str()
            && let Some(candidate) = extract_bearer_token(raw)
            && constant_time_eq(candidate.as_bytes(), expected_bytes)
        {
            return true;
        }
    }

    if let Some(candidate) = query_token
        && constant_time_eq(candidate.as_bytes(), expected_bytes)
    {
        return true;
    }

    for value in headers.get_all(header::COOKIE) {
        if let Ok(cookie_header) = value.to_str()
            && let Some(candidate) = extract_cookie_value(cookie_header, AUTH_COOKIE_NAME)
            && constant_time_eq(candidate.as_bytes(), expected_bytes)
        {
            return true;
        }
    }

    false
}

/// Formats the `Set-Cookie` header value used after successful PIN verification.
pub fn build_auth_cookie_header(token: &str) -> String {
    format!("{AUTH_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/")
}

/// Formats the `Set-Cookie` header value used to clear the auth cookie on logout.
pub fn build_clear_auth_cookie_header() -> String {
    format!("{AUTH_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use axum::http::header::{AUTHORIZATION, COOKIE};

    #[test]
    fn constant_time_eq_compares_bytes_and_lengths() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"secret-pin", b"secret-pin"));
        assert!(!constant_time_eq(b"secret-pin", b"Secret-pin"));
        assert!(!constant_time_eq(b"secret-pin", b"secret-pio"));
        assert!(!constant_time_eq(b"secret", b"secret1"));
        assert!(!constant_time_eq(b"secret", b"secret\0"));
        assert!(!constant_time_eq(b"secret1", b"secret"));
    }

    #[test]
    fn extract_cookie_value_handles_multiple_cookies_whitespace_and_equals() {
        assert_eq!(
            extract_cookie_value("agent_desk_token=pin123", AUTH_COOKIE_NAME),
            Some("pin123")
        );
        assert_eq!(
            extract_cookie_value(
                "theme=dark;  agent_desk_token = tok=en== ; other=1",
                AUTH_COOKIE_NAME
            ),
            Some("tok=en==")
        );
        assert_eq!(
            extract_cookie_value(
                "my_agent_desk_token=wrong; agent_desk_token=right",
                AUTH_COOKIE_NAME
            ),
            Some("right")
        );
        assert_eq!(
            extract_cookie_value("malformed; other=1", AUTH_COOKIE_NAME),
            None
        );
        assert_eq!(extract_cookie_value("", AUTH_COOKIE_NAME), None);
    }

    #[test]
    fn is_authorized_allows_open_mode_when_expected_token_missing_or_blank() {
        let headers = HeaderMap::new();
        assert!(is_authorized(None, &headers, None));
        assert!(is_authorized(Some(""), &headers, None));
        assert!(is_authorized(Some("   \t  "), &headers, None));
    }

    #[test]
    fn is_authorized_accepts_bearer_header_case_insensitively() {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer my-pin"));
        assert!(is_authorized(Some("my-pin"), &headers, None));

        let mut lower_headers = HeaderMap::new();
        lower_headers.insert(
            AUTHORIZATION,
            HeaderValue::from_static("  bearer   my-pin  "),
        );
        assert!(is_authorized(Some("  my-pin  "), &lower_headers, None));

        let mut wrong_scheme = HeaderMap::new();
        wrong_scheme.insert(AUTHORIZATION, HeaderValue::from_static("Basic my-pin"));
        assert!(!is_authorized(Some("my-pin"), &wrong_scheme, None));

        let mut missing_space = HeaderMap::new();
        missing_space.insert(AUTHORIZATION, HeaderValue::from_static("Bearermy-pin"));
        assert!(!is_authorized(Some("my-pin"), &missing_space, None));

        let mut multi_auth = HeaderMap::new();
        multi_auth.append(AUTHORIZATION, HeaderValue::from_static("Basic ignored"));
        multi_auth.append(AUTHORIZATION, HeaderValue::from_static("BEARER my-pin"));
        assert!(is_authorized(Some("my-pin"), &multi_auth, None));
    }

    #[test]
    fn is_authorized_accepts_query_token_and_rejects_padded_or_wrong_query() {
        let headers = HeaderMap::new();
        assert!(is_authorized(Some("my-pin"), &headers, Some("my-pin")));
        assert!(!is_authorized(Some("my-pin"), &headers, Some(" my-pin ")));
        assert!(!is_authorized(Some("my-pin"), &headers, Some("wrong")));
        assert!(!is_authorized(Some("my-pin"), &headers, None));
    }

    #[test]
    fn is_authorized_accepts_cookie_across_multiple_cookie_headers() {
        let mut headers = HeaderMap::new();
        headers.append(COOKIE, HeaderValue::from_static("foo=bar"));
        headers.append(
            COOKIE,
            HeaderValue::from_static("other=1; agent_desk_token=my-pin=1; x=y"),
        );
        assert!(is_authorized(Some("my-pin=1"), &headers, None));
        assert!(!is_authorized(Some("wrong"), &headers, None));
    }

    #[test]
    fn build_auth_cookie_header_formats_secure_cookie_attributes() {
        assert_eq!(
            build_auth_cookie_header("pin-999"),
            "agent_desk_token=pin-999; HttpOnly; SameSite=Lax; Path=/"
        );
    }

    #[test]
    fn build_clear_auth_cookie_header_expires_cookie_immediately() {
        assert_eq!(
            build_clear_auth_cookie_header(),
            "agent_desk_token=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0"
        );
    }
}
