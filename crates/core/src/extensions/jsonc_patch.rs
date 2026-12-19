use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy)]
struct JsonSpan {
    val_start: usize,
    val_end: usize,
}

struct JsoncDocument {
    raw: Vec<u8>,
    mcp_span: Option<JsonSpan>,
    last_prop_end: usize,
    has_props: bool,
    has_trailing_comma: bool,
    root_close_idx: usize,
}

/// Strips UTF-8 BOM, `//` and `/* */` comments, and trailing commas strictly.
pub fn strip_jsonc_strict(src: &[u8]) -> Result<Vec<u8>, String> {
    let no_bom = src.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(src);
    let no_comments = strip_comments_strict(no_bom)?;
    Ok(strip_trailing_commas(&no_comments))
}

/// Strips UTF-8 BOM, comments, and trailing commas best-effort for discovery reading.
pub fn strip_jsonc_best_effort(src: &[u8]) -> Vec<u8> {
    if let Ok(strict) = strip_jsonc_strict(src) {
        return strict;
    }
    let no_bom = src.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(src);
    strip_trailing_commas(&strip_comments_best_effort(no_bom))
}

/// Parses the top-level `"mcp"` object from an OpenCode `opencode.json(c)` document.
pub fn parse_jsonc_mcp_map(src: &[u8]) -> Result<Map<String, Value>, String> {
    if src.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(Map::new());
    }
    let cleaned = strip_jsonc_strict(src)?;
    let trimmed_str = std::str::from_utf8(&cleaned)
        .map_err(|_| "invalid UTF-8 in JSONC config".to_string())?
        .trim();
    if trimmed_str.is_empty() {
        return Ok(Map::new());
    }
    let root: Value =
        serde_json::from_str(trimmed_str).map_err(|err| format!("invalid JSONC: {err}"))?;
    let obj = root
        .as_object()
        .ok_or_else(|| "JSONC root must be an object".to_string())?;
    match obj.get("mcp") {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(m)) => Ok(m.clone()),
        Some(_) => Err("\"mcp\" field in OpenCode config must be an object".to_string()),
    }
}

/// Patches only the top-level `"mcp"` property inside `orig`, preserving comments and sibling keys.
pub fn patch_opencode_jsonc_mcp(
    orig: &[u8],
    new_mcp: &Map<String, Value>,
) -> Result<Vec<u8>, String> {
    if orig.iter().all(|b| b.is_ascii_whitespace()) {
        if new_mcp.is_empty() {
            return Ok(b"{}\n".to_vec());
        }
        let mut root = Map::new();
        root.insert("mcp".to_string(), Value::Object(new_mcp.clone()));
        let mut formatted = serde_json::to_vec_pretty(&Value::Object(root))
            .map_err(|err| format!("serialize opencode config: {err}"))?;
        formatted.push(b'\n');
        return Ok(formatted);
    }

    let doc = parse_jsonc_document(orig)?;
    let mut rendered_mcp = serde_json::to_string_pretty(&Value::Object(new_mcp.clone()))
        .map_err(|err| format!("serialize mcp object: {err}"))?;
    if rendered_mcp.contains('\n') {
        rendered_mcp = rendered_mcp.replace('\n', "\n  ");
    }

    let mut out = Vec::with_capacity(doc.raw.len() + rendered_mcp.len() + 32);
    if let Some(span) = doc.mcp_span {
        out.extend_from_slice(&doc.raw[..span.val_start]);
        out.extend_from_slice(rendered_mcp.as_bytes());
        out.extend_from_slice(&doc.raw[span.val_end..]);
    } else if doc.has_props {
        out.extend_from_slice(&doc.raw[..doc.last_prop_end]);
        if !doc.has_trailing_comma {
            out.push(b',');
        }
        out.extend_from_slice(b"\n  \"mcp\": ");
        out.extend_from_slice(rendered_mcp.as_bytes());
        let tail = &doc.raw[doc.last_prop_end..];
        if !tail.starts_with(b"\n") && !tail.starts_with(b"\r\n") {
            let trimmed_tail = skip_leading_ws(tail);
            if trimmed_tail == b"}"
                || trimmed_tail.starts_with(b"}\n")
                || trimmed_tail.starts_with(b"}\r")
            {
                out.push(b'\n');
            }
        }
        out.extend_from_slice(tail);
    } else {
        out.extend_from_slice(&doc.raw[..doc.root_close_idx]);
        if !new_mcp.is_empty() {
            out.extend_from_slice(b"\n  \"mcp\": ");
            out.extend_from_slice(rendered_mcp.as_bytes());
            out.push(b'\n');
        }
        out.extend_from_slice(&doc.raw[doc.root_close_idx..]);
    }

    // Sanity check result parses strictly as JSONC.
    let _ = parse_jsonc_mcp_map(&out)?;
    Ok(out)
}

fn skip_leading_ws(bytes: &[u8]) -> &[u8] {
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    &bytes[i..]
}

fn scan_json_string_end(src: &[u8], start: usize) -> Result<usize, String> {
    if start >= src.len() || src[start] != b'"' {
        return Err(format!("expected '\"' at byte {start}"));
    }
    let mut i = start + 1;
    while i < src.len() {
        let c = src[i];
        i += 1;
        if c == b'\\' {
            if i >= src.len() {
                return Err("unterminated escape in JSON string".to_string());
            }
            i += 1;
            continue;
        }
        if c == b'"' {
            return Ok(i);
        }
        if c == b'\n' || c == b'\r' {
            return Err("unescaped newline in JSON string".to_string());
        }
    }
    Err("unterminated JSON string".to_string())
}

fn strip_comments_strict(src: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        if src[i] == b'"' {
            let end = scan_json_string_end(src, i)?;
            out.extend_from_slice(&src[i..end]);
            i = end;
            continue;
        }
        if src[i] == b'/' && i + 1 < src.len() {
            if src[i + 1] == b'/' {
                i += 2;
                while i < src.len() && src[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if src[i + 1] == b'*' {
                i += 2;
                let mut closed = false;
                while i + 1 < src.len() {
                    if src[i] == b'*' && src[i + 1] == b'/' {
                        i += 2;
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    return Err("unterminated block comment".to_string());
                }
                out.push(b' ');
                continue;
            }
        }
        out.push(src[i]);
        i += 1;
    }
    Ok(out)
}

fn strip_comments_best_effort(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        if src[i] == b'"' {
            match scan_json_string_end(src, i) {
                Ok(end) => {
                    out.extend_from_slice(&src[i..end]);
                    i = end;
                    continue;
                }
                Err(_) => {
                    out.extend_from_slice(&src[i..]);
                    break;
                }
            }
        }
        if src[i] == b'/' && i + 1 < src.len() {
            if src[i + 1] == b'/' {
                i += 2;
                while i < src.len() && src[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if src[i + 1] == b'*' {
                i += 2;
                while i + 1 < src.len() && !(src[i] == b'*' && src[i + 1] == b'/') {
                    i += 1;
                }
                i = if i + 1 < src.len() { i + 2 } else { src.len() };
                out.push(b' ');
                continue;
            }
        }
        out.push(src[i]);
        i += 1;
    }
    out
}

fn strip_trailing_commas(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        if src[i] == b'"' {
            match scan_json_string_end(src, i) {
                Ok(end) => {
                    out.extend_from_slice(&src[i..end]);
                    i = end;
                    continue;
                }
                Err(_) => {
                    out.extend_from_slice(&src[i..]);
                    break;
                }
            }
        }
        if src[i] == b',' {
            let mut j = i + 1;
            while j < src.len() && matches!(src[j], b' ' | b'\t' | b'\r' | b'\n') {
                j += 1;
            }
            if j < src.len() && matches!(src[j], b'}' | b']') {
                i += 1;
                continue;
            }
        }
        out.push(src[i]);
        i += 1;
    }
    out
}

fn skip_ws_and_comments(src: &[u8], mut i: usize) -> Result<usize, String> {
    while i < src.len() {
        match src[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'/' if i + 1 < src.len() && src[i + 1] == b'/' => {
                i += 2;
                while i < src.len() && src[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < src.len() && src[i + 1] == b'*' => {
                i += 2;
                let mut closed = false;
                while i + 1 < src.len() {
                    if src[i] == b'*' && src[i + 1] == b'/' {
                        i += 2;
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    return Err("unterminated block comment".to_string());
                }
            }
            _ => break,
        }
    }
    Ok(i)
}

fn scan_composite_end(src: &[u8], start: usize) -> Result<usize, String> {
    if start >= src.len() || !matches!(src[start], b'{' | b'[') {
        return Err(format!("expected '{{' or '[' at byte {start}"));
    }
    let mut depth = 0usize;
    let mut i = start;
    while i < src.len() {
        match src[i] {
            b'"' => i = scan_json_string_end(src, i)?,
            b'/' if i + 1 < src.len() && matches!(src[i + 1], b'/' | b'*') => {
                i = skip_ws_and_comments(src, i)?;
            }
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
                if depth == 0 {
                    return Ok(i);
                }
            }
            _ => i += 1,
        }
    }
    Err("unterminated composite JSON value".to_string())
}

fn scan_value_end(src: &[u8], start: usize) -> Result<usize, String> {
    if start >= src.len() {
        return Err("unexpected end of JSONC".to_string());
    }
    match src[start] {
        b'"' => scan_json_string_end(src, start),
        b'{' | b'[' => scan_composite_end(src, start),
        _ => {
            let mut i = start;
            while i < src.len() {
                if matches!(src[i], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                    return Ok(i);
                }
                if src[i] == b'/' && i + 1 < src.len() && matches!(src[i + 1], b'/' | b'*') {
                    return Ok(i);
                }
                i += 1;
            }
            Ok(i)
        }
    }
}

fn parse_jsonc_document(orig: &[u8]) -> Result<JsoncDocument, String> {
    // Strip UTF-8 BOM from raw copy so indices match cleanly.
    let raw = orig
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(orig)
        .to_vec();
    // Ensure input is syntactically valid JSONC first.
    let _ = parse_jsonc_mcp_map(&raw)?;

    let mut i = skip_ws_and_comments(&raw, 0)?;
    if i >= raw.len() || raw[i] != b'{' {
        return Err("JSONC root must be an object".to_string());
    }
    i += 1;

    let mut mcp_span = None;
    let mut last_prop_end = i;
    let mut has_props = false;
    let mut has_trailing_comma = false;

    loop {
        i = skip_ws_and_comments(&raw, i)?;
        if i >= raw.len() {
            return Err("unterminated root JSONC object".to_string());
        }
        if raw[i] == b'}' {
            return Ok(JsoncDocument {
                raw,
                mcp_span,
                last_prop_end,
                has_props,
                has_trailing_comma,
                root_close_idx: i,
            });
        }
        let key_start = i;
        let key_end = scan_json_string_end(&raw, key_start)?;
        let key: String = serde_json::from_slice(&raw[key_start..key_end])
            .map_err(|err| format!("invalid JSONC key: {err}"))?;
        i = skip_ws_and_comments(&raw, key_end)?;
        if i >= raw.len() || raw[i] != b':' {
            return Err("expected ':' after key in JSONC".to_string());
        }
        let val_start = skip_ws_and_comments(&raw, i + 1)?;
        let val_end = scan_value_end(&raw, val_start)?;
        if key == "mcp" {
            mcp_span = Some(JsonSpan { val_start, val_end });
        }
        has_props = true;
        last_prop_end = val_end;
        has_trailing_comma = false;

        i = skip_ws_and_comments(&raw, val_end)?;
        if i < raw.len() && raw[i] == b',' {
            has_trailing_comma = true;
            i += 1;
        } else if i < raw.len() && raw[i] == b'}' {
            continue;
        } else {
            return Err("expected ',' or '}' in JSONC object".to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_comments_and_sibling_keys_when_patching_mcp() {
        let orig = br#"{
  // User top comment
  "model": "deepseek/chat", /* inline */
  "mcp": {
    "old": { "type": "local", "command": ["echo"], "enabled": true }
  },
}"#;
        let mut next = Map::new();
        next.insert(
            "docs".to_string(),
            serde_json::json!({
                "type": "remote",
                "url": "https://docs.example.com/mcp",
                "enabled": true
            }),
        );
        let patched = patch_opencode_jsonc_mcp(orig, &next).unwrap();
        let text = String::from_utf8(patched.clone()).unwrap();
        assert!(text.contains("// User top comment"));
        assert!(text.contains("/* inline */"));
        assert!(text.contains("\"model\": \"deepseek/chat\""));
        assert!(!text.contains("\"old\""));
        let parsed = parse_jsonc_mcp_map(&patched).unwrap();
        assert!(parsed.contains_key("docs"));
    }

    #[test]
    fn inserts_mcp_into_config_without_existing_key() {
        let orig = br#"{
  // Theme
  "theme": "dark"
}"#;
        let mut next = Map::new();
        next.insert(
            "fs".to_string(),
            serde_json::json!({"type": "local", "command": ["fs-mcp"], "enabled": true}),
        );
        let patched = patch_opencode_jsonc_mcp(orig, &next).unwrap();
        let text = String::from_utf8(patched.clone()).unwrap();
        assert!(text.contains("// Theme"));
        assert!(text.contains("\"theme\": \"dark\""));
        let parsed = parse_jsonc_mcp_map(&patched).unwrap();
        assert!(parsed.contains_key("fs"));
    }
}
