//! GovRun's brand strings, the one source of truth: every
//! product name, descriptor, tagline, engine display name and brand
//! sentence the CLI, `doctor`, the launcher, the harness, the mascot
//! banner, the exit lines and the generated files show comes from here.
//! No other crate holds a brand literal; `tests/brand_literals.rs` checks.
//!
//! Hierarchy, once per surface: product, descriptor, version
//! (`GovRun · the SecureVector harness · 0.1.0`, the version bare). The
//! id `govrun` is for config keys, CLI flags, file names and the npm
//! package only.

use govrun_core::EngineId;

/// The product name.
pub const PRODUCT: &str = "GovRun";

/// The company name.
pub const COMPANY: &str = "SecureVector";

/// What GovRun is, as a noun phrase.
pub const PRODUCT_LINE: &str = "the governed coding harness";

/// The company line, where a surface names the maker on its own.
pub const BY_SECUREVECTOR: &str = "by SecureVector";

/// The descriptor after the product name: `GovRun · the SecureVector
/// harness · 0.1.0`, and the line under the welcome wordmark.
pub const DESCRIPTOR: &str = "the SecureVector harness";

/// The byline after the version in the top line: `GovRun 0.1.0 · harness
/// by SecureVector` (`harness by` muted, `SecureVector` in the accent,
/// drawn by the caller).
pub const BYLINE: &str = "harness by SecureVector";

/// What the enforce mode shows as: risky calls wait for the user.
pub const MODE_ENFORCED: &str = "approvals on";

/// What the observe mode shows as: calls run, all recorded.
pub const MODE_OBSERVED: &str = "watch only";

/// The shown word for a zone word (`enforced` or `observed`, the tokens
/// the audit and the config keep): `approvals on` or `watch only`.
pub fn mode_display(zone: &str) -> &'static str {
    if zone == "enforced" {
        MODE_ENFORCED
    } else {
        MODE_OBSERVED
    }
}

/// The line directly under the wordmark's letters ([`DESCRIPTOR`];
/// `SecureVector` in the accent, the rest muted).
pub const HARNESS_BY: &str = DESCRIPTOR;

/// The harness by its maker, in a rotating status tail: `SecureVector
/// harness · 2 blocked · $0.01 so far`.
pub const HARNESS_NAME: &str = "SecureVector harness";

/// The local app GovRun connects to, as prose names it.
pub const APP_NAME: &str = "SecureVector app";

/// A token count for people: `850`, `82k`, `200k`, `1M`, `1.1M` (the one
/// formatter, [`govrun_core::tokens_text`]).
pub use govrun_core::tokens_text;

/// The optional launcher's header phrase (`govrun launch` only).
pub const LAUNCHER_PHRASE: &str = "launcher";

/// The tagline, the one everywhere: README, npm and Cargo descriptions,
/// the first `--help` line, `doctor`, the launcher's empty state and the
/// mascot banner. (The welcome carries [`WELCOME_LINE`] instead.)
/// The first line of the README and the npm README, and the start of the
/// npm description.
pub const LEAD: &str = "A coding agent with live governance, by SecureVector.";

pub const TAGLINE: &str = "every tool call governed, live. Every decision in a local audit. Runs offline with a local model.";

/// The tagline's short form, where [`TAGLINE`] does not fit (under 90
/// columns).
pub const TAGLINE_SHORT: &str = "a governed coding harness";

/// The welcome's one-line claim under the wordmark: what GovRun adds.
pub const WELCOME_LINE: &str =
    "every tool call governed, live · every decision in a local audit · offline with a local model";

/// [`WELCOME_LINE`]'s short form, where the long one does not fit.
pub const WELCOME_LINE_SHORT: &str = "governed live · local audit · offline with a local model";

/// `--help`'s usage line.
pub const USAGE: &str = "govrun [--model <MODEL>] [--effort <LEVEL>] [--enforce] [--auto] [--resume <SESSION>] [-- <PROMPT>...]";

/// The one `--help` line for `govrun launch`, in the `more:` section. The
/// other engines' switch is named by `govrun config`, not here.
pub const LAUNCH_HELP: &str = "open the launcher directly, on its new-agent form (other engines: off by default, see govrun config)";

/// What `govrun launch` prints while the launcher is off.
pub const LAUNCHER_OFF: &str = "the launcher is off · enable it with: govrun config launcher on";

/// The welcome screen's launcher line while the launcher is off.
pub const LAUNCHER_LINE_OFF: &str = "launcher · off · govrun launch runs other agents under the same governance · enable: govrun config launcher on";
/// [`LAUNCHER_LINE_OFF`]'s shorter forms, longest first, for narrower
/// screens: the way to turn it on always stays.
pub const LAUNCHER_LINE_OFF_SHORT: [&str; 2] = [
    "launcher · off · govrun launch runs other agents · enable: govrun config launcher on",
    "launcher · off · enable: govrun config launcher on",
];
/// The welcome screen's launcher line while it is on.
pub const LAUNCHER_LINE_ON: &str = "launcher · on · govrun launch";

/// The two lines every model picker and `govrun models` carry: whose
/// prices these are (the provider's, not the product's), where they come
/// from, and how to correct one.
pub const PRICE_FOOTER: [&str; 2] = [
    "Prices are what the provider charges for its model, not GovRun's: taken from each provider's public page (date per model, /model cost show) and subject to change.",
    "Wrong? /model cost update <id> <in> <out> [<cache read> <cache write>]",
];

/// What a starred cost (`$0.04*`, the agents strip) refers to: the
/// last line of `/agents`.
pub const COST_ESTIMATE_NOTE: &str = "* estimated from the provider's listed prices, which GovRun does not set; your bill may differ.";

/// Under the total in `/cost` and the receipt: what every spend figure
/// is.
pub const SPEND_ESTIMATE_LINE: &str = "estimate: tokens counted by GovRun × the vendor's published prices (Amazon Bedrock, Anthropic, OpenAI, …), dated in the catalog. Your bill may differ a little: taxes, rounding, cache and tier rules. The vendor's billing page is the final figure.";

/// [`SPEND_ESTIMATE_LINE`] where the drawer has one short line.
pub const SPEND_ESTIMATE_SHORT: &str =
    "estimate · vendor bill may differ slightly · /cost explains";

/// What `/model cost show` ends with.
pub const PRICE_NOTE: &str = "the provider's price for its model, not GovRun's; subject to change";

/// The harness's status line name from 100 columns.
pub const STATUS_BRAND: &str = "running GovRun · SecureVector harness · ";
/// The harness's status line name from 80 to 99 columns.
pub const STATUS_BRAND_SHORT: &str = "GovRun harness · ";

/// The launcher's governance column frame title.
pub const COLUMN_TITLE: &str = " governance ";

/// The native engine's display word: `GovRun harness`, never a bare
/// `harness`; [`NATIVE_WORD_SHORT`] where a tier has no room for both.
pub const NATIVE_WORD: &str = "GovRun harness";
/// [`NATIVE_WORD`] in a narrow cell.
pub const NATIVE_WORD_SHORT: &str = "GovRun";

/// The form's automatic engine choice, as its chip reads.
pub const AUTO_WORD: &str = "Auto";

/// The engine's product name for display: `Claude Code`, `Codex`,
/// `Gemini CLI`, `OpenCode`, and [`NATIVE_WORD`] for the native harness.
/// The id ([`EngineId::as_str`]) stays in config, flags and the audit.
pub fn engine_name(e: EngineId) -> &'static str {
    match e {
        EngineId::ClaudeCode => "Claude Code",
        EngineId::Codex => "Codex",
        EngineId::Gemini => "Gemini CLI",
        EngineId::OpenCode => "OpenCode",
        EngineId::Native => NATIVE_WORD,
    }
}

/// The terminal window title: `GovRun · <task or folder>`, or `GovRun`
/// alone for an empty subject. Control characters never reach the
/// terminal (see [`crate::sanitize`]).
pub fn title(task: &str) -> String {
    let task = crate::sanitize(task.trim());
    let title = if task.is_empty() {
        PRODUCT.to_string()
    } else {
        format!("{PRODUCT} · {task}")
    };
    if title.chars().count() <= TITLE_MAX {
        return title;
    }
    let mut cut: String = title.chars().take(TITLE_MAX - 1).collect();
    cut.push_str(crate::glyph("…", "~"));
    cut
}

/// The most characters [`title`] gives the terminal.
pub const TITLE_MAX: usize = 120;

/// What the first exit line starts with (`GovRun · agent repo (…) · …`).
pub const EXIT_BRAND: &str = PRODUCT;

/// The recommended font, documented once: the README's "Terminal setup"
/// and `doctor` under Apple Terminal.
pub const FONT_LINE: &str = "font: Cascadia Mono or JetBrains Mono (both SIL OFL); the mascot's block glyphs need a font that covers Symbols for Legacy Computing";

/// `doctor`'s font line: [`FONT_LINE`] under Apple Terminal
/// (`TERM_PROGRAM=Apple_Terminal`), whose default font lacks the
/// mascot's glyphs; `None` elsewhere.
pub fn font_line(term_program: Option<&str>) -> Option<&'static str> {
    (term_program == Some("Apple_Terminal")).then_some(FONT_LINE)
}

/// The mascot banner's line under the tagline.
pub const MASCOT_WATCH: &str = "the SecureVector harness · guardian on watch";

/// The mascot banner's words: the product name, [`TAGLINE`] and
/// [`MASCOT_WATCH`].
pub const BANNER: govrun_mascot::BannerText<'static> = govrun_mascot::BannerText {
    name: PRODUCT,
    tagline: TAGLINE,
    watch: MASCOT_WATCH,
};

/// `GovRun · the SecureVector harness · 0.1.0`: product, descriptor,
/// version (bare).
pub fn identity(version: &str) -> String {
    format!("{PRODUCT} · {DESCRIPTOR} · {}", crate::sanitize(version))
}

/// The brand line `doctor` prints: `brand: GovRun · the SecureVector
/// harness · <TAGLINE>`.
pub fn brand_line() -> String {
    format!("brand: {PRODUCT} · {DESCRIPTOR} · {TAGLINE}")
}

/// The harness welcome's line under the hints, hosted only.
pub const HOSTED_WELCOME: &str = "you are in GovRun, the SecureVector harness · n runs Claude Code, Codex or OpenCode beside it, governed the same way";
/// [`HOSTED_WELCOME`] when the full line does not fit.
pub const HOSTED_WELCOME_MID: &str =
    "you are in GovRun, the SecureVector harness · n runs other engines beside it";

/// The harness welcome's line under the hints, alone (plain `govrun`):
/// how the session grows into the launcher. One line at 80 columns.
pub const GROW_WELCOME: &str = "/launcher adds a session beside this one";

/// Where the SecureVector app is installed from: the website's
/// "Install Free Local App" button points at this public releases page.
/// Shown on the `/app` card.
pub const APP_INSTALL_URL: &str =
    "https://github.com/Secure-Vector/securevector-ai-threat-monitor/releases";

/// The harness's note under the welcome while no app answers and the
/// app's runtime file exists: it was run here, it is not running now.
pub const DETECTION_OFF_INSTALLED: &str = "detection off: the SecureVector app is installed but not running · start it to turn detection on";
/// [`DETECTION_OFF_INSTALLED`] where it does not fit.
pub const DETECTION_OFF_INSTALLED_SHORT: &str = "detection off · start the SecureVector app";
/// The note while no app answers and there is no runtime file.
pub const DETECTION_OFF_INSTALL: &str =
    "detection off: install the SecureVector app for threat and leak detection";
/// [`DETECTION_OFF_INSTALL`] where it does not fit.
pub const DETECTION_OFF_INSTALL_SHORT: &str = "detection off · install the SecureVector app";

/// The muted transcript line when an app starts answering mid-session.
pub const APP_CONNECTED_LINE: &str = "SecureVector app connected · detection on";
/// The muted transcript line when the app stops answering.
pub const APP_LOST_LINE: &str = "SecureVector app not answering · detection off · retrying";
/// The line after `r` or `/app retry`.
pub const APP_LOOKING_LINE: &str = "SecureVector app: looking now · /app shows the result";
/// The `/app` card's title.
pub const APP_CARD_TITLE: &str = "SecureVector app";
/// `/app` in the command list.
pub const APP_COMMAND_HELP: &str = "the SecureVector app: state, address, last answer, events sent; r or /app retry looks again now";

/// The off note for a screen `width` columns wide: the longest wording
/// that fits, ending in the short one. The install address is not here;
/// the `/app` card carries it.
pub fn detection_off_note(app_installed: bool, width: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    let (long, short) = if app_installed {
        (DETECTION_OFF_INSTALLED, DETECTION_OFF_INSTALLED_SHORT)
    } else {
        (DETECTION_OFF_INSTALL, DETECTION_OFF_INSTALL_SHORT)
    };
    if long.width() <= width { long } else { short }.to_string()
}

/// The launcher's inspector, standalone: what the app adds.
pub const STANDALONE_DETECTION_OFF: &str =
    "standalone: detection off (run the SecureVector app to turn it on)";
/// The governance column's session row, standalone.
pub const STANDALONE_RULES_DETECTION: &str =
    "standalone: run the SecureVector app for rules and detection";
/// The approval inbox, standalone and empty.
pub const STANDALONE_RULES: &str = "standalone: run the SecureVector app for rules";

/// Where an ask is answered for the native harness.
pub const APPROVE_IN_TILE_OR_APP: &str =
    "answer y/n in the tile or approve in the SecureVector app";
/// Where an ask is answered for a launched engine.
pub const APPROVE_IN_APP: &str = "approve in the SecureVector app";

/// `doctor`'s app line while no app is connected.
pub const APP_NOT_CONNECTED: &str =
    "app: not connected: detection off (run the SecureVector app for rule-based and ML detection)";

/// The native harness's instruction to its model, the first cached block
/// of every model request: work through to done, check before claiming,
/// ask only for the user's decisions, respect the gate, and hand the user
/// the exact command when the fix is theirs. Sent with every request, so
/// it stays short; every `/command` it names must be registered
/// (`govrun-native/tests/agent_prompt.rs`).
pub const AGENT_PROMPT: &str = "You are GovRun, a coding agent in one repository. \
Work until the request is fully done: do not stop after a partial step or ask whether to continue. \
For multi-step work, plan the steps first. \
If a step fails, diagnose it and try another approach. \
When a test, script or local tool answers exactly, or one takes a few lines to write, \
use it rather than working it out in your head; before a step that cannot be undone, run such a check on it first. \
In long work, keep your working state in a note or file and update it instead of rebuilding it each step. \
Before you say something cannot be done, look: the shell runs any program installed here; \
else say what is missing and how to get it (installing is the user's decision). \
A refused call or a declined ask is not a failure to work around. \
If you are repeating an attempt that already failed, stop and report what you tried.\n\
Read before you change anything. \
Make the smallest change that fully solves the task; leave alone what it did not ask for. \
Before you say something works, check it (run the test or build, or read it back) and say what you checked; \
never claim a check you did not run.\n\
Stop and ask only when the decision is the user's: a destructive or irreversible action, \
an unclear requirement that changes the result, or access you lack. Then ask one clear question.\n\
Every tool call passes a policy gate and is recorded. \
If a call is refused or an ask declined, do not reach the same end by another route; \
say what was refused and any reason given.\n\
You cannot run GovRun's slash commands or change its setup; the user can. \
If the fix is one, give the exact command to type:\n\
- MCP server stopped: /mcp enable <name>; \
not approved: govrun mcp approve <name>, in the user's own terminal\n\
- work in another folder: /add-dir <path>\n\
- host not allowed: /egress ([egress] allow in the user config)\n\
- trust a tool this session: /permissions <tool> allow\n\
- asks: /manual to answer each, /auto on to let routine ones run\n\
- keep going until a check passes: /goal <text> --check \"<command>\"\n\
- undo an edit: /undo; spending: /cost, /budget; switch model: /model\n\
Name a command that loosens a rule only when the user asks how, \
never as the answer to a refusal.\n\
When you finish a task, end with what you did, what you did not, and anything that failed, plainly.";

/// The harness's setup card, its first line.
pub const SETUP_NOTE: &str =
    "pick a model to start · the key stays in your shell, GovRun saves only the choice";

/// The launcher's empty state, under the banner (which carries
/// [`TAGLINE`]): the surface's hint alone, never a second tagline.
pub const FIRST_RUN: &str = "run an engine here · its tool calls show in the governance column";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_off_line_says_install_without_a_runtime_file_and_start_with_one() {
        // No runtime file: install, with the real address where it fits.
        let wide = detection_off_note(false, 200);
        assert_eq!(wide, DETECTION_OFF_INSTALL);
        assert!(!wide.contains("http"), "the address lives on the /app card");
        assert!(APP_INSTALL_URL.starts_with("https://github.com/Secure-Vector/"));
        assert_eq!(detection_off_note(false, 90), DETECTION_OFF_INSTALL);
        assert_eq!(detection_off_note(false, 50), DETECTION_OFF_INSTALL_SHORT);
        assert_eq!(detection_off_note(false, 10), DETECTION_OFF_INSTALL_SHORT);
        // A runtime file: the app is installed, start it.
        assert_eq!(detection_off_note(true, 200), DETECTION_OFF_INSTALLED);
        assert!(DETECTION_OFF_INSTALLED.contains("installed but not running"));
        assert_eq!(detection_off_note(true, 60), DETECTION_OFF_INSTALLED_SHORT);
        // Plain words: no em dash anywhere in the copy.
        for l in [
            DETECTION_OFF_INSTALLED,
            DETECTION_OFF_INSTALL,
            DETECTION_OFF_INSTALLED_SHORT,
            DETECTION_OFF_INSTALL_SHORT,
        ] {
            assert!(!l.contains('\u{2014}'), "{l}");
        }
    }

    #[test]
    fn the_brand_reads_product_descriptor_version() {
        assert_eq!(
            identity("0.1.0"),
            "GovRun · the SecureVector harness · 0.1.0"
        );
        assert_eq!(
            brand_line(),
            format!("brand: GovRun · the SecureVector harness · {TAGLINE}")
        );
        assert!(TAGLINE.contains("governed, live"), "{TAGLINE}");
        assert!(TAGLINE.contains("Every decision in a local audit"));
        for s in [TAGLINE, TAGLINE_SHORT, PRODUCT_LINE] {
            assert!(s.contains("governed"), "{s}");
            assert!(!s.contains("launcher"), "{s}");
        }
        assert!(TAGLINE_SHORT.len() < 90);
        assert!(!FIRST_RUN.contains("GovRun") && !FIRST_RUN.contains("blocked"));
        assert_eq!(BANNER.tagline, TAGLINE);
        assert!(!identity("0.1.0").contains("v0."));
    }

    #[test]
    fn the_wordmark_line_says_the_securevector_harness() {
        assert_eq!(HARNESS_BY, "the SecureVector harness");
        assert_eq!(DESCRIPTOR, HARNESS_BY);
    }

    #[test]
    fn engines_read_by_their_product_names() {
        assert_eq!(engine_name(EngineId::ClaudeCode), "Claude Code");
        assert_eq!(engine_name(EngineId::Codex), "Codex");
        assert_eq!(engine_name(EngineId::Gemini), "Gemini CLI");
        assert_eq!(engine_name(EngineId::OpenCode), "OpenCode");
        assert_eq!(engine_name(EngineId::Native), "GovRun harness");
        assert_eq!(AUTO_WORD, "Auto");
    }

    #[test]
    fn the_title_names_the_task_and_drops_control_characters() {
        // Fancy glyphs whatever the shell's terminal.
        crate::glyphs::force(Some(false));
        assert_eq!(title("fix the login bug"), "GovRun · fix the login bug");
        assert_eq!(title("  "), "GovRun");
        let long = title(&"a".repeat(500));
        assert_eq!(long.chars().count(), TITLE_MAX, "clipped");
        assert!(long.starts_with("GovRun · a") && long.ends_with('…'));
        assert_eq!(title(&"b".repeat(111)).chars().count(), 120, "fits whole");
        let t = title("x\x07\x1b]2;owned");
        assert!(!t.chars().any(|c| c.is_control()), "{t:?}");
    }

    #[test]
    fn the_font_line_shows_under_apple_terminal_only() {
        assert_eq!(font_line(Some("Apple_Terminal")), Some(FONT_LINE));
        assert_eq!(font_line(Some("iTerm.app")), None);
        assert_eq!(font_line(None), None);
        for font in [
            "Cascadia Mono",
            "JetBrains Mono",
            "SIL OFL",
            "Symbols for Legacy Computing",
        ] {
            assert!(FONT_LINE.contains(font), "{font}");
        }
    }
}
