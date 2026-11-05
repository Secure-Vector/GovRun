//! Mail between the agents of a team: point to point, to the parent, or to
//! every sibling of a plan run. A message reaches its receiver at the top of
//! its next tool round (the turn goes on), framed `[message from <name>]`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::SystemTime;

use async_trait::async_trait;
use govrun_agent::{Incoming, IncomingSource, NoteKind};
use govrun_provider::ToolSpec;
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolOutcome};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::{Status, Team, TeamError, TeamEventKind, clip};

/// The name the top agent goes by in mail.
pub const PARENT: &str = "parent";

/// Who a message goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A member by name.
    Member(String),
    /// The sender's parent.
    Parent,
    /// Every sibling of the sender in its plan run (for the top agent:
    /// every child still going).
    Plan,
}

impl Target {
    /// `"parent"`, `"all"`, or a member name.
    pub fn parse(to: &str) -> Target {
        match to.trim() {
            "parent" => Target::Parent,
            "all" => Target::Plan,
            name => Target::Member(name.to_string()),
        }
    }
}

/// One delivered message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mail {
    pub from_name: String,
    pub sent: SystemTime,
    pub text: String,
}

impl Mail {
    /// What the receiving model sees.
    pub fn framed(&self) -> String {
        format!("[message from {}]\n{}", self.from_name, self.text)
    }
}

/// Waiting mail and log records of one agent.
#[derive(Debug, Default)]
pub(crate) struct Mailbox {
    pub(crate) mail: VecDeque<Mail>,
    pub(crate) records: VecDeque<String>,
}

/// Mail waiting for one member, per agent.
pub(crate) struct MemberInbox {
    pub(crate) team: Team,
    pub(crate) id: Uuid,
}

impl IncomingSource for MemberInbox {
    fn drain(&self) -> Vec<Incoming> {
        let (mail, records) = self.team.take_box(self.id);
        records
            .into_iter()
            .map(Incoming::Record)
            .chain(mail.iter().map(|m| Incoming::Message(m.framed())))
            .collect()
    }
}

/// Caps, redacts and trims a message.
fn clean(text: &str, max_chars: usize) -> String {
    let (redacted, _) = govrun_tools::secrets::redact(text);
    // A body cannot forge another sender's frame.
    let redacted = defuse_frames(&redacted);
    redacted.chars().take(max_chars).collect()
}

/// Turns every `[message from` (any case, any spacing) into `(message from`.
fn defuse_frames(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('[') {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 1..];
        let words: Vec<&str> = tail.split_whitespace().take(2).collect();
        let frame = tail.starts_with(|c: char| c.is_whitespace() || c.is_alphabetic())
            && words.len() == 2
            && words[0].eq_ignore_ascii_case("message")
            && words[1]
                .get(..4)
                .is_some_and(|w| w.eq_ignore_ascii_case("from"));
        out.push(if frame { '(' } else { '[' });
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Messages one inbox holds; past it, sends to that agent are refused.
pub const MAILBOX_CAP: usize = 32;

/// The user message of a steering turn; the mail itself arrives through
/// the inbox (logged as `mail:` notes).
pub const STEER_TURN: &str = "[new messages arrived]";

impl Team {
    /// The name an agent goes by in mail: `parent` for the top agent.
    pub(crate) fn name_of(&self, id: Uuid) -> String {
        if id == self.root_task {
            return PARENT.to_string();
        }
        self.lock()
            .slots
            .iter()
            .find(|x| x.member.id == id)
            .map(|x| x.member.name.clone())
            .unwrap_or_else(|| id.to_string())
    }

    /// Who `to` reaches from `from`, under the scope rule: a member may
    /// write to its parent, its children and its siblings in the same plan
    /// run; the top agent to its children.
    fn resolve(&self, from: Uuid, to: &Target) -> Result<Vec<Uuid>, TeamError> {
        let s = self.lock();
        let member = |id: Uuid| s.slots.iter().find(|x| x.member.id == id);
        let parent_of = |id: Uuid| member(id).and_then(|x| x.member.parent);
        let plan_of = |id: Uuid| s.plan_of.get(&id).copied();
        let reachable = |target: Uuid| -> bool {
            parent_of(from) == Some(target)
                || parent_of(target) == Some(from)
                || (target != from
                    && plan_of(from).is_some()
                    && plan_of(from) == plan_of(target)
                    && parent_of(from) == parent_of(target))
        };
        match to {
            Target::Parent => {
                let p = parent_of(from).ok_or_else(|| TeamError::NotReachable(PARENT.into()))?;
                Ok(vec![p])
            }
            Target::Member(name) if name == PARENT => {
                let p = parent_of(from).ok_or_else(|| TeamError::NotReachable(PARENT.into()))?;
                Ok(vec![p])
            }
            Target::Member(name) => {
                let target = s
                    .slots
                    .iter()
                    .find(|x| x.member.name == *name)
                    .map(|x| x.member.id)
                    .ok_or_else(|| TeamError::NotReachable(name.clone()))?;
                if reachable(target) {
                    Ok(vec![target])
                } else {
                    Err(TeamError::NotReachable(name.clone()))
                }
            }
            Target::Plan => {
                let all: Vec<Uuid> = if from == self.root_task {
                    s.slots
                        .iter()
                        .filter(|x| x.member.parent == Some(from) && x.member.status.is_live())
                        .map(|x| x.member.id)
                        .collect()
                } else {
                    s.slots
                        .iter()
                        .map(|x| x.member.id)
                        .filter(|id| {
                            *id != from
                                && plan_of(from).is_some()
                                && plan_of(*id) == plan_of(from)
                                && parent_of(*id) == parent_of(from)
                        })
                        .collect()
                };
                if all.is_empty() {
                    Err(TeamError::NotReachable("all".into()))
                } else {
                    Ok(all)
                }
            }
        }
    }

    /// Sends `text` from `from` to `to`. Returns the receivers' names.
    ///
    /// A receiver takes mail when it is the top agent, a running inline
    /// member, or a finished inline member that may take one more steering
    /// turn (under `max_restarts`, `max_concurrent`, and while its plan run
    /// is still going). A single named receiver that cannot take it is an
    /// error; with `all`, those receivers are left out.
    pub fn send(&self, from: Uuid, to: Target, text: &str) -> Result<Vec<String>, TeamError> {
        let targets = self.resolve(from, &to)?;
        let single = !matches!(to, Target::Plan);
        let text = clean(text, self.policy.mail_max_chars);
        let from_name = self.name_of(from);
        let mail = Mail {
            from_name: from_name.clone(),
            sent: SystemTime::now(),
            text: text.clone(),
        };
        let mut delivered: Vec<(Uuid, String)> = Vec::new();
        let mut restart = Vec::new();
        {
            let mut s = self.lock();
            let mut live = s.slots.iter().filter(|x| x.member.status.is_live()).count();
            for id in &targets {
                let name = if *id == self.root_task {
                    PARENT.to_string()
                } else {
                    s.slots
                        .iter()
                        .find(|x| x.member.id == *id)
                        .map(|x| x.member.name.clone())
                        .unwrap_or_else(|| id.to_string())
                };
                let refusal = self.refusal(&s, *id, live);
                if let Some(why) = refusal {
                    if single {
                        return Err(TeamError::CannotDeliver(name, why));
                    }
                    continue;
                }
                let finished = *id != self.root_task
                    && s.slots
                        .iter()
                        .any(|x| x.member.id == *id && !x.member.status.is_live());
                if finished {
                    restart.push(*id);
                    live += 1;
                    *s.restarts.entry(*id).or_insert(0) += 1;
                }
                s.boxes.entry(*id).or_default().mail.push_back(mail.clone());
                delivered.push((*id, name));
            }
            if delivered.is_empty() {
                return Err(TeamError::NotReachable("all".into()));
            }
            let names: Vec<&str> = delivered.iter().map(|(_, n)| n.as_str()).collect();
            let record = format!(
                "{}sent to {} · {}",
                govrun_agent::incoming::MAIL_PREFIX,
                names.join(", "),
                clip(&text, 200)
            );
            s.boxes.entry(from).or_default().records.push_back(record);
        }
        let names: Vec<String> = delivered.into_iter().map(|(_, n)| n).collect();
        for to_name in &names {
            self.event(TeamEventKind::Mail {
                from: from_name.clone(),
                to: to_name.clone(),
            });
        }
        let first: String = text.chars().take(80).collect();
        for to_name in &names {
            self.root_note(
                NoteKind::Guide,
                &format!("{from_name} → {to_name} · {first}"),
            );
        }
        for id in restart {
            self.steer(id);
        }
        Ok(names)
    }

    /// Why `id` cannot take a message now, if it cannot.
    fn refusal(&self, s: &crate::TeamState, id: Uuid, live: usize) -> Option<String> {
        if s.boxes
            .get(&id)
            .is_some_and(|b| b.mail.len() >= MAILBOX_CAP)
        {
            return Some(format!("its inbox is full ({MAILBOX_CAP} messages)"));
        }
        if id == self.root_task {
            return None;
        }
        let slot = s.slots.iter().find(|x| x.member.id == id)?;
        if slot.member.mode == crate::Mode::Session {
            return Some("it runs as a separate session, which takes no mail".into());
        }
        if slot.member.status.is_live() {
            return None;
        }
        if !s.parked.contains_key(&id) {
            return Some(format!("it has ended ({})", slot.member.status.word()));
        }
        if s.plan_of
            .get(&id)
            .is_some_and(|run| s.ended_runs.contains(run))
        {
            return Some("its plan run has ended".into());
        }
        if s.restarts.get(&id).copied().unwrap_or(0) >= self.policy.max_restarts {
            return Some(format!(
                "it has had {} steering turns already",
                self.policy.max_restarts
            ));
        }
        if live >= self.policy.max_concurrent {
            return Some(format!(
                "{} members are running already",
                self.policy.max_concurrent
            ));
        }
        None
    }

    /// Drains the mail waiting for `member`.
    pub fn inbox(&self, member: Uuid) -> Vec<Mail> {
        let mut s = self.lock();
        s.boxes
            .get_mut(&member)
            .map(|b| b.mail.drain(..).collect())
            .unwrap_or_default()
    }

    /// Drains mail and records together (for the agent's source).
    pub(crate) fn take_box(&self, id: Uuid) -> (Vec<Mail>, Vec<String>) {
        let mut s = self.lock();
        match s.boxes.get_mut(&id) {
            Some(b) => (b.mail.drain(..).collect(), b.records.drain(..).collect()),
            None => (Vec::new(), Vec::new()),
        }
    }

    /// Queues a log-only note line for agent `id`.
    pub(crate) fn record(&self, id: Uuid, text: String) {
        self.lock()
            .boxes
            .entry(id)
            .or_default()
            .records
            .push_back(text);
    }

    /// Starts a new turn on a finished child whose agent is parked; its
    /// waiting mail arrives through the inbox at the top of that turn.
    fn steer(&self, id: Uuid) {
        let Some(agent) = self.lock().parked.remove(&id) else {
            return;
        };
        self.update(id, |m| {
            m.status = Status::Running;
            m.finished = None;
        });
        self.relaunch(id, agent, STEER_TURN.to_string());
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendInput {
    to: String,
    message: String,
}

/// `agent_send`.
pub struct SendTool {
    team: Team,
}

impl SendTool {
    pub fn new(team: Team) -> Self {
        Self { team }
    }
}

#[async_trait]
impl Tool for SendTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "agent_send".to_string(),
            description: "Send a short message to another agent of your team: a subagent by \
                          name, \"parent\", or \"all\" (your siblings in a plan; for the top \
                          agent, every running subagent). It arrives before the receiver's next \
                          step. Use it to steer a running subagent or share a finding."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "to": {"type": "string"},
                    "message": {"type": "string"},
                },
                "required": ["to", "message"],
                "additionalProperties": false,
            }),
            cache: true,
        }
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let input: SendInput = serde_json::from_value(call.input.clone())
            .map_err(|e| ToolError::BadInput(e.to_string()))?;
        Ok(crate::tools::quiet_intent(format!(
            "agent_send: {}",
            clip(input.to.trim(), 60)
        )))
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: SendInput = serde_json::from_value(call.input.clone())
            .map_err(|e| ToolError::BadInput(e.to_string()))?;
        let caller = self.team.caller();
        let names = self
            .team
            .send(caller.id, Target::parse(&input.to), &input.message)
            .map_err(|e| ToolError::BadInput(e.to_string()))?;
        let line = format!("sent to {}", names.join(", "));
        Ok(crate::tools::quiet_outcome(line.clone(), line))
    }
}

/// The source the team hands to an agent.
pub(crate) fn source(team: &Team, id: Uuid) -> Arc<dyn IncomingSource> {
    Arc::new(MemberInbox {
        team: team.clone(),
        id,
    })
}
