//! Answering an ask from another device: the user's `[remote]` settings.
//!
//! Off by default. When on, an ask whose origin is listed in `include` is
//! posted to the user's own topic on a push server (`channel = "ntfy"`),
//! and an `allow <id>` or `deny <id>` on the answers topic answers it once.
//! A safety-floor ask never leaves the machine, whatever `include` says.
//! `[remote]` is read from the user config only; a repository's policy
//! file that holds it is refused.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The headless wait for a remote answer when `wait_secs` is unset.
pub const DEFAULT_WAIT_SECS: u64 = 600;
/// The shortest and longest headless wait `wait_secs` may set.
pub const MIN_WAIT_SECS: u64 = 1;
pub const MAX_WAIT_SECS: u64 = 3600;
/// The one channel there is.
pub const CHANNEL_NTFY: &str = "ntfy";
/// The reason the gate records with a remote answer.
pub const REMOTE_NTFY_REASON: &str = "remote: ntfy";
/// The reason recorded when the gate refuses a remote answer to a
/// safety-floor ask (it is denied).
pub const FLOOR_REFUSED_REASON: &str =
    "remote answer refused: safety-floor asks are answered here only";
/// The `via` of an `AskResolved` row answered remotely.
pub const REMOTE_NTFY_VIA: &str = "remote:ntfy";
/// The audit flag rule of a remote note (a dropped answer, `/remote on`).
pub const REMOTE_RULE: &str = "remote";
/// The ask origins `include` may list.
pub const ORIGIN_WORDS: [&str; 4] = ["policy", "app", "hook", "session"];

/// `[remote]` in the user config, as written.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RemoteConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// The ask topic's URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The answers topic's URL (default `<url>-answers`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answers_url: Option<String>,
    /// The name of the variable holding an access token; never the token.
    /// It goes on GovRun's own requests only, never into a notification.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
    /// The name of the variable holding a second token, one with write
    /// access to the answers topic only: the one token the notification's
    /// Approve and Deny buttons carry. Unset: the buttons carry none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer_token_env: Option<String>,
    /// How long a headless run waits for a remote answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_secs: Option<u64>,
    /// The ask origins to forward (default `["policy"]`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
}

/// An ask origin `[remote] include` may list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteOrigin {
    Policy,
    App,
    Hook,
    Session,
}

impl RemoteOrigin {
    pub fn parse(word: &str) -> Option<RemoteOrigin> {
        match word {
            "policy" => Some(RemoteOrigin::Policy),
            "app" => Some(RemoteOrigin::App),
            "hook" => Some(RemoteOrigin::Hook),
            "session" => Some(RemoteOrigin::Session),
            _ => None,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            RemoteOrigin::Policy => "policy",
            RemoteOrigin::App => "app",
            RemoteOrigin::Hook => "hook",
            RemoteOrigin::Session => "session",
        }
    }
}

/// `[remote]` resolved: what the harness uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSettings {
    /// On for this run (`/remote on|off` changes it for the session).
    pub enabled: bool,
    pub channel: String,
    pub url: String,
    pub answers_url: String,
    pub token_env: Option<String>,
    pub answer_token_env: Option<String>,
    pub wait: Duration,
    pub include: Vec<RemoteOrigin>,
}

impl RemoteSettings {
    /// True when asks of `origin` are forwarded.
    pub fn includes(&self, origin: RemoteOrigin) -> bool {
        self.include.contains(&origin)
    }

    /// The ask topic with its name masked (`https://ntfy.sh/gov…f3`), for
    /// `/remote status`: the topic is the secret on a public server.
    pub fn masked_url(&self) -> String {
        mask_topic(&self.url)
    }
}

/// `url` with the last path segment cut to its first four and last two
/// characters.
pub fn mask_topic(url: &str) -> String {
    let (base, topic) = match url.rfind('/') {
        Some(i) => (&url[..=i], &url[i + 1..]),
        None => ("", url),
    };
    let chars: Vec<char> = topic.chars().collect();
    if chars.len() <= 6 {
        return format!("{base}…");
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 2..].iter().collect();
    format!("{base}{head}…{tail}")
}

impl RemoteConfig {
    pub(crate) fn is_unset(&self) -> bool {
        *self == RemoteConfig::default()
    }

    /// Checks every key that is set and resolves the settings; `None`
    /// when no `url` is set (nothing to post to). An error names the key.
    pub fn settings(&self) -> Result<Option<RemoteSettings>, String> {
        let channel = self.channel.as_deref().unwrap_or(CHANNEL_NTFY);
        if channel != CHANNEL_NTFY {
            return Err(format!(
                "[remote] channel: {channel} is not a channel; the one channel is \"ntfy\""
            ));
        }
        if let Some(u) = &self.url {
            check_url("url", u)?;
        }
        if let Some(u) = &self.answers_url {
            check_url("answers_url", u)?;
        }
        for (key, value) in [
            ("token_env", &self.token_env),
            ("answer_token_env", &self.answer_token_env),
        ] {
            if let Some(name) = value
                && (name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            {
                return Err(format!(
                    "[remote] {key}: {name} is not a variable name; name the variable that holds the token, never the token itself"
                ));
            }
        }
        if self.answer_token_env.is_some() && self.answer_token_env == self.token_env {
            return Err(
                "[remote] answer_token_env: must name a different variable from token_env: the buttons carry this token, so it must only be able to post answers"
                    .to_string(),
            );
        }
        let wait_secs = self.wait_secs.unwrap_or(DEFAULT_WAIT_SECS);
        if !(MIN_WAIT_SECS..=MAX_WAIT_SECS).contains(&wait_secs) {
            return Err(format!(
                "[remote] wait_secs: {wait_secs} is out of range; use {MIN_WAIT_SECS} to {MAX_WAIT_SECS}"
            ));
        }
        let mut include = Vec::new();
        for w in self
            .include
            .clone()
            .unwrap_or_else(|| vec!["policy".to_string()])
        {
            if w == "floor" {
                return Err(
                    "[remote] include: \"floor\" is not allowed: safety-floor asks never leave this machine"
                        .to_string(),
                );
            }
            let o = RemoteOrigin::parse(&w).ok_or_else(|| {
                format!(
                    "[remote] include: {w} is not an ask origin; use {}",
                    ORIGIN_WORDS.join(", ")
                )
            })?;
            if !include.contains(&o) {
                include.push(o);
            }
        }
        let Some(url) = self.url.clone() else {
            return Ok(None);
        };
        let answers_url = self
            .answers_url
            .clone()
            .unwrap_or_else(|| format!("{}-answers", url.trim_end_matches('/')));
        if answers_url == url {
            return Err("[remote] answers_url: must differ from url".to_string());
        }
        Ok(Some(RemoteSettings {
            enabled: self.enabled.unwrap_or(false),
            channel: channel.to_string(),
            url,
            answers_url,
            token_env: self.token_env.clone(),
            answer_token_env: self.answer_token_env.clone(),
            wait: Duration::from_secs(wait_secs),
            include,
        }))
    }
}

/// The `[remote]` settings in `config_text`; `None` when there is no
/// `[remote]` or no `url`. An error names a bad key or value.
pub fn from_toml(config_text: &str) -> Result<Option<RemoteSettings>, String> {
    let t: toml::Table = config_text.parse().map_err(|e| format!("{e}"))?;
    let Some(table) = t.get("remote") else {
        return Ok(None);
    };
    let cfg: RemoteConfig = table
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| format!("[remote]: {}", e.message()))?;
    cfg.settings()
}

/// `https://` always; `http://` only for a loopback host (a test's fake
/// server). No user name or password in the URL.
pub fn check_url(key: &str, url: &str) -> Result<(), String> {
    let lower = url.to_ascii_lowercase();
    let (rest, https) = if let Some(r) = lower.strip_prefix("https://") {
        (r, true)
    } else if let Some(r) = lower.strip_prefix("http://") {
        (r, false)
    } else {
        return Err(format!("[remote] {key}: {url} must start with https://"));
    };
    // Commas, semicolons and quotes would break the notification's
    // action list the URL goes into.
    if url
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ',' | ';' | '"' | '\''))
    {
        return Err(format!(
            "[remote] {key}: the URL holds a space, comma, semicolon or quote"
        ));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return Err(format!(
            "[remote] {key}: no user name or password in the URL; use token_env"
        ));
    }
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err(format!("[remote] {key}: {url} has no host"));
    }
    if !https && !is_loopback_host(host) {
        return Err(format!(
            "[remote] {key}: {url} must use https:// (http:// only for this machine)"
        ));
    }
    Ok(())
}

/// `localhost`, `127.x.x.x` or `::1`.
pub fn is_loopback_host(host: &str) -> bool {
    host == "localhost"
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_remote_table_or_no_url_is_none() {
        assert_eq!(from_toml(""), Ok(None));
        assert_eq!(from_toml("[remote]\nenabled = true\n"), Ok(None));
    }

    #[test]
    fn defaults_are_off_policy_only_and_ten_minutes() {
        let s = from_toml("[remote]\nurl = \"https://ntfy.sh/govrun-abc\"\n")
            .unwrap()
            .unwrap();
        assert!(!s.enabled);
        assert_eq!(s.channel, "ntfy");
        assert_eq!(s.answers_url, "https://ntfy.sh/govrun-abc-answers");
        assert_eq!(s.include, vec![RemoteOrigin::Policy]);
        assert_eq!(s.wait, Duration::from_secs(600));
        assert_eq!(s.token_env, None);
    }

    #[test]
    fn floor_in_include_is_rejected_at_parse() {
        let e =
            from_toml("[remote]\nurl = \"https://ntfy.sh/t\"\ninclude = [\"policy\", \"floor\"]\n")
                .unwrap_err();
        assert!(e.contains("floor") && e.contains("never leave"), "{e}");
        let e =
            from_toml("[remote]\nurl = \"https://ntfy.sh/t\"\ninclude = [\"x\"]\n").unwrap_err();
        assert!(e.contains("policy, app, hook, session"), "{e}");
    }

    #[test]
    fn http_is_rejected_unless_loopback() {
        let e = from_toml("[remote]\nurl = \"http://ntfy.sh/t\"\n").unwrap_err();
        assert!(e.contains("https://"), "{e}");
        let e = from_toml(
            "[remote]\nurl = \"https://ntfy.sh/t\"\nanswers_url = \"http://example.com/a\"\n",
        )
        .unwrap_err();
        assert!(e.contains("answers_url"), "{e}");
        assert!(from_toml("[remote]\nurl = \"http://127.0.0.1:8080/t\"\n").is_ok());
        assert!(from_toml("[remote]\nurl = \"http://localhost:8080/t\"\n").is_ok());
        assert!(from_toml("[remote]\nurl = \"http://[::1]:8080/t\"\n").is_ok());
        assert!(from_toml("[remote]\nurl = \"ftp://x/t\"\n").is_err());
        assert!(from_toml("[remote]\nurl = \"https://u:p@ntfy.sh/t\"\n").is_err());
        assert!(from_toml("[remote]\nurl = \"http://127.0.0.1.evil.com/t\"\n").is_err());
        assert!(from_toml("[remote]\nurl = \"https://ntfy.sh/a,b\"\n").is_err());
    }

    #[test]
    fn bad_channel_token_env_and_same_answers_topic_are_refused() {
        assert!(from_toml("[remote]\nurl = \"https://a/t\"\nchannel = \"slack\"\n").is_err());
        assert!(
            from_toml("[remote]\nurl = \"https://a/t\"\ntoken_env = \"tk_abc def\"\n").is_err()
        );
        assert!(
            from_toml("[remote]\nurl = \"https://a/t\"\nanswers_url = \"https://a/t\"\n").is_err()
        );
        assert!(from_toml("[remote]\nurl = \"https://a/t\"\nsecret = \"x\"\n").is_err());
        assert!(
            from_toml(
                "[remote]\nurl = \"https://a/t\"\ntoken_env = \"T\"\nanswer_token_env = \"T\"\n"
            )
            .is_err()
        );
        let s = from_toml(
            "[remote]\nurl = \"https://a/t\"\ntoken_env = \"T\"\nanswer_token_env = \"A\"\n",
        )
        .unwrap()
        .unwrap();
        assert_eq!(s.answer_token_env.as_deref(), Some("A"));
    }

    #[test]
    fn wait_secs_is_one_second_to_an_hour() {
        for bad in [0, 3601, 100_000] {
            let e = from_toml(&format!(
                "[remote]\nurl = \"https://a/t\"\nwait_secs = {bad}\n"
            ))
            .unwrap_err();
            assert!(e.contains("wait_secs") && e.contains("1 to 3600"), "{e}");
        }
        for ok in [1, 600, 3600] {
            let s = from_toml(&format!(
                "[remote]\nurl = \"https://a/t\"\nwait_secs = {ok}\n"
            ))
            .unwrap()
            .unwrap();
            assert_eq!(s.wait.as_secs(), ok);
        }
    }

    #[test]
    fn the_masked_topic_hides_its_middle() {
        assert_eq!(
            mask_topic("https://ntfy.sh/govrun-abcdefgh"),
            "https://ntfy.sh/govr…gh"
        );
        assert_eq!(mask_topic("https://ntfy.sh/abc"), "https://ntfy.sh/…");
    }
}
