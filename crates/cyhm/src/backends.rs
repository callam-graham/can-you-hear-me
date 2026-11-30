//! Starts local backends when dictation needs them and releases them when it
//! goes idle, so the GPU memory they use is free in between (for a game, say).
//!
//! Two kinds of backend are managed:
//! - speech-to-text servers with a `command`, which are spawned and killed;
//! - Ollama models marked `on_demand`, which are loaded and unloaded through
//!   Ollama's API. Ollama itself holds no GPU memory without a model loaded.
//!
//! Failures here are only logged: the pipeline then fails over to the next
//! profile as it would for any other unreachable backend.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use cyhm_core::Config;
use cyhm_core::config::{LlmConfig, SttConfig, expand_home};
use nix::sys::signal::Signal;
use serde_json::json;
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

pub struct Backends {
    config: Config,
    /// How long a server may take to load its model and start listening.
    start_timeout: Duration,
    http: reqwest::Client,
    /// Servers this process started, by stt backend name.
    servers: Mutex<HashMap<String, Child>>,
    usage: SyncMutex<Usage>,
}

/// Dictations in progress, and the release pending once there are none.
#[derive(Default)]
struct Usage {
    users: usize,
    idle_timer: Option<JoinHandle<()>>,
}

impl Backends {
    pub fn new(config: Config) -> Arc<Self> {
        Arc::new(Self {
            config,
            start_timeout: Duration::from_secs(30),
            http: reqwest::Client::new(),
            servers: Mutex::new(HashMap::new()),
            usage: SyncMutex::default(),
        })
    }

    /// Readies everything `profile` and its fallbacks use: starts on-demand
    /// servers and waits until they accept connections, and starts loading
    /// on-demand models without waiting for them.
    pub async fn prepare(&self, profile: &str) {
        let Ok(chain) = self.config.profile_chain(profile) else {
            return;
        };
        for name in chain {
            let profile = &self.config.profiles[name];
            if let Some(llm) = &profile.llm {
                self.preload(llm);
            }
            if let Err(error) = self.prepare_stt(&profile.stt).await {
                eprintln!("cyhm: starting stt `{}`: {error:#}", profile.stt);
            }
        }
    }

    /// Starts the server behind stt backend `name` if it is on demand and not
    /// already listening. A server someone else started is used as it is.
    pub async fn prepare_stt(&self, name: &str) -> Result<()> {
        let Some(SttConfig::Openai { base_url, command, .. }) = self.config.stt.get(name) else {
            return Ok(());
        };
        if command.is_empty() {
            return Ok(());
        }
        let address = socket_address(base_url)?;
        let mut servers = self.servers.lock().await;
        if TcpStream::connect(&address).await.is_ok() {
            return Ok(());
        }
        if let Some(mut stale) = servers.remove(name) {
            stale.kill().await.ok();
        }
        let started = Instant::now();
        let mut child = spawn(command)?;
        loop {
            if TcpStream::connect(&address).await.is_ok() {
                eprintln!("cyhm: started stt `{name}` in {} ms", started.elapsed().as_millis());
                servers.insert(name.to_owned(), child);
                return Ok(());
            }
            if let Some(status) = child.try_wait()? {
                bail!("`{}` exited ({status}); run it by hand to see why", command[0]);
            }
            if started.elapsed() > self.start_timeout {
                child.kill().await.ok();
                bail!("`{}` was not listening on {address} after {:?}", command[0], self.start_timeout);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Starts loading an on-demand Ollama model in the background, so it is
    /// ready by the time the transcript is.
    pub fn preload(&self, llm: &str) {
        let Some((root, model)) = self.ollama_model(llm) else {
            return;
        };
        // Outlive the idle timer, so a crashed daemon still lets the model go.
        let keep_alive = format!("{}s", self.config.on_demand.idle_seconds + 60);
        let request = self.http.post(format!("{root}/api/generate")).json(&json!({
            "model": model,
            "keep_alive": keep_alive,
        }));
        tokio::spawn(async move {
            if let Err(error) = request.send().await.and_then(|r| r.error_for_status()) {
                eprintln!("cyhm: preloading `{model}`: {error}");
            }
        });
    }

    /// A dictation is starting: keep everything loaded until it calls
    /// `release_later`. Each `hold` needs exactly one `release_later`.
    pub fn hold(&self) {
        let mut usage = self.usage.lock().expect("not poisoned");
        usage.users += 1;
        if let Some(timer) = usage.idle_timer.take() {
            timer.abort();
        }
    }

    /// A dictation finished. Once none are left, release everything after
    /// the configured idle time.
    pub fn release_later(self: &Arc<Self>) {
        let mut usage = self.usage.lock().expect("not poisoned");
        usage.users = usage.users.saturating_sub(1);
        if usage.users > 0 {
            return;
        }
        let backends = self.clone();
        let idle = Duration::from_secs(self.config.on_demand.idle_seconds);
        let timer = tokio::spawn(async move {
            tokio::time::sleep(idle).await;
            {
                let mut usage = backends.usage.lock().expect("not poisoned");
                if usage.users > 0 {
                    return;
                }
                // Forget this timer's handle without aborting it: that would
                // cancel the release below, which runs on this very task.
                usage.idle_timer = None;
            }
            backends.release().await;
        });
        if let Some(previous) = usage.idle_timer.replace(timer) {
            previous.abort();
        }
    }

    /// Stops the servers this process started and unloads on-demand models
    /// now, regardless of who is using them.
    pub async fn release_now(&self) {
        {
            let mut usage = self.usage.lock().expect("not poisoned");
            usage.users = 0;
            if let Some(timer) = usage.idle_timer.take() {
                timer.abort();
            }
        }
        self.release().await;
    }

    async fn release(&self) {
        self.stop_servers().await;
        for llm in self.config.llm.keys() {
            let Some((root, model)) = self.ollama_model(llm) else {
                continue;
            };
            let request = self.http.post(format!("{root}/api/generate")).json(&json!({
                "model": model,
                "keep_alive": 0,
            }));
            if let Err(error) = request.send().await.and_then(|r| r.error_for_status()) {
                eprintln!("cyhm: unloading `{model}`: {error}");
            }
        }
    }

    /// Stops only the servers this process started, leaving models alone.
    pub async fn stop_servers(&self) {
        let mut servers = self.servers.lock().await;
        for (name, mut child) in servers.drain() {
            child.kill().await.ok();
            eprintln!("cyhm: stopped stt `{name}`");
        }
    }

    /// Ollama's API root and the model name, for an on-demand Ollama backend.
    fn ollama_model(&self, llm: &str) -> Option<(String, String)> {
        match self.config.llm.get(llm)? {
            LlmConfig::Openai { base_url, model, on_demand: true, .. } => {
                let root = base_url.trim_end_matches('/').trim_end_matches("/v1");
                Some((root.to_owned(), model.clone()))
            }
            _ => None,
        }
    }
}

/// `host:port` of a backend URL.
fn socket_address(base_url: &str) -> Result<String> {
    let url = reqwest::Url::parse(base_url).with_context(|| format!("bad base_url `{base_url}`"))?;
    let host = url.host_str().ok_or_else(|| anyhow!("base_url `{base_url}` has no host"))?;
    let port = url.port_or_known_default().ok_or_else(|| anyhow!("base_url `{base_url}` has no port"))?;
    Ok(format!("{host}:{port}"))
}

/// Starts a server quietly, expanding `~` in its arguments. It is killed when
/// this process exits, even if this process is killed.
fn spawn(command: &[String]) -> Result<Child> {
    let mut args = command.iter().map(|arg| expand_home(arg.as_ref()).into_os_string());
    let program = args.next().context("command is empty")?;
    let mut command = Command::new(&program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command.kill_on_drop(true);
    // SAFETY: prctl is async-signal-safe, and nothing else runs before exec.
    unsafe {
        command.pre_exec(|| nix::sys::prctl::set_pdeathsig(Signal::SIGTERM).map_err(std::io::Error::from));
    }
    command.spawn().with_context(|| format!("starting `{}`", program.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::extract::State;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::Value;

    #[test]
    fn socket_addresses_from_base_urls() {
        assert_eq!(socket_address("http://127.0.0.1:8178/v1").unwrap(), "127.0.0.1:8178");
        assert_eq!(socket_address("https://example.com/v1").unwrap(), "example.com:443");
    }

    /// One on-demand stt backend `whisper` at `stt_url` running `command`, and
    /// one on-demand Ollama model `m` at `ollama_url`.
    fn backends(stt_url: &str, command: &[&str], ollama_url: &str) -> Arc<Backends> {
        let command: Vec<String> = command.iter().map(|arg| format!("\"{arg}\"")).collect();
        let config = Config::parse(&format!(
            r#"
            profile = "p"
            [profiles.p]
            stt = "whisper"
            llm = "ollama"
            [stt.whisper]
            kind = "openai"
            base_url = "{stt_url}"
            command = [{}]
            [llm.ollama]
            kind = "openai"
            base_url = "{ollama_url}/v1"
            model = "m"
            on_demand = true
            [on_demand]
            idle_seconds = 120
            "#,
            command.join(", ")
        ))
        .unwrap();
        let mut backends = Backends::new(config);
        Arc::get_mut(&mut backends).unwrap().start_timeout = Duration::from_millis(500);
        backends
    }

    /// A local port nothing is listening on.
    async fn free_port() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    }

    async fn server_count(backends: &Backends) -> usize {
        backends.servers.lock().await.len()
    }

    #[tokio::test]
    async fn a_server_already_listening_is_used_as_it_is() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        // `false` would fail if it were run.
        let backends = backends(&url, &["false"], "http://127.0.0.1:9");
        backends.prepare_stt("whisper").await.unwrap();
        assert_eq!(server_count(&backends).await, 0);
    }

    #[tokio::test]
    async fn a_server_that_never_listens_times_out() {
        let url = format!("http://127.0.0.1:{}/v1", free_port().await);
        let backends = backends(&url, &["sleep", "60"], "http://127.0.0.1:9");
        let error = backends.prepare_stt("whisper").await.unwrap_err();
        assert!(error.to_string().contains("was not listening"), "{error:#}");
        assert_eq!(server_count(&backends).await, 0);
    }

    #[tokio::test]
    async fn a_server_that_exits_reports_its_status() {
        let url = format!("http://127.0.0.1:{}/v1", free_port().await);
        let backends = backends(&url, &["false"], "http://127.0.0.1:9");
        let error = backends.prepare_stt("whisper").await.unwrap_err();
        assert!(error.to_string().contains("exited (exit status: 1)"), "{error:#}");
    }

    /// Backends with no Ollama model and one adopted server process, so that
    /// a release is visible as the server going away, without network I/O
    /// (which would let paused time jump ahead).
    async fn holding_one_server() -> Arc<Backends> {
        let config = Config::parse(
            r#"
            profile = "p"
            [profiles.p]
            stt = "s"
            [stt.s]
            kind = "openai"
            base_url = "http://127.0.0.1:9/v1"
            [on_demand]
            idle_seconds = 120
            "#,
        )
        .unwrap();
        let backends = Backends::new(config);
        let child = spawn(&["sleep".into(), "600".into()]).unwrap();
        backends.servers.lock().await.insert("s".into(), child);
        backends
    }

    async fn sleep(seconds: u64) {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn released_after_the_idle_time() {
        let backends = holding_one_server().await;
        backends.hold();
        sleep(1000).await;
        assert_eq!(server_count(&backends).await, 1, "held");
        backends.release_later();
        sleep(119).await;
        assert_eq!(server_count(&backends).await, 1, "not idle long enough");
        sleep(2).await;
        assert_eq!(server_count(&backends).await, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn not_released_while_anyone_holds() {
        let backends = holding_one_server().await;
        backends.hold();
        backends.hold();
        backends.release_later();
        sleep(500).await;
        assert_eq!(server_count(&backends).await, 1);
        backends.release_later();
        sleep(121).await;
        assert_eq!(server_count(&backends).await, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_hold_restarts_the_timer() {
        let backends = holding_one_server().await;
        backends.hold();
        backends.release_later();
        sleep(100).await;
        backends.hold();
        backends.release_later();
        sleep(100).await;
        assert_eq!(server_count(&backends).await, 1, "200 s since the first release");
        sleep(21).await;
        assert_eq!(server_count(&backends).await, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn release_now_overrides_holders() {
        let backends = holding_one_server().await;
        backends.hold();
        backends.release_now().await;
        assert_eq!(server_count(&backends).await, 0);
        // The hold was dropped, so a later dictation starts counting from zero.
        backends.hold();
        backends.release_later();
        assert_eq!(backends.usage.lock().unwrap().users, 0);
    }

    #[tokio::test]
    async fn ollama_models_are_loaded_and_unloaded() {
        async fn generate(State(seen): State<Arc<SyncMutex<Vec<Value>>>>, Json(body): Json<Value>) {
            seen.lock().unwrap().push(body);
        }
        let seen = Arc::new(SyncMutex::new(Vec::new()));
        let app = Router::new().route("/api/generate", post(generate)).with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let backends = backends("http://127.0.0.1:9/v1", &[], &url);
        backends.preload("ollama");
        for _ in 0..100 {
            if !seen.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        backends.release_now().await;
        let seen = seen.lock().unwrap().clone();
        // Loading outlives the idle time by a minute, in case the daemon dies.
        assert_eq!(
            seen,
            [json!({ "model": "m", "keep_alive": "180s" }), json!({ "model": "m", "keep_alive": 0 })]
        );
    }
}
