//! The seven analyses. Each finding carries its evidence and an estimated
//! saving in tokens per session (the saving over the whole history divided
//! by the number of sessions).

use std::collections::{BTreeMap, BTreeSet};

use crate::apply::learned_rule_lines;
use crate::input::{Inputs, Line, Session, tokens_of_bytes};
use crate::report::{Finding, FindingKind, Proposal, Report, ToolSpend, Totals, fmt_tokens};

/// A whole read above this many tokens gets an outline-first proposal.
pub const LARGE_READ_TOKENS: u64 = 8_000;
/// Repeated-read findings below this saving per session are noise.
pub const MIN_REPEATED_READ_SAVING: u64 = 500;
/// What an outline plus one ranged read costs instead.
const OUTLINE_READ_TOKENS: u64 = 1_500;
/// What a spilled result's stub costs in the context.
const SPILL_STUB_TOKENS: u64 = 40;
/// Shell output at or above this is worth a parsed command.
const BIG_BASH_TOKENS: u64 = 2_000;
/// What a sensor's parsed summary costs instead.
const SENSOR_SUMMARY_TOKENS: u64 = 200;
/// Tokens a generated folder must cost before it is worth a glob.
const GENERATED_MIN_TOKENS: u64 = 1_000;
/// Folders that are build output or dependencies, never source.
const GENERATED_DIRS: [&str; 8] = [
    "target",
    "node_modules",
    "dist",
    "build",
    "vendor",
    ".venv",
    "__pycache__",
    ".next",
];
/// The lowest soft cap `/learn` proposes.
const MIN_SOFT_CAP_PCT: u8 = 40;
/// The smallest map budget `/learn` proposes.
const MIN_MAP_TOKENS: u32 = 1_000;
/// Compaction at or before this turn means the prefix itself is heavy.
const EARLY_TURN: u32 = 2;

/// (session, reads, tokens, first turn, tokens beyond the first read)
type ReadHit = (String, u64, u64, u32, u64);
/// (path, start, end) of one read.
type ReadKey = (String, Option<u64>, Option<u64>);
/// (runs, spilled runs, tokens that entered the context, full output
/// tokens, evidence lines)
type BashRuns = (u64, u64, u64, u64, Vec<String>);
/// (session, fires, first turn, average call input)
pub(crate) type RuleHit = (String, u32, u32, u64);

/// The analysis and the apply step.
#[derive(Debug, Default, Clone, Copy)]
pub struct Learner;

fn norm_path(p: &str) -> String {
    let p = p.replace('\\', "/");
    p.trim_start_matches("./").to_string()
}

fn norm_text(t: &str) -> String {
    let cleaned: String = t
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn norm_cmd(c: &str) -> String {
    c.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn short(t: &str, n: usize) -> String {
    let one = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= n {
        one
    } else {
        let cut: String = one.chars().take(n.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

/// The tool result tokens that entered the context.
fn entered(bytes: u64, spilled: bool) -> u64 {
    if spilled {
        SPILL_STUB_TOKENS
    } else {
        tokens_of_bytes(bytes)
    }
}

fn target(tool: &str, input: &serde_json::Value, summary: Option<&str>) -> String {
    let get = |k: &str| input.get(k).and_then(serde_json::Value::as_str);
    match tool {
        "bash" => get("command").map(norm_cmd).unwrap_or_default(),
        "fetch" => get("url").unwrap_or_default().to_string(),
        "grep" | "glob" => get("path")
            .map(norm_path)
            .or_else(|| get("pattern").map(str::to_string))
            .unwrap_or_default(),
        _ => get("path")
            .map(norm_path)
            .or_else(|| summary.map(str::to_string))
            .unwrap_or_default(),
    }
}

/// `test`, `lint`, `fmt` or `typecheck` for a shell command, if it is one.
fn command_name(cmd: &str) -> Option<&'static str> {
    let c = format!(" {} ", cmd.to_lowercase());
    let has = |ws: &[&str]| ws.iter().any(|w| c.contains(w));
    if has(&[" test ", " pytest ", " jest ", " vitest ", " nextest "]) {
        Some("test")
    } else if has(&[
        " clippy ",
        " lint ",
        " eslint ",
        " ruff check ",
        " golangci-lint ",
    ]) {
        Some("lint")
    } else if has(&[" fmt ", " format ", " prettier ", " black ", " gofmt "]) {
        Some("fmt")
    } else if has(&[" check ", " tsc ", " mypy ", " pyright ", " typecheck "]) {
        Some("typecheck")
    } else {
        None
    }
}

/// A command the brief accepts: no shell operators.
fn plain_command(cmd: &str) -> bool {
    !cmd.chars()
        .any(|c| matches!(c, '|' | '&' | ';' | '<' | '>' | '$' | '`' | '\n'))
}

/// Command names the brief's `## Commands` sections configure.
fn brief_commands(brief: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut on = false;
    for line in brief.lines() {
        let l = line.trim();
        if let Some(h) = l.strip_prefix("## ") {
            on = h.trim().eq_ignore_ascii_case("commands");
            continue;
        }
        if !on {
            continue;
        }
        let item = l.trim_start_matches("- ").trim_start_matches("* ");
        if let Some((k, v)) = item.split_once(':') {
            if v.trim().is_empty() {
                continue;
            }
            let k = k.trim().to_ascii_lowercase();
            out.insert(match k.as_str() {
                "format" => "fmt".to_string(),
                "check" => "typecheck".to_string(),
                _ => k,
            });
        }
    }
    out
}

/// Whether a learned block already carries what `p` would write: the
/// same brief line, or any `map-tokens` option (a learned budget is not
/// ratcheted down again from the same history).
fn already_learned(brief: &str, p: &Proposal) -> bool {
    let lines = crate::apply::learned_lines(brief);
    let has = |section: &str, line: &str| lines.iter().any(|(s, l)| s == section && l == line);
    match p {
        Proposal::BriefRule(t) => has("rules", &format!("- {t}")),
        Proposal::BriefCommand { name, cmd } => has("commands", &format!("- {name}: {cmd}")),
        Proposal::NeverTouch(g) => has("never touch", &format!("- `{g}`")),
        Proposal::Limit { key, .. } => match key.strip_prefix("options.") {
            Some(k) => lines
                .iter()
                .any(|(s, l)| s == "options" && l.starts_with(&format!("- {k}:"))),
            None => false,
        },
        _ => false,
    }
}

struct Ctx<'a> {
    inputs: &'a Inputs,
    n: u64,
    brief_lower: String,
}

impl Ctx<'_> {
    fn per_session(&self, total: u64) -> u64 {
        total / self.n.max(1)
    }

    fn in_brief(&self, text: &str) -> bool {
        self.brief_lower.contains(&text.to_lowercase())
    }
}

impl Learner {
    /// Every analysis over `inputs`, findings sorted by saving.
    pub fn analyse(inputs: &Inputs) -> Report {
        let n = inputs.sessions.len() as u64;
        let mut report = Report::default();
        let l0 = tokens_of_bytes(inputs.brief.len() as u64)
            .saturating_add(tokens_of_bytes(inputs.digest.len() as u64));
        let (mut tin, mut tout, mut cost) = (0, 0, 0);
        for s in &inputs.sessions {
            let (i, o, c) = s.usage();
            tin += i;
            tout += o;
            cost += c;
        }
        if n == 0 {
            report.totals.l0_tokens = l0;
            return report;
        }
        let cx = Ctx {
            inputs,
            n,
            brief_lower: inputs.brief.to_lowercase(),
        };
        let mut f = Vec::new();
        report.by_tool = waste_by_tool(&cx, &mut f);
        for t in &mut report.by_tool {
            for (k, _) in &mut t.top_targets {
                *k = crate::clean::display(k);
            }
        }
        bash_output(&cx, &mut f);
        compaction(&cx, &mut f);
        sensor_corrections(&cx, &mut f);
        memory_hygiene(&cx, &mut f);
        guides(&cx, l0, &mut f);
        model_fit(&cx, &mut f);
        let mut f = crate::clean::clean_findings(f);
        f.retain(|x| !already_learned(&inputs.brief, &x.proposal));
        f.sort_by(|a, b| {
            b.saving_tokens
                .cmp(&a.saving_tokens)
                .then_with(|| a.title.cmp(&b.title))
        });
        let saving: u64 = f.iter().map(|x| x.saving_tokens).sum();
        let avg_in = tin / n;
        report.totals = Totals {
            sessions: n,
            tokens_in: tin,
            tokens_out: tout,
            cost,
            estimated_saving_pct: if avg_in == 0 {
                0.0
            } else {
                ((saving as f64 / avg_in as f64) * 1000.0)
                    .round()
                    .min(1000.0)
                    / 10.0
            },
            l0_tokens: l0,
        };
        report.findings = f;
        report
    }
}

/// 1. Tokens per tool, repeated reads, large whole reads, generated
///    folders.
fn waste_by_tool(cx: &Ctx, out: &mut Vec<Finding>) -> Vec<ToolSpend> {
    let mut spend: BTreeMap<String, (u64, u64, BTreeMap<String, u64>)> = BTreeMap::new();
    // path -> (session, reads, tokens, first turn, extra tokens, max tokens)
    let mut repeated: BTreeMap<String, Vec<ReadHit>> = BTreeMap::new();
    let mut size: BTreeMap<String, u64> = BTreeMap::new();
    // path -> (session, turn, tokens) for large whole reads
    let mut large: BTreeMap<String, Vec<(String, u32, u64)>> = BTreeMap::new();
    let mut generated: BTreeMap<String, (u64, BTreeSet<String>)> = BTreeMap::new();

    for s in &cx.inputs.sessions {
        let mut reads: BTreeMap<ReadKey, Vec<(u32, u64)>> = BTreeMap::new();
        for l in &s.lines {
            let Line::Tool {
                turn,
                tool,
                input,
                input_summary,
                bytes,
                spilled,
                ..
            } = l
            else {
                continue;
            };
            let tok = entered(*bytes, *spilled);
            let tgt = target(tool, input, input_summary.as_deref());
            let e = spend.entry(tool.clone()).or_default();
            e.0 += 1;
            e.1 += tok;
            if !tgt.is_empty() {
                *e.2.entry(tgt.clone()).or_default() += tok;
            }
            if matches!(tool.as_str(), "read" | "grep" | "glob") {
                let first = tgt.split('/').next().unwrap_or("");
                if GENERATED_DIRS.contains(&first) {
                    let g = generated.entry(first.to_string()).or_default();
                    g.0 += tok;
                    g.1.insert(s.id.clone());
                }
            }
            if tool != "read" || tgt.is_empty() {
                continue;
            }
            let at = |k: &str| input.get(k).and_then(serde_json::Value::as_u64);
            reads
                .entry((tgt.clone(), at("start"), at("end")))
                .or_default()
                .push((*turn, tok));
            let whole = input.get("start").is_none() && input.get("end").is_none();
            if whole {
                let sz = size.entry(tgt.clone()).or_default();
                *sz = (*sz).max(tok);
                if tok > LARGE_READ_TOKENS {
                    large
                        .entry(tgt.clone())
                        .or_default()
                        .push((s.id.clone(), *turn, tok));
                }
            }
        }
        // Only identical reads (same path and range) repeat; paging
        // through a file with ranges is the habit being proposed.
        for ((path, _, _), rs) in reads {
            if rs.len() < 2 {
                continue;
            }
            let total: u64 = rs.iter().map(|r| r.1).sum();
            let extra = total - rs[0].1;
            let max = rs.iter().map(|r| r.1).max().unwrap_or(0);
            size.entry(path.clone())
                .and_modify(|v| *v = (*v).max(max))
                .or_insert(max);
            repeated.entry(path).or_default().push((
                s.id.clone(),
                rs.len() as u64,
                total,
                rs[0].0,
                extra,
            ));
        }
    }

    for (path, hits) in &repeated {
        let reads: u64 = hits.iter().map(|h| h.1).sum();
        let extra: u64 = hits.iter().map(|h| h.4).sum();
        let sz = size.get(path).copied().unwrap_or(0);
        let text = format!("read {path} with a range, it is {} tokens", fmt_tokens(sz));
        if cx.in_brief(&format!("read {path} with a range"))
            || cx.per_session(extra) < MIN_REPEATED_READ_SAVING
        {
            continue;
        }
        out.push(Finding {
            kind: FindingKind::WasteByTool,
            title: format!(
                "read: {path} read {reads}× in {} session{}",
                hits.len(),
                if hits.len() == 1 { "" } else { "s" }
            ),
            evidence: hits
                .iter()
                .map(|h| {
                    format!(
                        "session {}: {} reads from turn {}, {} tokens",
                        h.0,
                        h.1,
                        h.3,
                        fmt_tokens(h.2)
                    )
                })
                .collect(),
            saving_tokens: cx.per_session(extra),
            proposal: Proposal::BriefRule(text),
        });
    }

    for (path, hits) in &large {
        let rule = format!("outline {path} first, then read only the lines you need");
        if cx.in_brief(&rule) {
            continue;
        }
        let saved: u64 = hits
            .iter()
            .map(|h| h.2.saturating_sub(OUTLINE_READ_TOKENS))
            .sum();
        let sz = hits.iter().map(|h| h.2).max().unwrap_or(0);
        out.push(Finding {
            kind: FindingKind::WasteByTool,
            title: format!(
                "read: {path} read whole {}× ({} tokens)",
                hits.len(),
                fmt_tokens(sz)
            ),
            evidence: hits
                .iter()
                .map(|h| format!("session {} turn {}: {} tokens", h.0, h.1, fmt_tokens(h.2)))
                .collect(),
            saving_tokens: cx.per_session(saved),
            proposal: Proposal::BriefRule(rule),
        });
    }

    for (dir, (tok, sessions)) in &generated {
        let glob = format!("{dir}/**");
        if *tok < GENERATED_MIN_TOKENS || cx.in_brief(&glob) {
            continue;
        }
        out.push(Finding {
            kind: FindingKind::WasteByTool,
            title: format!(
                "tools: generated folder {dir}/ cost {} tokens",
                fmt_tokens(*tok)
            ),
            evidence: vec![format!(
                "{} session{}: {}",
                sessions.len(),
                if sessions.len() == 1 { "" } else { "s" },
                sessions.iter().cloned().collect::<Vec<_>>().join(", ")
            )],
            saving_tokens: cx.per_session(*tok),
            proposal: Proposal::NeverTouch(glob),
        });
    }

    let mut by_tool: Vec<ToolSpend> = spend
        .into_iter()
        .map(|(tool, (calls, tokens, targets))| {
            let mut t: Vec<(String, u64)> = targets.into_iter().collect();
            t.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            t.truncate(3);
            ToolSpend {
                tool,
                calls,
                tokens,
                top_targets: t,
            }
        })
        .collect();
    by_tool.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.tool.cmp(&b.tool)));
    by_tool
}

/// 2. Shell output that spilled or came back large, run more than once.
fn bash_output(cx: &Ctx, out: &mut Vec<Finding>) {
    // cmd -> (runs, spilled, tokens, sessions, first (session, turn))
    let mut cmds: BTreeMap<String, BashRuns> = BTreeMap::new();
    for s in &cx.inputs.sessions {
        for l in &s.lines {
            let Line::Tool {
                turn,
                tool,
                input,
                bytes,
                spilled,
                ..
            } = l
            else {
                continue;
            };
            if tool != "bash" {
                continue;
            }
            let full = tokens_of_bytes(*bytes);
            if !*spilled && full < BIG_BASH_TOKENS {
                continue;
            }
            let cmd = target("bash", input, None);
            if cmd.is_empty() {
                continue;
            }
            let e = cmds.entry(cmd).or_default();
            e.0 += 1;
            e.1 += u64::from(*spilled);
            e.2 += entered(*bytes, *spilled);
            e.3 += full;
            e.4.push(format!(
                "session {} turn {}: {} tokens{}",
                s.id,
                turn,
                fmt_tokens(full),
                if *spilled { ", spilled" } else { "" }
            ));
        }
    }
    let configured = brief_commands(&cx.inputs.brief);
    for (cmd, (runs, spilled, tok, full, evidence)) in cmds {
        // Only commands of known build and test tools are proposed; a
        // script or an interpreter running a file never is.
        if runs < 2 || !crate::clean::allowed_program(&cmd) {
            continue;
        }
        let saved = tok.saturating_sub(runs * SENSOR_SUMMARY_TOKENS);
        let proposal = match command_name(&cmd) {
            Some(name) if plain_command(&cmd) => {
                if configured.contains(name) {
                    continue;
                }
                Proposal::BriefCommand {
                    name: name.to_string(),
                    cmd: cmd.clone(),
                }
            }
            _ => {
                let rule = format!(
                    "run `{cmd}` with quiet flags, its full output is {} tokens",
                    fmt_tokens(full / runs)
                );
                if cx.in_brief(&format!("run `{cmd}` with quiet flags")) {
                    continue;
                }
                Proposal::BriefRule(rule)
            }
        };
        out.push(Finding {
            kind: FindingKind::BashOutput,
            title: format!(
                "bash: {} ran {runs}×, {} tokens each, spilled {spilled}×",
                short(&cmd, 48),
                fmt_tokens(full / runs)
            ),
            evidence,
            saving_tokens: cx.per_session(saved),
            proposal,
        });
    }
}

/// Calls made after the first compaction of a session.
fn calls_after_compaction(s: &Session) -> (Option<u32>, u64) {
    let mut first = None;
    let mut after = 0;
    for l in &s.lines {
        match l {
            Line::Compaction { turn, .. } if first.is_none() => first = Some(*turn),
            Line::Assistant { .. } if first.is_some() => after += 1,
            _ => {}
        }
    }
    (first, after)
}

/// 3. Compaction pressure.
fn compaction(cx: &Ctx, out: &mut Vec<Finding>) {
    let cur = cx.inputs.soft_cap_pct;
    let mut evidence = Vec::new();
    let mut saved_cap = 0u64;
    let mut early = Vec::new();
    let mut early_calls = 0u64;
    let mut hit = 0;
    for s in &cx.inputs.sessions {
        let (first, after) = calls_after_compaction(s);
        let Some(first) = first else {
            continue;
        };
        hit += 1;
        for l in &s.lines {
            if let Line::Compaction {
                turn,
                before,
                after,
                folded,
                ..
            } = l
            {
                evidence.push(format!(
                    "session {} turn {turn}: {} to {} tokens, {folded} entries folded",
                    s.id,
                    fmt_tokens(*before),
                    fmt_tokens(*after)
                ));
            }
        }
        if cur > MIN_SOFT_CAP_PCT {
            let new = cur.saturating_sub(10).max(MIN_SOFT_CAP_PCT);
            let per_call = u64::from(s.window) * u64::from(cur - new) / 100;
            saved_cap += per_call * after;
        }
        if first <= EARLY_TURN {
            early.push(format!("session {} compacted at turn {first}", s.id));
            early_calls += s.calls();
        }
    }
    if hit == 0 {
        return;
    }
    let sessions = format!("{hit} session{}", if hit == 1 { "" } else { "s" });
    if cur > MIN_SOFT_CAP_PCT {
        let new = cur.saturating_sub(10).max(MIN_SOFT_CAP_PCT);
        out.push(Finding {
            kind: FindingKind::Compaction,
            title: format!("compaction in {sessions}, soft cap at {cur}%"),
            evidence: evidence.clone(),
            saving_tokens: cx.per_session(saved_cap),
            proposal: Proposal::Limit {
                key: "model.soft_cap_pct".to_string(),
                value: new.to_string(),
            },
        });
    }
    let map = cx.inputs.map_tokens;
    if !early.is_empty() && map > MIN_MAP_TOKENS {
        let new = (map / 2).max(MIN_MAP_TOKENS);
        out.push(Finding {
            kind: FindingKind::Compaction,
            title: format!(
                "compaction by turn {EARLY_TURN} in {} session{}, repo map {} tokens",
                early.len(),
                if early.len() == 1 { "" } else { "s" },
                fmt_tokens(u64::from(map))
            ),
            evidence: early,
            saving_tokens: cx.per_session(u64::from(map - new) * early_calls),
            proposal: Proposal::Limit {
                key: "options.map-tokens".to_string(),
                value: new.to_string(),
            },
        });
    }
}

/// The brief rule text the issue ledger proposes for a rule.
fn ledger_text(rule: &str, guide: Option<&str>) -> String {
    guide
        .map(|g| g.strip_prefix("guide: ").unwrap_or(g).to_string())
        .unwrap_or_else(|| rule.to_string())
}

/// Sensor rules by name: the promoted guide, when one was logged, and
/// one hit per session that fired the rule (id, fires, first turn,
/// average call input). Shared by [`sensor_corrections`] and the
/// lessons' sensor rule.
pub(crate) fn sensor_rule_hits(
    sessions: &[crate::input::Session],
) -> BTreeMap<String, (Option<String>, Vec<RuleHit>)> {
    let mut rules: BTreeMap<String, (Option<String>, Vec<RuleHit>)> = BTreeMap::new();
    for s in sessions {
        let mut here: BTreeMap<String, (u32, u32, Option<String>)> = BTreeMap::new();
        for l in &s.lines {
            if let Line::Issue {
                turn,
                rule,
                fires,
                guide,
                ..
            } = l
            {
                let e = here.entry(rule.clone()).or_insert((0, *turn, None));
                e.0 = e.0.max(*fires).max(1);
                if guide.is_some() {
                    e.2.clone_from(guide);
                }
            }
        }
        let avg = s.avg_call_input();
        for (rule, (fires, first, guide)) in here {
            let e = rules.entry(rule).or_default();
            if guide.is_some() {
                e.0 = guide;
            }
            e.1.push((s.id.clone(), fires, first, avg));
        }
    }
    rules
}

/// 4. Sensor rules that fired in two or more sessions.
fn sensor_corrections(cx: &Ctx, out: &mut Vec<Finding>) {
    // rule -> (guide, sessions: (id, fires, first turn, avg call input))
    let rules = sensor_rule_hits(&cx.inputs.sessions);
    for (rule, (guide, hits)) in rules {
        if hits.len() < 2 {
            continue;
        }
        let text = ledger_text(&rule, guide.as_deref());
        if cx.in_brief(&text) {
            continue;
        }
        let fires: u32 = hits.iter().map(|h| h.1).sum();
        let saved: u64 = hits.iter().map(|h| u64::from(h.1) * h.3).sum();
        out.push(Finding {
            kind: FindingKind::SensorCorrection,
            title: format!(
                "sensor: {rule} fired {fires}× across {} sessions",
                hits.len()
            ),
            evidence: hits
                .iter()
                .map(|h| {
                    format!(
                        "session {}: {} fire{} from turn {}, a correction round is about {} tokens",
                        h.0,
                        h.1,
                        if h.1 == 1 { "" } else { "s" },
                        h.2,
                        fmt_tokens(h.3)
                    )
                })
                .collect(),
            saving_tokens: cx.per_session(saved),
            proposal: Proposal::BriefRule(text),
        });
    }
}

/// The first five words of a fact, normalised, as its key phrase.
fn key_phrase(text: &str) -> String {
    norm_text(text)
        .split(' ')
        .take(5)
        .collect::<Vec<_>>()
        .join(" ")
}

/// 5. Facts nobody uses; instructions repeated but never kept.
fn memory_hygiene(cx: &Ctx, out: &mut Vec<Finding>) {
    // Each session is tokenised once (and capped); each fact's needles
    // are built once.
    let hay: Vec<(String, String)> = if cx.inputs.facts.is_empty() {
        Vec::new()
    } else {
        cx.inputs
            .sessions
            .iter()
            .map(|s| {
                let raw = s.haystack();
                let normed = norm_text(&raw);
                (raw, normed)
            })
            .collect()
    };
    for fact in &cx.inputs.facts {
        let later: Vec<usize> = cx
            .inputs
            .sessions
            .iter()
            .enumerate()
            .filter(|(_, s)| match (fact.ts, s.started) {
                (Some(ft), Some(st)) => st > ft,
                _ => true,
            })
            .map(|(i, _)| i)
            .collect();
        if later.len() < 2 {
            continue;
        }
        let phrase = key_phrase(&fact.text);
        let id = fact.id.to_lowercase();
        let files: Vec<String> = fact
            .files
            .iter()
            .map(|f| norm_path(f).to_lowercase())
            .filter(|f| !f.is_empty())
            .collect();
        let used = later.iter().any(|&i| {
            let (raw, normed) = &hay[i];
            raw.contains(&id)
                || (!phrase.is_empty() && normed.contains(&phrase))
                || files.iter().any(|f| raw.contains(f.as_str()))
        });
        if used {
            continue;
        }
        let cost = tokens_of_bytes(fact.text.len() as u64 + 16);
        out.push(Finding {
            kind: FindingKind::MemoryHygiene,
            title: format!(
                "memory: fact {} unused in {} later sessions",
                fact.id,
                later.len()
            ),
            evidence: vec![
                format!("\"{}\"", short(&fact.text, 80)),
                format!("{cost} tokens in every digest"),
            ],
            saving_tokens: cost,
            proposal: Proposal::MemoryPrune(fact.id.clone()),
        });
    }

    let known: BTreeSet<String> = cx.inputs.facts.iter().map(|f| norm_text(&f.text)).collect();
    // normalised text -> (first original, sessions)
    let mut said: BTreeMap<String, (String, Vec<(String, u32)>)> = BTreeMap::new();
    for s in &cx.inputs.sessions {
        let mut seen = BTreeSet::new();
        for l in &s.lines {
            let Line::User { turn, text } = l else {
                continue;
            };
            let chars = text.trim().chars().count();
            if !(12..=240).contains(&chars) {
                continue;
            }
            let key = norm_text(text);
            if key.is_empty() || !seen.insert(key.clone()) {
                continue;
            }
            let e = said
                .entry(key)
                .or_insert_with(|| (text.trim().to_string(), Vec::new()));
            e.1.push((s.id.clone(), *turn));
        }
    }
    for (key, (text, hits)) in said {
        if hits.len() < 2 || known.contains(&key) {
            continue;
        }
        let tok = tokens_of_bytes(text.len() as u64);
        out.push(Finding {
            kind: FindingKind::MemoryHygiene,
            title: format!(
                "memory: \"{}\" said in {} sessions",
                short(&text, 40),
                hits.len()
            ),
            evidence: hits
                .iter()
                .map(|h| format!("session {} turn {}", h.0, h.1))
                .collect(),
            saving_tokens: cx.per_session(tok * (hits.len() as u64 - 1)),
            proposal: Proposal::MemoryAdd(text),
        });
    }
}

/// 6. Learned rule lines whose sensor rule stayed quiet since.
fn guides(cx: &Ctx, l0: u64, out: &mut Vec<Finding>) {
    let window = cx
        .inputs
        .sessions
        .iter()
        .map(|s| s.window)
        .filter(|w| *w > 0)
        .min()
        .unwrap_or(0);
    for (date, rule, line) in learned_rule_lines(&cx.inputs.brief) {
        let since: Vec<&Session> = cx
            .inputs
            .sessions
            .iter()
            .filter(|s| match (date, s.started) {
                (Some(d), Some(st)) => st.date_naive() > d,
                _ => true,
            })
            .collect();
        if since.len() < 2 {
            continue;
        }
        let fired = since.iter().any(|s| {
            s.lines
                .iter()
                .any(|l| matches!(l, Line::Issue { rule: r, .. } if *r == rule))
        });
        if fired {
            continue;
        }
        let tok = tokens_of_bytes(line.len() as u64 + 1);
        let mut evidence = vec![format!(
            "no {rule} fire in {} sessions since it was learned",
            since.len()
        )];
        if window > 0 {
            evidence.push(format!(
                "L0 is {} tokens per call, {:.1}% of the {} window",
                fmt_tokens(l0),
                l0 as f64 * 100.0 / f64::from(window),
                fmt_tokens(u64::from(window))
            ));
        }
        out.push(Finding {
            kind: FindingKind::Guides,
            title: format!("guide: {rule} quiet in {} sessions", since.len()),
            evidence,
            saving_tokens: tok,
            proposal: Proposal::Unpin(rule),
        });
    }
}

/// 7. The model's window against the sessions' peak.
fn model_fit(cx: &Ctx, out: &mut Vec<Finding>) {
    let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
    for s in &cx.inputs.sessions {
        if !s.model.is_empty() {
            *counts.entry(s.model.as_str()).or_default() += 1;
        }
    }
    let Some((model, _)) = counts
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
    else {
        return;
    };
    let models = &cx.inputs.models;
    let Some(cur) = models.iter().find(|m| m.id == *model) else {
        return;
    };
    let sessions: Vec<&Session> = cx
        .inputs
        .sessions
        .iter()
        .filter(|s| s.model == *model)
        .collect();
    if sessions.len() < 2 {
        return;
    }
    let window = sessions
        .iter()
        .map(|s| s.window)
        .find(|w| *w > 0)
        .unwrap_or(cur.window);
    let mut pressure = Vec::new();
    let mut folded = 0u64;
    for s in &sessions {
        let mut compactions = 0;
        let mut dropped = 0;
        for l in &s.lines {
            if let Line::Compaction {
                before,
                after,
                dropped: d,
                ..
            } = l
            {
                compactions += 1;
                dropped += d;
                folded += before.saturating_sub(*after);
            }
        }
        if dropped > 0 || compactions >= 2 {
            pressure.push(format!(
                "session {}: {compactions} compactions, {dropped} entries dropped",
                s.id
            ));
        }
    }
    let peak = sessions.iter().map(|s| s.peak_context()).max().unwrap_or(0);
    let peak_line = format!(
        "peak context {} tokens of the {} window ({:.1}%)",
        fmt_tokens(peak),
        fmt_tokens(u64::from(window)),
        if window == 0 {
            0.0
        } else {
            peak as f64 * 100.0 / f64::from(window)
        }
    );
    let same = |m: &&crate::input::ModelChoice| m.provider == cur.provider && m.id != cur.id;
    let pick = if !pressure.is_empty() {
        models
            .iter()
            .filter(same)
            .filter(|m| m.window > window)
            .min_by(|a, b| {
                a.input_per_mtok
                    .total_cmp(&b.input_per_mtok)
                    .then_with(|| a.id.cmp(&b.id))
            })
            .map(|m| (m, true))
    } else if peak > 0 && peak.saturating_mul(4) <= u64::from(window) {
        models
            .iter()
            .filter(same)
            .filter(|m| u64::from(m.window) >= peak.saturating_mul(2))
            .filter(|m| m.input_per_mtok < cur.input_per_mtok)
            .min_by(|a, b| {
                a.input_per_mtok
                    .total_cmp(&b.input_per_mtok)
                    .then_with(|| a.id.cmp(&b.id))
            })
            .map(|m| (m, false))
    } else {
        None
    };
    let Some((m, larger)) = pick else {
        return;
    };
    if cx.inputs.policy_model.as_deref() == Some(m.id.as_str()) {
        return;
    }
    let mut evidence = vec![peak_line];
    evidence.extend(pressure);
    evidence.push(format!(
        "{}: {} window, ${:.2}/Mtok in; {}: {} window, ${:.2}/Mtok in",
        cur.id,
        fmt_tokens(u64::from(window)),
        cur.input_per_mtok,
        m.id,
        fmt_tokens(u64::from(m.window)),
        m.input_per_mtok
    ));
    let title = if larger {
        format!("model: {model} ran out of room, {} is larger", m.id)
    } else {
        format!(
            "model: {model} window far above the peak, {} is cheaper",
            m.id
        )
    };
    out.push(Finding {
        kind: FindingKind::ModelFit,
        title,
        evidence,
        saving_tokens: if larger { cx.per_session(folded) } else { 0 },
        proposal: Proposal::DefaultModel(m.id.clone()),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_commands() {
        assert_eq!(command_name("cargo test --workspace"), Some("test"));
        assert_eq!(command_name("cargo clippy -- -D warnings"), Some("lint"));
        assert_eq!(command_name("cargo fmt --check"), Some("fmt"));
        assert_eq!(command_name("cargo check"), Some("typecheck"));
        assert_eq!(command_name("ls -la"), None);
    }

    #[test]
    fn reads_brief_commands() {
        let c = brief_commands("## Commands\n- test: cargo test\n- lint:\n## Rules\n- x: y\n");
        assert!(c.contains("test"));
        assert!(!c.contains("lint"));
        assert!(!c.contains("x"));
    }
}
