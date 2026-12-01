//! Audio in, clean text out: transcribe, then polish, falling back across profiles.

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use futures_util::future::join_all;
use serde::Serialize;

use crate::config::{Config, LlmConfig};
use crate::stt::Audio;
use crate::{format, llm, prompt, stt};

#[derive(Debug, Clone, Serialize)]
pub struct Dictation {
    /// The text to insert.
    pub text: String,
    /// The transcript exactly as transcribed, before formatting commands and cleanup.
    pub raw: String,
    /// Profile whose backends produced `text`.
    pub profile: String,
    /// False when `text` is the raw transcript.
    pub polished: bool,
    /// Backend failures that were recovered from, in the order they happened.
    pub warnings: Vec<String>,
    pub stt_ms: u64,
    pub llm_ms: u64,
    /// Loudest 50 ms of the clip in dBFS, when it could be measured.
    pub speech_dbfs: Option<f32>,
    /// True when the clip was too quiet to transcribe, so `text` is empty.
    pub silent: bool,
    /// Set when the dictation was saved to the history, so feedback can name it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

pub struct Pipeline {
    config: Config,
    http: reqwest::Client,
}

impl Pipeline {
    pub fn new(config: Config) -> Result<Self> {
        let http = reqwest::Client::builder().connect_timeout(Duration::from_secs(5)).build()?;
        Ok(Self { config, http })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Runs one named speech-to-text backend, with no fallback.
    pub async fn transcribe_with(&self, backend: &str, audio: &Audio, hints: &[String]) -> Result<String> {
        let config =
            self.config.stt.get(backend).ok_or_else(|| anyhow!("unknown stt backend `{backend}`"))?;
        stt::transcribe(&self.http, config, audio, hints).await
    }

    /// Runs one named LLM backend on a system and user message, with no fallback.
    pub async fn complete_with(&self, backend: &str, system: &str, user: &str) -> Result<String> {
        let config =
            self.config.llm.get(backend).ok_or_else(|| anyhow!("unknown llm backend `{backend}`"))?;
        llm::complete(&self.http, config, system, user).await
    }

    /// Transcribes and polishes `audio`, starting with `profile` and moving down
    /// the fallback list when a backend fails. A transcript is never thrown
    /// away: if every LLM fails, the raw transcript is returned.
    ///
    /// A clip quieter than `[record] silence_dbfs` gives empty text without
    /// reaching any backend: Whisper invents a sentence for silence.
    pub async fn dictate(&self, profile: &str, audio: &Audio) -> Result<Dictation> {
        let level = audio.speech_level().map(|level| level.loudest_dbfs);
        if let Some(loudest) = level
            && loudest < self.config.record.silence_dbfs
        {
            self.config.profile_chain(profile)?;
            return Ok(Dictation {
                text: String::new(),
                raw: String::new(),
                profile: profile.to_owned(),
                polished: false,
                warnings: Vec::new(),
                stt_ms: 0,
                llm_ms: 0,
                speech_dbfs: level,
                silent: true,
                id: None,
            });
        }
        let mut dictation = self.run(profile, Some(audio), None).await?;
        dictation.speech_dbfs = level;
        Ok(dictation)
    }

    /// Polishes text that is already transcribed.
    pub async fn polish(&self, profile: &str, raw: &str) -> Result<Dictation> {
        self.run(profile, None, Some(raw.trim().to_owned())).await
    }

    /// Cleans each line of `text` on its own, all at once, and rebuilds the
    /// layout in code. Small models flatten line breaks they are shown, so the
    /// model never sees one. List markers are kept out of the model's view too.
    async fn polish_lines(&self, llm: &LlmConfig, system: &str, text: &str) -> Result<String> {
        let lines: Vec<(&str, &str)> = text
            .lines()
            .map(|line| match line.strip_prefix("- ") {
                Some(item) => ("- ", item),
                None => ("", line),
            })
            .collect();
        let requests = lines.iter().filter(|(_, line)| !line.trim().is_empty()).map(|(_, line)| async move {
            let reply = llm::complete(&self.http, llm, system, &prompt::user_message(line)).await?;
            let text = prompt::accept_reply(line, &reply)
                .ok_or_else(|| anyhow!("reply rejected as not a cleanup: {}", reply.trim()))?;
            // One line in, one line out, whatever the model did.
            anyhow::Ok(text.split_whitespace().collect::<Vec<_>>().join(" "))
        });
        let mut replies = join_all(requests).await.into_iter();
        let mut output = Vec::with_capacity(lines.len());
        for (marker, line) in &lines {
            if line.trim().is_empty() {
                output.push(String::new());
            } else {
                output.push(format!("{marker}{}", replies.next().expect("one reply per line")?));
            }
        }
        Ok(output.join("\n"))
    }

    async fn run(&self, first: &str, audio: Option<&Audio>, mut raw: Option<String>) -> Result<Dictation> {
        let config = &self.config;
        let chain = config.profile_chain(first)?;
        let system = prompt::system_prompt(&config.polish);
        let mut warnings = Vec::new();
        let mut stt_ms = 0;
        // Profile that produced the transcript, for the raw-text fallback.
        let mut raw_profile = first;
        // Backends that already failed for this request; profiles can share them.
        let mut failed_stt: Vec<&str> = Vec::new();
        let mut failed_llm: Vec<&str> = Vec::new();

        for name in chain {
            let profile = &config.profiles[name];

            if raw.is_none() {
                if failed_stt.contains(&profile.stt.as_str()) {
                    continue;
                }
                let audio = audio.expect("audio is present whenever raw is not");
                let started = Instant::now();
                let backend = &config.stt[&profile.stt];
                match stt::transcribe(&self.http, backend, audio, &config.polish.vocabulary).await {
                    Ok(text) => {
                        stt_ms = started.elapsed().as_millis() as u64;
                        raw = Some(text);
                        raw_profile = name;
                    }
                    Err(error) => {
                        warnings.push(format!("stt `{}`: {error:#}", profile.stt));
                        failed_stt.push(&profile.stt);
                        continue;
                    }
                }
            }
            let transcript = raw.as_deref().expect("set above");
            let formatted = format::apply_commands(transcript);

            let done = |text: String, polished, llm_ms, warnings| Dictation {
                text,
                raw: transcript.to_owned(),
                profile: name.to_owned(),
                polished,
                warnings,
                stt_ms,
                llm_ms,
                speech_dbfs: None,
                silent: false,
                id: None,
            };
            // Nothing was said, or this profile asks for the raw transcript.
            let Some(llm_name) = profile.llm.as_deref().filter(|_| !formatted.is_empty()) else {
                return Ok(done(formatted, false, 0, warnings));
            };

            if failed_llm.contains(&llm_name) {
                continue;
            }
            failed_llm.push(llm_name);
            let started = Instant::now();
            match self.polish_lines(&config.llm[llm_name], &system, &formatted).await {
                Ok(text) => {
                    let llm_ms = started.elapsed().as_millis() as u64;
                    return Ok(done(text, true, llm_ms, warnings));
                }
                Err(error) => warnings.push(format!("llm `{llm_name}`: {error:#}")),
            }
        }

        match raw {
            Some(text) => Ok(Dictation {
                text: format::apply_commands(&text),
                raw: text,
                profile: raw_profile.to_owned(),
                polished: false,
                warnings,
                stt_ms,
                llm_ms: 0,
                speech_dbfs: None,
                silent: false,
                id: None,
            }),
            None => Err(anyhow!("every speech-to-text backend failed: {}", warnings.join("; "))),
        }
    }
}
