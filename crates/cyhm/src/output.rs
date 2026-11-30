//! Delivering text to the focused window, and telling the user when that fails.

use std::process::Stdio;

use anyhow::{Context, Result, bail};
use cyhm_core::config::{OutputConfig, OutputMethod};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

pub async fn deliver(config: &OutputConfig, text: &str) -> Result<()> {
    let text = format!("{text}{}", config.append);
    match config.method {
        OutputMethod::Type => run(&config.type_command, Some(&text)).await,
        OutputMethod::Clipboard => run(&config.copy_command, Some(&text)).await,
        OutputMethod::Paste => {
            run(&config.copy_command, Some(&text)).await?;
            run(&config.paste_command, None).await
        }
    }
}

/// Shows a desktop notification. Best effort: a missing notifier is not an error.
pub async fn notify(config: &OutputConfig, message: &str) {
    let mut command = config.notify_command.clone();
    command.push(message.to_owned());
    run(&command, None).await.ok();
}

async fn run(command: &[String], stdin: Option<&str>) -> Result<()> {
    let (program, args) = command.split_first().context("output command is empty")?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::null())
        .spawn()
        .with_context(|| format!("starting `{program}`"))?;
    if let Some(text) = stdin {
        let mut pipe = child.stdin.take().expect("stdin is piped");
        pipe.write_all(text.as_bytes()).await?;
    }
    let status = child.wait().await?;
    if !status.success() {
        bail!("`{program}` failed ({status})");
    }
    Ok(())
}
