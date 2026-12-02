//! Delivering text to the focused window, and telling the user when that fails.

use std::process::Stdio;

use anyhow::{Context, Result, bail};
use cyhm_core::config::{OutputConfig, OutputMethod};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

pub async fn deliver(config: &OutputConfig, text: &str) -> Result<()> {
    let text = format!("{text}{}", config.append);
    match config.method {
        OutputMethod::Type => type_text(config, &text).await,
        OutputMethod::Clipboard => run(&config.copy_command, Some(&text)).await,
        OutputMethod::Paste => {
            run(&config.copy_command, Some(&text)).await?;
            run(&config.paste_command, None).await
        }
    }
}

/// Types each line, pressing `newline_command` between them.
async fn type_text(config: &OutputConfig, text: &str) -> Result<()> {
    if config.newline_command.is_empty() {
        return run(&config.type_command, Some(text)).await;
    }
    for piece in split_lines(text) {
        match piece {
            Piece::Text(line) => run(&config.type_command, Some(line)).await?,
            Piece::Newline => run(&config.newline_command, None).await?,
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
enum Piece<'a> {
    Text(&'a str),
    Newline,
}

/// Splits at line breaks (`\r\n` counts as one), leaving out empty text.
fn split_lines(text: &str) -> Vec<Piece<'_>> {
    let mut pieces = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            pieces.push(Piece::Newline);
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        if !line.is_empty() {
            pieces.push(Piece::Text(line));
        }
    }
    pieces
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_breaks_become_key_presses() {
        use Piece::*;
        assert_eq!(split_lines("one line"), [Text("one line")]);
        assert_eq!(
            split_lines("Hi,\n\n- one\r\n- two\n"),
            [Text("Hi,"), Newline, Newline, Text("- one"), Newline, Text("- two"), Newline]
        );
        assert!(split_lines("").is_empty());
    }
}
