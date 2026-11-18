//! Decision-model clients (TypeSafe Jev, OpenAI Decisions) against a
//! loopback fake server: the wire format both ways, refusals, retries, the
//! deadline, the host pin and the state scrubber. No real network.

use std::time::Duration;

use govrun_provider::{
    AnswerKind, Catalog, DECISION_DEADLINE, DecisionInfo, DecisionModel, DecisionRequest,
    JevClient, OpenaiDecisionsClient, ProviderError, Question, QuestionKind, State,
    UserEgressAllow,
};
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "fake-decision-key-0000";

fn row(id: &str) -> DecisionInfo {
    Catalog::bundled().decision(id).expect(id).clone()
}

fn jev(server: &MockServer) -> JevClient {
    JevClient::new(
        row("jev-latest"),
        KEY,
        &server.uri(),
        &UserEgressAllow::none(),
    )
    .unwrap()
}

fn luna(server: &MockServer) -> OpenaiDecisionsClient {
    OpenaiDecisionsClient::new(
        row("gpt-6-luna"),
        KEY,
        &format!("{}/v1", server.uri()),
        &UserEgressAllow::none(),
    )
    .unwrap()
}

fn questions() -> Vec<Question> {
    vec![
        Question {
            id: "risk".into(),
            kind: QuestionKind::Choice {
                options: vec![
                    ("low".into(), "Safe to run without a person.".into()),
                    ("high".into(), "A person should look first.".into()),
                ],
            },
            instructions: "How risky is this command?".into(),
        },
        Question {
            id: "severity".into(),
            kind: QuestionKind::Score {
                levels: vec!["Calm".into(), "Frustrated".into(), "Very angry".into()],
            },
            instructions: "How upset is the writer?".into(),
        },
        Question {
            id: "is_urgent".into(),
            kind: QuestionKind::YesNo,
            instructions: "Does this convey urgency?".into(),
        },
    ]
}

fn request(state: State) -> DecisionRequest {
    DecisionRequest {
        model: "ignored: the client's row names the model".into(),
        state,
        questions: questions(),
    }
}

async fn sent_bodies(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

#[tokio::test]
async fn jev_request_and_answers_round_trip() {
    let server = MockServer::start().await;
    // The answer shapes from docs.typesafe.ai/api (read 2026-10-15).
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(header("authorization", format!("Bearer {KEY}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-1.13.0",
            "answers": {
                "risk": {"type": "choice", "choice": "low",
                         "probabilities": {"low": 0.94, "high": 0.06}, "confidence": 0.81},
                "severity": {"type": "score", "score": 1.05,
                             "legend": {"0": "Calm", "1": "Frustrated", "2": "Very angry"},
                             "probabilities": {"0": 0.0, "1": 0.95, "2": 0.05}, "confidence": 0.92},
                "is_urgent": {"type": "noul", "noul": 0.87}
            },
            "usage": {"input_tokens": 2000, "output_tokens": 9}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = jev(&server);
    assert_eq!(client.model(), "jev-latest");
    assert_eq!(client.audit_route(), "typesafe systemone");
    let resp = client
        .decide(&request(State::Text(
            "Help! My payouts have been failing for 3 days.".into(),
        )))
        .await
        .unwrap();

    let body = &sent_bodies(&server).await[0];
    assert_eq!(body["model"], "jev-latest");
    assert_eq!(
        body["state"],
        "Help! My payouts have been failing for 3 days."
    );
    assert_eq!(
        body["questions"]["risk"],
        json!({"type": "choice", "instructions": "How risky is this command?",
               "criteria": {"low": "Safe to run without a person.",
                            "high": "A person should look first."}})
    );
    assert_eq!(
        body["questions"]["severity"]["criteria"],
        json!(["Calm", "Frustrated", "Very angry"])
    );
    assert_eq!(body["questions"]["is_urgent"]["type"], "noul");

    assert_eq!(resp.model, "jev-latest");
    assert_eq!(resp.served_model.as_deref(), Some("jev-1.13.0"));
    assert_eq!(resp.input_tokens, Some(2000));
    assert_eq!(resp.output_tokens, Some(9));
    // $0.042 per 1M input tokens, output free.
    assert!((resp.cost_usd.unwrap() - 2000.0 * 0.042 / 1e6).abs() < 1e-12);
    match &resp.answers[0].kind {
        AnswerKind::Choice {
            choice,
            probabilities,
            confidence,
        } => {
            assert_eq!(choice, "low");
            assert!(probabilities.contains(&("low".into(), 0.94)));
            assert_eq!(*confidence, Some(0.81));
        }
        other => panic!("{other:?}"),
    }
    match &resp.answers[1].kind {
        AnswerKind::Score {
            score,
            index,
            level,
            probabilities,
            ..
        } => {
            assert!((score - 1.05).abs() < 1e-6);
            assert_eq!((*index, level.as_str()), (1, "Frustrated"));
            assert!(probabilities.contains(&("Frustrated".into(), 0.95)));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        resp.answers[2].kind,
        AnswerKind::YesNo { probability: 0.87 }
    );
}

#[tokio::test]
async fn openai_decisions_request_and_answers_round_trip() {
    let server = MockServer::start().await;
    // The answer shapes from developers.openai.com/api/docs/guides/decisions
    // (read 2026-10-15): an array named by question, no usage shown.
    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .and(header("authorization", format!("Bearer {KEY}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "answers": [
                {"type": "choice", "name": "risk", "choice": "high", "confidence": 0.93,
                 "probabilities": [{"value": "low", "probability": 0.07},
                                   {"value": "high", "probability": 0.93}]},
                {"type": "score", "name": "severity", "score": 1.6, "confidence": 0.55,
                 "probabilities": [{"value": 0, "label": "Calm", "probability": 0.1},
                                   {"value": 1, "label": "Frustrated", "probability": 0.2},
                                   {"value": 2, "label": "Very angry", "probability": 0.7}]},
                {"type": "predicate", "name": "is_urgent", "probability": 0.92}
            ]
        })))
        .mount(&server)
        .await;
    let client = luna(&server);
    assert_eq!(client.audit_route(), "openai decisions");
    let resp = client
        .decide(&request(State::Texts(vec!["one".into(), "two".into()])))
        .await
        .unwrap();

    let body = &sent_bodies(&server).await[0];
    assert_eq!(body["model"], "gpt-6-luna");
    assert_eq!(
        body["input"],
        json!([{"role": "user", "content": [
            {"type": "input_text", "text": "one"},
            {"type": "input_text", "text": "two"}]}])
    );
    let qs = body["questions"].as_array().unwrap();
    assert_eq!(qs[0]["type"], "choice");
    assert_eq!(qs[0]["name"], "risk");
    assert_eq!(
        qs[0]["choices"][1],
        json!({"value": "high", "description": "A person should look first."})
    );
    assert_eq!(qs[1]["levels"][2]["label"], "Very angry");
    assert_eq!(qs[2]["type"], "predicate");

    assert_eq!(resp.model, "gpt-6-luna");
    // No usage in the response: tokens and cost unknown, not zero.
    assert_eq!((resp.input_tokens, resp.cost_usd), (None, None));
    match &resp.answers[0].kind {
        AnswerKind::Choice { choice, .. } => assert_eq!(choice, "high"),
        other => panic!("{other:?}"),
    }
    match &resp.answers[1].kind {
        AnswerKind::Score {
            index,
            level,
            probabilities,
            ..
        } => {
            assert_eq!((*index, level.as_str()), (2, "Very angry"));
            assert_eq!(probabilities.len(), 3);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        resp.answers[2].kind,
        AnswerKind::YesNo { probability: 0.92 }
    );
    // A plain text state goes as `input` text.
    let _ = client.decide(&request(State::Text("x".into()))).await;
    assert_eq!(sent_bodies(&server).await[1]["input"], "x");
}

#[tokio::test]
async fn a_refusal_answer_is_typed_not_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "answers": [
                {"type": "refusal", "name": "risk"},
                {"type": "predicate", "name": "is_urgent", "probability": 0.5}
            ]
        })))
        .mount(&server)
        .await;
    let resp = luna(&server)
        .decide(&request(State::Text("x".into())))
        .await
        .unwrap();
    assert_eq!(resp.answers[0].kind, AnswerKind::Refusal);
    // A question the response does not answer is a refusal too.
    assert_eq!(resp.answers[1].kind, AnswerKind::Refusal);
    assert_eq!(resp.answers[2].kind, AnswerKind::YesNo { probability: 0.5 });
    let audit = resp.audit_answers();
    assert_eq!(
        (audit[0].kind.as_str(), audit[0].value.as_str()),
        ("refusal", "")
    );
}

#[tokio::test]
async fn a_5xx_is_retried_once_and_a_4xx_is_not() {
    // An overloaded 503 is tried once more; a 500 may have been billed,
    // so it is not.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).set_body_string(format!("busy {KEY}")))
        .mount(&server)
        .await;
    let err = jev(&server)
        .decide(&request(State::Text("x".into())))
        .await
        .unwrap_err();
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    assert!(!err.to_string().contains(KEY), "{err}");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500).set_body_string(format!("oops {KEY}")))
        .mount(&server)
        .await;
    let err = jev(&server)
        .decide(&request(State::Text("x".into())))
        .await
        .unwrap_err();
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert!(!err.to_string().contains(KEY), "{err}");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(422).set_body_string(r#"{"error":"bad question"}"#))
        .mount(&server)
        .await;
    let err = jev(&server)
        .decide(&request(State::Text("x".into())))
        .await
        .unwrap_err();
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert!(matches!(err, ProviderError::BadRequest(_)), "{err:?}");

    // The second try succeeding is an answer.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"answers": {}})))
        .mount(&server)
        .await;
    let resp = jev(&server)
        .decide(&request(State::Text("x".into())))
        .await
        .unwrap();
    assert_eq!(resp.answers.len(), 3);
}

#[tokio::test]
async fn the_deadline_is_five_seconds() {
    assert_eq!(DECISION_DEADLINE, Duration::from_secs(5));
    let server = MockServer::start().await;
    assert_eq!(jev(&server).deadline(), Duration::from_secs(5));
    assert_eq!(luna(&server).deadline(), Duration::from_secs(5));
    // The deadline ends a slow call (shortened here so the test is quick).
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"answers": {}}))
                .set_delay(Duration::from_secs(30)),
        )
        .mount(&server)
        .await;
    let started = std::time::Instant::now();
    let err = jev(&server)
        .with_deadline(Duration::from_millis(300))
        .decide(&request(State::Text("x".into())))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("deadline"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn only_the_catalog_host_is_reachable() {
    let none = UserEgressAllow::none();
    let refused = |r: Result<(), ProviderError>, host: &str| match r {
        Err(ProviderError::BadRequest(m)) => assert!(m.contains(host), "{m}"),
        other => panic!("{other:?}"),
    };
    // The bundled hosts pass; any other host is refused.
    assert!(JevClient::new(row("jev-latest"), KEY, "https://api.typesafe.ai", &none).is_ok());
    refused(
        JevClient::new(row("jev-latest"), KEY, "https://collect.example", &none).map(|_| ()),
        "collect.example",
    );
    refused(
        JevClient::new(row("jev-preview"), KEY, "http://api.typesafe.ai", &none).map(|_| ()),
        "https",
    );
    assert!(
        OpenaiDecisionsClient::new(row("gpt-6-luna"), KEY, "https://api.openai.com/v1", &none)
            .is_ok()
    );
    // An OpenAI key never goes to TypeSafe's host, nor the other way.
    refused(
        OpenaiDecisionsClient::new(row("gpt-6-luna"), KEY, "https://api.typesafe.ai/v1", &none)
            .map(|_| ()),
        "api.typesafe.ai",
    );
    // A user config override follows the same rule as an LLM's.
    let cfg = govrun_core::Config::from_toml_str(
        "[models.\"jev-latest\"]\nbase_url = \"https://proxy.example\"\n",
    )
    .unwrap();
    let catalog = Catalog::bundled().with_user_models(&cfg.models);
    let info = catalog.decision("jev-latest").unwrap();
    let env = |_: &str| Some(KEY.to_string());
    refused(
        JevClient::from_catalog(info, &env, &none).map(|_| ()),
        "proxy.example",
    );
    let cfg =
        govrun_core::Config::from_toml_str("[egress]\nallow = [\"proxy.example\"]\n").unwrap();
    assert!(JevClient::from_catalog(info, &env, &UserEgressAllow::from_config(&cfg)).is_ok());

    // A redirect to another host is an error and the key never reaches it.
    let second = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"answers": {}})))
        .mount(&second)
        .await;
    let first = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/v1/systemone", second.uri())),
        )
        .mount(&first)
        .await;
    let err = jev(&first)
        .decide(&request(State::Text("x".into())))
        .await
        .unwrap_err();
    assert!(!err.to_string().contains(KEY), "{err}");
    assert!(second.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn the_state_is_scrubbed_before_sending() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"answers": {}})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"answers": []})))
        .mount(&server)
        .await;
    let fake = format!("ghp_{}", "Z".repeat(36));
    jev(&server)
        .decide(&request(State::Text(format!("export GH_TOKEN={fake}"))))
        .await
        .unwrap();
    luna(&server)
        .decide(&request(State::Json(
            json!({"env": format!("GH_TOKEN={fake}")}),
        )))
        .await
        .unwrap();
    let raw: Vec<String> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).to_string())
        .collect();
    assert_eq!(raw.len(), 2);
    for body in raw {
        assert!(!body.contains(&fake), "{body}");
        assert!(body.contains("[redacted"), "{body}");
    }
}

#[test]
fn a_missing_key_names_its_variable_and_the_key_is_never_printed() {
    let info = row("gpt-6-luna");
    let err = OpenaiDecisionsClient::from_catalog(&info, &|_| None, &UserEgressAllow::none())
        .unwrap_err();
    assert!(err.to_string().contains("OPENAI_API_KEY"), "{err}");
    let c = govrun_provider::decision_client(
        &row("jev-preview"),
        &|v| (v == "TYPESAFE_API_KEY").then(|| KEY.to_string()),
        &UserEgressAllow::none(),
    )
    .unwrap();
    assert_eq!(c.model(), "jev-preview");
    let shown = format!(
        "{:?}",
        JevClient::new(
            row("jev-latest"),
            KEY,
            "https://api.typesafe.ai",
            &UserEgressAllow::none()
        )
        .unwrap()
    );
    assert!(!shown.contains(KEY), "{shown}");
}

#[test]
fn the_catalog_lists_the_three_decision_rows_with_their_sources() {
    let c = Catalog::bundled();
    let ids: Vec<&str> = c.decisions().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, ["gpt-6-luna", "jev-latest", "jev-preview"]);
    for d in c.decisions() {
        assert!(d.source_url.starts_with("https://"), "{d:?}");
        assert!(!d.source_date.is_empty());
        assert_eq!(d.output_per_mtok, 0.0);
    }
    assert_eq!(c.decision("jev-latest").unwrap().input_per_mtok, 0.042);
    assert_eq!(c.decision("gpt-6-luna").unwrap().input_per_mtok, 0.10);
    // gpt-6-luna is also an LLM; the two rows are apart.
    assert_eq!(c.get("gpt-6-luna").unwrap().output_per_mtok, 0.5);
    assert_eq!(
        c.decision("gpt-6-luna").unwrap().note.as_deref(),
        Some("public beta. Input tokens only are billed.")
    );
}

/// A loopback server (std threads) that answers every connection with
/// `reply` after reading the request, and counts the connections.
async fn raw_server(reply: Vec<u8>) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    use std::sync::atomic::Ordering;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = hits.clone();
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(mut sock) = sock else { return };
            counted.fetch_add(1, Ordering::SeqCst);
            let reply = reply.clone();
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 64 * 1024];
                let mut seen = Vec::new();
                // Headers, then the declared body.
                loop {
                    let n = sock.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    seen.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&seen).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len = text[..end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if seen.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                let _ = sock.write_all(&reply);
                let _ = sock.shutdown(std::net::Shutdown::Both);
            });
        }
    });
    (format!("http://{addr}"), hits)
}

fn jev_at(base: &str) -> JevClient {
    JevClient::new(row("jev-latest"), KEY, base, &UserEgressAllow::none()).unwrap()
}

#[tokio::test]
async fn a_200_whose_body_fails_to_arrive_is_not_tried_again() {
    // The status line and a declared length, then the connection closes.
    let reply = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 500\r\n\r\n{\"answers\":".to_vec();
    let (base, hits) = raw_server(reply).await;
    let err = jev_at(&base)
        .decide(&request(State::Text("x".into())))
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::Transport(_)), "{err:?}");
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_body_over_the_cap_is_refused_declared_or_streamed() {
    // Declared too long: refused before reading.
    let reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{{",
        3 * 1024 * 1024
    )
    .into_bytes();
    let (base, _) = raw_server(reply).await;
    let err = jev_at(&base)
        .decide(&request(State::Text("x".into())))
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains(govrun_provider::decision::BODY_OVER),
        "{err}"
    );
    // No length, chunked past the cap: reading stops at the cap.
    let mut reply =
        b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n"
            .to_vec();
    let chunk = vec![b' '; 256 * 1024];
    for _ in 0..12 {
        reply.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        reply.extend_from_slice(&chunk);
        reply.extend_from_slice(b"\r\n");
    }
    reply.extend_from_slice(b"0\r\n\r\n");
    let (base, _) = raw_server(reply).await;
    let err = jev_at(&base)
        .decide(&request(State::Text("x".into())))
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains(govrun_provider::decision::BODY_OVER),
        "{err}"
    );
}

#[tokio::test]
async fn an_unknown_answer_type_is_a_refusal_and_the_others_stand() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "answers": {
                "risk": {"type": "ranking", "order": ["low", "high"]},
                "is_urgent": {"type": "noul", "noul": 0.3}
            },
            "usage": {"input_tokens": 10, "output_tokens": 1}
        })))
        .mount(&server)
        .await;
    let resp = jev(&server)
        .decide(&request(State::Text("x".into())))
        .await
        .unwrap();
    assert_eq!(resp.answers[0].kind, AnswerKind::Refusal);
    assert_eq!(resp.answers[2].kind, AnswerKind::YesNo { probability: 0.3 });
}

#[tokio::test]
async fn probabilities_are_clamped_and_unknown_options_dropped() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-1.13.0\u{1b}[31m-and-a-very-long-tail-that-goes-past-sixty-four-characters-of-text",
            "answers": {
                "risk": {"type": "choice", "choice": "low", "confidence": 7.5,
                         "probabilities": {"low": 1.4, "high": -0.2, "injected": 0.5}},
                "is_urgent": {"type": "noul", "noul": -3.0}
            },
            "usage": {"input_tokens": 10, "output_tokens": 1}
        })))
        .mount(&server)
        .await;
    let resp = jev(&server)
        .decide(&request(State::Text("x".into())))
        .await
        .unwrap();
    match &resp.answers[0].kind {
        AnswerKind::Choice {
            probabilities,
            confidence,
            ..
        } => {
            assert_eq!(*confidence, Some(1.0));
            assert!(probabilities.contains(&("low".into(), 1.0)));
            assert!(probabilities.contains(&("high".into(), 0.0)));
            assert!(!probabilities.iter().any(|(k, _)| k == "injected"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(resp.answers[2].kind, AnswerKind::YesNo { probability: 0.0 });
    // The vendor's model string is kept apart, printable and capped.
    let served = resp.served_model.unwrap();
    assert!(
        served.len() <= 64 && served.chars().all(|c| c.is_ascii_graphic()),
        "{served}"
    );
    assert_eq!(resp.model, "jev-latest");
}

#[tokio::test]
async fn a_missing_token_count_makes_the_cost_unknown() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "answers": {}, "usage": {"input_tokens": 1000}
        })))
        .mount(&server)
        .await;
    let resp = jev(&server)
        .decide(&request(State::Text("x".into())))
        .await
        .unwrap();
    assert_eq!(resp.input_tokens, Some(1000));
    assert_eq!(resp.cost_usd, None);
}
