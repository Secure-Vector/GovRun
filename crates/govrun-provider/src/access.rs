//! Bedrock model access, checked when a model is picked.
//!
//! A Bedrock model the account has not enabled answers its first call with
//! an access error. A pick asks the control plane first
//! (`GetFoundationModelAvailability` for the base model id, one signed
//! call with a 2 s cap; see `bedrock::ControlPlane` with the cargo feature
//! `bedrock`) and says what to do in the console instead. This module holds
//! the parts that need no network: the answer's shape, its words, the
//! session cache, and the `govrun models --live` table.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;

use crate::catalog::{BedrockFamily, Catalog, ProviderKind, bedrock_base_id};

/// The cap on one availability check, credentials included.
pub const ACCESS_CHECK_TIMEOUT: Duration = Duration::from_secs(2);

/// The control-plane endpoint override, as the AWS SDKs name it for the
/// `bedrock` service (`AWS_ENDPOINT_URL_BEDROCK`); pinned like the runtime's.
pub const CONTROL_ENDPOINT_ENV: &str = "AWS_ENDPOINT_URL_BEDROCK";

/// The card's title words, and the first part of its console line.
pub const NOT_ENABLED: &str = "not enabled for your account";

/// The muted notice when the credentials may not call the check.
pub const NO_PERMISSION_NOTICE: &str =
    "access check skipped: no bedrock:GetFoundationModelAvailability permission";

/// What the availability check found for one model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// Agreement, authorization, entitlement and region all available.
    Available,
    /// Anything else the check answered: the vendor to enable and where.
    NotAvailable { vendor: String, region: String },
    /// The credentials may not call `GetFoundationModelAvailability`.
    NoPermission,
    /// No answer (timeout, no credentials, a network or service error):
    /// the pick goes on, and the call's own error says the rest.
    Unknown(String),
}

/// `not enabled for your account · Bedrock console, Model access, enable
/// <vendor> models in <region>`.
pub fn console_line(vendor: &str, region: &str) -> String {
    format!("{NOT_ENABLED} · {}", console_steps(vendor, region))
}

/// `Bedrock console, Model access, enable <vendor> models in <region>`.
pub fn console_steps(vendor: &str, region: &str) -> String {
    format!("Bedrock console, Model access, enable {vendor} models in {region}")
}

/// The vendor the console names for a Bedrock id (`Anthropic`, `OpenAI`,
/// `Amazon`); `Bedrock` for an id outside the three families.
pub fn vendor_of(id: &str) -> &'static str {
    BedrockFamily::of_id(id).map_or("Bedrock", BedrockFamily::vendor)
}

/// What a `GetFoundationModelAvailability` answer says: `Some(true)` when
/// agreement, authorization, entitlement and region all say so, `Some(false)`
/// when one of them carries an explicit other value (`NOT_AVAILABLE`,
/// `NOT_AUTHORIZED`), `None` when a field is missing: the answer is not
/// read as a refusal then.
pub fn availability(answer: &Value) -> Option<bool> {
    let fields = [
        (&answer["agreementAvailability"]["status"], "AVAILABLE"),
        (&answer["authorizationStatus"], "AUTHORIZED"),
        (&answer["entitlementAvailability"], "AVAILABLE"),
        (&answer["regionAvailability"], "AVAILABLE"),
    ];
    if fields
        .iter()
        .any(|(v, want)| v.as_str().is_some_and(|s| s != *want))
    {
        return Some(false);
    }
    fields
        .iter()
        .all(|(v, _)| v.as_str().is_some())
        .then_some(true)
}

/// True when [`availability`] says the model can be called.
pub fn is_available(answer: &Value) -> bool {
    availability(answer) == Some(true)
}

/// The [`Access`] for one control-plane answer to the check of `id` in
/// `region`: `status` and the `x-amzn-ErrorType` header (when any) with
/// the body. Only a 200 with an explicit value other than available blocks
/// the pick ([`Access::NotAvailable`]); a 403 that names `AccessDenied` is
/// [`Access::NoPermission`]; anything else (a 404, a validation error, a
/// field missing) is [`Access::Unknown`] and the pick goes through, the
/// call's own error being the authority.
pub fn access_of(status: u16, error_type: &str, body: &str, id: &str, region: &str) -> Access {
    match status {
        200 => match serde_json::from_str::<Value>(body)
            .ok()
            .map(|v| availability(&v))
        {
            Some(Some(true)) => Access::Available,
            Some(Some(false)) => Access::NotAvailable {
                vendor: vendor_of(id).to_string(),
                region: region.to_string(),
            },
            Some(None) => {
                Access::Unknown("an availability answer with a field missing".to_string())
            }
            None => Access::Unknown("an availability answer that is not JSON".to_string()),
        },
        403 if error_type.contains("AccessDenied") => Access::NoPermission,
        s => Access::Unknown(format!("availability check answered {s}")),
    }
}

type AccessCache = Mutex<HashMap<(String, String), Access>>;

fn cache() -> &'static AccessCache {
    static CACHE: std::sync::OnceLock<AccessCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// What this session already learned for `id` in `region`: only answers
/// that do not change with a console visit are kept (available, and no
/// permission to ask), so a later pick of a model that was not enabled
/// asks again.
pub fn cached(region: &str, id: &str) -> Option<Access> {
    cache()
        .lock()
        .ok()?
        .get(&(region.to_string(), bedrock_base_id(id).to_string()))
        .cloned()
}

/// Keeps `access` for `id` in `region` for the session when [`cached`]
/// keeps that kind of answer.
pub fn remember(region: &str, id: &str, access: &Access) {
    if matches!(access, Access::Available | Access::NoPermission)
        && let Ok(mut c) = cache().lock()
    {
        c.insert(
            (region.to_string(), bedrock_base_id(id).to_string()),
            access.clone(),
        );
    }
}

/// One model of the account's `ListFoundationModels` answer that GovRun
/// could run, with its availability once checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveModel {
    /// The base model id (`anthropic.claude-haiku-5-5`).
    pub id: String,
    /// The vendor as the console names it.
    pub vendor: String,
    /// The availability check's answer.
    pub access: Access,
}

/// The base model ids of a `ListFoundationModels` answer that GovRun runs:
/// text in and text out, callable on demand or through an inference
/// profile, from one of the three families, by vendor then id.
pub fn live_candidates(answer: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = answer["modelSummaries"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|m| {
            let has = |k: &str| {
                m[k].as_array()
                    .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("TEXT")))
            };
            // A provisioned-throughput variant (`amazon.nova-pro-v1:0:300k`)
            // cannot be called on demand: left out when the answer says so.
            let callable = m["inferenceTypesSupported"].as_array().is_none_or(|a| {
                a.iter()
                    .any(|x| matches!(x.as_str(), Some("ON_DEMAND" | "INFERENCE_PROFILE")))
            });
            has("inputModalities") && has("outputModalities") && callable
        })
        .filter_map(|m| {
            let id = m["modelId"].as_str()?.to_string();
            let fam = BedrockFamily::of_id(&id)?;
            Some((fam.vendor().to_string(), id))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The word `govrun models --live` shows for an answer.
pub fn access_word(a: &Access) -> &'static str {
    match a {
        Access::Available => "available",
        Access::NotAvailable { .. } => "not enabled",
        Access::NoPermission => "not checked: no permission",
        Access::Unknown(_) => "not checked",
    }
}

/// The `govrun models --live` table: a heading with the region, then per
/// vendor its models, each with its availability and the catalog rows that
/// call it (`-` when the catalog has none), and the console step for a
/// vendor with a model that is not enabled.
pub fn live_lines(models: &[LiveModel], catalog: &Catalog, region: &str) -> Vec<String> {
    let mut out = vec![format!(
        "Bedrock models for this account · {region} · {} found",
        models.len()
    )];
    let mut vendors: Vec<&str> = models.iter().map(|m| m.vendor.as_str()).collect();
    vendors.dedup();
    for v in vendors {
        out.push(String::new());
        out.push(v.to_string());
        let mut closed = false;
        for m in models.iter().filter(|m| m.vendor == v) {
            let rows: Vec<&str> = catalog
                .iter()
                .filter(|r| r.api == ProviderKind::Bedrock && bedrock_base_id(&r.id) == m.id)
                .map(|r| r.id.as_str())
                .collect();
            closed |= matches!(m.access, Access::NotAvailable { .. });
            out.push(format!(
                "  {:<42} {:<26} {}",
                m.id,
                access_word(&m.access),
                if rows.is_empty() {
                    "-".to_string()
                } else {
                    rows.join(", ")
                }
            ));
        }
        if closed {
            out.push(format!("  not enabled: {}", console_steps(v, region)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn availability_needs_all_four_fields() {
        let ok = json!({"agreementAvailability": {"status": "AVAILABLE"},
            "authorizationStatus": "AUTHORIZED", "entitlementAvailability": "AVAILABLE",
            "regionAvailability": "AVAILABLE"});
        assert!(is_available(&ok));
        let mut no = ok.clone();
        no["agreementAvailability"]["status"] = json!("NOT_AVAILABLE");
        assert!(!is_available(&no));
        assert_eq!(
            access_of(
                200,
                "",
                &no.to_string(),
                "us.openai.gpt-6-luna",
                "us-east-1"
            ),
            Access::NotAvailable {
                vendor: "OpenAI".into(),
                region: "us-east-1".into()
            }
        );
        assert_eq!(
            access_of(
                403,
                "AccessDeniedException:http://x",
                "{}",
                "x",
                "us-east-1"
            ),
            Access::NoPermission
        );
        assert!(matches!(
            access_of(403, "UnrecognizedClientException", "{}", "x", "r"),
            Access::Unknown(_)
        ));
    }

    #[test]
    fn a_404_or_a_missing_field_lets_the_pick_through() {
        let id = "us.amazon.nova-pro-v1:0";
        let unknown = |a: Access| matches!(a, Access::Unknown(_));
        assert!(unknown(access_of(
            404,
            "ResourceNotFoundException",
            "{}",
            id,
            "us-east-1"
        )));
        assert!(unknown(access_of(
            400,
            "ResourceNotFoundException",
            "{}",
            id,
            "us-east-1"
        )));
        assert!(unknown(access_of(
            400,
            "ValidationException",
            "{}",
            id,
            "us-east-1"
        )));
        // A field missing is not a refusal.
        let partial = json!({"agreementAvailability": {"status": "AVAILABLE"},
            "authorizationStatus": "AUTHORIZED", "entitlementAvailability": "AVAILABLE"});
        assert_eq!(availability(&partial), None);
        assert!(unknown(access_of(
            200,
            "",
            &partial.to_string(),
            id,
            "us-east-1"
        )));
        assert!(unknown(access_of(200, "", "{}", id, "us-east-1")));
        // An explicit other value still blocks, even beside a missing field.
        let mut no = partial.clone();
        no["authorizationStatus"] = json!("NOT_AUTHORIZED");
        assert_eq!(
            access_of(200, "", &no.to_string(), id, "us-east-1"),
            Access::NotAvailable {
                vendor: "Amazon".into(),
                region: "us-east-1".into()
            }
        );
    }

    #[test]
    fn only_lasting_answers_are_cached() {
        let id = "us.amazon.nova-micro-v1:0";
        remember("eu-test-9", id, &Access::Unknown("x".into()));
        assert_eq!(cached("eu-test-9", id), None);
        remember(
            "eu-test-9",
            id,
            &Access::NotAvailable {
                vendor: "Amazon".into(),
                region: "eu-test-9".into(),
            },
        );
        assert_eq!(cached("eu-test-9", id), None);
        remember("eu-test-9", id, &Access::Available);
        // The base id is the key: the global profile shares the answer.
        assert_eq!(
            cached("eu-test-9", "amazon.nova-micro-v1:0"),
            Some(Access::Available)
        );
    }
}
