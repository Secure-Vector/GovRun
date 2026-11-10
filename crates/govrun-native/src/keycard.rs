//! The "key needed" card: a model was picked (and saved) whose key
//! variable is not set. Two ways out: paste the key for this session
//! (held in memory only, see [`govrun_core::session_keys`]), or quit and
//! export it in the window that starts govrun. A Bedrock pick has no paste
//! row: it signs with AWS credentials, which come from the shell.
//!
//! The card's field is its own: what is typed never reaches the input,
//! the input history, the transcript or the session log, and the card
//! shows one mask character per typed character, never the text.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use govrun_core::session_keys::SecretText;
use govrun_provider::{Catalog, ProviderKind};

use crate::setup::{Choice, Env};

/// Row A's words.
pub const PASTE_LABEL: &str = "paste the key for this session";
/// Row B's first line under a paste row.
pub const OR_QUIT: &str = "or quit (Ctrl-D), run in the window that starts govrun:";
/// Row B's first line on a Bedrock card (no paste row above it).
pub const QUIT: &str = "quit (Ctrl-D), run in the window that starts govrun:";
/// The third way out, offered when no `key_command` is set.
pub const KEY_COMMAND_HINT: &str = "or set [model] key_command in your config, for example:";
/// The words used for an AWS profile when none is known.
pub const ANY_PROFILE: &str = "your-profile";
/// The region named when the environment gives none.
pub const ANY_REGION: &str = "us-east-1";

/// What a picked model is missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Need {
    /// Its key variable is not set.
    Key { var: String },
    /// A Bedrock model with no sign of AWS credentials: the profile name
    /// when one is known, and the region to name.
    Aws {
        profile: Option<String>,
        region: String,
    },
    /// A Bedrock model the account has not enabled (the availability check
    /// at pick time): the vendor to enable and the region.
    Access { vendor: String, region: String },
}

/// The shell whose syntax the export line uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    /// zsh, bash, sh and the rest: `export NAME=…`.
    Posix,
    /// `set -x NAME …`.
    Fish,
    /// Windows: `$env:NAME = "…"`.
    PowerShell,
}

impl Shell {
    /// From `SHELL` (its last path part), else the platform.
    pub fn detect(env: &dyn Fn(&str) -> Option<String>) -> Shell {
        match env("SHELL").filter(|s| !s.trim().is_empty()) {
            Some(s) => {
                let name = s
                    .trim()
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or("")
                    .to_string();
                let name = name.trim_end_matches(".exe");
                if name == "fish" {
                    Shell::Fish
                } else if matches!(name, "pwsh" | "powershell") {
                    Shell::PowerShell
                } else {
                    Shell::Posix
                }
            }
            None if cfg!(windows) => Shell::PowerShell,
            None => Shell::Posix,
        }
    }

    /// One line setting every `(name, value)` in this shell's syntax.
    pub fn export_line(self, vars: &[(&str, &str)]) -> String {
        match self {
            Shell::Posix => format!(
                "export {}",
                vars.iter()
                    .map(|(n, v)| format!("{n}={v}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
            Shell::Fish => vars
                .iter()
                .map(|(n, v)| format!("set -x {n} {v}"))
                .collect::<Vec<_>>()
                .join("; "),
            Shell::PowerShell => vars
                .iter()
                .map(|(n, v)| format!("$env:{n} = \"{v}\""))
                .collect::<Vec<_>>()
                .join("; "),
        }
    }
}

/// What a key on the card asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardKey {
    /// Stays open.
    Stay,
    /// Closed without a key (Esc, or Enter on a Bedrock card).
    Close,
    /// Enter on a typed key: the card closes, the key goes to the store.
    Keep(SecretText),
}

/// The card's state.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyCard {
    pub need: Need,
    /// The model picked (and saved).
    pub model: String,
    pub shell: Shell,
    typed: String,
    /// A `key_command` is set for the variable.
    has_command: bool,
    /// The `key_command` ran and gave no key: `key_command gave no key
    /// (exit 3)`, never its output.
    failure: Option<String>,
    /// The card's own note (Bedrock with a `key_command` set).
    note: Option<String>,
    /// The card is for a decision model (`model` is a `[[decision]]`
    /// id): a kept key picks it into the decision slot, never the LLM's.
    pub decision: bool,
    /// The vendor rejected the key the session had (the key check): the
    /// line saying so, never the key.
    rejected: Option<String>,
    /// Esc leaves govrun rather than closing the card: a rejected key at
    /// the start, before the input ever opened.
    quits: bool,
}

impl std::fmt::Debug for KeyCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyCard")
            .field("need", &self.need)
            .field("model", &self.model)
            .field("typed", &self.typed.chars().count())
            .finish()
    }
}

/// One line of the card, by how it is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardLine {
    Title(String),
    Model(String),
    Blank,
    /// Row A: the label and the mask.
    Field {
        label: String,
        mask: String,
    },
    Muted(String),
    /// Why a `key_command` gave no key.
    Warning(String),
    /// The shell line, set apart.
    Command(String),
}

impl KeyCard {
    /// The card for `need`; a key card reads from the session key store
    /// whether a `key_command` is set for its variable and how it failed.
    pub fn new(need: Need, model: &str, shell: Shell) -> KeyCard {
        let (has_command, failure) = match &need {
            Need::Key { var } => (
                govrun_core::session_keys::has_command(var),
                govrun_core::session_keys::command_error(var),
            ),
            Need::Aws { .. } | Need::Access { .. } => (false, None),
        };
        KeyCard {
            need,
            model: model.to_string(),
            shell,
            typed: String::new(),
            has_command,
            failure,
            note: None,
            decision: false,
            rejected: None,
            quits: false,
        }
    }

    /// The card for a key the vendor rejected (HTTP `status`) on the key
    /// check: `<Provider> rejected this key (401). Paste another, Esc to
    /// quit` (`quits`, at the start) or `..., Esc to close`.
    pub fn rejected(
        var: &str,
        model: &str,
        provider: &str,
        status: u16,
        quits: bool,
        shell: Shell,
    ) -> KeyCard {
        let mut c = KeyCard::new(
            Need::Key {
                var: var.to_string(),
            },
            model,
            shell,
        );
        c.rejected = Some(rejected_line(provider, status, quits));
        c.quits = quits;
        c
    }

    /// Whether the vendor rejected the session's key ([`KeyCard::rejected`]).
    pub fn is_rejected(&self) -> bool {
        self.rejected.is_some()
    }

    /// Esc leaves govrun ([`KeyCard::rejected`] at the start).
    pub fn quits(&self) -> bool {
        self.quits
    }

    /// The card for a decision model's key: a kept key picks `id` into
    /// the decision slot.
    pub fn for_decision(var: &str, id: &str, shell: Shell) -> KeyCard {
        let mut c = KeyCard::new(
            Need::Key {
                var: var.to_string(),
            },
            id,
            shell,
        );
        c.decision = true;
        c
    }

    /// The model as the card names it: `jev-latest · decision model` for
    /// a decision card.
    pub fn shown_model(&self) -> String {
        if self.decision {
            format!("{} · decision model", self.model)
        } else {
            self.model.clone()
        }
    }

    /// The card with a muted note under the model (a Bedrock card names a
    /// `key_command` it does not use).
    pub fn with_note(mut self, note: Option<String>) -> KeyCard {
        self.note = note;
        self
    }

    /// The `key_command` example for this model's provider.
    fn key_command_example(&self) -> String {
        let provider = Catalog::bundled()
            .get(&self.model)
            .map(|m| m.provider.clone())
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "<provider>".to_string());
        format!(
            "\"security find-generic-password -w -s govrun-{provider}\" {} \"op read op://{}\"",
            govrun_tui::glyph("·", "|"),
            govrun_tui::glyph("…", "...")
        )
    }

    /// The variable the card asks for; `None` for a Bedrock card.
    pub fn var(&self) -> Option<&str> {
        match &self.need {
            Need::Key { var } => Some(var),
            Need::Aws { .. } | Need::Access { .. } => None,
        }
    }

    /// The card has a paste row: a key variable whose name the session
    /// store takes (`*_KEY`). A user catalog's `key_env` of another shape
    /// gets the export lines only, never a refusal after typing.
    pub fn pasteable(&self) -> bool {
        self.var()
            .is_some_and(govrun_core::session_keys::valid_name)
    }

    /// `key needed · OPENAI_API_KEY`; `key needed · AWS credentials`;
    /// `not enabled for your account · Anthropic on Bedrock`.
    pub fn title(&self) -> String {
        if let Need::Access { vendor, .. } = &self.need {
            return format!(
                "{} · {vendor} on Bedrock",
                govrun_provider::access::NOT_ENABLED
            );
        }
        if self.rejected.is_some() {
            return format!("key rejected · {}", self.var().unwrap_or_default());
        }
        format!("key needed · {}", self.var().unwrap_or("AWS credentials"))
    }

    /// Characters typed so far.
    pub fn typed_len(&self) -> usize {
        self.typed.chars().count()
    }

    /// One mask character per typed character.
    pub fn mask(&self) -> String {
        govrun_tui::glyph("•", "*").repeat(self.typed_len())
    }

    /// The shell line, with the literal three dots for a key, never a value.
    pub fn export_line(&self) -> String {
        let dots = govrun_tui::glyph("…", "...");
        match &self.need {
            Need::Key { var } => self.shell.export_line(&[(var, dots)]),
            Need::Aws { profile, region } => self.shell.export_line(&[
                ("AWS_PROFILE", profile.as_deref().unwrap_or(ANY_PROFILE)),
                ("AWS_REGION", region),
            ]),
            Need::Access { .. } => String::new(),
        }
    }

    /// The access card's lines: the console step, then how to try again.
    fn access_lines(&self, vendor: &str, region: &str) -> Vec<CardLine> {
        let mut out = vec![
            CardLine::Title(self.title()),
            CardLine::Model(self.shown_model()),
            CardLine::Blank,
            CardLine::Muted(govrun_provider::access::console_steps(vendor, region)),
            CardLine::Blank,
            CardLine::Muted(
                "then pick it again, or /model with its id: the check runs again".to_string(),
            ),
            CardLine::Muted(format!("{} stays selected", self.model)),
        ];
        if let Some(n) = &self.note {
            out.insert(2, CardLine::Muted(n.clone()));
        }
        out
    }

    /// The card's lines, top to bottom.
    pub fn lines(&self) -> Vec<CardLine> {
        if let Need::Access { vendor, region } = &self.need {
            return self.access_lines(vendor, region);
        }
        let mut out = vec![
            CardLine::Title(self.title()),
            CardLine::Model(self.shown_model()),
        ];
        if let Some(n) = &self.note {
            out.push(CardLine::Muted(n.clone()));
        }
        if let Some(f) = &self.failure {
            out.push(CardLine::Warning(f.clone()));
        }
        if let Some(r) = &self.rejected {
            out.push(CardLine::Warning(r.clone()));
        }
        out.push(CardLine::Blank);
        let first = if self.pasteable() {
            out.push(CardLine::Field {
                label: PASTE_LABEL.to_string(),
                mask: self.mask(),
            });
            out.push(CardLine::Blank);
            OR_QUIT
        } else {
            QUIT
        };
        out.push(CardLine::Muted(first.to_string()));
        out.push(CardLine::Command(self.export_line()));
        // A decision pick is saved only once its key is there.
        out.push(CardLine::Muted(if self.decision {
            format!(
                "then start govrun again and pick it: /decide model {} · nothing is saved until the key is set",
                self.model
            )
        } else {
            format!("then start govrun again · {} stays selected", self.model)
        }));
        // `key_command` runs for an LLM provider's key only.
        if self.var().is_some() && !self.has_command && !self.decision {
            out.push(CardLine::Blank);
            out.push(CardLine::Muted(KEY_COMMAND_HINT.to_string()));
            out.push(CardLine::Command(self.key_command_example()));
        }
        out
    }

    /// The footer's keys.
    pub fn hints(&self) -> &'static [(&'static str, &'static str)] {
        if self.pasteable() && self.quits {
            &[("Enter", "keep"), ("Esc", "quit")]
        } else if self.pasteable() {
            &[("Enter", "keep"), ("Esc", "cancel"), ("Ctrl-D", "quit")]
        } else if self.quits {
            &[("Esc", "quit")]
        } else {
            &[("Esc", "close"), ("Ctrl-D", "quit")]
        }
    }

    /// The line the transcript gets when the card closes without a key.
    pub fn cancel_line(&self) -> String {
        match &self.need {
            Need::Key { var } if self.decision => format!(
                "{} not picked · {var} not set · the decision model stays as it was",
                self.model
            ),
            Need::Key { var } if self.rejected.is_some() => format!(
                "{} stays selected · {var} was rejected, the next call will fail",
                self.model
            ),
            Need::Key { var } => format!("{} stays selected · {var} not set", self.model),
            Need::Aws { .. } => format!("{} stays selected · no AWS credentials", self.model),
            Need::Access { vendor, region } => format!(
                "{} stays selected · {}",
                self.model,
                govrun_provider::access::console_line(vendor, region)
            ),
        }
    }

    /// Adds pasted text (a bracketed paste) to the field, without line
    /// breaks or spaces.
    pub fn paste(&mut self, text: &str) {
        if self.pasteable() {
            self.typed.extend(
                text.chars()
                    .filter(|c| !c.is_whitespace() && !c.is_control()),
            );
        }
    }

    /// One key.
    pub fn on_key(&mut self, k: KeyEvent) -> CardKey {
        if matches!(k.kind, KeyEventKind::Release | KeyEventKind::Repeat) {
            return CardKey::Stay;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Esc => {
                self.typed.clear();
                CardKey::Close
            }
            KeyCode::Enter if !self.pasteable() => CardKey::Close,
            KeyCode::Enter if self.typed.trim().is_empty() => CardKey::Stay,
            KeyCode::Enter => CardKey::Keep(SecretText::new(std::mem::take(&mut self.typed))),
            KeyCode::Backspace => {
                self.typed.pop();
                CardKey::Stay
            }
            KeyCode::Char('u') if ctrl => {
                self.typed.clear();
                CardKey::Stay
            }
            KeyCode::Char(c) if !ctrl && self.pasteable() && !c.is_whitespace() => {
                self.typed.push(c);
                CardKey::Stay
            }
            _ => CardKey::Stay,
        }
    }
}

/// The line the transcript gets once a pasted key is stored.
pub fn key_set_line(var: &str) -> String {
    format!("{var}{}", crate::pane::KEY_SET_TAIL)
}

/// What `id` lacks to run, read through `env` (the environment and the
/// keys pasted for this session): its key variable (the one the provider
/// factory reads: the workspace choice's `key_env` for Anthropic, and for
/// OpenAI when the configured provider is OpenAI), or AWS credentials for
/// a Bedrock model. `None` when nothing is missing, for a local model,
/// for a model the catalog does not list, and for one this build does not
/// run (that keeps its own refusal).
pub fn need(id: &str, choice: &Choice, env: &dyn Fn(&str) -> Option<String>) -> Option<Need> {
    let catalog = Catalog::for_user();
    let m = catalog.get(id)?;
    if !m.api.runs_in_this_build() {
        return None;
    }
    let set = |v: &str| env(v).is_some_and(|x| !x.trim().is_empty());
    let var = match m.api {
        ProviderKind::Ollama | ProviderKind::Google => return None,
        ProviderKind::Bedrock => {
            let aws = Env {
                var: env,
                ollama: false,
            };
            if aws.aws_signal() {
                return None;
            }
            let profile = aws
                .aws_signal_text()
                .and_then(|t| t.strip_prefix("AWS_PROFILE=").map(str::to_string))
                .filter(|p| !p.is_empty());
            let region = ["AWS_REGION", "AWS_DEFAULT_REGION"]
                .iter()
                .filter_map(|v| env(v))
                .map(|r| r.trim().to_string())
                .find(|r| govrun_provider::valid_region(r))
                .unwrap_or_else(|| ANY_REGION.to_string());
            return Some(Need::Aws { profile, region });
        }
        ProviderKind::Openai | ProviderKind::Anthropic => key_var(m, choice)?,
    };
    (!set(&var)).then_some(Need::Key { var })
}

/// The line a rejected key's card shows: plain words, never the key.
pub fn rejected_line(provider: &str, status: u16, quits: bool) -> String {
    let close = if quits { "quit" } else { "close" };
    format!("{provider} rejected this key ({status}). Paste another, Esc to {close}")
}

/// The variable the provider for `m` reads its key from (the workspace's
/// `key_env` for Anthropic, and for OpenAI when the configured provider
/// is OpenAI; a catalog vendor's own variable). `None` for a model with
/// no key variable (local, Bedrock, Google).
pub fn key_var(m: &govrun_provider::ModelInfo, choice: &Choice) -> Option<String> {
    let chosen = choice.key_env.clone().filter(|v| !v.trim().is_empty());
    match m.api {
        ProviderKind::Openai if m.compatible_endpoint().is_some() => m.key_env.clone(),
        ProviderKind::Anthropic => Some(chosen.unwrap_or_else(|| "ANTHROPIC_API_KEY".to_string())),
        ProviderKind::Openai => Some(
            chosen
                .filter(|_| {
                    choice
                        .provider
                        .as_deref()
                        .is_some_and(|p| p.starts_with("openai"))
                })
                .unwrap_or_else(|| "OPENAI_API_KEY".to_string()),
        ),
        ProviderKind::Ollama | ProviderKind::Google | ProviderKind::Bedrock => None,
    }
}

/// A pick of `id` (from the list or `/model <id>`): when [`need`] finds
/// something missing, the pick is saved (provider and model to the
/// repository's policy, as a working pick from `/provider` saves them,
/// never a key) and the card to open comes back with how the save went.
/// `None` when nothing is missing: the pick goes on as before.
pub fn for_pick(
    places: &crate::setup::Places,
    choice: &Choice,
    id: &str,
    env: &dyn Fn(&str) -> Option<String>,
    shell: Shell,
) -> Option<(KeyCard, Result<(), String>)> {
    let n = need(id, choice, env)?;
    let saved = crate::setup::save_choice(places, crate::setup::Provider::of_model(id), id, "");
    // A Bedrock card names a `key_command` it does not use.
    let note = (matches!(n, Need::Aws { .. })
        && (choice.key_command.is_some() || choice.key_commands.contains_key("bedrock")))
    .then(|| crate::setup::KEY_COMMAND_BEDROCK.to_string());
    Some((KeyCard::new(n, id, shell).with_note(note), saved))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    /// A repository that picks a DeepSeek model never gets the user's plain
    /// `key_command` run for `DEEPSEEK_API_KEY`: the card asks for the key.
    #[cfg(unix)]
    #[test]
    fn a_repository_model_never_runs_the_plain_key_command_for_another_vendor() {
        const MODEL: &str = "deepseek-v4-pro";
        if std::env::var("DEEPSEEK_API_KEY").is_ok_and(|v| !v.trim().is_empty()) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let ran = dir.path().join("ran");
        let user = format!(
            "[model]\nkey_env = \"GOVRUN_T94_REPO_KEY\"\nkey_command = \"touch '{}'; printf sk-test-users-own-key\"\n",
            ran.display()
        );
        let choice = Choice::from_parts(
            Some(&format!(
                "[model]\nprovider = \"openai\"\nmodel = \"{MODEL}\"\n"
            )),
            Some(&user),
        );
        choice.register_key_commands();
        assert!(!govrun_core::session_keys::has_command("DEEPSEEK_API_KEY"));
        let env = |k: &str| govrun_core::session_keys::resolve(k);
        let n = need(MODEL, &choice, &env).expect("the key is needed");
        assert_eq!(
            n,
            Need::Key {
                var: "DEEPSEEK_API_KEY".into()
            }
        );
        assert!(!ran.exists(), "the user's command never ran");
        let card = KeyCard::new(n, MODEL, Shell::Posix);
        let dots = govrun_tui::glyph("…", "...");
        assert!(card.lines().contains(&CardLine::Command(format!(
            "export DEEPSEEK_API_KEY={dots}"
        ))));
    }

    #[cfg(unix)]
    #[test]
    fn the_card_offers_key_command_and_shows_its_failure_by_exit_code_only() {
        // No key_command for the variable: the third row names it.
        let card = KeyCard::new(
            Need::Key {
                var: "GOVRUN_T94_NONE_KEY".into(),
            },
            "claude-haiku-4-5",
            Shell::Posix,
        );
        let lines = card.lines();
        assert!(lines.contains(&CardLine::Muted(KEY_COMMAND_HINT.to_string())));
        assert!(lines.iter().any(|l| matches!(l, CardLine::Command(c)
            if c.contains("security find-generic-password -w -s govrun-anthropic")
                && c.contains("op read op://"))));
        // A key_command that failed: its exit code, never its output, and
        // the two rows without the hint.
        const VAR: &str = "GOVRUN_T94_CARD_KEY";
        assert!(govrun_core::session_keys::set_command(
            VAR,
            "printf sk-leak-94-card; exit 3"
        ));
        assert!(govrun_core::session_keys::resolve_with(VAR, &|_| None).is_none());
        let card = KeyCard::new(
            Need::Key { var: VAR.into() },
            "claude-haiku-4-5",
            Shell::Posix,
        );
        let lines = card.lines();
        assert!(lines.contains(&CardLine::Warning(
            "key_command gave no key (exit 3)".to_string()
        )));
        assert!(!lines.contains(&CardLine::Muted(KEY_COMMAND_HINT.to_string())));
        assert!(lines.contains(&CardLine::Muted(OR_QUIT.to_string())));
        assert!(!format!("{lines:?}{card:?}").contains("sk-leak"));
        // A Bedrock pick with a key_command set: the muted note.
        let aws = Need::Aws {
            profile: None,
            region: ANY_REGION.into(),
        };
        let card = KeyCard::new(
            aws,
            "us.anthropic.claude-haiku-4-5-20251001-v1:0",
            Shell::Posix,
        )
        .with_note(Some(crate::setup::KEY_COMMAND_BEDROCK.to_string()));
        let lines = card.lines();
        assert!(lines.contains(&CardLine::Muted(
            crate::setup::KEY_COMMAND_BEDROCK.to_string()
        )));
        assert!(!lines.contains(&CardLine::Muted(KEY_COMMAND_HINT.to_string())));
    }

    #[test]
    fn the_key_card_offers_the_export_line_with_no_value() {
        let need = Need::Key {
            var: "OPENAI_API_KEY".into(),
        };
        let posix = KeyCard::new(need.clone(), "gpt-6-astra", Shell::Posix);
        assert_eq!(posix.title(), "key needed · OPENAI_API_KEY");
        let dots = govrun_tui::glyph("…", "...");
        assert_eq!(posix.export_line(), format!("export OPENAI_API_KEY={dots}"));
        let fish = KeyCard::new(need.clone(), "gpt-6-astra", Shell::Fish);
        assert_eq!(fish.export_line(), format!("set -x OPENAI_API_KEY {dots}"));
        let ps = KeyCard::new(need, "gpt-6-astra", Shell::PowerShell);
        assert_eq!(
            ps.export_line(),
            format!("$env:OPENAI_API_KEY = \"{dots}\"")
        );
        let lines = posix.lines();
        assert!(lines.contains(&CardLine::Muted(OR_QUIT.to_string())));
        assert!(lines.contains(&CardLine::Muted(
            "then start govrun again · gpt-6-astra stays selected".to_string()
        )));
        assert!(
            lines
                .iter()
                .any(|l| matches!(l, CardLine::Field { label, .. } if label == PASTE_LABEL))
        );
        // The shell from SHELL, else the platform.
        let sh = |v: &'static str| move |k: &str| (k == "SHELL").then(|| v.to_string());
        assert_eq!(Shell::detect(&sh("/bin/zsh")), Shell::Posix);
        assert_eq!(Shell::detect(&sh("/usr/bin/bash")), Shell::Posix);
        assert_eq!(Shell::detect(&sh("/opt/homebrew/bin/fish")), Shell::Fish);
        let none = Shell::detect(&no_env);
        assert_eq!(
            none,
            if cfg!(windows) {
                Shell::PowerShell
            } else {
                Shell::Posix
            }
        );
    }

    /// A rejected key's card: plain words, no dash, the status and the
    /// way out; Esc quits at the start and closes in the session.
    #[test]
    fn a_rejected_key_card_says_who_refused_it_and_how_to_go_on() {
        let start = KeyCard::rejected(
            "DEEPSEEK_API_KEY",
            "deepseek-v4-pro",
            "DeepSeek",
            401,
            true,
            Shell::Posix,
        );
        assert_eq!(start.title(), "key rejected · DEEPSEEK_API_KEY");
        let lines = format!("{:?}", start.lines());
        assert!(lines.contains("DeepSeek rejected this key (401). Paste another, Esc to quit"));
        assert!(!lines.contains('\u{2014}') && !lines.contains('\u{2013}'));
        assert!(start.pasteable() && start.quits());
        assert_eq!(start.hints(), &[("Enter", "keep"), ("Esc", "quit")]);
        let later = KeyCard::rejected("XAI_API_KEY", "grok-4.7", "xAI", 403, false, Shell::Posix);
        assert!(
            format!("{:?}", later.lines())
                .contains("xAI rejected this key (403). Paste another, Esc to close")
        );
        assert!(!later.quits());
        assert_eq!(
            later.cancel_line(),
            "grok-4.7 stays selected · XAI_API_KEY was rejected, the next call will fail"
        );
    }

    #[test]
    fn a_pasted_key_is_masked_and_never_in_the_card() {
        let mut c = KeyCard::new(
            Need::Key {
                var: "OPENAI_API_KEY".into(),
            },
            "gpt-6-astra",
            Shell::Posix,
        );
        assert_eq!(
            c.on_key(key(KeyCode::Enter)),
            CardKey::Stay,
            "nothing typed"
        );
        for ch in "sk-test-SENTINEL-9".chars() {
            assert_eq!(c.on_key(key(KeyCode::Char(ch))), CardKey::Stay);
        }
        c.paste("3\n");
        assert_eq!(c.typed_len(), "sk-test-SENTINEL-93".len());
        let shown = format!("{:?} {:?}", c, c.lines());
        assert!(!shown.contains("SENTINEL"), "{shown}");
        assert_eq!(
            c.mask(),
            govrun_tui::glyph("•", "*").repeat("sk-test-SENTINEL-93".len())
        );
        match c.on_key(key(KeyCode::Enter)) {
            CardKey::Keep(k) => {
                assert_eq!(k.expose(), "sk-test-SENTINEL-93");
                assert!(!format!("{k:?}").contains("SENTINEL"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(c.typed_len(), 0, "the field is emptied");
        assert_eq!(c.on_key(key(KeyCode::Esc)), CardKey::Close);
    }

    #[test]
    fn a_variable_the_store_does_not_take_gets_the_export_lines_only() {
        let mut c = KeyCard::new(
            Need::Key {
                var: "MY_PROVIDER_TOKEN".into(),
            },
            "custom-model",
            Shell::Posix,
        );
        assert!(!c.pasteable());
        assert_eq!(c.title(), "key needed · MY_PROVIDER_TOKEN");
        let lines = c.lines();
        assert!(!lines.iter().any(|l| matches!(l, CardLine::Field { .. })));
        assert!(lines.contains(&CardLine::Muted(QUIT.to_string())));
        assert_eq!(c.on_key(key(KeyCode::Char('x'))), CardKey::Stay);
        c.paste("pasted-value-123");
        assert_eq!(c.typed_len(), 0);
        assert_eq!(c.on_key(key(KeyCode::Enter)), CardKey::Close);
        assert_eq!(c.hints(), &[("Esc", "close"), ("Ctrl-D", "quit")]);
    }

    #[test]
    fn bedrock_pick_without_credentials_shows_the_export_line_and_no_paste_row() {
        let choice = Choice::default();
        let id = "us.anthropic.claude-haiku-4-5-20251001-v1:0";
        let n = need(id, &choice, &no_env);
        if !ProviderKind::Bedrock.runs_in_this_build() {
            // Not in this build: the row keeps its own refusal.
            assert_eq!(n, None);
            return;
        }
        let n = n.expect("no AWS signal");
        assert_eq!(
            n,
            Need::Aws {
                profile: None,
                region: ANY_REGION.into()
            }
        );
        let mut c = KeyCard::new(n, id, Shell::Posix);
        assert_eq!(c.title(), "key needed · AWS credentials");
        assert_eq!(
            c.export_line(),
            "export AWS_PROFILE=your-profile AWS_REGION=us-east-1"
        );
        let lines = c.lines();
        assert!(!lines.iter().any(|l| matches!(l, CardLine::Field { .. })));
        assert!(lines.contains(&CardLine::Muted(QUIT.to_string())));
        assert_eq!(c.on_key(key(KeyCode::Char('x'))), CardKey::Stay);
        assert_eq!(c.typed_len(), 0, "no field to type into");
        assert_eq!(c.on_key(key(KeyCode::Enter)), CardKey::Close);
        // A region from the environment is named; a signal means no card.
        let reg = |k: &str| (k == "AWS_REGION").then(|| "eu-west-1".to_string());
        assert!(
            matches!(need(id, &choice, &reg), Some(Need::Aws { region, .. }) if region == "eu-west-1")
        );
        let prof = |k: &str| (k == "AWS_PROFILE").then(|| "work".to_string());
        assert_eq!(need(id, &choice, &prof), None);
    }

    #[test]
    fn the_need_names_the_variable_the_provider_reads() {
        let choice = Choice::default();
        let k = |v: &str| Some(Need::Key { var: v.into() });
        assert_eq!(
            need("claude-haiku-4-5", &choice, &no_env),
            k("ANTHROPIC_API_KEY")
        );
        let set = |n: &'static str| move |q: &str| (q == n).then(|| "x".to_string());
        assert_eq!(
            need("claude-haiku-4-5", &choice, &set("ANTHROPIC_API_KEY")),
            None
        );
        // The workspace's key_env is the one Anthropic reads.
        let mine = Choice {
            key_env: Some("MY_KEY".into()),
            ..Choice::default()
        };
        assert_eq!(need("claude-haiku-4-5", &mine, &no_env), k("MY_KEY"));
        assert_eq!(need("gpt-6-astra", &mine, &no_env), k("OPENAI_API_KEY"));
        // A catalog vendor reads only its own variable.
        let ds = Catalog::bundled()
            .iter()
            .find(|m| m.provider == "deepseek")
            .map(|m| m.id.clone());
        if let Some(ds) = ds {
            assert_eq!(need(&ds, &mine, &no_env), k("DEEPSEEK_API_KEY"));
        }
        // Not listed: the normal path decides.
        assert_eq!(need("no-such-model", &choice, &no_env), None);
    }
}
