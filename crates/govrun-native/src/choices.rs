//! The rows of each list the pane opens (see [`crate::list`]): providers,
//! models grouped by provider, the command palette, `/mode`, `/resume`,
//! `/compact`, `/memory` and `/audit`.

use govrun_core::Event;
use govrun_provider::{Catalog, ProviderKind};

use crate::list::{ListKind, ListOverlay, ListRow};
use crate::pane::shown;
use crate::setup::{Env, NOT_IN_BUILD};

/// The provider list's first line.
pub const PROVIDER_TITLE: &str = "pick a provider · Enter picks, then choose a model · Esc closes";
/// The model list's first line.
pub const MODEL_TITLE: &str = "pick a model · arrows move, ←/→ provider group, type to filter";
/// What Enter on something this build cannot run says.
pub fn not_in_build_line(label: &str) -> String {
    format!("{label} is {NOT_IN_BUILD} · listed for pricing and the picker")
}

/// A provider family as the lists show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Family {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: ProviderKind,
    pub runnable: bool,
    /// The key variable read by default; empty for a local server.
    pub key_env: &'static str,
}

/// The families of the providers this build runs
/// ([`govrun_provider::providers`]): the setup card's list. Amazon Bedrock is
/// on it always: it takes AWS credentials, not a key variable (empty
/// `key_env`), and in a build without the cargo feature `bedrock` it is
/// listed, not runnable.
fn base_families() -> Vec<Family> {
    let mut out: Vec<Family> = govrun_provider::providers()
        .iter()
        .filter(|p| p.kind != ProviderKind::Bedrock)
        .map(|p| Family {
            key: p.id,
            label: p.name,
            kind: p.kind,
            runnable: true,
            key_env: p.env_key.unwrap_or(""),
        })
        .collect();
    // Last, after Ollama: the lists keep every other provider where it was.
    if let Some(p) = govrun_provider::provider("bedrock") {
        out.push(Family {
            key: p.id,
            label: p.name,
            kind: p.kind,
            runnable: p.kind.runs_in_this_build(),
            key_env: "",
        });
    }
    out
}

/// The families: every provider this build runs
/// ([`govrun_provider::providers`]), the OpenAI-compatible providers the
/// catalog lists (DeepSeek, Mistral, Groq, ... over the OpenAI transport
/// with their own endpoint and key variable) before Ollama, then Google
/// while the catalog lists Google models (priced, not runnable yet).
pub fn families() -> Vec<Family> {
    let catalog = Catalog::bundled();
    let mut out = base_families();
    let local = out
        .iter()
        .position(|f| f.kind == ProviderKind::Ollama)
        .unwrap_or(out.len());
    let compatible: Vec<Family> = govrun_provider::vendors()
        .iter()
        .filter(|v| {
            catalog
                .iter()
                .any(|m| m.provider == v.id && m.compatible_endpoint().is_some())
        })
        .map(|v| Family {
            key: v.id,
            label: v.name,
            kind: ProviderKind::Openai,
            runnable: true,
            key_env: v.key_env.unwrap_or(""),
        })
        .collect();
    out.splice(local..local, compatible);
    if catalog.iter().any(|m| m.api == ProviderKind::Google) {
        out.push(Family {
            key: "google",
            label: "Google",
            kind: ProviderKind::Google,
            runnable: false,
            key_env: "GEMINI_API_KEY",
        });
    }
    out
}

/// The families the setup card lists first, in order.
const FIRST: [&str; 3] = ["anthropic", "openai", "google"];
/// The families it lists last, in order.
const LAST: [&str; 2] = [OPENAI_COMPATIBLE, "ollama"];
const OPENAI_COMPATIBLE: &str = "openai-compatible";
const BEDROCK: &str = "bedrock";
const ANTHROPIC: &str = FIRST[0];
const OPENAI: &str = FIRST[1];

/// The families the setup card offers: every family of [`families`], in
/// the card's order: Anthropic, OpenAI, Google, the catalog's
/// OpenAI-compatible vendors (DeepSeek, Mistral, ...) in catalog order,
/// Amazon Bedrock, then a compatible endpoint with its own base URL, and Ollama last.
pub fn setup_families() -> Vec<Family> {
    let all = families();
    let by_key = |k: &str| all.iter().find(|f| f.key == k).copied();
    let mut out: Vec<Family> = FIRST.iter().filter_map(|k| by_key(k)).collect();
    out.extend(
        all.iter()
            .filter(|f| !FIRST.contains(&f.key) && !LAST.contains(&f.key) && f.key != BEDROCK)
            .copied(),
    );
    // Bedrock after the key-based vendors: it signs with AWS credentials.
    out.extend(by_key(BEDROCK));
    out.extend(LAST.iter().filter_map(|k| by_key(k)));
    out
}

/// The catalog vendor a family stands for when it is one of the
/// OpenAI-compatible providers with their own endpoint and key variable
/// (DeepSeek, Mistral, ...): `None` for Anthropic, OpenAI, a compatible
/// endpoint, Ollama and Google.
pub fn compatible_vendor(f: &Family) -> Option<&'static str> {
    (f.kind == ProviderKind::Openai && !matches!(f.key, OPENAI | OPENAI_COMPATIBLE))
        .then_some(f.key)
}

/// A family's line under the card's provider chips: its key note, model
/// count and whether this build runs it
/// (`DEEPSEEK_API_KEY not found · 4 models · this build`).
pub fn family_note(f: &Family, env: &Env, key_env: Option<&str>) -> String {
    let n = family_models(f).len();
    format!(
        "{} · {n} {} · {}",
        key_note(f, env, key_env),
        if n == 1 { "model" } else { "models" },
        build_word(f.runnable)
    )
}

fn build_word(runnable: bool) -> &'static str {
    if runnable { "this build" } else { NOT_IN_BUILD }
}

/// A family's key note: `ANTHROPIC_API_KEY found`, `local server not
/// found`. `key_env` overrides the default variable (the user's choice).
pub fn key_note(f: &Family, env: &Env, key_env: Option<&str>) -> String {
    // Bedrock reads no key variable: the note says where the region comes from.
    if f.kind == ProviderKind::Bedrock {
        return env.aws_region_note();
    }
    if f.key_env.is_empty() {
        return if env.ollama {
            "local server found".to_string()
        } else {
            "local server not found".to_string()
        };
    }
    let var = key_env
        .filter(|_| f.runnable && takes_choice_key(f.key))
        .unwrap_or(f.key_env);
    let found = (env.var)(var).is_some_and(|v| !v.trim().is_empty());
    format!("{var} {}", if found { "found" } else { "not found" })
}

/// Whether a provider reads the workspace choice's `key_env` instead of
/// its default variable: Anthropic and OpenAI (and a compatible endpoint
/// set with `OPENAI_BASE_URL`) do; a catalog provider with its own
/// endpoint reads only its own variable.
fn takes_choice_key(family: &str) -> bool {
    matches!(family, ANTHROPIC | OPENAI | OPENAI_COMPATIBLE)
}

/// The models of one family.
pub fn family_models(f: &Family) -> Vec<govrun_provider::ModelInfo> {
    family_models_in(&Catalog::bundled(), f)
}

/// [`family_models`] from `catalog`: the entries the provider sells (a
/// compatible endpoint set with `OPENAI_BASE_URL` shares OpenAI's).
fn family_models_in(catalog: &Catalog, f: &Family) -> Vec<govrun_provider::ModelInfo> {
    let key = if f.key == "openai-compatible" {
        "openai"
    } else {
        f.key
    };
    catalog
        .iter()
        .filter(|m| m.provider == key)
        .cloned()
        .collect()
}

/// `/provider`: one row per family with its key note, model count and
/// whether this build runs it. The arrows reach every row.
pub fn provider_list(env: &Env, key_env: Option<&str>, current: Option<&str>) -> ListOverlay {
    let rows = families()
        .iter()
        .map(|f| {
            let n = family_models(f).len();
            ListRow {
                key: f.key.to_string(),
                label: list_label(f),
                note: format!(
                    "{} · {n} {} · {}",
                    key_note(f, env, key_env),
                    if n == 1 { "model" } else { "models" },
                    build_word(f.runnable)
                ),
                enabled: f.runnable,
                why: if f.kind == ProviderKind::Bedrock && !f.runnable {
                    crate::setup::BEDROCK_NOT_BUILT.to_string()
                } else {
                    String::new()
                },
                marked: current == Some(f.key),
                ..ListRow::default()
            }
        })
        .collect();
    ListOverlay::new(ListKind::Provider, PROVIDER_TITLE, rows).over_every_row()
}

/// The mark on a model whose key variable is not set.
pub fn key_unset_mark(var: &str) -> String {
    format!("key: {var} not set")
}

/// What Enter on a model whose key is not set says.
pub fn key_unset_line(id: &str, var: &str) -> String {
    format!(
        "{} · export {var}, then pick {id} again",
        key_unset_mark(var)
    )
}

/// One model row: the provider's name for it, then the price with its
/// unit (`$3.00 in / $15.00 out per 1M tokens`, first so a narrow screen
/// never cuts the unit off), the window and the id; a model whose key
/// variable is not set is marked and cannot be picked.
fn model_row(
    m: &govrun_provider::ModelInfo,
    f: &Family,
    current: &str,
    block: Option<(String, String)>,
) -> ListRow {
    // `img`: the model takes images (the catalog's `vision`).
    let mut note = format!(
        "{} · ctx {}{} · {}",
        m.price_text(),
        crate::window_text(m.context_window),
        if m.vision { " · img" } else { "" },
        m.id
    );
    // A Bedrock family whose tool-call smoke has not passed yet: listed
    // and pickable, and said.
    if m.tool_use_untested() {
        note.push_str(&format!(" · {}", govrun_provider::TOOL_USE_UNTESTED));
    }
    if let Some((mark, _)) = block.as_ref().filter(|(m, _)| !m.is_empty()) {
        note.push_str(&format!(" · {mark}"));
    }
    // A mark means the key or the AWS credentials are missing, nothing
    // else: the pick is still made and the "key needed" card opens.
    let key_needed = f.runnable && block.as_ref().is_some_and(|(m, _)| !m.is_empty());
    ListRow {
        key: m.id.clone(),
        label: m.display_name().to_string(),
        note,
        enabled: f.runnable && block.is_none(),
        why: block.map(|(_, why)| why).unwrap_or_default(),
        group: group_label(f),
        marked: m.id == current,
        key_needed,
        ..ListRow::default()
    }
}

/// A family's name in the lists: Bedrock says what it signs with.
fn list_label(f: &Family) -> String {
    if f.kind == ProviderKind::Bedrock {
        "Bedrock · AWS credentials".to_string()
    } else {
        f.label.to_string()
    }
}

fn group_label(f: &Family) -> String {
    format!("{} · {}", list_label(f), build_word(f.runnable))
}

/// `/model`: models grouped under one header per provider, this build's
/// first; `only` keeps one provider (after `/provider`). The current model
/// is selected. Prices come from the catalog with the user config's
/// overrides; keys are read from the process environment.
pub fn model_list(current: &str, only: Option<&str>, save: bool, filter: &str) -> ListOverlay {
    // A key pasted for this session counts as set.
    let env = |k: &str| govrun_core::session_keys::env_var(k);
    model_list_with(
        &Catalog::for_user(),
        &env,
        None,
        current,
        only,
        save,
        filter,
    )
}

/// The `/model` list's last family: the decision models, which answer
/// typed questions beside the LLM and never write text.
pub const DECISION_FAMILY: &str = "Decision models · answers, not text";
/// The family's note.
pub const DECISION_FAMILY_NOTE: &str = "works beside your LLM";
/// A decision row's key in the model list: `decision:<id>`, so a pick
/// says which table it means (`gpt-6-luna` is an LLM row and a decision
/// row; a bare id is always the LLM).
pub const DECISION_KEY: &str = "decision:";

/// The decision model a list key names (`decision:jev-latest`), or
/// `None` for an LLM row.
pub fn decision_of_key(key: &str) -> Option<&str> {
    key.strip_prefix(DECISION_KEY)
}

/// The decision family's rows: one per `[[decision]]` catalog row with
/// its price per 1M input tokens and its key state; `current` (the
/// decision slot) is marked. `key_var` gives the variable a row reads.
pub fn decision_rows(
    catalog: &Catalog,
    env: &dyn Fn(&str) -> Option<String>,
    key_var: &dyn Fn(&govrun_provider::DecisionInfo) -> String,
    current: Option<&str>,
) -> Vec<ListRow> {
    let group = format!("{DECISION_FAMILY} · {DECISION_FAMILY_NOTE}");
    let mut h = ListRow::header(&group);
    h.group = group.clone();
    let mut rows = vec![h];
    for d in catalog.decisions() {
        let var = key_var(d);
        let missing = !env(&var).is_some_and(|v| !v.trim().is_empty());
        // The label is the id: the note is the price and the key state.
        let mut note = d.price_text();
        if missing {
            note.push_str(&format!(" · {}", key_unset_mark(&var)));
        }
        rows.push(ListRow {
            key: format!("{DECISION_KEY}{}", d.id),
            label: d.id.clone(),
            note,
            enabled: !missing,
            why: if missing {
                key_unset_line(&d.id, &var)
            } else {
                String::new()
            },
            group: group.clone(),
            marked: current == Some(d.id.as_str()),
            key_needed: missing,
            ..ListRow::default()
        });
    }
    rows
}

/// [`model_list`] from `catalog`, reading key variables through `env`;
/// `key_env` is the workspace choice's variable, which Anthropic and
/// OpenAI read instead of their default one. Local models show
/// `local · $0`. The list carries [`govrun_tui::brand::PRICE_FOOTER`].
pub fn model_list_with(
    catalog: &Catalog,
    env: &dyn Fn(&str) -> Option<String>,
    key_env: Option<&str>,
    current: &str,
    only: Option<&str>,
    save: bool,
    filter: &str,
) -> ListOverlay {
    model_list_full(
        catalog,
        env,
        key_env,
        current,
        only,
        save,
        filter,
        None,
        &|d: &govrun_provider::DecisionInfo| d.key_env.clone(),
    )
}

/// [`model_list_with`] with the decision family last (after Bedrock):
/// `decision` is the decision slot (marked), `decision_var` the variable
/// each decision row reads its key from. A provider list (`only`) has no
/// decision family.
#[allow(clippy::too_many_arguments)]
pub fn model_list_full(
    catalog: &Catalog,
    env: &dyn Fn(&str) -> Option<String>,
    key_env: Option<&str>,
    current: &str,
    only: Option<&str>,
    save: bool,
    filter: &str,
    decision: Option<&str>,
    decision_var: &dyn Fn(&govrun_provider::DecisionInfo) -> String,
) -> ListOverlay {
    // Only what this build runs (`govrun models` lists the rest), and
    // Bedrock, whose rows show disabled with the reason.
    let fams: Vec<Family> = families()
        .into_iter()
        .filter(|f| f.runnable || f.kind == ProviderKind::Bedrock)
        .collect();
    let aws = crate::setup::Env {
        var: env,
        ollama: false,
    };
    let mut rows = Vec::new();
    for f in fams.iter().filter(|f| match only {
        Some(k) => k == f.key,
        // A compatible endpoint shares OpenAI's models.
        None => f.key != "openai-compatible",
    }) {
        let models = family_models_in(catalog, f);
        if models.is_empty() {
            continue;
        }
        let chosen = key_env
            .filter(|_| takes_choice_key(f.key))
            .is_some_and(|v| env(v).is_some_and(|x| !x.trim().is_empty()));
        let missing = |m: &govrun_provider::ModelInfo| {
            if chosen {
                None
            } else {
                m.missing_key(env).map(str::to_string)
            }
        };
        // Why a model cannot be picked: its mark (note column) and the
        // line Enter shows.
        let block = |m: &govrun_provider::ModelInfo| -> Option<(String, String)> {
            if f.kind == ProviderKind::Bedrock {
                if !f.runnable {
                    Some((String::new(), crate::setup::BEDROCK_NOT_BUILT.to_string()))
                } else if !aws.aws_signal() {
                    Some((
                        "aws: no credentials found".to_string(),
                        crate::setup::AWS_NO_CREDENTIALS.to_string(),
                    ))
                } else {
                    None
                }
            } else {
                missing(m).map(|v| (key_unset_mark(&v), key_unset_line(&m.id, &v)))
            }
        };
        let mut head = group_label(f);
        if let Some((mark, _)) = models
            .first()
            .and_then(&block)
            .filter(|(m, _)| !m.is_empty())
        {
            head.push_str(&format!(" · {mark}"));
        }
        let mut h = ListRow::header(&head);
        h.group = group_label(f);
        rows.push(h);
        rows.extend(models.iter().map(|m| model_row(m, f, current, block(m))));
    }
    if only.is_none() && catalog.decisions().next().is_some() {
        rows.extend(decision_rows(catalog, env, decision_var, decision));
    }
    ListOverlay::new(ListKind::Model { save }, MODEL_TITLE, rows)
        .filtering()
        .select(current)
        .with_filter(filter)
        .with_footer(&govrun_tui::brand::PRICE_FOOTER)
}

/// The palette's rows: every slash command with its help line.
pub fn palette(filter: &str) -> ListOverlay {
    let mut rows: Vec<ListRow> = Vec::new();
    for (group, names) in crate::slash::PALETTE_GROUPS {
        rows.push(ListRow::header(group));
        for name in *names {
            let help = crate::slash::COMMANDS
                .iter()
                .find(|(c, _)| c == name)
                .map_or("", |(_, h)| *h);
            let mut r = ListRow::item(name, name, help);
            r.group = group.to_string();
            rows.push(r);
        }
    }
    ListOverlay::new(
        ListKind::Palette,
        "commands · type to filter, Enter runs · Esc closes",
        rows,
    )
    .filtering()
    .by_fuzzy()
    .with_filter(filter)
}

/// `/mode`: the two approval modes, the current one marked.
pub fn mode_list(enforced: bool) -> ListOverlay {
    let mut o = ListRow::item("observe", "observe", "record only");
    let mut e = ListRow::item("enforce", "enforce", "ask before risky calls");
    o.marked = !enforced;
    e.marked = enforced;
    ListOverlay::new(
        ListKind::Mode,
        "approval mode · Enter switches · Esc closes",
        vec![o, e],
    )
}

/// `/effort`: `default (provider's own)` and the four levels, the
/// current one marked. A level the model cannot map is muted with
/// ` · n/a` but still picked (nothing is sent for it). `maps` is in
/// [`govrun_provider::Effort::ALL`] order.
pub fn effort_list(current: Option<govrun_provider::Effort>, maps: [bool; 4]) -> ListOverlay {
    let mut d = ListRow::item("off", "default (provider's own)", "send nothing");
    d.marked = current.is_none();
    let mut rows = vec![d];
    for (level, mapped) in govrun_provider::Effort::ALL.into_iter().zip(maps) {
        let mut r = ListRow::item(level.as_str(), level.as_str(), "");
        if !mapped {
            r.note = " · n/a".to_string();
            r.enabled = false;
        }
        r.marked = current == Some(level);
        rows.push(r);
    }
    // A typed letter jumps (`h` → high), as `/model` filters.
    ListOverlay::new(
        ListKind::Effort,
        "effort · this session only · type to jump · Enter sets · Esc closes",
        rows,
    )
    .over_every_row()
    .filtering()
    .by_prefix()
}

/// `/resume`: the workspace's sessions, newest first.
pub fn resume_list(sessions: &[crate::session::SessionInfo], current: &str) -> ListOverlay {
    let rows = sessions
        .iter()
        .map(|s| {
            let when = chrono::DateTime::from_timestamp(s.modified as i64, 0)
                .map(|t| {
                    t.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_default();
            // Redacted before the cut, so a key split at 48 still goes.
            let first: String = if s.first.trim().is_empty() {
                "no task yet".to_string()
            } else {
                shown(&s.first).chars().take(48).collect()
            };
            let turns = if s.turns == 1 { "turn" } else { "turns" };
            let mut r = ListRow::item(
                &s.id,
                &shown(&format!(
                    "{} · {when} · {first}",
                    crate::session::short_id(&s.id)
                )),
                &shown(&format!("{} {turns}", s.turns)),
            );
            r.marked = s.id == current;
            r
        })
        .collect();
    ListOverlay::new(
        ListKind::Resume,
        "resume a session · Enter resumes it here · Esc closes",
        rows,
    )
    .filtering()
}

/// `/compact`: apply now, dry run, keep a topic, the auto point.
pub fn compact_list(soft_cap: u8) -> ListOverlay {
    ListOverlay::new(
        ListKind::Compact,
        "compact · Enter picks · Esc closes",
        vec![
            ListRow::item("apply", "apply now", "fold older turns into the summary"),
            ListRow::item("dry", "dry run", "show what compaction would change"),
            ListRow::item("keep", "keep <topic>", "fold, keeping one topic in full"),
            ListRow::item(
                "auto",
                "auto",
                &format!(
                    "where automatic compaction starts (now {soft_cap}%) · /compact auto off|on|<N>%"
                ),
            ),
        ],
    )
}

/// `/compact` → `auto`: the choices, the current one marked.
pub fn compact_pct_list(soft_cap: u8) -> ListOverlay {
    let rows = [40u8, 50, 60, 70, 80]
        .iter()
        .map(|p| {
            let mut r = ListRow::item(&p.to_string(), &format!("{p}%"), "of the window");
            r.marked = *p == soft_cap;
            r
        })
        .collect();
    ListOverlay::new(
        ListKind::CompactPct,
        "auto compaction starts at · Enter sets · Esc closes",
        rows,
    )
}

/// `/memory`: one row per fact; Enter prints it, `x` forgets it.
pub fn memory_list(facts: &[(String, String)]) -> ListOverlay {
    let rows = facts
        .iter()
        .map(|(id, text)| ListRow::item(id, &shown(text), ""))
        .collect();
    ListOverlay::new(
        ListKind::Memory,
        "memory · Enter shows a fact · x forgets it · Esc closes",
        rows,
    )
}

/// `/audit`: the last `n` events, newest last; Enter expands one.
pub fn audit_list(events: &[Event], n: usize) -> ListOverlay {
    let from = events.len().saturating_sub(n);
    let rows = events[from..]
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let v = serde_json::to_value(&e.kind).unwrap_or_default();
            let field = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
            let kind = field("type").unwrap_or_else(|| "event".into());
            let target = field("tool")
                .or_else(|| field("model"))
                .or_else(|| field("rule"))
                .unwrap_or_default();
            let verdict = field("verdict").unwrap_or_default();
            ListRow::item(
                &(from + i).to_string(),
                &shown(&format!(
                    "{} {kind}{}",
                    e.at.format("%H:%M:%S"),
                    if target.is_empty() {
                        String::new()
                    } else {
                        format!(" · {target}")
                    }
                )),
                &shown(&verdict),
            )
        })
        .collect();
    let mut l = ListOverlay::new(
        ListKind::Audit,
        "audit · the last events · Enter expands one · Esc closes",
        rows,
    );
    l.at = l.rows.len().saturating_sub(1);
    l
}

/// `/agents`: the team's members; Enter shows the answer, `x x` stops.
pub fn agents_list(members: &[govrun_team::Member]) -> ListOverlay {
    let rows = members
        .iter()
        .map(|m| {
            ListRow::item(
                &m.id.to_string(),
                &shown(&format!(
                    "{} {} · {} · {}",
                    crate::pane::member_glyph(m.status),
                    m.name,
                    m.status.word(),
                    m.model
                )),
                &shown(&format!(
                    "{}*{}",
                    govrun_core::money::usd_text(m.cost_micro_usd),
                    m.parent
                        .map(|p| format!(" · from {}", crate::session::short_id(&p.to_string())))
                        .unwrap_or_default()
                )),
            )
        })
        .collect();
    // The star on each cost: the estimate note, the list's last line.
    ListOverlay::new(
        ListKind::Agents,
        "agents · Enter shows the answer · x twice stops · Esc closes",
        rows,
    )
    .with_footer(&[govrun_tui::brand::COST_ESTIMATE_NOTE])
}

/// `/precedent`: the recalled past tasks.
pub fn precedent_list(rows: &[crate::pane::PrecedentRow]) -> ListOverlay {
    let rows = rows
        .iter()
        .enumerate()
        .map(|(i, p)| {
            ListRow::item(
                &i.to_string(),
                &shown(&p.task),
                &shown(&format!(
                    "{} · {} · {}",
                    p.date,
                    p.outcome,
                    govrun_core::tokens_k(p.tokens)
                )),
            )
        })
        .collect();
    ListOverlay::new(
        ListKind::Precedent,
        "similar past tasks · Enter shows what they read and what was blocked",
        rows,
    )
}

/// The row key of a keyed note in `/notes`: the note's own key, so `x x`
/// clears exactly that note even when the notes change under the list.
pub const NOTE_KEY: &str = "key:";

/// `/notes`: the session's working notes. A keyed note's row carries
/// [`NOTE_KEY`] and its key; an unkeyed one its position (it has no key to
/// clear by).
pub fn notes_list(notes: &[(String, String)]) -> ListOverlay {
    let rows = notes
        .iter()
        .enumerate()
        .map(|(i, (k, t))| {
            let (key, row_key) = if k.is_empty() {
                (format!("note {}", i + 1), format!("#{i}"))
            } else {
                (k.clone(), format!("{NOTE_KEY}{k}"))
            };
            ListRow::item(&row_key, &shown(&key), &shown(t))
        })
        .collect();
    ListOverlay::new(
        ListKind::Notes,
        "notes · Enter shows a note · x twice clears it · Esc closes",
        rows,
    )
}

/// `/learn`: proposals (kind, text, saving); Enter selects, `a` applies.
pub fn learn_list(rows: &[crate::pane::LearnRow]) -> ListOverlay {
    let rows = rows
        .iter()
        .map(|r| {
            ListRow::item(
                &r.number.to_string(),
                &shown(&format!("{} · {}", r.kind, r.text)),
                &format!("≈ {} saved", govrun_core::tokens_k(r.saving_tokens)),
            )
        })
        .collect();
    ListOverlay::new(
        ListKind::Learn,
        "learn · Enter selects · a applies the selected · Esc closes",
        rows,
    )
}

/// A plan name `/run` lists: non-empty, only `[A-Za-z0-9_.-]`. Any other
/// file name (a bidi override, a control, a space) is never shown.
pub fn plan_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// `/run`: the workspace's plans (`.govrun/plans/*.toml`); a name outside
/// [`plan_name_ok`] is dropped.
pub fn plans_list(names: &[String]) -> ListOverlay {
    let rows = names
        .iter()
        .filter(|n| plan_name_ok(n))
        .map(|n| ListRow::item(n, n, &format!(".govrun/plans/{n}.toml")))
        .collect();
    ListOverlay::new(
        ListKind::Plans,
        "plans · Enter asks for the goal · Esc closes",
        rows,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent};

    fn env_with(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k: &str| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn provider_rows_carry_key_notes_counts_and_the_build() {
        let found = env_with(&[("ANTHROPIC_API_KEY", "k")]);
        let l = provider_list(
            &Env {
                var: &found,
                ollama: true,
            },
            None,
            Some("anthropic"),
        );
        let row = |k: &str| l.rows.iter().find(|r| r.key == k).unwrap().clone();
        let a = row("anthropic");
        let n = family_models(&families()[0]).len();
        assert_eq!(
            a.note,
            format!("ANTHROPIC_API_KEY found · {n} models · this build")
        );
        assert!(a.enabled && a.marked);
        assert!(
            row("openai").note.ends_with(" · this build"),
            "{}",
            row("openai").note
        );
        assert!(row("openai-compatible").enabled);
        assert!(row("ollama").note.starts_with("local server found"));
        assert!(
            !row("google").enabled,
            "google listed when the catalog has it"
        );
        let none = env_with(&[]);
        let l = provider_list(
            &Env {
                var: &none,
                ollama: false,
            },
            Some("WORK_API_KEY"),
            None,
        );
        let a = l.rows.iter().find(|r| r.key == "anthropic").unwrap();
        assert!(a.note.starts_with("WORK_API_KEY not found"), "{}", a.note);
        let o = l.rows.iter().find(|r| r.key == "ollama").unwrap();
        assert!(o.note.starts_with("local server not found"));
        // The arrows reach every row, the disabled ones too.
        let mut l = l;
        l.on_key(KeyEvent::from(KeyCode::Down));
        assert_eq!(l.selected().unwrap().key, "openai");
    }

    /// The Bedrock provider row and its model rows for these variables.
    fn bedrock_state(vars: &'static [(&'static str, &'static str)]) -> (ListRow, Vec<ListRow>) {
        let f = env_with(vars);
        let l = provider_list(
            &Env {
                var: &f,
                ollama: false,
            },
            None,
            None,
        );
        let prov = l.rows.iter().find(|r| r.key == "bedrock").unwrap().clone();
        let m = model_list_with(&Catalog::bundled(), &f, None, "", None, false, "");
        let rows = m
            .rows
            .iter()
            .filter(|r| r.group.starts_with("Bedrock · AWS credentials"))
            .cloned()
            .collect();
        (prov, rows)
    }

    #[test]
    fn bedrock_without_the_feature_shows_disabled_with_the_build_reason() {
        if cfg!(feature = "bedrock") {
            return;
        }
        let (prov, rows) = bedrock_state(&[("AWS_PROFILE", "work")]);
        assert!(!prov.enabled);
        assert_eq!(prov.why, crate::setup::BEDROCK_NOT_BUILT);
        assert!(
            prov.label.starts_with("Bedrock · AWS credentials"),
            "{}",
            prov.label
        );
        assert!(prov.note.ends_with(NOT_IN_BUILD), "{}", prov.note);
        let models: Vec<_> = rows.iter().filter(|r| !r.header).collect();
        assert!(!models.is_empty());
        for r in models {
            assert!(!r.enabled);
            assert_eq!(r.why, crate::setup::BEDROCK_NOT_BUILT);
        }
    }

    #[test]
    fn bedrock_with_the_feature_and_no_signal_is_disabled_with_the_aws_reason() {
        if !cfg!(feature = "bedrock") {
            return;
        }
        let (prov, rows) = bedrock_state(&[]);
        assert!(prov.enabled, "the family is runnable; the models wait");
        assert!(prov.note.starts_with("no AWS credentials"), "{}", prov.note);
        let models: Vec<_> = rows.iter().filter(|r| !r.header).collect();
        assert!(!models.is_empty());
        for r in models {
            assert!(!r.enabled);
            assert_eq!(r.why, crate::setup::AWS_NO_CREDENTIALS);
        }
    }

    #[test]
    fn bedrock_lists_claude_gpt_and_nova_and_marks_the_untested_families() {
        let (_, rows) = bedrock_state(&[("AWS_PROFILE", "work")]);
        let row = |id: &str| rows.iter().find(|r| r.key == id).cloned();
        for id in [
            "us.anthropic.claude-opus-5-5",
            "global.openai.gpt-6-luna",
            "openai.gpt-oss-120b-1:0",
            "us.amazon.nova-pro-v1:0",
            "global.amazon.nova-2-lite-v1:0",
        ] {
            assert!(row(id).is_some(), "{id} listed");
        }
        let untested = format!(" · {}", govrun_provider::TOOL_USE_UNTESTED);
        assert!(
            row("us.amazon.nova-pro-v1:0")
                .unwrap()
                .note
                .contains(&untested)
        );
        assert!(
            row("global.openai.gpt-6-luna")
                .unwrap()
                .note
                .contains(&untested)
        );
        assert!(
            !row("us.anthropic.claude-haiku-5-5")
                .unwrap()
                .note
                .contains(&untested)
        );
        if cfg!(feature = "bedrock") {
            // Pickable: the note is all it is.
            assert!(row("us.amazon.nova-pro-v1:0").unwrap().enabled);
        }
    }

    #[test]
    fn bedrock_with_the_feature_and_aws_profile_is_pickable_and_names_the_region() {
        if !cfg!(feature = "bedrock") {
            return;
        }
        let (prov, rows) = bedrock_state(&[("AWS_PROFILE", "work")]);
        assert!(prov.enabled);
        assert!(
            prov.note.starts_with("region from the profile"),
            "{}",
            prov.note
        );
        let models: Vec<_> = rows.iter().filter(|r| !r.header).collect();
        assert!(!models.is_empty() && models.iter().all(|r| r.enabled && r.why.is_empty()));
        let (prov, _) = bedrock_state(&[("AWS_PROFILE", "work"), ("AWS_REGION", "us-east-1")]);
        assert!(
            prov.note.starts_with("region us-east-1 from AWS_REGION"),
            "{}",
            prov.note
        );
    }

    fn keys() -> impl Fn(&str) -> Option<String> {
        env_with(&[("ANTHROPIC_API_KEY", "k"), ("OPENAI_API_KEY", "k")])
    }

    fn list(current: &str, only: Option<&str>, save: bool, filter: &str) -> ListOverlay {
        model_list_with(
            &Catalog::bundled(),
            &keys(),
            None,
            current,
            only,
            save,
            filter,
        )
    }

    #[test]
    fn models_are_grouped_this_build_first_and_filter_by_prefix() {
        let l = list("claude-sonnet-5", None, false, "");
        assert!(l.rows[0].header && l.rows[0].label == "Anthropic · this build");
        assert_eq!(l.selected().unwrap().key, "claude-sonnet-5");
        // Models this build cannot run are left out (`govrun models`
        // still lists them), except Bedrock's, which show disabled.
        assert!(
            !l.rows
                .iter()
                .any(|r| r.label.contains(NOT_IN_BUILD) && !r.label.starts_with("Bedrock"))
        );
        assert!(!l.rows.iter().any(|r| r.key.starts_with("gemini-")));
        let f = list("claude-sonnet-5", None, false, "haiku");
        let (shown, all) = f.count();
        assert!(shown >= 1 && shown < all);
        assert!(f.selected().unwrap().key.contains("haiku"));
        let only = list("", Some("anthropic"), true, "");
        let n = family_models(&families()[0]).len();
        assert_eq!(only.count(), (n, n));
        assert_eq!(only.kind, ListKind::Model { save: true });
        // One group per provider, each once, OpenAI's own models once.
        let heads: Vec<&str> = l
            .rows
            .iter()
            .filter(|r| r.header)
            .map(|r| r.group.as_str())
            .collect();
        for want in ["Anthropic", "OpenAI", "DeepSeek", "Mistral", "Groq", "Qwen"] {
            assert_eq!(
                heads
                    .iter()
                    .filter(|h| h.starts_with(&format!("{want} ·")))
                    .count(),
                1,
                "{want}: {heads:?}"
            );
        }
        assert!(!heads.iter().any(|h| h.starts_with("OpenAI-compatible")));
    }

    #[test]
    fn every_model_row_carries_the_unit_and_the_footer_is_fixed() {
        let l = list("claude-sonnet-5", None, false, "");
        // The LLM rows (the decision family prices input only).
        let models: Vec<&ListRow> = l
            .rows
            .iter()
            .filter(|r| !r.header && !r.group.starts_with(DECISION_FAMILY))
            .collect();
        assert!(models.len() > 50, "{}", models.len());
        for r in &models {
            assert!(
                r.note.contains(" in / $") && r.note.contains(" out per 1M tokens"),
                "{r:?}"
            );
            // Never a bare `$10 / $50`.
            assert!(
                !r.note.contains(" / $") || r.note.contains(" in / $"),
                "{r:?}"
            );
        }
        let s = l.rows.iter().find(|r| r.key == "claude-sonnet-5").unwrap();
        assert_eq!(s.label, "Claude Sonnet 5");
        assert!(
            s.note.starts_with(
                "$2.00 in / $10.00 out per 1M tokens · ctx 1M · img · claude-sonnet-5"
            ),
            "{}",
            s.note
        );
        assert_eq!(
            l.footer,
            govrun_tui::brand::PRICE_FOOTER.map(str::to_string)
        );
        assert!(l.footer[0].contains("not GovRun's") && l.footer[0].contains("subject to change"));
        assert_eq!(
            l.footer[1],
            "Wrong? /model cost update <id> <in> <out> [<cache read> <cache write>]"
        );
        // The footer stays whatever the filter.
        assert_eq!(list("", None, false, "zzz").footer.len(), 2);
    }

    #[test]
    fn a_model_whose_key_is_unset_is_marked_and_cannot_be_picked() {
        let l = list("", None, false, "");
        let ds = l.rows.iter().find(|r| r.key == "deepseek-v4-pro").unwrap();
        assert!(!ds.enabled);
        assert!(
            ds.note.ends_with(" · key: DEEPSEEK_API_KEY not set"),
            "{}",
            ds.note
        );
        assert!(
            ds.why.starts_with("key: DEEPSEEK_API_KEY not set"),
            "{}",
            ds.why
        );
        let head = l
            .rows
            .iter()
            .find(|r| r.header && r.group.starts_with("DeepSeek"))
            .unwrap();
        assert_eq!(
            head.label,
            "DeepSeek · this build · key: DEEPSEEK_API_KEY not set"
        );
        // Anthropic's key is set: its rows are pickable and unmarked.
        let a = l.rows.iter().find(|r| r.key == "claude-sonnet-5").unwrap();
        assert!(a.enabled && !a.note.contains("not set"));
        // Enter on the DeepSeek row is refused.
        let mut l = list("", None, false, "deepseek-v4-pro");
        l.at = l
            .rows
            .iter()
            .position(|r| r.key == "deepseek-v4-pro")
            .unwrap();
        assert!(matches!(
            l.on_key(KeyEvent::from(KeyCode::Enter)),
            crate::list::ListOutcome::Denied(_)
        ));
        // The workspace choice's key variable stands in for Anthropic's.
        let work = env_with(&[("WORK_KEY", "k")]);
        let c = Catalog::bundled();
        let l = model_list_with(&c, &work, Some("WORK_KEY"), "", None, false, "");
        let a = l.rows.iter().find(|r| r.key == "claude-sonnet-5").unwrap();
        assert!(a.enabled, "{a:?}");
        let l = model_list_with(&c, &work, None, "", None, false, "");
        let a = l.rows.iter().find(|r| r.key == "claude-sonnet-5").unwrap();
        assert!(!a.enabled && a.note.contains("key: ANTHROPIC_API_KEY not set"));
    }

    #[test]
    fn local_models_show_local_and_zero() {
        let local = govrun_provider::ollama::local_model(
            &govrun_provider::OllamaConfig::default(),
            "qwen2.5-coder:7b",
            &govrun_provider::ShowInfo {
                context_length: Some(32_768),
                ..Default::default()
            },
        )
        .expect("a window");
        let c = Catalog::bundled().with_installed([local]);
        let l = model_list_with(&c, &keys(), None, "", Some("ollama"), false, "");
        let r = l.rows.iter().find(|r| r.key == "qwen2.5-coder:7b").unwrap();
        assert!(r.note.starts_with("local · $0 · ctx"), "{}", r.note);
        assert!(r.enabled);
    }

    #[test]
    fn a_price_override_shows_in_the_list() {
        let models = govrun_core::Config::from_toml_str(
            "[models.\"claude-sonnet-5\"]\ninput_per_mtok = 3.0\noutput_per_mtok = 15.0\nsource_url = \"config\"\nsource_date = \"2026-10-07\"\n",
        )
        .unwrap()
        .models;
        let c = Catalog::bundled().with_user_models(&models);
        let l = model_list_with(&c, &keys(), None, "", None, false, "");
        let s = l.rows.iter().find(|r| r.key == "claude-sonnet-5").unwrap();
        assert!(
            s.note.starts_with("$3.00 in / $15.00 out per 1M tokens"),
            "{}",
            s.note
        );
    }

    #[test]
    fn the_small_lists_mark_the_current_value() {
        let m = mode_list(true);
        assert_eq!(m.selected().unwrap().key, "enforce");
        let p = compact_pct_list(60);
        assert_eq!(p.selected().unwrap().label, "60%");
        assert_eq!(compact_list(60).rows.len(), 4);
        let pal = palette("mo");
        let keys: Vec<&str> = pal
            .visible()
            .iter()
            .map(|i| pal.rows[*i].key.as_str())
            .collect();
        assert!(keys.contains(&"/model") && keys.contains(&"/mode") && keys.contains(&"/memory"));
        assert!(palette("").rows.iter().any(|r| r.key == "/provider"));
    }

    /// `gpt-6-luna` is an LLM row and a decision row. A bare id is always
    /// the LLM (`/model gpt-6-luna`, `Catalog::get`); the decision row is
    /// reached only through its table: the family's `decision:` key,
    /// `Catalog::decision`, `/decide model gpt-6-luna`.
    #[test]
    fn a_shared_id_is_the_llm_unless_the_decision_table_is_asked() {
        let c = Catalog::bundled();
        assert_eq!(
            c.get("gpt-6-luna").map(|m| m.api),
            Some(ProviderKind::Openai)
        );
        assert!(c.decision("gpt-6-luna").is_some());
        assert_eq!(
            crate::setup::decision_row("gpt-6-luna").map(|d| d.api),
            Some(govrun_provider::DecisionApi::Decisions)
        );
        let l = list("gpt-6-luna", None, false, "");
        let keys: Vec<&str> = l
            .rows
            .iter()
            .filter(|r| !r.header)
            .map(|r| r.key.as_str())
            .collect();
        assert!(keys.contains(&"gpt-6-luna"), "the LLM row");
        assert!(keys.contains(&"decision:gpt-6-luna"), "the decision row");
        assert_eq!(decision_of_key("gpt-6-luna"), None);
        assert_eq!(decision_of_key("decision:gpt-6-luna"), Some("gpt-6-luna"));
        // The current LLM is selected and marked, never the decision row.
        assert_eq!(l.selected().map(|r| r.key.as_str()), Some("gpt-6-luna"));
        assert!(
            !l.rows
                .iter()
                .any(|r| r.key == "decision:gpt-6-luna" && r.marked)
        );
        assert_eq!(
            crate::slash::parse("/model gpt-6-luna"),
            Ok(crate::slash::Slash::Model(Some("gpt-6-luna".into())))
        );
        assert_eq!(
            crate::slash::parse("/decide model gpt-6-luna"),
            Ok(crate::slash::Slash::Decision(
                crate::slash::DecisionArg::Pick("gpt-6-luna".into())
            ))
        );
    }

    #[test]
    fn the_decision_family_is_last_with_its_price_key_state_and_mark() {
        let env = |k: &str| (k == "OPENAI_API_KEY").then(|| "sk-x".to_string());
        let l = model_list_full(
            &Catalog::bundled(),
            &env,
            None,
            "claude-sonnet-5",
            None,
            false,
            "",
            Some("gpt-6-luna"),
            &|d: &govrun_provider::DecisionInfo| d.key_env.clone(),
        );
        let first = l
            .rows
            .iter()
            .position(|r| r.group.starts_with(DECISION_FAMILY))
            .unwrap();
        assert!(l.rows[first].header);
        assert_eq!(
            l.rows[first].label,
            "Decision models · answers, not text · works beside your LLM"
        );
        assert!(
            l.rows[first..]
                .iter()
                .all(|r| r.group.starts_with(DECISION_FAMILY)),
            "last"
        );
        let jev = l
            .rows
            .iter()
            .find(|r| r.key == "decision:jev-latest")
            .unwrap();
        assert!(
            jev.note.contains("$0.042 in / free out per 1M tokens"),
            "{}",
            jev.note
        );
        assert!(
            jev.note.contains("key: TYPESAFE_API_KEY not set") && jev.key_needed && !jev.enabled
        );
        let luna = l
            .rows
            .iter()
            .find(|r| r.key == "decision:gpt-6-luna")
            .unwrap();
        assert!(luna.enabled && luna.marked, "{luna:?}");
        // A provider's own list has no decision family.
        let only = list("claude-sonnet-5", Some("anthropic"), false, "");
        assert!(!only.rows.iter().any(|r| r.key.starts_with(DECISION_KEY)));
    }
}
