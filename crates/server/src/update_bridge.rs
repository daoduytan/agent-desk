use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use agent_desk_core::updater::{UpdateError, UpdateHttpTransport};
use reqwest::header::HeaderValue;
use reqwest::redirect::Policy;
use url::Url;

const MAX_REDIRECTS: usize = 10;
const PROGRESS_BYTES_INTERVAL: u64 = 64 * 1024;
const PROGRESS_TIME_INTERVAL: Duration = Duration::from_millis(100);

/// Validates a single redirect hop for [`ReqwestUpdateTransport`].
///
/// Allows cross-origin HTTPS redirects (needed for `github.com` -> `objects.githubusercontent.com`)
/// up to [`MAX_REDIRECTS`] hops, while blocking embedded credentials, non-HTTPS schemes in
/// production, and any HTTPS -> HTTP downgrade.
pub(crate) fn validate_redirect_hop(
    previous_urls: &[Url],
    next_url: &Url,
    allow_loopback_http: bool,
) -> Result<(), String> {
    if previous_urls.len() > MAX_REDIRECTS {
        return Err(format!("stopped after {MAX_REDIRECTS} redirects"));
    }

    if !next_url.username().is_empty() || next_url.password().is_some() {
        return Err("redirect URL must not contain embedded credentials".to_string());
    }

    let host = next_url
        .host_str()
        .ok_or_else(|| "redirect URL is missing a host".to_string())?;

    let any_previous_https = previous_urls.iter().any(|u| u.scheme() == "https");
    match next_url.scheme() {
        "https" => Ok(()),
        "http" if any_previous_https => Err(format!(
            "blocked HTTPS -> HTTP downgrade redirect to host '{host}'"
        )),
        "http" if allow_loopback_http && is_loopback_host(host) => Ok(()),
        other => Err(format!(
            "blocked redirect with disallowed scheme '{other}' to host '{host}'"
        )),
    }
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

fn validate_request_url(raw: &str, allow_loopback_http: bool) -> Result<Url, UpdateError> {
    let parsed = Url::parse(raw)
        .map_err(|err| UpdateError::Network(format!("invalid update URL '{raw}': {err}")))?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(UpdateError::Network(
            "update URL must not contain embedded credentials".to_string(),
        ));
    }

    let host = parsed
        .host_str()
        .ok_or_else(|| UpdateError::Network(format!("update URL '{raw}' is missing a host")))?;

    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if allow_loopback_http && is_loopback_host(host) => Ok(parsed),
        scheme => Err(UpdateError::Network(format!(
            "disallowed URL scheme '{scheme}' for '{raw}'"
        ))),
    }
}

fn part_path_for(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

enum DownloadMsg {
    Progress(u64, Option<u64>),
    Done(Result<u64, UpdateError>),
}

/// Async `reqwest`-backed [`UpdateHttpTransport`] supporting cross-origin HTTPS redirects
/// (for GitHub Releases -> `objects.githubusercontent.com`) and streaming progress.
pub struct ReqwestUpdateTransport {
    client: reqwest::Client,
    runtime: tokio::runtime::Runtime,
    allow_loopback_http: bool,
}

impl ReqwestUpdateTransport {
    /// Constructs a production `ReqwestUpdateTransport` (HTTPS-only, max 10 redirects,
    /// `User-Agent: Agent-Desk/<app_version>`, no auth headers).
    pub fn new(app_version: &str) -> Result<Self, String> {
        Self::build_with_options(app_version, false)
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(app_version: &str) -> Result<Self, String> {
        Self::build_with_options(app_version, true)
    }

    fn build_with_options(app_version: &str, allow_loopback_http: bool) -> Result<Self, String> {
        let trimmed_ver = app_version.trim();
        if trimmed_ver.chars().any(char::is_control) {
            return Err("app_version must not contain control characters".to_string());
        }
        let user_agent = if trimmed_ver.is_empty() {
            "Agent-Desk".to_string()
        } else {
            format!("Agent-Desk/{trimmed_ver}")
        };
        let ua_header = HeaderValue::from_str(&user_agent)
            .map_err(|err| format!("invalid update User-Agent header: {err}"))?;

        let redirect_policy = Policy::custom(move |attempt| {
            match validate_redirect_hop(attempt.previous(), attempt.url(), allow_loopback_http) {
                Ok(()) => attempt.follow(),
                Err(reason) => attempt.error(reason),
            }
        });

        let client = reqwest::Client::builder()
            .redirect(redirect_policy)
            .user_agent(ua_header)
            .build()
            .map_err(|err| format!("failed to build updater reqwest client: {err}"))?;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("agent-desk-updater-http")
            .enable_all()
            .build()
            .map_err(|err| format!("failed to build updater http runtime: {err}"))?;

        Ok(Self {
            client,
            runtime,
            allow_loopback_http,
        })
    }
}

impl UpdateHttpTransport for ReqwestUpdateTransport {
    fn fetch_text(
        &self,
        url: &str,
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<String, UpdateError> {
        let parsed = validate_request_url(url, self.allow_loopback_http)?;
        let client = self.client.clone();
        let target_url = parsed.to_string();
        let (tx, rx) = mpsc::sync_channel(1);

        self.runtime.spawn(async move {
            let outcome = tokio::time::timeout(
                timeout,
                execute_fetch_text(&client, &target_url, timeout, max_bytes),
            )
            .await
            .unwrap_or_else(|_| {
                Err(UpdateError::Network(format!(
                    "updater: request to {target_url} timed out"
                )))
            });
            let _ = tx.send(outcome);
        });

        rx.recv().map_err(|_| {
            UpdateError::Network("updater: HTTP worker channel closed unexpectedly".to_string())
        })?
    }

    fn download_to_file(
        &self,
        url: &str,
        dest: &Path,
        timeout: Duration,
        max_bytes: u64,
        on_progress: &dyn Fn(u64, Option<u64>),
    ) -> Result<u64, UpdateError> {
        let parsed = validate_request_url(url, self.allow_loopback_http)?;
        let client = self.client.clone();
        let target_url = parsed.to_string();
        let dest_buf = dest.to_path_buf();
        let part_path = part_path_for(dest);
        let (tx, rx) = mpsc::channel();

        self.runtime.spawn(async move {
            let tx_progress = tx.clone();
            let outcome = tokio::time::timeout(
                timeout,
                execute_download_to_file(
                    &client,
                    &target_url,
                    &dest_buf,
                    &part_path,
                    timeout,
                    max_bytes,
                    &tx_progress,
                ),
            )
            .await
            .unwrap_or_else(|_| {
                let _ = fs::remove_file(&part_path);
                Err(UpdateError::Network(format!(
                    "updater: download from {target_url} timed out"
                )))
            });
            let _ = tx.send(DownloadMsg::Done(outcome));
        });

        while let Ok(msg) = rx.recv() {
            match msg {
                DownloadMsg::Progress(downloaded, total) => on_progress(downloaded, total),
                DownloadMsg::Done(result) => return result,
            }
        }

        Err(UpdateError::Network(
            "updater: HTTP worker channel closed unexpectedly".to_string(),
        ))
    }
}

async fn execute_fetch_text(
    client: &reqwest::Client,
    url: &str,
    timeout: Duration,
    max_bytes: usize,
) -> Result<String, UpdateError> {
    let mut resp = client
        .get(url)
        .timeout(timeout)
        .send()
        .await
        .map_err(|err| UpdateError::Network(format!("updater: request failed: {err}")))?;

    if !resp.status().is_success() {
        return Err(UpdateError::Network(format!(
            "updater: unexpected HTTP status {} from {url}",
            resp.status()
        )));
    }

    if let Some(len) = resp.content_length()
        && len > max_bytes as u64
    {
        return Err(UpdateError::Network(format!(
            "updater: response Content-Length {len} exceeds {max_bytes} byte limit"
        )));
    }

    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| UpdateError::Network(format!("updater: read response failed: {err}")))?
    {
        let next_len = body
            .len()
            .checked_add(chunk.len())
            .ok_or_else(|| UpdateError::Network("updater: response size overflow".to_string()))?;
        if next_len > max_bytes {
            return Err(UpdateError::Network(format!(
                "updater: response exceeded {max_bytes} byte limit"
            )));
        }
        body.extend_from_slice(&chunk);
    }

    String::from_utf8(body)
        .map_err(|err| UpdateError::Network(format!("updater: response is not valid UTF-8: {err}")))
}

async fn execute_download_to_file(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    part_path: &Path,
    timeout: Duration,
    max_bytes: u64,
    tx: &mpsc::Sender<DownloadMsg>,
) -> Result<u64, UpdateError> {
    let mut resp = client
        .get(url)
        .timeout(timeout)
        .send()
        .await
        .map_err(|err| UpdateError::Network(format!("updater: download request failed: {err}")))?;

    if !resp.status().is_success() {
        return Err(UpdateError::Network(format!(
            "updater: unexpected HTTP status {} from {url}",
            resp.status()
        )));
    }

    let total_bytes = resp.content_length();
    if let Some(len) = total_bytes
        && len > max_bytes
    {
        return Err(UpdateError::Network(format!(
            "updater: download Content-Length {len} exceeds {max_bytes} byte limit"
        )));
    }

    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let outcome =
        stream_response_to_part_file(&mut resp, part_path, max_bytes, total_bytes, tx).await;
    let downloaded = match outcome {
        Ok(bytes) => bytes,
        Err(err) => {
            let _ = fs::remove_file(part_path);
            return Err(err);
        }
    };

    if let Err(err) = fs::rename(part_path, dest) {
        let _ = fs::remove_file(part_path);
        return Err(UpdateError::from(err));
    }

    let _ = tx.send(DownloadMsg::Progress(downloaded, total_bytes));
    Ok(downloaded)
}

async fn stream_response_to_part_file(
    resp: &mut reqwest::Response,
    part_path: &Path,
    max_bytes: u64,
    total_bytes: Option<u64>,
    tx: &mpsc::Sender<DownloadMsg>,
) -> Result<u64, UpdateError> {
    let mut file = BufWriter::new(File::create(part_path)?);
    let mut downloaded: u64 = 0;
    let mut last_reported_bytes: u64 = 0;
    let mut last_reported_at = Instant::now();

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| UpdateError::Network(format!("updater: stream read failed: {err}")))?
    {
        let next_total = downloaded
            .checked_add(chunk.len() as u64)
            .ok_or_else(|| UpdateError::Network("updater: download size overflow".to_string()))?;
        if next_total > max_bytes {
            return Err(UpdateError::Network(format!(
                "updater: download exceeded {max_bytes} byte limit"
            )));
        }
        file.write_all(&chunk)?;
        downloaded = next_total;

        if downloaded.saturating_sub(last_reported_bytes) >= PROGRESS_BYTES_INTERVAL
            || last_reported_at.elapsed() >= PROGRESS_TIME_INTERVAL
        {
            let _ = tx.send(DownloadMsg::Progress(downloaded, total_bytes));
            last_reported_bytes = downloaded;
            last_reported_at = Instant::now();
        }
    }

    file.flush()?;
    Ok(downloaded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};
    use std::thread;

    fn accept_with_timeout(
        listener: &TcpListener,
        timeout: Duration,
    ) -> std::io::Result<TcpStream> {
        listener.set_nonblocking(true)?;
        let deadline = Instant::now() + timeout;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false)?;
                    return Ok(stream);
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "timed out waiting for mock HTTP client",
                        ));
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(err) => return Err(err),
            }
        }
    }

    fn read_http_request(stream: &mut TcpStream) -> String {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut req_buf = Vec::new();
        let mut tmp = [0u8; 1024];
        loop {
            match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    req_buf.extend_from_slice(&tmp[..n]);
                    if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&req_buf).to_string()
    }

    fn spawn_mock_http_server(
        status_line: &'static str,
        extra_headers: Vec<(String, String)>,
        body: Vec<u8>,
        send_content_length: bool,
    ) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let handle = thread::spawn(move || {
            let mut stream =
                accept_with_timeout(&listener, Duration::from_secs(5)).expect("accept client");
            let req_text = read_http_request(&mut stream);

            let mut response = format!("HTTP/1.1 {status_line}\r\nConnection: close\r\n");
            if send_content_length {
                response.push_str(&format!("Content-Length: {}\r\n", body.len()));
            }
            for (k, v) in extra_headers {
                response.push_str(&format!("{k}: {v}\r\n"));
            }
            response.push_str("\r\n");

            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
            req_text
        });
        (format!("http://127.0.0.1:{}", addr.port()), handle)
    }

    fn temp_test_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-update-bridge-test-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn redirect_policy_allows_https_cross_origin_and_blocks_http_downgrade() {
        let github =
            Url::parse("https://github.com/owner/repo/releases/latest/download/latest.json")
                .unwrap();
        let cdn = Url::parse(
            "https://objects.githubusercontent.com/github-production-release-asset/1234/latest.json",
        )
        .unwrap();
        let cdn_http = Url::parse(
            "http://objects.githubusercontent.com/github-production-release-asset/1234/latest.json",
        )
        .unwrap();
        let loopback_http = Url::parse("http://127.0.0.1:8080/asset.zip").unwrap();
        let with_creds =
            Url::parse("https://user:secret@objects.githubusercontent.com/asset.zip").unwrap();
        let file_url = Url::parse("file:///etc/passwd").unwrap();

        assert!(
            validate_redirect_hop(std::slice::from_ref(&github), &cdn, false).is_ok(),
            "cross-origin HTTPS redirect must be allowed"
        );
        assert!(
            validate_redirect_hop(std::slice::from_ref(&github), &cdn_http, false).is_err(),
            "HTTPS -> HTTP downgrade must be blocked"
        );
        assert!(
            validate_redirect_hop(std::slice::from_ref(&github), &loopback_http, true).is_err(),
            "HTTPS -> HTTP loopback downgrade must still be blocked even in test mode"
        );
        assert!(
            validate_redirect_hop(std::slice::from_ref(&github), &loopback_http, false).is_err(),
            "HTTP loopback must be blocked in production"
        );
        assert!(
            validate_redirect_hop(std::slice::from_ref(&loopback_http), &loopback_http, true)
                .is_ok(),
            "HTTP -> HTTP loopback allowed only when allow_loopback_http is true"
        );
        assert!(
            validate_redirect_hop(std::slice::from_ref(&github), &with_creds, false).is_err(),
            "redirect with embedded credentials must be blocked"
        );
        assert!(
            validate_redirect_hop(std::slice::from_ref(&github), &file_url, false).is_err(),
            "non-HTTP(S) scheme must be blocked"
        );

        let ten_hops: Vec<Url> = (0..10)
            .map(|i| Url::parse(&format!("https://hop-{i}.example.com/file")).unwrap())
            .collect();
        assert!(
            validate_redirect_hop(&ten_hops, &cdn, false).is_ok(),
            "10th redirect hop must be allowed"
        );

        let eleven_hops: Vec<Url> = (0..11)
            .map(|i| Url::parse(&format!("https://hop-{i}.example.com/file")).unwrap())
            .collect();
        assert!(
            validate_redirect_hop(&eleven_hops, &cdn, false).is_err(),
            ">10 redirect hops must be blocked"
        );
    }

    #[test]
    fn fetch_text_enforces_max_bytes_and_returns_body() {
        let transport = ReqwestUpdateTransport::new_for_test("0.1.0-test").expect("transport");
        let payload = br#"{"schema":1,"version":"0.2.0","status":"ok"}"#.to_vec();
        let (url, handle) = spawn_mock_http_server("200 OK", vec![], payload.clone(), true);

        let body = transport
            .fetch_text(&format!("{url}/latest.json"), Duration::from_secs(5), 1024)
            .expect("valid body should succeed");
        assert_eq!(body.as_bytes(), payload.as_slice());

        let raw_req = handle.join().expect("server thread");
        assert!(
            raw_req.contains("Agent-Desk/0.1.0-test"),
            "expected User-Agent header in request: {raw_req}"
        );
        assert!(
            !raw_req.to_ascii_lowercase().contains("authorization:"),
            "unexpected Authorization header in request: {raw_req}"
        );

        let oversized = vec![b'x'; 256];
        let (url_big, handle_big) =
            spawn_mock_http_server("200 OK", vec![], oversized.clone(), true);
        let err = transport
            .fetch_text(
                &format!("{url_big}/latest.json"),
                Duration::from_secs(5),
                128,
            )
            .expect_err("oversized body with Content-Length should fail");
        assert!(
            matches!(err, UpdateError::Network(_)),
            "expected UpdateError::Network, got {err:?}"
        );
        let _ = handle_big.join();

        let (url_stream_big, handle_stream_big) =
            spawn_mock_http_server("200 OK", vec![], oversized, false);
        let err_stream = transport
            .fetch_text(
                &format!("{url_stream_big}/latest.json"),
                Duration::from_secs(5),
                128,
            )
            .expect_err("oversized streamed body without Content-Length should fail");
        assert!(matches!(err_stream, UpdateError::Network(_)));
        let _ = handle_stream_big.join();

        let (url_404, handle_404) =
            spawn_mock_http_server("404 Not Found", vec![], b"missing".to_vec(), true);
        let err_404 = transport
            .fetch_text(
                &format!("{url_404}/latest.json"),
                Duration::from_secs(5),
                1024,
            )
            .expect_err("non-2xx status should fail");
        assert!(matches!(err_404, UpdateError::Network(_)));
        let _ = handle_404.join();
    }

    #[test]
    fn download_to_file_streams_bytes_reports_progress_and_enforces_limit() {
        let transport = ReqwestUpdateTransport::new_for_test("0.1.0-test").expect("transport");
        let dir = temp_test_dir("download");
        let payload: Vec<u8> = (0..131_072usize).map(|i| (i % 251) as u8).collect();

        let (url, handle) = spawn_mock_http_server("200 OK", vec![], payload.clone(), true);
        let dest = dir.join("update.zip");
        let progress_events = Arc::new(Mutex::new(Vec::<(u64, Option<u64>)>::new()));
        let progress_ref = Arc::clone(&progress_events);

        let written = transport
            .download_to_file(
                &format!("{url}/update.zip"),
                &dest,
                Duration::from_secs(10),
                256 * 1024,
                &move |downloaded, total| {
                    progress_ref
                        .lock()
                        .expect("progress lock")
                        .push((downloaded, total));
                },
            )
            .expect("128 KiB download should succeed");

        let _ = handle.join();
        assert_eq!(written, 131_072);
        assert_eq!(fs::read(&dest).expect("read downloaded"), payload);
        assert!(
            !dir.join("update.zip.part").exists(),
            "partial file should be renamed away"
        );

        let events = progress_events.lock().expect("progress lock");
        assert!(
            events
                .iter()
                .any(|&(d, t)| d == 131_072 && t == Some(131_072)),
            "expected final progress (131072, Some(131072)), got {events:?}"
        );

        let (url_limit, handle_limit) =
            spawn_mock_http_server("200 OK", vec![], payload.clone(), false);
        let rejected_dest = dir.join("rejected.zip");
        let err = transport
            .download_to_file(
                &format!("{url_limit}/update.zip"),
                &rejected_dest,
                Duration::from_secs(10),
                65_536,
                &|_, _| {},
            )
            .expect_err("download exceeding max_bytes should fail");
        let _ = handle_limit.join();
        assert!(matches!(err, UpdateError::Network(_)));
        assert!(!rejected_dest.exists(), "destination file must not exist");
        assert!(
            !dir.join("rejected.zip.part").exists(),
            "partial file must be cleaned up on error"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn transport_follows_loopback_redirect_in_test_and_blocks_http_in_production() {
        let test_transport = ReqwestUpdateTransport::new_for_test("0.1.0").expect("test transport");
        let (target_url, target_handle) =
            spawn_mock_http_server("200 OK", vec![], b"redirected-ok".to_vec(), true);
        let (redir_url, redir_handle) = spawn_mock_http_server(
            "302 Found",
            vec![("Location".to_string(), format!("{target_url}/final"))],
            Vec::new(),
            true,
        );

        let body = test_transport
            .fetch_text(&format!("{redir_url}/start"), Duration::from_secs(5), 1024)
            .expect("test transport should follow HTTP loopback redirect");
        assert_eq!(body, "redirected-ok");
        let _ = redir_handle.join();
        let _ = target_handle.join();

        let prod_transport = ReqwestUpdateTransport::new("0.1.0").expect("prod transport");
        let prod_err = prod_transport
            .fetch_text(
                "http://127.0.0.1:9/latest.json",
                Duration::from_secs(2),
                1024,
            )
            .expect_err("production transport must reject plain HTTP");
        assert!(matches!(prod_err, UpdateError::Network(_)));
    }
}
