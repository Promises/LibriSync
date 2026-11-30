//! Where a request really came from, and where the server lives: the URL base, trusted
//! reverse proxies, and the client address and scheme behind them.
//!
//! `X-Forwarded-For` / `X-Real-IP` / `X-Forwarded-Proto` / `X-Forwarded-Host` are
//! honoured **only** when the TCP peer is in `LIBRISYNC_TRUSTED_PROXIES`; from anyone
//! else they are ignored, because any client can send them. The client address is then
//! the right-most `X-Forwarded-For` entry that is not itself a trusted proxy (the
//! left-most entries are whatever the client claimed).

use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{bail, Context, Result};
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Uri};
use axum::middleware::Next;
use axum::response::Response;

use crate::state::AppState;

/// Normalise `LIBRISYNC_URL_BASE`: `""` (served at the root) or `/a/b` — a leading
/// slash, no trailing slash, and only unreserved URL characters in each segment, so it
/// can be put into HTML and cookie attributes without escaping.
pub fn normalize_url_base(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    for segment in trimmed.split('/') {
        let ok = !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b));
        if !ok {
            bail!("LIBRISYNC_URL_BASE must be a path like /librisync (letters, digits, '-', '.', '_', '~'), not {raw:?}");
        }
    }
    Ok(format!("/{trimmed}"))
}

/// Normalise an external URL (`general.externalUrl`, `LIBRISYNC_APPLICATION_URL`): an
/// absolute http(s) URL with a host, without credentials, query or fragment, and
/// without a trailing slash. Blank means "not set".
pub fn normalize_external_url(raw: &str) -> Result<Option<String>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let url = url::Url::parse(raw).map_err(|_| "must be an absolute URL such as https://example.com/librisync".to_string())?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("must start with http:// or https://".into());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("must name a host".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("must not contain a user name or password".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("must not have a query (?…) or fragment (#…)".into());
    }
    Ok(Some(url.as_str().trim_end_matches('/').to_string()))
}

/// An IP network (`10.0.0.0/8`, `::1/128`, or a bare address).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl Cidr {
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        let (addr, prefix) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = addr
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse()
            .with_context(|| format!("{s:?} is not an IP address or CIDR range"))?;
        let addr = addr.to_canonical();
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(p) => p.parse::<u8>().ok().filter(|p| *p <= max).with_context(|| format!("{s:?} has an invalid prefix length"))?,
            None => max,
        };
        Ok(Self { addr, prefix })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip.to_canonical()) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(self.prefix)).unwrap_or(0);
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX.checked_shl(128 - u32::from(self.prefix)).unwrap_or(0);
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

/// `LIBRISYNC_TRUSTED_PROXIES`: a comma (or space) separated list of addresses and CIDR
/// ranges. Empty trusts nobody.
#[derive(Debug, Clone, Default)]
pub struct TrustedProxies(Vec<Cidr>);

impl TrustedProxies {
    pub fn parse(s: &str) -> Result<Self> {
        s.split([',', ' ', '\t', '\n'])
            .filter(|p| !p.trim().is_empty())
            .map(Cidr::parse)
            .collect::<Result<Vec<_>>>()
            .map(Self)
            .context("LIBRISYNC_TRUSTED_PROXIES")
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        self.0.iter().any(|c| c.contains(ip))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Display for TrustedProxies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let list: Vec<String> = self.0.iter().map(|c| format!("{}/{}", c.addr, c.prefix)).collect();
        f.write_str(&list.join(", "))
    }
}

/// The caller, as far as can be trusted. Inserted into every request by
/// [`client_info`]; extract it in a handler with `client: Client`.
#[derive(Debug, Clone, Default)]
pub struct Client {
    /// The client's address: the TCP peer, or the forwarded address when the peer is a
    /// trusted proxy. `None` without connect info (tests).
    pub ip: Option<IpAddr>,
    /// The request arrived over HTTPS (a trusted proxy's `X-Forwarded-Proto: https`).
    pub https: bool,
    /// `X-Forwarded-Proto` from a trusted proxy (`http` / `https`).
    pub forwarded_proto: Option<String>,
    /// `X-Forwarded-Host` from a trusted proxy (with `X-Forwarded-Port` folded in).
    pub forwarded_host: Option<String>,
}

impl Client {
    /// The address for log lines: `203.0.113.9`, or `unknown`.
    pub fn ip_str(&self) -> String {
        self.ip.map_or_else(|| "unknown".to_string(), |i| i.to_string())
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Client {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(parts.extensions.get::<Client>().cloned().unwrap_or_default())
    }
}

/// Whether the "forwarded headers from an untrusted peer" warning was logged.
#[derive(Default)]
pub struct ForwardWarning(AtomicBool);

fn header_values<'a>(headers: &'a HeaderMap, name: &str) -> impl Iterator<Item = &'a str> {
    headers.get_all(name).iter().filter_map(|v| v.to_str().ok())
}

/// The first comma-separated value of a header (proxies may append).
fn first_value(headers: &HeaderMap, name: &str) -> Option<String> {
    header_values(headers, name)
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .find(|v| !v.is_empty())
        .map(str::to_string)
}

/// The last comma-separated value: the one the nearest (trusted) proxy wrote.
fn last_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let all: Vec<&str> = header_values(headers, name).flat_map(|v| v.split(',')).map(str::trim).collect();
    all.into_iter().rev().find(|v| !v.is_empty()).map(str::to_string)
}

/// An address as proxies write it: `1.2.3.4`, `1.2.3.4:567`, `::1`, `[::1]:567`.
fn parse_forwarded_ip(s: &str) -> Option<IpAddr> {
    let s = s.trim().trim_matches('"');
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Some(ip.to_canonical());
    }
    if let Ok(sa) = s.parse::<SocketAddr>() {
        return Some(sa.ip().to_canonical());
    }
    s.strip_prefix('[').and_then(|r| r.strip_suffix(']')).and_then(|r| r.parse::<Ipv6Addr>().ok()).map(IpAddr::V6)
}

/// Does the request carry any forwarding header?
fn has_forwarding_headers(headers: &HeaderMap) -> bool {
    ["x-forwarded-for", "x-real-ip", "x-forwarded-proto", "x-forwarded-host", "forwarded"]
        .iter()
        .any(|h| headers.contains_key(*h))
}

/// Work out the [`Client`] of a request from its TCP peer and, if the peer is trusted,
/// its forwarding headers.
pub fn resolve(peer: Option<IpAddr>, headers: &HeaderMap, trusted: &TrustedProxies) -> Client {
    let peer = peer.map(|p| p.to_canonical());
    let Some(peer_ip) = peer.filter(|p| trusted.contains(*p)) else {
        return Client { ip: peer, ..Default::default() };
    };

    // Walk X-Forwarded-For from the right, past our own proxies. The first address that
    // isn't one is the client; anything left of it was written by the client itself.
    let chain: Vec<&str> = header_values(headers, "x-forwarded-for").flat_map(|v| v.split(',')).map(str::trim).collect();
    let mut client = peer_ip;
    if chain.iter().any(|e| !e.is_empty()) {
        for entry in chain.iter().rev().filter(|e| !e.is_empty()) {
            match parse_forwarded_ip(entry) {
                Some(ip) if trusted.contains(ip) => client = ip,
                Some(ip) => {
                    client = ip;
                    break;
                }
                // Garbage ("unknown", a forged value): the hop that wrote it is all we know.
                None => break,
            }
        }
    } else if let Some(ip) = first_value(headers, "x-real-ip").as_deref().and_then(parse_forwarded_ip) {
        client = ip;
    }

    let forwarded_proto = last_value(headers, "x-forwarded-proto")
        .map(|p| p.to_ascii_lowercase())
        .filter(|p| p == "http" || p == "https");
    let forwarded_host = last_value(headers, "x-forwarded-host").map(|h| {
        let proto = forwarded_proto.as_deref().unwrap_or("http");
        let default_port = if proto == "https" { "443" } else { "80" };
        // A proxy on a non-default port may send the port separately.
        let has_port = h.rsplit_once(':').is_some_and(|(_, p)| !p.contains(']'));
        match last_value(headers, "x-forwarded-port") {
            Some(port) if !has_port && port.bytes().all(|b| b.is_ascii_digit()) && port != default_port => format!("{h}:{port}"),
            _ => h,
        }
    });
    Client { ip: Some(client), https: forwarded_proto.as_deref() == Some("https"), forwarded_proto, forwarded_host }
}

/// Middleware: attach the [`Client`] to the request. Logs once if a peer that isn't
/// trusted sends forwarding headers (a reverse proxy that should be in
/// `LIBRISYNC_TRUSTED_PROXIES`).
pub async fn client_info(State(app): State<AppState>, mut req: Request, next: Next) -> Response {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip());
    let client = resolve(peer, req.headers(), &app.cfg.trusted_proxies);
    if let Some(peer) = peer {
        let trusted = app.cfg.trusted_proxies.contains(peer);
        if !trusted && has_forwarding_headers(req.headers()) && !app.forward_warning.0.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "A request from {peer} carries X-Forwarded-* headers, which are ignored because {peer} is not a trusted \
                 proxy. If LibriSync runs behind a reverse proxy, set LIBRISYNC_TRUSTED_PROXIES={peer} (or its network) \
                 so client addresses and HTTPS are recognised."
            );
        }
    }
    req.extensions_mut().insert(client);
    next.run(req).await
}

/// Strip the URL base from a request path: `Some("/rest")` for `<base>` or `<base>/rest`,
/// `None` for anything outside it.
pub fn strip_base<'a>(base: &str, path: &'a str) -> Option<&'a str> {
    if base.is_empty() {
        return Some(path);
    }
    let rest = path.strip_prefix(base)?;
    if rest.is_empty() {
        Some("/")
    } else if rest.starts_with('/') {
        Some(rest)
    } else {
        None
    }
}

/// `uri` with its path replaced (query kept).
pub fn with_path(uri: &Uri, path: &str) -> Option<Uri> {
    let pq = match uri.query() {
        Some(q) => format!("{path}?{q}"),
        None => path.to_string(),
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(pq.parse().ok()?);
    Uri::from_parts(parts).ok()
}

/// Headers on every response: no MIME sniffing, no framing (clickjacking), and no
/// referrer leaking to other sites (it can contain a book id or a pairing link).
pub async fn security_headers(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("referrer-policy", HeaderValue::from_static("same-origin"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    if !h.contains_key("content-security-policy") {
        h.insert("content-security-policy", HeaderValue::from_static("frame-ancestors 'none'"));
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_base_is_normalised() {
        assert_eq!(normalize_url_base("").unwrap(), "");
        assert_eq!(normalize_url_base(" / ").unwrap(), "");
        assert_eq!(normalize_url_base("librisync").unwrap(), "/librisync");
        assert_eq!(normalize_url_base("/librisync/").unwrap(), "/librisync");
        assert_eq!(normalize_url_base("/apps/libri-sync_2").unwrap(), "/apps/libri-sync_2");
        for bad in ["/a//b", "/a/../b", "/a b", "/a?x", "/<script>", "/a\"b"] {
            assert!(normalize_url_base(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn external_urls_are_validated_and_normalised() {
        let n = normalize_external_url;
        assert_eq!(n("  "), Ok(None));
        assert_eq!(n("https://example.com/librisync/").unwrap().as_deref(), Some("https://example.com/librisync"));
        assert_eq!(n("http://192.168.1.5:8383").unwrap().as_deref(), Some("http://192.168.1.5:8383"));
        assert_eq!(n("HTTPS://Example.COM/").unwrap().as_deref(), Some("https://example.com"));
        for bad in ["example.com", "ftp://example.com", "https://u:p@example.com", "https://example.com/?a=1", "https://example.com/#x", "/librisync"] {
            assert!(n(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn cidrs_match() {
        let c = Cidr::parse("172.16.0.0/12").unwrap();
        assert!(c.contains("172.17.0.1".parse().unwrap()));
        assert!(!c.contains("172.32.0.1".parse().unwrap()));
        assert!(c.contains("::ffff:172.17.0.1".parse().unwrap()), "IPv4-mapped IPv6 peers match IPv4 ranges");
        let one = Cidr::parse("10.0.0.5").unwrap();
        assert!(one.contains("10.0.0.5".parse().unwrap()) && !one.contains("10.0.0.6".parse().unwrap()));
        let v6 = Cidr::parse("fd00::/8").unwrap();
        assert!(v6.contains("fd12::1".parse().unwrap()) && !v6.contains("fe80::1".parse().unwrap()));
        assert!(Cidr::parse("0.0.0.0/0").unwrap().contains("8.8.8.8".parse().unwrap()));
        assert!(Cidr::parse("10.0.0.0/33").is_err());
        assert!(Cidr::parse("nope").is_err());
        let list = TrustedProxies::parse("127.0.0.1, 172.16.0.0/12 ::1").unwrap();
        assert!(list.contains("::1".parse().unwrap()) && list.contains("127.0.0.1".parse().unwrap()));
        assert!(TrustedProxies::parse("").unwrap().is_empty());
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(), v.parse().unwrap());
        }
        h
    }

    #[test]
    fn forwarded_headers_count_only_from_a_trusted_peer() {
        let trusted = TrustedProxies::parse("172.18.0.0/16").unwrap();
        let h = headers(&[
            ("x-forwarded-for", "6.6.6.6, 203.0.113.9"),
            ("x-forwarded-proto", "https"),
            ("x-forwarded-host", "books.example.com"),
        ]);

        // From the proxy: the right-most untrusted entry is the client.
        let c = resolve(Some("172.18.0.2".parse().unwrap()), &h, &trusted);
        assert_eq!(c.ip, Some("203.0.113.9".parse().unwrap()));
        assert!(c.https);
        assert_eq!(c.forwarded_host.as_deref(), Some("books.example.com"));

        // Straight from the internet: all of it is ignored.
        let c = resolve(Some("198.51.100.7".parse().unwrap()), &h, &trusted);
        assert_eq!(c.ip, Some("198.51.100.7".parse().unwrap()));
        assert!(!c.https && c.forwarded_host.is_none() && c.forwarded_proto.is_none());

        // Nobody is trusted by default.
        let c = resolve(Some("172.18.0.2".parse().unwrap()), &h, &TrustedProxies::default());
        assert_eq!(c.ip, Some("172.18.0.2".parse().unwrap()));
    }

    #[test]
    fn the_forwarded_chain_skips_trusted_hops_and_stops_at_garbage() {
        let trusted = TrustedProxies::parse("10.0.0.0/8").unwrap();
        let peer = Some("10.0.0.1".parse().unwrap());
        let c = resolve(peer, &headers(&[("x-forwarded-for", "1.1.1.1"), ("x-forwarded-for", "203.0.113.9, 10.0.0.7")]), &trusted);
        assert_eq!(c.ip, Some("203.0.113.9".parse().unwrap()), "several headers form one list");
        let c = resolve(peer, &headers(&[("x-forwarded-for", "203.0.113.9:4711")]), &trusted);
        assert_eq!(c.ip, Some("203.0.113.9".parse().unwrap()));
        let c = resolve(peer, &headers(&[("x-forwarded-for", "[2001:db8::1]:443")]), &trusted);
        assert_eq!(c.ip, Some("2001:db8::1".parse().unwrap()));
        let c = resolve(peer, &headers(&[("x-forwarded-for", "203.0.113.9, unknown, 10.0.0.7")]), &trusted);
        assert_eq!(c.ip, Some("10.0.0.7".parse().unwrap()), "an unparseable hop ends the walk at the last proxy");
        let c = resolve(peer, &headers(&[("x-forwarded-for", "10.0.0.9, 10.0.0.7")]), &trusted);
        assert_eq!(c.ip, Some("10.0.0.9".parse().unwrap()), "all proxies: the left-most");
        let c = resolve(peer, &headers(&[("x-real-ip", "203.0.113.4")]), &trusted);
        assert_eq!(c.ip, Some("203.0.113.4".parse().unwrap()), "X-Real-IP without X-Forwarded-For");
        let c = resolve(peer, &HeaderMap::new(), &trusted);
        assert_eq!(c.ip, peer);
        let c = resolve(peer, &headers(&[("x-forwarded-proto", "https"), ("x-forwarded-host", "b.example"), ("x-forwarded-port", "8443")]), &trusted);
        assert_eq!(c.forwarded_host.as_deref(), Some("b.example:8443"));
        let c = resolve(peer, &headers(&[("x-forwarded-proto", "javascript")]), &trusted);
        assert!(c.forwarded_proto.is_none() && !c.https);
    }

    #[test]
    fn the_base_is_stripped_on_segment_boundaries() {
        assert_eq!(strip_base("", "/x"), Some("/x"));
        assert_eq!(strip_base("/librisync", "/librisync"), Some("/"));
        assert_eq!(strip_base("/librisync", "/librisync/"), Some("/"));
        assert_eq!(strip_base("/librisync", "/librisync/api/v1/books"), Some("/api/v1/books"));
        assert_eq!(strip_base("/librisync", "/librisyncx"), None);
        assert_eq!(strip_base("/librisync", "/"), None);
        assert_eq!(strip_base("/librisync", "/api/v1/books"), None);
        let uri: Uri = "/librisync/api/v1/events?apikey=k".parse().unwrap();
        assert_eq!(with_path(&uri, "/api/v1/events").unwrap().to_string(), "/api/v1/events?apikey=k");
    }
}
