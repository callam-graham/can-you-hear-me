//! Saves dictations and the feedback given on them, so real mistakes can
//! become eval cases and, later, training data for models tuned to one voice.
//!
//! The store is append-only: `YYYY-MM.jsonl` files of `dictation`,
//! `feedback` and `reading` events, plus `audio/<id>.<ext>`. A reading is a
//! passage of `[history] script` read aloud: its exact words are known, which
//! training a speech-to-text model needs and a dictation can't give. Feedback is its own event
//! naming a dictation's id, so nothing is rewritten, and the folders of
//! several machines (the desktop, a homelab server) can be merged by
//! concatenating them. `export` joins each dictation with its feedback.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use cyhm_core::config::{HistoryConfig, expand_home};
use cyhm_core::{Audio, Dictation};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

/// How often old audio is looked for; deleting it is not urgent.
const PRUNE_EVERY: Duration = Duration::from_secs(3600);

pub struct History {
    config: HistoryConfig,
    dir: PathBuf,
    /// The machine that ran the pipeline.
    host: String,
    paused: AtomicBool,
    /// Serialises appends, so concurrent events never interleave within a line.
    write: Mutex<()>,
    last_prune: SyncMutex<Option<Instant>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Rating {
    Good,
    Bad,
}

/// A verdict on a dictation: a rating, the text that should have come out, or both.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Feedback {
    /// The dictation's id. The daemon fills in its last dictation when omitted.
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub rating: Option<Rating>,
    /// What the text should have been.
    #[serde(default)]
    pub text: Option<String>,
}

impl History {
    pub fn open(config: &HistoryConfig) -> Result<Arc<Self>> {
        let dir = expand_home(&config.dir);
        std::fs::create_dir_all(dir.join("audio")).with_context(|| format!("creating {}", dir.display()))?;
        // It holds everything ever dictated, so only its owner may read it.
        std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .with_context(|| format!("making {} private", dir.display()))?;
        let host = nix::unistd::gethostname()
            .ok()
            .and_then(|name| name.into_string().ok())
            .unwrap_or_else(|| "unknown".into());
        Ok(Arc::new(Self {
            config: config.clone(),
            dir,
            host,
            paused: AtomicBool::new(false),
            write: Mutex::new(()),
            last_prune: SyncMutex::new(None),
        }))
    }

    pub fn paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Stops saving dictations until `set_paused(false)`, for dictating
    /// something private. Feedback is still saved: it is always deliberate.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Saves `dictation` and its audio in the background and returns the id
    /// it is saved under, or `None` when nothing is saved (paused, or no
    /// text). `client` names the device that sent it, for the HTTP API.
    pub fn record(
        self: &Arc<Self>,
        source: &str,
        client: Option<&str>,
        dictation: &Dictation,
        audio: Option<Audio>,
    ) -> Option<String> {
        if self.paused() || dictation.silent || dictation.text.is_empty() {
            return None;
        }
        let now = SystemTime::now();
        let id = new_id(now);
        let mut event = json!({
            "event": "dictation",
            "id": id,
            "time": rfc3339(now),
            "host": self.host,
            "source": source,
            "client": client,
            "profile": dictation.profile,
            "raw": dictation.raw,
            "text": dictation.text,
            "polished": dictation.polished,
            "warnings": dictation.warnings,
            "stt_ms": dictation.stt_ms,
            "llm_ms": dictation.llm_ms,
            "speech_dbfs": dictation.speech_dbfs,
            "audio": null,
        });
        let history = self.clone();
        let audio = audio.filter(|_| self.config.keep_audio);
        let id_for_task = id.clone();
        tokio::spawn(async move {
            if let Some(audio) = audio {
                match history.save_audio(&id_for_task, audio).await {
                    Ok(path) => event["audio"] = path.into(),
                    Err(error) => eprintln!("cyhm: saving audio for {id_for_task}: {error:#}"),
                }
            }
            if let Err(error) = history.append(now, &event).await {
                eprintln!("cyhm: saving dictation {id_for_task}: {error:#}");
            }
            history.prune_if_due().await;
        });
        Some(id)
    }

    pub async fn feedback(&self, feedback: &Feedback) -> Result<()> {
        let Some(id) = &feedback.id else {
            bail!("feedback needs the dictation's id");
        };
        if !valid_id(id) {
            bail!("`{id}` is not a dictation id");
        }
        if feedback.rating.is_none() && feedback.text.is_none() {
            bail!("feedback needs a rating, the corrected text, or both");
        }
        let now = SystemTime::now();
        let event = json!({
            "event": "feedback",
            "id": id,
            "time": rfc3339(now),
            "host": self.host,
            "rating": feedback.rating,
            "text": feedback.text,
        });
        self.append(now, &event).await
    }

    /// The reading script's passages, each with how often it has been
    /// recorded, not counting misread ones.
    pub async fn script(&self) -> Result<Vec<Passage>> {
        let Some(path) = &self.config.script else {
            bail!("no reading script; set `script` under [history]");
        };
        let path = expand_home(path);
        let dir = self.dir.clone();
        tokio::task::spawn_blocking(move || {
            let text =
                std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            let events = read_events(&dir)?;
            // A reading rated bad was misread, so its passage still needs one.
            let misread: HashSet<&str> = events
                .iter()
                .filter(|event| event["event"] == "feedback" && event["rating"] == "bad")
                .filter_map(|event| event["id"].as_str())
                .collect();
            let mut recorded: HashMap<String, usize> = HashMap::new();
            for event in events.iter().filter(|event| {
                event["event"] == "reading" && !event["id"].as_str().is_some_and(|id| misread.contains(id))
            }) {
                if let Some(passage) = event["passage"].as_str() {
                    *recorded.entry(passage.to_owned()).or_default() += 1;
                }
            }
            Ok(parse_script(&text)
                .into_iter()
                .map(|(id, text)| Passage { recorded: recorded.get(&id).copied().unwrap_or(0), id, text })
                .collect())
        })
        .await?
    }

    /// Saves a recording of a script passage with what the speech-to-text
    /// model heard, and returns the event. Saved even while paused: reading
    /// is always deliberate. Written before returning, so the next
    /// `script()` already counts it.
    pub async fn record_reading(
        &self,
        client: Option<&str>,
        passage: &Passage,
        heard: &str,
        stt_ms: u64,
        audio: Audio,
    ) -> Result<Value> {
        let now = SystemTime::now();
        let id = new_id(now);
        let audio = self.save_audio(&id, audio).await?;
        let event = json!({
            "event": "reading",
            "id": id,
            "time": rfc3339(now),
            "host": self.host,
            "client": client,
            "passage": passage.id,
            "text": passage.text,
            "raw": heard,
            "wer": word_error_rate(&passage.text, heard),
            "stt_ms": stt_ms,
            "audio": audio,
        });
        self.append(now, &event).await?;
        Ok(event)
    }

    /// Writes the clip to `audio/`, compressing a WAV when an encoder is
    /// configured. Returns its path relative to the history folder.
    async fn save_audio(&self, id: &str, audio: Audio) -> Result<String> {
        let extension = if audio.format.chars().all(|c| c.is_ascii_alphanumeric()) {
            audio.format.as_str()
        } else {
            "bin"
        };
        let original = format!("audio/{id}.{extension}");
        tokio::fs::write(self.dir.join(&original), &audio.bytes)
            .await
            .with_context(|| format!("writing {original}"))?;
        let encoder = &self.config.encode_command;
        if extension != "wav" || encoder.is_empty() {
            return Ok(original);
        }
        let encoded = format!("audio/{id}.ogg");
        let (input, output) = (self.dir.join(&original), self.dir.join(&encoded));
        let args: Vec<_> = encoder
            .iter()
            .map(|arg| match arg.as_str() {
                "{in}" => input.clone().into_os_string(),
                "{out}" => output.clone().into_os_string(),
                _ => arg.into(),
            })
            .collect();
        let status = tokio::process::Command::new(&args[0])
            .args(&args[1..])
            .stdin(std::process::Stdio::null())
            .status()
            .await;
        match status {
            Ok(status) if status.success() => {
                tokio::fs::remove_file(&input).await.ok();
                Ok(encoded)
            }
            // The WAV is still there, so nothing is lost; it is just bigger.
            failed => {
                tokio::fs::remove_file(&output).await.ok();
                eprintln!("cyhm: compressing {original} with `{}` failed: {failed:?}", encoder[0]);
                Ok(original)
            }
        }
    }

    async fn append(&self, now: SystemTime, event: &Value) -> Result<()> {
        let path = self.dir.join(format!("{}.jsonl", &rfc3339(now)[..7]));
        let mut line = serde_json::to_string(event)?;
        line.push('\n');
        let _guard = self.write.lock().await;
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .await
            .with_context(|| format!("opening {}", path.display()))?;
        file.write_all(line.as_bytes()).await.with_context(|| format!("writing {}", path.display()))?;
        // tokio writes on a background thread; without this the line may not
        // be in the file yet when the caller (or the next reader) moves on.
        file.flush().await.with_context(|| format!("writing {}", path.display()))
    }

    async fn prune_if_due(self: &Arc<Self>) {
        if self.config.audio_days == 0 {
            return;
        }
        {
            let mut last = self.last_prune.lock().expect("not poisoned");
            if last.is_some_and(|last| last.elapsed() < PRUNE_EVERY) {
                return;
            }
            *last = Some(Instant::now());
        }
        let history = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            prune_audio(&history.dir, Duration::from_secs(history.config.audio_days * 86_400))
        })
        .await;
        match result {
            Ok(Ok(0)) => {}
            Ok(Ok(deleted)) => eprintln!("cyhm: deleted {deleted} old recordings with no feedback"),
            Ok(Err(error)) => eprintln!("cyhm: pruning old audio: {error:#}"),
            Err(error) => eprintln!("cyhm: pruning old audio: {error}"),
        }
    }
}

/// Deletes recordings older than `age` that have no feedback, and returns how
/// many. Recordings with feedback, and readings, are the ones worth training on.
fn prune_audio(dir: &Path, age: Duration) -> Result<usize> {
    let with_feedback: HashSet<String> = read_events(dir)?
        .into_iter()
        .filter(|event| event["event"] == "feedback" || event["event"] == "reading")
        .filter_map(|event| event["id"].as_str().map(String::from))
        .collect();
    let mut deleted = 0;
    for entry in std::fs::read_dir(dir.join("audio"))? {
        let path = entry?.path();
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let old = std::fs::metadata(&path)?.modified()?.elapsed().is_ok_and(|elapsed| elapsed > age);
        if old && !with_feedback.contains(id) {
            std::fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
            deleted += 1;
        }
    }
    Ok(deleted)
}

/// Every event in the history folder, oldest file first.
fn read_events(dir: &Path) -> Result<Vec<Value>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    files.sort();
    let mut events = Vec::new();
    for path in files {
        let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        for (number, line) in text.lines().enumerate().filter(|(_, line)| !line.trim().is_empty()) {
            // A line cut short by a crash is skipped rather than failing the export.
            match serde_json::from_str(line) {
                Ok(event) => events.push(event),
                Err(error) => eprintln!("cyhm: skipping {}:{}: {error}", path.display(), number + 1),
            }
        }
    }
    Ok(events)
}

/// Each dictation with its feedback folded in: the latest `rating` and
/// corrected `text` (as `corrected`) win. Feedback for unknown ids is dropped.
/// Readings are included too, and `kind` tells the two apart; a reading
/// rated `bad` was misread, so its text does not match its audio.
pub fn export(dir: &Path, only_with_feedback: bool) -> Result<Vec<Value>> {
    let events = read_events(&expand_home(dir))?;
    let mut feedback: HashMap<String, (Value, Value)> = HashMap::new();
    for event in events.iter().filter(|event| event["event"] == "feedback") {
        let Some(id) = event["id"].as_str() else { continue };
        let entry = feedback.entry(id.to_owned()).or_insert((Value::Null, Value::Null));
        if !event["rating"].is_null() {
            entry.0 = event["rating"].clone();
        }
        if !event["text"].is_null() {
            entry.1 = event["text"].clone();
        }
    }
    let mut records = Vec::new();
    for event in
        events.into_iter().filter(|event| event["event"] == "dictation" || event["event"] == "reading")
    {
        let mut record = event;
        let id = record["id"].as_str().unwrap_or_default().to_owned();
        let (rating, corrected) = feedback.get(&id).cloned().unwrap_or((Value::Null, Value::Null));
        // A reading's text is already exact, so it counts as labelled.
        let labelled = record["event"] == "reading" || !rating.is_null() || !corrected.is_null();
        if only_with_feedback && !labelled {
            continue;
        }
        if let Some(object) = record.as_object_mut() {
            let kind = object.remove("event").unwrap_or_default();
            object.insert("kind".into(), kind);
            object.insert("rating".into(), rating);
            object.insert("corrected".into(), corrected);
        }
        records.push(record);
    }
    // Saving runs in the background, so lines in a file can be out of order.
    records.sort_by(|a, b| a["time"].as_str().cmp(&b["time"].as_str()));
    Ok(records)
}

/// A passage of the reading script. Its id is a hash of its text, so editing
/// the script keeps the recordings of passages that did not change.
#[derive(Debug, Clone, Serialize)]
pub struct Passage {
    pub id: String,
    pub text: String,
    pub recorded: usize,
}

/// `(id, text)` for each passage: one per line, skipping blank lines, `#`
/// comments and repeats.
fn parse_script(text: &str) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| (passage_id(line), line.to_owned()))
        .filter(|(id, _)| seen.insert(id.clone()))
        .collect()
}

/// 64-bit FNV-1a of the text, in hex. std's hasher is not stable across Rust
/// releases, and these ids are stored.
fn passage_id(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

/// Word error rate of `heard` against `reference`: word edits over reference
/// words, ignoring case and punctuation. A high one on a reading means a weak
/// model, or a misread passage that would teach the wrong words.
pub fn word_error_rate(reference: &str, heard: &str) -> f64 {
    fn words(text: &str) -> Vec<String> {
        text.to_lowercase()
            .split(|c: char| c.is_whitespace() || c == '-' || c == '/')
            .map(|word| word.chars().filter(|c| c.is_alphanumeric() || *c == '\'').collect::<String>())
            .filter(|word| !word.is_empty())
            .collect()
    }
    let (reference, heard) = (words(reference), words(heard));
    if reference.is_empty() {
        return if heard.is_empty() { 0.0 } else { 1.0 };
    }
    let mut previous: Vec<usize> = (0..=heard.len()).collect();
    for (i, expected) in reference.iter().enumerate() {
        let mut row = vec![i + 1];
        for (j, got) in heard.iter().enumerate() {
            let substitution = previous[j] + usize::from(expected != got);
            row.push(substitution.min(previous[j + 1] + 1).min(row[j] + 1));
        }
        previous = row;
    }
    previous[heard.len()] as f64 / reference.len() as f64
}

/// `20261201T170512-3fa9c1`: sortable by time, and unique enough across
/// machines whose histories are merged.
fn new_id(now: SystemTime) -> String {
    let random = std::collections::hash_map::RandomState::new().build_hasher().finish();
    let time = rfc3339(now);
    let compact: String = time[..19].chars().filter(|c| c.is_ascii_digit() || *c == 'T').collect();
    format!("{compact}-{:06x}", random & 0xff_ffff)
}

/// Ids name files, so only what `new_id` makes is accepted.
fn valid_id(id: &str) -> bool {
    id.len() <= 40 && !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// UTC time as `2026-12-01T17:05:12Z`.
fn rfc3339(time: SystemTime) -> String {
    let seconds = time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    let (year, month, day) = civil_from_days(days as i64);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest % 3600 / 60, rest % 60)
}

/// Days since 1970-01-01 to a Gregorian date (Howard Hinnant's algorithm),
/// to avoid a date crate for one timestamp format.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn formats_utc_times() {
        assert_eq!(rfc3339(at(0)), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(at(951_782_400)), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(at(1_796_144_712)), "2026-12-01T17:05:12Z");
    }

    #[test]
    fn ids_are_sortable_and_accepted() {
        let id = new_id(at(1_796_144_712));
        assert!(id.starts_with("20261201T170512-"), "{id}");
        assert!(valid_id(&id));
        assert!(!valid_id("../etc/passwd"));
        assert!(!valid_id(""));
    }

    fn dictation(text: &str) -> Dictation {
        Dictation {
            text: text.into(),
            raw: format!("um {text}"),
            profile: "local".into(),
            polished: true,
            warnings: Vec::new(),
            stt_ms: 10,
            llm_ms: 20,
            speech_dbfs: Some(-12.0),
            silent: false,
            id: None,
        }
    }

    fn history(dir: &Path, encode_command: &[&str]) -> Arc<History> {
        History::open(&HistoryConfig {
            dir: dir.to_owned(),
            keep_audio: true,
            audio_days: 30,
            encode_command: encode_command.iter().map(|arg| arg.to_string()).collect(),
            script: Some(dir.join("script.txt")),
        })
        .unwrap()
    }

    /// Waits for the background writes `record` starts.
    async fn settle(dir: &Path, dictations: usize) {
        for _ in 0..200 {
            let written =
                read_events(dir).unwrap().iter().filter(|event| event["event"] == "dictation").count();
            if written == dictations {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("dictations were not written");
    }

    #[tokio::test]
    async fn dictations_are_joined_with_their_latest_feedback() {
        let dir = tempdir();
        let history = history(&dir, &[]);
        let first =
            history.record("daemon", None, &dictation("Hi there."), Some(Audio::wav(vec![1, 2]))).unwrap();
        let second = history.record("api", Some("phone"), &dictation("Bye."), None).unwrap();
        settle(&dir, 2).await;

        let bad = Feedback { id: Some(first.clone()), rating: Some(Rating::Bad), text: None };
        history.feedback(&bad).await.unwrap();
        let fixed = Feedback { id: Some(first.clone()), rating: None, text: Some("Hi, there.".into()) };
        history.feedback(&fixed).await.unwrap();

        let all = export(&dir, false).unwrap();
        assert_eq!(all.len(), 2);
        let find = |id: &str| all.iter().find(|record| record["id"] == id).unwrap();
        let (one, two) = (find(&first), find(&second));
        assert_eq!(one["rating"], "bad");
        assert_eq!(one["corrected"], "Hi, there.");
        assert_eq!(one["raw"], "um Hi there.");
        assert_eq!(one["audio"], format!("audio/{first}.wav"));
        assert!(dir.join(format!("audio/{first}.wav")).exists());
        assert_eq!(two["client"], "phone");
        assert!(two["rating"].is_null());

        let rated = export(&dir, true).unwrap();
        assert_eq!(rated.len(), 1);
    }

    #[tokio::test]
    async fn nothing_is_saved_while_paused_or_without_text() {
        let dir = tempdir();
        let history = history(&dir, &[]);
        history.set_paused(true);
        assert!(history.record("daemon", None, &dictation("Secret."), None).is_none());
        history.set_paused(false);
        assert!(history.record("daemon", None, &dictation(""), None).is_none());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(export(&dir, false).unwrap().is_empty());
    }

    #[tokio::test]
    async fn feedback_must_say_something_about_a_real_id() {
        let dir = tempdir();
        let history = history(&dir, &[]);
        let empty = Feedback { id: Some("20261201T170512-abcdef".into()), ..Feedback::default() };
        assert!(history.feedback(&empty).await.is_err());
        let traversal = Feedback { id: Some("../x".into()), rating: Some(Rating::Good), text: None };
        assert!(history.feedback(&traversal).await.is_err());
    }

    #[tokio::test]
    async fn wav_is_compressed_and_kept_when_the_encoder_fails() {
        let dir = tempdir();
        // `cp` stands in for ffmpeg.
        let history = history(&dir, &["cp", "{in}", "{out}"]);
        let id = history.record("daemon", None, &dictation("One."), Some(Audio::wav(vec![1]))).unwrap();
        settle(&dir, 1).await;
        assert_eq!(export(&dir, false).unwrap()[0]["audio"], format!("audio/{id}.ogg"));
        assert!(!dir.join(format!("audio/{id}.wav")).exists());

        let dir = tempdir();
        let history = super::tests::history(&dir, &["false", "{in}", "{out}"]);
        let id = history.record("daemon", None, &dictation("Two."), Some(Audio::wav(vec![1]))).unwrap();
        settle(&dir, 1).await;
        assert_eq!(export(&dir, false).unwrap()[0]["audio"], format!("audio/{id}.wav"));
    }

    #[test]
    fn old_audio_without_feedback_is_pruned() {
        let dir = tempdir();
        std::fs::create_dir_all(dir.join("audio")).unwrap();
        for id in ["kept", "dropped"] {
            std::fs::write(dir.join(format!("audio/{id}.ogg")), [0]).unwrap();
        }
        std::fs::write(
            dir.join("2026-12.jsonl"),
            "{\"event\":\"feedback\",\"id\":\"kept\",\"rating\":\"good\"}\n",
        )
        .unwrap();
        assert_eq!(prune_audio(&dir, Duration::from_secs(3600)).unwrap(), 0, "too new");
        assert_eq!(prune_audio(&dir, Duration::ZERO).unwrap(), 1);
        assert!(dir.join("audio/kept.ogg").exists());
        assert!(!dir.join("audio/dropped.ogg").exists());
    }

    #[test]
    fn word_error_rate_ignores_case_and_punctuation() {
        assert_eq!(word_error_rate("This is a test.", "this is a test"), 0.0);
        assert_eq!(word_error_rate("This is a test.", "is the test"), 0.5);
        assert_eq!(word_error_rate("already pre-existing text", "already pre existing text"), 0.0);
        assert_eq!(word_error_rate("in an Obsidian note", "and a Obsidian note"), 0.5);
        assert_eq!(word_error_rate("", ""), 0.0);
    }

    #[test]
    fn passage_ids_are_stable_and_the_script_skips_comments() {
        assert_eq!(passage_id(""), "cbf29ce484222325");
        let script = parse_script("# heading\n\nOne.\n  Two.  \nOne.\n");
        let texts: Vec<_> = script.iter().map(|(_, text)| text.as_str()).collect();
        assert_eq!(texts, ["One.", "Two."]);
        assert_eq!(script[0].0, passage_id("One."));
    }

    #[tokio::test]
    async fn readings_are_counted_exported_and_never_pruned() {
        let dir = tempdir();
        std::fs::write(dir.join("script.txt"), "This is a test.\nSecond passage.\n").unwrap();
        let history = history(&dir, &[]);
        let script = history.script().await.unwrap();
        assert_eq!(script.len(), 2);
        assert_eq!(script[0].recorded, 0);

        history.set_paused(true);
        let event = history
            .record_reading(Some("phone"), &script[0], "is the test", 900, Audio::wav(vec![1]))
            .await
            .unwrap();
        assert_eq!(event["wer"], 0.5);
        assert_eq!(history.script().await.unwrap()[0].recorded, 1);

        let exported = export(&dir, true).unwrap();
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0]["kind"], "reading");
        assert_eq!(exported[0]["text"], "This is a test.");
        let id = event["id"].as_str().unwrap().to_owned();
        history.feedback(&Feedback { id: Some(id), rating: Some(Rating::Bad), text: None }).await.unwrap();
        assert_eq!(export(&dir, true).unwrap()[0]["rating"], "bad");
        assert_eq!(history.script().await.unwrap()[0].recorded, 0, "a misread one doesn't count");
        assert_eq!(prune_audio(&dir, Duration::ZERO).unwrap(), 0);
    }

    /// A fresh folder under the system temp dir, unique to the calling test.
    fn tempdir() -> PathBuf {
        let random = std::collections::hash_map::RandomState::new().build_hasher().finish();
        let dir = std::env::temp_dir().join(format!("cyhm-history-test-{random:016x}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
