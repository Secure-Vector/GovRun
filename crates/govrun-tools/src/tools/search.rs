//! `search`: a web search through the provider the user config picks
//! (`[search]`; keyless unless a key or a provider is set). Each provider
//! is one small function with its request built in one place; the HTTP
//! goes through fetch's hardened path (resolved address pinned and
//! checked, no redirects, no proxy), 15 s and 256 KiB at most. Keys are
//! read from the environment at call time and sent only in a header:
//! never in the URL, the output, the summary or the audit.

use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use govrun_core::config::{SearchProvider, SearchSettings, is_loopback_host};
use govrun_provider::ToolSpec;
use reqwest::Url;
use serde::Deserialize;
use serde_json::Value;

use super::fetch::{html_to_text, pinned_client, read_capped, resolve_pinned};
use crate::{
    Fence, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome, parse,
};

/// Brave's web search endpoint.
pub const BRAVE_URL: &str = "https://api.search.brave.com/res/v1/web/search";
/// Tavily's search endpoint.
pub const TAVILY_URL: &str = "https://api.tavily.com/search";
/// DuckDuckGo's Instant Answer API.
pub const DDG_URL: &str = "https://api.duckduckgo.com/";
/// Wikipedia's (English) search API.
pub const WIKI_URL: &str = "https://en.wikipedia.org/w/api.php";

/// The wall-clock cap on one provider request.
pub const TIMEOUT: Duration = Duration::from_secs(15);
/// The most of a provider's answer read.
pub const RESPONSE_CAP: usize = 256 * 1024;
/// Results when the call names no count, and the most it may ask for.
pub const DEFAULT_COUNT: usize = 5;
pub const MAX_COUNT: usize = 10;
/// A snippet and a title are clipped to these many characters.
pub const SNIPPET_MAX: usize = 300;
pub const TITLE_MAX: usize = 200;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    query: String,
    count: Option<i64>,
}

/// One result as the model sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

pub struct SearchTool {
    settings: SearchSettings,
    /// Keyless only: the result starts with
    /// [`govrun_core::config::KEYLESS_SEARCH_LINE`] (off when a search MCP
    /// server is configured).
    keyless_note: bool,
    /// The provider's endpoints, in the order they are asked.
    bases: Vec<String>,
}

impl SearchTool {
    pub fn new(settings: SearchSettings) -> Self {
        let bases = match settings.provider {
            SearchProvider::Brave => vec![BRAVE_URL.to_string()],
            SearchProvider::Tavily => vec![TAVILY_URL.to_string()],
            SearchProvider::Keyless => vec![DDG_URL.to_string(), WIKI_URL.to_string()],
            SearchProvider::Searxng => vec![format!(
                "{}/search",
                settings.url.as_deref().unwrap_or("").trim_end_matches('/')
            )],
        };
        Self {
            settings,
            bases,
            keyless_note: true,
        }
    }

    /// No keyless line in the result: a search MCP server is configured.
    pub fn without_keyless_note(mut self) -> Self {
        self.keyless_note = false;
        self
    }

    /// Test seam: the endpoints to ask instead of the providers' own (a
    /// loopback fake). Nothing in the configuration reaches it.
    #[cfg(feature = "test-seams")]
    #[doc(hidden)]
    pub fn with_bases(mut self, bases: Vec<String>) -> Self {
        self.bases = bases;
        self
    }

    pub fn provider(&self) -> SearchProvider {
        self.settings.provider
    }

    /// The hosts queries go to, in the order asked.
    pub fn hosts(&self) -> Vec<String> {
        self.bases
            .iter()
            .filter_map(|b| govrun_core::config::url_host(b))
            .collect()
    }

    fn label(&self) -> String {
        format!(
            "{} ({})",
            self.settings.provider.name(),
            self.hosts().join(", ")
        )
    }
}

/// `count` as asked, clamped to 1..=10; 5 when not given.
pub fn clamp_count(count: Option<i64>) -> usize {
    match count {
        None => DEFAULT_COUNT,
        Some(n) => n.clamp(1, MAX_COUNT as i64) as usize,
    }
}

/// Text cut to `max` characters, with `…` when cut.
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{head}…")
}

/// HTML or plain text as one clean line: tags dropped, entities decoded,
/// whitespace runs one space, no control characters.
fn one_line(s: &str) -> String {
    let text = html_to_text(s);
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

/// A result from loose JSON fields; `None` without an http(s) URL.
fn hit(title: Option<&Value>, url: Option<&Value>, snippet: Option<&Value>) -> Option<Hit> {
    let url = url?.as_str()?.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return None;
    }
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(one_line).unwrap_or_default();
    Some(Hit {
        title: clip(&text(title), TITLE_MAX),
        url: clip(
            &url.chars().filter(|c| !c.is_control()).collect::<String>(),
            2000,
        ),
        snippet: clip(&text(snippet), SNIPPET_MAX),
    })
}

/// Brave: `web.results[]` with `title`, `url`, `description`.
pub fn parse_brave(v: &Value) -> Result<Vec<Hit>, ToolError> {
    let list = v
        .get("web")
        .and_then(|w| w.get("results"))
        .and_then(Value::as_array);
    match list {
        Some(list) => Ok(list
            .iter()
            .filter_map(|r| hit(r.get("title"), r.get("url"), r.get("description")))
            .collect()),
        // An answer with no web section has no web results.
        None if v.is_object() => Ok(Vec::new()),
        None => Err(malformed("brave")),
    }
}

/// Tavily and searxng: `results[]` with `title`, `url`, `content`.
pub fn parse_results(v: &Value, who: &str) -> Result<Vec<Hit>, ToolError> {
    let list = v
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed(who))?;
    Ok(list
        .iter()
        .filter_map(|r| hit(r.get("title"), r.get("url"), r.get("content")))
        .collect())
}

/// DuckDuckGo: the abstract as one result when it has text, then the
/// related topics that carry `Text` and `FirstURL` (group entries, which
/// hold only `Topics`, are skipped).
pub fn parse_ddg(v: &Value) -> Result<Vec<Hit>, ToolError> {
    if !v.is_object() {
        return Err(malformed("duckduckgo"));
    }
    let mut out = Vec::new();
    let abstract_text = v.get("AbstractText").and_then(Value::as_str).unwrap_or("");
    if !abstract_text.trim().is_empty()
        && let Some(h) = hit(
            v.get("Heading"),
            v.get("AbstractURL"),
            v.get("AbstractText"),
        )
    {
        out.push(h);
    }
    for t in v
        .get("RelatedTopics")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(text) = t.get("Text").and_then(Value::as_str) else {
            continue;
        };
        // The topic's name leads its text, before " - ".
        let title = text.split(" - ").next().unwrap_or(text);
        let title = Value::String(clip(title, 80));
        if let Some(h) = hit(Some(&title), t.get("FirstURL"), t.get("Text")) {
            out.push(h);
        }
    }
    Ok(out)
}

/// Wikipedia: `query.search[]` with `title`, `snippet` (HTML highlight
/// spans dropped) and `pageid`.
pub fn parse_wiki(v: &Value, base: &str) -> Result<Vec<Hit>, ToolError> {
    let list = v
        .get("query")
        .and_then(|q| q.get("search"))
        .and_then(Value::as_array)
        .ok_or_else(|| malformed("wikipedia"))?;
    // The article link on the same site as the API.
    let site = base.split("/w/api.php").next().unwrap_or(base);
    Ok(list
        .iter()
        .filter_map(|r| {
            let id = r.get("pageid").and_then(Value::as_u64)?;
            let url = Value::String(format!("{site}/?curid={id}"));
            hit(r.get("title"), Some(&url), r.get("snippet"))
        })
        .collect())
}

fn malformed(who: &str) -> ToolError {
    ToolError::Http(format!("{who}: the answer is not in the expected shape"))
}

/// One provider request.
struct Req {
    url: Url,
    /// A JSON body for POST; `None` for GET.
    body: Option<Value>,
    /// Headers that carry a key: sent marked sensitive.
    secret_headers: Vec<(&'static str, String)>,
}

/// Sends `req` through the hardened path and parses the JSON answer. A
/// loopback address is reached only when the endpoint names a loopback
/// host (a local searxng); every other private address is refused.
async fn send(req: Req, limits: &Limits) -> Result<Value, ToolError> {
    let host = req
        .url
        .host_str()
        .unwrap_or("")
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let local = is_loopback_host(&host);
    let listed = move |ip: IpAddr| local && ip.is_loopback();
    let work = async {
        let pinned = resolve_pinned(&req.url, &host, &listed, limits.resolve_seam()).await?;
        let client = pinned_client(&host, pinned, TIMEOUT)?;
        let mut rb = match &req.body {
            Some(body) => client
                .post(req.url.clone())
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(body).map_err(|e| ToolError::Http(e.to_string()))?),
            None => client.get(req.url.clone()),
        };
        rb = rb
            .header(
                reqwest::header::USER_AGENT,
                concat!("govrun/", env!("CARGO_PKG_VERSION"), " (search tool)"),
            )
            .header(reqwest::header::ACCEPT, "application/json");
        for (name, value) in &req.secret_headers {
            let mut v = reqwest::header::HeaderValue::from_str(value).map_err(|_| {
                ToolError::Unavailable("search: the key is not a valid header value".into())
            })?;
            v.set_sensitive(true);
            rb = rb.header(*name, v);
        }
        // The error text never carries the request (it may hold the key).
        let mut resp = rb
            .send()
            .await
            .map_err(|e| ToolError::Http(format!("{host}: {}", e.without_url())))?;
        let status = resp.status();
        if status.is_redirection() {
            return Err(ToolError::Http(format!(
                "{host} answered with a redirect; not followed"
            )));
        }
        if !status.is_success() {
            return Err(ToolError::Http(format!(
                "{host} answered {}",
                status.as_u16()
            )));
        }
        let (body, cut) = read_capped(&mut resp, RESPONSE_CAP).await?;
        if cut {
            return Err(ToolError::Http(format!(
                "{host}: the answer is over {} KiB",
                RESPONSE_CAP / 1024
            )));
        }
        serde_json::from_slice::<Value>(&body)
            .map_err(|_| ToolError::Http(format!("{host}: the answer is not JSON")))
    };
    tokio::time::timeout(TIMEOUT, work)
        .await
        .map_err(|_| ToolError::Timeout)?
}

fn url_with(base: &str, pairs: &[(&str, &str)]) -> Result<Url, ToolError> {
    Url::parse_with_params(base, pairs)
        .map_err(|e| ToolError::Unavailable(format!("search: bad endpoint {base}: {e}")))
}

async fn brave(
    base: &str,
    q: &str,
    n: usize,
    key: String,
    l: &Limits,
) -> Result<Vec<Hit>, ToolError> {
    let count = n.to_string();
    let req = Req {
        url: url_with(base, &[("q", q), ("count", &count)])?,
        body: None,
        secret_headers: vec![("X-Subscription-Token", key)],
    };
    parse_brave(&send(req, l).await?)
}

async fn tavily(
    base: &str,
    q: &str,
    n: usize,
    key: String,
    l: &Limits,
) -> Result<Vec<Hit>, ToolError> {
    let req = Req {
        url: url_with(base, &[])?,
        body: Some(serde_json::json!({ "query": q, "max_results": n })),
        secret_headers: vec![("Authorization", format!("Bearer {key}"))],
    };
    parse_results(&send(req, l).await?, "tavily")
}

async fn searxng(base: &str, q: &str, l: &Limits) -> Result<Vec<Hit>, ToolError> {
    let req = Req {
        url: url_with(base, &[("q", q), ("format", "json")])?,
        body: None,
        secret_headers: Vec::new(),
    };
    parse_results(&send(req, l).await?, "searxng")
}

async fn ddg(base: &str, q: &str, l: &Limits) -> Result<Vec<Hit>, ToolError> {
    let req = Req {
        url: url_with(
            base,
            &[
                ("q", q),
                ("format", "json"),
                ("no_html", "1"),
                ("skip_disambig", "1"),
            ],
        )?,
        body: None,
        secret_headers: Vec::new(),
    };
    parse_ddg(&send(req, l).await?)
}

async fn wiki(base: &str, q: &str, n: usize, l: &Limits) -> Result<Vec<Hit>, ToolError> {
    let limit = n.to_string();
    let req = Req {
        url: url_with(
            base,
            &[
                ("action", "query"),
                ("list", "search"),
                ("srsearch", q),
                ("srlimit", &limit),
                ("format", "json"),
            ],
        )?,
        body: None,
        secret_headers: Vec::new(),
    };
    parse_wiki(&send(req, l).await?, base)
}

/// `lists` joined in order, repeats of a URL dropped, at most `n`.
pub fn merge(lists: Vec<Vec<Hit>>, n: usize) -> Vec<Hit> {
    let mut out: Vec<Hit> = Vec::new();
    for h in lists.into_iter().flatten() {
        let key = h.url.trim_end_matches('/').to_ascii_lowercase();
        if out
            .iter()
            .any(|o| o.url.trim_end_matches('/').eq_ignore_ascii_case(&key))
        {
            continue;
        }
        out.push(h);
        if out.len() == n {
            break;
        }
    }
    out
}

/// The results as the model reads them.
pub fn render(provider: &str, query: &str, hits: &[Hit]) -> String {
    let q = clip(&one_line(query), 200);
    if hits.is_empty() {
        return format!("search · {provider} · no results for: {q}\n");
    }
    let mut out = format!("search · {provider} · {} results for: {q}\n", hits.len());
    for (i, h) in hits.iter().enumerate() {
        out.push_str(&format!("\n{}. {}\n   {}\n", i + 1, h.title, h.url));
        if !h.snippet.is_empty() {
            out.push_str(&format!("   {}\n", h.snippet));
        }
    }
    out
}

impl SearchTool {
    fn key(&self) -> Result<Option<String>, ToolError> {
        let Some(var) = self.settings.key_var() else {
            return Ok(None);
        };
        match std::env::var(&var) {
            Ok(k) if !k.trim().is_empty() => Ok(Some(k.trim().to_string())),
            _ => Err(ToolError::Unavailable(format!(
                "search: the {} key is not set; put it in the {var} environment variable (or set [search] provider = \"keyless\" in the user config)",
                self.settings.provider.name()
            ))),
        }
    }

    fn base(&self, i: usize) -> Result<&str, ToolError> {
        self.bases
            .get(i)
            .map(String::as_str)
            .ok_or_else(|| ToolError::Unavailable("search: no endpoint".into()))
    }
}

#[async_trait]
impl Tool for SearchTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::search(self.settings.provider.name())
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let input: Input = parse(call)?;
        let q = input.query.trim();
        if q.is_empty() {
            return Err(ToolError::BadInput("query is empty".into()));
        }
        // The summary is what the audit's started row carries: redacted.
        let (shown, _) = crate::secrets::redact(&clip(&one_line(q), 120));
        Ok(Intent {
            kind: ToolKind::Search,
            summary: format!("search {} · {shown}", self.label()),
            paths: Vec::new(),
            writes: false,
            network: self.hosts().into_iter().next(),
            shape: None,
        })
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: Input = parse(call)?;
        let q = input.query.trim().to_string();
        if q.is_empty() {
            return Err(ToolError::BadInput("query is empty".into()));
        }
        let n = clamp_count(input.count);
        let l = cx.limits;
        let hits = match self.settings.provider {
            SearchProvider::Brave => {
                let key = self.key()?.unwrap_or_default();
                brave(self.base(0)?, &q, n, key, l).await?
            }
            SearchProvider::Tavily => {
                let key = self.key()?.unwrap_or_default();
                tavily(self.base(0)?, &q, n, key, l).await?
            }
            SearchProvider::Searxng => searxng(self.base(0)?, &q, l).await?,
            SearchProvider::Keyless => {
                let (a, b) = tokio::join!(ddg(self.base(0)?, &q, l), wiki(self.base(1)?, &q, n, l));
                // One source failing leaves the other's results.
                let lists = match (a, b) {
                    (Err(ea), Err(eb)) => {
                        return Err(ToolError::Http(format!("both sources failed: {ea}; {eb}")));
                    }
                    (a, b) => vec![a.unwrap_or_default(), b.unwrap_or_default()],
                };
                merge(lists, n)
            }
        };
        let hits: Vec<Hit> = hits.into_iter().take(n).collect();
        let mut text = render(self.settings.provider.name(), &q, &hits);
        if self.settings.provider == SearchProvider::Keyless && self.keyless_note {
            text = format!("{}\n{text}", govrun_core::config::KEYLESS_SEARCH_LINE);
        }
        let (shown, _) = crate::secrets::redact(&clip(&one_line(&q), 120));
        Ok(ToolOutcome::new(
            text,
            format!("search {} · {} results · {shown}", self.label(), hits.len()),
        ))
    }
}
