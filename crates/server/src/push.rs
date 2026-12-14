use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use agent_desk_core::settings_store::SettingsStore;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use p256::ecdh::EphemeralSecret;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint as _;
use rand::RngCore as _;
use rand::rngs::OsRng;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use url::{Host, Url};

pub const DEFAULT_VAPID_SUBJECT: &str = "mailto:noreply@agent-desk.app";
pub const PRESENCE_TTL: Duration = Duration::from_secs(8);
pub const MAX_VISIBLE_ENTRIES: usize = 64;
pub const VAPID_BUCKET: &str = "vapid";
pub const VAPID_DEFAULT_ID: &str = "default";
pub const PUSH_SUB_BUCKET: &str = "push_sub";
pub const PUSH_RECORD_SIZE: u32 = 4096;

const MAX_TITLE_CHARS: usize = 100;
const MAX_BODY_CHARS: usize = 240;
const DEFAULT_PUSH_URL: &str = "/#/";
const DEFAULT_PUSH_TAG: &str = "agent-desk";
const VAPID_EXPIRY_SECS: u64 = 43_200;
const PUSH_HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const GCM_TAG_LEN: usize = 16;
const RECORD_DELIMITER_LEN: usize = 1;

/// VAPID P-256 keypair persisted as base64url no-pad strings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VapidKeyPair {
    pub public_key: String,
    pub private_key: String,
}

/// Browser `PushSubscription.keys` material (`p256dh` + `auth`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushSubscriptionKeys {
    pub p256dh: String,
    pub auth: String,
}

/// Persisted browser Web Push subscription record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushSubscription {
    pub endpoint: String,
    pub keys: PushSubscriptionKeys,
    #[serde(default)]
    pub user_agent: String,
    #[serde(default)]
    pub created_at: String,
}

/// JSON payload encrypted and delivered to the PWA Service Worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushPayload {
    pub title: String,
    pub body: String,
    pub tag: String,
    pub url: String,
    pub kind: String,
    #[serde(default)]
    pub session_id: String,
}

impl PushPayload {
    /// Returns a copy with UTF-8 char-safe truncation and non-empty `tag`/`url` defaults.
    pub fn normalized(&self) -> Self {
        let trimmed_tag = self.tag.trim();
        let trimmed_url = self.url.trim();
        Self {
            title: truncate_chars(&self.title, MAX_TITLE_CHARS),
            body: truncate_chars(&self.body, MAX_BODY_CHARS),
            tag: if trimmed_tag.is_empty() {
                DEFAULT_PUSH_TAG.to_string()
            } else {
                trimmed_tag.to_string()
            },
            url: if trimmed_url.is_empty() {
                DEFAULT_PUSH_URL.to_string()
            } else {
                trimmed_url.to_string()
            },
            kind: self.kind.clone(),
            session_id: self.session_id.clone(),
        }
    }
}

/// Aggregate result returned by [`PushService::send_all`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushSendReport {
    pub sent: usize,
    pub last_error: Option<String>,
}

/// Decodes standard base64 (`+`/`/`) or base64url (`-`/`_`), with or without `=` padding.
pub fn decode_flexible_base64(input: &str) -> Result<Vec<u8>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty base64 string".to_string());
    }
    let normalized: String = trimmed
        .trim_end_matches('=')
        .chars()
        .map(|ch| match ch {
            '+' => '-',
            '/' => '_',
            other => other,
        })
        .collect();
    URL_SAFE_NO_PAD
        .decode(normalized.as_bytes())
        .map_err(|err| format!("invalid base64 input: {err}"))
}

/// Generates a fresh P-256 VAPID keypair encoded as base64url no-pad strings.
pub fn generate_vapid_keypair() -> VapidKeyPair {
    let secret = p256::SecretKey::random(&mut OsRng);
    let public_point = secret.public_key().to_encoded_point(false);
    VapidKeyPair {
        public_key: URL_SAFE_NO_PAD.encode(public_point.as_bytes()),
        private_key: URL_SAFE_NO_PAD.encode(secret.to_bytes()),
    }
}

/// Validates a browser Web Push subscription against SSRF rules and P-256 / auth key constraints.
pub fn validate_subscription(sub: &PushSubscription, allow_loopback: bool) -> Result<(), String> {
    let url = Url::parse(sub.endpoint.trim())
        .map_err(|err| format!("invalid push endpoint URL: {err}"))?;
    let host = url
        .host()
        .ok_or_else(|| "push endpoint URL must include a host".to_string())?;

    let is_explicit_loopback = match &host {
        Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
        Host::Ipv4(ip) => *ip == Ipv4Addr::LOCALHOST,
        Host::Ipv6(ip) => *ip == Ipv6Addr::LOCALHOST,
    };

    if allow_loopback && is_explicit_loopback {
        if url.scheme() != "https" && url.scheme() != "http" {
            return Err("loopback push endpoint must use http or https".to_string());
        }
    } else {
        if url.scheme() != "https" {
            return Err("push endpoint must use https".to_string());
        }
        validate_public_host(&host)?;
    }

    let p256dh_bytes = decode_flexible_base64(&sub.keys.p256dh)
        .map_err(|err| format!("invalid p256dh key: {err}"))?;
    if p256dh_bytes.len() != 65 || p256dh_bytes[0] != 0x04 {
        return Err("p256dh must be a 65-byte uncompressed P-256 public key".to_string());
    }
    p256::PublicKey::from_sec1_bytes(&p256dh_bytes)
        .map_err(|_| "p256dh is not a valid point on the P-256 curve".to_string())?;

    let auth_bytes = decode_flexible_base64(&sub.keys.auth)
        .map_err(|err| format!("invalid auth secret: {err}"))?;
    if auth_bytes.len() < 16 {
        return Err("auth secret must be at least 16 bytes".to_string());
    }

    Ok(())
}

/// Builds a VAPID `Authorization` header (`vapid t=<es256-jwt>, k=<pub>`) for `endpoint`.
pub fn build_vapid_auth_header(
    endpoint: &str,
    keys: &VapidKeyPair,
    subject: &str,
    now_epoch_secs: u64,
) -> Result<String, String> {
    let url =
        Url::parse(endpoint.trim()).map_err(|err| format!("invalid push endpoint URL: {err}"))?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return Err("push endpoint must use http or https".to_string());
    }
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "push endpoint URL must include a host".to_string())?;
    let aud = match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    };

    let normalized_subject = if subject.trim().is_empty() {
        DEFAULT_VAPID_SUBJECT
    } else {
        subject.trim()
    };

    let pub_bytes = decode_flexible_base64(&keys.public_key)
        .map_err(|err| format!("invalid VAPID public key: {err}"))?;
    if pub_bytes.len() != 65 || pub_bytes[0] != 0x04 {
        return Err("VAPID public key must be a 65-byte uncompressed P-256 point".to_string());
    }
    p256::PublicKey::from_sec1_bytes(&pub_bytes)
        .map_err(|_| "VAPID public key is not on P-256 curve".to_string())?;

    let priv_bytes = decode_flexible_base64(&keys.private_key)
        .map_err(|err| format!("invalid VAPID private key: {err}"))?;
    if priv_bytes.len() != 32 {
        return Err("VAPID private key must be 32 bytes".to_string());
    }
    let signing_key = SigningKey::from_slice(&priv_bytes)
        .map_err(|err| format!("invalid VAPID signing key: {err}"))?;

    let header_b64 = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = serde_json::json!({
        "aud": aud,
        "exp": now_epoch_secs.saturating_add(VAPID_EXPIRY_SECS),
        "sub": normalized_subject,
    });
    let claims_bytes = serde_json::to_vec(&claims)
        .map_err(|err| format!("failed to serialize VAPID JWT claims: {err}"))?;
    let claims_b64 = URL_SAFE_NO_PAD.encode(claims_bytes);

    let signing_input = format!("{header_b64}.{claims_b64}");
    let signature: Signature = signing_key.sign(signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());
    let pub_b64 = URL_SAFE_NO_PAD.encode(&pub_bytes);

    Ok(format!("vapid t={signing_input}.{sig_b64}, k={pub_b64}"))
}

/// Encrypts `plaintext` using RFC 8291 + RFC 8188 `aes128gcm` Web Push encoding.
pub fn encrypt_web_push_payload(
    ua_p256dh: &[u8],
    ua_auth: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, String> {
    if ua_p256dh.len() != 65 || ua_p256dh[0] != 0x04 {
        return Err("ua_p256dh must be a 65-byte uncompressed P-256 public key".to_string());
    }
    if ua_auth.len() < 16 {
        return Err("ua_auth must be at least 16 bytes".to_string());
    }
    let max_single_record_plaintext = (PUSH_RECORD_SIZE as usize)
        .saturating_sub(GCM_TAG_LEN)
        .saturating_sub(RECORD_DELIMITER_LEN);
    if plaintext.len() > max_single_record_plaintext {
        return Err(format!(
            "push plaintext exceeds single-record limit ({} > {max_single_record_plaintext} bytes)",
            plaintext.len()
        ));
    }

    let ua_pub = p256::PublicKey::from_sec1_bytes(ua_p256dh)
        .map_err(|_| "ua_p256dh is not a valid P-256 public key".to_string())?;

    let as_secret = EphemeralSecret::random(&mut OsRng);
    let as_pub_point = as_secret.public_key().to_encoded_point(false);
    let as_pub_bytes = as_pub_point.as_bytes();
    if as_pub_bytes.len() != 65 {
        return Err("unexpected ephemeral P-256 public key length".to_string());
    }

    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);

    let shared = as_secret.diffie_hellman(&ua_pub);

    let mut key_info = Vec::with_capacity(14 + ua_p256dh.len() + as_pub_bytes.len());
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(ua_p256dh);
    key_info.extend_from_slice(as_pub_bytes);

    let hkdf_key = Hkdf::<Sha256>::new(Some(ua_auth), shared.raw_secret_bytes().as_slice());
    let mut ikm = [0u8; 32];
    hkdf_key
        .expand(&key_info, &mut ikm)
        .map_err(|_| "failed to derive RFC 8291 IKM".to_string())?;

    let hkdf_cek = Hkdf::<Sha256>::new(Some(&salt), &ikm);
    let mut cek = [0u8; 16];
    hkdf_cek
        .expand(b"Content-Encoding: aes128gcm\0", &mut cek)
        .map_err(|_| "failed to derive RFC 8188 CEK".to_string())?;
    let mut nonce = [0u8; 12];
    hkdf_cek
        .expand(b"Content-Encoding: nonce\0", &mut nonce)
        .map_err(|_| "failed to derive RFC 8188 nonce".to_string())?;

    let mut record = Vec::with_capacity(plaintext.len().saturating_add(1));
    record.extend_from_slice(plaintext);
    record.push(0x02);

    let cipher = Aes128Gcm::new_from_slice(&cek)
        .map_err(|_| "failed to initialize AES-128-GCM cipher".to_string())?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), record.as_slice())
        .map_err(|_| "failed to encrypt Web Push payload".to_string())?;

    let header_len = 16 + 4 + 1 + as_pub_bytes.len();
    let mut out = Vec::with_capacity(header_len.saturating_add(ciphertext.len()));
    out.extend_from_slice(&salt);
    out.extend_from_slice(&PUSH_RECORD_SIZE.to_be_bytes());
    out.push(as_pub_bytes.len() as u8);
    out.extend_from_slice(as_pub_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Returns the deterministic lowercase hex SHA-256 key used to store a subscription by endpoint.
pub fn subscription_id_for_endpoint(endpoint: &str) -> String {
    let digest = Sha256::digest(endpoint.trim().as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Persistent VAPID Web Push delivery service backed by [`SettingsStore`].
#[derive(Debug)]
pub struct PushService {
    store: Arc<SettingsStore>,
    keys: VapidKeyPair,
    subject: String,
    allow_loopback: bool,
    client: reqwest::Client,
    visible_until: Mutex<HashMap<String, Instant>>,
    presence_ttl: Duration,
}

impl PushService {
    /// Loads (or generates and persists) VAPID keys in `store` and prepares an SSRF-safe HTTP client.
    pub fn new(
        store: Arc<SettingsStore>,
        subject: String,
        allow_loopback: bool,
    ) -> Result<Self, String> {
        let keys = load_or_create_vapid_keys(&store)?;
        let normalized_subject = if subject.trim().is_empty() {
            DEFAULT_VAPID_SUBJECT.to_string()
        } else {
            subject.trim().to_string()
        };

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(PUSH_HTTP_TIMEOUT)
            .build()
            .map_err(|err| format!("failed to build push HTTP client: {err}"))?;

        Ok(Self {
            store,
            keys,
            subject: normalized_subject,
            allow_loopback,
            client,
            visible_until: Mutex::new(HashMap::new()),
            presence_ttl: PRESENCE_TTL,
        })
    }

    /// Returns the base64url-encoded VAPID application server public key.
    pub fn public_key(&self) -> &str {
        &self.keys.public_key
    }

    /// Validates and persists a browser push subscription.
    pub fn subscribe(&self, mut sub: PushSubscription) -> Result<(), String> {
        sub.endpoint = sub.endpoint.trim().to_string();
        validate_subscription(&sub, self.allow_loopback)?;

        let id = subscription_id_for_endpoint(&sub.endpoint);
        let raw = serde_json::to_string(&sub)
            .map_err(|err| format!("failed to serialize push subscription: {err}"))?;
        self.store
            .set_kv(PUSH_SUB_BUCKET, &id, &raw)
            .map_err(|err| format!("failed to persist push subscription: {err}"))
    }

    /// Deletes a persisted push subscription by endpoint.
    pub fn unsubscribe(&self, endpoint: &str) -> Result<(), String> {
        let trimmed = endpoint.trim();
        if trimmed.is_empty() {
            return Err("push endpoint must not be empty".to_string());
        }
        let id = subscription_id_for_endpoint(trimmed);
        self.store
            .delete_kv(PUSH_SUB_BUCKET, &id)
            .map_err(|err| format!("failed to remove push subscription: {err}"))
    }

    /// Updates the in-memory foreground visibility window for `endpoint`.
    pub fn set_client_visibility(&self, endpoint: &str, visible: bool) {
        let clean = endpoint.trim();
        if clean.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut map = self.lock_visible();
        prune_expired_visibility(&mut map, now);
        if visible {
            if let Some(until) = now.checked_add(self.presence_ttl) {
                map.insert(clean.to_string(), until);
            }
        } else {
            map.remove(clean);
        }
    }

    /// Returns `true` when `endpoint` reported foreground visibility within [`PRESENCE_TTL`].
    pub fn is_client_visible(&self, endpoint: &str) -> bool {
        let clean = endpoint.trim();
        if clean.is_empty() {
            return false;
        }
        let now = Instant::now();
        let mut map = self.lock_visible();
        prune_expired_visibility(&mut map, now);
        map.get(clean).is_some_and(|until| now < *until)
    }

    /// Encrypts and delivers `payload` to all persisted subscriptions, skipping visible endpoints
    /// unless `ignore_visibility` is `true`, and pruning stale `404`/`410` subscriptions.
    pub async fn send_all(&self, payload: PushPayload, ignore_visibility: bool) -> PushSendReport {
        let normalized = payload.normalized();
        let json_bytes = match serde_json::to_vec(&normalized) {
            Ok(bytes) => bytes,
            Err(err) => {
                return PushSendReport {
                    sent: 0,
                    last_error: Some(format!("failed to serialize push payload: {err}")),
                };
            }
        };

        let store_for_list = self.store.clone();
        let rows =
            match tokio::task::spawn_blocking(move || store_for_list.list_bucket(PUSH_SUB_BUCKET))
                .await
            {
                Ok(Ok(rows)) => rows,
                Ok(Err(err)) => {
                    return PushSendReport {
                        sent: 0,
                        last_error: Some(format!("failed to list push subscriptions: {err}")),
                    };
                }
                Err(err) => {
                    return PushSendReport {
                        sent: 0,
                        last_error: Some(format!("push subscription list task failed: {err}")),
                    };
                }
            };

        let mut sent = 0usize;
        let mut last_error: Option<String> = None;

        for (sub_id, raw) in rows {
            let sub = match serde_json::from_str::<PushSubscription>(&raw) {
                Ok(sub) => sub,
                Err(err) => {
                    last_error = Some(format!("corrupt push subscription {sub_id}: {err}"));
                    continue;
                }
            };

            if !ignore_visibility && self.is_client_visible(&sub.endpoint) {
                continue;
            }

            if let Err(err) = validate_subscription(&sub, self.allow_loopback) {
                last_error = Some(format!("invalid persisted subscription: {err}"));
                continue;
            }

            let p256dh_bytes = match decode_flexible_base64(&sub.keys.p256dh) {
                Ok(bytes) => bytes,
                Err(err) => {
                    last_error = Some(err);
                    continue;
                }
            };
            let auth_bytes = match decode_flexible_base64(&sub.keys.auth) {
                Ok(bytes) => bytes,
                Err(err) => {
                    last_error = Some(err);
                    continue;
                }
            };
            let encrypted = match encrypt_web_push_payload(&p256dh_bytes, &auth_bytes, &json_bytes)
            {
                Ok(bytes) => bytes,
                Err(err) => {
                    last_error = Some(err);
                    continue;
                }
            };

            let now_epoch_secs = current_epoch_secs();
            let auth_header = match build_vapid_auth_header(
                &sub.endpoint,
                &self.keys,
                &self.subject,
                now_epoch_secs,
            ) {
                Ok(header) => header,
                Err(err) => {
                    last_error = Some(err);
                    continue;
                }
            };

            let response = match self
                .client
                .post(&sub.endpoint)
                .header("TTL", "86400")
                .header("Urgency", "high")
                .header("Content-Encoding", "aes128gcm")
                .header("Content-Type", "application/octet-stream")
                .header("Authorization", auth_header)
                .body(encrypted)
                .send()
                .await
            {
                Ok(resp) => resp,
                Err(err) => {
                    last_error = Some(format!("push request failed: {err}"));
                    continue;
                }
            };

            let status = response.status();
            if status.is_success() {
                sent = sent.saturating_add(1);
            } else if status == StatusCode::NOT_FOUND || status == StatusCode::GONE {
                let store_for_delete = self.store.clone();
                let id_to_delete = sub_id.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    store_for_delete.delete_kv(PUSH_SUB_BUCKET, &id_to_delete)
                })
                .await;
                last_error = Some(format!("subscription expired ({})", status.as_u16()));
            } else {
                last_error = Some(format!("push gateway status {}", status.as_u16()));
            }
        }

        PushSendReport { sent, last_error }
    }

    fn lock_visible(&self) -> MutexGuard<'_, HashMap<String, Instant>> {
        self.visible_until
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[cfg(test)]
    fn set_presence_ttl_for_test(&mut self, ttl: Duration) {
        self.presence_ttl = ttl;
    }

    #[cfg(test)]
    fn visible_entry_count_for_test(&self) -> usize {
        self.lock_visible().len()
    }
}

fn load_or_create_vapid_keys(store: &SettingsStore) -> Result<VapidKeyPair, String> {
    if let Some(raw) = store
        .get_kv(VAPID_BUCKET, VAPID_DEFAULT_ID)
        .map_err(|err| format!("failed to load VAPID keys: {err}"))?
        && let Ok(parsed) = serde_json::from_str::<VapidKeyPair>(&raw)
        && is_valid_vapid_keypair(&parsed)
    {
        return Ok(parsed);
    }

    let generated = generate_vapid_keypair();
    let raw = serde_json::to_string(&generated)
        .map_err(|err| format!("failed to serialize VAPID keys: {err}"))?;
    store
        .set_kv(VAPID_BUCKET, VAPID_DEFAULT_ID, &raw)
        .map_err(|err| format!("failed to persist VAPID keys: {err}"))?;
    Ok(generated)
}

fn is_valid_vapid_keypair(keys: &VapidKeyPair) -> bool {
    let Ok(pub_bytes) = decode_flexible_base64(&keys.public_key) else {
        return false;
    };
    let Ok(priv_bytes) = decode_flexible_base64(&keys.private_key) else {
        return false;
    };
    pub_bytes.len() == 65
        && pub_bytes[0] == 0x04
        && p256::PublicKey::from_sec1_bytes(&pub_bytes).is_ok()
        && priv_bytes.len() == 32
        && SigningKey::from_slice(&priv_bytes).is_ok()
}

fn validate_public_host(host: &Host<&str>) -> Result<(), String> {
    match host {
        Host::Domain(domain) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower.is_empty()
                || lower == "localhost"
                || lower.ends_with(".localhost")
                || lower == "local"
                || lower.ends_with(".local")
            {
                return Err("push endpoint host is not publicly routable".to_string());
            }
            if let Ok(ip) = lower.parse::<IpAddr>() {
                validate_public_ip(ip)?;
            }
            Ok(())
        }
        Host::Ipv4(ip) => validate_public_ip(IpAddr::V4(*ip)),
        Host::Ipv6(ip) => validate_public_ip(IpAddr::V6(*ip)),
    }
}

fn validate_public_ip(ip: IpAddr) -> Result<(), String> {
    let blocked = match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    };
    if blocked {
        return Err("push endpoint cannot target private or special-use IP literals".to_string());
    }
    Ok(())
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    ip.is_unspecified()
        || octets[0] == 0
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || is_cgnat
        || ip.is_multicast()
        || ip.is_broadcast()
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    let is_ula = (segments[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segments[0] & 0xffc0) == 0xfe80;
    ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || is_ula
        || is_link_local
        || ip.to_ipv4_mapped().is_some()
        || ip.to_ipv4().is_some()
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    if max_chars <= 3 {
        return input.chars().take(max_chars).collect();
    }
    let mut out: String = input.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn prune_expired_visibility(map: &mut HashMap<String, Instant>, now: Instant) {
    if map.len() <= MAX_VISIBLE_ENTRIES {
        return;
    }
    map.retain(|_, until| now < *until);
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use base64::engine::general_purpose::STANDARD;
    use p256::ecdsa::VerifyingKey;
    use p256::ecdsa::signature::Verifier as _;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDb {
        dir: PathBuf,
    }

    impl TempDb {
        fn new(label: &str) -> (Self, Arc<SettingsStore>) {
            let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-push-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let store = SettingsStore::open(dir.join("state.db")).expect("open test settings db");
            (Self { dir }, Arc::new(store))
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn make_ua_keys() -> (p256::SecretKey, Vec<u8>, [u8; 16], PushSubscriptionKeys) {
        let ua_secret = p256::SecretKey::random(&mut OsRng);
        let ua_pub_bytes = ua_secret
            .public_key()
            .to_encoded_point(false)
            .as_bytes()
            .to_vec();
        let mut ua_auth = [0u8; 16];
        OsRng.fill_bytes(&mut ua_auth);
        let keys = PushSubscriptionKeys {
            p256dh: URL_SAFE_NO_PAD.encode(&ua_pub_bytes),
            auth: URL_SAFE_NO_PAD.encode(ua_auth),
        };
        (ua_secret, ua_pub_bytes, ua_auth, keys)
    }

    fn ua_decrypt_aes128gcm(
        ua_secret: &p256::SecretKey,
        ua_pub_bytes: &[u8],
        ua_auth: &[u8],
        encrypted: &[u8],
    ) -> Vec<u8> {
        assert!(encrypted.len() > 86, "encrypted payload too short");
        let salt = &encrypted[0..16];
        let rs = u32::from_be_bytes([encrypted[16], encrypted[17], encrypted[18], encrypted[19]]);
        assert_eq!(rs, PUSH_RECORD_SIZE);
        let idlen = encrypted[20] as usize;
        assert_eq!(idlen, 65);
        let as_pub_bytes = &encrypted[21..86];
        let ciphertext = &encrypted[86..];

        let as_pub = p256::PublicKey::from_sec1_bytes(as_pub_bytes).expect("valid as_pub");
        let shared = p256::ecdh::diffie_hellman(ua_secret.to_nonzero_scalar(), as_pub.as_affine());

        let mut key_info = Vec::with_capacity(14 + ua_pub_bytes.len() + as_pub_bytes.len());
        key_info.extend_from_slice(b"WebPush: info\0");
        key_info.extend_from_slice(ua_pub_bytes);
        key_info.extend_from_slice(as_pub_bytes);

        let hkdf_key = Hkdf::<Sha256>::new(Some(ua_auth), shared.raw_secret_bytes().as_slice());
        let mut ikm = [0u8; 32];
        hkdf_key.expand(&key_info, &mut ikm).expect("expand ikm");

        let hkdf_cek = Hkdf::<Sha256>::new(Some(salt), &ikm);
        let mut cek = [0u8; 16];
        hkdf_cek
            .expand(b"Content-Encoding: aes128gcm\0", &mut cek)
            .expect("expand cek");
        let mut nonce = [0u8; 12];
        hkdf_cek
            .expand(b"Content-Encoding: nonce\0", &mut nonce)
            .expect("expand nonce");

        let cipher = Aes128Gcm::new_from_slice(&cek).expect("aes128gcm");
        let mut padded = cipher
            .decrypt(Nonce::from_slice(&nonce), ciphertext)
            .expect("gcm decrypt");
        assert_eq!(padded.pop(), Some(0x02));
        padded
    }

    #[test]
    fn decode_flexible_base64_accepts_standard_url_and_padded_inputs() {
        let raw = vec![0xfb, 0xff, 0xee, 0x10, 0x20, 0x30, 0x40];
        let std_b64 = STANDARD.encode(&raw);
        let url_b64 = URL_SAFE_NO_PAD.encode(&raw);

        assert_eq!(decode_flexible_base64(&std_b64).unwrap(), raw);
        assert_eq!(
            decode_flexible_base64(&format!("  {url_b64}==  ")).unwrap(),
            raw
        );
        assert!(decode_flexible_base64("   ").is_err());
        assert!(decode_flexible_base64("not!valid@base64").is_err());
    }

    #[test]
    fn generate_vapid_keypair_produces_valid_p256_keys() {
        let first = generate_vapid_keypair();
        let second = generate_vapid_keypair();
        assert_ne!(first.public_key, second.public_key);

        let pub_bytes = decode_flexible_base64(&first.public_key).unwrap();
        let priv_bytes = decode_flexible_base64(&first.private_key).unwrap();
        assert_eq!(pub_bytes.len(), 65);
        assert_eq!(pub_bytes[0], 0x04);
        assert_eq!(priv_bytes.len(), 32);

        let secret = p256::SecretKey::from_slice(&priv_bytes).unwrap();
        let derived_pub = secret.public_key().to_encoded_point(false);
        assert_eq!(derived_pub.as_bytes(), pub_bytes.as_slice());
    }

    #[test]
    fn build_vapid_auth_header_produces_verifiable_es256_jwt() {
        let keys = generate_vapid_keypair();
        let now = 1_700_000_000u64;
        let auth = build_vapid_auth_header(
            "https://fcm.googleapis.com/fcm/send/token-123",
            &keys,
            DEFAULT_VAPID_SUBJECT,
            now,
        )
        .unwrap();

        let rest = auth.strip_prefix("vapid t=").expect("vapid prefix");
        let (jwt, pub_k) = rest.split_once(", k=").expect("k param");
        assert_eq!(pub_k, keys.public_key);

        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);

        let header: serde_json::Value =
            serde_json::from_slice(&decode_flexible_base64(parts[0]).unwrap()).unwrap();
        assert_eq!(header["typ"], "JWT");
        assert_eq!(header["alg"], "ES256");

        let claims: serde_json::Value =
            serde_json::from_slice(&decode_flexible_base64(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
        assert_eq!(claims["exp"], now + 43_200);
        assert_eq!(claims["sub"], DEFAULT_VAPID_SUBJECT);

        let sig_bytes = decode_flexible_base64(parts[2]).unwrap();
        assert_eq!(sig_bytes.len(), 64);
        let signature = Signature::from_slice(&sig_bytes).unwrap();
        let pub_bytes = decode_flexible_base64(pub_k).unwrap();
        let verifying_key = VerifyingKey::from_sec1_bytes(&pub_bytes).unwrap();
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        verifying_key
            .verify(signing_input.as_bytes(), &signature)
            .expect("ES256 signature must verify");

        // Non-default port is preserved in aud.
        let local_auth = build_vapid_auth_header(
            "http://127.0.0.1:18443/push/ok",
            &keys,
            "mailto:ops@example.com",
            now,
        )
        .unwrap();
        let local_jwt = local_auth
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap()
            .0;
        let local_claims: serde_json::Value = serde_json::from_slice(
            &decode_flexible_base64(local_jwt.split('.').nth(1).unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(local_claims["aud"], "http://127.0.0.1:18443");
        assert_eq!(local_claims["sub"], "mailto:ops@example.com");
    }

    #[test]
    fn encrypt_web_push_payload_roundtrips_with_ua_decrypt() {
        let (ua_secret, ua_pub_bytes, ua_auth, _) = make_ua_keys();
        let plaintext =
            r#"{"title":"Cần duyệt lệnh","body":"run_command: cargo test 🚀","url":"/#/s/1"}"#
                .as_bytes();

        let encrypted = encrypt_web_push_payload(&ua_pub_bytes, &ua_auth, plaintext).unwrap();
        let decrypted = ua_decrypt_aes128gcm(&ua_secret, &ua_pub_bytes, &ua_auth, &encrypted);
        assert_eq!(decrypted.as_slice(), plaintext);

        // Invalid subscriber key or short auth must fail cleanly.
        assert!(encrypt_web_push_payload(&[0x04; 32], &ua_auth, plaintext).is_err());
        assert!(encrypt_web_push_payload(&ua_pub_bytes, &[1u8; 8], plaintext).is_err());
    }

    #[test]
    fn validate_subscription_enforces_ssrf_and_key_checks() {
        let (_, ua_pub_bytes, ua_auth, keys) = make_ua_keys();
        let sub_with = |endpoint: &str| PushSubscription {
            endpoint: endpoint.to_string(),
            keys: keys.clone(),
            user_agent: String::new(),
            created_at: String::new(),
        };

        // Valid public HTTPS endpoints.
        assert!(
            validate_subscription(&sub_with("https://fcm.googleapis.com/fcm/send/abc"), false)
                .is_ok()
        );
        assert!(
            validate_subscription(&sub_with("https://web.push.apple.com/Q12345"), false).is_ok()
        );

        // Standard base64 keys (+, /, =) are also accepted.
        let std_sub = PushSubscription {
            endpoint: "https://fcm.googleapis.com/fcm/send/std".to_string(),
            keys: PushSubscriptionKeys {
                p256dh: STANDARD.encode(&ua_pub_bytes),
                auth: STANDARD.encode(ua_auth),
            },
            user_agent: String::new(),
            created_at: String::new(),
        };
        assert!(validate_subscription(&std_sub, false).is_ok());

        // Blocked in production (allow_loopback = false).
        let blocked_prod = [
            "http://fcm.googleapis.com/fcm/send/abc",
            "ftp://fcm.googleapis.com/send",
            "not-a-url",
            "https://localhost/push",
            "https://foo.localhost/push",
            "https://my-mac.local/push",
            "https://0.0.0.0/push",
            "https://127.0.0.1/push",
            "https://127.0.0.2/push",
            "https://[::1]/push",
            "https://10.0.0.1/push",
            "https://172.16.0.1/push",
            "https://192.168.1.1/push",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1/push",
            "https://[fc00::1]/push",
            "https://[fe80::1]/push",
            "https://[::ffff:127.0.0.1]/push",
            "https://[::ffff:192.168.1.1]/push",
            "https://224.0.0.1/push",
            "https://255.255.255.255/push",
        ];
        for endpoint in blocked_prod {
            assert!(
                validate_subscription(&sub_with(endpoint), false).is_err(),
                "expected production SSRF check to reject {endpoint}"
            );
        }

        // Loopback allowance permits http/https ONLY for 127.0.0.1 / localhost / ::1 (+ standard public https).
        for allowed in [
            "http://127.0.0.1:9999/push/ok",
            "https://127.0.0.1:9999/push/ok",
            "http://localhost:9999/push/ok",
            "http://[::1]:9999/push/ok",
            "https://fcm.googleapis.com/fcm/send/abc",
        ] {
            assert!(
                validate_subscription(&sub_with(allowed), true).is_ok(),
                "expected allow_loopback=true to accept {allowed}"
            );
        }
        for still_blocked in [
            "http://fcm.googleapis.com/send",
            "https://192.168.1.1/push",
            "https://100.64.0.1/push",
            "https://[::ffff:127.0.0.1]/push",
        ] {
            assert!(
                validate_subscription(&sub_with(still_blocked), true).is_err(),
                "expected allow_loopback=true to still reject {still_blocked}"
            );
        }

        // Invalid p256dh or short auth.
        let mut bad_p256 = sub_with("https://fcm.googleapis.com/send/bad");
        bad_p256.keys.p256dh = URL_SAFE_NO_PAD.encode([0x04u8; 65]);
        assert!(validate_subscription(&bad_p256, false).is_err());

        let mut bad_auth = sub_with("https://fcm.googleapis.com/send/bad");
        bad_auth.keys.auth = URL_SAFE_NO_PAD.encode([1u8; 15]);
        assert!(validate_subscription(&bad_auth, false).is_err());
    }

    #[test]
    fn push_payload_normalized_truncates_utf8_safely_and_applies_defaults() {
        let long_title = "Đ".repeat(130);
        let long_body = "🚀".repeat(260);
        let payload = PushPayload {
            title: long_title,
            body: long_body,
            tag: "   ".to_string(),
            url: "".to_string(),
            kind: "warn".to_string(),
            session_id: "sess-1".to_string(),
        };

        let normalized = payload.normalized();
        assert!(normalized.title.chars().count() <= 100);
        assert!(normalized.body.chars().count() <= 240);
        assert_eq!(normalized.tag, "agent-desk");
        assert_eq!(normalized.url, "/#/");
        assert_eq!(normalized.kind, "warn");
        assert_eq!(normalized.session_id, "sess-1");
    }

    #[test]
    fn push_service_persists_vapid_keys_subscriptions_and_presence() {
        let (_tmp, store) = TempDb::new("persist");
        let service1 =
            PushService::new(store.clone(), DEFAULT_VAPID_SUBJECT.to_string(), false).unwrap();
        let pub1 = service1.public_key().to_string();
        assert_eq!(decode_flexible_base64(&pub1).unwrap().len(), 65);

        // Re-initializing loads the persisted VAPID keypair instead of regenerating.
        let mut service2 =
            PushService::new(store.clone(), DEFAULT_VAPID_SUBJECT.to_string(), false).unwrap();
        assert_eq!(service2.public_key(), pub1);

        let (_, _, _, keys) = make_ua_keys();
        let sub = PushSubscription {
            endpoint: "  https://fcm.googleapis.com/fcm/send/device-1  ".to_string(),
            keys,
            user_agent: "TestBrowser".to_string(),
            created_at: "2026-12-14T00:00:00Z".to_string(),
        };
        service2.subscribe(sub).unwrap();
        let expected_id =
            subscription_id_for_endpoint("https://fcm.googleapis.com/fcm/send/device-1");
        assert!(
            store
                .get_kv(PUSH_SUB_BUCKET, &expected_id)
                .unwrap()
                .is_some()
        );

        // Presence tracking, TTL expiry, and expired-entry pruning above MAX_VISIBLE_ENTRIES.
        let ep = "https://fcm.googleapis.com/fcm/send/device-1";
        assert!(!service2.is_client_visible(ep));
        service2.set_client_visibility(ep, true);
        assert!(service2.is_client_visible(ep));
        service2.set_client_visibility(ep, false);
        assert!(!service2.is_client_visible(ep));

        service2.set_presence_ttl_for_test(Duration::from_millis(15));
        for idx in 0..=(MAX_VISIBLE_ENTRIES + 5) {
            service2.set_client_visibility(&format!("https://fcm.googleapis.com/ep/{idx}"), true);
        }
        std::thread::sleep(Duration::from_millis(25));
        assert!(!service2.is_client_visible("https://fcm.googleapis.com/ep/0"));
        assert_eq!(service2.visible_entry_count_for_test(), 0);

        // Unsubscribe removes persisted subscription.
        service2.unsubscribe(ep).unwrap();
        assert!(
            store
                .get_kv(PUSH_SUB_BUCKET, &expected_id)
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn push_service_send_all_delivers_respects_presence_and_prunes_410() {
        use axum::Router;
        use axum::body::Bytes;
        use axum::http::{HeaderMap, StatusCode as AxumStatusCode};
        use axum::routing::post;

        let captured: Arc<Mutex<Vec<(HeaderMap, Bytes)>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_ok = captured.clone();

        let app = Router::new()
            .route(
                "/push/ok",
                post(move |headers: HeaderMap, body: Bytes| {
                    let captured_ok = captured_ok.clone();
                    async move {
                        captured_ok.lock().unwrap().push((headers, body));
                        AxumStatusCode::CREATED
                    }
                }),
            )
            .route("/push/gone", post(|| async { AxumStatusCode::GONE }));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (_tmp, store) = TempDb::new("send-all");
        let service =
            PushService::new(store.clone(), DEFAULT_VAPID_SUBJECT.to_string(), true).unwrap();

        let (ua_secret, ua_pub_bytes, ua_auth, ua_keys) = make_ua_keys();
        let ok_ep = format!("http://{addr}/push/ok");
        let gone_ep = format!("http://{addr}/push/gone");

        service
            .subscribe(PushSubscription {
                endpoint: ok_ep.clone(),
                keys: ua_keys.clone(),
                user_agent: "ok-client".to_string(),
                created_at: String::new(),
            })
            .unwrap();
        service
            .subscribe(PushSubscription {
                endpoint: gone_ep.clone(),
                keys: ua_keys,
                user_agent: "gone-client".to_string(),
                created_at: String::new(),
            })
            .unwrap();

        let payload = PushPayload {
            title: "Permission required".to_string(),
            body: "cargo test".to_string(),
            tag: "perm-1".to_string(),
            url: "/#/sessions/s1".to_string(),
            kind: "warn".to_string(),
            session_id: "s1".to_string(),
        };

        // Mark ok_ep visible -> skipped when ignore_visibility = false, while gone_ep gets 410 and is pruned.
        service.set_client_visibility(&ok_ep, true);
        let report1 = service.send_all(payload.clone(), false).await;
        assert_eq!(report1.sent, 0);
        assert!(report1.last_error.is_some());
        assert!(captured.lock().unwrap().is_empty());
        assert!(
            store
                .get_kv(PUSH_SUB_BUCKET, &subscription_id_for_endpoint(&gone_ep))
                .unwrap()
                .is_none(),
            "410 Gone subscription should be pruned"
        );

        // Sending with ignore_visibility = true delivers to ok_ep with valid headers and decryptable payload.
        let report2 = service.send_all(payload.clone(), true).await;
        assert_eq!(report2.sent, 1);
        assert_eq!(report2.last_error, None);

        let guard = captured.lock().unwrap();
        assert_eq!(guard.len(), 1);
        let (headers, body) = &guard[0];
        assert_eq!(headers.get("ttl").unwrap(), "86400");
        assert_eq!(headers.get("urgency").unwrap(), "high");
        assert_eq!(headers.get("content-encoding").unwrap(), "aes128gcm");
        assert_eq!(
            headers.get("content-type").unwrap(),
            "application/octet-stream"
        );
        assert!(
            headers
                .get("authorization")
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("vapid t=")
        );

        let decrypted = ua_decrypt_aes128gcm(&ua_secret, &ua_pub_bytes, &ua_auth, body);
        let decoded_payload: PushPayload = serde_json::from_slice(&decrypted).unwrap();
        assert_eq!(decoded_payload, payload.normalized());

        server_task.abort();
    }
}
