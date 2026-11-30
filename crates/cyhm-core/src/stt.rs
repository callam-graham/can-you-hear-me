//! Speech-to-text backends.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::multipart::{Form, Part};
use serde::Deserialize;

use crate::config::{SttConfig, resolve_secret};
use crate::wav;

/// An encoded audio clip, passed to the backend as-is.
#[derive(Debug, Clone)]
pub struct Audio {
    pub bytes: Vec<u8>,
    /// File extension naming the container: `wav`, `ogg`, `m4a`, `webm`, ...
    pub format: String,
}

impl Audio {
    pub fn wav(bytes: Vec<u8>) -> Self {
        Self { bytes, format: "wav".into() }
    }

    /// Maps an HTTP `Content-Type` to a clip, defaulting to WAV.
    pub fn from_content_type(content_type: Option<&str>, bytes: Vec<u8>) -> Self {
        let subtype = content_type
            .and_then(|ct| ct.split(';').next())
            .and_then(|ct| ct.trim().strip_prefix("audio/"))
            .unwrap_or("wav");
        let format = match subtype {
            "x-wav" | "wave" | "vnd.wave" => "wav",
            "mpeg" => "mp3",
            "mp4" | "x-m4a" | "aac" => "m4a",
            other => other,
        };
        Self { bytes, format: format.to_owned() }
    }

    /// Length in seconds, when the clip is a WAV file.
    pub fn seconds(&self) -> Option<f32> {
        wav::seconds(&self.bytes)
    }

    /// Loudness, when the clip is a 16-bit PCM WAV. Compressed formats (a phone
    /// may send m4a or ogg) give `None`, and are transcribed unchecked.
    pub fn speech_level(&self) -> Option<wav::Level> {
        wav::level(&self.bytes)
    }
}

#[derive(Deserialize)]
struct Transcription {
    text: String,
}

pub async fn transcribe(
    http: &reqwest::Client,
    config: &SttConfig,
    audio: &Audio,
    vocabulary: &[String],
) -> Result<String> {
    match config {
        SttConfig::Openai { base_url, model, api_key_env, api_key_file, language, timeout_secs, .. } => {
            let file = Part::bytes(audio.bytes.clone())
                .file_name(format!("audio.{}", audio.format))
                .mime_str(&format!("audio/{}", audio.format))?;
            let mut form = Form::new().part("file", file).text("response_format", "json");
            if !model.is_empty() {
                form = form.text("model", model.clone());
            }
            if let Some(language) = language {
                form = form.text("language", language.clone());
            }
            if !vocabulary.is_empty() {
                form = form.text("prompt", vocabulary.join(", "));
            }
            let url = format!("{}/audio/transcriptions", base_url.trim_end_matches('/'));
            let mut request =
                http.post(&url).multipart(form).timeout(Duration::from_secs(*timeout_secs));
            if let Some(key) = resolve_secret(api_key_env.as_deref(), api_key_file.as_deref())? {
                request = request.bearer_auth(key);
            }
            let response = request.send().await?;
            let status = response.status();
            let body = response.text().await?;
            if !status.is_success() {
                bail!("{url} returned {status}: {}", body.trim());
            }
            let parsed: Transcription = serde_json::from_str(&body)
                .with_context(|| format!("unexpected transcription response: {body}"))?;
            Ok(parsed.text.trim().to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_types_map_to_formats() {
        let format = |ct| Audio::from_content_type(ct, Vec::new()).format;
        assert_eq!(format(None), "wav");
        assert_eq!(format(Some("audio/x-wav")), "wav");
        assert_eq!(format(Some("audio/ogg; codecs=opus")), "ogg");
        assert_eq!(format(Some("audio/mp4")), "m4a");
        assert_eq!(format(Some("application/octet-stream")), "wav");
    }
}
