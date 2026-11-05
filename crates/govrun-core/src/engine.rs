use std::str::FromStr;

/// The model the native harness (`govrun`) runs when none is given.
pub const NATIVE_DEFAULT_MODEL: &str = "claude-sonnet-5";

/// The identifier for a model-running engine: either a launched harness or
/// govrun's own native harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EngineId {
    ClaudeCode,
    Codex,
    Gemini,
    /// Written `open-code`; `opencode` (the spelling the CLI takes) is
    /// read too.
    #[serde(alias = "opencode")]
    OpenCode,
    /// The native harness, govrun's own agent loop (built in), named
    /// `govrun`. Older records say `native`, still read and never
    /// written.
    #[serde(rename = "govrun", alias = "native")]
    Native,
}

impl EngineId {
    /// Every engine in the order govrun lists them: the native harness
    /// first, then the launched harnesses.
    pub const ORDER: [EngineId; 5] = [
        EngineId::Native,
        EngineId::ClaudeCode,
        EngineId::Codex,
        EngineId::Gemini,
        EngineId::OpenCode,
    ];

    /// This engine's place in [`EngineId::ORDER`].
    pub fn rank(&self) -> usize {
        EngineId::ORDER
            .iter()
            .position(|e| e == self)
            .unwrap_or(usize::MAX)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            EngineId::ClaudeCode => "claude-code",
            EngineId::Codex => "codex",
            EngineId::Gemini => "gemini",
            EngineId::OpenCode => "opencode",
            EngineId::Native => "govrun",
        }
    }

    /// How much of the engine's activity govrun can see.
    pub fn visibility(&self) -> Visibility {
        match self {
            EngineId::Native => Visibility::Full,
            EngineId::ClaudeCode | EngineId::Codex | EngineId::Gemini | EngineId::OpenCode => {
                Visibility::Hooks
            }
        }
    }
}

impl FromStr for EngineId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "claude-code" => Ok(EngineId::ClaudeCode),
            "codex" => Ok(EngineId::Codex),
            "gemini" => Ok(EngineId::Gemini),
            "opencode" => Ok(EngineId::OpenCode),
            // `native` is the legacy name, still read from old audit files
            // and flags.
            "govrun" | "native" => Ok(EngineId::Native),
            other => Err(format!("unknown engine id: {other}")),
        }
    }
}

/// How much of an engine's activity govrun can observe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    /// Observed through the launched harness's own hook system.
    Hooks,
    /// Full visibility, from govrun's native harness.
    Full,
    /// The harness process is observed, but no hooks are wired into it.
    Process,
}

impl Visibility {
    pub fn as_str(&self) -> &'static str {
        match self {
            Visibility::Hooks => "hooks",
            Visibility::Full => "full",
            Visibility::Process => "process",
        }
    }
}

/// A decision model's reading of one ask, as the ask row, the inbox and
/// the launcher show it: `jev: risk low 0.94`, or `jev: no answer`.
/// Confidences are hundredths.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct DecisionNote {
    /// The model's short name ([`decision_short`]).
    pub model: String,
    /// The risk level it gave (`none` to `destructive`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<String>,
    /// Its confidence in that level, in hundredths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<u8>,
    /// The probability a careful engineer wants to answer by hand, in
    /// hundredths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_human: Option<u8>,
}

impl DecisionNote {
    /// `jev: risk low 0.94`, or `jev: no answer` when it gave no level.
    pub fn text(&self) -> String {
        match (&self.risk, self.confidence) {
            (Some(level), Some(c)) => format!("{}: risk {level} {}", self.model, hundredths(c)),
            (Some(level), None) => format!("{}: risk {level}", self.model),
            _ => format!("{}: no answer", self.model),
        }
    }

    /// The narrow form for a compact ask row: `jev low 0.94`, `jev no
    /// answer`.
    pub fn short_text(&self) -> String {
        match (&self.risk, self.confidence) {
            (Some(level), Some(c)) => format!("{} {level} {}", self.model, hundredths(c)),
            (Some(level), None) => format!("{} {level}", self.model),
            _ => format!("{} no answer", self.model),
        }
    }
}

impl DecisionNote {
    /// The note from a `Decision` audit row asked for an ask: its `risk`
    /// score (`low (1.00)`, with the confidence) and its `needs_human`
    /// yes or no. `model` is the catalog id.
    pub fn from_audit(model: &str, answers: &[crate::AuditAnswer]) -> DecisionNote {
        let mut n = DecisionNote {
            model: decision_short(model),
            ..DecisionNote::default()
        };
        let pct = |x: f32| (x.clamp(0.0, 1.0) * 100.0).round() as u8;
        for a in answers {
            match (a.id.as_str(), a.kind.as_str()) {
                ("risk", "score") => {
                    let level = a.value.split(" (").next().unwrap_or_default().trim();
                    if !level.is_empty() {
                        n.risk = Some(level.to_string());
                        n.confidence = a.confidence.filter(|c| c.is_finite()).map(pct);
                    }
                }
                ("needs_human", "yes_no") => {
                    n.needs_human = a
                        .value
                        .trim()
                        .parse::<f32>()
                        .ok()
                        .filter(|p| p.is_finite())
                        .map(pct);
                }
                _ => {}
            }
        }
        n
    }
}

/// `94` as `0.94`.
pub fn hundredths(c: u8) -> String {
    format!("{}.{:02}", c / 100, c % 100)
}

/// A decision model's short name for the header, the footer and the
/// launcher column: `jev-latest` is `jev`, `gpt-6-luna` is `luna`, any
/// other id as it is.
pub fn decision_short(id: &str) -> String {
    let id = id.trim();
    let id = id.strip_suffix("-latest").unwrap_or(id);
    // `gpt-6-luna`: the family word after the vendor's own prefix.
    match id.strip_prefix("gpt-").and_then(|r| r.split_once('-')) {
        Some((ver, rest)) if ver.chars().all(|c| c.is_ascii_digit()) && !rest.is_empty() => {
            rest.to_string()
        }
        _ => id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_opencode_spellings_parse_in_config() {
        for name in ["open-code", "opencode"] {
            let cfg =
                crate::config::Config::from_toml_str(&format!("default_engine = \"{name}\"\n"))
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(cfg.default_engine, Some(EngineId::OpenCode), "{name}");
        }
    }

    #[test]
    fn round_trips_as_str_and_from_str() {
        for id in [
            EngineId::ClaudeCode,
            EngineId::Codex,
            EngineId::Gemini,
            EngineId::OpenCode,
            EngineId::Native,
        ] {
            let parsed = EngineId::from_str(id.as_str()).unwrap();
            assert_eq!(parsed, id);
        }
    }

    #[test]
    fn the_native_harness_is_full_visibility_others_are_hooks() {
        assert_eq!(EngineId::Native.visibility().as_str(), "full");
        assert_eq!(EngineId::ClaudeCode.visibility().as_str(), "hooks");
        assert_eq!(EngineId::Codex.visibility().as_str(), "hooks");
        assert_eq!(EngineId::Gemini.visibility().as_str(), "hooks");
        assert_eq!(EngineId::OpenCode.visibility().as_str(), "hooks");
    }

    #[test]
    fn process_visibility_as_str() {
        assert_eq!(Visibility::Process.as_str(), "process");
    }

    #[test]
    fn the_native_harness_is_named_govrun_and_reads_the_legacy_name() {
        assert_eq!(EngineId::Native.as_str(), "govrun");
        assert_eq!("govrun".parse::<EngineId>(), Ok(EngineId::Native));
        assert_eq!("native".parse::<EngineId>(), Ok(EngineId::Native));
        assert_eq!(
            serde_json::to_string(&EngineId::Native).unwrap(),
            "\"govrun\""
        );
        let old: EngineId = serde_json::from_str("\"native\"").unwrap();
        assert_eq!(old, EngineId::Native);
    }
}
