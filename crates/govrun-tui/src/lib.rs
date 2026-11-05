//! Renders GovRun's single-line status output.

mod ansi16;
pub mod brand;
mod caps;
pub mod glyphs;
pub mod markdown;
mod panels;
pub mod theme;
pub mod waiting;
mod welcome;
mod wordmark;

pub use ansi16::{
    SYSTEM16, nearest16, nearest256, sgr_color, sixteen_colors, to_system16, xterm256_rgb,
};
pub use brand::{
    AUTO_WORD, BY_SECUREVECTOR, BYLINE, COMPANY, DESCRIPTOR, EXIT_BRAND, FONT_LINE, HARNESS_BY,
    LAUNCH_HELP, LAUNCHER_LINE_OFF, LAUNCHER_LINE_OFF_SHORT, LAUNCHER_OFF, LAUNCHER_PHRASE, LEAD,
    MODE_ENFORCED, MODE_OBSERVED, PRODUCT, PRODUCT_LINE, TAGLINE, TAGLINE_SHORT, WELCOME_LINE,
    WELCOME_LINE_SHORT, brand_line, engine_name, font_line, identity, mode_display, title,
    tokens_text,
};
pub use caps::{apply_caps, caps_color, term_caps};
pub use glyphs::{ASCII_BORDER, glyph, glyph_in, rounded, rounded_in, square, square_in};
use govrun_core::{EngineId, VerdictKind, Visibility};
pub use govrun_mascot::{Paint, TermCaps};
pub use panels::{
    SHELL_TOOLS, calls_text, color_enabled, files_not_tracked, render_finished, render_flags,
    render_mascot_line, render_summary, render_welcome, rules_text, sanitize, welcome_banner,
    zone_of, zone_text,
};
pub use waiting::{
    DOT_FULL, DOT_HALF, DOT_SMALL, SHOW_ELAPSED_FROM, TICKS_PER_FRAME, WaitStyle, ascii_terminal,
    elapsed_text, full_at, took_text, waiting_dots, waiting_line, waiting_line_with, warden_tick,
};
pub use welcome::{
    LARGE_MIN_COLS, LARGE_MIN_ROWS, MascotMode, WELCOME_GAP, Welcome, ambient_scale, bot_rows,
    bot_rows_at, bot_rows_scaled, bot_rows_with, bot_size, bot_size_at, harness_by_line,
    idle_frame_key, welcome_block, welcome_scale,
};
pub use wordmark::{
    BLOCK_COLS, BLOCK_ROWS, GLYPH_COLS, GLYPH_ROWS, WORDMARK_ROWS, WORDMARK_ROWS_PLAIN,
    WORDMARK_TEXT, wordmark, wordmark_is_block, wordmark_width, wordmark_width_for,
};

/// The current state govrun renders into a status line.
pub struct Status {
    pub engine: EngineId,
    /// How much of the session govrun sees, as decided by the launch.
    pub visibility: Visibility,
    pub model: String,
    pub spend_usd: f64,
    pub last_verdict: Option<VerdictKind>,
    pub open_flags: u32,
    pub connected: bool,
}

/// Renders a `Status` into a single ` · `-joined line.
pub fn render_status(s: &Status) -> String {
    let verdict = s.last_verdict.map(|v| v.as_str()).unwrap_or("none");
    let tail = if s.connected {
        "connected"
    } else {
        "not connected: detection off"
    };
    format!(
        "engine: {} · visibility: {} · model: {} · spend: ${:.2} · verdict: {} · flags: {} · {}",
        s.engine.as_str(),
        s.visibility.as_str(),
        sanitize(&s.model),
        if s.spend_usd.is_finite() {
            s.spend_usd
        } else {
            0.0
        },
        verdict,
        s.open_flags,
        tail,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_connected_status() {
        let status = Status {
            engine: EngineId::ClaudeCode,
            visibility: EngineId::ClaudeCode.visibility(),
            model: "claude".to_string(),
            spend_usd: 1.5,
            last_verdict: Some(VerdictKind::Allow),
            open_flags: 2,
            connected: true,
        };
        let line = render_status(&status);
        assert_eq!(
            line,
            "engine: claude-code · visibility: hooks · model: claude · spend: $1.50 · verdict: allow · flags: 2 · connected"
        );
    }

    #[test]
    fn status_model_is_sanitized() {
        let status = Status {
            engine: EngineId::Native,
            visibility: EngineId::Native.visibility(),
            model: "m\x1b[2J\n".to_string(),
            spend_usd: 0.0,
            last_verdict: None,
            open_flags: 0,
            connected: true,
        };
        let line = render_status(&status);
        assert!(!line.contains('\x1b') && !line.contains('\n'));
    }

    #[test]
    fn non_finite_spend_prints_zero() {
        let status = Status {
            engine: EngineId::Native,
            visibility: EngineId::Native.visibility(),
            model: "m".to_string(),
            spend_usd: f64::NAN,
            last_verdict: None,
            open_flags: 0,
            connected: true,
        };
        assert!(render_status(&status).contains("spend: $0.00"));
    }

    #[test]
    fn status_uses_launch_visibility() {
        let status = Status {
            engine: EngineId::Codex,
            visibility: EngineId::Codex.visibility(),
            model: "gpt-5".to_string(),
            spend_usd: 0.0,
            last_verdict: None,
            open_flags: 0,
            connected: false,
        };
        assert_eq!(
            render_status(&status),
            "engine: codex · visibility: hooks · model: gpt-5 · spend: $0.00 · verdict: none · flags: 0 · not connected: detection off"
        );
    }

    #[test]
    fn renders_not_connected_status() {
        let status = Status {
            engine: EngineId::Native,
            visibility: EngineId::Native.visibility(),
            model: "claude".to_string(),
            spend_usd: 0.0,
            last_verdict: None,
            open_flags: 0,
            connected: false,
        };
        let line = render_status(&status);
        assert_eq!(
            line,
            "engine: govrun · visibility: full · model: claude · spend: $0.00 · verdict: none · flags: 0 · not connected: detection off"
        );
    }
}
