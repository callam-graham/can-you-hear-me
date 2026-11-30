//! Runs every test transcript in `eval/cases.toml` through the cleanup step of
//! each profile in `eval/config.toml`, and reports which model is the smallest
//! one that still does the job: pass rate, similarity to the expected text,
//! latency, and the VRAM Ollama reports for the model.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use cyhm_core::config::LlmConfig;
use cyhm_core::{Config, Pipeline};
use serde::Deserialize;

/// Score cleanup models against fixed transcripts.
#[derive(Parser)]
struct Args {
    /// Profiles to compare, one model each.
    #[arg(long, default_value = "eval/config.toml")]
    config: PathBuf,
    /// Test transcripts and what a good cleanup must contain.
    #[arg(long, default_value = "eval/cases.toml")]
    cases: PathBuf,
    /// Only these profiles [default: all of them]. Repeatable.
    #[arg(long = "profile", short)]
    profiles: Vec<String>,
    /// Only cases whose name contains this.
    #[arg(long)]
    case: Option<String>,
    /// Print every reply, not only the failures.
    #[arg(long, short)]
    verbose: bool,
}

#[derive(Deserialize)]
struct Cases {
    case: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    input: String,
    expected: String,
    #[serde(default)]
    require: Vec<String>,
    #[serde(default)]
    forbid: Vec<String>,
    /// The raw transcript is an acceptable result: the guard rejecting the
    /// model's reply counts as a pass.
    #[serde(default)]
    allow_raw: bool,
}

struct Outcome {
    case: usize,
    text: String,
    problems: Vec<String>,
    similarity: f64,
    llm_ms: u64,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let config = Config::load(&args.config)?;
    let cases_text = std::fs::read_to_string(&args.cases)
        .with_context(|| format!("reading {}", args.cases.display()))?;
    let mut cases = toml::from_str::<Cases>(&cases_text)
        .with_context(|| format!("in {}", args.cases.display()))?
        .case;
    if let Some(filter) = &args.case {
        cases.retain(|case| case.name.contains(filter.as_str()));
    }
    let profiles: Vec<String> = if args.profiles.is_empty() {
        config.profiles.keys().cloned().collect()
    } else {
        args.profiles.clone()
    };
    let pipeline = Pipeline::new(config)?;
    let http = reqwest::Client::new();

    let mut summary = Vec::new();
    for profile in &profiles {
        eprintln!("running {profile} on {} cases...", cases.len());
        // The first request loads the model; keep that out of the latencies.
        pipeline.polish(profile, "warm up").await.ok();
        let mut outcomes = Vec::new();
        for (index, case) in cases.iter().enumerate() {
            outcomes.push(run_case(&pipeline, profile, index, case).await);
        }
        let vram = ollama_vram(&http, &pipeline, profile).await;
        summary.push((profile, outcomes, vram));
    }

    for (profile, outcomes, _) in &summary {
        for outcome in outcomes {
            if outcome.problems.is_empty() && !args.verbose {
                continue;
            }
            let case = &cases[outcome.case];
            let mark = if outcome.problems.is_empty() { "pass" } else { "FAIL" };
            println!("[{profile}] {mark} {}: {}", case.name, outcome.problems.join("; "));
            println!("    in:   {}", one_line(&case.input));
            println!("    want: {}", one_line(&case.expected));
            println!("    got:  {}", one_line(&outcome.text));
        }
    }

    println!();
    println!("{:<16} {:>6} {:>8} {:>8} {:>8} {:>9}", "profile", "pass", "similar", "p50 ms", "max ms", "VRAM");
    for (profile, outcomes, vram) in &summary {
        let passed = outcomes.iter().filter(|outcome| outcome.problems.is_empty()).count();
        let similarity =
            outcomes.iter().map(|outcome| outcome.similarity).sum::<f64>() / outcomes.len().max(1) as f64;
        let mut times: Vec<u64> = outcomes.iter().map(|outcome| outcome.llm_ms).collect();
        times.sort_unstable();
        let p50 = times.get(times.len() / 2).copied().unwrap_or_default();
        let max = times.last().copied().unwrap_or_default();
        let vram = vram.map(|bytes| format!("{:.2} GB", bytes as f64 / 1e9)).unwrap_or("-".into());
        println!(
            "{:<16} {:>6} {:>7.0}% {:>8} {:>8} {:>9}",
            profile,
            format!("{passed}/{}", outcomes.len()),
            similarity * 100.0,
            p50,
            max,
            vram
        );
    }
    Ok(())
}

async fn run_case(pipeline: &Pipeline, profile: &str, index: usize, case: &Case) -> Outcome {
    let dictation = match pipeline.polish(profile, &case.input).await {
        Ok(dictation) => dictation,
        Err(error) => {
            return Outcome {
                case: index,
                text: String::new(),
                problems: vec![format!("error: {error:#}")],
                similarity: 0.0,
                llm_ms: 0,
            };
        }
    };
    let mut problems = Vec::new();
    if !dictation.polished && !case.allow_raw {
        problems.push("not polished".into());
        problems.extend(dictation.warnings.iter().cloned());
    }
    let text = &dictation.text;
    let words = words(text);
    for phrase in &case.require {
        if !contains_phrase(&words, phrase) {
            problems.push(format!("missing `{phrase}`"));
        }
    }
    for phrase in &case.forbid {
        if contains_phrase(&words, phrase) {
            problems.push(format!("contains `{phrase}`"));
        }
    }
    let (want, got) = (shape(&case.expected), shape(text));
    if want != got {
        problems.push(format!(
            "{} lines in {} paragraphs, want {} in {}",
            got.0, got.1, want.0, want.1
        ));
    }
    Outcome {
        case: index,
        similarity: similarity(&words, &self::words(&case.expected)),
        text: dictation.text,
        problems,
        llm_ms: dictation.llm_ms,
    }
}

/// Lowercase words, with punctuation dropped and curly apostrophes made straight.
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace('’', "'")
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn contains_phrase(words: &[String], phrase: &str) -> bool {
    let phrase = self::words(phrase);
    !phrase.is_empty() && words.windows(phrase.len()).any(|window| window == phrase)
}

/// Non-empty lines, and paragraphs (groups of lines split by a blank line).
fn shape(text: &str) -> (usize, usize) {
    let lines = text.lines().filter(|line| !line.trim().is_empty()).count();
    let paragraphs = text.split("\n\n").filter(|part| !part.trim().is_empty()).count();
    (lines, paragraphs)
}

/// 1 minus the word-level edit distance, scaled by the longer text.
fn similarity(a: &[String], b: &[String]) -> f64 {
    let longest = a.len().max(b.len());
    if longest == 0 {
        return 1.0;
    }
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, word_a) in a.iter().enumerate() {
        let mut current = vec![i + 1];
        for (j, word_b) in b.iter().enumerate() {
            let substitute = previous[j] + usize::from(word_a != word_b);
            current.push(substitute.min(previous[j + 1] + 1).min(current[j] + 1));
        }
        previous = current;
    }
    1.0 - previous[b.len()] as f64 / longest as f64
}

fn one_line(text: &str) -> String {
    text.replace('\n', "⏎")
}

/// VRAM the profile's model holds, when its backend is a reachable Ollama.
async fn ollama_vram(http: &reqwest::Client, pipeline: &Pipeline, profile: &str) -> Option<u64> {
    let config = pipeline.config();
    let llm = config.profiles.get(profile)?.llm.as_ref()?;
    let LlmConfig::Openai { base_url, model, .. } = config.llm.get(llm)? else {
        return None;
    };
    let root = base_url.trim_end_matches('/').trim_end_matches("/v1");
    let response: serde_json::Value = http
        .get(format!("{root}/api/ps"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    response["models"]
        .as_array()?
        .iter()
        .find(|entry| entry["name"] == model.as_str() || entry["model"] == model.as_str())?["size_vram"]
        .as_u64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_match_whole_words_only() {
        let text = words("Let's meet this summer, um, at six.");
        assert!(contains_phrase(&text, "um"));
        assert!(contains_phrase(&text, "at six"));
        assert!(!contains_phrase(&words("Let's meet this summer."), "um"));
        assert!(contains_phrase(&words("I’ll go"), "i'll go"));
    }

    #[test]
    fn shape_counts_lines_and_paragraphs() {
        assert_eq!(shape("a\n\nb\nc"), (3, 2));
        assert_eq!(shape("one line"), (1, 1));
    }

    #[test]
    fn similarity_is_word_level() {
        assert_eq!(similarity(&words("a b c d"), &words("a b c d")), 1.0);
        assert_eq!(similarity(&words("a b c d"), &words("a x c d")), 0.75);
    }
}
