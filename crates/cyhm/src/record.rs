//! Microphone capture through an external recorder process.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use tokio::process::{Child, Command};

pub struct Recording {
    child: Child,
    path: PathBuf,
    started: Instant,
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
        Ok(Self { child, path, started: Instant::now() })
    }

    /// Interrupts the recorder so it finalises the file, then returns the
    /// audio. Returns `None` for a press shorter than `min_seconds` that the
    /// recorder had not yet written anything for: `pw-record` takes a moment
    /// to create its file, and a quick double press is not worth an error.
    pub async fn finish(mut self, min_seconds: f32) -> Result<Option<Vec<u8>>> {
        let exited_early = self.child.try_wait()?;
        if exited_early.is_none()
            && let Some(pid) = self.child.id()
        {
            let _ = kill(Pid::from_raw(pid as i32), Signal::SIGINT);
        }
        if tokio::time::timeout(Duration::from_secs(3), self.child.wait()).await.is_err() {
            self.child.kill().await.ok();
        }
        let bytes = tokio::fs::read(&self.path).await;
        tokio::fs::remove_file(&self.path).await.ok();
        if let Some(status) = exited_early
            && !status.success()
        {
            bail!("the recorder exited by itself ({status}); run record.command by hand to see why");
        }
        let accidental = self.started.elapsed().as_secs_f32() < min_seconds;
        match bytes {
            Ok(bytes) if !bytes.is_empty() => Ok(Some(bytes)),
            _ if accidental => Ok(None),
            Ok(_) => bail!("the recorder wrote no audio"),
            Err(error) => Err(error).with_context(|| format!("reading recording {}", self.path.display())),
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    fn path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("cyhm-test-{}-{name}.wav", std::process::id()))
    }

    #[tokio::test]
    async fn a_quick_press_before_any_audio_is_ignored() {
        let recording = Recording::start(&strings(&["sleep", "10"]), path("quick")).unwrap();
        assert_eq!(recording.finish(0.4).await.unwrap(), None);
    }

    #[tokio::test]
    async fn no_audio_after_a_real_press_is_an_error() {
        let recording = Recording::start(&strings(&["sleep", "10"]), path("long")).unwrap();
        let error = recording.finish(0.0).await.unwrap_err();
        assert!(format!("{error:#}").contains("reading recording"), "{error:#}");
    }

    #[tokio::test]
    async fn a_failing_recorder_is_reported() {
        let recording = Recording::start(&strings(&["false"]), path("false")).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let error = recording.finish(0.4).await.unwrap_err();
        assert!(error.to_string().contains("exited by itself"), "{error:#}");
    }

    #[tokio::test]
    async fn the_recorded_file_is_returned_and_removed() {
        let target = path("copy");
        let source = path("source");
        std::fs::write(&source, b"RIFF audio").unwrap();
        let command = strings(&["cp", source.to_str().unwrap(), "{file}"]);
        let recording = Recording::start(&command, target.clone()).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(recording.finish(0.4).await.unwrap().as_deref(), Some(&b"RIFF audio"[..]));
        assert!(!target.exists());
        std::fs::remove_file(source).ok();
    }
}
