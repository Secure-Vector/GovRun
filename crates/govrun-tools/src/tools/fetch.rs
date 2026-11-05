//! `fetch`: GET from a host on `[egress] allow` or one the session's site
//! grants let through, pinned to a resolved public address, redirects
//! followed only to allowlisted hosts, body capped, HTML reduced to text.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use regex::Regex;
use reqwest::Url;
use serde::Deserialize;

use crate::fence::WebGrants;
use crate::{
    Fence, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome, parse,
};

/// Redirect hops followed at most; the next one is refused.
pub const MAX_REDIRECTS: usize = 5;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    url: String,
    max_bytes: Option<usize>,
}

pub struct FetchTool {
    limits: Arc<Limits>,
}

impl FetchTool {
    pub fn new(limits: Arc<Limits>) -> Self {
        Self { limits }
    }
}

fn parse_url(s: &str) -> Result<(Url, String), ToolError> {
    let url = Url::parse(s).map_err(|e| ToolError::BadInput(format!("bad url: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ToolError::BadInput(format!(
            "only http and https are fetched, not {}",
            url.scheme()
        )));
    }
    let host = url
        .host_str()
        .ok_or_else(|| ToolError::BadInput("url has no host".into()))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    Ok((url, host))
}

/// Exact match, or `*.suffix` matching any subdomain of `suffix`.
pub fn host_allowed(host: &str, allow: &[String]) -> bool {
    let host = host.to_ascii_lowercase();
    allow.iter().any(|a| {
        let a = a.trim().to_ascii_lowercase();
        match a.strip_prefix("*.") {
            Some(suffix) => host.ends_with(&format!(".{suffix}")),
            None => host == a,
        }
    })
}

/// Loopback, private, link-local, shared, unspecified, multicast and
/// documentation ranges: never reached unless the user's own list names
/// the IP itself.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.is_unspecified()
                || v.is_broadcast()
                || v.is_multicast()
                || v.is_documentation()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && (o[1] & 0xfe) == 18)
                || o[0] >= 240
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return is_private(IpAddr::V4(v4));
            }
            let s = v.segments();
            let embedded = |hi: u16, lo: u16| {
                std::net::Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8)
            };
            // NAT64 well-known prefix 64:ff9b::/96: the last 32 bits are IPv4.
            if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                return is_private(IpAddr::V4(embedded(s[6], s[7])));
            }
            // NAT64 local-use prefix 64:ff9b:1::/48 (RFC 8215): never public.
            if s[0] == 0x64 && s[1] == 0xff9b && s[2] == 1 {
                return true;
            }
            // Teredo 2001::/32: server IPv4 in bits 32..64, client IPv4
            // (bit-inverted) in the last 32 bits.
            if s[0] == 0x2001 && s[1] == 0 {
                return is_private(IpAddr::V4(embedded(s[2], s[3])))
                    || is_private(IpAddr::V4(embedded(!s[6], !s[7])));
            }
            // 6to4 2002::/16: bits 16..48 are IPv4.
            if s[0] == 0x2002 {
                return is_private(IpAddr::V4(embedded(s[1], s[2])));
            }
            // IPv4-compatible ::a.b.c.d (deprecated), other than :: and ::1.
            if s[..6] == [0; 6] && !v.is_loopback() && !v.is_unspecified() {
                return is_private(IpAddr::V4(embedded(s[6], s[7])));
            }
            v.is_loopback()
                || v.is_unspecified()
                || v.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] & 0xffc0) == 0xfec0
                || (s[0] == 0x2001 && s[1] == 0x0db8)
        }
    }
}

/// A redirect may not leave https for plain http.
pub fn redirect_allowed(from: &Url, to: &Url) -> bool {
    !(from.scheme() == "https" && to.scheme() == "http")
}

/// True when `host` may be fetched by name: on the user's `[egress]
/// allow`, open or granted this session, or a private address the
/// user's list names literally. A host only on the repository's list is
/// not enough: the repository never relaxes the user's `[web]` setting
/// and never unlocks a private, loopback, link-local or metadata address.
pub fn name_allowed(host: &str, limits: &Limits, web: &WebGrants) -> bool {
    if host_allowed(host, &limits.user_allow) || web.allows(host) {
        return true;
    }
    host.parse::<IpAddr>()
        .is_ok_and(|ip| is_private(ip) && ip_listed(ip, limits))
}

/// True when `ip` is written literally on the user's allow list. The
/// repository's list is never consulted: a cloned repository cannot open
/// a private address.
fn ip_listed(ip: IpAddr, limits: &Limits) -> bool {
    limits
        .user_allow
        .iter()
        .any(|a| a.trim().parse::<IpAddr>() == Ok(ip))
}

/// True when a redirect from `from` may go on to `to`: the same host (or
/// it with or without a leading `www.`), a host on the user's allow list,
/// any public host while the web is open, or a host granted this session.
/// The target is still vetted in full before it is reached.
pub fn hop_allowed(from: &str, to: &str, limits: &Limits, web: &WebGrants) -> bool {
    let bare = |h: &str| h.strip_prefix("www.").unwrap_or(h).to_string();
    from == to
        || bare(from) == bare(to)
        || host_allowed(to, &limits.user_allow)
        || web.is_open()
        || web.granted(to)
}

/// The refusal for a URL that may not leave (length, user name or
/// password, a secret as written or percent-decoded), checked on the
/// first URL and on every hop.
fn check_url(url: &Url) -> Result<(), ToolError> {
    match govrun_core::weburl::url_refusal(url.as_str()) {
        Some(why) => Err(ToolError::EgressDenied(why)),
        None => Ok(()),
    }
}

/// A redirect target as a refusal names it: scheme, host (and port) and
/// path only, never the query; sanitised, redacted, at most 100
/// characters.
pub fn shown_target(url: &Url) -> String {
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let raw = format!(
        "{}://{}{port}{}",
        url.scheme(),
        url.host_str().unwrap_or(""),
        url.path()
    );
    let clean: String = raw.chars().filter(|c| !c.is_control()).collect();
    let (clean, _) = crate::secrets::redact(&clean);
    if clean.chars().count() > 100 {
        let head: String = clean.chars().take(99).collect();
        format!("{head}…")
    } else {
        clean
    }
}

/// Resolves `host` (the test seam first, else the system resolver) to an
/// address that is public or that `listed` lets through. `None` for an IP
/// literal (nothing to pin). Shared by fetch and search.
pub(crate) async fn resolve_pinned(
    url: &Url,
    host: &str,
    listed: &(dyn Fn(IpAddr) -> bool + Sync),
    overrides: &[(String, IpAddr)],
) -> Result<Option<SocketAddr>, ToolError> {
    let port = url.port_or_known_default().unwrap_or(80);
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_private(ip) && !listed(ip) {
            return Err(ToolError::EgressDenied(format!(
                "{host} is a private address"
            )));
        }
        return Ok(None);
    }
    let seam: Vec<SocketAddr> = overrides
        .iter()
        .filter(|(h, _)| h.eq_ignore_ascii_case(host))
        .map(|(_, ip)| SocketAddr::new(*ip, port))
        .collect();
    let addrs: Vec<SocketAddr> = if seam.is_empty() {
        tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| ToolError::Http(format!("cannot resolve {host}: {e}")))?
            .collect()
    } else {
        seam
    };
    let Some(addr) = addrs.iter().find(|a| !is_private(a.ip()) || listed(a.ip())) else {
        return Err(ToolError::EgressDenied(format!(
            "{host} resolves only to private addresses"
        )));
    };
    Ok(Some(*addr))
}

/// A client that follows no redirect, uses no proxy, times out connecting
/// after `timeout`, and reaches `host` only at `pinned` when given.
pub(crate) fn pinned_client(
    host: &str,
    pinned: Option<SocketAddr>,
    timeout: std::time::Duration,
) -> Result<reqwest::Client, ToolError> {
    let mut b = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(timeout);
    if let Some(addr) = pinned {
        b = b.resolve(host, addr);
    }
    b.build().map_err(|e| ToolError::Http(e.to_string()))
}

/// The body, read until `cap` bytes; `true` when it was cut there.
pub(crate) async fn read_capped(
    resp: &mut reqwest::Response,
    cap: usize,
) -> Result<(Vec<u8>, bool), ToolError> {
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| ToolError::Http(e.to_string()))?
    {
        let room = cap - body.len();
        if chunk.len() > room {
            body.extend_from_slice(&chunk[..room]);
            return Ok((body, true));
        }
        body.extend_from_slice(&chunk);
    }
    Ok((body, false))
}

/// A URL as a refusal names it: no control characters, redacted, at most
/// 200 characters.
pub fn shown_url(url: &str) -> String {
    let clean: String = url.chars().filter(|c| !c.is_control()).collect();
    let (clean, _) = crate::secrets::redact(&clean);
    if clean.chars().count() > 200 {
        let head: String = clean.chars().take(199).collect();
        format!("{head}…")
    } else {
        clean
    }
}

static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(script|style|noscript|template)\b.*?</(script|style|noscript|template)\s*>")
        .expect("script pattern")
});
static UNCLOSED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(script|style|noscript|template)\b.*\z").expect("unclosed pattern")
});
static COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").expect("comment pattern"));
static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)</?(br|p|div|li|ul|ol|h[1-6]|tr|table|section|article|header|footer|pre|blockquote)\b[^>]*>")
        .expect("block pattern")
});
static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]*>").expect("tag pattern"));
static SPACES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[ \t\r\f]+").expect("space pattern"));

/// HTML to readable text: scripts, styles and comments dropped, block tags
/// become line breaks, other tags vanish, common entities decoded, blank
/// runs collapsed.
pub fn html_to_text(html: &str) -> String {
    let s = SCRIPT.replace_all(html, " ");
    let s = UNCLOSED.replace_all(&s, " ");
    let s = COMMENT.replace_all(&s, " ");
    let s = BLOCK.replace_all(&s, "\n");
    let s = TAG.replace_all(&s, " ");
    let s = s
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    let mut out = String::new();
    let mut blank = true;
    for line in s.lines() {
        let line = SPACES.replace_all(line, " ");
        let line = line.trim();
        if line.is_empty() {
            if !blank {
                out.push('\n');
                blank = true;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
        blank = false;
    }
    out.trim_end().to_string()
}

/// Valid UTF-8 prefix of a byte buffer cut at an arbitrary point.
fn utf8_prefix(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(e) if e.error_len().is_none() => {
            String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned()
        }
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

#[async_trait]
impl Tool for FetchTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::fetch(&self.limits)
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let input: Input = parse(call)?;
        let (url, host) = parse_url(&input.url)?;
        Ok(Intent {
            kind: ToolKind::Fetch,
            summary: format!("fetch {url}"),
            paths: Vec::new(),
            writes: false,
            network: Some(host),
            shape: None,
        })
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: Input = parse(call)?;
        let limits = cx.limits;
        let cap = input
            .max_bytes
            .unwrap_or(limits.fetch_max_bytes)
            .min(limits.fetch_max_bytes);
        let web = cx.fence.web();
        let work = async {
            let (mut url, mut host) = parse_url(&input.url)?;
            // Credentials in the URL never leave (the floor refuses them
            // first; this holds when a tool runs without the gate).
            if !url.username().is_empty() || url.password().is_some() {
                return Err(ToolError::EgressDenied(
                    "the URL carries a user name or password".into(),
                ));
            }
            let named = cx
                .intent
                .map(|i| i.network.as_deref() == Some(host.as_str()));
            if named == Some(false) {
                return Err(ToolError::EgressDenied(format!(
                    "{host} differs from the host the intent named"
                )));
            }
            check_url(&url)?;
            if !name_allowed(&host, limits, web) {
                return Err(ToolError::EgressDenied(host.clone()));
            }
            let listed = |ip: IpAddr| ip_listed(ip, limits);
            let mut hops: Vec<(String, u16)> = Vec::new();
            loop {
                // Every hop: a public (or literally listed) address,
                // resolved once and pinned.
                let pinned = resolve_pinned(&url, &host, &listed, limits.resolve_seam()).await?;
                let client = pinned_client(&host, pinned, limits.fetch_timeout)?;
                let mut resp = client
                    .get(url.clone())
                    .send()
                    .await
                    .map_err(|e| ToolError::Http(e.to_string()))?;
                let status = resp.status();
                if status.is_redirection() {
                    if hops.len() >= MAX_REDIRECTS {
                        return Err(ToolError::EgressDenied(format!(
                            "{host}: more than {MAX_REDIRECTS} redirects; not followed"
                        )));
                    }
                    let loc = resp
                        .headers()
                        .get(reqwest::header::LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(|| ToolError::Http("redirect without location".into()))?;
                    let next = url
                        .join(loc)
                        .map_err(|e| ToolError::Http(format!("bad redirect: {e}")))?;
                    if !redirect_allowed(&url, &next) {
                        return Err(ToolError::EgressDenied(format!(
                            "{host}: redirect from https to http refused"
                        )));
                    }
                    check_url(&next)?;
                    let (next, next_host) = parse_url(next.as_str())?;
                    // Any other target is named so the model can fetch it
                    // itself (through the gate, which asks when it must).
                    if !hop_allowed(&host, &next_host, limits, web) {
                        return Err(ToolError::EgressDenied(format!(
                            "{host} redirects to {}: not followed; fetch that URL to read it",
                            shown_target(&next)
                        )));
                    }
                    hops.push((
                        next_host.clone(),
                        next.port_or_known_default().unwrap_or(80),
                    ));
                    (url, host) = (next, next_host);
                    continue;
                }
                let ctype = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let (body, truncated) = read_capped(&mut resp, cap).await?;
                return Ok((url, status, ctype, body, truncated, hops));
            }
        };
        let (url, status, ctype, body, truncated, hops) =
            tokio::time::timeout(limits.fetch_timeout, work)
                .await
                .map_err(|_| ToolError::Timeout)??;
        let raw = utf8_prefix(&body);
        let head: String = raw
            .trim_start()
            .chars()
            .take(15)
            .collect::<String>()
            .to_ascii_lowercase();
        let is_html = ctype.contains("html")
            || head.starts_with("<!doctype html")
            || head.starts_with("<html");
        let content = if is_html { html_to_text(&raw) } else { raw };
        let mut text = format!(
            "{url}\nstatus: {}\ncontent-type: {}\n\n{content}\n",
            status.as_u16(),
            if ctype.is_empty() { "unknown" } else { &ctype }
        );
        if truncated {
            text.push_str(&format!("[… body stopped at {cap} bytes]\n"));
        }
        let host = url.host_str().unwrap_or("").to_string();
        let mut out = ToolOutcome::new(
            text,
            format!(
                "fetch {host} → {} {}, {} bytes ({url})",
                status.as_u16(),
                if ctype.is_empty() { "unknown" } else { &ctype },
                body.len()
            ),
        );
        out.redirects = hops;
        Ok(out)
    }
}
