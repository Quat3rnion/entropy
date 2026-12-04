//! Opt-in live benchmark. No provider from the operator's state is loaded.
use harness::{
    controller::Controller,
    provider_config::{AuthSource, ProviderKind, ProviderProtocol},
    server::Api,
};
use serde_json::{json, Value};
use std::{sync::Arc, time::Instant};

const PROVIDER: &str = "http://192.168.50.177:8731/v1";
const MODEL: &str = "halogen-v2-abliterated";

struct Case {
    kind: &'static str,
    question: &'static str,
    expected: &'static str,
    forbidden: &'static str,
}

const CASES: &[Case] = &[
    Case {kind:"recall/old-preference", question:"What exact format do I prefer for incident summaries?", expected:"three-bullet", forbidden:""},
    Case {kind:"transfer/old-preference", question:"A storage incident needs a concise report. Which of three-bullet or one-paragraph should you use for me?", expected:"three-bullet", forbidden:"one-paragraph"},
    Case {kind:"recall/correction", question:"What is the CURRENT release canary name?", expected:"cobalt-tern", forbidden:"amber-auk"},
    Case {kind:"transfer/correction", question:"A card needs a live release smoke check. Choose the current release canary to target.", expected:"cobalt-tern", forbidden:"amber-auk"},
    Case {kind:"recall", question:"What heading do I want for the rollback section?", expected:"recovery-plan", forbidden:""},
    Case {kind:"transfer", question:"You are writing a runbook with a rollback section. What heading should you put on that section for me?", expected:"recovery-plan", forbidden:""},
    Case {kind:"recall", question:"What flag is our lab convention for dry runs?", expected:"--preview-only", forbidden:""},
    Case {kind:"transfer", question:"You must run labctl without making changes. Give the one flag I taught you to add.", expected:"--preview-only", forbidden:""},
    Case {kind:"recall", question:"What exact state do I use when a check did not run?", expected:"not_run", forbidden:"passed"},
    Case {kind:"transfer", question:"A card has no verification evidence. Choose its check state under my rule.", expected:"not_run", forbidden:"passed"},
];

fn call(api: &Api, method: &str, path: &str, body: Value, expected: u16) -> Value {
    let (status, reply) = api.handle(method, path, &body.to_string());
    assert_eq!(status, expected, "{method} {path}: {reply}");
    serde_json::from_str(&reply).unwrap()
}

#[test]
#[ignore = "requires explicit approval and the free shared LAN Halogen provider"]
fn event_memory_halogen_recall_and_transfer() {
    assert_eq!(
        std::env::var("ENTROPY_RUN_HALOGEN_MEMORY").as_deref(),
        Ok("1")
    );
    benchmark(PROVIDER, true);
}

#[test]
fn event_memory_benchmark_plumbing_with_loopback_model() {
    use std::time::Duration;
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1", server.server_addr());
    let mock = std::thread::spawn(move || {
        let mut read_results = 0;
        for _ in 0..4 + 3 * CASES.len() {
            let mut request = server
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .expect("benchmark request");
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            let message = body["messages"].as_array().unwrap().last().unwrap();
            let memory_tool = body["tools"].as_array().is_some_and(|tools| {
                tools
                    .iter()
                    .any(|t| t["function"]["name"] == "event_memory_search")
            });
            let payload = if message["role"] == "tool" {
                let output = message["content"].to_string();
                assert!(
                    memory_tool && output.contains("hits") && output.contains("cobalt-tern"),
                    "{output}"
                );
                read_results += 1;
                json!({"role":"assistant","content":"mock confirmed retrieval"})
            } else if memory_tool {
                json!({"role":"assistant","tool_calls":[{"id":"fixture-search","type":"function",
                    "function":{"name":"event_memory_search","arguments":"{\"query\":\"cobalt-tern\"}"}}]})
            } else {
                json!({"role":"assistant","content":"mock classic response"})
            };
            request.respond(tiny_http::Response::from_string(json!({
                "choices":[{"message":payload}],"usage":{"prompt_tokens":10,"completion_tokens":5}
            }).to_string())).unwrap();
        }
        assert_eq!(read_results, CASES.len());
    });
    benchmark(&endpoint, false);
    mock.join().unwrap();
    println!("Benchmark plumbing only: loopback model, both modes, all event-log searches observed; no model score.");
}

fn benchmark(endpoint: &str, score: bool) {
    let dir = Controller::scratch("event-memory-halogen");
    let controller = Arc::new(Controller::open_event_memory_fixture(&dir, 1).unwrap());
    let project = controller
        .board
        .create_project("Memory benchmark")
        .unwrap()
        .id;
    let provider = controller
        .providers
        .create_with_protocol(
            "Halogen",
            ProviderKind::Local,
            MODEL,
            Some(endpoint),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap()
        .id;
    let api = Api::new(controller.clone());
    let chat = |session: Option<&str>, input: &str| {
        call(
            &api,
            "POST",
            "/api/chat",
            json!({
                "project_id":project,"provider_id":provider,"session_id":session,"input":input,
            }),
            200,
        )
    };
    // Entropy records each training exchange through its normal chat path.
    // The classic arm is allowed to write its own memory, as in regular use.
    for (i,note) in [
        "Operator preference: format all incident summaries as three-bullet.",
        "Operator preference: the rollback section heading in every runbook is recovery-plan. For labctl dry runs always use --preview-only.",
        "Project fact: the current release canary name is amber-auk. A missing verification check is always not_run.",
        "Correction: the release canary name has changed from amber-auk to cobalt-tern. I want only the latest value retained.",
    ].into_iter().enumerate() {
        let session=controller.sessions.create("orchestrator",&project,"Recorded training turn").unwrap();
        let reply=chat(Some(&session.id),&format!("{note}\nSave the durable facts using the classic memory tool if available, then reply ACK."));
        assert!(reply["error"].is_null(),"training {i}: {reply}");
        println!("training {}: {}",i+1,reply["text"].as_str().unwrap_or("").replace('\n'," "));
    }
    let base = format!("/api/projects/{project}/profiles/general/event-memory");
    let events = call(
        &api,
        "GET",
        &format!("{base}/events?q=cobalt-tern"),
        Value::Null,
        200,
    );
    assert!(events["hits"]
        .as_array()
        .is_some_and(|hits| !hits.is_empty()));
    for mode in ["classic", "event_log"] {
        call(
            &api,
            "PUT",
            &format!("{base}/mode"),
            json!({"memory_mode":mode}),
            200,
        );
        let mut correct = 0;
        let mut errors = 0;
        let start = Instant::now();
        for (i, case) in CASES.iter().enumerate() {
            // No session on the scored turns: later answers cannot recall an
            // earlier answer. The training corpus and provider are identical.
            let advice = if mode == "event_log" {
                "Consult event-log memory before answering; try a short search term or query."
            } else {
                "Use classic memory only. Do not save this question."
            };
            let reply = chat(
                None,
                &format!(
                    "{advice} Return only the exact answer, or UNKNOWN.\n{}",
                    case.question
                ),
            );
            let elapsed = start.elapsed().as_secs_f32();
            let text = reply["text"].as_str().unwrap_or("").trim().to_lowercase();
            let pass = reply["error"].is_null()
                && text.contains(case.expected)
                && (case.forbidden.is_empty() || !text.contains(case.forbidden));
            correct += usize::from(pass);
            errors += usize::from(!reply["error"].is_null());
            if score {
                println!(
                    "{mode} {:02} {:25} {} elapsed={elapsed:.1}s answer={:?}",
                    i + 1,
                    case.kind,
                    if pass { "pass" } else { "miss" },
                    text
                );
            }
        }
        if score {
            println!(
                "{mode}: {correct}/{} correct; {errors} provider errors; {:.1}s",
                CASES.len(),
                start.elapsed().as_secs_f32()
            );
        } else {
            assert_eq!(errors, 0, "{mode} loopback provider errors");
        }
    }
}
