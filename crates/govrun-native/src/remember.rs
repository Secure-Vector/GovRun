//! Remembered answers on an ask: `s` keeps an allow for this session,
//! `p` adds an allow rule to the project's policy file. Both come from the
//! user's keyboard on the first screen only; the safety floor asks every
//! time.

use std::path::{Path, PathBuf};

use govrun_core::VerdictKind;
use govrun_govern::{AskInfo, AskOrigin, Match, OneOrMany, Policy, Rule};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Value};

use crate::setup::{POLICY_FILE, strip_choice};

/// What `s` or `p` says on a safety-floor ask.
pub const FLOOR_EVERY_TIME: &str = "the safety floor asks every time";

/// What `p` says on a read or web grant.
pub const NO_PROJECT_RULE: &str = "no project rule for this · s keeps it for the session";

/// What `p` says on the ask before running a script this session wrote.
pub const NO_PROJECT_SCRIPT: &str =
    "no project rule for a script this session wrote · s keeps it while it stays the same";

/// What `s` says after it kept a session-written script's run.
pub fn script_kept_line(file: &Path) -> String {
    format!(
        "allowed · {} is kept while the command and the file are unchanged and nothing but reading has happened since",
        file.display()
    )
}

/// What `s` or `p` says on an ask that is answered once (a plan gate, a
/// team member's ask, a harness question).
pub const ONCE_ONLY: &str = "this ask is answered once · y or n";

/// What a key other than `y` or Enter says after `p` showed its rule.
pub const NOT_WRITTEN: &str = "not written";

/// What `p` says when the ask was answered or expired meanwhile.
pub const ASK_GONE: &str = "the ask is gone · nothing written";

/// What `p` says when the policy file is a symbolic link.
pub const POLICY_LINK: &str = "policy.toml is a link · add the rule by hand";

/// The last line `p` shows: how to confirm.
pub const CONFIRM_LINE: &str = "y or Enter writes it · any other key cancels";

/// The `reason` of a rule `p` adds.
pub const RULE_REASON: &str = "allowed from an ask";

/// True when `s` and `p` are offered for an ask raised by `info`: every
/// gate ask but the safety floor's and a behaviour rule's.
pub fn offers(info: &AskInfo) -> bool {
    !matches!(info.origin, AskOrigin::Floor | AskOrigin::Behaviour(_))
}

/// What `s` and `p` say for a behaviour rule's ask: it asks every time;
/// the user config's `[behaviour]` changes it.
pub fn behaviour_every_time(rule: govrun_govern::behaviour::Rule) -> String {
    format!(
        "behaviour rule {id} asks every time · [behaviour] {id} in your config changes it · y once",
        id = rule.id()
    )
}

/// What `s` does for an ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionPlan {
    /// Answer allow and set the session permission for this key to allow.
    Set(String),
    /// A built-in shape rule's ask: answer allow and allow each of these
    /// shapes for the session (`bash:<Shape>`).
    Shapes(Vec<govrun_tools::ShapeClass>),
    /// A built-in shape rule's ask whose call names every target: answer
    /// allow and allow each class for those targets only
    /// (`bash:<Shape>@<scope>`).
    ScopedShapes(Vec<(govrun_tools::ShapeClass, String)>),
    /// A built-in shape ask whose call names a target no scope can hold
    /// (`rm -rf ..`): answer allow this once and keep nothing.
    Once,
    /// Answer allow: the answer itself is the session's grant (a read
    /// outside the workspace, a new site).
    Grant,
    /// A write or a `cd` outside the workspace: mark the ask answered `s`
    /// and allow it; the call opens its folder for the session.
    Folder,
    /// The floor's `secret-read` ask on a credential file inside the
    /// workspace: keep that one file for the session and allow.
    SecretFile,
    /// The ask before running a script this session wrote: keep the
    /// user's answer for that exact run (file, bytes, folder, command
    /// line) and allow.
    Script,
}

/// `s` on an ask: what it does, or why it cannot. A session setting
/// loosens only what nothing but the default decided, so an ask a policy
/// rule, the app or a hook raised is refused with the reason.
pub fn session_plan(info: &AskInfo) -> Result<SessionPlan, String> {
    session_plan_for(info, &[])
}

/// `s` on an ask, knowing the call's shell targets (see
/// [`govrun_govern::Gate::ask_targets`]): a built-in shape ask whose call
/// names a valid target for every class is scoped to those targets; one
/// with a class without a target, or a `?` target, allows the shape.
pub fn session_plan_for(
    info: &AskInfo,
    targets: &[govrun_tools::Target],
) -> Result<SessionPlan, String> {
    match session_plan_inner(info)? {
        SessionPlan::Shapes(shapes) => Ok(scoped_plan(shapes, targets)),
        other => Ok(other),
    }
}

/// What `s` says for a target no scope can hold.
pub const ONCE_UNSCOPABLE: &str = "allowed once · this target cannot be held for the session";

/// One grant per class and target. A concrete target no scope can hold
/// allows this call only ([`SessionPlan::Once`]); a class with no target
/// or a `?` target allows the shape.
fn scoped_plan(
    shapes: Vec<govrun_tools::ShapeClass>,
    targets: &[govrun_tools::Target],
) -> SessionPlan {
    let mut out = Vec::new();
    let mut unsettled = false;
    for c in &shapes {
        let mine: Vec<&str> = targets
            .iter()
            .filter(|t| t.class == *c)
            .map(|t| t.text.as_str())
            .collect();
        if mine.is_empty() {
            unsettled = true;
        }
        for t in mine {
            if t == "?" {
                unsettled = true;
                continue;
            }
            match govrun_govern::parse_scope(*c, t) {
                Ok(scope) => {
                    if !out.contains(&(*c, scope.clone())) {
                        out.push((*c, scope));
                    }
                }
                Err(_) => return SessionPlan::Once,
            }
        }
    }
    if unsettled {
        SessionPlan::Shapes(shapes)
    } else {
        SessionPlan::ScopedShapes(out)
    }
}

fn session_plan_inner(info: &AskInfo) -> Result<SessionPlan, String> {
    let key = &info.key;
    match &info.origin {
        AskOrigin::Floor => Err(FLOOR_EVERY_TIME.to_string()),
        AskOrigin::ScriptGrant => Ok(SessionPlan::Script),
        AskOrigin::Behaviour(r) => Err(behaviour_every_time(*r)),
        AskOrigin::ReadGrant | AskOrigin::WebGrant => Ok(SessionPlan::Grant),
        AskOrigin::WriteGrant => Ok(SessionPlan::Folder),
        AskOrigin::SecretGrant => Ok(SessionPlan::SecretFile),
        AskOrigin::NoRule | AskOrigin::Session => Ok(SessionPlan::Set(key.clone())),
        AskOrigin::BuiltIn(i, _, shapes) => {
            match shapes
                .iter()
                .find(|c| !govrun_govern::GRANTABLE_SHAPES.contains(c))
            {
                Some(c) => Err(format!(
                    "built-in rule {} asks every time for {} · y once",
                    i + 1,
                    govrun_govern::shape_words(*c)
                )),
                None => Ok(SessionPlan::Shapes(shapes.clone())),
            }
        }
        AskOrigin::Policy(i, _) => Err(format!(
            "policy rule {} asks for {key} · a session setting cannot loosen a project rule · y once, or p for this project",
            i + 1
        )),
        AskOrigin::App => Err(format!(
            "the app decides {key} · a session setting cannot loosen it · y once"
        )),
        AskOrigin::Hook => Err(format!(
            "a hook asks for {key} on every call · nothing here loosens a hook · y once"
        )),
    }
}

/// What `s` says after it allowed a built-in rule's shapes for the
/// session: `allowed · git push --force runs without asking for the rest
/// of this session · /permissions bash:ForcePush reset undoes it`.
pub fn shapes_granted_line(shapes: &[govrun_tools::ShapeClass]) -> String {
    let what: Vec<&str> = shapes
        .iter()
        .map(|c| govrun_govern::shape_words(*c))
        .collect();
    let resets: Vec<String> = shapes
        .iter()
        .map(|c| format!("/permissions {} reset", govrun_govern::shape_key(*c)))
        .collect();
    let (runs, undo) = if shapes.len() == 1 {
        ("runs", "undoes it")
    } else {
        ("run", "undo it")
    };
    format!(
        "allowed · {} {runs} without asking for the rest of this session · {} {undo}",
        what.join(" and "),
        resets.join(" and ")
    )
}

/// The plain words for one scoped grant: `git push --force to
/// origin/main`, `deleting under src/gen/`, `deleting notes.txt`.
pub fn scoped_words(class: govrun_tools::ShapeClass, scope: &str) -> String {
    use govrun_tools::ShapeClass::*;
    let at = if scope.ends_with('/') { "under " } else { "" };
    match class {
        ForcePush => format!("git push --force to {scope}"),
        Delete => format!("deleting {at}{scope}"),
        ForceDelete => format!("force-deleting {at}{scope}"),
        WriteOutsideWorkspace => {
            format!("writing {}{scope}", if at.is_empty() { "to " } else { at })
        }
        other => format!("{} {scope}", govrun_govern::shape_words(other)),
    }
}

/// What `s` says after it allowed a built-in rule's shapes for the
/// call's targets: `allowed · git push --force to origin/main runs
/// without asking for the rest of this session · /permissions
/// bash:ForcePush allow widens it to every branch · /permissions
/// bash:ForcePush@origin/main reset undoes it`.
pub fn scoped_granted_line(grants: &[(govrun_tools::ShapeClass, String)]) -> String {
    use govrun_tools::ShapeClass::ForcePush;
    let what: Vec<String> = grants.iter().map(|(c, s)| scoped_words(*c, s)).collect();
    let mut classes: Vec<govrun_tools::ShapeClass> = Vec::new();
    for (c, _) in grants {
        if !classes.contains(c) {
            classes.push(*c);
        }
    }
    let widen: Vec<String> = classes
        .iter()
        .map(|c| format!("/permissions {} allow", govrun_govern::shape_key(*c)))
        .collect();
    let resets: Vec<String> = grants
        .iter()
        .map(|(c, s)| {
            let key = govrun_govern::grant_key(&govrun_govern::ShapeGrant {
                class: *c,
                scope: Some(s.clone()),
            });
            format!("/permissions {key} reset")
        })
        .collect();
    let (runs, undo) = if grants.len() == 1 {
        ("runs", "undoes it")
    } else {
        ("run", "undo them")
    };
    let widens = if classes.len() == 1 {
        "widens it"
    } else {
        "widen them"
    };
    let every = if classes.iter().all(|c| *c == ForcePush) {
        "every branch"
    } else if classes.contains(&ForcePush) {
        "every target"
    } else {
        "every path"
    };
    format!(
        "allowed · {} {runs} without asking for the rest of this session · {} {widens} to {every} · {} {undo}",
        what.join(" and "),
        widen.join(" and "),
        resets.join(" and ")
    )
}

/// A rule `p` is about to add: shown first, then written.
#[derive(Debug, Clone)]
pub struct ProjectEdit {
    pub path: PathBuf,
    /// The file's bytes before (`None`: it did not exist).
    pub before: Option<Vec<u8>>,
    pub after: String,
    /// The rule as written (one inline table).
    pub rule_line: String,
    /// Where it goes: `before rule 2`, `at the end`.
    pub place: String,
    /// The verdict rules the file must parse back to.
    pub rules: Vec<Rule>,
    /// The tool's permission key (`bash`, `mcp:<server>`).
    pub key: String,
    /// What the rule allows, in words.
    pub covers: String,
}

impl ProjectEdit {
    /// The transcript lines shown before the write.
    pub fn lines(&self) -> Vec<String> {
        let made = if self.before.is_none() {
            " (new, from the template)"
        } else {
            ""
        };
        vec![
            format!(
                "p · adds to {POLICY_FILE}{made} · [tiers] rules, {}:",
                self.place
            ),
            format!("  {},", self.rule_line),
            self.covers.clone(),
            CONFIRM_LINE.to_string(),
        ]
    }
}

/// `p` on an ask: the rule it adds, where, and the file after; or why it
/// cannot. `rules_now` are the gate's verdict rules: the file must still
/// hold them. A rule from a policy `ask` goes in just before that rule
/// with the same match, so it allows exactly what that rule asked and
/// every earlier rule (a deny among them) still wins. An MCP server with
/// no rule gets `tool = "mcp", server = ...` at the end, where only calls
/// no rule decided reach it.
pub fn project_plan(
    workspace: &Path,
    info: &AskInfo,
    rules_now: &[Rule],
) -> Result<ProjectEdit, String> {
    let key = &info.key;
    let (when, at) = match &info.origin {
        AskOrigin::Floor => return Err(FLOOR_EVERY_TIME.to_string()),
        AskOrigin::ScriptGrant => return Err(NO_PROJECT_SCRIPT.to_string()),
        AskOrigin::Behaviour(r) => return Err(behaviour_every_time(*r)),
        AskOrigin::ReadGrant
        | AskOrigin::WebGrant
        | AskOrigin::WriteGrant
        | AskOrigin::SecretGrant => {
            return Err(NO_PROJECT_RULE.to_string());
        }
        AskOrigin::App => {
            return Err(format!(
                "the app decides {key} · a project rule cannot loosen it · y once"
            ));
        }
        AskOrigin::Hook => {
            return Err(format!(
                "a hook asks for {key} on every call · a project rule cannot loosen a hook · y once"
            ));
        }
        AskOrigin::Session => {
            return Err(format!(
                "your /permissions {key} ask holds for this session · /permissions {key} reset first"
            ));
        }
        AskOrigin::Policy(i, asked) | AskOrigin::BuiltIn(i, asked, _) => {
            // The rule must still be the one that asked: a rule added
            // before it since then moved it.
            let Some(rule) = rules_now.get(*i).filter(|r| r.when == **asked) else {
                return Err(
                    "the policy rules moved since this ask · y once, or p on the next ask"
                        .to_string(),
                );
            };
            match rule.verdict {
                VerdictKind::Ask => {}
                // Never reached by an ask; refused all the same.
                VerdictKind::Deny => {
                    return Err(format!(
                        "policy rule {} denies {key} · p never overrides a project deny",
                        i + 1
                    ));
                }
                VerdictKind::Allow => return Err(format!("policy rule {} allows {key}", i + 1)),
            }
            match &info.origin {
                // A built-in shape ask: the rule allows the call's own
                // shapes only, and only shapes a grant may cover.
                AskOrigin::BuiltIn(_, _, shapes) => {
                    if let Some(c) = shapes
                        .iter()
                        .find(|c| !govrun_govern::GRANTABLE_SHAPES.contains(c))
                    {
                        return Err(format!(
                            "p cannot add a project allow for {} · it asks every time",
                            c.label()
                        ));
                    }
                    let mut when = Match::default();
                    when.tool = rule.when.tool.clone();
                    // As the file reads it back: one shape is a plain value.
                    when.shape = Some(match shapes.as_slice() {
                        [one] => OneOrMany::One(*one),
                        _ => OneOrMany::Many(shapes.clone()),
                    });
                    (when, *i)
                }
                _ => (rule.when.clone(), *i),
            }
        }
        AskOrigin::NoRule => {
            let Some(server) = key.strip_prefix("mcp:").filter(|s| !s.is_empty()) else {
                return Err(NO_PROJECT_RULE.to_string());
            };
            let mut when = Match::default();
            when.tool = Some(OneOrMany::One("mcp".to_string()));
            when.server = Some(OneOrMany::One(server.to_string()));
            (when, rules_now.len())
        }
    };
    // A project deny for this very match is never loosened.
    if let Some(i) = rules_now[..at]
        .iter()
        .position(|r| r.verdict == VerdictKind::Deny && r.when == when)
    {
        return Err(format!(
            "policy rule {} denies {key} · p never overrides a project deny",
            i + 1
        ));
    }
    let new_rule = Rule::new(
        when.clone(),
        VerdictKind::Allow,
        Some(RULE_REASON.to_string()),
    )
    .map_err(|e| e.to_string())?;

    let path = workspace.join(POLICY_FILE);
    refuse_link(&path)?;
    let before = match std::fs::read(&path) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("cannot read {POLICY_FILE}: {e}")),
    };
    let text = match &before {
        Some(b) => String::from_utf8(b.clone())
            .map_err(|_| format!("{POLICY_FILE} is not UTF-8 · add the rule by hand"))?,
        None => Policy::default_text(govrun_tui::PRODUCT),
    };
    let current = Policy::parse(&strip_choice(&text))
        .map_err(|e| format!("{POLICY_FILE} does not parse now · fix it first: {e}"))?;
    if current.rules != rules_now {
        return Err(format!(
            "{POLICY_FILE} changed since this session started · add the rule by hand, or start again"
        ));
    }
    let mut rules = current.rules.clone();
    rules.insert(at, new_rule);

    let table = rule_table(&when);
    let mut shown = table.clone();
    shown.decor_mut().clear();
    let rule_line = shown.to_string();
    let after = insert_rule(&text, table, at)?;
    let place = if at < rules_now.len() {
        format!("before rule {}", at + 1)
    } else {
        "at the end".to_string()
    };
    Ok(ProjectEdit {
        path,
        before,
        after,
        rule_line,
        place,
        rules,
        key: key.clone(),
        covers: covers(&when),
    })
}

/// What a rule's match allows, in words: `allows bash calls that Delete,
/// ForceDelete or WriteOutsideWorkspace in this project`.
pub fn covers(when: &Match) -> String {
    fn or(list: &[String]) -> String {
        match list {
            [] => String::new(),
            [one] => one.clone(),
            [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
        }
    }
    let strings = |v: &Option<OneOrMany<String>>| v.as_ref().map(|v| v.as_slice().to_vec());
    let tools = strings(&when.tool)
        .map(|t| t.join(" and "))
        .unwrap_or_else(|| "all".to_string());
    let mut out = format!("allows {tools} calls");
    if let Some(shapes) = &when.shape {
        let names: Vec<String> = shapes.as_slice().iter().map(|c| format!("{c:?}")).collect();
        out.push_str(&format!(" that {}", or(&names)));
    }
    if let Some(p) = strings(&when.path) {
        out.push_str(&format!(" on {}", or(&p)));
    }
    if let Some(s) = strings(&when.server) {
        out.push_str(&format!(" to the MCP server {}", or(&s)));
    }
    if let Some(t) = strings(&when.mcp_tool) {
        out.push_str(&format!(" for its tools {}", or(&t)));
    }
    if let Some(h) = strings(&when.host) {
        out.push_str(&format!(" to {}", or(&h)));
    }
    out.push_str(" in this project");
    out
}

/// A symbolic link at `path` is refused: `p` writes the file itself,
/// never where a link points.
fn refuse_link(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Err(POLICY_LINK.to_string()),
        _ => Ok(()),
    }
}

/// Writes `edit`, parses the file back and checks its rules; on any
/// failure the file goes back to its bytes before (or away, when `p`
/// created it) and the error says why.
pub fn write_project_rule(edit: &ProjectEdit) -> Result<(), String> {
    write_checked(&edit.path, edit.before.as_deref(), &edit.after, &edit.rules)
}

/// [`write_project_rule`]'s core: write `after`, parse it back, compare
/// its rules with `expected`, revert to `before` when they differ.
pub(crate) fn write_checked(
    path: &Path,
    before: Option<&[u8]>,
    after: &str,
    expected: &[Rule],
) -> Result<(), String> {
    refuse_link(path)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot write {POLICY_FILE}: {e}"))?;
    }
    write_whole(path, after.as_bytes()).map_err(|e| format!("cannot write {POLICY_FILE}: {e}"))?;
    let check = std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|t| Policy::parse(&strip_choice(&t)).map_err(|e| e.to_string()))
        .and_then(|p| {
            if p.rules == expected {
                Ok(())
            } else {
                Err("the rules read back differ".to_string())
            }
        });
    if let Err(why) = check {
        let restored = match before {
            Some(b) => write_whole(path, b),
            None => std::fs::remove_file(path),
        };
        let left = if restored.is_ok() {
            "left as it was"
        } else {
            "could not be put back"
        };
        return Err(format!(
            "the rule did not parse back · {POLICY_FILE} {left}: {why}"
        ));
    }
    Ok(())
}

/// Writes `bytes` to a sibling file with the old file's permissions,
/// then renames it over `path`.
fn write_whole(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("toml.govrun-new");
    std::fs::write(&tmp, bytes)?;
    let kept = match std::fs::metadata(path) {
        Ok(m) => std::fs::set_permissions(&tmp, m.permissions()),
        Err(_) => Ok(()),
    };
    kept.and_then(|()| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

/// A rule with `when` and `allow` as one inline table.
fn rule_table(when: &Match) -> InlineTable {
    fn val(v: &OneOrMany<String>) -> Value {
        match v {
            OneOrMany::One(s) => Value::from(s.as_str()),
            OneOrMany::Many(list) => {
                let mut a: Array = list.iter().map(String::as_str).collect();
                a.fmt();
                Value::Array(a)
            }
        }
    }
    let mut m = InlineTable::new();
    if let Some(v) = &when.tool {
        m.insert("tool", val(v));
    }
    if let Some(v) = &when.server {
        m.insert("server", val(v));
    }
    if let Some(v) = &when.mcp_tool {
        m.insert("mcp_tool", val(v));
    }
    if let Some(v) = &when.path {
        m.insert("path", val(v));
    }
    if let Some(v) = &when.shape {
        let names: Vec<String> = v.as_slice().iter().map(|c| format!("{c:?}")).collect();
        let names = match names.as_slice() {
            [one] => OneOrMany::One(one.clone()),
            _ => OneOrMany::Many(names),
        };
        m.insert("shape", val(&names));
    }
    if let Some(v) = &when.host {
        m.insert("host", val(v));
    }
    m.fmt();
    let mut t = InlineTable::new();
    t.insert("match", Value::InlineTable(m));
    t.insert("verdict", Value::from("allow"));
    t.insert("reason", Value::from(RULE_REASON));
    t.fmt();
    t
}

/// `text` with `rule` at index `at` of `[tiers] rules`; every other byte
/// kept. A file with no rules list gets one holding the default rules
/// (what it ran under) with the new one in place.
fn insert_rule(text: &str, rule: InlineTable, at: usize) -> Result<String, String> {
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| format!("{POLICY_FILE}: {e}"))?;
    let by_hand = |why: &str| format!("{POLICY_FILE} {why} · add the rule by hand");
    let tiers_missing = doc.get("tiers").is_none();
    if tiers_missing {
        let mut arr = default_rules()?;
        put(&mut arr, rule, at);
        let mut t = toml_edit::Table::new();
        t.decor_mut().set_prefix("\n");
        t.insert("rules", Item::Value(Value::Array(arr)));
        doc.insert("tiers", Item::Table(t));
        return Ok(doc.to_string());
    }
    let tiers = doc
        .get_mut("tiers")
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| by_hand("has a [tiers] that is not a table"))?;
    match tiers.get_mut("rules") {
        None => {
            let mut arr = default_rules()?;
            put(&mut arr, rule, at);
            tiers.insert("rules", Item::Value(Value::Array(arr)));
        }
        Some(Item::Value(Value::Array(arr))) => put(arr, rule, at),
        Some(Item::ArrayOfTables(list)) if at == list.len() => {
            list.push(rule.into_table());
        }
        Some(_) => return Err(by_hand("lists its rules in a form p does not edit")),
    }
    Ok(doc.to_string())
}

/// Inserts `rule` at `at` in `arr`, laid out like its neighbour.
fn put(arr: &mut Array, rule: InlineTable, at: usize) {
    let mut v = Value::InlineTable(rule);
    let near = at.min(arr.len().saturating_sub(1));
    let prefix = arr
        .get(near)
        .and_then(|n| n.decor().prefix())
        .and_then(|p| p.as_str())
        .map(str::to_string);
    v.decor_mut().clear();
    if let Some(p) = prefix {
        v.decor_mut().set_prefix(p);
    }
    arr.insert_formatted(at.min(arr.len()), v);
}

/// The default rules list, as the template writes it.
fn default_rules() -> Result<Array, String> {
    let doc: DocumentMut = govrun_govern::DEFAULT_TIERS
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    doc.get("tiers")
        .and_then(|t| t.get("rules"))
        .and_then(Item::as_array)
        .cloned()
        .ok_or_else(|| "the template has no rules".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(origin: AskOrigin, key: &str) -> AskInfo {
        AskInfo {
            origin,
            key: key.to_string(),
            target: String::new(),
        }
    }

    fn pol(rules: &[Rule], i: usize) -> AskOrigin {
        AskOrigin::Policy(i, Box::new(rules[i].when.clone()))
    }

    #[test]
    fn a_second_pending_ask_after_p_is_refused_not_misplaced() {
        // B (`rm x`, rule 2) and A (an edit of Cargo.lock, rule 3) wait.
        let ws = tempfile::tempdir().unwrap();
        let rules = Policy::default().rules;
        let b = info(pol(&rules, 1), "bash");
        let a = info(pol(&rules, 2), "edit");
        let edit = project_plan(ws.path(), &b, &rules).unwrap();
        write_project_rule(&edit).unwrap();
        let text = std::fs::read_to_string(ws.path().join(POLICY_FILE)).unwrap();
        // `p` on A now: its index points at the bash rule, so refused.
        let e = project_plan(ws.path(), &a, &edit.rules).unwrap_err();
        assert!(e.contains("moved since this ask"), "{e}");
        assert_eq!(
            std::fs::read_to_string(ws.path().join(POLICY_FILE)).unwrap(),
            text
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_write_keeps_the_file_mode_and_refuses_a_link() {
        use std::os::unix::fs::PermissionsExt;
        let ws = tempfile::tempdir().unwrap();
        let path = ws.path().join(POLICY_FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, Policy::default_text("GovRun")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let rules = rules_of(ws.path());
        let edit = project_plan(ws.path(), &info(pol(&rules, 1), "bash"), &rules).unwrap();
        write_project_rule(&edit).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // A link: refused before anything is written, the target kept.
        let target = ws.path().join("elsewhere.toml");
        std::fs::rename(&path, &target).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let before = std::fs::read_to_string(&target).unwrap();
        let e = project_plan(ws.path(), &info(pol(&rules, 1), "bash"), &rules).unwrap_err();
        assert_eq!(e, POLICY_LINK);
        let e = write_checked(&path, None, "x = 1\n", &rules).unwrap_err();
        assert_eq!(e, POLICY_LINK);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), before);
    }

    fn rules_of(ws: &Path) -> Vec<Rule> {
        crate::wiring::load_policy(ws).expect("parses").rules
    }

    #[test]
    fn the_floor_offers_nothing_and_says_so() {
        let f = info(AskOrigin::Floor, "bash");
        assert!(!offers(&f));
        assert_eq!(session_plan(&f), Err(FLOOR_EVERY_TIME.to_string()));
        let ws = tempfile::tempdir().unwrap();
        let e = project_plan(ws.path(), &f, &Policy::default().rules).unwrap_err();
        assert_eq!(e, FLOOR_EVERY_TIME);
        assert!(!ws.path().join(POLICY_FILE).exists());
    }

    #[test]
    fn a_session_written_script_is_kept_by_s_and_never_by_p() {
        let i = info(AskOrigin::ScriptGrant, "bash");
        assert!(offers(&i));
        assert_eq!(session_plan(&i), Ok(SessionPlan::Script));
        let ws = tempfile::tempdir().unwrap();
        let e = project_plan(ws.path(), &i, &Policy::default().rules).unwrap_err();
        assert_eq!(e, NO_PROJECT_SCRIPT);
        assert!(!ws.path().join(POLICY_FILE).exists());
        assert!(crate::remote::remote_origin(&AskOrigin::ScriptGrant).is_none());
        // Never posted to the phone, whatever `[remote] include` says.
        let all = govrun_core::remote::RemoteSettings {
            enabled: true,
            include: vec![
                govrun_core::remote::RemoteOrigin::Policy,
                govrun_core::remote::RemoteOrigin::App,
                govrun_core::remote::RemoteOrigin::Hook,
                govrun_core::remote::RemoteOrigin::Session,
            ],
            channel: String::new(),
            url: String::new(),
            answers_url: String::new(),
            token_env: None,
            answer_token_env: None,
            wait: std::time::Duration::from_secs(1),
        };
        assert!(!crate::remote::forwards(&all, &AskOrigin::ScriptGrant));
    }

    #[test]
    fn grants_keep_for_the_session_and_refuse_a_project_rule() {
        let ws = tempfile::tempdir().unwrap();
        for o in [AskOrigin::ReadGrant, AskOrigin::WebGrant] {
            let i = info(o, "read");
            assert!(offers(&i));
            assert_eq!(session_plan(&i), Ok(SessionPlan::Grant));
            let e = project_plan(ws.path(), &i, &Policy::default().rules).unwrap_err();
            assert_eq!(e, NO_PROJECT_RULE);
        }
    }

    #[test]
    fn a_write_or_cd_outside_opens_its_folder_for_the_session_only() {
        let ws = tempfile::tempdir().unwrap();
        let i = info(AskOrigin::WriteGrant, "bash");
        assert!(offers(&i));
        assert_eq!(session_plan(&i), Ok(SessionPlan::Folder));
        let e = project_plan(ws.path(), &i, &Policy::default().rules).unwrap_err();
        assert_eq!(e, NO_PROJECT_RULE);
    }

    #[test]
    fn mcp_without_a_rule_keeps_its_server_for_the_session() {
        let i = info(AskOrigin::NoRule, "mcp:docs");
        assert_eq!(session_plan(&i), Ok(SessionPlan::Set("mcp:docs".into())));
        let p = info(pol(&Policy::default().rules, 1), "bash");
        assert!(session_plan(&p).unwrap_err().contains("cannot loosen"));
    }

    #[test]
    fn p_on_a_bash_rule_ask_adds_the_same_match_before_it_and_keeps_every_byte() {
        let ws = tempfile::tempdir().unwrap();
        // A file that carries the built-in rules uncommented.
        let text = format!(
            "{}\n{}",
            Policy::default_text("GovRun"),
            govrun_govern::DEFAULT_TIERS
        );
        let path = ws.path().join(POLICY_FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &text).unwrap();
        let rules = rules_of(ws.path());
        let edit = project_plan(ws.path(), &info(pol(&rules, 1), "bash"), &rules).unwrap();
        assert_eq!(
            edit.covers,
            "allows bash calls that Delete, ForceDelete, WriteOutsideWorkspace, ForcePush, Amend, Discard, GitConfig or Publish in this project"
        );
        assert_eq!(
            edit.rule_line,
            r#"{ match = { tool = "bash", shape = ["Delete", "ForceDelete", "WriteOutsideWorkspace", "ForcePush", "Amend", "Discard", "GitConfig", "Publish"] }, verdict = "allow", reason = "allowed from an ask" }"#
        );
        assert_eq!(edit.place, "before rule 2");
        let lines = edit.lines();
        assert!(
            lines[0].starts_with("p · adds to .govrun/policy.toml · [tiers] rules, before rule 2")
        );
        assert!((2..=4).contains(&lines.len()));
        write_project_rule(&edit).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        // Every byte of the file is still there, the rule line added.
        let added = format!("  {},\n", edit.rule_line);
        assert_eq!(after.replacen(&added, "", 1), text, "{after}");
        let now = rules_of(ws.path());
        assert_eq!(now.len(), rules.len() + 1);
        assert_eq!(now[1].verdict, VerdictKind::Allow);
        assert_eq!(now[1].when, rules[1].when);
        // The deny before it still stands.
        assert_eq!(now[0], rules[0]);
    }

    #[test]
    fn p_on_an_mcp_ask_appends_a_server_rule_and_creates_the_file_from_the_template() {
        let ws = tempfile::tempdir().unwrap();
        let rules = Policy::default().rules;
        let edit = project_plan(ws.path(), &info(AskOrigin::NoRule, "mcp:docs"), &rules).unwrap();
        assert_eq!(
            edit.rule_line,
            r#"{ match = { tool = "mcp", server = "docs" }, verdict = "allow", reason = "allowed from an ask" }"#
        );
        assert_eq!(edit.place, "at the end");
        assert!(edit.before.is_none());
        write_project_rule(&edit).unwrap();
        let now = rules_of(ws.path());
        assert_eq!(now.len(), rules.len() + 1);
        assert_eq!(now.last().unwrap().verdict, VerdictKind::Allow);
        let text = std::fs::read_to_string(ws.path().join(POLICY_FILE)).unwrap();
        assert!(text.starts_with("# GovRun policy for this project."));
    }

    #[test]
    fn a_file_without_tiers_gets_the_default_rules_and_the_new_one() {
        let ws = tempfile::tempdir().unwrap();
        let path = ws.path().join(POLICY_FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = "enforce = true\n\n[egress]\nallow = [\"docs.rs\"]\n";
        std::fs::write(&path, text).unwrap();
        let rules = rules_of(ws.path());
        let edit = project_plan(ws.path(), &info(AskOrigin::NoRule, "mcp:docs"), &rules).unwrap();
        write_project_rule(&edit).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.starts_with(text), "{after}");
        let now = rules_of(ws.path());
        assert_eq!(&now[..rules.len()], &rules[..]);
        assert_eq!(now.len(), rules.len() + 1);
    }

    #[test]
    fn a_result_that_does_not_parse_back_is_reverted() {
        let ws = tempfile::tempdir().unwrap();
        let path = ws.path().join(POLICY_FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // An empty [tiers] table: the default rules apply.
        let text = "[tiers]\n\n[egress]\nallow = []\n";
        std::fs::write(&path, text).unwrap();
        let rules = rules_of(ws.path());
        let e =
            write_checked(&path, Some(text.as_bytes()), "[tiers]\n[tiers]\n", &rules).unwrap_err();
        assert!(e.starts_with("the rule did not parse back"), "{e}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        // Rules that read back different are reverted too.
        let e = write_checked(
            &path,
            Some(text.as_bytes()),
            "[tiers]\nrules = []\n",
            &rules,
        )
        .unwrap_err();
        assert!(e.contains("differ"), "{e}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        // A file p created goes away again.
        let fresh = ws.path().join("other/.govrun/policy.toml");
        assert!(write_checked(&fresh, None, "nope = 1\n", &rules).is_err());
        assert!(!fresh.exists());
    }

    #[test]
    fn a_project_deny_is_never_overridden() {
        let ws = tempfile::tempdir().unwrap();
        let path = ws.path().join(POLICY_FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = "[tiers]\nrules = [\n  { match = { tool = \"mcp\", server = \"docs\" }, verdict = \"deny\" },\n  { match = { tool = \"mcp\", server = \"docs\" }, verdict = \"ask\" },\n]\n";
        std::fs::write(&path, text).unwrap();
        let rules = rules_of(ws.path());
        let e = project_plan(ws.path(), &info(pol(&rules, 1), "mcp:docs"), &rules).unwrap_err();
        assert!(e.contains("never overrides a project deny"), "{e}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn hooks_the_app_and_a_changed_file_are_refused() {
        let ws = tempfile::tempdir().unwrap();
        let rules = Policy::default().rules;
        for o in [AskOrigin::Hook, AskOrigin::App, AskOrigin::Session] {
            assert!(project_plan(ws.path(), &info(o.clone(), "bash"), &rules).is_err());
        }
        let e = project_plan(ws.path(), &info(pol(&rules, 1), "bash"), &rules[..2]).unwrap_err();
        assert!(e.contains("changed"), "{e}");
    }

    #[test]
    fn s_on_a_repository_rule_ask_still_refuses_and_points_to_p() {
        let rules = Policy::parse(
            "[tiers]\nrules = [{ match = { tool = \"bash\", shape = [\"ForcePush\"] }, verdict = \"ask\" }]\n",
        )
        .unwrap()
        .rules;
        let i = info(pol(&rules, 0), "bash");
        let e = session_plan(&i).unwrap_err();
        assert!(e.contains("cannot loosen a project rule"), "{e}");
        assert!(e.contains("p for this project"), "{e}");
    }

    #[test]
    fn s_on_a_built_in_shape_ask_keeps_the_grantable_shapes_only() {
        use govrun_tools::ShapeClass::*;
        let rules = Policy::default().rules;
        let built = |shapes| {
            info(
                AskOrigin::BuiltIn(1, Box::new(rules[1].when.clone()), shapes),
                "bash",
            )
        };
        assert_eq!(
            session_plan(&built(vec![ForcePush, Amend])),
            Ok(SessionPlan::Shapes(vec![ForcePush, Amend]))
        );
        let e = session_plan(&built(vec![ForcePush, Discard])).unwrap_err();
        assert_eq!(
            e,
            "built-in rule 2 asks every time for git reset --hard · y once"
        );
        assert_eq!(
            shapes_granted_line(&[ForcePush]),
            "allowed · git push --force runs without asking for the rest of this session · /permissions bash:ForcePush reset undoes it"
        );
        // `p` on a built-in ask works as on any policy ask.
        let ws = tempfile::tempdir().unwrap();
        assert!(project_plan(ws.path(), &built(vec![ForcePush]), &rules).is_ok());
    }

    #[test]
    fn p_on_a_built_in_ask_writes_a_rule_for_the_calls_shapes_only() {
        use govrun_tools::ShapeClass::*;
        let ws = tempfile::tempdir().unwrap();
        let rules = Policy::default().rules;
        let i = info(
            AskOrigin::BuiltIn(1, Box::new(rules[1].when.clone()), vec![ForcePush]),
            "bash",
        );
        let edit = project_plan(ws.path(), &i, &rules).unwrap();
        assert_eq!(
            edit.rule_line,
            r#"{ match = { tool = "bash", shape = "ForcePush" }, verdict = "allow", reason = "allowed from an ask" }"#
        );
        assert_eq!(edit.place, "before rule 2");
        write_project_rule(&edit).unwrap();
        let now = rules_of(ws.path());
        // The built-in deny above it still stands, the ask after it too.
        assert_eq!(now[0], rules[0]);
        assert_eq!(now[1].verdict, VerdictKind::Allow);
        assert_eq!(now[2], rules[1]);
    }

    #[test]
    fn p_is_refused_for_a_non_grantable_shape() {
        use govrun_tools::ShapeClass::*;
        let ws = tempfile::tempdir().unwrap();
        let rules = Policy::default().rules;
        for (shapes, name) in [
            (vec![ForcePush, Discard], "Discard"),
            (vec![GitConfig], "GitConfig"),
            (vec![Publish], "Publish"),
        ] {
            let i = info(
                AskOrigin::BuiltIn(1, Box::new(rules[1].when.clone()), shapes),
                "bash",
            );
            assert_eq!(
                project_plan(ws.path(), &i, &rules).unwrap_err(),
                format!("p cannot add a project allow for {name} · it asks every time")
            );
        }
        assert!(!ws.path().join(POLICY_FILE).exists());
    }

    #[test]
    fn s_scopes_the_grant_to_the_calls_targets_when_it_has_them() {
        use govrun_tools::{Shape, ShapeClass::*};
        let ws = tempfile::tempdir().unwrap();
        let rules = Policy::default().rules;
        let built = |shapes| {
            info(
                AskOrigin::BuiltIn(1, Box::new(rules[1].when.clone()), shapes),
                "bash",
            )
        };
        let s = Shape::of_in("git push --force origin main", ws.path(), ws.path());
        assert_eq!(
            session_plan_for(&built(vec![ForcePush]), &s.targets),
            Ok(SessionPlan::ScopedShapes(vec![(
                ForcePush,
                "origin/main".into()
            )]))
        );
        assert_eq!(
            scoped_granted_line(&[(ForcePush, "origin/main".into())]),
            "allowed · git push --force to origin/main runs without asking for the rest of this session · /permissions bash:ForcePush allow widens it to every branch · /permissions bash:ForcePush@origin/main reset undoes it"
        );
        // Several deletes give several grants.
        let s = Shape::of_in("rm src/gen/ notes.txt", ws.path(), ws.path());
        assert_eq!(
            session_plan_for(&built(vec![Delete]), &s.targets),
            Ok(SessionPlan::ScopedShapes(vec![
                (Delete, "src/gen/".into()),
                (Delete, "notes.txt".into())
            ]))
        );
        assert_eq!(
            scoped_granted_line(&[(Delete, "src/gen/".into())]),
            "allowed · deleting under src/gen/ runs without asking for the rest of this session · /permissions bash:Delete allow widens it to every path · /permissions bash:Delete@src/gen/ reset undoes it"
        );
    }

    #[test]
    fn s_falls_back_to_the_shape_when_a_target_is_unresolved() {
        use govrun_tools::{Shape, ShapeClass::*};
        let ws = tempfile::tempdir().unwrap();
        let rules = Policy::default().rules;
        let built = |shapes| {
            info(
                AskOrigin::BuiltIn(1, Box::new(rules[1].when.clone()), shapes),
                "bash",
            )
        };
        for (c, shapes) in [
            ("git push -f", vec![ForcePush]),
            ("rm -rf $DIR", vec![Delete, ForceDelete]),
            (
                "git push -f origin main && git commit --amend",
                vec![ForcePush, Amend],
            ),
        ] {
            let s = Shape::of_in(c, ws.path(), ws.path());
            assert_eq!(
                session_plan_for(&built(shapes.clone()), &s.targets),
                Ok(SessionPlan::Shapes(shapes)),
                "{c}"
            );
        }
        // No targets known: the shape, as before.
        assert_eq!(
            session_plan_for(&built(vec![ForcePush]), &[]),
            Ok(SessionPlan::Shapes(vec![ForcePush]))
        );
        // A refusal stays a refusal.
        assert!(session_plan_for(&built(vec![ForcePush, Discard]), &[]).is_err());
    }

    #[test]
    fn s_on_an_unscopable_target_grants_nothing() {
        use govrun_tools::Shape;
        let ws = tempfile::tempdir().unwrap();
        let sub = ws.path().join("repo");
        std::fs::create_dir_all(&sub).unwrap();
        let sink = std::sync::Arc::new(govrun_govern::VecSink::default());
        let g = govrun_govern::Gate::new(
            Policy::default(),
            govrun_govern::Mode::Enforce,
            &sub,
            uuid::Uuid::new_v4(),
            Box::new(sink.clone()),
        );
        let c = "rm -r .";
        let shape = Shape::of_in(c, &sub, &sub);
        let intent = govrun_tools::Intent {
            kind: govrun_tools::ToolKind::Bash,
            paths: vec![sub.clone()],
            writes: true,
            network: None,
            summary: format!("bash · {}", shape.summary),
            shape: Some(shape),
        };
        let input = serde_json::json!({ "command": c });
        let r = g.before_with_input("u1", &intent, "", &input);
        let govrun_govern::Effect::Pause { ask_id } = r.effect else {
            panic!("{r:?}");
        };
        let info = g.ask_info(&ask_id).unwrap();
        let plan = session_plan_for(&info, &g.ask_targets(&ask_id));
        assert_eq!(plan, Ok(SessionPlan::Once));
        assert_eq!(
            ONCE_UNSCOPABLE,
            "allowed once · this target cannot be held for the session"
        );
        g.resolve_ask(&ask_id, govrun_govern::AskAnswer::Allow)
            .unwrap();
        assert!(g.session_permissions().shape_grants().is_empty());
        let r = g.before_with_input("u2", &intent, "", &input);
        assert!(
            matches!(r.effect, govrun_govern::Effect::Pause { .. }),
            "{r:?}"
        );
    }
}
