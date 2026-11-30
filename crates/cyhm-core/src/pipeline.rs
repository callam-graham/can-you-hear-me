//! Audio in, clean text out: transcribe, then polish, falling back across profiles.

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde::Serialize;

use crate::config::Config;
use crate::stt::Audio;
use crate::{llm, prompt, stt};

#[derive(Debug, Clone, Serialize)]
pub struct Dictation {
    /// The text to insert.
    pub text: String,
    /// The transcript before cleanup.
    pub raw: String,
    /// Profile whose backends produced `text`.
    pub profile: String,
    /// False when `text` is the raw transcript.
    pub polished: bool,
    /// Backend failures that were recovered from, in the order they happened.
    pub warnings: Vec<String>,
    pub stt_ms: u64,
    pub llm_ms: u64,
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
        let config = self.config.stt.get(backend).ok_or_else(|| anyhow!("unknown stt backend `{backend}`"))?;
        stt::transcribe(&self.http, config, audio, hints).await
    }

    /// Runs one named LLM backend on a system and user message, with no fallback.
    pub async fn complete_with(&self, backend: &str, system: &str, user: &str) -> Result<String> {
        let config = self.config.llm.get(backend).ok_or_else(|| anyhow!("unknown llm backend `{backend}`"))?;
        llm::complete(&self.http, config, system, user).await
    }

    /// Transcribes and polishes `audio`, starting with `profile` and moving down
    /// the fallback list when a backend fails. A transcript is never thrown
    /// away: if every LLM fails, the raw transcript is returned.
    pub async fn dictate(&self, profile: &str, audio: &Audio) -> Result<Dictation> {
        self.run(profile, Some(audio), None).await
    }

    /// Polishes text that is already transcribed.
    pub async fn polish(&self, profile: &str, raw: &str) -> Result<Dictation> {
        self.run(profile, None, Some(raw.trim().to_owned())).await
    }

    async fn run(
        &self,
        first: &str,
        audio: Option<&Audio>,
        mut raw: Option<String>,
    ) -> Result<Dictation> {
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

            let done = |text: String, polished, llm_ms, warnings| Dictation {
                text,
                raw: transcript.to_owned(),
                profile: name.to_owned(),
                polished,
                warnings,
                stt_ms,
                llm_ms,
            };
            // Nothing was said, or this profile asks for the raw transcript.
            let Some(llm_name) = profile.llm.as_deref().filter(|_| !transcript.is_empty()) else {
                return Ok(done(transcript.to_owned(), false, 0, warnings));
            };

            if failed_llm.contains(&llm_name) {
                continue;
            }
            failed_llm.push(llm_name);
            let started = Instant::now();
            let user = prompt::user_message(transcript);
            match llm::complete(&self.http, &config.llm[llm_name], &system, &user).await {
                Ok(reply) => match prompt::accept_reply(transcript, &reply) {
                    Some(text) => {
                        let llm_ms = started.elapsed().as_millis() as u64;
                        return Ok(done(text, true, llm_ms, warnings));
                    }
                    None => warnings.push(format!("llm `{llm_name}`: reply rejected as not a cleanup")),
                },
                Err(error) => warnings.push(format!("llm `{llm_name}`: {error:#}")),
            }
        }

        match raw {
            Some(text) => Ok(Dictation {
                raw: text.clone(),
                text,
                profile: raw_profile.to_owned(),
                polished: false,
                warnings,
                stt_ms,
                llm_ms: 0,
            }),
            None => Err(anyhow!("every speech-to-text backend failed: {}", warnings.join("; "))),
        }
    }
}
