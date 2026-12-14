use std::collections::HashSet;
use std::io::Read;
use std::net::Ipv4Addr;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(1500);
const POLL_INTERVAL: Duration = Duration::from_millis(20);

const TAILSCALE_CANDIDATES: &[&str] = &[
    "tailscale",
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    "/opt/homebrew/bin/tailscale",
];

/// Network reachability category for an HTTP access endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AccessUrlKind {
    Tailscale,
    Lan,
    Bonjour,
    Local,
}

/// Discovered HTTP URL where the embedded server can be opened from another device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessEndpoint {
    pub kind: AccessUrlKind,
    pub label: String,
    pub url: String,
}

/// Returns `true` when `ip` falls within Tailscale's CGNAT range (`100.64.0.0/10`).
pub fn is_tailscale_cgnat(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0b1100_0000) == 64
}

/// Extracts the first Tailscale CGNAT IPv4 address from `tailscale ip -4` output.
pub fn parse_tailscale_ipv4(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let ip = line.trim().parse::<Ipv4Addr>().ok()?;
        is_tailscale_cgnat(ip).then(|| ip.to_string())
    })
}

/// Parses and validates a Bonjour `LocalHostName`, stripping any trailing `.local`.
pub fn parse_bonjour_hostname(output: &str) -> Option<String> {
    let first = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let host = if first.len() >= 6
        && first.as_bytes()[first.len() - 6..].eq_ignore_ascii_case(b".local")
    {
        &first[..first.len() - 6]
    } else {
        first
    };

    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    {
        return None;
    }

    Some(host.to_string())
}

/// Extracts all IPv4 addresses from `ifconfig` output (ignoring `inet6` lines).
pub fn parse_ifconfig_ipv4_addrs(output: &str) -> Vec<Ipv4Addr> {
    let mut addrs = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("inet ")
            && let Some(token) = rest.split_whitespace().next()
            && let Ok(ip) = token.parse::<Ipv4Addr>()
        {
            addrs.push(ip);
        }
    }
    addrs
}

/// Selects the best LAN IPv4 address from `candidates`.
///
/// Ignores loopback (`127/8`), link-local (`169.254/16`), unspecified, broadcast,
/// multicast, and Tailscale CGNAT (`100.64/10`), and prioritizes RFC1918 ranges
/// in order: `192.168/16` > `10/8` > `172.16-31/12` > remaining valid IPv4.
pub fn select_lan_ipv4(candidates: &[Ipv4Addr]) -> Option<Ipv4Addr> {
    let mut best: Option<(u8, Ipv4Addr)> = None;

    for &ip in candidates {
        if ip.is_loopback()
            || ip.is_link_local()
            || ip.is_unspecified()
            || ip.is_broadcast()
            || ip.is_multicast()
            || is_tailscale_cgnat(ip)
        {
            continue;
        }

        let o = ip.octets();
        let rank = if o[0] == 192 && o[1] == 168 {
            0
        } else if o[0] == 10 {
            1
        } else if o[0] == 172 && (16..=31).contains(&o[1]) {
            2
        } else {
            3
        };

        if best.is_none_or(|(best_rank, _)| rank < best_rank) {
            best = Some((rank, ip));
        }
    }

    best.map(|(_, ip)| ip)
}

/// Returns the first Tailscale CGNAT IPv4 address found in `candidates`.
pub fn select_tailscale_ipv4(candidates: &[Ipv4Addr]) -> Option<Ipv4Addr> {
    candidates
        .iter()
        .copied()
        .find(|&ip| is_tailscale_cgnat(ip))
}

/// Builds deduplicated access endpoints in priority order: `Tailscale -> LAN -> Bonjour -> Local`.
pub fn build_access_endpoints(
    port: u16,
    tailscale_ip: Option<&str>,
    bonjour_host: Option<&str>,
    lan_ip: Option<Ipv4Addr>,
) -> Vec<AccessEndpoint> {
    let mut endpoints = Vec::new();
    let mut seen_urls = HashSet::new();

    let mut push_unique = |kind: AccessUrlKind, label: &str, url: String| {
        if seen_urls.insert(url.clone()) {
            endpoints.push(AccessEndpoint {
                kind,
                label: label.to_string(),
                url,
            });
        }
    };

    if let Some(ts) = tailscale_ip.and_then(parse_tailscale_ipv4) {
        push_unique(
            AccessUrlKind::Tailscale,
            "Tailscale",
            format!("http://{ts}:{port}"),
        );
    }

    if let Some(ip) = lan_ip {
        push_unique(AccessUrlKind::Lan, "LAN", format!("http://{ip}:{port}"));
    }

    if let Some(host) = bonjour_host.and_then(parse_bonjour_hostname) {
        push_unique(
            AccessUrlKind::Bonjour,
            "Bonjour",
            format!("http://{host}.local:{port}"),
        );
    }

    push_unique(
        AccessUrlKind::Local,
        "Local",
        format!("http://127.0.0.1:{port}"),
    );

    endpoints
}

/// Discovers reachable Tailscale, LAN, Bonjour, and Local URLs for `port`.
///
/// Runs short-timeout system commands with background stdout draining so it should
/// be invoked on a background thread rather than a UI render thread.
pub fn discover_access_endpoints(port: u16) -> Vec<AccessEndpoint> {
    let mut tailscale_ip = TAILSCALE_CANDIDATES.iter().find_map(|program| {
        let output = run_command_with_timeout(program, &["ip", "-4"], DISCOVERY_TIMEOUT)?;
        parse_tailscale_ipv4(&output)
    });

    let ifconfig_addrs = run_command_with_timeout("ifconfig", &[], DISCOVERY_TIMEOUT)
        .map(|output| parse_ifconfig_ipv4_addrs(&output))
        .unwrap_or_default();

    let lan_ip = select_lan_ipv4(&ifconfig_addrs);
    if tailscale_ip.is_none() {
        tailscale_ip = select_tailscale_ipv4(&ifconfig_addrs).map(|ip| ip.to_string());
    }

    let bonjour_host =
        run_command_with_timeout("scutil", &["--get", "LocalHostName"], DISCOVERY_TIMEOUT)
            .and_then(|output| parse_bonjour_hostname(&output));

    build_access_endpoints(
        port,
        tailscale_ip.as_deref(),
        bonjour_host.as_deref(),
        lan_ip,
    )
}

fn run_command_with_timeout(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;

    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stdout.read_to_string(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = reader.join().ok()?;
                return status.success().then_some(output);
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return None;
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(POLL_INTERVAL));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_tailscale_cgnat_matches_100_64_slash_10_only() {
        assert!(is_tailscale_cgnat(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_tailscale_cgnat(Ipv4Addr::new(100, 100, 42, 7)));
        assert!(is_tailscale_cgnat(Ipv4Addr::new(100, 127, 255, 254)));

        assert!(!is_tailscale_cgnat(Ipv4Addr::new(100, 63, 255, 255)));
        assert!(!is_tailscale_cgnat(Ipv4Addr::new(100, 128, 0, 1)));
        assert!(!is_tailscale_cgnat(Ipv4Addr::new(192, 168, 1, 10)));
        assert!(!is_tailscale_cgnat(Ipv4Addr::new(127, 0, 0, 1)));
    }

    #[test]
    fn parse_tailscale_ipv4_extracts_first_cgnat_address() {
        let out = "not-an-ip\n192.168.1.2\n100.88.12.34\n100.99.1.2\n";
        assert_eq!(parse_tailscale_ipv4(out).as_deref(), Some("100.88.12.34"));
        assert_eq!(parse_tailscale_ipv4("fd7a:115c:a1e0::1\n"), None);
        assert_eq!(parse_tailscale_ipv4("   \n"), None);
    }

    #[test]
    fn parse_bonjour_hostname_strips_local_suffix_and_rejects_invalid_chars() {
        assert_eq!(
            parse_bonjour_hostname("  MacBook-Pro.LOCAL \n").as_deref(),
            Some("MacBook-Pro")
        );
        assert_eq!(
            parse_bonjour_hostname("\nMy-Mac-Studio\nsecond-line").as_deref(),
            Some("My-Mac-Studio")
        );
        assert_eq!(parse_bonjour_hostname(".local"), None);
        assert_eq!(parse_bonjour_hostname("   "), None);
        assert_eq!(parse_bonjour_hostname("bad host"), None);
        assert_eq!(parse_bonjour_hostname("bad/host"), None);
        assert_eq!(parse_bonjour_hostname("bad:8080"), None);
        assert_eq!(parse_bonjour_hostname("bad?query"), None);
        assert_eq!(parse_bonjour_hostname("bad#frag"), None);
        assert_eq!(parse_bonjour_hostname("user@host"), None);
        assert_eq!(parse_bonjour_hostname("bad\x07host"), None);
        assert_eq!(parse_bonjour_hostname("bad..host"), None);
        assert_eq!(parse_bonjour_hostname("máy-tính.local"), None);
    }

    #[test]
    fn parse_ifconfig_ipv4_addrs_skips_inet6_and_handles_utun_arrows() {
        let sample = r#"
lo0: flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 16384
	inet 127.0.0.1 netmask 0xff000000
	inet6 ::1 prefixlen 128
	inet6 fe80::1%lo0 prefixlen 64 scopeid 0x1
en0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
	inet6 fe80::abcd%en0 prefixlen 64 secured scopeid 0x6
	inet 192.168.1.42 netmask 0xffffff00 broadcast 192.168.1.255
utun4: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1280
	inet 100.77.88.99 --> 100.77.88.99 netmask 0xffffffff
	inet6 fd7a:115c:a1e0::77 prefixlen 128
"#;
        let addrs = parse_ifconfig_ipv4_addrs(sample);
        assert_eq!(
            addrs,
            vec![
                Ipv4Addr::new(127, 0, 0, 1),
                Ipv4Addr::new(192, 168, 1, 42),
                Ipv4Addr::new(100, 77, 88, 99),
            ]
        );
        assert_eq!(
            select_tailscale_ipv4(&addrs),
            Some(Ipv4Addr::new(100, 77, 88, 99))
        );
    }

    #[test]
    fn select_lan_ipv4_filters_non_lan_and_ranks_private_ranges() {
        let ignored = [
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(169, 254, 10, 20),
            Ipv4Addr::new(0, 0, 0, 0),
            Ipv4Addr::new(255, 255, 255, 255),
            Ipv4Addr::new(224, 0, 0, 251),
            Ipv4Addr::new(100, 100, 1, 1),
        ];
        assert_eq!(select_lan_ipv4(&ignored), None);

        // Prefer 192.168/16 over 10/8 over 172.16-31/12 over other routable IPs.
        assert_eq!(
            select_lan_ipv4(&[
                Ipv4Addr::new(203, 0, 113, 5),
                Ipv4Addr::new(172, 20, 0, 4),
                Ipv4Addr::new(10, 0, 0, 8),
                Ipv4Addr::new(192, 168, 50, 12),
                Ipv4Addr::new(192, 168, 50, 99),
            ]),
            Some(Ipv4Addr::new(192, 168, 50, 12))
        );
        assert_eq!(
            select_lan_ipv4(&[
                Ipv4Addr::new(203, 0, 113, 5),
                Ipv4Addr::new(172, 20, 0, 4),
                Ipv4Addr::new(10, 0, 0, 8),
            ]),
            Some(Ipv4Addr::new(10, 0, 0, 8))
        );
        assert_eq!(
            select_lan_ipv4(&[Ipv4Addr::new(203, 0, 113, 5), Ipv4Addr::new(172, 16, 1, 2)]),
            Some(Ipv4Addr::new(172, 16, 1, 2))
        );
        // 172.32.x.x is outside 172.16-31/12, so 172.31.x.x wins over it.
        assert_eq!(
            select_lan_ipv4(&[Ipv4Addr::new(172, 32, 0, 1), Ipv4Addr::new(172, 31, 0, 2)]),
            Some(Ipv4Addr::new(172, 31, 0, 2))
        );
    }

    #[test]
    fn build_access_endpoints_orders_tailscale_lan_bonjour_local_and_dedupes() {
        let endpoints = build_access_endpoints(
            8765,
            Some("100.64.10.20"),
            Some("MacBook-Pro.local"),
            Some(Ipv4Addr::new(192, 168, 1, 55)),
        );
        assert_eq!(
            endpoints,
            vec![
                AccessEndpoint {
                    kind: AccessUrlKind::Tailscale,
                    label: "Tailscale".to_string(),
                    url: "http://100.64.10.20:8765".to_string(),
                },
                AccessEndpoint {
                    kind: AccessUrlKind::Lan,
                    label: "LAN".to_string(),
                    url: "http://192.168.1.55:8765".to_string(),
                },
                AccessEndpoint {
                    kind: AccessUrlKind::Bonjour,
                    label: "Bonjour".to_string(),
                    url: "http://MacBook-Pro.local:8765".to_string(),
                },
                AccessEndpoint {
                    kind: AccessUrlKind::Local,
                    label: "Local".to_string(),
                    url: "http://127.0.0.1:8765".to_string(),
                },
            ]
        );

        // Verify camelCase JSON serialization matches the API contract.
        let json = serde_json::to_value(&endpoints[0]).unwrap();
        assert_eq!(json["kind"], "tailscale");
        assert_eq!(json["label"], "Tailscale");
        assert_eq!(json["url"], "http://100.64.10.20:8765");

        // Deduplicates duplicate URLs while preserving first (higher priority) entry.
        let deduped = build_access_endpoints(
            8765,
            Some("100.64.10.20"),
            None,
            Some(Ipv4Addr::new(100, 64, 10, 20)),
        );
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].kind, AccessUrlKind::Tailscale);
        assert_eq!(deduped[1].kind, AccessUrlKind::Local);
    }

    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_drains_large_stdout_and_enforces_timeout() {
        let out = run_command_with_timeout(
            "/bin/sh",
            &[
                "-c",
                "dd if=/dev/zero bs=1024 count=80 2>/dev/null | tr '\\0' 'a'",
            ],
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(out.len(), 80 * 1024);

        let timed_out = run_command_with_timeout("/bin/sleep", &["5"], Duration::from_millis(80));
        assert_eq!(timed_out, None);

        let failed = run_command_with_timeout("/usr/bin/false", &[], Duration::from_secs(1));
        assert_eq!(failed, None);
    }
}
