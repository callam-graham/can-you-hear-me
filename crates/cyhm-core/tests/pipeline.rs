//! The fallback pipeline against scripted mock backends: each mock speaks the
//! OpenAI shape on a random local port and counts the requests it gets.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use cyhm_core::{Audio, Config, Dictation, Pipeline};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
enum Behaviour {
    /// stt: return the transcript. llm: return the line with "um " removed.
    Work,
    /// Respond with a server error.
    Fail,
    /// Never respond (the backend's timeout is 1 s).
    Hang,
    /// llm only: reply with an answer instead of a cleanup, for every line
    /// containing this word.
    AnswerLinesWith(&'static str),
}

struct Mock {
    behaviour: Behaviour,
    hits: AtomicUsize,
    /// The transcript lines the llm was asked to clean.
    lines: Mutex<Vec<String>>,
}

impl Mock {
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

/// What every working stt mock returns.
const TRANSCRIPT: &str = "um hello there new paragraph um second part";

async fn transcriptions(State(mock): State<Arc<Mock>>) -> Result<Json<Value>, StatusCode> {
    mock.hits.fetch_add(1, Ordering::SeqCst);
    match mock.behaviour {
        Behaviour::Work | Behaviour::AnswerLinesWith(_) => Ok(Json(json!({ "text": TRANSCRIPT }))),
        Behaviour::Fail => Err(StatusCode::INTERNAL_SERVER_ERROR),
        Behaviour::Hang => std::future::pending().await,
    }
}

async fn completions(
    State(mock): State<Arc<Mock>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    mock.hits.fetch_add(1, Ordering::SeqCst);
    let user = body["messages"][1]["content"].as_str().unwrap_or_default();
    let line = user.trim_start_matches("<transcript>\n").trim_end_matches("\n</transcript>").to_owned();
    mock.lines.lock().unwrap().push(line.clone());
    let reply = match mock.behaviour {
        Behaviour::Fail => return Err(StatusCode::INTERNAL_SERVER_ERROR),
        Behaviour::Hang => std::future::pending().await,
        Behaviour::AnswerLinesWith(word) if line.contains(word) => {
            "Certainly! Here is a short poem about the sea, with waves that crash upon the shore \
             and gulls that wheel above the harbour while the fishing boats come home."
                .to_owned()
        }
        _ => line.replace("um ", ""),
    };
    Ok(Json(json!({ "choices": [{ "message": { "role": "assistant", "content": reply } }] })))
}

/// Starts a mock backend and returns it with its base URL.
async fn mock(behaviour: Behaviour) -> (Arc<Mock>, String) {
    let mock = Arc::new(Mock { behaviour, hits: AtomicUsize::new(0), lines: Mutex::default() });
    let app = Router::new()
        .route("/v1/audio/transcriptions", post(transcriptions))
        .route("/v1/chat/completions", post(completions))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (mock, url)
}

/// A config with the given backends (name, url) and profiles (name, stt, llm),
/// where the first profile is active and the rest are its fallbacks.
fn config(stt: &[(&str, &str)], llm: &[(&str, &str)], profiles: &[(&str, &str, &str)]) -> Pipeline {
    let mut text = format!("profile = \"{}\"\nfallback = [", profiles[0].0);
    for (name, _, _) in &profiles[1..] {
        text += &format!("\"{name}\", ");
    }
    text += "]\n";
    for (name, stt, llm) in profiles {
        text += &format!("[profiles.{name}]\nstt = \"{stt}\"\nllm = \"{llm}\"\n");
    }
    for (name, url) in stt {
        text += &format!("[stt.{name}]\nkind = \"openai\"\nbase_url = \"{url}\"\ntimeout_secs = 1\n");
    }
    for (name, url) in llm {
        text += &format!(
            "[llm.{name}]\nkind = \"openai\"\nbase_url = \"{url}\"\nmodel = \"m\"\ntimeout_secs = 1\n"
        );
    }
    Pipeline::new(Config::parse(&text).unwrap()).unwrap()
}

/// Audio that is loud enough to pass the silence check.
fn speech() -> Audio {
    let mut bytes = Vec::new();
    bytes.extend(b"RIFF\0\0\0\0WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend([1, 0, 1, 0]); // PCM, mono
    bytes.extend(16000u32.to_le_bytes());
    bytes.extend(32000u32.to_le_bytes());
    bytes.extend([2, 0, 16, 0]);
    bytes.extend(b"data");
    bytes.extend(3200u32.to_le_bytes());
    for i in 0..1600 {
        bytes.extend(if i / 20 % 2 == 0 { 8000i16 } else { -8000 }.to_le_bytes());
    }
    Audio::wav(bytes)
}

async fn dictate(pipeline: &Pipeline) -> Dictation {
    let profile = pipeline.config().profile.clone();
    tokio::time::timeout(Duration::from_secs(10), pipeline.dictate(&profile, &speech()))
        .await
        .expect("finishes")
        .expect("a transcript is never lost")
}

const POLISHED: &str = "hello there\n\nsecond part";

#[tokio::test]
async fn stt_failure_moves_to_the_next_profile() {
    for broken in [Behaviour::Fail, Behaviour::Hang] {
        let (bad, bad_url) = mock(broken).await;
        let (good, good_url) = mock(Behaviour::Work).await;
        let pipeline = config(
            &[("bad", &bad_url), ("good", &good_url)],
            &[("llm", &good_url)],
            &[("first", "bad", "llm"), ("second", "good", "llm")],
        );
        let dictation = dictate(&pipeline).await;
        assert_eq!(dictation.profile, "second");
        assert_eq!(dictation.text, POLISHED);
        assert!(dictation.polished);
        assert_eq!(dictation.warnings.len(), 1, "{:?}", dictation.warnings);
        assert!(dictation.warnings[0].starts_with("stt `bad`"));
        assert_eq!(bad.hits(), 1);
        assert_eq!(good.hits(), 3); // one transcription, two lines
    }
}

#[tokio::test]
async fn every_stt_failing_is_an_error() {
    let (_, url) = mock(Behaviour::Fail).await;
    let pipeline = config(&[("stt", &url)], &[("llm", &url)], &[("only", "stt", "llm")]);
    let error = pipeline.dictate("only", &speech()).await.unwrap_err();
    assert!(format!("{error:#}").contains("every speech-to-text backend failed"));
}

#[tokio::test]
async fn every_llm_failing_returns_the_formatted_transcript() {
    let (stt, stt_url) = mock(Behaviour::Work).await;
    let (_, fail_url) = mock(Behaviour::Fail).await;
    let (_, hang_url) = mock(Behaviour::Hang).await;
    let (_, answer_url) = mock(Behaviour::AnswerLinesWith("")).await;
    let pipeline = config(
        &[("stt", &stt_url)],
        &[("fail", &fail_url), ("hang", &hang_url), ("answer", &answer_url)],
        &[("a", "stt", "fail"), ("b", "stt", "hang"), ("c", "stt", "answer")],
    );
    let dictation = dictate(&pipeline).await;
    assert_eq!(dictation.text, "um hello there\n\num second part");
    assert_eq!(dictation.raw, TRANSCRIPT);
    assert!(!dictation.polished);
    assert_eq!(dictation.profile, "a", "the profile whose stt produced the transcript");
    assert_eq!(dictation.warnings.len(), 3, "{:?}", dictation.warnings);
    assert_eq!(stt.hits(), 1, "the transcript is reused across profiles");
}

#[tokio::test]
async fn a_rejected_reply_on_one_line_fails_the_whole_backend() {
    let (stt, stt_url) = mock(Behaviour::Work).await;
    let (partial, partial_url) = mock(Behaviour::AnswerLinesWith("second")).await;
    let (good, good_url) = mock(Behaviour::Work).await;
    let pipeline = config(
        &[("stt", &stt_url)],
        &[("partial", &partial_url), ("good", &good_url)],
        &[("a", "stt", "partial"), ("b", "stt", "good")],
    );
    let dictation = dictate(&pipeline).await;
    assert_eq!(dictation.profile, "b");
    assert_eq!(dictation.text, POLISHED);
    assert!(dictation.warnings[0].contains("reply rejected"), "{:?}", dictation.warnings);
    assert_eq!(partial.hits(), 2);
    assert_eq!(good.hits(), 2);
    assert_eq!(stt.hits(), 1);
}

#[tokio::test]
async fn profiles_sharing_a_failed_backend_do_not_retry_it() {
    let (bad_stt, bad_stt_url) = mock(Behaviour::Fail).await;
    let (stt, stt_url) = mock(Behaviour::Work).await;
    let (bad_llm, bad_llm_url) = mock(Behaviour::Fail).await;
    let (good, good_url) = mock(Behaviour::Work).await;
    let pipeline = config(
        &[("bad", &bad_stt_url), ("stt", &stt_url)],
        &[("bad", &bad_llm_url), ("good", &good_url)],
        &[
            ("a", "bad", "good"), // stt fails
            ("b", "bad", "good"), // same stt: skipped
            ("c", "stt", "bad"),  // llm fails
            ("d", "stt", "bad"),  // same llm: skipped
            ("e", "stt", "good"),
        ],
    );
    let dictation = dictate(&pipeline).await;
    assert_eq!(dictation.profile, "e");
    assert!(dictation.polished);
    assert_eq!(dictation.warnings.len(), 2, "{:?}", dictation.warnings);
    assert_eq!(bad_stt.hits(), 1);
    assert_eq!(stt.hits(), 1);
    assert_eq!(bad_llm.hits(), 2, "one request per line, once");
    assert_eq!(good.hits(), 2);
}

#[tokio::test]
async fn lines_are_cleaned_separately_and_the_layout_is_rebuilt() {
    let (llm, url) = mock(Behaviour::Work).await;
    let pipeline = config(&[("stt", &url)], &[("llm", &url)], &[("only", "stt", "llm")]);
    let raw = "um shopping list new paragraph bullet point um apples bullet point um pears new line um done";
    let dictation = pipeline.polish("only", raw).await.unwrap();
    assert_eq!(dictation.text, "shopping list\n\n- apples\n- pears\ndone");
    assert!(dictation.polished);
    let mut lines = llm.lines.lock().unwrap().clone();
    lines.sort();
    assert_eq!(lines, ["um apples", "um done", "um pears", "um shopping list"]);
}
