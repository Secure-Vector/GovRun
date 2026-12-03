//! `/prices` in the pane: the provider pick (Enter marks providers, a
//! row at the top checks the marked ones) and, after the table, the apply
//! list (all, the marked providers, or skip; a held change applies only
//! when its own row is marked). Both reuse the list overlay; the marks
//! are its rows' `marked` flags, as `/learn`'s are.

use crate::list::{ListKind, ListOverlay, ListRow};
use crate::prices_cli::Prepared;
use govrun_provider::prices::Change;

/// `/prices`'s forms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PricesArg {
    /// `/prices`: the provider pick.
    Ask,
    /// `/prices all` (empty) or `/prices <provider> ...`.
    Check(Vec<String>),
    Reset,
    Show,
}

/// The words after `/prices`.
pub fn parse(arg: Option<&str>) -> PricesArg {
    let words: Vec<String> = arg
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    match words
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => PricesArg::Ask,
        ["all"] => PricesArg::Check(Vec::new()),
        ["reset"] => PricesArg::Reset,
        ["show"] => PricesArg::Show,
        _ => PricesArg::Check(words),
    }
}

/// What Enter on a row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// A mark changed; the list stays.
    Stay,
    /// The list closes and this command runs.
    Slash(String),
    /// The list closes and the harness applies this choice
    /// ([`choice_of`]).
    Apply(String),
}

fn marked(l: &ListOverlay, prefix: &str) -> Vec<String> {
    l.rows
        .iter()
        .filter(|r| r.marked)
        .filter_map(|r| r.key.strip_prefix(prefix).map(str::to_string))
        .collect()
}

/// The `go` row's label and state for the marks now.
fn refresh_go(l: &mut ListOverlay) {
    let n = marked(l, "p:").len();
    let check = l.kind == ListKind::Prices;
    if let Some(go) = l.rows.iter_mut().find(|r| r.key == "go") {
        go.label = if check {
            format!("Check chosen providers ({n})")
        } else {
            format!("Apply for chosen providers ({n})")
        };
        go.enabled = n > 0;
    }
}

/// `/prices`: all providers, or the ones marked below.
pub fn pick_list(providers: &[String]) -> ListOverlay {
    let mut rows = vec![
        ListRow::item("all", "Check all providers", ""),
        ListRow {
            why: "Enter on a provider below marks it".to_string(),
            ..ListRow::item("go", "", "")
        },
        ListRow::header("providers · Enter marks one"),
    ];
    rows.extend(
        providers
            .iter()
            .map(|p| ListRow::item(&format!("p:{p}"), p, "")),
    );
    let mut l = ListOverlay::new(ListKind::Prices, "check prices · Esc closes", rows);
    refresh_go(&mut l);
    l
}

/// A change's biggest move as one phrase: `in $4.00 → $5.00`.
fn biggest(c: &Change) -> String {
    const NAMES: [&str; 4] = ["in", "out", "cache read", "cache write"];
    let moved = |i: usize| {
        let (o, n) = (c.old[i], c.new[i]);
        match (o > 0.0, n > 0.0) {
            (true, true) => (n / o).ln().abs(),
            _ if o == n => 0.0,
            _ => f64::INFINITY,
        }
    };
    let i = (0..4)
        .max_by(|a, b| moved(*a).total_cmp(&moved(*b)))
        .unwrap_or(0);
    let m = crate::prices_cli::money;
    format!("{} {} → {}", NAMES[i], m(c.old[i]), m(c.new[i]))
}

/// After the table: apply all, the marked providers' changes, or skip.
/// Each held change has its own row and applies only when marked.
pub fn apply_list(p: &Prepared) -> ListOverlay {
    let within = p.cmp.changes.iter().filter(|c| c.hold.is_none()).count();
    let mut rows = vec![
        ListRow::item(
            "all",
            &format!("Apply all ({within} within the rules)"),
            &format!(
                "{} · {} held · {} not checked",
                changes_word(p.cmp.changes.len()),
                p.cmp.changes.len() - within,
                p.cmp.not_checked.len()
            ),
        ),
        ListRow {
            why: "Enter on a provider below marks it".to_string(),
            ..ListRow::item("go", "", "")
        },
        ListRow::item("skip", "Skip", "nothing changes"),
    ];
    let mut providers: Vec<&str> = p
        .cmp
        .changes
        .iter()
        .filter(|c| c.hold.is_none())
        .map(|c| c.provider.as_str())
        .collect();
    providers.sort_unstable();
    providers.dedup();
    if !providers.is_empty() {
        rows.push(ListRow::header("providers · Enter marks one"));
        for prov in providers {
            let mine: Vec<&Change> = p
                .cmp
                .changes
                .iter()
                .filter(|c| c.hold.is_none() && c.provider == prov)
                .collect();
            // The provider's largest change, so nobody applies blind when
            // the table does not fit under the list.
            let top = mine
                .iter()
                .max_by(|a, b| {
                    let r = |c: &Change| {
                        (0..4)
                            .map(|i| match (c.old[i] > 0.0, c.new[i] > 0.0) {
                                (true, true) => (c.new[i] / c.old[i]).ln().abs(),
                                _ => 0.0,
                            })
                            .fold(0.0, f64::max)
                    };
                    r(a).total_cmp(&r(b))
                })
                .map(|c| format!(" · {} {}", c.id, biggest(c)))
                .unwrap_or_default();
            rows.push(ListRow::item(
                &format!("p:{prov}"),
                prov,
                &format!("{}{top}", changes_word(mine.len())),
            ));
        }
    }
    let held: Vec<&Change> = p.cmp.changes.iter().filter(|c| c.hold.is_some()).collect();
    if !held.is_empty() {
        rows.push(ListRow::header("held · Enter marks one to apply it too"));
        for c in held {
            rows.push(ListRow::item(
                &format!("h:{}", c.id),
                &c.id,
                &format!("{} · {}", biggest(c), c.hold.as_deref().unwrap_or_default()),
            ));
        }
    }
    let mut l = ListOverlay::new(ListKind::PricesApply, "apply the prices? · Esc skips", rows);
    // The table under the choices, in view while the user picks.
    l.footer = p.lines.clone();
    refresh_go(&mut l);
    l
}

/// Enter on `key` in a `/prices` list.
pub fn on_pick(l: &mut ListOverlay, key: &str) -> Step {
    if key.starts_with("p:") || key.starts_with("h:") {
        if let Some(r) = l.rows.iter_mut().find(|r| r.key == key) {
            r.marked = !r.marked;
        }
        refresh_go(l);
        return Step::Stay;
    }
    let providers = marked(l, "p:");
    match (&l.kind, key) {
        (ListKind::Prices, "all") => Step::Slash("/prices all".to_string()),
        (ListKind::Prices, "go") => Step::Slash(format!("/prices {}", providers.join(" "))),
        (ListKind::PricesApply, "all" | "go") => {
            let held = marked(l, "h:").join(",");
            let which = if key == "all" {
                "all".to_string()
            } else {
                format!("go\t{}", providers.join(","))
            };
            Step::Apply(format!("{which}\theld\t{held}"))
        }
        _ => Step::Apply("skip".to_string()),
    }
}

/// An apply choice: the providers (`None` for all) and the held changes
/// the user marked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub providers: Option<Vec<String>>,
    pub held: Vec<String>,
}

/// The choice a [`Step::Apply`] key carries; `None` for skip.
pub fn choice_of(key: &str) -> Option<Choice> {
    let (which, held) = key.split_once("\theld\t")?;
    let list = |s: &str| -> Vec<String> {
        s.split(',')
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect()
    };
    let providers = match which.split_once('\t') {
        Some(("go", p)) => Some(list(p)),
        None if which == "all" => None,
        _ => return None,
    };
    Some(Choice {
        providers,
        held: list(held),
    })
}

/// The changes of `p` a choice takes, in the table's order: those within
/// the rules for the chosen providers, and each held change the user
/// marked.
pub fn chosen<'a>(p: &'a Prepared, c: &Choice) -> Vec<&'a Change> {
    p.cmp
        .changes
        .iter()
        .filter(|ch| match &ch.hold {
            Some(_) => c.held.contains(&ch.id),
            None => c
                .providers
                .as_ref()
                .is_none_or(|ps| ps.contains(&ch.provider)),
        })
        .collect()
}

/// "1 change", "3 changes".
fn changes_word(n: usize) -> String {
    if n == 1 {
        "1 change".to_string()
    } else {
        format!("{n} changes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prices_cli::Prepared;
    use govrun_provider::prices::{Change, Comparison};

    fn change(provider: &str, id: &str, hold: Option<&str>) -> Change {
        Change {
            provider: provider.into(),
            id: id.into(),
            old: [1.0, 2.0, 0.0, 0.0],
            new: [1.5, 2.0, 0.0, 0.0],
            source_url: None,
            source_date: "2026-12-03".into(),
            hold: hold.map(str::to_string),
        }
    }

    fn prepared() -> Prepared {
        Prepared {
            url: "https://raw.githubusercontent.com/x/prices.json".into(),
            sha256: "ab".repeat(32),
            checked: chrono::Utc::now(),
            cmp: Comparison {
                changes: vec![
                    change("openai", "gpt-a", None),
                    change(
                        "openai",
                        "gpt-b",
                        Some("input more than 5x the price in use"),
                    ),
                    change("anthropic", "claude-a", None),
                ],
                ..Comparison::default()
            },
            lines: vec![
                "price file from raw.githubusercontent.com".into(),
                "the table".into(),
            ],
        }
    }

    fn keys(l: &ListOverlay) -> Vec<String> {
        l.rows
            .iter()
            .filter(|r| !r.header)
            .map(|r| r.key.clone())
            .collect()
    }

    #[test]
    fn the_forms_of_prices() {
        assert_eq!(parse(None), PricesArg::Ask);
        assert_eq!(parse(Some("all")), PricesArg::Check(vec![]));
        assert_eq!(parse(Some("reset")), PricesArg::Reset);
        assert_eq!(parse(Some("show")), PricesArg::Show);
        assert_eq!(
            parse(Some("openai  anthropic")),
            PricesArg::Check(vec!["openai".into(), "anthropic".into()])
        );
    }

    #[test]
    fn the_pick_marks_providers_and_checks_the_marked_ones() {
        let mut l = pick_list(&["anthropic".into(), "openai".into(), "xai".into()]);
        assert_eq!(l.kind, ListKind::Prices);
        assert_eq!(
            keys(&l),
            vec!["all", "go", "p:anthropic", "p:openai", "p:xai"]
        );
        let go = |l: &ListOverlay| l.rows.iter().find(|r| r.key == "go").cloned().unwrap();
        assert!(!go(&l).enabled, "nothing marked yet");
        assert_eq!(on_pick(&mut l, "p:openai"), Step::Stay);
        assert_eq!(on_pick(&mut l, "p:anthropic"), Step::Stay);
        assert!(go(&l).enabled);
        assert!(go(&l).label.contains('2'), "{}", go(&l).label);
        assert_eq!(
            on_pick(&mut l, "go"),
            Step::Slash("/prices anthropic openai".into())
        );
        // Enter again takes a mark off.
        assert_eq!(on_pick(&mut l, "p:anthropic"), Step::Stay);
        assert_eq!(on_pick(&mut l, "go"), Step::Slash("/prices openai".into()));
        assert_eq!(on_pick(&mut l, "all"), Step::Slash("/prices all".into()));
    }

    #[test]
    fn the_apply_list_says_what_would_change_without_the_table() {
        let mut p = prepared();
        p.cmp.not_checked = vec!["x".into(), "y".into()];
        // claude-a's output moves more than its input: that is its line.
        p.cmp.changes[2].new = [1.1, 4.0, 0.0, 0.0];
        let l = apply_list(&p);
        let row = |k: &str| l.rows.iter().find(|r| r.key == k).cloned().unwrap();
        assert_eq!(row("all").note, "3 changes · 1 held · 2 not checked");
        assert_eq!(row("p:openai").note, "1 change · gpt-a in $1.00 → $1.50");
        assert_eq!(
            row("p:anthropic").note,
            "1 change · claude-a out $2.00 → $4.00"
        );
        assert_eq!(
            row("h:gpt-b").note,
            "in $1.00 → $1.50 · input more than 5x the price in use"
        );
    }

    #[test]
    fn the_apply_list_keeps_a_held_change_out_until_its_own_row_is_marked() {
        let p = prepared();
        let mut l = apply_list(&p);
        assert_eq!(l.kind, ListKind::PricesApply);
        // The table stays in view under the choices while the user picks.
        assert_eq!(l.footer, p.lines);
        assert_eq!(
            keys(&l),
            vec!["all", "go", "skip", "p:anthropic", "p:openai", "h:gpt-b"]
        );
        let held = l.rows.iter().find(|r| r.key == "h:gpt-b").unwrap();
        assert!(held.note.contains("more than 5x"), "{}", held.note);
        // All: the changes within the rules only.
        let Step::Apply(k) = on_pick(&mut l, "all") else {
            panic!("apply")
        };
        let ids = |k: &str| {
            chosen(&p, &choice_of(k).unwrap())
                .iter()
                .map(|c| c.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&k), vec!["gpt-a", "claude-a"]);
        // The held row marked: it comes too.
        assert_eq!(on_pick(&mut l, "h:gpt-b"), Step::Stay);
        let Step::Apply(k) = on_pick(&mut l, "all") else {
            panic!("apply")
        };
        assert_eq!(ids(&k), vec!["gpt-a", "gpt-b", "claude-a"]);
        // Chosen providers: only theirs (and the marked held one).
        assert_eq!(on_pick(&mut l, "h:gpt-b"), Step::Stay);
        assert_eq!(on_pick(&mut l, "p:anthropic"), Step::Stay);
        let Step::Apply(k) = on_pick(&mut l, "go") else {
            panic!("apply")
        };
        assert_eq!(ids(&k), vec!["claude-a"]);
        assert_eq!(on_pick(&mut l, "skip"), Step::Apply("skip".into()));
        assert!(choice_of("skip").is_none());
        // A key that is not one of ours chooses nothing.
        assert!(choice_of("go\tnope").is_none() || ids("go\tnope").is_empty());
    }
}
