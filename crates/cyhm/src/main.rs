mod daemon;
mod output;
mod record;
mod server;

use std::io::Read;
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
            server::serve(Daemon::new(pipeline), &server).await
        }
        Cmd::Toggle => send("toggle").await,
        Cmd::Start => send("start").await,
        Cmd::Stop => send("stop").await,
        Cmd::Cancel => send("cancel").await,
        Cmd::Status { follow: false } => send("status").await,
        Cmd::Status { follow: true } => send("follow").await,
        Cmd::Profile { name: None } => send("profile").await,
        Cmd::Profile { name: Some(name) } => send(&format!("profile {name}")).await,
        Cmd::File { path, run } => {
            let pipeline = pipeline()?;
            let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            let audio = Audio { bytes, format: extension(&path) };
            let profile = run.profile.as_deref().unwrap_or(&pipeline.config().profile);
            print_result(&pipeline.dictate(profile, &audio).await?, run.json)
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
            print_result(&pipeline.polish(profile, &text).await?, run.json)
        }
    }
}

async fn run_daemon(pipeline: Pipeline) -> Result<()> {
    let server = pipeline.config().server.clone();
    let socket = daemon::socket_path();
    let listener = daemon::bind_socket(&socket).await?;
    eprintln!("cyhm: listening on {}", socket.display());
    let daemon = Daemon::new(pipeline);
    let control = daemon.clone().serve_socket(listener);
    let result = match server {
        Some(config) => tokio::try_join!(control, server::serve(daemon.clone(), &config)).map(drop),
        None => control.await,
    };
    daemon.cancel().await;
    result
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
