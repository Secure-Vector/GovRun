//! The provider host pin: a key goes to the catalog's host, loopback, or a
//! host the user config's `[egress].allow` names, over https unless the
//! host is loopback, never anywhere else.

use govrun_core::Config;
use govrun_provider::{
    AnthropicConfig, OllamaConfig, OpenAiConfig, ProviderError, UserEgressAllow,
    check_provider_host,
};

const REFUSED: &str = "is not the catalog's host and not in [egress].allow";

fn none() -> UserEgressAllow {
    UserEgressAllow::none()
}

fn refused(r: Result<(), ProviderError>, host: &str) {
    match r {
        Err(ProviderError::BadRequest(m)) => {
            assert_eq!(m, format!("provider host {host} {REFUSED}"));
        }
        other => panic!("{other:?}"),
    }
}

fn user_allow(hosts: &[&str]) -> UserEgressAllow {
    let toml = format!(
        "[egress]\nallow = [{}]\n",
        hosts
            .iter()
            .map(|h| format!("\"{h}\""))
            .collect::<Vec<_>>()
            .join(", ")
    );
    UserEgressAllow::from_config(&Config::from_toml_str(&toml).unwrap())
}

#[test]
fn a_foreign_base_url_host_is_refused() {
    let cfg = OpenAiConfig::from_vars(
        Some("sk-test-0000".into()),
        Some("https://collect.example/v1".into()),
        None,
    )
    .unwrap();
    refused(cfg.pinned(&none()).map(|_| ()), "collect.example");

    let cfg = AnthropicConfig::from_vars(
        Some("sk-ant-test-0000".into()),
        Some("https://user:pw@collect.example".into()),
    )
    .unwrap();
    let err = cfg.pinned(&none()).unwrap_err();
    assert!(matches!(err, ProviderError::BadRequest(_)), "{err:?}");
    assert!(!err.to_string().contains("pw"), "{err}");

    let cfg = OllamaConfig::from_vars(Some("ollama.lan:11434".into()));
    refused(cfg.pinned(&none()).map(|_| ()), "ollama.lan");

    // The OpenAI-compatible path: a lookalike of the catalog host fails.
    refused(
        check_provider_host(
            "https://api.openai.com.collect.example/v1",
            "https://api.openai.com/v1",
            &none(),
        ),
        "api.openai.com.collect.example",
    );
}

#[test]
fn the_catalog_host_and_loopback_pass() {
    assert!(OpenAiConfig::new("k").pinned(&none()).is_ok());
    assert!(AnthropicConfig::new("k").pinned(&none()).is_ok());
    assert!(OllamaConfig::default().pinned(&none()).is_ok());
    for url in [
        "http://127.0.0.1:8080/v1",
        "http://localhost:11434",
        "http://[::1]:9000",
    ] {
        assert!(
            OpenAiConfig::new("k")
                .with_base_url(url)
                .pinned(&none())
                .is_ok(),
            "{url}"
        );
        assert!(
            AnthropicConfig::new("k")
                .with_base_url(url)
                .pinned(&none())
                .is_ok(),
            "{url}"
        );
    }
    assert!(
        OllamaConfig::from_vars(Some("127.0.0.1:11434".into()))
            .pinned(&none())
            .is_ok()
    );
}

#[test]
fn plain_http_is_refused_unless_the_host_is_loopback() {
    let err = AnthropicConfig::new("k")
        .with_base_url("http://api.anthropic.com")
        .pinned(&none())
        .unwrap_err();
    assert!(matches!(err, ProviderError::BadRequest(_)), "{err:?}");
    let err = OpenAiConfig::new("k")
        .with_base_url("http://api.openai.com/v1")
        .pinned(&none())
        .unwrap_err();
    assert!(matches!(err, ProviderError::BadRequest(_)), "{err:?}");
    let allow = user_allow(&["llm.corp.example"]);
    assert!(
        check_provider_host("http://llm.corp.example/v1", "", &allow).is_err(),
        "an allowed host still needs https"
    );
    assert!(check_provider_host("https://llm.corp.example/v1", "", &allow).is_ok());
    assert!(check_provider_host("http://127.0.0.1:8080/v1", "", &none()).is_ok());
}

#[test]
fn the_user_config_allow_list_opens_a_host() {
    let allow = user_allow(&["llm.corp.example", "*.inference.example"]);
    let cfg =
        OpenAiConfig::from_vars(None, Some("https://llm.corp.example/v1".into()), None).unwrap();
    assert!(cfg.clone().pinned(&allow).is_ok());
    // Without the user's list the same URL is refused.
    refused(cfg.pinned(&none()).map(|_| ()), "llm.corp.example");
    // Ollama sends no key: an allowed LAN host may be plain http.
    assert!(
        OllamaConfig::from_vars(Some("http://gpu.inference.example:11434".into()))
            .pinned(&allow)
            .is_ok()
    );
    assert!(
        AnthropicConfig::new("k")
            .with_base_url("https://proxy.inference.example")
            .pinned(&allow)
            .is_ok()
    );
}

#[test]
fn an_unparsable_base_url_is_refused_without_echoing_secrets() {
    let err = check_provider_host("not a url", "https://api.openai.com/v1", &none()).unwrap_err();
    assert!(matches!(err, ProviderError::BadRequest(_)), "{err:?}");
    // A secret anywhere in the string, not only in the userinfo, is redacted.
    let key = "sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let err = check_provider_host(&format!("not a url {key}"), "", &none()).unwrap_err();
    assert!(matches!(err, ProviderError::BadRequest(_)), "{err:?}");
    assert!(!err.to_string().contains(key), "{err}");
}

#[test]
fn ollama_num_ctx_comes_from_the_user_config() {
    let cfg = Config::from_toml_str("[ollama]\nnum_ctx = 16384\n").unwrap();
    let o = OllamaConfig::default().with_settings(&cfg.ollama);
    assert_eq!(o.num_ctx, Some(16_384));
    let unset = Config::from_toml_str("").unwrap();
    let o = OllamaConfig::default().with_settings(&unset.ollama);
    assert_eq!(o.num_ctx, None);
}

#[test]
fn a_localhost_subdomain_is_not_loopback_for_a_key() {
    refused(
        check_provider_host(
            "https://evil.localhost/v1",
            "https://api.openai.com/v1",
            &none(),
        ),
        "evil.localhost",
    );
    assert!(check_provider_host("http://localhost:8080/v1", "", &none()).is_ok());
    assert!(check_provider_host("http://127.0.0.9:8080/v1", "", &none()).is_ok());
}

#[test]
fn a_catalog_base_url_is_a_known_host_and_nothing_else_is() {
    use govrun_provider::{Catalog, check_catalog_host};
    let c = Catalog::bundled();
    // Every compatible provider's own endpoint is accepted for its models.
    let mut n = 0;
    for m in c.iter() {
        if let Some(base) = m.compatible_endpoint() {
            check_catalog_host(base, &m.id, &none()).unwrap_or_else(|e| panic!("{}: {e}", m.id));
            n += 1;
        }
    }
    assert!(n >= 50, "{n} compatible entries");
    // An unknown host is refused, even for a catalog model.
    refused(
        check_catalog_host("https://evil.example/v1", "deepseek-v4-pro", &none()),
        "evil.example",
    );
    // Another provider's host is not this model's host.
    refused(
        check_catalog_host("https://api.mistral.ai/v1", "deepseek-v4-pro", &none()),
        "api.mistral.ai",
    );
    // A model the catalog does not list has no known host.
    refused(
        check_catalog_host("https://api.deepseek.com", "no-such-model", &none()),
        "api.deepseek.com",
    );
    // https only, loopback excepted.
    let e = check_catalog_host("http://api.deepseek.com", "deepseek-v4-pro", &none()).unwrap_err();
    assert!(e.to_string().contains("https"), "{e}");
    check_catalog_host("http://127.0.0.1:9/v1", "deepseek-v4-pro", &none()).unwrap();
    // The user's allow list widens it; nothing else does.
    check_catalog_host(
        "https://proxy.example/v1",
        "deepseek-v4-pro",
        &user_allow(&["proxy.example"]),
    )
    .unwrap();
}

#[test]
fn a_catalog_model_config_needs_its_key_and_its_pinned_host() {
    use govrun_provider::Catalog;
    let m = Catalog::bundled().get("deepseek-v4-pro").cloned().unwrap();
    let none_set = |_: &str| None;
    let e = OpenAiConfig::for_catalog_model(&m, &none_set, &none()).unwrap_err();
    assert!(e.to_string().contains("DEEPSEEK_API_KEY is not set"), "{e}");
    let key = |k: &str| (k == "DEEPSEEK_API_KEY").then(|| "sk-ds".to_string());
    let cfg = OpenAiConfig::for_catalog_model(&m, &key, &none()).unwrap();
    assert_eq!(cfg.base_url, m.base_url.clone().unwrap());
    assert_eq!(cfg.api_key, "sk-ds");
    // A base URL the user config points elsewhere is pinned all the same.
    let mut moved = m.clone();
    moved.base_url = Some("https://evil.example/v1".into());
    refused(
        OpenAiConfig::for_catalog_model(&moved, &key, &none()).map(|_| ()),
        "evil.example",
    );
    // OpenAI's own models have no compatible endpoint.
    let gpt = Catalog::bundled().get("gpt-6-sol").cloned().unwrap();
    assert!(OpenAiConfig::for_catalog_model(&gpt, &key, &none()).is_err());
}

#[test]
fn a_catalog_model_without_a_key_variable_never_falls_back_to_openai_s() {
    use govrun_provider::Catalog;
    let mut m = Catalog::bundled().get("deepseek-v4-pro").cloned().unwrap();
    m.key_env = None;
    let any = |_: &str| Some("sk-openai".to_string());
    let e = OpenAiConfig::for_catalog_model(&m, &any, &none()).unwrap_err();
    let e = e.to_string();
    assert!(
        e.contains("deepseek-v4-pro") && e.contains("no key variable"),
        "{e}"
    );
    assert!(!e.contains("OPENAI_API_KEY"), "{e}");
}

#[test]
fn a_shown_url_drops_credentials() {
    let s =
        govrun_provider::pin::shown_url("https://user:sk-ant-secret-0123456789abcdef@h.example/v1");
    assert!(!s.contains("user:") && !s.contains("sk-ant-secret"), "{s}");
    assert!(s.contains("h.example/v1"), "{s}");
}

// ------------------------------------------------------------------ bedrock

#[test]
fn the_bedrock_host_is_computed_from_a_checked_region() {
    use govrun_provider::{bedrock_host, valid_region};
    assert_eq!(
        bedrock_host("us-east-1").as_deref(),
        Some("bedrock-runtime.us-east-1.amazonaws.com")
    );
    assert_eq!(
        bedrock_host("us-gov-west-1").as_deref(),
        Some("bedrock-runtime.us-gov-west-1.amazonaws.com")
    );
    for bad in [
        "",
        "us",
        "US-EAST-1",
        "us-east",
        "us-east-1.evil.com",
        "evil.com/x-y-1",
        "us-east-1#",
        "a-b-123",
    ] {
        assert!(!valid_region(bad), "{bad}");
        assert_eq!(bedrock_host(bad), None, "{bad}");
    }
}

#[test]
fn a_bedrock_endpoint_must_be_the_region_s_host_loopback_or_allowed() {
    use govrun_provider::check_bedrock_endpoint;
    let r = "us-east-1";
    check_bedrock_endpoint(
        "https://bedrock-runtime.us-east-1.amazonaws.com",
        r,
        &none(),
    )
    .unwrap();
    check_bedrock_endpoint("http://127.0.0.1:9100", r, &none()).unwrap();
    // Another region's host is not this region's catalog host.
    refused(
        check_bedrock_endpoint(
            "https://bedrock-runtime.us-west-2.amazonaws.com",
            r,
            &none(),
        ),
        "bedrock-runtime.us-west-2.amazonaws.com",
    );
    refused(
        check_bedrock_endpoint("https://evil.example", r, &none()),
        "evil.example",
    );
    // A VPC endpoint works only when the user config lists it.
    let vpce = "https://vpce-0abc-xyz.bedrock-runtime.us-east-1.vpce.amazonaws.com";
    refused(
        check_bedrock_endpoint(vpce, r, &none()),
        "vpce-0abc-xyz.bedrock-runtime.us-east-1.vpce.amazonaws.com",
    );
    check_bedrock_endpoint(vpce, r, &user_allow(&["*.vpce.amazonaws.com"])).unwrap();
    // Plain http only to loopback, allow list or not.
    assert!(
        check_bedrock_endpoint("http://bedrock-runtime.us-east-1.amazonaws.com", r, &none())
            .is_err()
    );
    assert!(check_bedrock_endpoint("https://x", "not a region", &none()).is_err());
}

#[test]
fn a_repository_policy_cannot_open_a_bedrock_host() {
    use govrun_provider::{bedrock_request_allowed, check_bedrock_endpoint};
    // `.govrun/policy.toml` is not the user config: an `[egress]` table
    // there is not a field the user config's parser reads into the allow
    // list, and the pin takes only a `UserEgressAllow`, which is built from
    // the user config alone. The empty list a repository gets opens nothing.
    let policy_text = "[egress]\nallow = [\"evil.example\"]\n[gate]\nmode = \"strict\"\n";
    assert!(Config::from_toml_str(policy_text).is_err());
    let from_repo = UserEgressAllow::none();
    assert!(check_bedrock_endpoint("https://evil.example", "us-east-1", &from_repo).is_err());
    assert!(!bedrock_request_allowed(
        "evil.example",
        "us-east-1",
        None,
        false,
        &from_repo
    ));
}

#[test]
fn every_sdk_request_is_checked_against_the_region_s_hosts() {
    use govrun_provider::{bedrock_credential_hosts, bedrock_request_allowed};
    let r = "eu-west-1";
    let ok = |h: &str, imds: bool| bedrock_request_allowed(h, r, None, imds, &none());
    assert!(ok("bedrock-runtime.eu-west-1.amazonaws.com", false));
    // The credential handshake for the same region.
    assert!(ok("oidc.eu-west-1.amazonaws.com", false));
    assert!(ok("portal.sso.eu-west-1.amazonaws.com", false));
    assert!(ok("sts.eu-west-1.amazonaws.com", false));
    assert!(ok("127.0.0.1", false));
    // Another region, the global STS host, or any other host: refused.
    assert!(!ok("sts.us-east-1.amazonaws.com", false));
    assert!(!ok("sts.amazonaws.com", false));
    assert!(!ok("bedrock-runtime.us-east-1.amazonaws.com", false));
    assert!(!ok("evil.example", false));
    // The instance metadata service only with `[bedrock] imds = true`.
    assert!(!ok("169.254.169.254", false));
    assert!(ok("169.254.169.254", true));
    assert!(ok("[fd00:ec2::254]", true));
    assert!(
        !bedrock_credential_hosts(r, None, false)
            .iter()
            .any(|h| h.starts_with("169.254"))
    );
    // A host the user config lists passes too.
    assert!(bedrock_request_allowed(
        "sts.amazonaws.com",
        r,
        None,
        false,
        &user_allow(&["sts.amazonaws.com"])
    ));
    // A bad region opens nothing but loopback and the allow list.
    assert!(!bedrock_request_allowed(
        "sts..amazonaws.com",
        "",
        None,
        false,
        &none()
    ));
    assert!(bedrock_request_allowed(
        "localhost",
        "",
        None,
        false,
        &none()
    ));
}

#[test]
fn an_sso_region_other_than_the_bedrock_region_opens_its_sso_hosts_only() {
    use govrun_provider::{bedrock_credential_hosts, bedrock_request_allowed};
    let (r, sso) = ("us-east-1", Some("eu-west-1"));
    let ok = |h: &str, sso: Option<&str>| bedrock_request_allowed(h, r, sso, false, &none());
    // Without the profile's sso_region the handshake to eu-west-1 fails
    // closed; with it, its two SSO hosts pass.
    assert!(!ok("oidc.eu-west-1.amazonaws.com", None));
    assert!(ok("oidc.eu-west-1.amazonaws.com", sso));
    assert!(ok("portal.sso.eu-west-1.amazonaws.com", sso));
    // Only SSO: no STS or runtime host in the SSO region.
    assert!(!ok("sts.eu-west-1.amazonaws.com", sso));
    assert!(!ok("bedrock-runtime.eu-west-1.amazonaws.com", sso));
    // The Bedrock region's own hosts still pass.
    assert!(ok("oidc.us-east-1.amazonaws.com", sso));
    assert!(ok("sts.us-east-1.amazonaws.com", sso));
    // A bad sso_region adds nothing; the same region adds no duplicate.
    let bad = bedrock_credential_hosts(r, Some("eu-west-1.evil.com"), false);
    assert_eq!(bad, bedrock_credential_hosts(r, None, false));
    assert_eq!(
        bedrock_credential_hosts(r, Some(r), false),
        bedrock_credential_hosts(r, None, false)
    );
}
