//! The long-running desktop process: owns the recorder, runs the pipeline, and
//! answers commands on a Unix socket.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use cyhm_core::{Audio, Pipeline};
use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;

use crate::backends::Backends;
use crate::history::{Feedback, History};
use crate::output;
use crate::record::{Recording, recording_path};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Idle,
    Recording,
    Processing,
    /// Switched off by `cyhm off`: backends released, dictation refused.
    Off,
}

/// What clients see: one JSON line per change.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Status {
    pub state: State,
    pub profile: String,
    /// Every configured profile, so a client can offer to switch.
    pub profiles: Vec<String>,
    /// Why the last dictation failed, cleared when the next one starts.
    pub last_error: Option<String>,
    pub history: HistoryState,
    /// The last dictation from this desktop saved to the history: what
    /// `cyhm feedback` rates by default, and what a feedback card shows.
    pub last_dictation: Option<LastDictation>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LastDictation {
    pub id: String,
    pub text: String,
    pub raw: String,
    pub polished: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryState {
    /// No `[history]` in the config.
    Off,
    On,
    Paused,
}

enum Session {
    Idle,
    Recording { recording: Box<Recording>, timeout: JoinHandle<()> },
    Processing(JoinHandle<()>),
}

pub struct Daemon {
    pub pipeline: Pipeline,
    pub backends: Arc<Backends>,
    pub status: watch::Sender<Status>,
    pub history: Option<Arc<History>>,
    session: Mutex<Session>,
    runtime_dir: PathBuf,
}

pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

pub fn socket_path() -> PathBuf {
    runtime_dir().join("cyhm.sock")
}

impl Daemon {
    pub fn new(pipeline: Pipeline) -> Result<Arc<Self>> {
        let history = pipeline.config().history.as_ref().map(History::open).transpose()?;
        let status = Status {
            state: State::Idle,
            profile: pipeline.config().profile.clone(),
            profiles: pipeline.config().profiles.keys().cloned().collect(),
            last_error: None,
            history: if history.is_some() { HistoryState::On } else { HistoryState::Off },
            last_dictation: None,
        };
        Ok(Arc::new(Self {
            backends: Backends::new(pipeline.config().clone()),
            pipeline,
            status: watch::Sender::new(status),
            history,
            session: Mutex::new(Session::Idle),
            runtime_dir: runtime_dir(),
        }))
    }

    /// Saves a dictation to the history, if one is configured and not paused,
    /// and returns the id it was saved under.
    pub fn remember(
        &self,
        source: &str,
        client: Option<&str>,
        dictation: &cyhm_core::Dictation,
        audio: Option<Audio>,
    ) -> Option<String> {
        self.history.as_ref()?.record(source, client, dictation, audio)
    }

    pub async fn feedback(&self, mut feedback: Feedback) -> Result<()> {
        let Some(history) = &self.history else {
            bail!("history is off; add a [history] section to the config");
        };
        if feedback.id.is_none() {
            feedback.id = self.status.borrow().last_dictation.as_ref().map(|last| last.id.clone());
        }
        if feedback.id.is_none() {
            bail!("no dictation has been saved since the daemon started; give an id");
        }
        history.feedback(&feedback).await
    }

    pub fn pause_history(&self, paused: bool) -> Result<()> {
        let Some(history) = &self.history else {
            bail!("history is off; add a [history] section to the config");
        };
        history.set_paused(paused);
        let state = if paused { HistoryState::Paused } else { HistoryState::On };
        self.status.send_modify(|status| status.history = state);
        Ok(())
    }

    fn set_state(&self, state: State, error: Option<String>) {
        self.status.send_modify(|status| {
            status.state = state;
            status.last_error = error;
        });
    }

    pub async fn start(self: &Arc<Self>) -> Result<()> {
        let mut session = self.session.lock().await;
        let state = self.status.borrow().state;
        if state == State::Off {
            bail!("cyhm is off; run `cyhm on` first");
        }
        if !matches!(*session, Session::Idle) {
            bail!("busy: already {state:?}");
        }
        let config = &self.pipeline.config().record;
        let recording = Recording::start(&config.command, recording_path(&self.runtime_dir))?;
        let daemon = self.clone();
        let limit = Duration::from_secs(config.max_seconds);
        let timeout = tokio::spawn(async move {
            tokio::time::sleep(limit).await;
            // Detached, so that stop() aborting this timer cannot abort stop() itself.
            tokio::spawn(async move { daemon.stop().await.ok() });
        });
        *session = Session::Recording { recording: Box::new(recording), timeout };
        self.set_state(State::Recording, None);
        // Start servers and load models while the user is still talking.
        self.backends.hold();
        let backends = self.backends.clone();
        let profile = self.status.borrow().profile.clone();
        tokio::spawn(async move { backends.prepare(&profile).await });
        Ok(())
    }

    pub async fn stop(self: &Arc<Self>) -> Result<()> {
        let mut session = self.session.lock().await;
        let Session::Recording { recording, timeout } = std::mem::replace(&mut *session, Session::Idle)
        else {
            bail!("not recording");
        };
        timeout.abort();
        let daemon = self.clone();
        *session = Session::Processing(tokio::spawn(async move {
            let error = daemon.process(*recording).await.err().map(|error| format!("{error:#}"));
            if let Some(message) = &error {
                eprintln!("cyhm: {message}");
                output::notify(&daemon.pipeline.config().output, message).await;
            }
            *daemon.session.lock().await = Session::Idle;
            daemon.set_state(State::Idle, error);
            daemon.backends.release_later();
        }));
        self.set_state(State::Processing, None);
        Ok(())
    }

    pub async fn toggle(self: &Arc<Self>) -> Result<()> {
        // Read into a local first: holding the watch borrow across an await would block senders.
        let state = self.status.borrow().state;
        match state {
            State::Idle => self.start().await,
            State::Recording => self.stop().await,
            State::Processing => bail!("busy: still processing the last recording"),
            State::Off => bail!("cyhm is off; run `cyhm on` first"),
        }
    }

    pub async fn cancel(&self) {
        let mut session = self.session.lock().await;
        let was_busy = match std::mem::replace(&mut *session, Session::Idle) {
            Session::Idle => false,
            Session::Recording { recording, timeout } => {
                timeout.abort();
                recording.discard().await;
                true
            }
            // The task's own release is skipped by the abort, so it happens here.
            Session::Processing(task) => {
                task.abort();
                true
            }
        };
        if was_busy {
            self.backends.release_later();
        }
        if self.status.borrow().state != State::Off {
            self.set_state(State::Idle, None);
        }
    }

    /// Abandons any dictation and frees every on-demand backend now, then
    /// refuses dictation until `on`.
    pub async fn turn_off(&self) {
        self.cancel().await;
        self.set_state(State::Off, None);
        self.backends.release_now().await;
    }

    /// Accepts dictation again. Backends start on the next recording.
    pub fn turn_on(&self) {
        if self.status.borrow().state == State::Off {
            self.set_state(State::Idle, None);
        }
    }

    pub fn set_profile(&self, name: &str) -> Result<()> {
        if !self.pipeline.config().profiles.contains_key(name) {
            bail!("unknown profile `{name}`");
        }
        self.status.send_modify(|status| status.profile = name.to_owned());
        Ok(())
    }

    async fn process(&self, recording: Recording) -> Result<()> {
        let config = self.pipeline.config();
        let Some(bytes) = recording.finish(config.record.min_seconds).await? else {
            return Ok(());
        };
        let audio = Audio::wav(bytes);
        if audio.seconds().is_some_and(|seconds| seconds < config.record.min_seconds) {
            return Ok(());
        }
        let profile = self.status.borrow().profile.clone();
        self.backends.prepare(&profile).await;
        let dictation = self.pipeline.dictate(&profile, &audio).await?;
        if dictation.silent {
            eprintln!(
                "cyhm: no speech (loudest {:.0} dBFS, below {} dBFS)",
                dictation.speech_dbfs.unwrap_or(f32::NEG_INFINITY),
                config.record.silence_dbfs,
            );
            return Ok(());
        }
        for warning in &dictation.warnings {
            eprintln!("cyhm: {warning}");
        }
        eprintln!(
            "cyhm: {} chars via `{}` (stt {} ms, llm {} ms{})",
            dictation.text.chars().count(),
            dictation.profile,
            dictation.stt_ms,
            dictation.llm_ms,
            if dictation.polished { "" } else { ", not polished" },
        );
        if dictation.text.is_empty() {
            return Ok(());
        }
        // Saved before typing, so a dictation whose delivery fails can still get feedback.
        // Only dictations from this desktop become "the last one": a phone's
        // dictation through this daemon's API would otherwise pop up a card here.
        if let Some(id) = self.remember("desktop", None, &dictation, Some(audio)) {
            let last = LastDictation {
                id,
                text: dictation.text.clone(),
                raw: dictation.raw.clone(),
                polished: dictation.polished,
                warnings: dictation.warnings.clone(),
            };
            self.status.send_modify(|status| status.last_dictation = Some(last));
        }
        output::deliver(&config.output, &dictation.text).await
    }

    /// Serves commands on the control socket until the process is stopped.
    pub async fn serve_socket(self: Arc<Self>, listener: UnixListener) -> Result<()> {
        loop {
            let (stream, _) = listener.accept().await?;
            let daemon = self.clone();
            tokio::spawn(async move { daemon.handle(stream).await.ok() });
        }
    }

    /// One command per connection; the reply is the resulting status, or an error.
    async fn handle(self: Arc<Self>, stream: UnixStream) -> Result<()> {
        let (reader, mut writer) = stream.into_split();
        let mut line = String::new();
        BufReader::new(reader).read_line(&mut line).await?;
        // The only command with an argument that is not one word: a JSON `Feedback`.
        let feedback = line.trim().strip_prefix("feedback ").map(serde_json::from_str::<Feedback>);
        let mut words = line.split_whitespace();
        let result = match (feedback, words.next(), words.next()) {
            (Some(Ok(feedback)), ..) => self.feedback(feedback).await,
            (Some(Err(error)), ..) => Err(anyhow::anyhow!("bad feedback: {error}")),
            (None, Some("toggle"), None) => self.toggle().await,
            (None, Some("start"), None) => self.start().await,
            (None, Some("stop"), None) => self.stop().await,
            (None, Some("cancel"), None) => {
                self.cancel().await;
                Ok(())
            }
            (None, Some("off"), None) => {
                self.turn_off().await;
                Ok(())
            }
            (None, Some("on"), None) => {
                self.turn_on();
                Ok(())
            }
            (None, Some("status"), None) => Ok(()),
            (None, Some("profile"), None) => Ok(()),
            (None, Some("profile"), Some(name)) => self.set_profile(name),
            (None, Some("history"), Some("pause")) => self.pause_history(true),
            (None, Some("history"), Some("resume")) => self.pause_history(false),
            (None, Some("follow"), None) => {
                let mut updates = self.status.subscribe();
                loop {
                    let status = updates.borrow_and_update().clone();
                    writer.write_all(json_line(&status).as_bytes()).await?;
                    updates.changed().await?;
                }
            }
            _ => Err(anyhow::anyhow!("unknown command `{}`", line.trim())),
        };
        let reply = match result {
            Ok(()) => json_line(&*self.status.borrow()),
            Err(error) => json_line(&serde_json::json!({ "error": format!("{error:#}") })),
        };
        writer.write_all(reply.as_bytes()).await?;
        Ok(())
    }
}

/// Claims the control socket, replacing one left behind by a dead daemon.
pub async fn bind_socket(path: &Path) -> Result<UnixListener> {
    if UnixStream::connect(path).await.is_ok() {
        bail!("a cyhm daemon is already running on {}", path.display());
    }
    std::fs::remove_file(path).ok();
    UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))
}

fn json_line(value: &impl Serialize) -> String {
    let mut line = serde_json::to_string(value).expect("status serialises");
    line.push('\n');
    line
}
