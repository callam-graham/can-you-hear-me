//! Configuration: named speech-to-text and LLM backends, combined into profiles.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Profile used unless one is chosen at runtime.
    pub profile: String,
    /// Profiles tried, in order, when the active one fails.
    #[serde(default)]
    pub fallback: Vec<String>,
    pub profiles: BTreeMap<String, Profile>,
    #[serde(default)]
    pub stt: BTreeMap<String, SttConfig>,
    #[serde(default)]
    pub llm: BTreeMap<String, LlmConfig>,
    #[serde(default)]
    pub polish: PolishConfig,
    #[serde(default)]
    pub record: RecordConfig,
    #[serde(default)]
    pub output: OutputConfig,
    pub server: Option<ServerConfig>,
    #[serde(default)]
    pub on_demand: OnDemandConfig,
    /// Saves dictations and feedback on them, for evals and fine-tuning.
    /// Off unless the section is present.
    pub history: Option<HistoryConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub stt: String,
    /// Omit to insert the raw transcript without cleanup.
    pub llm: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SttConfig {
    /// Any server with an OpenAI-style `POST {base_url}/audio/transcriptions`:
    /// whisper.cpp's `whisper-server`, speaches, OpenRouter, Groq, OpenAI.
    Openai {
        base_url: String,
        #[serde(default)]
        model: String,
        api_key_env: Option<String>,
        api_key_file: Option<PathBuf>,
        /// ISO-639-1 code. Auto-detected when omitted.
        language: Option<String>,
        #[serde(default = "default_timeout")]
        timeout_secs: u64,
        /// Server to start when it is needed and stop when idle, so it holds
        /// no memory in between. It must listen at `base_url`. Leave empty to
        /// run the server yourself.
        #[serde(default)]
        command: Vec<String>,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum LlmConfig {
    /// Any server with an OpenAI-style `POST {base_url}/chat/completions`:
    /// Ollama, llama.cpp, OpenRouter.
    Openai {
        base_url: String,
        model: String,
        api_key_env: Option<String>,
        api_key_file: Option<PathBuf>,
        /// Extra fields merged into the request body, e.g. `temperature = 0`.
        #[serde(default)]
        extra: serde_json::Map<String, serde_json::Value>,
        #[serde(default = "default_timeout")]
        timeout_secs: u64,
        /// Ollama only: load the model when recording starts and unload it
        /// when idle, instead of leaving that to Ollama's own timer.
        #[serde(default)]
        on_demand: bool,
        /// Server to start when it is needed and stop when idle, such as
        /// llama.cpp's `llama-server`. It must listen at `base_url`, and is
        /// ready once `GET {base_url}/models` succeeds. Leave empty to run the
        /// server yourself.
        #[serde(default)]
        command: Vec<String>,
    },
    /// The `claude` CLI in print mode, using whatever login it already has.
    ClaudeCli {
        #[serde(default = "default_claude_command")]
        command: String,
        #[serde(default = "default_claude_model")]
        model: String,
        #[serde(default = "default_timeout")]
        timeout_secs: u64,
    },
}

/// Reads a secret from an environment variable or a file. Both unset means none.
pub fn resolve_secret(env: Option<&str>, file: Option<&Path>) -> Result<Option<String>> {
    if let Some(var) = env {
        let secret = std::env::var(var).with_context(|| format!("${var} is not set"))?;
        return Ok(Some(secret.trim().to_owned()));
    }
    if let Some(path) = file {
        let path = expand_home(path);
        let secret = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        return Ok(Some(secret.trim().to_owned()));
    }
    Ok(None)
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolishConfig {
    /// Names and terms to spell correctly. Also sent to the transcriber as a hint.
    #[serde(default)]
    pub vocabulary: Vec<String>,
    /// Extra instructions appended to the cleanup prompt.
    #[serde(default)]
    pub instructions: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordConfig {
    /// Recorder command; `{file}` is replaced with the WAV path. It must write a
    /// WAV file and finalise it on SIGINT.
    #[serde(default = "default_record_command")]
    pub command: Vec<String>,
    /// Recordings shorter than this are discarded as accidental presses.
    #[serde(default = "default_min_seconds")]
    pub min_seconds: f32,
    /// Recording stops by itself after this long.
    #[serde(default = "default_max_seconds")]
    pub max_seconds: u64,
    /// Clips whose loudest 50 ms stay below this level (in dBFS) are treated
    /// as silence and never transcribed, since Whisper invents text for
    /// silence. Applies to 16-bit PCM WAV from any source. `-inf` turns it off.
    #[serde(default = "default_silence_dbfs")]
    pub silence_dbfs: f32,
}

impl Default for RecordConfig {
    fn default() -> Self {
        Self {
            command: default_record_command(),
            min_seconds: default_min_seconds(),
            max_seconds: default_max_seconds(),
            silence_dbfs: default_silence_dbfs(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputMethod {
    /// Type the text into the focused window.
    Type,
    /// Copy to the clipboard, then send the paste shortcut.
    Paste,
    /// Copy to the clipboard only.
    Clipboard,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputConfig {
    #[serde(default = "default_output_method")]
    pub method: OutputMethod,
    /// Receives the text on stdin.
    #[serde(default = "default_type_command")]
    pub type_command: Vec<String>,
    /// Receives the text on stdin.
    #[serde(default = "default_copy_command")]
    pub copy_command: Vec<String>,
    #[serde(default = "default_paste_command")]
    pub paste_command: Vec<String>,
    /// Pressed for each line break when typing, instead of typing it: a plain
    /// Enter submits the message in many chat apps. Empty types line breaks as is.
    #[serde(default = "default_newline_command")]
    pub newline_command: Vec<String>,
    /// Appended to every result, e.g. `" "` to keep dictating sentence after sentence.
    #[serde(default)]
    pub append: String,
    /// Desktop notification command for errors; the message is appended as the last argument.
    #[serde(default = "default_notify_command")]
    pub notify_command: Vec<String>,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            method: default_output_method(),
            type_command: default_type_command(),
            copy_command: default_copy_command(),
            paste_command: default_paste_command(),
            newline_command: default_newline_command(),
            append: String::new(),
            notify_command: default_notify_command(),
        }
    }
}

/// When backends marked as on demand are released.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OnDemandConfig {
    /// Stop on-demand servers and unload on-demand models after this long
    /// without dictation.
    #[serde(default = "default_idle_seconds")]
    pub idle_seconds: u64,
}

impl Default for OnDemandConfig {
    fn default() -> Self {
        Self { idle_seconds: default_idle_seconds() }
    }
}

/// Where dictations are saved, and how long their audio is kept.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryConfig {
    /// One JSONL file per month, and an `audio/` folder.
    #[serde(default = "default_history_dir")]
    pub dir: PathBuf,
    /// Save each recording, which training a speech-to-text model needs.
    #[serde(default = "default_true")]
    pub keep_audio: bool,
    /// Delete audio after this many days unless it has feedback. 0 keeps it all.
    #[serde(default = "default_audio_days")]
    pub audio_days: u64,
    /// Compresses a saved WAV; `{in}` and `{out}` are replaced with paths,
    /// and `{out}` ends in `.ogg`. Empty keeps the WAV.
    #[serde(default = "default_encode_command")]
    pub encode_command: Vec<String>,
    /// Passages to read aloud, one per line, for training a speech-to-text
    /// model: unlike a dictation, a reading's exact words are known. Served
    /// at `GET /v1/script`; recordings go to `POST /v1/reading`.
    pub script: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// Address for the HTTP API that phones and other devices use.
    pub listen: String,
    /// Environment variable holding the bearer token clients must send.
    pub token_env: Option<String>,
    /// File holding the bearer token, as an alternative to `token_env`.
    pub token_file: Option<PathBuf>,
}

fn default_history_dir() -> PathBuf {
    "~/.local/share/cyhm/history".into()
}
fn default_true() -> bool {
    true
}
fn default_audio_days() -> u64 {
    30
}
fn default_encode_command() -> Vec<String> {
    ["ffmpeg", "-loglevel", "error", "-i", "{in}", "-c:a", "libopus", "-b:a", "32k", "{out}"]
        .map(String::from)
        .into()
}
fn default_timeout() -> u64 {
    30
}
fn default_idle_seconds() -> u64 {
    120
}
fn default_claude_command() -> String {
    "claude".into()
}
fn default_claude_model() -> String {
    "haiku".into()
}
fn default_min_seconds() -> f32 {
    0.4
}
fn default_max_seconds() -> u64 {
    300
}
fn default_silence_dbfs() -> f32 {
    -50.0
}
fn default_output_method() -> OutputMethod {
    OutputMethod::Type
}
fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}
fn default_record_command() -> Vec<String> {
    strings(&["pw-record", "--rate", "16000", "--channels", "1", "--format", "s16", "{file}"])
}
fn default_type_command() -> Vec<String> {
    strings(&["wtype", "-"])
}
fn default_copy_command() -> Vec<String> {
    strings(&["wl-copy"])
}
fn default_paste_command() -> Vec<String> {
    strings(&["wtype", "-M", "ctrl", "v", "-m", "ctrl"])
}
fn default_newline_command() -> Vec<String> {
    strings(&["wtype", "-M", "shift", "-k", "Return", "-m", "shift"])
}
fn default_notify_command() -> Vec<String> {
    strings(&["notify-send", "--app-name=cyhm", "cyhm"])
}

/// Replaces a leading `~` with the home directory.
pub fn expand_home(path: &Path) -> PathBuf {
    match (path.strip_prefix("~"), std::env::var_os("HOME")) {
        (Ok(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => path.to_owned(),
    }
}

impl Config {
    /// `$XDG_CONFIG_HOME/cyhm/config.toml`, falling back to `~/.config`.
    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| expand_home(Path::new("~/.config")));
        base.join("cyhm/config.toml")
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading config {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("in config {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let config: Config = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        for name in std::iter::once(&self.profile).chain(&self.fallback) {
            if !self.profiles.contains_key(name) {
                bail!("profile `{name}` is not defined under [profiles]");
            }
        }
        for (name, profile) in &self.profiles {
            if !self.stt.contains_key(&profile.stt) {
                bail!("profile `{name}` uses undefined stt backend `{}`", profile.stt);
            }
            if let Some(llm) = &profile.llm
                && !self.llm.contains_key(llm)
            {
                bail!("profile `{name}` uses undefined llm backend `{llm}`");
            }
        }
        for (name, llm) in &self.llm {
            if let LlmConfig::Openai { on_demand: true, command, .. } = llm
                && !command.is_empty()
            {
                bail!("llm `{name}` sets both `on_demand` (for Ollama) and `command`; use one");
            }
        }
        if let Some(history) = &self.history
            && !history.encode_command.is_empty()
            && !["{in}", "{out}"].iter().all(|slot| history.encode_command.iter().any(|arg| arg == slot))
        {
            bail!("[history] encode_command needs both `{{in}}` and `{{out}}` arguments");
        }
        Ok(())
    }

    /// The given profile followed by the fallbacks, without repeats.
    pub fn profile_chain(&self, first: &str) -> Result<Vec<&str>> {
        let (first, _) =
            self.profiles.get_key_value(first).ok_or_else(|| anyhow!("unknown profile `{first}`"))?;
        let mut chain = vec![first.as_str()];
        for name in &self.fallback {
            if !chain.contains(&name.as_str()) {
                chain.push(name);
            }
        }
        Ok(chain)
    }
}

impl ServerConfig {
    pub fn token(&self) -> Result<String> {
        let token = resolve_secret(self.token_env.as_deref(), self.token_file.as_deref())?
            .ok_or_else(|| anyhow!("[server] needs token_env or token_file"))?;
        if token.len() < 16 {
            bail!("the server token must be at least 16 characters");
        }
        Ok(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../config.example.toml");

    #[test]
    fn example_config_is_valid() {
        let config = Config::parse(EXAMPLE).unwrap();
        assert_eq!(config.profile_chain("local").unwrap(), ["local", "claude", "openrouter"]);
        assert_eq!(config.profile_chain("claude").unwrap(), ["claude", "openrouter"]);
        assert!(config.profile_chain("nope").is_err());
    }

    #[test]
    fn rejects_dangling_references_and_typos() {
        let dangling = EXAMPLE.replace("llm = \"ollama\"", "llm = \"missing\"");
        assert!(Config::parse(&dangling).unwrap_err().to_string().contains("missing"));
        let typo = EXAMPLE.replace("min_seconds", "min_secs");
        assert!(Config::parse(&typo).is_err());
    }

    #[test]
    fn history_is_off_unless_configured() {
        let config = Config::parse(EXAMPLE).unwrap();
        let history = config.history.expect("the example turns history on");
        assert!(history.keep_audio);
        assert_eq!(history.audio_days, 30);
        let without = EXAMPLE.replace("[history]", "[history-removed]");
        assert!(Config::parse(&without).is_err(), "unknown sections are still rejected");
        let no_slot =
            EXAMPLE.replace("[history]\n", "[history]\nencode_command = [\"cp\", \"{in}\", \"x\"]\n");
        assert!(Config::parse(&no_slot).unwrap_err().to_string().contains("{out}"));
    }

    #[test]
    fn an_llm_is_either_ollama_on_demand_or_a_command() {
        let config = Config::parse(EXAMPLE).unwrap();
        let Some(LlmConfig::Openai { command, .. }) = config.llm.get("llama") else {
            panic!("the example has a llama-server backend");
        };
        assert_eq!(command[0], "llama-server");
        let both = EXAMPLE.replace("[llm.llama]\n", "[llm.llama]\non_demand = true\n");
        assert!(Config::parse(&both).unwrap_err().to_string().contains("use one"));
    }
}
