//! `govrun voice …`: the voice model (OpenAI Whisper base.en) for
//! `/voice` in the harness: install it (after a yes), from a file, check
//! it, remove it. Never from inside a session: the agent cannot install
//! the model or turn voice on.

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Subcommand;
use govrun_voice::model;

macro_rules! out {
    ($($t:tt)*) => {{
        let _ = writeln!(std::io::stdout(), $($t)*);
    }};
}
macro_rules! err {
    ($($t:tt)*) => {{
        let _ = writeln!(std::io::stderr(), $($t)*);
    }};
}

#[derive(Subcommand, Debug)]
pub enum VoiceCmd {
    /// Download OpenAI's Whisper base.en model (148 MB) for /voice; asks
    /// first unless --yes. With --from, copies a file you already have.
    Install {
        /// Download without asking.
        #[arg(long)]
        yes: bool,
        /// Install from this file instead (checked against the pinned
        /// SHA-256).
        #[arg(long, value_name = "FILE")]
        from: Option<PathBuf>,
    },
    /// Delete the voice model.
    Remove,
    /// The model's path, size and check, and whether voice is on.
    Status,
}

pub fn cmd_voice(c: VoiceCmd) -> ExitCode {
    // A courtesy check, not a security boundary: an agent's shell can
    // unset the marker. What keeps voice safe is that the download takes
    // only the pinned file, and recording needs a person holding Space.
    // From a session only `status` runs.
    if !matches!(c, VoiceCmd::Status)
        && std::env::var_os(govrun_core::ext::SESSION_MARKER).is_some()
    {
        err!(
            "error: voice is set up by you, outside a session: run `govrun voice …` in your own terminal, or /voice in the harness"
        );
        return ExitCode::from(2);
    }
    let Some(dir) = model::models_dir() else {
        err!("error: no data folder for the voice model");
        return ExitCode::FAILURE;
    };
    match c {
        VoiceCmd::Status => status(&dir),
        VoiceCmd::Remove => match model::remove(&dir) {
            Ok(true) => {
                out!("removed {}", model::model_path(&dir).display());
                ExitCode::SUCCESS
            }
            Ok(false) => {
                out!("no voice model installed");
                ExitCode::SUCCESS
            }
            Err(e) => {
                err!("error: {e}");
                ExitCode::FAILURE
            }
        },
        VoiceCmd::Install { from: Some(f), .. } => match model::install_from(&f, &dir) {
            Ok(p) => {
                out!("{} installed: {}", model::MODEL_NAME, p.display());
                ExitCode::SUCCESS
            }
            Err(e) => {
                err!("error: {e}");
                ExitCode::FAILURE
            }
        },
        VoiceCmd::Install { yes, from: None } => install(&dir, yes),
    }
}

fn install(dir: &std::path::Path, yes: bool) -> ExitCode {
    if model::installed(dir) {
        match model::verify(dir) {
            Ok(()) => {
                out!(
                    "{} is installed and verified: {}",
                    model::MODEL_NAME,
                    model::model_path(dir).display()
                );
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                err!("the installed file fails its check ({e}): downloading it again");
                let _ = model::remove(dir);
            }
        }
    }
    let registry = match model::registry(std::env::var(model::REGISTRY_ENV).ok().as_deref()) {
        Ok(r) => r,
        Err(e) => {
            err!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    if !yes {
        if !std::io::stdin().is_terminal() {
            err!(
                "error: the download asks first; run `govrun voice install --yes` to download without asking"
            );
            return ExitCode::from(2);
        }
        out!("{}", model::INTRO);
        for f in model::facts() {
            out!("  · {f}");
        }
        let _ = write!(std::io::stdout(), "{} ", model::ask_line(dir));
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        if !matches!(line.trim(), "y" | "Y" | "yes") {
            out!("nothing downloaded");
            return ExitCode::SUCCESS;
        }
    }
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            err!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let tty = std::io::stderr().is_terminal();
    let mut shown = u64::MAX;
    let r = rt.block_on(model::download(dir, &registry, |done, total| {
        let mb = done / 1_000_000;
        if tty && mb != shown {
            shown = mb;
            let _ = write!(
                std::io::stderr(),
                "\rdownloading {} · {} / {}",
                model::MODEL_NAME,
                model::mb(done).trim_end_matches(" MB"),
                model::mb(total)
            );
        }
    }));
    if tty {
        let _ = writeln!(std::io::stderr());
    }
    match r {
        Ok(p) => {
            out!("{} installed: {}", model::MODEL_NAME, p.display());
            out!("turn it on in the harness with /voice");
            ExitCode::SUCCESS
        }
        Err(e) => {
            err!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn status(dir: &std::path::Path) -> ExitCode {
    let path = model::model_path(dir);
    let installed = model::installed(dir);
    let cfg = govrun_core::config::voice_from(&govrun_core::config::user_config_text());
    let yes = |b: bool| if b { "yes" } else { "no" };
    out!("voice: {}", model::MODEL_NAME);
    if !govrun_voice::AVAILABLE {
        out!("  {}", govrun_voice::NOT_IN_BUILD);
    }
    out!("  model      {}", path.display());
    let size = std::fs::metadata(&path).map(|m| m.len()).ok();
    match size {
        Some(n) => out!("  size       {} ({n} bytes)", model::mb(n)),
        None => out!("  size       {} to download", model::mb(model::PIN.size)),
    }
    out!("  installed  {}", yes(installed));
    let verified = match model::verify(dir) {
        Ok(()) => "yes".to_string(),
        Err(_) if !installed => "no".to_string(),
        Err(e) => format!("no: {e}"),
    };
    out!("  verified   {verified}");
    out!("  enabled    {}", yes(cfg.enabled));
    out!(
        "  mode       {}",
        if cfg.tap() {
            "tap (tap space to start, tap again to send)"
        } else {
            "on (hold space)"
        }
    );
    for f in model::facts() {
        out!("  · {f}");
    }
    out!(
        "  OpenAI's specification: {} · model card: {}",
        model::SPEC_URL,
        model::MODEL_CARD_URL
    );
    ExitCode::SUCCESS
}
