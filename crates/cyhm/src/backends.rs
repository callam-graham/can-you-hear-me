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

/// How long a server may take to load its model and start listening.
const START_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Backends {
    config: Config,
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
            if started.elapsed() > START_TIMEOUT {
                child.kill().await.ok();
                bail!("`{}` was not listening on {address} after {START_TIMEOUT:?}", command[0]);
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
        command.pre_exec(|| {
            nix::sys::prctl::set_pdeathsig(Signal::SIGTERM).map_err(std::io::Error::from)
        });
    }
    command.spawn().with_context(|| format!("starting `{}`", program.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_addresses_from_base_urls() {
        assert_eq!(socket_address("http://127.0.0.1:8178/v1").unwrap(), "127.0.0.1:8178");
        assert_eq!(socket_address("https://example.com/v1").unwrap(), "example.com:443");
    }
}
