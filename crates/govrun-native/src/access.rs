//! The availability check on a Bedrock pick (list, `/model <id>`, the
//! setup card's start): what the harness does with the answer.
//!
//! Available, or no answer: the pick goes through (a model the account
//! cannot call still meets the call-time line). Not enabled:
//! the pick is saved and a card says where to enable the vendor; no model
//! call is made until a later pick or `/model` asks again. No permission
//! to ask: the pick goes through with a muted notice.

use std::sync::Arc;

use govrun_provider::{Access, Catalog, ProviderKind};

use crate::keycard::{KeyCard, Need, Shell};

/// The check the harness runs off the UI thread: the real one
/// ([`crate::wiring::bedrock_access`]) unless a test or eval sets its own.
pub type AccessCheck = Arc<dyn Fn(&str) -> Access + Send + Sync>;

/// What a finished check leads to.
#[derive(Debug)]
pub enum Step {
    /// The pick goes on, with this notice first when there is one.
    Through(Option<String>),
    /// The card to open, and how saving the pick went (when it was saved).
    Card(Box<KeyCard>, Option<Result<(), String>>),
}

/// True when a pick of `id` asks the control plane first: a Bedrock model
/// this build runs.
pub fn checks(id: &str) -> bool {
    let api = Catalog::for_user()
        .get(id)
        .map(|m| m.api)
        .or_else(|| ProviderKind::route(id));
    api == Some(ProviderKind::Bedrock) && ProviderKind::Bedrock.runs_in_this_build()
}

/// The step for `access`, the answer for a pick of `id`. A model that is
/// not enabled is saved first when `save` (a pick the user made; the
/// start of a session is already the saved one) and its card comes back.
pub fn after(
    places: &crate::setup::Places,
    id: &str,
    access: Access,
    shell: Shell,
    save: bool,
) -> Step {
    match access {
        Access::Available | Access::Unknown(_) => Step::Through(None),
        Access::NoPermission => Step::Through(Some(
            govrun_provider::access::NO_PERMISSION_NOTICE.to_string(),
        )),
        Access::NotAvailable { vendor, region } => {
            let saved = save.then(|| {
                crate::setup::save_choice(places, crate::setup::Provider::of_model(id), id, "")
            });
            Step::Card(
                Box::new(KeyCard::new(Need::Access { vendor, region }, id, shell)),
                saved,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keycard::CardLine;

    fn places(dir: &std::path::Path) -> crate::setup::Places {
        let ws = dir.join("repo");
        std::fs::create_dir_all(ws.join(".govrun")).unwrap();
        // A temp user config: a test never writes the real one.
        crate::setup::Places {
            user: Some(dir.join("config.toml")),
            ..crate::setup::Places::of(&ws)
        }
    }

    fn text(card: &KeyCard) -> String {
        card.lines()
            .iter()
            .map(|l| match l {
                CardLine::Title(s)
                | CardLine::Model(s)
                | CardLine::Muted(s)
                | CardLine::Warning(s)
                | CardLine::Command(s) => s.clone(),
                _ => String::new(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_not_available_pick_is_saved_and_shows_the_console_line() {
        const ID: &str = "us.amazon.nova-pro-v1:0";
        let dir = tempfile::tempdir().unwrap();
        let p = places(dir.path());
        let not = Access::NotAvailable {
            vendor: "Amazon".into(),
            region: "us-east-1".into(),
        };
        let Step::Card(card, saved) = after(&p, ID, not.clone(), Shell::Posix, true) else {
            panic!("a card")
        };
        assert_eq!(saved, Some(Ok(())));
        // The pick is saved: the next start (or `/model` retry) is this model.
        let choice = crate::setup::Choice::load_from(&p.policy, p.user.as_deref());
        assert_eq!(choice.model.as_deref(), Some(ID));
        // The card: the console step for the vendor and region, nothing to paste.
        let t = text(&card);
        assert!(
            t.contains("not enabled for your account · Amazon on Bedrock"),
            "{t}"
        );
        assert!(
            t.contains("Bedrock console, Model access, enable Amazon models in us-east-1"),
            "{t}"
        );
        assert!(!card.pasteable() && card.var().is_none());
        assert_eq!(
            card.cancel_line(),
            format!(
                "{ID} stays selected · {}",
                govrun_provider::access::console_line("Amazon", "us-east-1")
            )
        );
        // Enter or Esc closes it; no key reaches a store.
        let mut c = (*card).clone();
        assert_eq!(
            c.on_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Enter,
                crossterm::event::KeyModifiers::NONE
            )),
            crate::keycard::CardKey::Close
        );
        // The start of a session is not saved again.
        let Step::Card(_, saved) = after(&p, ID, not, Shell::Posix, false) else {
            panic!("a card")
        };
        assert_eq!(saved, None);
    }

    #[test]
    fn a_missing_permission_for_the_check_lets_the_pick_through_with_a_notice() {
        let dir = tempfile::tempdir().unwrap();
        let p = places(dir.path());
        let step = after(
            &p,
            "us.openai.gpt-6-luna",
            Access::NoPermission,
            Shell::Posix,
            true,
        );
        let Step::Through(Some(notice)) = step else {
            panic!("through, with a notice: {step:?}")
        };
        assert_eq!(
            notice,
            "access check skipped: no bedrock:GetFoundationModelAvailability permission"
        );
        // Nothing saved for a pick that goes through: `/model` saves as before.
        assert_eq!(
            crate::setup::Choice::load(&dir.path().join("repo")).model,
            None
        );
        // The notice shows on the row under the status line.
        let mut pane = crate::pane::PaneState::new(crate::pane::PaneInfo {
            model: "us.openai.gpt-6-luna".into(),
            enforced: false,
            standalone: true,
            session: "s".into(),
            color: false,
            mascot: false,
            animate: false,
            shift_enter: false,
            mascot_mode: govrun_mascot::ColorMode::None,
            version: "0.1.0".into(),
            connected: false,
            app_installed: false,
            app_configured: false,
            hosted: false,
            tile: false,
            window: 1_050_000,
            brief: false,
            launcher: false,
            colors16: false,
            caps: None,
        });
        pane.apply(crate::observer::PaneEvent::Notice(notice.clone()));
        assert_eq!(pane.notice_shown(), Some(notice.as_str()));
        // Available, or no answer at all: through, with nothing said.
        assert!(matches!(
            after(&p, "x", Access::Available, Shell::Posix, true),
            Step::Through(None)
        ));
        assert!(matches!(
            after(
                &p,
                "x",
                Access::Unknown("timeout".into()),
                Shell::Posix,
                true
            ),
            Step::Through(None)
        ));
    }
}
