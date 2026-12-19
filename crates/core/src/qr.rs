use qrcode::{Color, EcLevel, QrCode};

/// Square boolean QR matrix ready to render directly in GPUI or other UIs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    /// Encodes UTF-8 `data` into a QR matrix with medium (`M`) error correction.
    pub fn encode(data: &str) -> Result<Self, String> {
        if data.is_empty() {
            return Err("QR data must not be empty".to_string());
        }
        let code = QrCode::with_error_correction_level(data.as_bytes(), EcLevel::M)
            .map_err(|err| format!("failed to encode QR code: {err}"))?;
        let size = code.width();
        let modules = code
            .into_colors()
            .into_iter()
            .map(|color| matches!(color, Color::Dark))
            .collect();
        Ok(Self { size, modules })
    }

    /// Returns `true` when `(row, col)` is a dark module within bounds.
    pub fn is_dark(&self, row: usize, col: usize) -> bool {
        if row >= self.size || col >= self.size {
            return false;
        }
        row.checked_mul(self.size)
            .and_then(|offset| offset.checked_add(col))
            .and_then(|idx| self.modules.get(idx))
            .copied()
            .unwrap_or(false)
    }
}

/// Builds a phone-ready access URL, optionally embedding a percent-encoded `?token=`
/// before any `#fragment` for one-tap QR sign-in.
pub fn build_phone_access_url(base_url: &str, token: Option<&str>, include_token: bool) -> String {
    let trimmed_base = base_url.trim();
    if !include_token {
        return trimmed_base.to_string();
    }
    let Some(clean_token) = token.map(str::trim).filter(|t| !t.is_empty()) else {
        return trimmed_base.to_string();
    };
    let encoded = percent_encode_unreserved(clean_token);
    let (before_hash, hash_part) = match trimmed_base.split_once('#') {
        Some((prefix, frag)) => (prefix, Some(frag)),
        None => (trimmed_base, None),
    };
    let sep = if before_hash.contains('?') { '&' } else { '?' };
    match hash_part {
        Some(frag) => format!("{before_hash}{sep}token={encoded}#{frag}"),
        None => format!("{before_hash}{sep}token={encoded}"),
    }
}

fn percent_encode_unreserved(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_finder_corners_dark(matrix: &QrMatrix) {
        let last = matrix.size - 1;
        // Top-left, top-right, bottom-left 7x7 finder outer corners are always dark.
        assert!(matrix.is_dark(0, 0));
        assert!(matrix.is_dark(0, 6));
        assert!(matrix.is_dark(6, 0));
        assert!(matrix.is_dark(6, 6));

        assert!(matrix.is_dark(0, last));
        assert!(matrix.is_dark(0, last - 6));
        assert!(matrix.is_dark(6, last));
        assert!(matrix.is_dark(6, last - 6));

        assert!(matrix.is_dark(last, 0));
        assert!(matrix.is_dark(last - 6, 0));
        assert!(matrix.is_dark(last, 6));
        assert!(matrix.is_dark(last - 6, 6));

        // Center 3x3 of top-left finder is dark; ring around it is light.
        assert!(matrix.is_dark(3, 3));
        assert!(!matrix.is_dark(1, 1));
    }

    #[test]
    fn encode_rejects_empty_input() {
        assert!(QrMatrix::encode("").is_err());
    }

    #[test]
    fn encode_builds_valid_square_matrix_with_dark_finder_corners() {
        let matrix = QrMatrix::encode("https://demo.ngrok-free.app?token=AB23CD45").unwrap();
        assert!(matrix.size >= 21);
        assert_eq!(matrix.modules.len(), matrix.size * matrix.size);
        assert_finder_corners_dark(&matrix);
        assert!(!matrix.is_dark(matrix.size, 0));
        assert!(!matrix.is_dark(0, matrix.size));
    }

    #[test]
    fn build_phone_access_url_handles_token_encoding_query_and_fragment() {
        assert_eq!(
            build_phone_access_url("https://demo.ngrok-free.app", Some("a+b&c=d#1 %"), true),
            "https://demo.ngrok-free.app?token=a%2Bb%26c%3Dd%231%20%25"
        );
        assert_eq!(
            build_phone_access_url("https://demo.ngrok-free.app?foo=1", Some("AB-23_c.~"), true),
            "https://demo.ngrok-free.app?foo=1&token=AB-23_c.~"
        );
        assert_eq!(
            build_phone_access_url(
                "https://demo.ngrok-free.app/#/session/1",
                Some("PIN1"),
                true
            ),
            "https://demo.ngrok-free.app/?token=PIN1#/session/1"
        );
        assert_eq!(
            build_phone_access_url("https://demo.ngrok-free.app?x=1#s1", Some("PIN1"), true),
            "https://demo.ngrok-free.app?x=1&token=PIN1#s1"
        );
        assert_eq!(
            build_phone_access_url("  http://192.168.1.5:7420  ", Some("PIN1"), false),
            "http://192.168.1.5:7420"
        );
        assert_eq!(
            build_phone_access_url("http://192.168.1.5:7420", Some("   "), true),
            "http://192.168.1.5:7420"
        );
        assert_eq!(
            build_phone_access_url("http://192.168.1.5:7420", None, true),
            "http://192.168.1.5:7420"
        );
    }
}
