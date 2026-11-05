//! Where the session is, for the row under the input: the shell's folder
//! (it follows `cd`), the home folder shown as `~`, clipped from the left,
//! and the branch read from the repository's `HEAD` file (no git process).

use std::path::{Path, PathBuf};

use unicode_width::UnicodeWidthChar;

/// The longest the folder shows, in cells.
pub const CWD_MAX: usize = 40;
/// The folder when the row is narrow.
pub const CWD_SHORT: usize = 20;

/// `path` with the home folder as `~`.
pub fn home_short(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// `s` in at most `max` cells, its start replaced by `…` when cut.
pub fn clip_left(s: &str, max: usize) -> String {
    let w: usize = s.chars().map(|c| c.width().unwrap_or(0)).sum();
    if w <= max {
        return s.to_string();
    }
    let mut kept: Vec<char> = Vec::new();
    let mut used = 1;
    for c in s.chars().rev() {
        let cw = c.width().unwrap_or(0);
        if used + cw > max {
            break;
        }
        used += cw;
        kept.push(c);
    }
    kept.reverse();
    format!(
        "{}{}",
        govrun_tui::glyph("…", "<"),
        kept.into_iter().collect::<String>()
    )
}

/// The `.git` folder of the repository holding `dir` (a `.git` file
/// pointing elsewhere is followed).
fn git_dir(dir: &Path) -> Option<PathBuf> {
    for d in dir.ancestors() {
        let g = d.join(".git");
        if g.is_dir() {
            return Some(g);
        }
        if g.is_file() {
            let text = std::fs::read_to_string(&g).ok()?;
            let rel = text.trim().strip_prefix("gitdir:")?.trim();
            let p = PathBuf::from(rel);
            return Some(if p.is_absolute() { p } else { d.join(p) });
        }
    }
    None
}

/// The branch of the repository holding `dir`: the branch name, a short
/// hash for a detached head; `None` outside a repository.
pub fn branch_of(dir: &Path) -> Option<String> {
    let head = std::fs::read_to_string(git_dir(dir)?.join("HEAD")).ok()?;
    let head = head.trim();
    match head.strip_prefix("ref:") {
        Some(r) => {
            let r = r.trim();
            Some(r.strip_prefix("refs/heads/").unwrap_or(r).to_string())
        }
        None => Some(head.chars().take(7).collect()),
    }
}

/// The row's place text: the folder in at most `max` cells, then
/// ` · <branch>` when given.
pub fn place_text(cwd: &str, branch: Option<&str>, max: usize) -> String {
    let c = clip_left(cwd, max);
    match branch {
        Some(b) => format!("{c} · {}", govrun_tui::sanitize(b)),
        None => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_is_tilde_and_long_folders_clip_from_the_left() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let home = Path::new("/Users/me");
        assert_eq!(
            home_short(Path::new("/Users/me/src/x"), Some(home)),
            "~/src/x"
        );
        assert_eq!(home_short(home, Some(home)), "~");
        assert_eq!(home_short(Path::new("/opt/x"), Some(home)), "/opt/x");
        let long = "~/a/very/long/path/that/goes/on/and/on/for/ever/repo";
        let c = clip_left(long, 20);
        assert!(c.starts_with('…') && c.ends_with("ever/repo"), "{c}");
        assert_eq!(c.chars().count(), 20);
        assert_eq!(clip_left("~/x", 40), "~/x");
    }

    #[test]
    fn the_branch_comes_from_head() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(branch_of(d.path()), None);
        let git = d.path().join(".git");
        std::fs::create_dir_all(&git).unwrap();
        std::fs::write(git.join("HEAD"), "ref: refs/heads/feat/x\n").unwrap();
        let sub = d.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(branch_of(&sub).as_deref(), Some("feat/x"));
        std::fs::write(git.join("HEAD"), "0123456789abcdef\n").unwrap();
        assert_eq!(branch_of(&sub).as_deref(), Some("0123456"));
        assert_eq!(place_text("~/r", Some("main"), 40), "~/r · main");
    }
}
