//! HTTP API for devices that record audio themselves, such as a phone.
//!
//! `POST /v1/dictate` takes an audio body and `POST /v1/polish` a text body;
//! both return a `Dictation` as JSON. `?profile=NAME` overrides the daemon's
//! active profile, and `?client=NAME` names the device in the history.
//!
//! When the history is on, the `Dictation` has an `id`, and
//! `POST /v1/feedback` takes `{"id", "rating": "good"|"bad", "text"}` for it.
//!
//! For training on a voice, `GET /v1/script` lists `[history] script`'s
//! passages, and `POST /v1/reading?passage=ID` takes a recording of one. It
//! is transcribed but not cleaned up, and the reply says what was heard and
//! the word error rate, so a misread passage can be recorded again.
//!
//! The server is also a gateway to its own backends, in the shape other
//! devices already speak: `POST /v1/audio/transcriptions` and
//! `POST /v1/chat/completions`. There `model` names one of this server's `stt`
//! or `llm` backends; left empty, the active profile's backend is used. A
//! device can therefore list this server under `kind = "openai"`.
//!
//! Every request needs `Authorization: Bearer <token>`.

use std::sync::Arc;

use anyhow::{Context, Result};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Multipart, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use cyhm_core::config::ServerConfig;
use cyhm_core::{Audio, Dictation};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::daemon::{Daemon, State as DaemonState};
use crate::history::{Feedback, Passage};

const MAX_BODY_BYTES: usize = 25 * 1024 * 1024;

#[derive(Deserialize)]
struct Params {
    profile: Option<String>,
    /// The device that recorded the clip, saved with it in the history.
    client: Option<String>,
}

pub async fn serve(daemon: Arc<Daemon>, config: &ServerConfig) -> Result<()> {
    let token: Arc<str> = config.token()?.into();
    let app = Router::new()
        .route("/v1/dictate", post(dictate))
        .route("/v1/polish", post(polish))
        .route("/v1/feedback", post(feedback))
        .route("/v1/script", get(script))
        .route("/v1/reading", post(reading))
        .route("/v1/audio/transcriptions", post(transcriptions))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/health", get(|| async { Json(json!({ "ok": true })) }))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let token = token.clone();
            async move {
                let sent = request
                    .headers()
                    .get(header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.strip_prefix("Bearer "));
                if sent.is_some_and(|sent| constant_time_eq(sent.as_bytes(), token.as_bytes())) {
                    next.run(request).await
                } else {
                    failure(StatusCode::UNAUTHORIZED, "missing or wrong bearer token")
                }
            }
        }))
        .with_state(daemon);
    let listener = tokio::net::TcpListener::bind(&config.listen)
        .await
        .with_context(|| format!("binding {}", config.listen))?;
    eprintln!("cyhm: HTTP API on http://{}", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}

async fn dictate(
    State(daemon): State<Arc<Daemon>>,
    Query(params): Query<Params>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.is_empty() {
        return failure(StatusCode::BAD_REQUEST, "the request body must be audio");
    }
    if let Some(refusal) = refuse_when_off(&daemon) {
        return refusal;
    }
    let client = match client_name(params.client.as_deref()) {
        Ok(client) => client,
        Err(message) => return failure(StatusCode::BAD_REQUEST, message),
    };
    let profile = match choose_profile(&daemon, params) {
        Ok(profile) => profile,
        Err(message) => return failure(StatusCode::BAD_REQUEST, &message),
    };
    let content_type = headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok());
    let audio = Audio::from_content_type(content_type, body.to_vec());
    daemon.backends.hold();
    daemon.backends.prepare(&profile).await;
    let result = daemon.pipeline.dictate(&profile, &audio).await;
    daemon.backends.release_later();
    respond(result.map(|mut dictation| {
        dictation.id = daemon.remember("api", client.as_deref(), &dictation, Some(audio));
        dictation
    }))
}

async fn polish(State(daemon): State<Arc<Daemon>>, Query(params): Query<Params>, body: String) -> Response {
    if let Some(refusal) = refuse_when_off(&daemon) {
        return refusal;
    }
    let client = match client_name(params.client.as_deref()) {
        Ok(client) => client,
        Err(message) => return failure(StatusCode::BAD_REQUEST, message),
    };
    let profile = match choose_profile(&daemon, params) {
        Ok(profile) => profile,
        Err(message) => return failure(StatusCode::BAD_REQUEST, &message),
    };
    daemon.backends.hold();
    daemon.backends.prepare_cleanup(&profile).await;
    let result = daemon.pipeline.polish(&profile, &body).await;
    daemon.backends.release_later();
    respond(result.map(|mut dictation| {
        dictation.id = daemon.remember("api", client.as_deref(), &dictation, None);
        dictation
    }))
}

/// Feedback on a dictation this server saved. Unlike the daemon's socket
/// command, the id is required: a server has many clients, so "the last
/// dictation" could be someone else's.
async fn feedback(State(daemon): State<Arc<Daemon>>, Json(feedback): Json<Feedback>) -> Response {
    if daemon.history.is_none() {
        return failure(StatusCode::NOT_FOUND, HISTORY_OFF);
    }
    if feedback.id.is_none() {
        return failure(StatusCode::BAD_REQUEST, "feedback needs the dictation's `id`");
    }
    match daemon.feedback(feedback).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(error) => failure(StatusCode::BAD_REQUEST, &format!("{error:#}")),
    }
}

/// `?client=`, limited to a short plain name since it is stored as given.
fn client_name(client: Option<&str>) -> Result<Option<String>, &'static str> {
    match client {
        Some(name)
            if name.is_empty()
                || name.len() > 64
                || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) =>
        {
            Err("`client` must be 1-64 letters, digits, `-`, `_` or `.`")
        }
        client => Ok(client.map(String::from)),
    }
}

const HISTORY_OFF: &str = "history is off on this server";

async fn script(State(daemon): State<Arc<Daemon>>) -> Response {
    let Some(history) = &daemon.history else {
        return failure(StatusCode::NOT_FOUND, HISTORY_OFF);
    };
    match history.script().await {
        Ok(passages) => Json(json!({ "passages": passages })).into_response(),
        Err(error) => failure(StatusCode::NOT_FOUND, &format!("{error:#}")),
    }
}

#[derive(Deserialize)]
struct ReadingParams {
    passage: String,
    client: Option<String>,
}

/// A recording of one script passage. Only speech-to-text runs: the passage
/// is the exact text, and what the model heard is the baseline to beat.
async fn reading(
    State(daemon): State<Arc<Daemon>>,
    Query(params): Query<ReadingParams>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(history) = daemon.history.clone() else {
        return failure(StatusCode::NOT_FOUND, HISTORY_OFF);
    };
    if body.is_empty() {
        return failure(StatusCode::BAD_REQUEST, "the request body must be audio");
    }
    if let Some(refusal) = refuse_when_off(&daemon) {
        return refusal;
    }
    let client = match client_name(params.client.as_deref()) {
        Ok(client) => client,
        Err(message) => return failure(StatusCode::BAD_REQUEST, message),
    };
    let passage: Passage = match history.script().await {
        Ok(passages) => match passages.into_iter().find(|passage| passage.id == params.passage) {
            Some(passage) => passage,
            None => return failure(StatusCode::NOT_FOUND, "no such passage in the script"),
        },
        Err(error) => return failure(StatusCode::NOT_FOUND, &format!("{error:#}")),
    };
    let content_type = headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok());
    let audio = Audio::from_content_type(content_type, body.to_vec());
    let config = daemon.pipeline.config();
    let backend = config.profiles[&daemon.status.borrow().profile].stt.clone();
    daemon.backends.hold();
    if let Err(error) = daemon.backends.prepare_stt(&backend).await {
        eprintln!("cyhm: starting stt `{backend}`: {error:#}");
    }
    let started = std::time::Instant::now();
    // The same hints a dictation gets, so the error rate is the one dictating sees.
    let result = daemon.pipeline.transcribe_with(&backend, &audio, &config.polish.vocabulary).await;
    let stt_ms = started.elapsed().as_millis() as u64;
    daemon.backends.release_later();
    let heard = match result {
        Ok(heard) => heard,
        Err(error) => return failure(StatusCode::BAD_GATEWAY, &format!("{error:#}")),
    };
    match history.record_reading(client.as_deref(), &passage, heard.trim(), stt_ms, audio).await {
        Ok(event) => Json(event).into_response(),
        Err(error) => failure(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}")),
    }
}

/// OpenAI-style transcription: a multipart form with `file`, and optionally
/// `model` (an stt backend name) and `prompt` (spelling hints).
async fn transcriptions(State(daemon): State<Arc<Daemon>>, mut form: Multipart) -> Response {
    let mut audio = None;
    let mut model = String::new();
    let mut hints = Vec::new();
    loop {
        let field = match form.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => return failure(StatusCode::BAD_REQUEST, &error.to_string()),
        };
        let name = field.name().unwrap_or_default().to_owned();
        let format = field
            .file_name()
            .and_then(|file| file.rsplit_once('.'))
            .map(|(_, extension)| extension.to_ascii_lowercase());
        let bytes = match field.bytes().await {
            Ok(bytes) => bytes,
            Err(error) => return failure(StatusCode::BAD_REQUEST, &error.to_string()),
        };
        match name.as_str() {
            "file" => {
                audio = Some(Audio { bytes: bytes.to_vec(), format: format.unwrap_or("wav".into()) });
            }
            "model" => model = String::from_utf8_lossy(&bytes).trim().to_owned(),
            "prompt" => hints.push(String::from_utf8_lossy(&bytes).into_owned()),
            _ => {}
        }
    }
    let Some(audio) = audio.filter(|audio| !audio.bytes.is_empty()) else {
        return failure(StatusCode::BAD_REQUEST, "the form needs an audio `file` part");
    };
    let config = daemon.pipeline.config();
    let backend = if model.is_empty() {
        config.profiles[&daemon.status.borrow().profile].stt.clone()
    } else if config.stt.contains_key(&model) {
        model
    } else {
        let known: Vec<_> = config.stt.keys().map(String::as_str).collect();
        let message = format!("unknown model `{model}`; stt backends: {}", known.join(", "));
        return failure(StatusCode::BAD_REQUEST, &message);
    };
    if let Some(refusal) = refuse_when_off(&daemon) {
        return refusal;
    }
    daemon.backends.hold();
    if let Err(error) = daemon.backends.prepare_stt(&backend).await {
        eprintln!("cyhm: starting stt `{backend}`: {error:#}");
    }
    let result = daemon.pipeline.transcribe_with(&backend, &audio, &hints).await;
    daemon.backends.release_later();
    match result {
        Ok(text) => Json(json!({ "text": text })).into_response(),
        Err(error) => failure(StatusCode::BAD_GATEWAY, &format!("{error:#}")),
    }
}

/// OpenAI-style chat completion, limited to what dictation cleanup sends: one
/// optional system message and one user message, both plain strings.
async fn chat_completions(State(daemon): State<Arc<Daemon>>, Json(request): Json<Value>) -> Response {
    let message = |role: &str| {
        request["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .find_map(|message| (message["role"] == role).then(|| message["content"].as_str()).flatten())
    };
    let Some(user) = message("user") else {
        return failure(StatusCode::BAD_REQUEST, "`messages` needs a user message with string content");
    };
    let system = message("system").unwrap_or_default();
    let model = request["model"].as_str().unwrap_or_default();
    let config = daemon.pipeline.config();
    let backend = if model.is_empty() {
        match config.profiles[&daemon.status.borrow().profile].llm.clone() {
            Some(backend) => backend,
            None => return failure(StatusCode::BAD_REQUEST, "the active profile has no llm; set `model`"),
        }
    } else if config.llm.contains_key(model) {
        model.to_owned()
    } else {
        let known: Vec<_> = config.llm.keys().map(String::as_str).collect();
        let message = format!("unknown model `{model}`; llm backends: {}", known.join(", "));
        return failure(StatusCode::BAD_REQUEST, &message);
    };
    if let Some(refusal) = refuse_when_off(&daemon) {
        return refusal;
    }
    daemon.backends.hold();
    if let Err(error) = daemon.backends.prepare_llm(&backend).await {
        eprintln!("cyhm: starting llm `{backend}`: {error:#}");
    }
    let result = daemon.pipeline.complete_with(&backend, system, user).await;
    daemon.backends.release_later();
    match result {
        Ok(reply) => Json(json!({
            "object": "chat.completion",
            "model": backend,
            "choices": [{
                "index": 0,
                "finish_reason": "stop",
                "message": { "role": "assistant", "content": reply.trim() },
            }],
        }))
        .into_response(),
        Err(error) => failure(StatusCode::BAD_GATEWAY, &format!("{error:#}")),
    }
}

/// A 503 while `cyhm off` has released the backends.
fn refuse_when_off(daemon: &Daemon) -> Option<Response> {
    (daemon.status.borrow().state == DaemonState::Off)
        .then(|| failure(StatusCode::SERVICE_UNAVAILABLE, "cyhm is off on this machine"))
}

/// The requested profile, or the daemon's active one. `Err` is a message for the client.
fn choose_profile(daemon: &Daemon, params: Params) -> Result<String, String> {
    match params.profile {
        Some(name) if !daemon.pipeline.config().profiles.contains_key(&name) => {
            Err(format!("unknown profile `{name}`"))
        }
        Some(name) => Ok(name),
        None => Ok(daemon.status.borrow().profile.clone()),
    }
}

fn respond(result: Result<Dictation>) -> Response {
    match result {
        Ok(dictation) => Json(dictation).into_response(),
        Err(error) => failure(StatusCode::BAD_GATEWAY, &format!("{error:#}")),
    }
}

fn failure(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |diff, (x, y)| diff | (x ^ y)) == 0
}
