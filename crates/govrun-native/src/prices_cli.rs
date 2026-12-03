//! Price refresh: brings the model prices up to date from the price file
//! published in the GovRun repository, without a new release. Shared by
//! `govrun prices check|reset|show` and the pane's `/prices`. The built-in
//! catalog is never changed; an applied price lands in the user's price
//! file (`<config dir>/prices.toml`).
//!
//! Nothing here runs unless the user runs the command: there is no check
//! at start-up and no timer ([`checks_on_its_own`]).

use std::io::Write;
use std::path::Path;

use govrun_core::config::{PriceRefresh, PricesConfig};
use govrun_provider::Catalog;
use govrun_provider::prices::{
    self, AUTHORITY, Change, Comparison, Meta, OVERRIDE_FILE, PriceFile, Reset, compare,
    load_override, parse_published, render_override, shown, url_in_force, with_changes,
    write_override,
};
use govrun_tools::getfile::{GetError, Got, Request};

const STAY: &str = "the built-in prices stay";
/// A copy read less than this long ago is used without a request.
const MIN_INTERVAL_MINUTES: i64 = 15;
/// After this many days `show` and `/cost` suggest a new check.
pub const RECHECK_DAYS: i64 = 30;
/// The copy of the price file under the data folder: `prices.json` and
/// `meta.json` (`url`, `etag`, `last_modified`, `checked` as RFC 3339,
/// `sha256` of the body). A copy is used only for the same address and
/// when its hash matches, and goes through the same checks as a download.
pub const CACHE_DIR: &str = "prices-cache";
const CACHE_BODY: &str = "prices.json";
const CACHE_META: &str = "meta.json";
/// Held while the user's price file is read, changed and written.
const LOCK_FILE: &str = "prices.lock";

/// Where the run happens, read from the session marker the harness sets
/// on every process it starts ([`govrun_core::ext::SESSION_MARKER`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    /// The user's own terminal, or the user's own `/prices` in the pane.
    Outside,
    /// Inside a session, on a call the user answered `y` to on its
    /// `harness-config` ask: changes within the rules with `--apply`, no
    /// prompt.
    Asked,
    /// Inside a session without that answer: the table only.
    Unasked,
}

impl Session {
    pub fn from_marker(marker: Option<&std::ffi::OsStr>) -> Session {
        match marker {
            None => Session::Outside,
            Some(m) if m == govrun_core::ext::SESSION_ASKED => Session::Asked,
            Some(_) => Session::Unasked,
        }
    }
}

/// The lock on the user's price file, or the line saying why not.
fn lock(ctx: &Ctx) -> Result<govrun_audit::FileLock, String> {
    std::fs::create_dir_all(ctx.config_dir)
        .map_err(|e| format!("could not create {}: {e}", ctx.config_dir.display()))?;
    match govrun_audit::try_lock_file(&ctx.config_dir.join(LOCK_FILE)) {
        Ok(Some(l)) => Ok(l),
        Ok(None) => Err(
            "another govrun prices run is changing the price file · try again when it ends"
                .to_string(),
        ),
        Err(e) => Err(format!("could not lock the price file: {e}")),
    }
}

/// What a run needs from its surroundings.
pub struct Ctx<'a> {
    pub config_dir: &'a Path,
    pub data_dir: &'a Path,
    /// The user config's text (`[prices]` is read from it, never from a
    /// repository's policy).
    pub user_config: &'a str,
    /// The offline profile is in force: no request is made.
    pub offline: bool,
    /// Standard input and output are a terminal: the run may ask.
    pub tty: bool,
    pub session: Session,
    pub now: chrono::DateTime<chrono::Utc>,
}

/// The download (the governed [`govrun_tools::getfile::get_file`] in the
/// binary, a fake in tests).
pub type Fetch<'a> = dyn FnMut(&Request<'_>) -> Result<Got, GetError> + 'a;
/// One audit row per line.
pub type Audit<'a> = dyn FnMut(&str) -> Result<(), String> + 'a;

/// Whether prices are checked without the user running the command. Never
/// in this build: `[prices] refresh = "weekly"` is read and kept, and
/// acts only when a later version adds it.
pub fn checks_on_its_own(cfg: &PricesConfig) -> bool {
    let _ = cfg.refresh;
    false
}

fn line(out: &mut dyn Write, text: impl AsRef<str>) {
    let _ = writeln!(out, "{}", text.as_ref());
}

/// `$5.00`; four places for a price under ten cents (`$0.0750`).
pub fn money(v: f64) -> String {
    if v != 0.0 && v.abs() < 0.1 {
        format!("${v:.4}")
    } else {
        format!("${v:.2}")
    }
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', '?', '#']).next().unwrap_or("").to_string()
}

fn when(t: chrono::DateTime<chrono::Utc>) -> String {
    t.format("%Y-%m-%d %H:%M UTC").to_string()
}

#[derive(Debug, Clone)]
struct CacheMeta {
    url: String,
    etag: Option<String>,
    last_modified: Option<String>,
    /// When the server last confirmed this copy, RFC 3339.
    checked: String,
    sha256: String,
}

impl CacheMeta {
    fn to_json(&self) -> String {
        serde_json::json!({
            "url": self.url,
            "etag": self.etag,
            "last_modified": self.last_modified,
            "checked": self.checked,
            "sha256": self.sha256,
        })
        .to_string()
    }

    fn from_json(bytes: &[u8]) -> Option<CacheMeta> {
        let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
        Some(CacheMeta {
            url: s("url")?,
            etag: s("etag"),
            last_modified: s("last_modified"),
            checked: s("checked")?,
            sha256: s("sha256")?,
        })
    }
}

/// The copy on disk for `url`, when its hash still matches.
fn cached(dir: &Path, url: &str) -> Option<(CacheMeta, Vec<u8>)> {
    let meta = CacheMeta::from_json(&std::fs::read(dir.join(CACHE_META)).ok()?)?;
    let body = std::fs::read(dir.join(CACHE_BODY)).ok()?;
    (meta.url == url && govrun_core::fsutil::sha256_hex(&body) == meta.sha256)
        .then_some((meta, body))
}

fn save_cache(dir: &Path, meta: &CacheMeta, body: &[u8]) {
    // A cache that cannot be written only costs a request next time.
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(dir.join(CACHE_BODY), body);
    let _ = govrun_core::fsutil::write_atomic(&dir.join(CACHE_META), &meta.to_json());
}

/// The file's bytes, when they were confirmed, and the copy's record to
/// save (none when the copy on disk was used as it is).
type FileRead = (Vec<u8>, chrono::DateTime<chrono::Utc>, Option<CacheMeta>);

/// The file's bytes and when they were confirmed, from the copy on disk
/// within [`MIN_INTERVAL_MINUTES`], else by a conditional request. The
/// new copy is saved only after it parses.
fn read_file(ctx: &Ctx, url: &str, fetch: &mut Fetch) -> Result<FileRead, String> {
    let dir = ctx.data_dir.join(CACHE_DIR);
    let copy = cached(&dir, url);
    if let Some((m, body)) = &copy
        && let Ok(t) = chrono::DateTime::parse_from_rfc3339(&m.checked)
        && ctx.now.signed_duration_since(t) < chrono::Duration::minutes(MIN_INTERVAL_MINUTES)
        && ctx.now >= t
    {
        return Ok((body.clone(), t.into(), None));
    }
    let req = Request {
        url,
        etag: copy.as_ref().and_then(|(m, _)| m.etag.as_deref()),
        last_modified: copy.as_ref().and_then(|(m, _)| m.last_modified.as_deref()),
    };
    match fetch(&req).map_err(|e| e.to_string())? {
        Got::NotModified => {
            let (mut m, body) = copy.ok_or_else(|| {
                format!("{} answered not modified with no copy here", host_of(url))
            })?;
            m.checked = ctx.now.to_rfc3339();
            Ok((body, ctx.now, Some(m)))
        }
        Got::Body {
            bytes,
            etag,
            last_modified,
        } => {
            let m = CacheMeta {
                url: url.to_string(),
                etag,
                last_modified,
                checked: ctx.now.to_rfc3339(),
                sha256: govrun_core::fsutil::sha256_hex(&bytes),
            };
            Ok((bytes, ctx.now, Some(m)))
        }
    }
}

/// The lines of the table: the changes within the rules, then the held
/// ones on their own with the rule that held each, then the counts, the
/// refusals and the authority line.
pub fn table_lines(cmp: &Comparison) -> Vec<String> {
    let mut out = Vec::new();
    let name = |c: &Change| format!("{} · {}", c.provider, c.id);
    let arrow = |c: &Change, i: usize| format!("{} → {}", money(c.old[i]), money(c.new[i]));
    let w_name = cmp
        .changes
        .iter()
        .map(|c| name(c).chars().count())
        .max()
        .unwrap_or(5)
        .clamp(5, 40);
    let w_in = cmp
        .changes
        .iter()
        .map(|c| arrow(c, 0).chars().count())
        .max()
        .unwrap_or(5)
        .max(5);
    let w_out = cmp
        .changes
        .iter()
        .map(|c| arrow(c, 1).chars().count())
        .max()
        .unwrap_or(6)
        .max(6);
    let row = |c: &Change| {
        let mut l = vec![format!(
            "{:<w_name$}  {:<w_in$}  {:<w_out$}  {}",
            name(c),
            arrow(c, 0),
            arrow(c, 1),
            c.source_date
        )];
        let mut cache = Vec::new();
        if c.old[2] != c.new[2] {
            cache.push(format!("cache read {}", arrow(c, 2)));
        }
        if c.old[3] != c.new[3] {
            cache.push(format!("cache write {}", arrow(c, 3)));
        }
        if !cache.is_empty() {
            l.push(format!("  {}", cache.join(" · ")));
        }
        if let Some(u) = &c.source_url {
            l.push(format!("  source {u}"));
        }
        l
    };
    if !cmp.changes.is_empty() {
        out.push(format!(
            "{:<w_name$}  {:<w_in$}  {:<w_out$}  source date",
            "model", "input", "output"
        ));
    }
    for c in cmp.changes.iter().filter(|c| c.hold.is_none()) {
        out.extend(row(c));
    }
    let held: Vec<&Change> = cmp.changes.iter().filter(|c| c.hold.is_some()).collect();
    if !held.is_empty() {
        out.push("held, each needs its own yes:".to_string());
        for c in held {
            out.extend(row(c));
            out.push(format!("  held: {}", c.hold.as_deref().unwrap_or_default()));
        }
    }
    out.push(format!(
        "{} changed · {} current · {} not checked (no row in the file)",
        cmp.changes.len(),
        cmp.unchanged,
        cmp.not_checked.len()
    ));
    for r in &cmp.refused {
        out.push(format!("refused: {r}"));
    }
    out.push(AUTHORITY.to_string());
    out
}

/// A read and compared price file, ready to apply.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub url: String,
    pub sha256: String,
    pub checked: chrono::DateTime<chrono::Utc>,
    pub cmp: Comparison,
    /// The header, the table and the counts, as shown.
    pub lines: Vec<String>,
}

/// Reads the price file (or the recent copy) and compares it with the
/// prices in use for `providers` (all when empty). `Err` is the exit
/// code and the one line to show: 2 for an unknown provider, else 1.
pub fn prepare(
    ctx: &Ctx,
    providers: &[String],
    fetch: &mut Fetch,
) -> Result<Prepared, (i32, String)> {
    let cfg = govrun_core::config::prices_from(ctx.user_config);
    let url = url_in_force(&cfg).map_err(|e| (1, e))?;
    if ctx.offline {
        return Err((
            1,
            format!("offline profile: prices are not checked and nothing is sent · {STAY}"),
        ));
    }
    let bundled = Catalog::bundled();
    let known = known_providers(&bundled);
    if let Some(bad) = providers.iter().find(|p| !known.contains(p)) {
        return Err((
            2,
            format!(
                "unknown provider {} · one of: {}",
                shown(bad, 40),
                known.join(", ")
            ),
        ));
    }
    let (bytes, checked, new_cache) =
        read_file(ctx, &url, fetch).map_err(|e| (1, format!("{e} · {STAY}")))?;
    let file = parse_published(&bytes).map_err(|e| (1, format!("{e} · {STAY}")))?;
    if let Some(m) = &new_cache {
        save_cache(&ctx.data_dir.join(CACHE_DIR), m, &bytes);
    }
    let mut lines = vec![format!(
        "price file from {} · generated {} · checked {}",
        host_of(&url),
        shown(&file.generated, 40),
        when(checked)
    )];
    let existing = match load_override(ctx.config_dir, &bundled) {
        Ok(f) => f,
        Err(e) => {
            lines.push(e);
            None
        }
    };
    let current = match &existing {
        Some(f) => bundled.clone().with_price_file(f),
        None => bundled.clone(),
    };
    let cmp = compare(&bundled, &current, &file, providers);
    lines.extend(table_lines(&cmp));
    Ok(Prepared {
        url,
        sha256: govrun_core::fsutil::sha256_hex(&bytes),
        checked,
        cmp,
        lines,
    })
}

/// The providers the bundled catalog ships, sorted.
pub fn known_providers(bundled: &Catalog) -> Vec<String> {
    let mut known: Vec<String> = bundled.iter().map(|m| m.provider.clone()).collect();
    known.sort_unstable();
    known.dedup();
    known
}

/// Applies `chosen` to the user's price file: each change's audit row
/// first (a change the audit cannot hold is not made), then the file,
/// read again and written under the lock. The line to show.
pub fn apply(
    ctx: &Ctx,
    p: &Prepared,
    chosen: &[&Change],
    audit: &mut Audit,
) -> Result<String, String> {
    if ctx.session == Session::Unasked {
        return Err("inside a session: nothing applied".to_string());
    }
    let _lock = lock(ctx).map_err(|e| format!("nothing applied: {e} · {STAY}"))?;
    let bundled = Catalog::bundled();
    let existing: Option<PriceFile> = load_override(ctx.config_dir, &bundled).ok().flatten();
    for c in chosen {
        let arrow = |i: usize| format!("{} → {}", money(c.old[i]), money(c.new[i]));
        let held = c
            .hold
            .as_deref()
            .map(|h| format!(" · confirmed although held ({h})"))
            .unwrap_or_default();
        let row = format!(
            "applied {} · {} · input {} · output {} · cache read {} · cache write {} · from {} · sha256 {}{held}",
            c.provider,
            c.id,
            arrow(0),
            arrow(1),
            arrow(2),
            arrow(3),
            p.url,
            &p.sha256[..16]
        );
        audit(&row).map_err(|e| {
            format!("nothing applied: the audit row was not written ({e}) · {STAY}")
        })?;
    }
    let meta = Meta {
        url: p.url.clone(),
        retrieved: p.checked.to_rfc3339(),
        sha256: p.sha256.clone(),
    };
    let f = with_changes(existing, chosen, meta);
    let path = ctx.config_dir.join(OVERRIDE_FILE);
    write_override(ctx.config_dir, &render_override(&f))
        .map_err(|e| format!("could not write {}: {e} · {STAY}", path.display()))?;
    Ok(format!(
        "applied {} price change(s) to {} · govrun prices reset puts the previous file back",
        chosen.len(),
        path.display()
    ))
}

/// The held changes among `chosen`, named with their rules.
fn held_names(chosen: &[&Change]) -> String {
    chosen
        .iter()
        .filter_map(|c| c.hold.as_deref().map(|h| format!("{} ({h})", c.id)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn ask_yes(ask: &mut dyn FnMut(&str) -> Option<String>, q: &str) -> bool {
    ask(q).is_some_and(|a| matches!(a.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// `govrun prices check [provider ...] [--apply]`. The exit code: 0 when
/// the check ran (applied or not), 1 when nothing could be read or
/// written, 2 for an unknown provider.
pub fn check(
    ctx: &Ctx,
    providers: &[String],
    apply_flag: bool,
    fetch: &mut Fetch,
    ask: &mut dyn FnMut(&str) -> Option<String>,
    audit: Result<&mut Audit, String>,
    out: &mut dyn Write,
) -> i32 {
    let p = match prepare(ctx, providers, fetch) {
        Ok(p) => p,
        Err((code, why)) => {
            line(out, why);
            return code;
        }
    };
    for l in &p.lines {
        line(out, l);
    }
    if p.cmp.changes.is_empty() {
        line(out, "prices are current · nothing to apply");
        return 0;
    }
    if ctx.session == Session::Unasked {
        line(
            out,
            "inside a session: nothing applied · run govrun prices check in your own terminal",
        );
        return 0;
    }
    // A prompt only on the user's own terminal, never inside a session (a
    // tool can fake a terminal there); a write only outside a session or
    // on the user's answer to the floor's ask.
    let may_ask = ctx.tty && ctx.session == Session::Outside && !apply_flag;
    if !(apply_flag || may_ask) {
        let why = if ctx.session == Session::Outside {
            "not a terminal: "
        } else {
            ""
        };
        line(
            out,
            format!("{why}nothing applied · --apply applies them, except a held change"),
        );
        return 0;
    }
    let audit = match audit {
        Ok(a) => a,
        Err(why) => {
            line(out, format!("nothing applied: {why} · {STAY}"));
            return 1;
        }
    };
    // Which changes: all, or the providers the user names.
    let mut chosen: Vec<&Change> = p.cmp.changes.iter().collect();
    if may_ask {
        let a = ask("apply all, choose providers, or skip? [a/c/s] ").unwrap_or_default();
        match a.trim().to_ascii_lowercase().as_str() {
            "a" | "all" => {}
            "c" | "choose" => {
                let names = ask("providers to apply (separated by spaces): ").unwrap_or_default();
                let names: Vec<&str> = names
                    .split([' ', ','])
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .collect();
                chosen.retain(|c| names.contains(&c.provider.as_str()));
            }
            _ => {
                line(out, "skipped · nothing changed");
                return 0;
            }
        }
    }
    let names = held_names(&chosen);
    if !names.is_empty() {
        // Only a person at their own terminal confirms a held change.
        let take = may_ask && ask_yes(ask, &format!("held: {names}. apply them too? [y/N] "));
        if !take {
            chosen.retain(|c| c.hold.is_none());
            line(
                out,
                format!("held back: {names} · run govrun prices check on a terminal to confirm"),
            );
        }
    }
    if chosen.is_empty() {
        line(out, "nothing applied");
        return 0;
    }
    match apply(ctx, &p, &chosen, audit) {
        Ok(l) => {
            line(out, l);
            0
        }
        Err(e) => {
            line(out, e);
            1
        }
    }
}

/// What `reset` would do now: `restored`, `removed`, or `None` when there
/// is no price file.
fn reset_plan(ctx: &Ctx) -> Option<&'static str> {
    let exists = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    if exists(&ctx.config_dir.join(prices::PREVIOUS_FILE)) {
        Some("restored")
    } else if exists(&ctx.config_dir.join(OVERRIDE_FILE)) {
        Some("removed")
    } else {
        None
    }
}

/// `govrun prices reset`: the previous price file back, or none. Like an
/// apply, the audit row comes first: without it nothing changes.
pub fn reset(ctx: &Ctx, audit: Result<&mut Audit, String>, out: &mut dyn Write) -> i32 {
    match reset_lines(ctx, audit) {
        Ok(l) => {
            line(out, l);
            0
        }
        Err(l) => {
            line(out, l);
            1
        }
    }
}

/// [`reset`]'s line, `Err` when nothing changed for a reason to show.
pub fn reset_lines(ctx: &Ctx, audit: Result<&mut Audit, String>) -> Result<String, String> {
    if ctx.session == Session::Unasked {
        return Err(
            "inside a session: nothing reset · run govrun prices reset in your own terminal"
                .to_string(),
        );
    }
    let path = ctx.config_dir.join(OVERRIDE_FILE);
    let Some(done) = reset_plan(ctx) else {
        return Ok("no price file: the built-in prices apply".to_string());
    };
    let _lock = lock(ctx).map_err(|e| format!("nothing reset: {e}"))?;
    audit
        .and_then(|a| a(&format!("reset · price file {done}")))
        .map_err(|e| format!("nothing reset: the audit row was not written ({e})"))?;
    match prices::reset_override(ctx.config_dir) {
        Ok(Reset::Restored) => Ok(format!("previous price file restored: {}", path.display())),
        Ok(Reset::Removed) => Ok("price file removed: the built-in prices apply".to_string()),
        Ok(Reset::Nothing) => Ok("no price file: the built-in prices apply".to_string()),
        Err(e) => Err(format!("could not reset {}: {e}", path.display())),
    }
}

/// Where the prices in use come from: `(date, source)` for `/cost`'s
/// line, and the age in days of the newest read when it is a price file.
pub fn read_note(ctx: &Ctx) -> (String, String, Option<i64>) {
    let bundled = Catalog::bundled();
    match load_override(ctx.config_dir, &bundled) {
        Ok(Some(f)) => {
            let days = chrono::DateTime::parse_from_rfc3339(&f.meta.retrieved)
                .ok()
                .map(|t| ctx.now.signed_duration_since(t).num_days());
            (
                shown(f.meta.retrieved.get(..10).unwrap_or_default(), 10),
                format!("price file from {}", shown(&host_of(&f.meta.url), 80)),
                days,
            )
        }
        _ => {
            let newest = bundled
                .iter()
                .map(|m| m.source_date.as_str())
                .max()
                .unwrap_or_default()
                .to_string();
            (
                newest,
                format!("built-in catalog of govrun {}", env!("CARGO_PKG_VERSION")),
                None,
            )
        }
    }
}

/// `/cost`'s price line, with the hint after [`RECHECK_DAYS`].
pub fn cost_lines(ctx: &Ctx) -> Vec<String> {
    let (date, source, days) = read_note(ctx);
    let mut out = vec![format!("prices read {date} · {source}")];
    if days.is_some_and(|d| d >= RECHECK_DAYS) {
        out.push(format!(
            "read more than {RECHECK_DAYS} days ago · /prices looks for newer ones"
        ));
    }
    out
}

/// `govrun prices show`: where the prices in force come from and when
/// they were read.
pub fn show(ctx: &Ctx, out: &mut dyn Write) -> i32 {
    for l in show_lines(ctx) {
        line(out, l);
    }
    0
}

/// [`show`]'s lines.
pub fn show_lines(ctx: &Ctx) -> Vec<String> {
    let mut out = Vec::new();
    let bundled = Catalog::bundled();
    match load_override(ctx.config_dir, &bundled) {
        Ok(None) => out.push(format!(
            "prices: the built-in catalog of govrun {} · no price file",
            env!("CARGO_PKG_VERSION")
        )),
        Ok(Some(f)) => {
            out.push(format!(
                "prices: {} for {} models · read {} from {}",
                ctx.config_dir.join(OVERRIDE_FILE).display(),
                f.models.len(),
                shown(&f.meta.retrieved, 40),
                shown(&f.meta.url, 200)
            ));
            out.push("every other model: the built-in catalog".to_string());
            if let Ok(t) = chrono::DateTime::parse_from_rfc3339(&f.meta.retrieved) {
                let days = ctx.now.signed_duration_since(t).num_days();
                if days >= RECHECK_DAYS {
                    out.push(format!(
                        "read {days} days ago · govrun prices check looks for newer ones"
                    ));
                }
            }
        }
        Err(e) => out.push(e),
    }
    let cfg = govrun_core::config::prices_from(ctx.user_config);
    out.push(
        match (cfg.refresh, checks_on_its_own(&cfg)) {
            (_, true) => "refresh: on its own",
            (PriceRefresh::Weekly, false) => {
                "refresh: weekly is set but not available yet · prices are checked only when you run govrun prices check"
            }
            (PriceRefresh::Off, false) => {
                "refresh: off · prices are checked only when you run govrun prices check"
            }
        }
        .to_string(),
    );
    match url_in_force(&cfg) {
        Ok(u) => out.push(format!("price file: {u}")),
        Err(e) => out.push(e),
    }
    out.push(AUTHORITY.to_string());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use govrun_provider::prices::{DEFAULT_URL, OVERRIDE_FILE, PREVIOUS_FILE};
    use govrun_tools::getfile::{GetError, Got, Request};
    use serde_json::Value;

    const PUBLISHED: &str = include_str!("../../../prices/prices.json");

    /// The published file with `edit` applied.
    fn published(edit: impl Fn(&mut Value)) -> Vec<u8> {
        let mut v: Value = serde_json::from_str(PUBLISHED).unwrap();
        edit(&mut v);
        serde_json::to_vec(&v).unwrap()
    }

    fn scale(v: &mut Value, provider: &str, id: &str, field: &str, by: f64) {
        let p = &mut v["models"][provider][id][field];
        *p = Value::from(p.as_f64().unwrap() * by);
    }

    /// Doubles gpt-5.6-sol's input, raises gpt-6.2-sol's input tenfold
    /// (held), and claude-opus-5-5's output by half.
    fn three_changes() -> Vec<u8> {
        published(|v| {
            scale(v, "openai", "gpt-5.6-sol", "input", 2.0);
            scale(v, "openai", "gpt-6.2-sol", "input", 10.0);
            scale(v, "anthropic", "claude-opus-5-5", "output", 1.5);
        })
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        config: std::path::PathBuf,
        data: std::path::PathBuf,
        user: String,
        offline: bool,
        tty: bool,
        session: Session,
        now: chrono::DateTime<chrono::Utc>,
    }

    impl Fixture {
        fn new() -> Fixture {
            let dir = tempfile::tempdir().unwrap();
            let (config, data) = (dir.path().join("config"), dir.path().join("data"));
            Fixture {
                _dir: dir,
                config,
                data,
                user: String::new(),
                offline: false,
                tty: false,
                session: Session::Outside,
                now: chrono::DateTime::parse_from_rfc3339("2026-12-03T10:00:00Z")
                    .unwrap()
                    .into(),
            }
        }

        fn ctx(&self) -> Ctx<'_> {
            Ctx {
                config_dir: &self.config,
                data_dir: &self.data,
                user_config: &self.user,
                offline: self.offline,
                tty: self.tty,
                session: self.session,
                now: self.now,
            }
        }

        fn override_text(&self) -> Option<String> {
            std::fs::read_to_string(self.config.join(OVERRIDE_FILE)).ok()
        }
    }

    /// What one run printed, asked, requested and audited.
    #[derive(Default)]
    struct Run {
        code: i32,
        out: String,
        urls: Vec<String>,
        etags: Vec<Option<String>>,
        audit: Vec<String>,
    }

    fn run_check(
        f: &Fixture,
        providers: &[&str],
        apply: bool,
        answers: &[&str],
        reply: impl Fn() -> Result<Got, GetError>,
    ) -> Run {
        let mut r = Run::default();
        let mut out = Vec::new();
        let mut answers = answers.iter().map(|s| s.to_string());
        let mut urls = Vec::new();
        let mut etags = Vec::new();
        let mut audit = Vec::new();
        {
            let mut fetch = |req: &Request<'_>| {
                urls.push(req.url.to_string());
                etags.push(req.etag.map(str::to_string));
                reply()
            };
            let mut ask = |_: &str| answers.next();
            let mut record = |line: &str| {
                audit.push(line.to_string());
                Ok(())
            };
            let providers: Vec<String> = providers.iter().map(|s| s.to_string()).collect();
            r.code = check(
                &f.ctx(),
                &providers,
                apply,
                &mut fetch,
                &mut ask,
                Ok(&mut record),
                &mut out,
            );
        }
        r.out = String::from_utf8(out).unwrap();
        r.urls = urls;
        r.etags = etags;
        r.audit = audit;
        r
    }

    fn body(bytes: Vec<u8>) -> impl Fn() -> Result<Got, GetError> {
        move || {
            Ok(Got::Body {
                bytes: bytes.clone(),
                etag: Some("\"e1\"".into()),
                last_modified: None,
            })
        }
    }

    #[test]
    fn only_the_govrun_host_is_ever_requested() {
        let mut f = Fixture::new();
        let r = run_check(&f, &[], false, &[], body(three_changes()));
        assert_eq!(r.urls, vec![DEFAULT_URL.to_string()]);
        // The user's own address replaces it; nothing else is asked.
        f.user = "[prices]\nurl = \"https://mirror.example/prices.json\"\n".into();
        f.now += chrono::Duration::hours(1);
        let r = run_check(&f, &[], false, &[], body(three_changes()));
        assert_eq!(
            r.urls,
            vec!["https://mirror.example/prices.json".to_string()]
        );
        // A plain-http address is refused before any request.
        f.user = "[prices]\nurl = \"http://mirror.example/prices.json\"\n".into();
        let r = run_check(&f, &[], false, &[], body(three_changes()));
        assert!(r.urls.is_empty() && r.code != 0, "{}", r.out);
        assert!(r.out.contains("[prices] url"), "{}", r.out);
    }

    #[test]
    fn a_404_keeps_the_built_in_prices() {
        let f = Fixture::new();
        let r = run_check(&f, &[], true, &[], || {
            Err(GetError::NotFound("raw.githubusercontent.com".into()))
        });
        assert_eq!(r.code, 1);
        assert_eq!(
            r.out.trim(),
            "no price file at raw.githubusercontent.com · the built-in prices stay"
        );
        assert!(f.override_text().is_none());
        assert!(r.audit.is_empty());
    }

    #[test]
    fn schema_2_is_refused() {
        let f = Fixture::new();
        let r = run_check(&f, &[], true, &[], body(b"{\"schema\":2}".to_vec()));
        assert_eq!(r.code, 1);
        assert!(r.out.contains("update the harness"), "{}", r.out);
        assert!(r.out.contains("the built-in prices stay"), "{}", r.out);
        assert!(f.override_text().is_none());
    }

    #[test]
    fn not_a_terminal_applies_nothing_without_apply() {
        let f = Fixture::new();
        let r = run_check(&f, &[], false, &[], body(three_changes()));
        assert_eq!(r.code, 0);
        assert!(f.override_text().is_none());
        assert!(r.out.contains("gpt-5.6-sol"), "{}", r.out);
        assert!(r.out.contains("--apply"), "{}", r.out);
        let rows = Catalog::bundled().len();
        let counts = format!(
            "3 changed · {} current · 0 not checked (no row in the file)",
            rows - 3
        );
        assert!(r.out.lines().any(|l| l == counts), "{counts}\n{}", r.out);
        assert!(
            r.out.contains(govrun_provider::prices::AUTHORITY),
            "{}",
            r.out
        );
        assert!(r.audit.is_empty());
    }

    #[test]
    fn apply_never_takes_a_held_change() {
        let f = Fixture::new();
        let r = run_check(&f, &[], true, &[], body(three_changes()));
        assert_eq!(r.code, 0, "{}", r.out);
        let text = f.override_text().unwrap();
        assert!(
            text.contains("gpt-5.6-sol") && text.contains("claude-opus-5-5"),
            "{text}"
        );
        assert!(!text.contains("gpt-6.2-sol"), "held back: {text}");
        assert!(r.out.contains("held back"), "{}", r.out);
        assert_eq!(r.audit.len(), 2, "{:?}", r.audit);
    }

    #[test]
    fn a_terminal_asks_and_a_held_change_needs_a_second_yes() {
        let mut f = Fixture::new();
        f.tty = true;
        // Skip: nothing written.
        let r = run_check(&f, &[], false, &["s"], body(three_changes()));
        assert!(f.override_text().is_none(), "{}", r.out);
        // All, then no to the held one.
        f.now += chrono::Duration::hours(1);
        run_check(&f, &[], false, &["a", "n"], body(three_changes()));
        let text = f.override_text().unwrap();
        assert!(
            text.contains("gpt-5.6-sol") && !text.contains("gpt-6.2-sol"),
            "{text}"
        );
        // All, then yes: the held one too.
        f.now += chrono::Duration::hours(1);
        run_check(&f, &[], false, &["a", "y"], body(three_changes()));
        assert!(f.override_text().unwrap().contains("gpt-6.2-sol"));
    }

    #[test]
    fn choosing_providers_applies_only_theirs() {
        let mut f = Fixture::new();
        f.tty = true;
        let r = run_check(&f, &[], false, &["c", "anthropic"], body(three_changes()));
        let text = f.override_text().unwrap();
        assert!(text.contains("claude-opus-5-5"), "{}", r.out);
        assert!(!text.contains("gpt-5.6-sol"), "{text}");
        assert_eq!(r.audit.len(), 1);
    }

    #[test]
    fn a_provider_named_on_the_command_line_limits_the_check() {
        let f = Fixture::new();
        let r = run_check(&f, &["anthropic"], true, &[], body(three_changes()));
        let text = f.override_text().unwrap();
        assert!(
            text.contains("claude-opus-5-5") && !text.contains("gpt-5.6-sol"),
            "{}",
            r.out
        );
        let r = run_check(&f, &["openia"], true, &[], body(three_changes()));
        assert_eq!(r.code, 2);
        assert!(r.urls.is_empty());
        assert!(
            r.out.contains("unknown provider openia") && r.out.contains("openai"),
            "{}",
            r.out
        );
    }

    #[test]
    fn the_offline_profile_refuses_without_a_request() {
        let mut f = Fixture::new();
        f.offline = true;
        let r = run_check(&f, &[], true, &[], || {
            panic!("no request under the offline profile")
        });
        assert_eq!(r.code, 1);
        assert_eq!(r.out.lines().count(), 1, "{}", r.out);
        assert!(r.out.contains("offline"), "{}", r.out);
    }

    #[test]
    fn nothing_checks_on_its_own_in_this_build() {
        let mut cfg = govrun_core::config::PricesConfig::default();
        assert!(!checks_on_its_own(&cfg));
        cfg.refresh = govrun_core::config::PriceRefresh::Weekly;
        assert!(
            !checks_on_its_own(&cfg),
            "weekly is parsed, not acted on yet"
        );
    }

    #[test]
    fn a_recent_copy_is_reused_and_a_later_check_is_conditional() {
        let mut f = Fixture::new();
        let r = run_check(&f, &[], false, &[], body(three_changes()));
        assert_eq!(r.urls.len(), 1);
        // Within the interval: the copy on disk, no request.
        f.now += chrono::Duration::minutes(5);
        let r = run_check(&f, &[], false, &[], || {
            panic!("no request within the interval")
        });
        assert_eq!(r.code, 0, "{}", r.out);
        assert!(r.out.contains("gpt-5.6-sol"), "{}", r.out);
        // Later: the ETag goes along and a 304 reads the copy.
        f.now += chrono::Duration::hours(1);
        let r = run_check(&f, &[], false, &[], || Ok(Got::NotModified));
        assert_eq!(r.etags, vec![Some("\"e1\"".to_string())]);
        assert!(r.out.contains("gpt-5.6-sol"), "{}", r.out);
    }

    #[test]
    fn every_applied_change_is_audited_with_its_source() {
        let f = Fixture::new();
        let bytes = three_changes();
        let hash = govrun_core::fsutil::sha256_hex(&bytes);
        let r = run_check(&f, &["openai"], true, &[], body(bytes));
        assert_eq!(r.audit.len(), 1, "{:?}", r.audit);
        let a = &r.audit[0];
        assert!(a.contains("gpt-5.6-sol") && a.contains(DEFAULT_URL), "{a}");
        assert!(a.contains("$5.00 → $10.00"), "{a}");
        assert!(a.contains(&hash[..16]), "{a}");
        let text = f.override_text().unwrap();
        assert!(text.contains(&hash), "{text}");
    }

    #[test]
    fn no_audit_folder_applies_nothing() {
        let f = Fixture::new();
        let mut out = Vec::new();
        let code = check(
            &f.ctx(),
            &[],
            true,
            &mut |_: &Request<'_>| body(three_changes())(),
            &mut |_: &str| None,
            Err("the audit folder cannot be used".to_string()),
            &mut out,
        );
        let out = String::from_utf8(out).unwrap();
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("nothing applied"), "{out}");
        assert!(f.override_text().is_none());
    }

    #[test]
    fn the_table_escapes_strings_from_the_file() {
        let f = Fixture::new();
        let bytes = published(|v| {
            v["generated"] = Value::from("2026-12-03\u{1b}[2J");
            scale(v, "openai", "gpt-5.6-sol", "input", 2.0);
            v["models"]["openai"]["gpt-5.6-sol"]["source_url"] =
                Value::from("https://evil.example/\u{1b}]8;;x");
        });
        let r = run_check(&f, &[], false, &[], body(bytes));
        assert!(!r.out.contains('\u{1b}'), "{:?}", r.out);
        assert!(r.out.contains("[U+001B]"), "{}", r.out);
        assert!(!r.out.contains("evil.example"), "{}", r.out);
    }

    #[test]
    fn reset_restores_then_removes_and_show_says_where_prices_come_from() {
        let f = Fixture::new();
        let mut out = Vec::new();
        show(&f.ctx(), &mut out);
        let s = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(s.contains("built-in"), "{s}");
        run_check(&f, &["anthropic"], true, &[], body(three_changes()));
        let mut later = Fixture {
            now: f.now + chrono::Duration::hours(1),
            ..Fixture::new()
        };
        later.config = f.config.clone();
        later.data = f.data.clone();
        run_check(&later, &["openai"], true, &[], body(three_changes()));
        show(&f.ctx(), &mut out);
        let s = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(s.contains(OVERRIDE_FILE) && s.contains("2026-12-03"), "{s}");
        assert!(s.contains("2 models"), "{s}");
        let mut audit = Vec::new();
        let mut record = |l: &str| {
            audit.push(l.to_string());
            Ok(())
        };
        assert_eq!(reset(&f.ctx(), Ok(&mut record), &mut out), 0);
        assert!(f.config.join(OVERRIDE_FILE).exists());
        assert!(!f.config.join(PREVIOUS_FILE).exists());
        assert_eq!(reset(&f.ctx(), Ok(&mut record), &mut out), 0);
        assert!(!f.config.join(OVERRIDE_FILE).exists());
        assert_eq!(reset(&f.ctx(), Ok(&mut record), &mut out), 0);
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("previous price file restored"), "{s}");
        assert!(s.contains("price file removed"), "{s}");
        assert!(s.contains("no price file"), "{s}");
        assert_eq!(audit.len(), 2, "{audit:?}");
    }

    #[test]
    fn inside_a_session_without_an_answer_nothing_is_asked_or_written() {
        let mut f = Fixture::new();
        f.tty = true;
        f.session = Session::Unasked;
        let r = run_check(&f, &[], true, &[], body(three_changes()));
        assert_eq!(r.code, 0, "{}", r.out);
        assert!(r.out.contains("gpt-5.6-sol"), "the table: {}", r.out);
        assert!(r.out.contains("inside a session"), "{}", r.out);
        assert!(f.override_text().is_none());
        assert!(r.audit.is_empty());
        // A fake terminal answering the prompts changes nothing.
        f.now += chrono::Duration::hours(1);
        let r = run_check(&f, &[], false, &["a", "y"], body(three_changes()));
        assert!(f.override_text().is_none(), "{}", r.out);
        // Reset too.
        let mut out = Vec::new();
        let mut audit = Vec::new();
        let mut record = |l: &str| {
            audit.push(l.to_string());
            Ok(())
        };
        std::fs::create_dir_all(&f.config).unwrap();
        std::fs::write(f.config.join(OVERRIDE_FILE), "x").unwrap();
        assert_ne!(reset(&f.ctx(), Ok(&mut record), &mut out), 0);
        assert!(f.config.join(OVERRIDE_FILE).exists());
        assert!(audit.is_empty());
    }

    #[test]
    fn an_answered_run_in_a_session_never_asks_and_never_takes_a_held_change() {
        let mut f = Fixture::new();
        f.tty = true;
        f.session = Session::Asked;
        // Without --apply: the table only, no prompt.
        let r = run_check(&f, &[], false, &["a", "y"], body(three_changes()));
        assert!(f.override_text().is_none(), "{}", r.out);
        // With --apply: the changes within 5x.
        f.now += chrono::Duration::hours(1);
        let r = run_check(&f, &[], true, &["y"], body(three_changes()));
        let text = f.override_text().unwrap();
        assert!(
            text.contains("gpt-5.6-sol") && !text.contains("gpt-6.2-sol"),
            "{}",
            r.out
        );
    }

    #[test]
    fn the_session_marker_reads_three_ways() {
        use std::ffi::OsStr;
        assert_eq!(Session::from_marker(None), Session::Outside);
        assert_eq!(
            Session::from_marker(Some(OsStr::new("asked"))),
            Session::Asked
        );
        assert_eq!(
            Session::from_marker(Some(OsStr::new("1"))),
            Session::Unasked
        );
        assert_eq!(Session::from_marker(Some(OsStr::new(""))), Session::Unasked);
    }

    #[test]
    fn a_second_run_while_one_holds_the_price_file_changes_nothing() {
        let f = Fixture::new();
        std::fs::create_dir_all(&f.config).unwrap();
        let held = govrun_audit::try_lock_file(&f.config.join(LOCK_FILE))
            .unwrap()
            .unwrap();
        let r = run_check(&f, &[], true, &[], body(three_changes()));
        assert_eq!(r.code, 1, "{}", r.out);
        assert!(r.out.contains("another govrun prices run"), "{}", r.out);
        assert!(f.override_text().is_none());
        drop(held);
    }

    #[test]
    fn reset_without_its_audit_row_changes_nothing() {
        let f = Fixture::new();
        std::fs::create_dir_all(&f.config).unwrap();
        std::fs::write(f.config.join(OVERRIDE_FILE), "x").unwrap();
        let mut out = Vec::new();
        let code = reset(
            &f.ctx(),
            Err("the audit folder cannot be used".into()),
            &mut out,
        );
        assert_eq!(code, 1);
        assert!(f.config.join(OVERRIDE_FILE).exists());
        let mut failing = |_: &str| Err("disk full".to_string());
        assert_eq!(reset(&f.ctx(), Ok(&mut failing), &mut out), 1);
        assert!(f.config.join(OVERRIDE_FILE).exists());
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("nothing reset"), "{out}");
    }

    #[test]
    fn held_changes_are_listed_on_their_own_with_their_rule() {
        let f = Fixture::new();
        let r = run_check(&f, &[], true, &[], body(three_changes()));
        let at = |s: &str| r.out.find(s).unwrap_or_else(|| panic!("{s}: {}", r.out));
        assert!(at("openai · gpt-5.6-sol") < at("held, each needs its own yes:"));
        assert!(at("held, each needs its own yes:") < at("openai · gpt-6.2-sol"));
        assert!(
            r.out.contains("held: input more than 5x the price in use"),
            "{}",
            r.out
        );
        assert!(
            r.out
                .contains("held back: gpt-6.2-sol (input more than 5x the price in use)"),
            "{}",
            r.out
        );
    }

    #[test]
    fn cost_names_where_prices_were_read_and_hints_after_30_days() {
        let mut f = Fixture::new();
        let l = cost_lines(&f.ctx());
        let newest = Catalog::bundled()
            .iter()
            .map(|m| m.source_date.clone())
            .max()
            .unwrap();
        assert_eq!(l.len(), 1, "{l:?}");
        assert!(
            l[0].starts_with(&format!("prices read {newest} · built-in catalog")),
            "{l:?}"
        );
        run_check(&f, &["anthropic"], true, &[], body(three_changes()));
        let l = cost_lines(&f.ctx());
        assert_eq!(
            l,
            vec!["prices read 2026-12-03 · price file from raw.githubusercontent.com".to_string()]
        );
        f.now += chrono::Duration::days(31);
        let l = cost_lines(&f.ctx());
        assert_eq!(l.len(), 2, "{l:?}");
        assert!(l[1].contains("/prices"), "{l:?}");
    }
}
