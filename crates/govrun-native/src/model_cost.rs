//! `/model cost show|update|reset|list`: the catalog prices with their
//! source, and the user's corrections in the user config's
//! `[models."<id>"]` (never a repository's policy). A write is atomic
//! (temp file, then rename) and refused over a config that does not parse.

use std::collections::BTreeMap;
use std::path::Path;

use govrun_core::ModelOverride;
use govrun_provider::{Catalog, ModelInfo, PER_UNIT};
use toml_edit::{DocumentMut, Item, Table, value};

/// What `/model cost` answers a bad argument with.
pub const USAGE: &str = "/model cost show <id> · update <id> <in> <out> [<cache read> <cache write>] · reset <id> · list";

/// `/model cost`'s argument.
#[derive(Debug, Clone, PartialEq)]
pub enum CostArg {
    /// Every field of one model, with its source.
    Show(String),
    /// New prices, USD per million tokens: input and output, then
    /// optionally cache read and cache write.
    Update(String, Vec<f64>),
    /// Drops the user's prices for one model.
    Reset(String),
    /// The user's corrections.
    List,
}

// Prices are always finite (`parse` refuses the rest), so equality is
// reflexive.
impl Eq for CostArg {}

/// Parses what follows `/model cost`.
pub fn parse(arg: &str) -> Result<CostArg, String> {
    let words: Vec<&str> = arg.split_whitespace().collect();
    match words.as_slice() {
        [] | ["list"] => Ok(CostArg::List),
        ["show", id] => Ok(CostArg::Show(id.to_string())),
        ["reset", id] => Ok(CostArg::Reset(id.to_string())),
        ["update", id, nums @ ..] if nums.len() == 2 || nums.len() == 4 => {
            let mut out = Vec::new();
            for n in nums {
                let v: f64 = n
                    .trim_start_matches('$')
                    .parse()
                    .ok()
                    .filter(|v: &f64| v.is_finite())
                    .ok_or_else(|| format!("price `{n}` is not a number · {USAGE}"))?;
                out.push(v);
            }
            Ok(CostArg::Update(id.to_string(), out))
        }
        _ => Err(format!("usage: {USAGE}")),
    }
}

/// The four prices an update writes: input and output as given (both
/// must be above zero), cache read and write as given (zero or more) or,
/// when left out, the model's current ones.
pub fn prices(m: &ModelInfo, nums: &[f64]) -> Result<[f64; 4], String> {
    let ok = |v: f64, positive: bool| v.is_finite() && (v > 0.0 || (!positive && v == 0.0));
    let (input, output) = (nums[0], nums[1]);
    if !ok(input, true) || !ok(output, true) {
        return Err(format!(
            "prices must be above zero: input {input}, output {output} (USD {PER_UNIT})"
        ));
    }
    let (read, write) = match nums {
        [_, _, r, w] => (*r, *w),
        _ => (m.cache_read_per_mtok, m.cache_write_per_mtok),
    };
    if !ok(read, false) || !ok(write, false) {
        return Err(format!(
            "cache prices must be zero or more: read {read}, write {write}"
        ));
    }
    Ok([input, output, read, write])
}

/// `$3.00`: a price with two decimals.
fn usd(v: f64) -> String {
    format!("${v:.2}")
}

/// `/model cost show <id>`: every field with its source. `user` is the
/// catalog with the user's overrides, `bundled` the one this build ships.
pub fn show_lines(user: &Catalog, bundled: &Catalog, id: &str) -> Result<Vec<String>, String> {
    let m = user.get(id).ok_or_else(|| unknown(id))?;
    let mut out = vec![format!(
        "{} · {} · provider {} (api {})",
        m.id,
        m.display_name(),
        m.provider,
        m.api.name()
    )];
    out.push(format!(
        "  price {} · cache read {} · cache write {} {PER_UNIT}",
        m.price_text(),
        usd(m.cache_read_per_mtok),
        usd(m.cache_write_per_mtok)
    ));
    out.push(format!(
        "  window {} · max output {}",
        crate::window_text(m.context_window),
        if m.max_output == 0 {
            "not stated".to_string()
        } else {
            crate::window_text(m.max_output)
        }
    ));
    let mut access = Vec::new();
    if let Some(k) = &m.key_env {
        access.push(format!("key {k}"));
    }
    if let Some(b) = &m.base_url {
        access.push(format!("endpoint {b}"));
    }
    if !access.is_empty() {
        out.push(format!("  {}", access.join(" · ")));
    }
    if m.is_price_override() {
        out.push(format!("  source: your config, {}", m.source_date));
        if let Some(b) = bundled.get(id) {
            out.push(format!(
                "  catalog: {} from {} ({})",
                b.price_text(),
                b.source_url,
                b.source_date
            ));
        }
    } else {
        out.push(format!("  source: {} ({})", m.source_url, m.source_date));
        if let Some(n) = m.note.as_deref().filter(|n| !n.is_empty()) {
            out.push(format!("  note: {n}"));
        }
    }
    out.push(format!("  {}", govrun_tui::brand::PRICE_NOTE));
    Ok(out)
}

/// `unknown model <id>`.
fn unknown(id: &str) -> String {
    format!("unknown model {id} · govrun models lists the catalog")
}

/// `/model cost list`: one line per model the user config prices.
pub fn list_lines(models: &BTreeMap<String, ModelOverride>, bundled: &Catalog) -> Vec<String> {
    let priced: Vec<_> = models.iter().filter(|(_, o)| o.has_prices()).collect();
    if priced.is_empty() {
        return vec![
            "model cost: no overrides · /model cost update <id> <in> <out> sets one".to_string(),
        ];
    }
    let mut out = vec![format!(
        "model cost: {} {} in your config",
        priced.len(),
        if priced.len() == 1 {
            "override"
        } else {
            "overrides"
        }
    )];
    let user = bundled.clone().with_user_models(models);
    for (id, o) in priced {
        let Some(m) = user.get(id) else {
            out.push(format!("  {id} · not in the catalog, ignored"));
            continue;
        };
        if m.is_price_override() {
            out.push(format!(
                "  {id} · {} · set {}",
                m.price_text(),
                m.source_date
            ));
        }
        for p in govrun_provider::catalog::override_problems(o) {
            out.push(format!("  {id} · {p}"));
        }
    }
    out
}

/// The config `text` with `[models."<id>"]` holding `prices`,
/// `source_url = "config"` and `source_date = today`; any other key of
/// that table (a `base_url`) is kept, and so is the rest of the file.
pub fn update_text(text: &str, id: &str, prices: [f64; 4], today: &str) -> Result<String, String> {
    let mut doc = parse_doc(text)?;
    let models = doc
        .entry("models")
        .or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        })
        .as_table_mut()
        .ok_or("`models` in the config is not a table")?;
    let entry = models
        .entry(id)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()
        .ok_or_else(|| format!("`models.\"{id}\"` in the config is not a table"))?;
    for (k, v) in [
        ("input_per_mtok", prices[0]),
        ("output_per_mtok", prices[1]),
        ("cache_read_per_mtok", prices[2]),
        ("cache_write_per_mtok", prices[3]),
    ] {
        entry.insert(k, value(v));
    }
    entry.insert("source_url", value(govrun_provider::catalog::CONFIG_SOURCE));
    entry.insert("source_date", value(today));
    Ok(doc.to_string())
}

/// The config `text` without the prices of `[models."<id>"]` (the table
/// goes when nothing else is left in it); `None` when it had none.
pub fn reset_text(text: &str, id: &str) -> Result<Option<String>, String> {
    let mut doc = parse_doc(text)?;
    let Some(models) = doc.get_mut("models").and_then(Item::as_table_mut) else {
        return Ok(None);
    };
    let Some(entry) = models.get_mut(id).and_then(Item::as_table_mut) else {
        return Ok(None);
    };
    let mut removed = false;
    for k in PRICE_KEYS {
        removed |= entry.remove(k).is_some();
    }
    if !removed {
        return Ok(None);
    }
    if entry.is_empty() {
        models.remove(id);
    }
    if models.is_empty() {
        doc.remove("models");
    }
    Ok(Some(doc.to_string()))
}

/// The keys a price override writes.
const PRICE_KEYS: [&str; 6] = [
    "input_per_mtok",
    "output_per_mtok",
    "cache_read_per_mtok",
    "cache_write_per_mtok",
    "source_url",
    "source_date",
];

/// The config text as a document; refused when it does not parse, so a
/// write never replaces a file the user is still fixing.
fn parse_doc(text: &str) -> Result<DocumentMut, String> {
    text.parse::<DocumentMut>()
        .map_err(|e| format!("the config does not parse ({e}); fix it, nothing was written"))
}

/// `/model cost update` into the config at `path`: the id must be in the
/// catalog, the prices valid. The line to show on success.
pub fn update_at(
    path: &Path,
    bundled: &Catalog,
    id: &str,
    nums: &[f64],
    today: &str,
) -> Result<String, String> {
    let m = bundled.get(id).ok_or_else(|| unknown(id))?;
    let p = prices(m, nums)?;
    let text = crate::setup::read_optional(path)?.unwrap_or_default();
    let out = update_text(&text, id, p, today)?;
    check_config(&out)?;
    write(path, &out)?;
    Ok(format!(
        "model cost: {id} now ${:.2} in / ${:.2} out {PER_UNIT}, from the next call · cache read ${:.2}, write ${:.2} · saved to {}",
        p[0],
        p[1],
        p[2],
        p[3],
        path.display()
    ))
}

/// `/model cost reset` in the config at `path`. The line to show.
pub fn reset_at(path: &Path, bundled: &Catalog, id: &str) -> Result<String, String> {
    let m = bundled.get(id).ok_or_else(|| unknown(id))?;
    let text = crate::setup::read_optional(path)?.unwrap_or_default();
    match reset_text(&text, id)? {
        Some(out) => {
            check_config(&out)?;
            write(path, &out)?;
            Ok(format!(
                "model cost: {id} back to the catalog's {} ({})",
                m.price_text(),
                m.source_date
            ))
        }
        None => Ok(format!("model cost: {id} has no override")),
    }
}

/// The written text must still load as the user config.
fn check_config(text: &str) -> Result<(), String> {
    govrun_core::Config::from_toml_str(text)
        .map(|_| ())
        .map_err(|e| format!("the config would not load ({e}); nothing was written"))
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    crate::setup::write_atomic(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Today as YYYY-MM-DD (local time).
pub fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundled() -> Catalog {
        Catalog::bundled()
    }

    fn models(text: &str) -> BTreeMap<String, ModelOverride> {
        govrun_core::Config::from_toml_str(text).unwrap().models
    }

    #[test]
    fn parse_reads_every_form_and_refuses_the_rest() {
        assert_eq!(parse(""), Ok(CostArg::List));
        assert_eq!(parse("list"), Ok(CostArg::List));
        assert_eq!(parse("show x"), Ok(CostArg::Show("x".into())));
        assert_eq!(parse("reset x"), Ok(CostArg::Reset("x".into())));
        assert_eq!(
            parse("update x 3 15"),
            Ok(CostArg::Update("x".into(), vec![3.0, 15.0]))
        );
        assert_eq!(
            parse("update x $3 $15 0.3 3.75"),
            Ok(CostArg::Update("x".into(), vec![3.0, 15.0, 0.3, 3.75]))
        );
        assert!(parse("update x 3").is_err());
        assert!(parse("update x 3 15 1").is_err());
        assert!(
            parse("update x three 15")
                .unwrap_err()
                .contains("not a number")
        );
        assert!(parse("show").is_err());
    }

    #[test]
    fn update_round_trips_through_the_config_and_takes_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# mine\n[egress]\nallow = [\"a.example\"]\n[models.\"deepseek-v4-pro\"]\nbase_url = \"http://127.0.0.1:9/v1\"\n",
        )
        .unwrap();
        let c = bundled();
        let line = update_at(&path, &c, "claude-sonnet-5", &[3.0, 15.0], "2026-10-07").unwrap();
        assert!(
            line.contains("$3.00 in / $15.00 out per 1M tokens"),
            "{line}"
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# mine\n[egress]"), "{text}");
        assert!(
            text.contains("base_url = \"http://127.0.0.1:9/v1\""),
            "{text}"
        );
        let user = c.clone().with_user_models(&models(&text));
        let m = user.get("claude-sonnet-5").unwrap();
        assert_eq!((m.input_per_mtok, m.output_per_mtok), (3.0, 15.0));
        let b = c.get("claude-sonnet-5").unwrap();
        // Cache prices left out keep the catalog's.
        assert_eq!(m.cache_read_per_mtok, b.cache_read_per_mtok);
        assert!(m.is_price_override() && !m.is_override());
        assert_eq!(m.source_date, "2026-10-07");
        let shown = show_lines(&user, &c, "claude-sonnet-5").unwrap().join("\n");
        assert!(shown.contains("source: your config, 2026-10-07"), "{shown}");
        assert!(shown.contains(&b.source_url), "{shown}");
        let list = list_lines(&models(&text), &c).join("\n");
        assert!(
            list.contains("claude-sonnet-5 · $3.00 in / $15.00 out per 1M tokens"),
            "{list}"
        );
        // Reset drops the prices, keeps the other model's base URL.
        let line = reset_at(&path, &c, "claude-sonnet-5").unwrap();
        assert!(line.contains("back to the catalog"), "{line}");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("claude-sonnet-5"), "{text}");
        assert!(text.contains("deepseek-v4-pro"), "{text}");
        let after = c.clone().with_user_models(&models(&text));
        assert_eq!(after.get("claude-sonnet-5"), c.get("claude-sonnet-5"));
        assert!(
            reset_at(&path, &c, "claude-sonnet-5")
                .unwrap()
                .contains("no override")
        );
        assert!(list_lines(&models(&text), &c)[0].contains("no overrides"));
    }

    #[test]
    fn update_refuses_unknown_ids_bad_prices_and_a_broken_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let c = bundled();
        let e = update_at(&path, &c, "no-such-model", &[1.0, 2.0], "2026-10-07").unwrap_err();
        assert!(e.starts_with("unknown model no-such-model"), "{e}");
        for bad in [[0.0, 1.0], [1.0, -2.0], [f64::NAN, 1.0]] {
            let e = update_at(&path, &c, "claude-sonnet-5", &bad, "2026-10-07").unwrap_err();
            assert!(e.contains("above zero"), "{e}");
        }
        let e = update_at(&path, &c, "claude-sonnet-5", &[1.0, 2.0, -1.0, 0.0], "d").unwrap_err();
        assert!(e.contains("zero or more"), "{e}");
        assert!(!path.exists(), "nothing written");
        std::fs::write(&path, "[budget\n").unwrap();
        let e = update_at(&path, &c, "claude-sonnet-5", &[1.0, 2.0], "d").unwrap_err();
        assert!(e.contains("does not parse"), "{e}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[budget\n");
    }

    #[test]
    fn list_names_a_bad_field_of_a_known_model() {
        let c = bundled();
        let m = models(
            "[models.\"claude-sonnet-5\"]\ninput_per_mtok = 0.0\noutput_per_mtok = -2.0\n[models.\"nope\"]\ninput_per_mtok = 1.0\n",
        );
        let l = list_lines(&m, &c).join("\n");
        assert!(
            l.contains("claude-sonnet-5 · price input_per_mtok 0 ignored (must be > 0)"),
            "{l}"
        );
        assert!(
            l.contains("claude-sonnet-5 · price output_per_mtok -2 ignored (must be > 0)"),
            "{l}"
        );
        assert!(!l.contains("claude-sonnet-5 · not in the catalog"), "{l}");
        assert!(l.contains("nope · not in the catalog, ignored"), "{l}");
    }

    #[test]
    fn show_names_every_field_and_its_source() {
        let c = bundled();
        let s = show_lines(&c, &c, "deepseek-v4-pro").unwrap().join("\n");
        let m = c.get("deepseek-v4-pro").unwrap();
        for want in [
            "provider deepseek (api openai)",
            "per 1M tokens",
            "key DEEPSEEK_API_KEY",
            "endpoint https://",
            &m.source_url,
            &m.source_date,
            "not GovRun's",
        ] {
            assert!(s.contains(want), "{want}: {s}");
        }
        assert!(
            show_lines(&c, &c, "nope")
                .unwrap_err()
                .starts_with("unknown model nope")
        );
    }
}
