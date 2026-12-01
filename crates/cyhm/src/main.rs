mod backends;
mod daemon;
mod history;
mod output;
mod record;
mod server;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use cyhm_core::{Audio, Config, Dictation, Pipeline};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use daemon::Daemon;

/// Dictation that tidies what you say before typing it.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Config file [default: ~/.config/cyhm/config.toml]
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the background service that records, transcribes, and types
    Daemon,
    /// Run only the HTTP API, for a server with no microphone or desktop
    Serve,
    /// Start recording, or stop and insert the text
    Toggle,
    /// Start recording
    Start,
    /// Stop recording and insert the text
    Stop,
    /// Discard the current recording or abandon processing
    Cancel,
    /// Free all GPU memory now (stop on-demand servers, unload models) and
    /// ignore dictation until `cyhm on`
    Off,
    /// Accept dictation again after `cyhm off`
    On,
    /// Print the daemon's status as JSON
    Status {
        /// Keep printing a line whenever the status changes
        #[arg(long)]
        follow: bool,
    },
    /// Show the active profile, or switch to another until the daemon restarts
    Profile { name: Option<String> },
    /// Transcribe and polish an audio file without the daemon
    File {
        path: PathBuf,
        #[command(flatten)]
        run: RunArgs,
    },
    /// Polish text without the daemon; reads stdin when TEXT is omitted
    Polish {
        text: Option<String>,
        #[command(flatten)]
        run: RunArgs,
    },
    /// Say whether the last dictation came out right, or what it should have been
    Feedback {
        /// `good` or `bad`
        rating: Option<history::Rating>,
        /// What the text should have been
        #[arg(long)]
        text: Option<String>,
        /// Dictation to rate [default: the last one]
        #[arg(long)]
        id: Option<String>,
    },
    /// Pause or resume saving dictations, or export them for evals and training
    History {
        #[command(subcommand)]
        action: HistoryAction,
    },
}

#[derive(Subcommand)]
enum HistoryAction {
    /// Stop saving dictations until `resume` or the daemon restarts
    Pause,
    /// Save dictations again
    Resume,
    /// Print every saved dictation, with its feedback, as JSON lines
    Export {
        /// Only dictations that have a rating or a corrected text
        #[arg(long)]
        with_feedback: bool,
    },
}

#[derive(clap::Args)]
struct RunArgs {
    /// Profile to use instead of the configured default
    #[arg(long)]
    profile: Option<String>,
    /// Print the full result as JSON instead of only the text
    #[arg(long)]
    json: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let config_path = cli.config.unwrap_or_else(Config::default_path);
    let pipeline = || Config::load(&config_path).and_then(Pipeline::new);

    match cli.command {
        Cmd::Daemon => run_daemon(pipeline()?).await,
        Cmd::Serve => {
            let pipeline = pipeline()?;
            let server = pipeline.config().server.clone().context("`cyhm serve` needs a [server] section")?;
            let daemon = Daemon::new(pipeline)?;
            let result = tokio::select! {
                result = server::serve(daemon.clone(), &server) => result,
                result = shutdown_signal() => result,
            };
            daemon.backends.release_now().await;
            result
        }
        Cmd::Toggle => send("toggle").await,
        Cmd::Start => send("start").await,
        Cmd::Stop => send("stop").await,
        Cmd::Cancel => send("cancel").await,
        Cmd::Off => send("off").await,
        Cmd::On => send("on").await,
        Cmd::Status { follow: false } => send("status").await,
        Cmd::Status { follow: true } => send("follow").await,
        Cmd::Profile { name: None } => send("profile").await,
        Cmd::Profile { name: Some(name) } => send(&format!("profile {name}")).await,
        Cmd::Feedback { rating, text, id } => {
            if rating.is_none() && text.is_none() {
                bail!("give a rating (`good` or `bad`), `--text`, or both");
            }
            let feedback = history::Feedback { id, rating, text };
            send(&format!("feedback {}", serde_json::to_string(&feedback)?)).await
        }
        Cmd::History { action: HistoryAction::Pause } => send("history pause").await,
        Cmd::History { action: HistoryAction::Resume } => send("history resume").await,
        Cmd::History { action: HistoryAction::Export { with_feedback } } => {
            let config = Config::load(&config_path)?;
            let history = config.history.context("history is off; add a [history] section to the config")?;
            let mut stdout = std::io::stdout().lock();
            for record in history::export(&history.dir, with_feedback)? {
                writeln!(stdout, "{record}")?;
            }
            Ok(())
        }
        Cmd::File { path, run } => {
            let pipeline = pipeline()?;
            let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            let audio = Audio { bytes, format: extension(&path) };
            let profile = run.profile.as_deref().unwrap_or(&pipeline.config().profile);
            // Start an on-demand server if nothing is listening yet, and stop
            // only what was started here; a running daemon's servers are left be.
            let backends = backends::Backends::new(pipeline.config().clone());
            backends.prepare(profile).await;
            let result = pipeline.dictate(profile, &audio).await;
            backends.stop_servers().await;
            print_result(&result?, run.json)
        }
        Cmd::Polish { text, run } => {
            let pipeline = pipeline()?;
            let text = match text {
                Some(text) => text,
                None => {
                    let mut text = String::new();
                    std::io::stdin().read_to_string(&mut text)?;
                    text
                }
            };
            let profile = run.profile.as_deref().unwrap_or(&pipeline.config().profile);
            let backends = backends::Backends::new(pipeline.config().clone());
            backends.prepare_cleanup(profile).await;
            let result = pipeline.polish(profile, &text).await;
            backends.stop_servers().await;
            print_result(&result?, run.json)
        }
    }
}

async fn run_daemon(pipeline: Pipeline) -> Result<()> {
    let server = pipeline.config().server.clone();
    let socket = daemon::socket_path();
    let listener = daemon::bind_socket(&socket).await?;
    eprintln!("cyhm: listening on {}", socket.display());
    let daemon = Daemon::new(pipeline)?;
    let control = daemon.clone().serve_socket(listener);
    let services = async {
        match server {
            Some(config) => tokio::try_join!(control, server::serve(daemon.clone(), &config)).map(drop),
            None => control.await,
        }
    };
    let result = tokio::select! {
        result = services => result,
        result = shutdown_signal() => result,
    };
    daemon.cancel().await;
    daemon.backends.release_now().await;
    std::fs::remove_file(&socket).ok();
    result
}

/// Waits for Ctrl-C or SIGTERM (what systemd sends), so backends are released on the way out.
async fn shutdown_signal() -> Result<()> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result?,
        _ = terminate.recv() => {}
    }
    eprintln!("cyhm: shutting down");
    Ok(())
}

/// Sends one command to the daemon and prints its replies.
async fn send(command: &str) -> Result<()> {
    let socket = daemon::socket_path();
    let stream = UnixStream::connect(&socket).await.with_context(|| {
        format!("cannot reach the daemon at {} (is `cyhm daemon` running?)", socket.display())
    })?;
    let (reader, mut writer) = stream.into_split();
    writer.write_all(format!("{command}\n").as_bytes()).await?;
    let mut lines = BufReader::new(reader).lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        stdout.write_all(format!("{line}\n").as_bytes()).await?;
        stdout.flush().await?;
        if let Some(error) = serde_json::from_str::<serde_json::Value>(&line)?.get("error") {
            bail!("{}", error.as_str().unwrap_or("daemon error"));
        }
    }
    Ok(())
}

fn print_result(dictation: &Dictation, json: bool) -> Result<()> {
    for warning in &dictation.warnings {
        eprintln!("cyhm: {warning}");
    }
    if dictation.silent {
        eprintln!("cyhm: no speech (loudest {:.0} dBFS)", dictation.speech_dbfs.unwrap_or(f32::NEG_INFINITY));
    }
    if json {
        println!("{}", serde_json::to_string_pretty(dictation)?);
    } else {
        println!("{}", dictation.text);
    }
    Ok(())
}

fn extension(path: &Path) -> String {
    path.extension().and_then(|ext| ext.to_str()).unwrap_or("wav").to_ascii_lowercase()
}
