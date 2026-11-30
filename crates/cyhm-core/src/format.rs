//! Spoken formatting commands, applied in code before the cleanup LLM sees the
//! transcript. Small models follow "new paragraph" unreliably, while a fixed
//! phrase is trivial to match, so the model is left only the fuzzy work:
//! fillers, self-corrections, and punctuation.
//!
//! The cost is that the phrases cannot be dictated literally. That is rare in
//! dictation and matches how other dictation tools behave.

use std::sync::LazyLock;

use regex::Regex;

/// Spoken command, and the text it becomes. Each pattern also swallows the
/// commas and spaces before it and the punctuation the transcriber puts after
/// it, so "fine. New paragraph. Next" becomes "fine.\n\nNext". A full stop
/// before the command is kept: it ends the previous sentence.
static COMMANDS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    let command = |words: &str| {
        // Spaces, not `\s`: a command must not eat line breaks an earlier one made.
        Regex::new(&format!(r"(?i)[ \t,]*\b(?:{words})\b[ \t.,!?:;]*")).expect("valid pattern")
    };
    vec![
        (command(r"new[ -]?paragraph"), "\n\n"),
        (command(r"new[ -]?line"), "\n"),
        (command(r"bullet[ -]?point|next bullet"), "\n- "),
    ]
});

/// Replaces spoken formatting commands with the line breaks and list markers
/// they stand for.
pub fn apply_commands(transcript: &str) -> String {
    let mut text = transcript.to_owned();
    for (pattern, replacement) in COMMANDS.iter() {
        text = pattern.replace_all(&text, *replacement).into_owned();
    }
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let mut text = lines.join("\n");
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    text.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_and_lines_from_raw_and_punctuated_transcripts() {
        assert_eq!(apply_commands("fine new paragraph next up"), "fine\n\nnext up");
        assert_eq!(apply_commands("Fine. New paragraph. Next up."), "Fine.\n\nNext up.");
        assert_eq!(apply_commands("Dear Sam, new line, thanks"), "Dear Sam\nthanks");
        assert_eq!(apply_commands("one Newline two"), "one\ntwo");
    }

    #[test]
    fn bullet_points_become_list_items() {
        assert_eq!(
            apply_commands("Shopping list: Bullet point milk. Bullet point, eggs."),
            "Shopping list:\n- milk.\n- eggs."
        );
        assert_eq!(apply_commands("bullet point milk next bullet eggs"), "- milk\n- eggs");
    }

    #[test]
    fn leaves_ordinary_text_and_partial_words_alone() {
        let text = "The newlines in this paragraph are fine.";
        assert_eq!(apply_commands(text), text);
        assert_eq!(apply_commands("  plain text  "), "plain text");
    }

    #[test]
    fn collapses_stacked_commands() {
        assert_eq!(apply_commands("a new paragraph new paragraph new line b"), "a\n\nb");
    }
}
