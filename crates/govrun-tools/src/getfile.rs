//! One governed download outside a tool call: the price file
//! (`govrun prices check`). The same egress rules as `fetch`: https
//! only, the name resolved once and pinned to a public address (the
//! shared [`govrun_core::netaddr`] table), no proxy, no redirect
//! followed, a size cap and a deadline. The request names the client as
//! `govrun/<version>` and carries nothing else about the user or the
//! machine; a conditional request (ETag, Last-Modified) lets an unchanged
//! file cost nothing.

use std::net::IpAddr;
use std::time::Duration;

use reqwest::Url;

use crate::tools::fetch::{pinned_client, read_capped, resolve_pinned};

/// The client name sent with the request.
pub const USER_AGENT: &str = concat!("govrun/", env!("CARGO_PKG_VERSION"));

/// One conditional GET.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub url: &'a str,
    /// The ETag of the copy on disk, sent as `If-None-Match`.
    pub etag: Option<&'a str>,
    /// Its Last-Modified, sent as `If-Modified-Since`.
    pub last_modified: Option<&'a str>,
}

/// What came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Got {
    Body {
        bytes: Vec<u8>,
        etag: Option<String>,
        last_modified: Option<String>,
    },
    /// 304: the copy on disk is current.
    NotModified,
}

/// Why nothing came back, as one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GetError {
    /// 404 or 410 from this host.
    NotFound(String),
    /// Refused before or instead of a request (the address, a redirect,
    /// the size).
    Refused(String),
    /// The network or the server failed.
    Failed(String),
}

impl std::fmt::Display for GetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GetError::NotFound(host) => write!(f, "no price file at {host}"),
            GetError::Refused(s) | GetError::Failed(s) => f.write_str(s),
        }
    }
}

/// Test seam (the `test-seams` feature, off in every build that ships):
/// names resolved to given addresses, and plain http to a loopback
/// address. Without the feature it has no fields and changes nothing.
#[derive(Debug, Clone, Default)]
pub struct Seam {
    #[cfg(feature = "test-seams")]
    #[doc(hidden)]
    pub resolve: Vec<(String, IpAddr)>,
    #[cfg(feature = "test-seams")]
    #[doc(hidden)]
    pub loopback_http: bool,
}

impl Seam {
    fn names(&self) -> &[(String, IpAddr)] {
        #[cfg(feature = "test-seams")]
        {
            &self.resolve
        }
        #[cfg(not(feature = "test-seams"))]
        {
            &[]
        }
    }

    fn loopback(&self) -> bool {
        #[cfg(feature = "test-seams")]
        {
            self.loopback_http
        }
        #[cfg(not(feature = "test-seams"))]
        {
            false
        }
    }
}

fn size_text(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{} MB", bytes / (1024 * 1024))
    } else {
        format!("{} KiB", bytes.div_ceil(1024))
    }
}

/// Downloads `req.url` under the rules above, reading at most `cap`
/// bytes within `timeout`.
pub async fn get_file(
    req: &Request<'_>,
    cap: usize,
    timeout: Duration,
    seam: &Seam,
) -> Result<Got, GetError> {
    let url = Url::parse(req.url.trim())
        .map_err(|_| GetError::Refused("the price file address is not a URL".into()))?;
    let loopback = seam.loopback();
    let scheme_ok = url.scheme() == "https" || (loopback && url.scheme() == "http");
    if !scheme_ok {
        return Err(GetError::Refused(
            "the price file is read over https only".into(),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(GetError::Refused(
            "the price file address must not carry a user name or password".into(),
        ));
    }
    let host = url
        .host_str()
        .unwrap_or("")
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if host.is_empty() {
        return Err(GetError::Refused(
            "the price file address has no host".into(),
        ));
    }
    let listed = move |ip: IpAddr| loopback && ip.is_loopback();
    let work = async {
        let pinned = resolve_pinned(&url, &host, &listed, seam.names())
            .await
            .map_err(|e| match e {
                crate::ToolError::EgressDenied(s) => GetError::Refused(s),
                other => GetError::Failed(other.to_string()),
            })?;
        let client =
            pinned_client(&host, pinned, timeout).map_err(|e| GetError::Failed(e.to_string()))?;
        let mut rb = client
            .get(url.clone())
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(e) = req.etag {
            rb = rb.header(reqwest::header::IF_NONE_MATCH, e);
        }
        if let Some(m) = req.last_modified {
            rb = rb.header(reqwest::header::IF_MODIFIED_SINCE, m);
        }
        let mut resp = rb
            .send()
            .await
            .map_err(|e| GetError::Failed(format!("{host}: {}", e.without_url())))?;
        let status = resp.status().as_u16();
        match status {
            304 => return Ok(Got::NotModified),
            404 | 410 => return Err(GetError::NotFound(host.clone())),
            300..=399 => {
                return Err(GetError::Refused(format!(
                    "{host} answered with a redirect; not followed"
                )));
            }
            200..=299 => {}
            s => return Err(GetError::Failed(format!("{host} answered {s}"))),
        }
        let too_big =
            || GetError::Refused(format!("the price file is larger than {}", size_text(cap)));
        if resp.content_length().is_some_and(|n| n > cap as u64) {
            return Err(too_big());
        }
        let header = |name: reqwest::header::HeaderName| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .filter(|v| v.len() <= 200)
                .map(str::to_string)
        };
        let etag = header(reqwest::header::ETAG);
        let last_modified = header(reqwest::header::LAST_MODIFIED);
        let (bytes, cut) = read_capped(&mut resp, cap)
            .await
            .map_err(|e| GetError::Failed(e.to_string()))?;
        if cut {
            return Err(too_big());
        }
        Ok(Got::Body {
            bytes,
            etag,
            last_modified,
        })
    };
    tokio::time::timeout(timeout, work).await.map_err(|_| {
        GetError::Failed(format!(
            "{host} timed out after {} s",
            timeout.as_secs().max(1)
        ))
    })?
}
