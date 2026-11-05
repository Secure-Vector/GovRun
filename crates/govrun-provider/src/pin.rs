//! Pins a provider's base URL to the host its catalog entry names: a key
//! goes only to that host, a loopback host, or a host the user's own
//! config lists in `[egress].allow`, and only over https unless the host
//! is loopback. A repository's policy file never widens this list.

use govrun_core::Config;

use crate::transport::strip_url_credentials;
use crate::types::ProviderError;

/// The hosts, beyond the catalog's own and loopback, that a provider key
/// may reach: the user config's `[egress].allow` and nothing else. It is
/// built only from [`govrun_core::Config`], so a hostile repository's
/// `.govrun/policy.toml` cannot add a host where the key would go.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserEgressAllow(Vec<String>);

impl UserEgressAllow {
    /// No extra hosts: the catalog's host and loopback only.
    pub fn none() -> Self {
        Self::default()
    }

    /// `[egress].allow` from the user config.
    pub fn from_config(cfg: &Config) -> Self {
        Self(cfg.egress.allow.clone())
    }

    /// `[egress].allow` from the user config on disk; none when it is
    /// missing or unreadable.
    pub fn load() -> Self {
        Config::load()
            .map(|c| Self::from_config(&c))
            .unwrap_or_default()
    }

    /// The listed hosts: exact names or `*.suffix`.
    pub fn hosts(&self) -> &[String] {
        &self.0
    }
}

/// The host of `url`, lower-cased, when it parses as a URL with a host.
pub fn url_host(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Whether `url`'s host is this machine (`localhost`, `127.0.0.0/8`,
/// `::1`). A URL that does not parse is not.
pub fn is_loopback_url(url: &str) -> bool {
    url_host(url).is_some_and(|h| govrun_floor::provider_host_allowed(&h, "", &[]))
}

/// `b` with the proxy rule for a client that reaches `url`: a loopback
/// server is reached directly, never through `HTTP_PROXY`, `HTTPS_PROXY`
/// or `ALL_PROXY` from the environment, so a prompt or a key for a
/// server on this machine never leaves it. A remote provider keeps the
/// environment's proxies.
pub fn proxy_rule(b: reqwest::ClientBuilder, url: &str) -> reqwest::ClientBuilder {
    if is_loopback_url(url) {
        b.no_proxy()
    } else {
        b
    }
}

/// `Ok` when `base_url`'s host is `catalog_base_url`'s host, a loopback
/// host, or in the user config's `[egress].allow`, and its scheme is
/// https unless the host is loopback. Otherwise `provider host <h> is not
/// the catalog's host and not in [egress].allow`, or a refusal naming the
/// scheme. An empty `catalog_base_url` (Ollama) leaves only loopback and
/// the allow list.
pub fn check_provider_host(
    base_url: &str,
    catalog_base_url: &str,
    allow: &UserEgressAllow,
) -> Result<(), ProviderError> {
    check_host(base_url, catalog_base_url, allow, true)
}

/// [`check_provider_host`] for an OpenAI-compatible model the catalog
/// lists (DeepSeek, Mistral, Groq, ...): the known host is that bundled
/// entry's own `base_url`, never one from the user config, so a key for
/// `model_id` reaches only its provider's host, a loopback host, or a host
/// in the user config's `[egress].allow`; https unless loopback. A model
/// the bundled catalog does not give a base URL leaves only loopback and
/// the allow list.
pub fn check_catalog_host(
    base_url: &str,
    model_id: &str,
    allow: &UserEgressAllow,
) -> Result<(), ProviderError> {
    let bundled = crate::catalog::Catalog::bundled();
    let known = bundled
        .get(model_id)
        .and_then(|m| m.base_url.as_deref())
        .unwrap_or("");
    check_host(base_url, known, allow, true)
}

/// [`check_catalog_host`] for a decision model (`[[decision]]`): the known
/// host is the bundled decision row's endpoint (OpenAI's API host for an
/// OpenAI row), never one from the user config; https unless loopback; no
/// other host unless the user config's `[egress].allow` lists it. A
/// decision id may also name an LLM (`gpt-6-luna`); the decision row is
/// the one that counts here.
pub fn check_decision_host(
    base_url: &str,
    model_id: &str,
    allow: &UserEgressAllow,
) -> Result<(), ProviderError> {
    let bundled = crate::catalog::Catalog::bundled();
    let known = bundled
        .decision(model_id)
        .map(|d| d.catalog_base().to_string())
        .unwrap_or_default();
    check_host(base_url, &known, allow, true)
}

/// [`check_provider_host`] with the https rule optional: Ollama sends no
/// key, so an allowed LAN host may serve it over plain http.
pub(crate) fn check_host(
    base_url: &str,
    catalog_base_url: &str,
    allow: &UserEgressAllow,
    https_only: bool,
) -> Result<(), ProviderError> {
    let parsed = reqwest::Url::parse(base_url.trim()).ok();
    let Some(host) = url_host(base_url) else {
        return Err(ProviderError::BadRequest(format!(
            "bad base URL `{}`",
            shown(base_url)
        )));
    };
    let catalog = url_host(catalog_base_url).unwrap_or_default();
    if !govrun_floor::provider_host_allowed(&host, &catalog, allow.hosts()) {
        return Err(ProviderError::BadRequest(format!(
            "provider host {host} is not the catalog's host and not in [egress].allow"
        )));
    }
    let scheme = parsed.map(|u| u.scheme().to_ascii_lowercase());
    let loopback = govrun_floor::provider_host_allowed(&host, "", &[]);
    if https_only && !loopback && scheme.as_deref() != Some("https") {
        return Err(ProviderError::BadRequest(format!(
            "provider host {host} must be reached over https (plain http is for loopback only)"
        )));
    }
    Ok(())
}

/// A base URL as an error may show it: credentials dropped from the
/// authority and every secret pattern redacted across the whole string.
fn shown(url: &str) -> String {
    shown_url(url)
}

/// A base URL as GovRun prints it anywhere (errors, `govrun models
/// --json`): credentials dropped from the authority and every secret
/// pattern redacted.
pub fn shown_url(url: &str) -> String {
    govrun_core::secrets::redact(&strip_url_credentials(url)).0
}

// ------------------------------------------------------------------ bedrock

/// True for an AWS region name as Bedrock's endpoints use it
/// (`us-east-1`, `eu-central-2`, `us-gov-west-1`): lower-case letter
/// groups joined by `-`, ending in a number. Anything else is refused
/// before it is built into a host name.
pub fn valid_region(region: &str) -> bool {
    let parts: Vec<&str> = region.split('-').collect();
    region.len() <= 32
        && parts.len() >= 3
        && parts[..parts.len() - 1]
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase()))
        && parts
            .last()
            .is_some_and(|n| !n.is_empty() && n.len() <= 2 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The Bedrock runtime host for `region`: `bedrock-runtime.<region>.
/// amazonaws.com`, the family's catalog host. `None` for a region name
/// [`valid_region`] refuses.
pub fn bedrock_host(region: &str) -> Option<String> {
    valid_region(region).then(|| format!("bedrock-runtime.{region}.amazonaws.com"))
}

/// The hosts the AWS credential chain may reach for `region`, beyond the
/// runtime host: SSO (`oidc.<region>`, `portal.sso.<region>`) and STS
/// (`sts.<region>`), all under `amazonaws.com`, and the SSO hosts of the
/// profile's `sso_region` when it names another region; plus the EC2 instance
/// metadata service (`169.254.169.254`, `fd00:ec2::254`) only when
/// `imds` is on. They carry the credential handshake, never code or a
/// prompt.
pub fn bedrock_credential_hosts(region: &str, sso_region: Option<&str>, imds: bool) -> Vec<String> {
    let mut hosts = Vec::new();
    if valid_region(region) {
        hosts.push(format!("oidc.{region}.amazonaws.com"));
        hosts.push(format!("portal.sso.{region}.amazonaws.com"));
        hosts.push(format!("sts.{region}.amazonaws.com"));
    }
    // The profile's (or its sso-session's) `sso_region`, when it is a
    // region name and differs: the SSO handshake goes there.
    if let Some(sso) = sso_region.filter(|r| valid_region(r) && *r != region) {
        hosts.push(format!("oidc.{sso}.amazonaws.com"));
        hosts.push(format!("portal.sso.{sso}.amazonaws.com"));
    }
    if imds {
        hosts.push("169.254.169.254".to_string());
        hosts.push("fd00:ec2::254".to_string());
    }
    hosts
}

/// [`check_provider_host`] for a Bedrock endpoint: `endpoint_url`'s host
/// must be the computed runtime host for `region`, loopback, or in the
/// user config's `[egress].allow` (a VPC endpoint is listed there), over
/// https unless loopback.
pub fn check_bedrock_endpoint(
    endpoint_url: &str,
    region: &str,
    allow: &UserEgressAllow,
) -> Result<(), ProviderError> {
    let Some(host) = bedrock_host(region) else {
        return Err(ProviderError::BadRequest(format!(
            "bad AWS region `{}`",
            shown(region)
        )));
    };
    check_host(endpoint_url, &format!("https://{host}"), allow, true)
}

/// The Bedrock control-plane host for `region`: `bedrock.<region>.
/// amazonaws.com`. Only the availability check and `govrun models --live`
/// reach it; the model call's gate never allows it. `None` for a region
/// name [`valid_region`] refuses.
pub fn bedrock_control_host(region: &str) -> Option<String> {
    valid_region(region).then(|| format!("bedrock.{region}.amazonaws.com"))
}

/// [`check_bedrock_endpoint`] for the control plane: `endpoint_url`'s host
/// must be the control-plane host for `region`, loopback, or in the user
/// config's `[egress].allow`, over https unless loopback. The runtime host
/// is not this call's host.
pub fn check_bedrock_control_endpoint(
    endpoint_url: &str,
    region: &str,
    allow: &UserEgressAllow,
) -> Result<(), ProviderError> {
    let Some(host) = bedrock_control_host(region) else {
        return Err(ProviderError::BadRequest(format!(
            "bad AWS region `{}`",
            shown(region)
        )));
    };
    check_host(endpoint_url, &format!("https://{host}"), allow, true)
}

/// Whether one request of the Bedrock provider (the model call or a
/// credential handshake) may go to `host`: the runtime host for `region`,
/// the credential hosts ([`bedrock_credential_hosts`]), loopback, or a
/// host in the user config's `[egress].allow`. Every request the AWS SDK
/// sends passes this check first; anything else is refused unsent.
pub fn bedrock_request_allowed(
    host: &str,
    region: &str,
    sso_region: Option<&str>,
    imds: bool,
    allow: &UserEgressAllow,
) -> bool {
    // An invalid region computes no runtime host: loopback and the allow
    // list only.
    let runtime = bedrock_host(region).unwrap_or_default();
    if govrun_floor::provider_host_allowed(host, &runtime, allow.hosts()) {
        return true;
    }
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    bedrock_credential_hosts(region, sso_region, imds).contains(&h)
}
