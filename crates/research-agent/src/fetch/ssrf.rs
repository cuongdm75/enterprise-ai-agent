use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use tokio::net::lookup_host;
use url::{Host, Url};

use crate::error::{ResearchError, Result};
use crate::http::{has_env_proxy_for_url, sort_addrs_ipv4_first};
use crate::url_utils::unwrap_url_input;

/// SSRF validation policy controlling allowed schemes, hostnames, and IP ranges.
///
/// Strict by default: blocks all private, loopback, link-local, multicast,
/// reserved IPs, embedded credentials, non-HTTP(S) schemes, and local hostnames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SsrfPolicy {
    allow_loopback: bool,
}

impl SsrfPolicy {
    /// Strict production SSRF policy blocking all private and loopback targets.
    pub fn strict() -> Self {
        Self {
            allow_loopback: false,
        }
    }

    /// Testing-only policy permitting loopback targets (`127.0.0.0/8`, `::1`, `localhost`).
    ///
    /// All other private, link-local, reserved, and `.local`/`.internal` targets remain blocked.
    pub fn allow_loopback_for_testing() -> Self {
        Self {
            allow_loopback: true,
        }
    }

    /// Returns true if loopback addresses are permitted (testing only).
    pub fn allows_loopback(&self) -> bool {
        self.allow_loopback
    }
}

/// Unwraps Markdown/prose wrappers (via [`unwrap_url_input`]) and parses a raw URL string.
pub fn parse_target_url(raw: &str) -> Result<Url> {
    let unwrapped = unwrap_url_input(raw);
    let trimmed = unwrapped.trim();
    if trimmed.is_empty() {
        return Err(ResearchError::InvalidUrl("empty URL".to_string()));
    }
    Url::parse(trimmed).map_err(|err| ResearchError::InvalidUrl(format!("{trimmed}: {err}")))
}

/// Unwraps, parses, validates against SSRF policy, and resolves DNS (when direct).
pub async fn validate_raw_url_and_resolve(
    raw: &str,
    policy: &SsrfPolicy,
) -> Result<(Url, Vec<SocketAddr>)> {
    let url = parse_target_url(raw)?;
    let addrs = validate_url_and_resolve(&url, policy).await?;
    Ok((url, addrs))
}

/// Validates a target URL against the SSRF policy and resolves all DNS records.
///
/// Every resolved IP address is inspected; if any address falls into a blocked
/// range, the entire request is rejected before any TCP connection is made.
/// When an environment proxy applies to `url`, local DNS resolution is skipped
/// while scheme, credentials, localhost/internal hostnames, and literal IPs are
/// still strictly enforced. Direct resolutions are ordered IPv4-first.
pub async fn validate_url_and_resolve(
    url: &Url,
    policy: &SsrfPolicy,
) -> Result<Vec<SocketAddr>> {
    validate_url_and_resolve_with_proxy(url, policy, false).await
}

/// Same as [`validate_url_and_resolve`], allowing callers with an explicit proxy
/// URL configured on their HTTP client to skip local DNS pinning.
pub async fn validate_url_and_resolve_with_proxy(
    url: &Url,
    policy: &SsrfPolicy,
    explicit_proxy: bool,
) -> Result<Vec<SocketAddr>> {
    validate_url_basics(url, policy)?;

    let port = url
        .port_or_known_default()
        .ok_or_else(|| ResearchError::InvalidUrl(format!("unknown port for URL: {url}")))?;

    match url.host() {
        Some(Host::Ipv4(v4)) => {
            check_ipv4(v4, policy, url)?;
            Ok(vec![SocketAddr::new(IpAddr::V4(v4), port)])
        }
        Some(Host::Ipv6(v6)) => {
            check_ipv6(v6, policy, url)?;
            Ok(vec![SocketAddr::new(IpAddr::V6(v6), port)])
        }
        Some(Host::Domain(domain)) => {
            if let Ok(ip) = domain.parse::<IpAddr>() {
                check_ip(ip, policy, url)?;
                return Ok(vec![SocketAddr::new(ip, port)]);
            }

            if explicit_proxy || has_env_proxy_for_url(url) {
                return Ok(Vec::new());
            }

            let resolved: Vec<SocketAddr> = lookup_host((domain, port))
                .await
                .map_err(|err| ResearchError::SsrfBlocked {
                    url: url.to_string(),
                    reason: format!("DNS resolution failed for host '{domain}': {err}"),
                })?
                .collect();

            if resolved.is_empty() {
                return Err(ResearchError::SsrfBlocked {
                    url: url.to_string(),
                    reason: format!("DNS resolution returned no addresses for host '{domain}'"),
                });
            }

            for addr in &resolved {
                check_ip(addr.ip(), policy, url)?;
            }

            Ok(sort_addrs_ipv4_first(resolved))
        }
        None => Err(ResearchError::SsrfBlocked {
            url: url.to_string(),
            reason: "URL is missing a host".to_string(),
        }),
    }
}

fn validate_url_basics(url: &Url, policy: &SsrfPolicy) -> Result<()> {
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(ResearchError::SsrfBlocked {
            url: url.to_string(),
            reason: format!("disallowed URL scheme '{scheme}'"),
        });
    }

    if !url.username().is_empty() || url.password().is_some() {
        return Err(ResearchError::SsrfBlocked {
            url: url.to_string(),
            reason: "embedded URL credentials are not allowed".to_string(),
        });
    }

    let raw_host = url.host_str().unwrap_or("");
    if raw_host.is_empty() {
        return Err(ResearchError::SsrfBlocked {
            url: url.to_string(),
            reason: "empty host is not allowed".to_string(),
        });
    }

    let host = raw_host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return Err(ResearchError::SsrfBlocked {
            url: url.to_string(),
            reason: "empty host is not allowed".to_string(),
        });
    }

    if (host == "localhost" || host.ends_with(".localhost")) && !policy.allow_loopback {
        return Err(ResearchError::SsrfBlocked {
            url: url.to_string(),
            reason: format!("local hostname '{host}' is blocked"),
        });
    }

    if host == "local"
        || host.ends_with(".local")
        || host == "internal"
        || host.ends_with(".internal")
    {
        return Err(ResearchError::SsrfBlocked {
            url: url.to_string(),
            reason: format!("internal/local hostname '{host}' is blocked"),
        });
    }

    Ok(())
}

/// Checks whether a resolved or literal IP address is permitted by `policy`.
pub(crate) fn check_ip(ip: IpAddr, policy: &SsrfPolicy, url: &Url) -> Result<()> {
    match ip {
        IpAddr::V4(v4) => check_ipv4(v4, policy, url),
        IpAddr::V6(v6) => check_ipv6(v6, policy, url),
    }
}

fn check_ipv4(ip: Ipv4Addr, policy: &SsrfPolicy, url: &Url) -> Result<()> {
    let o = ip.octets();

    // 127.0.0.0/8 loopback
    if o[0] == 127 {
        if policy.allow_loopback {
            return Ok(());
        }
        return Err(blocked_ip(url, IpAddr::V4(ip), "loopback 127.0.0.0/8"));
    }

    let reason = if o[0] == 0 {
        Some("unspecified 0.0.0.0/8")
    } else if o[0] == 10 {
        Some("private 10.0.0.0/8")
    } else if o[0] == 100 && (o[1] & 0b1100_0000) == 64 {
        Some("carrier-grade NAT 100.64.0.0/10")
    } else if o[0] == 169 && o[1] == 254 {
        Some("link-local 169.254.0.0/16")
    } else if o[0] == 172 && (16..=31).contains(&o[1]) {
        Some("private 172.16.0.0/12")
    } else if o[0] == 192 && o[1] == 0 && o[2] == 0 {
        Some("IETF protocol assignment 192.0.0.0/24")
    } else if o[0] == 192 && o[1] == 0 && o[2] == 2 {
        Some("TEST-NET-1 192.0.2.0/24")
    } else if o[0] == 192 && o[1] == 168 {
        Some("private 192.168.0.0/16")
    } else if o[0] == 198 && (o[1] == 18 || o[1] == 19) {
        Some("benchmarking 198.18.0.0/15")
    } else if (o[0] & 0xf0) == 224 {
        Some("multicast 224.0.0.0/4")
    } else if (o[0] & 0xf0) == 240 {
        Some("reserved/broadcast 240.0.0.0/4")
    } else {
        None
    };

    if let Some(reason) = reason {
        return Err(blocked_ip(url, IpAddr::V4(ip), reason));
    }

    Ok(())
}

fn check_ipv6(ip: Ipv6Addr, policy: &SsrfPolicy, url: &Url) -> Result<()> {
    // Check IPv4-mapped IPv6 (::ffff:0:0/96) against IPv4 rules first.
    if let Some(v4) = ip.to_ipv4_mapped() {
        return check_ipv4(v4, policy, url);
    }

    if ip.is_unspecified() {
        return Err(blocked_ip(url, IpAddr::V6(ip), "unspecified ::"));
    }

    if ip.is_loopback() {
        if policy.allow_loopback {
            return Ok(());
        }
        return Err(blocked_ip(url, IpAddr::V6(ip), "loopback ::1"));
    }

    // Also guard legacy IPv4-compatible IPv6 (::a.b.c.d) just in case.
    let segs = ip.segments();
    if segs[0..6] == [0, 0, 0, 0, 0, 0] {
        let v4 = Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            (segs[6] & 0xff) as u8,
            (segs[7] >> 8) as u8,
            (segs[7] & 0xff) as u8,
        );
        return check_ipv4(v4, policy, url);
    }

    let seg0 = segs[0];
    if (seg0 & 0xfe00) == 0xfc00 {
        return Err(blocked_ip(url, IpAddr::V6(ip), "unique local fc00::/7"));
    }
    if (seg0 & 0xffc0) == 0xfe80 {
        return Err(blocked_ip(url, IpAddr::V6(ip), "link-local fe80::/10"));
    }
    if (seg0 & 0xff00) == 0xff00 {
        return Err(blocked_ip(url, IpAddr::V6(ip), "multicast ff00::/8"));
    }

    Ok(())
}

fn blocked_ip(url: &Url, ip: IpAddr, range: &str) -> ResearchError {
    ResearchError::SsrfBlocked {
        url: url.to_string(),
        reason: format!("IP {ip} falls within blocked range ({range})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn assert_blocked(raw: &str, policy: &SsrfPolicy) {
        let url = Url::parse(raw).expect("valid test URL");
        let res = validate_url_and_resolve(&url, policy).await;
        assert!(
            matches!(res, Err(ResearchError::SsrfBlocked { .. })),
            "expected SsrfBlocked for {raw}, got {res:?}"
        );
    }

    #[tokio::test]
    async fn blocks_private_loopback_link_local_and_reserved_ipv4() {
        let strict = SsrfPolicy::strict();
        for url in [
            "http://127.0.0.1/admin",
            "http://127.255.255.254:8080/",
            "http://0.0.0.0/",
            "http://10.0.0.1/",
            "http://100.64.0.1/",
            "http://100.127.255.254/",
            "http://169.254.169.254/latest/meta-data/",
            "http://172.16.0.1/",
            "http://172.31.255.254/",
            "http://192.0.0.1/",
            "http://192.0.2.1/",
            "http://192.168.1.1/",
            "http://198.18.0.1/",
            "http://198.19.255.254/",
            "http://224.0.0.1/",
            "http://240.0.0.1/",
            "http://255.255.255.255/",
        ] {
            assert_blocked(url, &strict).await;
        }
    }

    #[tokio::test]
    async fn blocks_ipv6_and_ipv4_mapped_ipv6() {
        let strict = SsrfPolicy::strict();
        for url in [
            "http://[::]/",
            "http://[::1]/",
            "http://[fc00::1]/",
            "http://[fd12:3456:789a::1]/",
            "http://[fe80::1]/",
            "http://[ff02::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:169.254.169.254]/",
            "http://[::ffff:10.0.0.1]/",
            "http://[::ffff:192.168.1.1]/",
        ] {
            assert_blocked(url, &strict).await;
        }
    }

    #[tokio::test]
    async fn blocks_schemes_credentials_and_local_hostnames() {
        let strict = SsrfPolicy::strict();
        for url in [
            "file:///etc/passwd",
            "ftp://example.com/file",
            "gopher://example.com/",
            "http://user:pass@93.184.216.34/",
            "https://token@93.184.216.34/",
            "http://localhost/",
            "http://api.localhost/",
            "http://printer.local/",
            "http://metadata.google.internal/",
        ] {
            assert_blocked(url, &strict).await;
        }
    }

    #[tokio::test]
    async fn allows_public_ip_and_testing_loopback_only_when_enabled() {
        let strict = SsrfPolicy::strict();
        let public_url = Url::parse("https://93.184.216.34/docs").expect("valid URL");
        let addrs = validate_url_and_resolve(&public_url, &strict)
            .await
            .expect("public IP allowed");
        assert_eq!(addrs, vec![SocketAddr::from(([93, 184, 216, 34], 443))]);

        let testing = SsrfPolicy::allow_loopback_for_testing();
        let loopback_url = Url::parse("http://127.0.0.1:8080/test").expect("valid URL");
        let addrs = validate_url_and_resolve(&loopback_url, &testing)
            .await
            .expect("loopback allowed in testing policy");
        assert_eq!(addrs, vec![SocketAddr::from(([127, 0, 0, 1], 8080))]);

        // Testing policy still blocks non-loopback private/metadata IPs.
        assert_blocked("http://169.254.169.254/latest/meta-data/", &testing).await;
        assert_blocked("http://10.0.0.1/", &testing).await;
        assert_blocked("http://service.internal/", &testing).await;
    }

    #[tokio::test]
    async fn unwraps_markdown_urls_before_parsing_and_validating() {
        let strict = SsrfPolicy::strict();
        let (url, addrs) = validate_raw_url_and_resolve(
            "[https://93.184.216.34/docs](https://93.184.216.34/docs).",
            &strict,
        )
        .await
        .expect("markdown-wrapped public URL should unwrap and validate");
        assert_eq!(url.as_str(), "https://93.184.216.34/docs");
        assert_eq!(addrs, vec![SocketAddr::from(([93, 184, 216, 34], 443))]);

        let err = validate_raw_url_and_resolve(
            "[http://127.0.0.1/secret](http://127.0.0.1/secret)",
            &strict,
        )
        .await;
        assert!(matches!(err, Err(ResearchError::SsrfBlocked { .. })));

        let err = validate_raw_url_and_resolve(
            "[file:///etc/passwd](file:///etc/passwd)",
            &strict,
        )
        .await;
        assert!(matches!(
            err,
            Err(ResearchError::SsrfBlocked { .. } | ResearchError::InvalidUrl(_))
        ));
    }

    #[tokio::test]
    async fn proxy_mode_skips_local_dns_while_still_blocking_unsafe_targets() {
        let strict = SsrfPolicy::strict();

        // Unresolvable hostname succeeds with empty pinned addr list when proxy is explicit.
        let non_existent = Url::parse("https://nonexistent.invalid-proxy-host.example/path")
            .expect("valid URL");
        let addrs = validate_url_and_resolve_with_proxy(&non_existent, &strict, true)
            .await
            .expect("proxy mode skips local DNS");
        assert!(addrs.is_empty());

        // Still blocks schemes, credentials, localhost, internal hosts, and private literal IPs.
        for blocked in [
            "file:///etc/passwd",
            "http://user:pass@example.com/",
            "http://localhost/",
            "http://service.internal/",
            "http://printer.local/",
            "http://127.0.0.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.5/",
            "http://[::1]/",
        ] {
            let url = Url::parse(blocked).expect("valid URL");
            let res = validate_url_and_resolve_with_proxy(&url, &strict, true).await;
            assert!(
                matches!(res, Err(ResearchError::SsrfBlocked { .. })),
                "expected SsrfBlocked in proxy mode for {blocked}, got {res:?}"
            );
        }
    }

    #[test]
    fn sort_addrs_ipv4_first_orders_resolved_addresses() {
        let v6: SocketAddr = "[2600:9000:2120::1]:443".parse().unwrap();
        let v4: SocketAddr = "99.84.41.67:443".parse().unwrap();
        let sorted = sort_addrs_ipv4_first(vec![v6, v4]);
        assert_eq!(sorted, vec![v4, v6]);
    }
}
