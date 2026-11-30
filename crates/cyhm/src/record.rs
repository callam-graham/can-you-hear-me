//! Microphone capture through an external recorder process.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use tokio::process::{Child, Command};

pub struct Recording {
    child: Child,
    path: PathBuf,
}

impl Recording {
    /// Starts `command`, with `{file}` replaced by `path`.
    pub fn start(command: &[String], path: PathBuf) -> Result<Self> {
        let file = path.to_str().context("recording path is not UTF-8")?;
        let mut args = command.iter().map(|arg| arg.replace("{file}", file));
        let program = args.next().context("record.command is empty")?;
        let child = Command::new(&program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting recorder `{program}`"))?;
        Ok(Self { child, path })
    }

    /// Interrupts the recorder so it finalises the file, then returns the audio.
    pub async fn finish(mut self) -> Result<Vec<u8>> {
        if let Some(pid) = self.child.id() {
            // Already-exited recorders make this fail; the read below reports why.
            let _ = kill(Pid::from_raw(pid as i32), Signal::SIGINT);
        }
        if tokio::time::timeout(Duration::from_secs(3), self.child.wait()).await.is_err() {
            self.child.kill().await.ok();
        }
        let bytes = tokio::fs::read(&self.path).await;
        tokio::fs::remove_file(&self.path).await.ok();
        let bytes = bytes.with_context(|| format!("reading recording {}", self.path.display()))?;
        if bytes.is_empty() {
            bail!("the recorder wrote no audio");
        }
        Ok(bytes)
    }

    pub async fn discard(mut self) {
        self.child.kill().await.ok();
        tokio::fs::remove_file(&self.path).await.ok();
    }
}

/// Where the next recording is written: the private runtime directory when there is one.
pub fn recording_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(format!("cyhm-{}.wav", std::process::id()))
}
