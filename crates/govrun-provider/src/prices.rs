//! The published price file (`prices/prices.json` in the GovRun
//! repository) and the user's price file it is applied to
//! (`<config dir>/prices.toml`).
//!
//! The published file is generated from the bundled catalog by
//! `scripts/prices_export.py`, keyed by the catalog's own provider and
//! id, so a row matches only the same id under the same provider. Its
//! body is untrusted: it is parsed into fixed types, a wrong type
//! refuses the whole file, and every string from it is escaped before it
//! is shown. A price applied from it lands in the user's price file,
//! which may carry the four prices of a model the catalog ships and
//! where they came from, nothing else.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Catalog;

/// Where `govrun prices check` reads the published file unless the user
/// config's `[prices] url` names another https address.
pub const DEFAULT_URL: &str =
    "https://raw.githubusercontent.com/Secure-Vector/GovRun/master/prices/prices.json";
/// The line shown under every price table.
pub const AUTHORITY: &str = "Prices are estimates; the provider's own page is the authority.";
/// The one layout of the published file this build reads.
pub const SCHEMA: u64 = 1;
/// The user's price file, in the config folder.
pub const OVERRIDE_FILE: &str = "prices.toml";
/// The price file before the last apply, kept so it can be put back.
pub const PREVIOUS_FILE: &str = "prices.prev.toml";
/// A change bigger than this factor, either way, waits for a second yes.
pub const HOLD_FACTOR: f64 = 5.0;
/// The longest source address shown, in characters.
pub const URL_SHOWN_MAX: usize = 200;
/// The longest download read, in bytes.
pub const FILE_CAP: usize = 8 * 1024 * 1024;

const NOT_A_PRICE_FILE: &str = "not a price file this harness reads";

/// One model's row in the published file: the four prices (input,
/// output, cache read, cache write; USD per million tokens) and the
/// source as written there (escape it before showing).
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub prices: [f64; 4],
    pub source_url: String,
    pub source_date: String,
}

/// The published file, parsed.
#[derive(Debug, Clone, PartialEq)]
pub struct Published {
    /// The file's date as written (escape it before showing).
    pub generated: String,
    /// provider → id → row.
    pub rows: BTreeMap<String, BTreeMap<String, Row>>,
}

#[derive(Deserialize)]
struct RawRow {
    input: f64,
    output: f64,
    cache_read: f64,
    cache_write: f64,
    source_url: String,
    source_date: String,
}

#[derive(Deserialize)]
struct RawFile {
    #[serde(rename = "schema")]
    _schema: u64,
    generated: String,
    models: BTreeMap<String, BTreeMap<String, RawRow>>,
}

/// Parses the published file. Fields this build does not know are
/// skipped; a missing field or a wrong type refuses the whole file, and
/// a `schema` other than [`SCHEMA`] asks for a newer GovRun.
pub fn parse_published(bytes: &[u8]) -> Result<Published, String> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| format!("{NOT_A_PRICE_FILE} (not JSON)"))?;
    match value.get("schema").and_then(|s| s.as_u64()) {
        Some(SCHEMA) => {}
        Some(n) => {
            return Err(format!(
                "the price file is schema {n}; this version reads schema {SCHEMA} · update the harness to read it"
            ));
        }
        None => return Err(format!("{NOT_A_PRICE_FILE} (no schema)")),
    }
    let raw: RawFile = serde_json::from_value(value)
        .map_err(|e| format!("{NOT_A_PRICE_FILE} ({})", shown(&e.to_string(), 120)))?;
    let rows = raw
        .models
        .into_iter()
        .map(|(provider, models)| {
            let models = models
                .into_iter()
                .map(|(id, r)| {
                    let row = Row {
                        prices: [r.input, r.output, r.cache_read, r.cache_write],
                        source_url: r.source_url,
                        source_date: r.source_date,
                    };
                    (id, row)
                })
                .collect();
            (provider, models)
        })
        .collect();
    Ok(Published {
        generated: raw.generated,
        rows,
    })
}

/// `text` as it may be shown: on one line, every character that renders
/// without showing itself (escapes, bidi controls) written out as
/// `[U+XXXX]`, cut to `max` characters.
pub fn shown(text: &str, max: usize) -> String {
    govrun_core::visible::visible(text)
        .trim()
        .chars()
        .take(max)
        .collect()
}

/// An https address without a user name, control or space characters, at
/// most [`URL_SHOWN_MAX`] characters; `None` for anything else.
pub fn shown_https(text: &str) -> Option<String> {
    if text.len() > URL_SHOWN_MAX
        || text
            .chars()
            .any(|c| c.is_whitespace() || govrun_core::visible::hidden(c))
    {
        return None;
    }
    let url = reqwest::Url::parse(text).ok()?;
    (url.scheme() == "https"
        && url.host_str().is_some_and(|h| !h.is_empty())
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| text.to_string())
}

/// A `YYYY-MM-DD` date as written, else `undated`.
pub fn shown_date(text: &str) -> String {
    let b = text.as_bytes();
    let ok = b.len() == 10
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            _ => c.is_ascii_digit(),
        });
    if ok {
        text.to_string()
    } else {
        "undated".to_string()
    }
}

/// The address of the published file: the user config's `[prices] url`
/// when set (https, no user name), else [`DEFAULT_URL`]. Takes the user
/// config only; a repository's policy has no `[prices]`.
pub fn url_in_force(cfg: &govrun_core::config::PricesConfig) -> Result<String, String> {
    match cfg.url.as_deref().map(str::trim) {
        None => Ok(DEFAULT_URL.to_string()),
        Some(u) => shown_https(u).ok_or_else(|| {
            "[prices] url must be an https address without a user name · the built-in prices stay"
                .to_string()
        }),
    }
}

/// The four prices of a catalog row.
fn prices_of(m: &crate::ModelInfo) -> [f64; 4] {
    [
        m.input_per_mtok,
        m.output_per_mtok,
        m.cache_read_per_mtok,
        m.cache_write_per_mtok,
    ]
}

const NAMES: [&str; 4] = ["input", "output", "cache read", "cache write"];

/// Whether `new` may replace prices whose built-in values are `base`:
/// each finite and not negative, and not zero where the built-in is not.
pub fn sane(new: &[f64; 4], base: &[f64; 4]) -> Result<(), String> {
    for i in 0..4 {
        let (v, b) = (new[i], base[i]);
        if !v.is_finite() || v.is_sign_negative() {
            return Err(format!("{} price is not a number of dollars", NAMES[i]));
        }
        if v == 0.0 && b > 0.0 {
            return Err(format!("{} price is 0 where the built-in is not", NAMES[i]));
        }
    }
    Ok(())
}

/// True when a change waits for a second yes: a price more than
/// [`HOLD_FACTOR`] away, either way, from the price in use (`old`) or
/// from the built-in one (`base`), or below half the built-in (a lower
/// price makes the spend meter and the spend limits under-count). Every
/// step is measured against the built-in, so repeated small cuts cannot
/// walk a price down. A price from or to zero is not a factor.
pub fn held(base: &[f64; 4], old: &[f64; 4], new: &[f64; 4]) -> bool {
    hold_reason(base, old, new).is_some()
}

/// Why [`held`] holds a change, naming the price and the rule:
/// `input under half the built-in price`.
pub fn hold_reason(base: &[f64; 4], old: &[f64; 4], new: &[f64; 4]) -> Option<String> {
    let far = |from: f64, to: f64| {
        from > 0.0 && to > 0.0 && (to / from > HOLD_FACTOR || from / to > HOLD_FACTOR)
    };
    (0..4).find_map(|i| {
        let rule = if far(old[i], new[i]) {
            "more than 5x the price in use"
        } else if far(base[i], new[i]) {
            "more than 5x the built-in price"
        } else if base[i] > 0.0 && new[i] < base[i] / 2.0 {
            "under half the built-in price"
        } else {
            return None;
        };
        Some(format!("{} {rule}", NAMES[i]))
    })
}

/// One price change offered to the user.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub provider: String,
    pub id: String,
    /// The prices in force now (the built-in or the user's price file).
    pub old: [f64; 4],
    pub new: [f64; 4],
    /// The source address when it is a plain https one.
    pub source_url: Option<String>,
    /// `YYYY-MM-DD` or `undated`.
    pub source_date: String,
    /// Why it waits for a second yes ([`hold_reason`]); `None` when it
    /// does not.
    pub hold: Option<String>,
}

/// What the published file says against the prices in force.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Comparison {
    pub changes: Vec<Change>,
    /// Rows the file prices the same.
    pub unchanged: usize,
    /// Catalog ids (of the providers asked for) the file has no row for.
    pub not_checked: Vec<String>,
    /// One line per row refused by the sanity check.
    pub refused: Vec<String>,
}

/// Compares the file with the prices in force (`current`: the bundled
/// catalog with the user's price file applied) for `providers` (all when
/// empty). A row counts only when the bundled catalog (`base`) ships that
/// id under that provider; any other row in the file is ignored.
pub fn compare(
    base: &Catalog,
    current: &Catalog,
    file: &Published,
    providers: &[String],
) -> Comparison {
    let mut out = Comparison::default();
    for m in base.iter() {
        if !providers.is_empty() && !providers.contains(&m.provider) {
            continue;
        }
        let Some(row) = file.rows.get(&m.provider).and_then(|r| r.get(&m.id)) else {
            out.not_checked.push(m.id.clone());
            continue;
        };
        if let Err(why) = sane(&row.prices, &prices_of(m)) {
            out.refused.push(format!("{} · {why} · not offered", m.id));
            continue;
        }
        let old = current.get(&m.id).map_or(prices_of(m), prices_of);
        if old == row.prices {
            out.unchanged += 1;
            continue;
        }
        out.changes.push(Change {
            provider: m.provider.clone(),
            id: m.id.clone(),
            old,
            new: row.prices,
            source_url: shown_https(&row.source_url),
            source_date: shown_date(&row.source_date),
            hold: hold_reason(&prices_of(m), &old, &row.prices),
        });
    }
    out
}

/// `[meta]` of the user's price file: where and when it was read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Meta {
    pub url: String,
    /// When the published file was read, RFC 3339 UTC.
    pub retrieved: String,
    /// SHA-256 of the published file's bytes.
    pub sha256: String,
}

/// One model in the user's price file: the four prices and their source.
/// Nothing else is accepted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceRow {
    pub input_per_mtok: f64,
    pub output_per_mtok: f64,
    pub cache_read_per_mtok: f64,
    pub cache_write_per_mtok: f64,
    pub source_url: String,
    pub source_date: String,
    pub retrieved: String,
}

impl PriceRow {
    pub fn prices(&self) -> [f64; 4] {
        [
            self.input_per_mtok,
            self.output_per_mtok,
            self.cache_read_per_mtok,
            self.cache_write_per_mtok,
        ]
    }
}

/// The user's price file (`prices.toml`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceFile {
    pub meta: Meta,
    #[serde(default)]
    pub models: BTreeMap<String, PriceRow>,
}

/// Reads the user's price file. Any field other than the prices and their
/// source, a model the catalog does not ship, a price that fails
/// [`sane`] or a source that is not https refuses the whole file: the
/// built-in prices stay.
pub fn read_override(text: &str, base: &Catalog) -> Result<PriceFile, String> {
    let refuse =
        |why: String| format!("{OVERRIDE_FILE} not used: {why} · the built-in prices stay");
    let f: PriceFile = toml::from_str(text).map_err(|e| refuse(shown(e.message(), 160)))?;
    for (id, row) in &f.models {
        let id_shown = shown(id, 80);
        let Some(m) = base.get(id) else {
            return Err(refuse(format!("{id_shown} is not a model in the catalog")));
        };
        sane(&row.prices(), &prices_of(m)).map_err(|w| refuse(format!("{id_shown}: {w}")))?;
        if shown_https(&row.source_url).is_none() {
            return Err(refuse(format!(
                "{id_shown}: source_url is not an https address"
            )));
        }
    }
    Ok(f)
}

/// The user's price file as written.
pub fn render_override(f: &PriceFile) -> String {
    toml::to_string(f).unwrap_or_default()
}

/// The user's price file in `dir`: `None` when there is none, the
/// refusal line when it does not read.
pub fn load_override(dir: &Path, base: &Catalog) -> Result<Option<PriceFile>, String> {
    match std::fs::read_to_string(dir.join(OVERRIDE_FILE)) {
        Ok(text) => read_override(&text, base).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "{OVERRIDE_FILE} not read: {e} · the built-in prices stay"
        )),
    }
}

/// `prev` (or an empty file) with `chosen` set, read from `meta`.
pub fn with_changes(prev: Option<PriceFile>, chosen: &[&Change], meta: Meta) -> PriceFile {
    let mut f = prev.unwrap_or_default();
    for c in chosen {
        f.models.insert(
            c.id.clone(),
            PriceRow {
                input_per_mtok: c.new[0],
                output_per_mtok: c.new[1],
                cache_read_per_mtok: c.new[2],
                cache_write_per_mtok: c.new[3],
                source_url: c.source_url.clone().unwrap_or_else(|| meta.url.clone()),
                source_date: c.source_date.clone(),
                retrieved: meta.retrieved.clone(),
            },
        );
    }
    f.meta = meta;
    f
}

fn owner_only(path: &Path) -> std::io::Result<()> {
    not_a_link(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Refuses `path` when it is a symbolic link: the price files are never
/// read or written through one. A missing file is fine.
fn not_a_link(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Err(std::io::Error::other(format!(
            "{} is a link; the price files are not written through links",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Writes the user's price file in `dir` atomically, owner-only; the
/// file it replaces is kept as [`PREVIOUS_FILE`].
pub fn write_override(dir: &Path, text: &str) -> std::io::Result<()> {
    let path = dir.join(OVERRIDE_FILE);
    let prev = dir.join(PREVIOUS_FILE);
    not_a_link(&path)?;
    not_a_link(&prev)?;
    match std::fs::read_to_string(&path) {
        Ok(old) => {
            govrun_core::fsutil::write_atomic(&prev, &old)?;
            owner_only(&prev)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    govrun_core::fsutil::write_atomic(&path, text)?;
    owner_only(&path)
}

/// What [`reset_override`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reset {
    /// The previous price file is back.
    Restored,
    /// There was no previous one: the price file is gone and the built-in
    /// prices apply.
    Removed,
    /// There was no price file.
    Nothing,
}

/// Puts the previous price file back, or removes the price file when
/// there is no previous one.
pub fn reset_override(dir: &Path) -> std::io::Result<Reset> {
    let (path, prev) = (dir.join(OVERRIDE_FILE), dir.join(PREVIOUS_FILE));
    not_a_link(&path)?;
    not_a_link(&prev)?;
    if prev.exists() {
        std::fs::rename(&prev, &path)?;
        owner_only(&path)?;
        return Ok(Reset::Restored);
    }
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(Reset::Removed),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Reset::Nothing),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Catalog;

    const PUBLISHED: &str = include_str!("../../../prices/prices.json");

    fn file(models: &str) -> String {
        format!(
            "{{\"schema\":1,\"generated\":\"2026-12-03\",\"authority\":\"a\",\"models\":{models}}}"
        )
    }

    fn row(i: f64, o: f64, r: f64, w: f64) -> String {
        format!(
            "{{\"input\":{i:?},\"output\":{o:?},\"cache_read\":{r:?},\"cache_write\":{w:?},\"source_url\":\"https://openai.com/api/pricing\",\"source_date\":\"2026-12-03\"}}"
        )
    }

    fn base(id: &str) -> [f64; 4] {
        let m = Catalog::bundled().get(id).cloned().unwrap();
        [
            m.input_per_mtok,
            m.output_per_mtok,
            m.cache_read_per_mtok,
            m.cache_write_per_mtok,
        ]
    }

    /// A temporary folder of its own, removed by the caller.
    fn temp(name: &str) -> std::path::PathBuf {
        let d =
            std::env::temp_dir().join(format!("govrun-prices-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn prices_json_matches_the_catalog() {
        let p = parse_published(PUBLISHED.as_bytes()).unwrap();
        let bundled = Catalog::bundled();
        let mut n = 0;
        for (provider, rows) in &p.rows {
            for (id, r) in rows {
                let m = bundled
                    .get(id)
                    .unwrap_or_else(|| panic!("{id} not in catalog"));
                assert_eq!(&m.provider, provider, "{id}");
                assert_eq!(r.prices, base(id), "{id}");
                assert_eq!(r.source_url, m.source_url, "{id}");
                n += 1;
            }
        }
        assert_eq!(n, bundled.len(), "every catalog row is published");
        let c = compare(&bundled, &bundled, &p, &[]);
        assert!(c.changes.is_empty() && c.not_checked.is_empty() && c.refused.is_empty());
        assert_eq!(c.unchanged, bundled.len());
    }

    #[test]
    fn unknown_fields_are_ignored_and_wrong_types_reject_the_whole_file() {
        let text = r#"{"schema":1,"generated":"2026-12-03","extra":[1],"models":{"openai":{"gpt-5.6-sol":{"input":5.0,"output":30.0,"cache_read":0.5,"cache_write":6.25,"source_url":"https://x.example","source_date":"2026-12-03","tier":"base"}}}}"#.to_string();
        let p = parse_published(text.as_bytes()).unwrap();
        assert_eq!(
            p.rows["openai"]["gpt-5.6-sol"].prices,
            [5.0, 30.0, 0.5, 6.25]
        );
        let bad = text.replace("\"input\":5.0", "\"input\":\"5\"");
        let e = parse_published(bad.as_bytes()).unwrap_err();
        assert!(e.contains("not a price file this harness reads"), "{e}");
        assert!(parse_published(b"<html>404</html>").is_err());
        let missing = text.replace("\"cache_write\":6.25,", "");
        assert!(parse_published(missing.as_bytes()).is_err());
    }

    #[test]
    fn schema_2_is_refused() {
        let text = "{\"schema\":2,\"models\":[\"a new shape\"]}";
        let e = parse_published(text.as_bytes()).unwrap_err();
        assert!(
            e.contains("schema 2") && e.contains("update the harness"),
            "{e}"
        );
        let e = parse_published(b"{\"models\":{}}").unwrap_err();
        assert!(e.contains("not a price file this harness reads"), "{e}");
    }

    #[test]
    fn strings_from_the_file_are_shown_without_escapes() {
        assert_eq!(shown("ok\u{1b}[31mred\n", 40), "ok[U+001B][31mred");
        assert_eq!(shown("a\u{202e}b", 40), "a[U+202E]b");
        assert_eq!(shown(&"x".repeat(500), 10).chars().count(), 10);
        assert_eq!(
            shown_https("https://openai.com/api/pricing").as_deref(),
            Some("https://openai.com/api/pricing")
        );
        assert_eq!(shown_https("http://openai.com/p"), None);
        assert_eq!(shown_https("https://u:p@openai.com/p"), None);
        assert_eq!(shown_https("https://openai.com/\u{1b}[2J"), None);
        assert_eq!(shown_https("javascript:alert(1)"), None);
        assert_eq!(
            shown_https(&format!("https://e.com/{}", "a".repeat(300))),
            None
        );
        // A date that is not one is not shown as one.
        assert_eq!(shown_date("2026-12-03"), "2026-12-03");
        assert_eq!(shown_date("2026-12-03\u{1b}"), "undated");
    }

    #[test]
    fn rows_match_by_exact_id_within_the_provider() {
        let bundled = Catalog::bundled();
        let sol = base("gpt-5.6-sol");
        let text = file(&format!(
            "{{\"openai\":{{\"gpt-5.6-sol\":{},\"gpt-99-unknown\":{}}},\"anthropic\":{{\"gpt-6.2-sol\":{}}}}}",
            row(sol[0] * 2.0, sol[1], sol[2], sol[3]),
            row(1.0, 1.0, 0.0, 0.0),
            row(9.0, 9.0, 0.0, 0.0),
        ));
        let p = parse_published(text.as_bytes()).unwrap();
        let c = compare(&bundled, &bundled, &p, &["openai".to_string()]);
        assert_eq!(c.changes.len(), 1);
        let ch = &c.changes[0];
        assert_eq!(
            (ch.provider.as_str(), ch.id.as_str()),
            ("openai", "gpt-5.6-sol")
        );
        assert_eq!(ch.old, sol);
        assert_eq!(ch.new[0], sol[0] * 2.0);
        assert_eq!(ch.hold, None);
        assert_eq!(
            ch.source_url.as_deref(),
            Some("https://openai.com/api/pricing")
        );
        // `gpt-6.2-sol` under anthropic is not ours there; the unknown id
        // is ignored; every other openai row is not checked.
        assert!(c.not_checked.contains(&"gpt-6.2-sol".to_string()));
        assert!(!c.not_checked.contains(&"gpt-99-unknown".to_string()));
        let openai = bundled.iter().filter(|m| m.provider == "openai").count();
        assert_eq!(c.not_checked.len(), openai - 1);
        // Only the providers asked for.
        assert!(
            c.not_checked
                .iter()
                .all(|id| bundled.get(id).unwrap().provider == "openai")
        );
    }

    #[test]
    fn sanity_rejects_nan_negative_and_zero_where_the_built_in_is_not() {
        let b = [2.0, 10.0, 0.2, 0.0];
        assert!(sane(&[3.0, 12.0, 0.3, 0.0], &b).is_ok());
        assert!(sane(&[f64::NAN, 12.0, 0.3, 0.0], &b).is_err());
        assert!(sane(&[f64::INFINITY, 12.0, 0.3, 0.0], &b).is_err());
        assert!(sane(&[3.0, -1.0, 0.3, 0.0], &b).is_err());
        assert!(
            sane(&[3.0, 12.0, 0.3, -0.0], &b).is_err(),
            "a negative zero"
        );
        assert!(
            sane(&[3.0, 12.0, 0.0, 0.0], &b).is_err(),
            "cache read was priced"
        );
        assert!(
            sane(&[3.0, 12.0, 0.3, 0.5], &b).is_ok(),
            "a new cache price is fine"
        );
        // A refused row is named and never offered.
        let bundled = Catalog::bundled();
        let sol = base("gpt-5.6-sol");
        let text = file(&format!(
            "{{\"openai\":{{\"gpt-5.6-sol\":{}}}}}",
            row(0.0, sol[1], sol[2], sol[3])
        ));
        let c = compare(
            &bundled,
            &bundled,
            &parse_published(text.as_bytes()).unwrap(),
            &[],
        );
        assert!(c.changes.is_empty());
        assert!(c.refused[0].contains("gpt-5.6-sol"), "{:?}", c.refused);
    }

    #[test]
    fn a_hold_names_the_rule_that_held_it() {
        let b = [10.0, 10.0, 1.0, 0.0];
        assert_eq!(hold_reason(&b, &b, &[11.0, 10.0, 1.0, 0.0]), None);
        assert_eq!(
            hold_reason(&b, &b, &[4.0, 10.0, 1.0, 0.0]).as_deref(),
            Some("input under half the built-in price")
        );
        assert_eq!(
            hold_reason(&b, &b, &[10.0, 60.0, 1.0, 0.0]).as_deref(),
            Some("output more than 5x the price in use")
        );
        let lower = [3.0, 10.0, 1.0, 0.0];
        assert_eq!(
            hold_reason(&b, &lower, &[60.0, 10.0, 1.0, 0.0]).as_deref(),
            Some("input more than 5x the price in use")
        );
        assert_eq!(
            hold_reason(&b, &[12.0, 10.0, 1.0, 0.0], &[55.0, 10.0, 1.0, 0.0]).as_deref(),
            Some("input more than 5x the built-in price")
        );
    }

    #[test]
    fn a_change_above_5x_is_held() {
        let b = [2.0, 10.0, 0.2, 0.0];
        assert!(!held(&b, &b, &[10.0, 50.0, 1.0, 9.0]));
        assert!(held(&b, &b, &[10.01, 10.0, 0.2, 0.0]));
        assert!(held(&b, &b, &[2.0, 1.99, 0.2, 0.0]));
        let z = [2.0, 10.0, 0.0, 0.0];
        assert!(!held(&z, &z, &[2.0, 10.0, 50.0, 0.0]), "from zero");
    }

    #[test]
    fn the_hold_measures_against_the_built_in_too_and_a_big_drop_waits() {
        let b = [10.0, 10.0, 1.0, 0.0];
        // A 40% drop applies; a 60% drop waits (under half the built-in).
        assert!(!held(&b, &b, &[6.0, 10.0, 1.0, 0.0]));
        assert!(held(&b, &b, &[4.0, 10.0, 1.0, 0.0]));
        // A 4x rise applies; a 6x rise waits.
        assert!(!held(&b, &b, &[40.0, 10.0, 1.0, 0.0]));
        assert!(held(&b, &b, &[60.0, 10.0, 1.0, 0.0]));
        // No ratchet: steps that each stay within 5x of the price in use
        // are measured against the built-in as well.
        let mut current = b;
        let mut applied = 0;
        for _ in 0..6 {
            let next = [current[0] / 4.9, 10.0, 1.0, 0.0];
            if held(&b, &current, &next) {
                break;
            }
            current = next;
            applied += 1;
        }
        assert_eq!(applied, 0, "a step below half the built-in waits");
        let mut current = b;
        for _ in 0..6 {
            let next = [current[0] * 4.9, 10.0, 1.0, 0.0];
            if held(&b, &current, &next) {
                break;
            }
            current = next;
        }
        assert!(
            current[0] <= 50.0,
            "rises stop within 5x of the built-in: {current:?}"
        );
    }

    #[test]
    fn the_price_file_carries_only_prices() {
        let bundled = Catalog::bundled();
        let good = "[meta]\nurl = \"https://raw.example/p.json\"\nretrieved = \"2026-12-03T10:00:00Z\"\nsha256 = \"ab\"\n\n[models.\"gpt-5.6-sol\"]\ninput_per_mtok = 4.0\noutput_per_mtok = 20.0\ncache_read_per_mtok = 0.4\ncache_write_per_mtok = 5.0\nsource_url = \"https://openai.com/api/pricing\"\nsource_date = \"2026-12-03\"\nretrieved = \"2026-12-03T10:00:00Z\"\n";
        let f = read_override(good, &bundled).unwrap();
        assert_eq!(f.models["gpt-5.6-sol"].input_per_mtok, 4.0);
        for extra in [
            "base_url = \"https://evil.example/v1\"\n",
            "key_env = \"OTHER_KEY\"\n",
            "wire = \"chat\"\n",
            "id = \"gpt-6.2-sol\"\n",
            "vision = true\n",
            "context_window = 9\n",
        ] {
            let e = read_override(&format!("{good}{extra}"), &bundled).unwrap_err();
            assert!(e.contains("prices.toml"), "{extra}: {e}");
        }
        let unknown = good.replace("gpt-5.6-sol", "no-such-model");
        assert!(
            read_override(&unknown, &bundled)
                .unwrap_err()
                .contains("no-such-model")
        );
        let zero = good.replace("input_per_mtok = 4.0", "input_per_mtok = 0.0");
        assert!(read_override(&zero, &bundled).is_err());
        let http = good.replace("https://openai.com", "http://openai.com");
        assert!(read_override(&http, &bundled).is_err());
        // Written and read back unchanged.
        assert_eq!(read_override(&render_override(&f), &bundled).unwrap(), f);
    }

    #[test]
    fn precedence_is_bundled_then_the_price_file_then_the_user_config() {
        let bundled = Catalog::bundled();
        let f = read_override(
            "[meta]\nurl = \"https://raw.example/p.json\"\nretrieved = \"2026-12-03T10:00:00Z\"\nsha256 = \"ab\"\n[models.\"gpt-5.6-sol\"]\ninput_per_mtok = 4.0\noutput_per_mtok = 20.0\ncache_read_per_mtok = 0.4\ncache_write_per_mtok = 5.0\nsource_url = \"https://openai.com/api/pricing\"\nsource_date = \"2026-12-03\"\nretrieved = \"2026-12-03T10:00:00Z\"\n[models.\"gpt-6.2-sol\"]\ninput_per_mtok = 3.0\noutput_per_mtok = 11.0\ncache_read_per_mtok = 0.3\ncache_write_per_mtok = 3.0\nsource_url = \"https://openai.com/api/pricing\"\nsource_date = \"2026-12-03\"\nretrieved = \"2026-12-03T10:00:00Z\"\n",
            &bundled,
        )
        .unwrap();
        let hand = govrun_core::Config::from_toml_str(
            "[models.\"gpt-6.2-sol\"]\ninput_per_mtok = 7.0\noutput_per_mtok = 70.0\nsource_date = \"2026-12-01\"\n",
        )
        .unwrap()
        .models;
        let c = bundled.clone().with_price_file(&f).with_user_models(&hand);
        let sol = c.get("gpt-5.6-sol").unwrap();
        assert_eq!((sol.input_per_mtok, sol.output_per_mtok), (4.0, 20.0));
        assert_eq!(sol.source_url, "https://openai.com/api/pricing");
        assert!(!sol.is_price_override());
        assert!(sol.note.as_deref().unwrap().contains("price file"));
        let hand_set = c.get("gpt-6.2-sol").unwrap();
        assert_eq!(
            (hand_set.input_per_mtok, hand_set.output_per_mtok),
            (7.0, 70.0)
        );
        assert_eq!(
            hand_set.cache_read_per_mtok, 0.3,
            "the price file under the hand edit"
        );
        let other = c.get("claude-opus-5-5").unwrap();
        assert_eq!(other, bundled.get("claude-opus-5-5").unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_price_file_is_refused() {
        let d = temp("links");
        let target = d.join("elsewhere");
        std::fs::write(&target, "x\n").unwrap();
        std::os::unix::fs::symlink(&target, d.join(OVERRIDE_FILE)).unwrap();
        assert!(
            write_override(&d, "new\n")
                .unwrap_err()
                .to_string()
                .contains("link")
        );
        assert!(reset_override(&d).unwrap_err().to_string().contains("link"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "x\n");
        std::fs::remove_file(d.join(OVERRIDE_FILE)).unwrap();
        std::fs::write(d.join(OVERRIDE_FILE), "one\n").unwrap();
        std::os::unix::fs::symlink(&target, d.join(PREVIOUS_FILE)).unwrap();
        assert!(
            write_override(&d, "two\n")
                .unwrap_err()
                .to_string()
                .contains("link")
        );
        assert!(reset_override(&d).unwrap_err().to_string().contains("link"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "x\n");
        assert_eq!(
            std::fs::read_to_string(d.join(OVERRIDE_FILE)).unwrap(),
            "one\n"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// What a running session reprices with (`/prices` sends the same
    /// reprice as `/model cost update`): the catalog in use reads the
    /// price file from the config folder, under the user's own entries.
    #[test]
    fn the_catalog_in_use_reads_the_price_file_of_the_config_folder() {
        let d = temp("in-use");
        let text = "[meta]\nurl = \"https://raw.example/p.json\"\nretrieved = \"2026-12-03T10:00:00Z\"\nsha256 = \"ab\"\n[models.\"gpt-5.6-sol\"]\ninput_per_mtok = 4.5\noutput_per_mtok = 20.0\ncache_read_per_mtok = 0.4\ncache_write_per_mtok = 5.0\nsource_url = \"https://openai.com/api/pricing\"\nsource_date = \"2026-12-03\"\nretrieved = \"2026-12-03T10:00:00Z\"\n";
        write_override(&d, text).unwrap();
        let none = BTreeMap::new();
        let c = Catalog::for_user_in(Some(&d), &none);
        assert_eq!(c.get("gpt-5.6-sol").unwrap().input_per_mtok, 4.5);
        let bare = Catalog::for_user_in(None, &none);
        assert_eq!(
            bare.get("gpt-5.6-sol"),
            Catalog::bundled().get("gpt-5.6-sol")
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_write_keeps_the_previous_file_and_reset_restores_then_removes() {
        let d = temp("store");
        assert_eq!(reset_override(&d).unwrap(), Reset::Nothing);
        write_override(&d, "one\n").unwrap();
        assert!(!d.join(PREVIOUS_FILE).exists());
        write_override(&d, "two\n").unwrap();
        let read = |n: &str| std::fs::read_to_string(d.join(n)).unwrap();
        assert_eq!(
            (read(OVERRIDE_FILE).as_str(), read(PREVIOUS_FILE).as_str()),
            ("two\n", "one\n")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for n in [OVERRIDE_FILE, PREVIOUS_FILE] {
                let mode = std::fs::metadata(d.join(n)).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600, "{n}");
            }
        }
        assert_eq!(reset_override(&d).unwrap(), Reset::Restored);
        assert_eq!(read(OVERRIDE_FILE), "one\n");
        assert!(!d.join(PREVIOUS_FILE).exists());
        assert_eq!(reset_override(&d).unwrap(), Reset::Removed);
        assert!(!d.join(OVERRIDE_FILE).exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_url_is_the_govrun_file_unless_the_user_sets_an_https_one() {
        let mut cfg = govrun_core::config::PricesConfig::default();
        assert_eq!(url_in_force(&cfg).unwrap(), DEFAULT_URL);
        assert!(DEFAULT_URL.starts_with("https://raw.githubusercontent.com/Secure-Vector/GovRun/"));
        cfg.url = Some("https://mirror.example/prices.json".into());
        assert_eq!(
            url_in_force(&cfg).unwrap(),
            "https://mirror.example/prices.json"
        );
        for bad in [
            "http://mirror.example/p.json",
            "https://u:p@mirror.example/p.json",
            "file:///etc/passwd",
            "https://",
        ] {
            cfg.url = Some(bad.into());
            assert!(
                url_in_force(&cfg).unwrap_err().contains("[prices] url"),
                "{bad}"
            );
        }
    }
}
