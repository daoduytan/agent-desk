//! RFC 7578 `multipart/form-data` parsing and attachment HTTP helpers for the
//! server layer. All parsing is pure in-memory and bounded by the request body
//! size limit enforced by the router layer.

use agent_desk_core::attachments::AttachmentError;

use crate::routes::ApiError;

const MAX_MULTIPART_BOUNDARY_LEN: usize = 200;

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0usize;
    while i < input.len() {
        match input[i] {
            b'%' => {
                if i + 2 >= input.len() {
                    return None;
                }
                let hi = hex_value(input[i + 1])?;
                let lo = hex_value(input[i + 2])?;
                out.push(hi.saturating_mul(16).saturating_add(lo));
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    Some(out)
}

/// Decodes an RFC 5987 `filename*` value (`charset'lang'percent-encoded`).
/// Only UTF-8 charsets are supported; anything else falls back to `filename`.
fn decode_rfc5987_value(raw: &str) -> Option<String> {
    let mut parts = raw.splitn(3, '\'');
    let charset = parts.next()?.trim();
    let _language = parts.next()?;
    let encoded = parts.next()?;
    if !charset.eq_ignore_ascii_case("utf-8") && !charset.eq_ignore_ascii_case("utf8") {
        return None;
    }
    let bytes = percent_decode(encoded.as_bytes())?;
    String::from_utf8(bytes).ok()
}

/// Splits a header parameter list on `;` while respecting quoted strings and
/// backslash escapes (e.g. `filename="a;b.png"` stays one parameter).
fn split_header_params(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut escaped = false;
    for ch in input.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quote => {
                cur.push(ch);
                escaped = true;
            }
            '"' => {
                in_quote = !in_quote;
                cur.push(ch);
            }
            ';' if !in_quote => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    out.push(cur);
    out
}

/// Removes surrounding quotes and backslash escapes from a parameter value.
fn unquote_param_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some(next) => out.push(next),
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        return out;
    }
    trimmed.to_string()
}

/// Parses `Content-Disposition: form-data; name="file"; filename="..."` and
/// returns `(field_name, filename)` where filename prefers `filename*`
/// (RFC 5987) over `filename`.
fn parse_content_disposition(header_value: &str) -> Option<(String, Option<String>)> {
    let mut params = split_header_params(header_value);
    let _disposition = params.first()?.trim().to_ascii_lowercase();
    let mut name: Option<String> = None;
    let mut filename: Option<String> = None;
    let mut filename_star: Option<String> = None;
    for segment in params.drain(1..) {
        let Some((key, value)) = segment.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = unquote_param_value(value);
        match key.as_str() {
            "name" => name = Some(value),
            "filename" => filename = Some(value),
            "filename*" => filename_star = Some(value),
            _ => {}
        }
    }
    let name = name?;
    let resolved_filename = filename_star
        .and_then(|raw| decode_rfc5987_value(&raw))
        .or(filename)
        .filter(|value| !value.trim().is_empty());
    Some((name, resolved_filename))
}

/// Extracts `(name, filename)` from a part's header block by locating the
/// `Content-Disposition` header line.
fn parse_part_headers(header_block: &[u8]) -> Option<(String, Option<String>)> {
    let text = String::from_utf8_lossy(header_block);
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("content-disposition") {
            return parse_content_disposition(value);
        }
    }
    None
}

/// Extracts the `boundary` parameter from a `multipart/form-data` Content-Type
/// header value. Returns `None` for non-multipart types or invalid boundaries.
pub(crate) fn extract_multipart_boundary(content_type: &str) -> Option<String> {
    let mut segments = content_type.split(';');
    let mime = segments.next()?.trim();
    if !mime.eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    for segment in segments {
        let Some((name, value)) = segment.split_once('=') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("boundary") {
            continue;
        }
        let raw = value.trim();
        let unquoted = if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
            &raw[1..raw.len() - 1]
        } else {
            raw
        };
        let boundary = unquoted
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
            .trim()
            .to_string();
        if boundary.is_empty()
            || boundary.len() > MAX_MULTIPART_BOUNDARY_LEN
            || boundary
                .bytes()
                .any(|byte| byte == b'\r' || byte == b'\n' || byte == 0)
        {
            return None;
        }
        return Some(boundary);
    }
    None
}

/// Finds the header/body separator (`\r\n\r\n` preferred, `\n\n` tolerated).
/// Returns `(header_end_offset, separator_len)`.
fn find_header_separator(buf: &[u8]) -> Option<(usize, usize)> {
    let crlf = find_subslice(buf, b"\r\n\r\n");
    let lf = find_subslice(buf, b"\n\n");
    match (crlf, lf) {
        (Some(a), Some(b)) => {
            if a <= b {
                Some((a, 4))
            } else {
                Some((b, 2))
            }
        }
        (Some(a), None) => Some((a, 4)),
        (None, Some(b)) => Some((b, 2)),
        (None, None) => None,
    }
}

/// Parses a `multipart/form-data` body and returns the first `file` part's
/// `(filename, bytes)`. Tolerates preamble/epilogue and both CRLF and LF line
/// endings. Returns a 400 `ApiError` for malformed bodies.
pub(crate) fn parse_multipart_file(
    content_type: &str,
    body: &[u8],
) -> Result<(String, Vec<u8>), ApiError> {
    let Some(boundary) = extract_multipart_boundary(content_type) else {
        return Err(ApiError::bad_request(
            "request must be multipart/form-data with a boundary",
        ));
    };
    let boundary_bytes = format!("--{boundary}").into_bytes();

    let mut search_from = 0usize;
    loop {
        let Some(delim_pos) = find_subslice(&body[search_from..], &boundary_bytes) else {
            return Err(ApiError::bad_request("multipart body is missing file part"));
        };
        let delim_start = search_from + delim_pos;
        // Skip the closing delimiter (`--boundary--`) if this is it.
        let after = delim_start + boundary_bytes.len();
        if body[after..].starts_with(b"--") {
            // Closing delimiter reached without finding a file part.
            return Err(ApiError::bad_request("multipart body is missing file part"));
        }
        // Part headers start after the boundary line ending.
        let mut pos = after;
        if body[pos..].starts_with(b"\r\n") {
            pos += 2;
        } else if body[pos..].starts_with(b"\n") {
            pos += 1;
        } else if body[pos..].starts_with(b"--") {
            // Closing delimiter.
            return Err(ApiError::bad_request("multipart body is missing file part"));
        } else {
            // Not a valid delimiter line; keep scanning.
            search_from = after;
            continue;
        }

        let Some((header_end, sep_len)) = find_header_separator(&body[pos..]) else {
            return Err(ApiError::bad_request("malformed multipart part headers"));
        };
        let header_block = &body[pos..pos + header_end];
        let content_start = pos + header_end + sep_len;
        let Some((part_name, part_filename)) = parse_part_headers(header_block) else {
            return Err(ApiError::bad_request("malformed multipart part headers"));
        };

        // Find the next boundary delimiter to slice out the part body.
        let Some(next_rel) = find_subslice(&body[content_start..], &boundary_bytes) else {
            return Err(ApiError::bad_request("multipart body is truncated"));
        };
        let next_delim = content_start + next_rel;
        // Strip the line break immediately preceding the delimiter.
        let mut content_end = next_delim;
        if content_end >= 2 && &body[content_end - 2..content_end] == b"\r\n" {
            content_end -= 2;
        } else if content_end >= 1 && body[content_end - 1] == b'\n' {
            content_end -= 1;
        }
        let part_body = &body[content_start..content_end];

        if part_name == "file" {
            let filename = part_filename.unwrap_or_default();
            return Ok((filename, part_body.to_vec()));
        }
        // Non-file part: continue scanning after this delimiter.
        search_from = next_delim;
    }
}

/// Formats a `Content-Disposition` header value for attachment responses.
/// Emits an ASCII `filename` fallback plus RFC 5987 `filename*` when the name
/// contains non-ASCII characters. CR/LF are stripped from the filename.
pub(crate) fn format_content_disposition(disposition_type: &str, filename: &str) -> String {
    let disp = {
        let trimmed = disposition_type.trim();
        if trimmed.is_empty() {
            "attachment"
        } else {
            trimmed
        }
    };
    let cleaned: String = filename
        .chars()
        .filter(|ch| *ch != '\r' && *ch != '\n')
        .collect();
    let name = if cleaned.trim().is_empty() {
        "attachment".to_string()
    } else {
        cleaned
    };

    let mut fallback = String::with_capacity(name.len());
    for ch in name.chars() {
        match ch {
            '"' => fallback.push_str("\\\""),
            '\\' => fallback.push_str("\\\\"),
            ch if ch.is_ascii() && !ch.is_control() => fallback.push(ch),
            _ => fallback.push('_'),
        }
    }

    let mut out = format!("{disp}; filename=\"{fallback}\"");
    if !name.is_ascii() {
        out.push_str("; filename*=UTF-8''");
        for &byte in name.as_bytes() {
            let is_attr = byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'&'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                );
            if is_attr {
                out.push(byte as char);
            } else {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

/// Maps a core `AttachmentError` to an HTTP `ApiError`, preserving stable
/// machine-readable `code` values and appropriate status codes.
pub(crate) fn map_attachment_error(err: AttachmentError) -> ApiError {
    let status = match &err {
        AttachmentError::NotFound { .. } => axum::http::StatusCode::NOT_FOUND,
        AttachmentError::Invalid { .. } => axum::http::StatusCode::BAD_REQUEST,
        AttachmentError::TooLarge { .. } => axum::http::StatusCode::PAYLOAD_TOO_LARGE,
        AttachmentError::Forbidden { .. } => axum::http::StatusCode::FORBIDDEN,
        AttachmentError::Conflict { .. } => axum::http::StatusCode::CONFLICT,
        AttachmentError::Storage(_) => return ApiError::internal(err.to_string()),
    };
    let code = err.code().unwrap_or("attachment_error");
    ApiError::with_code(status, code, err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    fn multipart_body(boundary: &str, disposition: &str, data: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"file\"; {disposition}\r\n").as_bytes(),
        );
        body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
        body.extend_from_slice(data);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        body
    }

    #[test]
    fn parses_standard_filename() {
        let body = multipart_body("abc123", "filename=\"photo.png\"", b"PNGDATA");
        let (name, data) =
            parse_multipart_file("multipart/form-data; boundary=abc123", &body).unwrap();
        assert_eq!(name, "photo.png");
        assert_eq!(data, b"PNGDATA");
    }

    #[test]
    fn parses_rfc5987_filename_star() {
        let disposition = "filename*=UTF-8''%E1%BA%A3nh%20ch%E1%BB%A5p.png";
        let body = multipart_body("bnd", disposition, b"DATA");
        let (name, data) =
            parse_multipart_file("multipart/form-data; boundary=bnd", &body).unwrap();
        assert_eq!(name, "ảnh chụp.png");
        assert_eq!(data, b"DATA");
    }

    #[test]
    fn parses_quoted_boundary_and_extra_params() {
        let body = multipart_body("xyz", "filename=\"a.txt\"", b"hi");
        let (name, _) = parse_multipart_file(
            "multipart/form-data; charset=utf-8; boundary=\"xyz\"",
            &body,
        )
        .unwrap();
        assert_eq!(name, "a.txt");
    }

    #[test]
    fn skips_non_file_parts_and_finds_file() {
        let mut body = Vec::new();
        body.extend_from_slice(b"--mix\r\nContent-Disposition: form-data; name=\"meta\"\r\n\r\n{}");
        body.extend_from_slice(b"\r\n--mix\r\nContent-Disposition: form-data; name=\"file\"; filename=\"f.bin\"\r\n\r\nBIN");
        body.extend_from_slice(b"\r\n--mix--\r\n");
        let (name, data) =
            parse_multipart_file("multipart/form-data; boundary=mix", &body).unwrap();
        assert_eq!(name, "f.bin");
        assert_eq!(data, b"BIN");
    }

    #[test]
    fn rejects_non_multipart_content_type() {
        let err = parse_multipart_file("application/json", b"{}").unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn rejects_missing_boundary() {
        let err = parse_multipart_file("multipart/form-data", b"--x\r\n").unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn rejects_body_without_file_part() {
        let body = b"--b\r\nContent-Disposition: form-data; name=\"other\"\r\n\r\nx\r\n--b--\r\n";
        let err = parse_multipart_file("multipart/form-data; boundary=b", body).unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn rejects_truncated_body() {
        let body =
            b"--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a\"\r\n\r\nno-end";
        let err = parse_multipart_file("multipart/form-data; boundary=b", body).unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn content_disposition_strips_crlf_and_adds_filename_star() {
        let header = format_content_disposition("inline", "bad\r\nname.png\"; evil=\"x");
        assert!(!header.contains('\r'));
        assert!(!header.contains('\n'));
        assert!(header.starts_with("inline; filename=\""));
    }

    #[test]
    fn content_disposition_unicode_gets_filename_star() {
        let header = format_content_disposition("attachment", "ảnh.png");
        assert!(header.contains("filename=\"_nh.png\""));
        assert!(header.contains("filename*=UTF-8''"));
        assert!(header.contains("%E1%BA%A3nh.png"));
    }

    #[test]
    fn content_disposition_ascii_only_has_no_filename_star() {
        let header = format_content_disposition("attachment", "plain.txt");
        assert_eq!(header, "attachment; filename=\"plain.txt\"");
    }

    #[test]
    fn maps_attachment_errors_to_status_and_code() {
        let err = map_attachment_error(AttachmentError::TooLarge {
            code: "attachment_too_large",
            message: "too big".to_string(),
        });
        assert_eq!(err.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(err.code, Some("attachment_too_large"));

        let err = map_attachment_error(AttachmentError::Conflict {
            code: "attachment_bound",
            message: "bound".to_string(),
        });
        assert_eq!(err.status, StatusCode::CONFLICT);
        assert_eq!(err.code, Some("attachment_bound"));

        let err = map_attachment_error(AttachmentError::NotFound {
            code: "attachment_not_found",
            message: "missing".to_string(),
        });
        assert_eq!(err.status, StatusCode::NOT_FOUND);
    }
}
