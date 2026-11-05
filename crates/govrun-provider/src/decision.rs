//! Decision models: models that answer typed questions about a state (a
//! choice among named options, a score on ordered levels, a yes or no) and
//! never write text. One shared question and answer shape, and two
//! backends: TypeSafe Jev (`POST /v1/systemone`) and OpenAI Decisions
//! (`POST /v1/decisions`).
//!
//! A call has a 5 s deadline, retries once on a 5xx or a connection error
//! and never on a 4xx. The key is read the way LLM keys are, goes only to
//! the host the catalog row names (see [`crate::pin`]) and is scrubbed from
//! every error. The state goes through the secrets scrubber before it is
//! sent.

use std::fmt;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::anthropic::RetryPolicy;
use crate::catalog::{DecisionApi, DecisionInfo};
use crate::pin::UserEgressAllow;
use crate::transport::{
    backoff, error_message, retry_after, scrub, scrub_error, strip_url_credentials, within_deadline,
};
use crate::types::ProviderError;

/// The ceiling on one decision call, the retry included.
pub const DECISION_DEADLINE: Duration = Duration::from_secs(5);
/// Largest response body accepted (2 MiB).
const MAX_BODY: usize = 2 * 1024 * 1024;
/// One retry, soon: the whole call has [`DECISION_DEADLINE`].
const RETRY: RetryPolicy = RetryPolicy {
    max_retries: 1,
    base: Duration::from_millis(100),
    max_wait: Duration::from_secs(1),
};

/// What a question asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum QuestionKind {
    /// Pick one of the options, each `(name, meaning)`.
    Choice { options: Vec<(String, String)> },
    /// Rate on ordered levels, lowest first.
    Score { levels: Vec<String> },
    /// A yes or no, answered as the probability of yes.
    YesNo,
}

/// One named question.
#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub id: String,
    pub kind: QuestionKind,
    pub instructions: String,
}

/// The answer to one question.
#[derive(Debug, Clone, PartialEq)]
pub enum AnswerKind {
    Choice {
        choice: String,
        /// `(option, probability)` as the model gave them.
        probabilities: Vec<(String, f32)>,
        confidence: Option<f32>,
    },
    Score {
        /// The probability-weighted level index, which can fall between
        /// two levels.
        score: f32,
        /// `score` rounded to the nearest level.
        index: usize,
        /// The level at `index`.
        level: String,
        /// `(level, probability)`.
        probabilities: Vec<(String, f32)>,
        confidence: Option<f32>,
    },
    YesNo {
        probability: f32,
    },
    /// The model declined to answer (or gave no answer for the question).
    Refusal,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub id: String,
    pub kind: AnswerKind,
}

/// What the model judges.
#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Text(String),
    Json(Value),
    Texts(Vec<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecisionRequest {
    pub model: String,
    pub state: State,
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecisionResponse {
    /// The catalog id the call was made for; the audit writes this.
    pub model: String,
    /// The vendor's reported model (Jev's versioned id), printable ASCII,
    /// at most 64 characters; never written to the audit.
    pub served_model: Option<String>,
    /// One per question, in the request's order.
    pub answers: Vec<Answer>,
    /// `None` when the response carried no usage.
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    /// The catalog price times the tokens; `None` when usage is absent.
    pub cost_usd: Option<f64>,
    pub latency_ms: u64,
}

/// A decision model client.
#[async_trait::async_trait]
pub trait DecisionModel: Send + Sync {
    async fn decide(&self, req: &DecisionRequest) -> Result<DecisionResponse, ProviderError>;
    /// The catalog id this client serves.
    fn model(&self) -> &str;
    /// Where the calls go, for the audit (`typesafe systemone`).
    fn audit_route(&self) -> &'static str;
    /// The pinned host the calls go to, when known.
    fn host(&self) -> Option<String> {
        None
    }
}

impl State {
    /// The state with every detected secret redacted
    /// ([`govrun_core::secrets::redact`]), strings inside JSON included.
    pub fn scrubbed(&self) -> State {
        let clean = |t: &str| govrun_core::secrets::redact(t).0;
        match self {
            State::Text(t) => State::Text(clean(t)),
            State::Texts(ts) => State::Texts(ts.iter().map(|t| clean(t)).collect()),
            State::Json(v) => State::Json(redact_value(v)),
        }
    }
}

fn redact_value(v: &Value) -> Value {
    let clean = |t: &str| govrun_core::secrets::redact(t).0;
    match v {
        Value::String(s) => Value::String(clean(s)),
        Value::Array(a) => Value::Array(a.iter().map(redact_value).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (clean(k), redact_value(v)))
                .collect::<Map<String, Value>>(),
        ),
        other => other.clone(),
    }
}

impl DecisionResponse {
    /// The answers as the audit writes them: ids, kinds, values and
    /// confidence. Values come from the question (an option name, a level)
    /// or are numbers, never from the state.
    pub fn audit_answers(&self) -> Vec<govrun_core::AuditAnswer> {
        let fin = |c: Option<f32>| c.filter(|c| c.is_finite());
        self.answers
            .iter()
            .map(|a| {
                let (kind, value, confidence) = match &a.kind {
                    AnswerKind::Choice {
                        choice, confidence, ..
                    } => ("choice", choice.clone(), fin(*confidence)),
                    AnswerKind::Score {
                        score,
                        level,
                        confidence,
                        ..
                    } => ("score", format!("{level} ({score:.2})"), fin(*confidence)),
                    AnswerKind::YesNo { probability } => {
                        ("yes_no", format!("{probability:.2}"), None)
                    }
                    AnswerKind::Refusal => ("refusal", String::new(), None),
                };
                govrun_core::AuditAnswer {
                    id: a.id.clone(),
                    kind: kind.to_string(),
                    value,
                    confidence,
                }
            })
            .collect()
    }
}

/// Refuses a request the APIs would refuse: no questions, a repeated id,
/// a choice without options, a score outside 2 to 10 levels.
pub fn check_request(req: &DecisionRequest) -> Result<(), ProviderError> {
    let bad = |m: String| Err(ProviderError::BadRequest(m));
    if req.questions.is_empty() {
        return bad("a decision needs at least one question".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for q in &req.questions {
        if q.id.trim().is_empty() || !seen.insert(q.id.as_str()) {
            return bad(format!("question id `{}` is empty or repeated", q.id));
        }
        match &q.kind {
            QuestionKind::Choice { options } if options.is_empty() || options.len() > 255 => {
                return bad(format!("question `{}` needs 1 to 255 options", q.id));
            }
            QuestionKind::Score { levels } if !(2..=10).contains(&levels.len()) => {
                return bad(format!("question `{}` needs 2 to 10 levels", q.id));
            }
            _ => {}
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ wire

/// The HTTP part both backends share.
struct Wire {
    info: DecisionInfo,
    key: String,
    endpoint: String,
    client: reqwest::Client,
    deadline: Duration,
}

impl Wire {
    /// The endpoint's host.
    fn host(&self) -> Option<String> {
        reqwest::Url::parse(&self.endpoint)
            .ok()?
            .host_str()
            .map(str::to_string)
    }
}

impl fmt::Debug for Wire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecisionClient")
            .field("model", &self.info.id)
            .field("key", &"[redacted]")
            .field("endpoint", &strip_url_credentials(&self.endpoint))
            .finish()
    }
}

impl Wire {
    fn new(
        info: DecisionInfo,
        want: DecisionApi,
        key: String,
        base_url: &str,
        allow: &UserEgressAllow,
    ) -> Result<Self, ProviderError> {
        if info.api != want {
            return Err(ProviderError::BadRequest(format!(
                "model {} is not served by this client",
                info.id
            )));
        }
        if key.trim().is_empty() {
            return Err(ProviderError::Auth);
        }
        crate::pin::check_decision_host(base_url, &info.id, allow)?;
        let path = match want {
            DecisionApi::Systemone => "/v1/systemone",
            DecisionApi::Decisions => "/decisions",
        };
        let endpoint = format!("{}{path}", base_url.trim().trim_end_matches('/'));
        let client = crate::pin::proxy_rule(reqwest::Client::builder(), &endpoint)
            .connect_timeout(Duration::from_secs(3))
            // A redirect would carry the key to a host the pin never saw.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| ProviderError::Transport(scrub(&e.to_string(), &key)))?;
        Ok(Self {
            info,
            key,
            endpoint,
            client,
            deadline: DECISION_DEADLINE,
        })
    }

    /// The row's endpoint (the user's override, else the bundled one) and
    /// its key read through `env`.
    fn from_catalog(
        info: &DecisionInfo,
        want: DecisionApi,
        env: &dyn Fn(&str) -> Option<String>,
        allow: &UserEgressAllow,
    ) -> Result<Self, ProviderError> {
        let var = info.key_env.as_str();
        let key = env(var).filter(|k| !k.trim().is_empty()).ok_or_else(|| {
            ProviderError::BadRequest(format!("{var} is not set: export it to use {}", info.id))
        })?;
        let base = info.catalog_base().to_string();
        Self::new(info.clone(), want, key, &base, allow)
    }

    /// One POST; the error says whether another try is worth it.
    async fn attempt(&self, body: &Value) -> Result<Value, (ProviderError, bool)> {
        let resp = self
            .client
            .post(&self.endpoint)
            .bearer_auth(&self.key)
            .header("content-type", "application/json")
            .json(body)
            .send()
            .await
            .map_err(|e| {
                // Only a connection that never opened is safe to try again:
                // past that the request may have reached the vendor, and a
                // second try could be billed twice.
                let retry = e.is_connect();
                (
                    ProviderError::Transport(strip_url_credentials(&e.to_string())),
                    retry,
                )
            })?;
        let status = resp.status().as_u16();
        let ra = retry_after(&resp);
        if status != 200 {
            // The retry is decided by the status alone; the error text is
            // read best effort, capped, and a failed read changes nothing.
            let text = read_capped(resp)
                .await
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            let err = match status {
                401..=403 => ProviderError::Refused {
                    status,
                    message: scrub(&error_message(&text), &self.key)
                        .chars()
                        .take(200)
                        .collect(),
                },
                404 => ProviderError::UnknownModel(format!(
                    "{} ({})",
                    self.info.id,
                    error_message(&text)
                )),
                429 => ProviderError::RateLimited { retry_after: ra },
                503 | 529 => ProviderError::Overloaded,
                400..=499 => ProviderError::BadRequest(error_message(&text)),
                _ => ProviderError::Transport(format!("HTTP {status}: {}", error_message(&text))),
            };
            // Only an overloaded answer is tried again: a 500 or 502 may
            // have been billed.
            return Err((err, matches!(status, 503 | 529)));
        }
        // A 200 body that fails to arrive is not tried again: the call was
        // answered, and billed.
        let bytes = read_capped(resp).await.map_err(|e| (e, false))?;
        serde_json::from_slice(&bytes).map_err(|_| {
            (
                ProviderError::Transport("the decision response is not JSON".into()),
                false,
            )
        })
    }

    /// POST `body` within the deadline, retrying once when worth it.
    async fn post(&self, body: &Value) -> Result<Value, ProviderError> {
        within_deadline(self.deadline, async {
            let mut attempt = 0;
            loop {
                match self.attempt(body).await {
                    Ok(v) => return Ok(v),
                    Err((_, true)) if attempt < RETRY.max_retries => {
                        tokio::time::sleep(backoff(&RETRY, attempt, None)).await;
                        attempt += 1;
                    }
                    Err((e, _)) => return Err(e),
                }
            }
        })
        .await
        .map_err(|e| scrub_error(e, &self.key))
    }

    async fn decide(
        &self,
        req: &DecisionRequest,
        body: fn(&DecisionRequest) -> Value,
        parse: fn(&DecisionRequest, &Value) -> Result<Parsed, ProviderError>,
    ) -> Result<DecisionResponse, ProviderError> {
        check_request(req)?;
        let started = Instant::now();
        let sent = DecisionRequest {
            model: self.info.id.clone(),
            state: req.state.scrubbed(),
            questions: req.questions.clone(),
        };
        let value = self.post(&body(&sent)).await?;
        let p = parse(&sent, &value).map_err(|e| scrub_error(e, &self.key))?;
        // Both counts or the cost is unknown.
        let cost_usd = match (p.input_tokens, p.output_tokens) {
            (Some(i), Some(o)) => Some(self.info.cost_usd(i, o)),
            _ => None,
        };
        Ok(DecisionResponse {
            model: self.info.id.clone(),
            served_model: p.model,
            answers: p.answers,
            input_tokens: p.input_tokens,
            output_tokens: p.output_tokens,
            cost_usd,
            latency_ms: started.elapsed().as_millis() as u64,
        })
    }
}

/// The error for a response body past [`MAX_BODY`].
pub const BODY_OVER: &str = "the decision response is over 2 MiB";

/// The body, refused when its declared length or the bytes read pass
/// [`MAX_BODY`]; reading stops (and the connection is dropped) at the cap.
async fn read_capped(mut resp: reqwest::Response) -> Result<Vec<u8>, ProviderError> {
    if resp.content_length().is_some_and(|n| n > MAX_BODY as u64) {
        return Err(ProviderError::Transport(BODY_OVER.into()));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| ProviderError::Transport(strip_url_credentials(&e.to_string())))?
    {
        if out.len() + chunk.len() > MAX_BODY {
            return Err(ProviderError::Transport(BODY_OVER.into()));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// A parsed response before pricing.
pub struct Parsed {
    pub model: Option<String>,
    pub answers: Vec<Answer>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

fn bad_answer(id: &str, what: &str) -> ProviderError {
    ProviderError::Transport(format!("decision answer `{id}`: {what}"))
}

fn f32_of(v: &Value) -> Option<f32> {
    v.as_f64().filter(|f| f.is_finite()).map(|f| f as f32)
}

/// A probability or confidence, clamped to [0, 1].
fn p01(v: &Value) -> Option<f32> {
    f32_of(v).map(|f| f.clamp(0.0, 1.0))
}

/// True when `name` is one of the choice question's options.
fn is_option(q: &Question, name: &str) -> bool {
    matches!(&q.kind, QuestionKind::Choice { options } if options.iter().any(|(n, _)| n == name))
}

/// True when `name` is one of the score question's levels.
fn is_level(q: &Question, name: &str) -> bool {
    matches!(&q.kind, QuestionKind::Score { levels } if levels.iter().any(|l| l == name))
}

/// The vendor's reported model id as the response keeps it: printable
/// ASCII only, at most 64 characters; `None` when nothing is left.
fn served_model(v: &Value) -> Option<String> {
    let s: String = v["model"]
        .as_str()?
        .chars()
        .filter(|c| c.is_ascii_graphic())
        .take(64)
        .collect();
    (!s.is_empty()).then_some(s)
}

/// The question's chosen option, checked against its options.
fn choice_of(q: &Question, a: &Value) -> Result<String, ProviderError> {
    let QuestionKind::Choice { options } = &q.kind else {
        return Err(bad_answer(&q.id, "a choice for a question that is not one"));
    };
    let c = a["choice"]
        .as_str()
        .ok_or_else(|| bad_answer(&q.id, "no choice"))?;
    if !options.iter().any(|(name, _)| name == c) {
        return Err(bad_answer(&q.id, "the choice is not one of the options"));
    }
    Ok(c.to_string())
}

/// `(index, level)` for a score, rounded to the nearest level.
fn level_of(q: &Question, score: f32) -> Result<(usize, String), ProviderError> {
    let QuestionKind::Score { levels } = &q.kind else {
        return Err(bad_answer(&q.id, "a score for a question that is not one"));
    };
    let top = levels.len().saturating_sub(1);
    let index = (score.max(0.0).round() as usize).min(top);
    Ok((index, levels[index].clone()))
}

fn usage_of(u: &Value, snake: &str, camel: &str) -> Option<u64> {
    u.get(snake)
        .or_else(|| u.get(camel))
        .and_then(Value::as_u64)
}

// ------------------------------------------------------------------ Jev

/// TypeSafe Jev over `POST <base>/v1/systemone`.
#[derive(Debug)]
pub struct JevClient(Wire);

impl JevClient {
    /// A client for `info` at `base_url` with `api_key`, the host pinned
    /// ([`crate::pin::check_decision_host`]).
    pub fn new(
        info: DecisionInfo,
        api_key: impl Into<String>,
        base_url: &str,
        allow: &UserEgressAllow,
    ) -> Result<Self, ProviderError> {
        Wire::new(
            info,
            DecisionApi::Systemone,
            api_key.into(),
            base_url,
            allow,
        )
        .map(Self)
    }

    /// The catalog row's endpoint and its key read through `env`
    /// (`govrun_core::session_keys::env_var`).
    pub fn from_catalog(
        info: &DecisionInfo,
        env: &dyn Fn(&str) -> Option<String>,
        allow: &UserEgressAllow,
    ) -> Result<Self, ProviderError> {
        Wire::from_catalog(info, DecisionApi::Systemone, env, allow).map(Self)
    }

    pub fn with_deadline(mut self, d: Duration) -> Self {
        self.0.deadline = d;
        self
    }

    pub fn deadline(&self) -> Duration {
        self.0.deadline
    }
}

#[async_trait::async_trait]
impl DecisionModel for JevClient {
    async fn decide(&self, req: &DecisionRequest) -> Result<DecisionResponse, ProviderError> {
        self.0.decide(req, jev_body, jev_parse).await
    }
    fn model(&self) -> &str {
        &self.0.info.id
    }
    fn audit_route(&self) -> &'static str {
        "typesafe systemone"
    }
    fn host(&self) -> Option<String> {
        self.0.host()
    }
}

/// The `/v1/systemone` body: `state`, `model` and `questions` keyed by id.
pub fn jev_body(req: &DecisionRequest) -> Value {
    let state = match &req.state {
        State::Text(t) => json!(t),
        State::Json(v) => v.clone(),
        State::Texts(ts) => json!(ts),
    };
    let mut questions = Map::new();
    for q in &req.questions {
        let v = match &q.kind {
            QuestionKind::Choice { options } => {
                let criteria: Map<String, Value> =
                    options.iter().map(|(n, m)| (n.clone(), json!(m))).collect();
                json!({"type": "choice", "instructions": q.instructions, "criteria": criteria})
            }
            QuestionKind::Score { levels } => {
                json!({"type": "score", "instructions": q.instructions, "criteria": levels})
            }
            QuestionKind::YesNo => json!({"type": "noul", "instructions": q.instructions}),
        };
        questions.insert(q.id.clone(), v);
    }
    json!({"model": req.model, "state": state, "questions": questions})
}

/// A `/v1/systemone` response: `answers` keyed by question id, `model`,
/// `usage`. A question with no answer, or a `refusal` one, is a refusal.
pub fn jev_parse(req: &DecisionRequest, v: &Value) -> Result<Parsed, ProviderError> {
    let answers = v
        .get("answers")
        .and_then(Value::as_object)
        .ok_or_else(|| ProviderError::Transport("the decision response has no answers".into()))?;
    let mut out = Vec::new();
    for q in &req.questions {
        let kind = match answers.get(&q.id) {
            None => AnswerKind::Refusal,
            Some(a) => match a["type"].as_str().unwrap_or_default() {
                "refusal" => AnswerKind::Refusal,
                "choice" => AnswerKind::Choice {
                    choice: choice_of(q, a)?,
                    probabilities: a["probabilities"]
                        .as_object()
                        .map(|m| {
                            m.iter()
                                .filter(|(k, _)| is_option(q, k))
                                .filter_map(|(k, p)| Some((k.clone(), p01(p)?)))
                                .collect()
                        })
                        .unwrap_or_default(),
                    confidence: p01(&a["confidence"]),
                },
                "score" => {
                    let score = f32_of(&a["score"]).ok_or_else(|| bad_answer(&q.id, "no score"))?;
                    let (index, level) = level_of(q, score)?;
                    let QuestionKind::Score { levels } = &q.kind else {
                        unreachable!("level_of checked the kind")
                    };
                    let probabilities = a["probabilities"]
                        .as_object()
                        .map(|m| {
                            m.iter()
                                .filter_map(|(k, p)| {
                                    let i: usize = k.parse().ok()?;
                                    Some((levels.get(i)?.clone(), p01(p)?))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    AnswerKind::Score {
                        score,
                        index,
                        level,
                        probabilities,
                        confidence: p01(&a["confidence"]),
                    }
                }
                "noul" => {
                    if q.kind != QuestionKind::YesNo {
                        return Err(bad_answer(
                            &q.id,
                            "a yes or no for a question that is not one",
                        ));
                    }
                    AnswerKind::YesNo {
                        probability: p01(&a["noul"])
                            .ok_or_else(|| bad_answer(&q.id, "no probability"))?,
                    }
                }
                // A type this client does not know: that question is
                // unanswered, the others stand.
                _ => AnswerKind::Refusal,
            },
        };
        out.push(Answer {
            id: q.id.clone(),
            kind,
        });
    }
    let usage = v.get("usage");
    Ok(Parsed {
        model: served_model(v),
        answers: out,
        input_tokens: usage.and_then(|u| usage_of(u, "input_tokens", "inputTokens")),
        output_tokens: usage.and_then(|u| usage_of(u, "output_tokens", "outputTokens")),
    })
}

// ------------------------------------------------------------------ OpenAI

/// OpenAI Decisions over `POST <base>/decisions` (`<base>` is the API root
/// with `/v1`, as for Chat Completions).
#[derive(Debug)]
pub struct OpenaiDecisionsClient(Wire);

impl OpenaiDecisionsClient {
    /// A client for `info` at `base_url` (`https://api.openai.com/v1`) with
    /// `api_key`, the host pinned ([`crate::pin::check_decision_host`]).
    pub fn new(
        info: DecisionInfo,
        api_key: impl Into<String>,
        base_url: &str,
        allow: &UserEgressAllow,
    ) -> Result<Self, ProviderError> {
        Wire::new(
            info,
            DecisionApi::Decisions,
            api_key.into(),
            base_url,
            allow,
        )
        .map(Self)
    }

    /// The catalog row's endpoint and its key read through `env`.
    pub fn from_catalog(
        info: &DecisionInfo,
        env: &dyn Fn(&str) -> Option<String>,
        allow: &UserEgressAllow,
    ) -> Result<Self, ProviderError> {
        Wire::from_catalog(info, DecisionApi::Decisions, env, allow).map(Self)
    }

    pub fn with_deadline(mut self, d: Duration) -> Self {
        self.0.deadline = d;
        self
    }

    pub fn deadline(&self) -> Duration {
        self.0.deadline
    }
}

#[async_trait::async_trait]
impl DecisionModel for OpenaiDecisionsClient {
    async fn decide(&self, req: &DecisionRequest) -> Result<DecisionResponse, ProviderError> {
        self.0.decide(req, openai_body, openai_parse).await
    }
    fn model(&self) -> &str {
        &self.0.info.id
    }
    fn audit_route(&self) -> &'static str {
        "openai decisions"
    }
    fn host(&self) -> Option<String> {
        self.0.host()
    }
}

/// The `/v1/decisions` body: `model`, `input` (text, or one user message
/// of `input_text` parts) and `questions` as an array with `name`. A JSON
/// state is sent as its text. A level has no separate meaning in the
/// shared shape, so its description repeats its label.
pub fn openai_body(req: &DecisionRequest) -> Value {
    let text_part = |t: &str| json!({"type": "input_text", "text": t});
    let input = match &req.state {
        State::Text(t) => json!(t),
        State::Json(v) => json!(v.to_string()),
        State::Texts(ts) => json!([{
            "role": "user",
            "content": ts.iter().map(|t| text_part(t)).collect::<Vec<_>>(),
        }]),
    };
    let questions: Vec<Value> = req
        .questions
        .iter()
        .map(|q| match &q.kind {
            QuestionKind::Choice { options } => json!({
                "type": "choice", "name": q.id, "instructions": q.instructions,
                "choices": options
                    .iter()
                    .map(|(n, m)| json!({"value": n, "description": m}))
                    .collect::<Vec<_>>(),
            }),
            QuestionKind::Score { levels } => json!({
                "type": "score", "name": q.id, "instructions": q.instructions,
                "levels": levels
                    .iter()
                    .map(|l| json!({"label": l, "description": l}))
                    .collect::<Vec<_>>(),
            }),
            QuestionKind::YesNo => {
                json!({"type": "predicate", "name": q.id, "instructions": q.instructions})
            }
        })
        .collect();
    json!({"model": req.model, "input": input, "questions": questions})
}

/// A `/v1/decisions` response: an `answers` array, each with `type` and
/// `name`. A question with no answer is a refusal. Usage is read when the
/// response carries it (`usage.input_tokens`); the guide shows none.
pub fn openai_parse(req: &DecisionRequest, v: &Value) -> Result<Parsed, ProviderError> {
    let answers = v
        .get("answers")
        .and_then(Value::as_array)
        .ok_or_else(|| ProviderError::Transport("the decision response has no answers".into()))?;
    let probs = |a: &Value, key: &dyn Fn(&Value) -> Option<String>| -> Vec<(String, f32)> {
        a["probabilities"]
            .as_array()
            .map(|ps| {
                ps.iter()
                    .filter_map(|p| Some((key(p)?, p01(&p["probability"])?)))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    for q in &req.questions {
        let found = answers
            .iter()
            .find(|a| a["name"].as_str() == Some(q.id.as_str()));
        let kind = match found {
            None => AnswerKind::Refusal,
            Some(a) => match a["type"].as_str().unwrap_or_default() {
                "refusal" => AnswerKind::Refusal,
                "choice" => AnswerKind::Choice {
                    choice: choice_of(q, a)?,
                    probabilities: probs(a, &|p| {
                        p["value"]
                            .as_str()
                            .filter(|v| is_option(q, v))
                            .map(str::to_string)
                    }),
                    confidence: p01(&a["confidence"]),
                },
                "score" => {
                    let score = f32_of(&a["score"]).ok_or_else(|| bad_answer(&q.id, "no score"))?;
                    let (index, level) = level_of(q, score)?;
                    AnswerKind::Score {
                        score,
                        index,
                        level,
                        probabilities: probs(a, &|p| {
                            p["label"]
                                .as_str()
                                .filter(|l| is_level(q, l))
                                .map(str::to_string)
                        }),
                        confidence: p01(&a["confidence"]),
                    }
                }
                "predicate" => {
                    if q.kind != QuestionKind::YesNo {
                        return Err(bad_answer(
                            &q.id,
                            "a yes or no for a question that is not one",
                        ));
                    }
                    AnswerKind::YesNo {
                        probability: p01(&a["probability"])
                            .ok_or_else(|| bad_answer(&q.id, "no probability"))?,
                    }
                }
                // A type this client does not know: that question is
                // unanswered, the others stand.
                _ => AnswerKind::Refusal,
            },
        };
        out.push(Answer {
            id: q.id.clone(),
            kind,
        });
    }
    let usage = v.get("usage");
    Ok(Parsed {
        model: served_model(v),
        answers: out,
        input_tokens: usage.and_then(|u| usage_of(u, "input_tokens", "inputTokens")),
        output_tokens: usage.and_then(|u| usage_of(u, "output_tokens", "outputTokens")),
    })
}

/// The client for a catalog decision row, by its `api`.
pub fn decision_client(
    info: &DecisionInfo,
    env: &dyn Fn(&str) -> Option<String>,
    allow: &UserEgressAllow,
) -> Result<Box<dyn DecisionModel>, ProviderError> {
    Ok(match info.api {
        DecisionApi::Systemone => Box::new(JevClient::from_catalog(info, env, allow)?),
        DecisionApi::Decisions => Box::new(OpenaiDecisionsClient::from_catalog(info, env, allow)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(id: &str, kind: QuestionKind) -> Question {
        Question {
            id: id.into(),
            kind,
            instructions: "judge it".into(),
        }
    }

    #[test]
    fn a_bad_request_is_refused_before_sending() {
        let req = |questions| DecisionRequest {
            model: "jev-latest".into(),
            state: State::Text("x".into()),
            questions,
        };
        assert!(check_request(&req(vec![])).is_err());
        assert!(
            check_request(&req(vec![
                q("a", QuestionKind::YesNo),
                q("a", QuestionKind::YesNo)
            ]))
            .is_err()
        );
        assert!(
            check_request(&req(vec![q(
                "s",
                QuestionKind::Score {
                    levels: vec!["only".into()]
                }
            )]))
            .is_err()
        );
        assert!(check_request(&req(vec![q("a", QuestionKind::YesNo)])).is_ok());
    }

    #[test]
    fn a_json_state_is_scrubbed_in_its_strings() {
        let key = format!("ghp_{}", "Q".repeat(36));
        let s = State::Json(json!({"file": format!("token = {key}"), "n": 3}));
        let State::Json(v) = s.scrubbed() else {
            panic!()
        };
        assert!(!v.to_string().contains(&key), "{v}");
        assert_eq!(v["n"], 3);
    }
}
