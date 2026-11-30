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

/// Length of a WAV clip in seconds, or `None` if `bytes` is not a WAV file.
/// Tolerates the zero or oversized data length left by an interrupted recorder.
pub fn wav_seconds(bytes: &[u8]) -> Option<f32> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut byte_rate = None;
    let mut offset = 12;
    while offset + 8 <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().ok()?) as usize;
        let body = offset + 8;
        match id {
            b"fmt " if body + 12 <= bytes.len() => {
                byte_rate = Some(u32::from_le_bytes(bytes[body + 8..body + 12].try_into().ok()?));
            }
            b"data" => {
                let available = bytes.len() - body;
                let length = if size == 0 || size > available { available } else { size };
                return Some(length as f32 / byte_rate.filter(|rate| *rate > 0)? as f32);
            }
            _ => {}
        }
        offset = body + size + (size & 1);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(data_len: u32, claimed_len: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(b"RIFF\0\0\0\0WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes()); // PCM
        bytes.extend(1u16.to_le_bytes()); // mono
        bytes.extend(16000u32.to_le_bytes());
        bytes.extend(32000u32.to_le_bytes()); // byte rate
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(claimed_len.to_le_bytes());
        bytes.resize(bytes.len() + data_len as usize, 0);
        bytes
    }

    #[test]
    fn measures_wav_length() {
        assert_eq!(wav_seconds(&wav(64000, 64000)), Some(2.0));
    }

    #[test]
    fn tolerates_unfinalised_headers() {
        assert_eq!(wav_seconds(&wav(16000, 0)), Some(0.5));
        assert_eq!(wav_seconds(&wav(16000, u32::MAX)), Some(0.5));
    }

    #[test]
    fn rejects_other_formats() {
        assert_eq!(wav_seconds(b"OggS not a wav file at all"), None);
    }
}
