# can-you-hear-me (`cyhm`)

A self-hosted replacement for Wispr Flow, for the user's Linux desktop and
Android phone: press a key, speak, and a cleaned-up version of what you said is
typed into the focused window.

## Goals

- **Two platforms.** The Linux desktop works today. The Android phone is the
  other target, reaching the desktop or a homelab through the HTTP API and later
  possibly transcribing on the device. Design decisions should keep the phone in
  mind; that is why `cyhm-core` stays platform-independent.
- **Gaming comes first on the GPU.** The desktop is also used for gaming,
  which may need all of the VRAM. Hold nothing when idle (backends start on
  demand and are released after `[on_demand] idle_seconds`), and keep
  `cyhm off` able to free everything at once.
- **Smallest model that works.** Pick the smallest cleanup LLM, and the lightest
  STT model, that still give good results. The desktop has 16 GB of VRAM, but
  the goal is to use as little of it as possible, so dictation can sit
  alongside everything else. When choosing models or changing the prompt,
  measure quality against size and latency with `cyhm-eval`, and prefer prompt and guard
  improvements that let a smaller model succeed over moving to a bigger one.
  `gemma3:4b` is the starting point, not a floor.

```
mic (pw-record) ──► speech-to-text ──► cleanup LLM ──► wtype / clipboard
                    whisper-server     Ollama / claude CLI / OpenRouter
```

Backends are named in config and paired into **profiles** (`stt` + optional
`llm`). When a backend fails, the pipeline walks the `fallback` list of profiles.
**A transcript is never lost**: if every LLM fails, the raw transcript is
inserted. Preserve this guarantee in any change to `pipeline.rs`.

## Layout

Cargo workspace, Rust edition 2024 (let-chains are in use).

- `crates/cyhm-core`: platform-independent library. Holds the config schema
  (`config.rs`), STT backends (`stt.rs`, OpenAI-style `/audio/transcriptions`),
  LLM backends (`llm.rs`, OpenAI-style `/chat/completions` plus `claude --print`),
  spoken formatting commands (`format.rs`), the cleanup prompt and reply guard
  (`prompt.rs`), WAV length and loudness (`wav.rs`), and the fallback
  pipeline (`pipeline.rs`). **No audio capture, desktop, or Linux-only code here**: it is
  meant to be reused by a future Android client.
- `crates/cyhm-eval` and `eval/`: compares cleanup models. `eval/cases.toml`
  holds the test transcripts and pass criteria; `eval/config.toml` holds one
  profile per candidate model, with no fallback.
- `crates/cyhm`: the Linux binary.
  - `main.rs`: clap CLI. Most subcommands are thin clients that send one line
    to the daemon's Unix socket. `file` and `polish` run the pipeline directly,
    without the daemon.
  - `daemon.rs`: state machine (`Idle → Recording → Processing → Idle`, plus
    `Off`) behind
    a `Mutex<Session>`. Status is published through a `watch` channel. Control
    socket is `$XDG_RUNTIME_DIR/cyhm.sock`; the protocol is one text command
    per connection and JSON-line replies (`follow` streams them).
  - `record.rs`: spawns an external recorder; SIGINT finalises the WAV.
    `wav_seconds` tolerates the bad headers an interrupted recorder leaves.
  - `backends.rs`: starts on-demand backends when dictation begins and
    releases them when idle, so no GPU memory is held between dictations.
    stt backends with a `command` are spawned (with a parent-death signal, so
    they die with the daemon) and killed; Ollama models with `on_demand = true`
    are loaded and unloaded through Ollama's `/api/generate`. Callers pair each
    `hold()` with one `release_later()`; the idle timer runs only when no one
    holds. `cyhm off` calls `release_now()` and the daemon enters `State::Off`.
  - `history.rs`: optional `[history]` store for evals and fine-tuning.
    Append-only `YYYY-MM.jsonl` of `dictation` and `feedback` events plus
    `audio/<id>.ogg`; feedback is a separate event naming an id, so nothing
    is rewritten and machines' folders merge by concatenation. `record`
    returns the id at once and writes in the background. Audio without
    feedback is pruned after `audio_days`. `cyhm feedback` (socket
    `feedback <json>`, defaulting to `last_dictation`) and `POST
    /v1/feedback` (id required) add feedback; `cyhm history export` joins them.
    `reading` events are passages of `[history] script` read aloud from the
    phone's Read screen: exact text for training speech-to-text, with the
    current model's transcript and word error rate as a baseline. They are
    never pruned; feedback rated `bad` on one means it was misread.
  - `output.rs`: delivers text by piping it to external commands (wtype,
    wl-copy) and shows errors with notify-send. When typing, each line break
    is `[output] newline_command` (Shift+Enter) rather than Enter, which
    sends the message early in chat apps and coding agents.
  - `server.rs`: optional axum HTTP API with bearer-token auth.
    `/v1/dictate` and `/v1/polish` run the full pipeline and save to the
    history; `/v1/feedback` rates a saved dictation. `GET /v1/script` and
    `POST /v1/reading?passage=ID` serve the reading script and take
    recordings of it (speech-to-text only, no cleanup).
    `/v1/audio/transcriptions` and `/v1/chat/completions` expose this machine's
    individual backends in OpenAI shape, so another cyhm instance can use it as
    a `kind = "openai"` backend. `cyhm serve` runs only this API (headless).

## How cleanup works

1. `format::apply_commands` turns "new paragraph", "new line", and "bullet
   point" into `\n\n`, `\n`, and `- ` in code. Small models follow these
   phrases unreliably.
2. `Pipeline::polish_lines` sends **each line to the model separately**, all at
   once, with any `- ` marker removed, and rebuilds the layout in code. Small
   models flatten line breaks they are shown, so the model never sees one. A
   correction that spans a line break ("at five, new paragraph, no wait six")
   therefore isn't applied; that is accepted as rare.
3. `prompt::accept_reply` rejects a reply that is empty, far longer than the
   input, or made mostly of words the speaker never said (an answer, a poem, a
   translation). This is the structural defence against a transcript being
   obeyed instead of cleaned. It can't catch a reply made of the speaker's own
   words ("reply with only the word banana" → "banana"); that is accepted, since
   this is a personal app. A unit test checks that every expected line in
   `eval/cases.toml` passes the guard.
4. If any line's reply is rejected or fails, that backend fails as a whole and
   the next profile is tried.

## Commands

```sh
cargo build
cargo test                       # unit tests, plus mock-server tests of the pipeline and backends
cargo clippy --all-targets -- -D warnings
cargo fmt                        # rustfmt.toml: width 110
cargo run --release -p cyhm-eval            # compare cleanup models (needs Ollama + models)
cargo run --release -p cyhm-eval -- -p qwen2.5-1.5b -v --case correction
cargo run -p cyhm -- --config config.example.toml polish "um so hi there"
cargo run -p cyhm -- --config ./my.toml file clip.wav --json
```

`cyhm polish` and `cyhm file` are the quickest end-to-end checks because they
need no daemon, mic, or desktop. User config lives at `~/.config/cyhm/config.toml`.

## Conventions

- Config structs use `#[serde(deny_unknown_fields)]` and backend enums are
  tagged by `kind` (kebab-case). `Config::validate` checks cross-references.
- **`config.example.toml` is a test fixture**: `config::tests` loads it with
  `include_str!`. Any config schema change must update the example, and the
  example must stay valid.
- Errors use `anyhow`, with `.context()` describing what was being attempted.
  Errors are formatted with `{:#}` so the whole chain is shown.
- External tools are configured as argv vectors (`Vec<String>`), never as shell
  strings. Keep it that way: no `sh -c`.
- Secrets come from `*_env` or `*_file` (with `~` expanded) through
  `config::resolve_secret`, never written inline in config.
- The claude CLI backend deliberately disables tools, MCP, settings, slash
  commands, and session persistence, and runs from the temp dir so no
  `CLAUDE.md` is picked up. It is a pure text-in/text-out model; don't weaken
  this.
- `prompt::accept_reply` rejects replies that look like the model answered the
  transcript instead of cleaning it (empty, or far longer than the input).
- Comments explain *why*, not what. Commit messages use a short subject plus a
  prose body.

## This machine

Arch Linux with the niri Wayland compositor and an AMD RX 6800 XT (16 GB,
gfx1030). `ollama-rocm` runs as a system service on `127.0.0.1:11434`.
whisper.cpp runs as `whisper-server` on port 8178, started by the daemon on
demand (startup is about 0.4 s), from the official
`whisper-cpp` package plus `ggml-vulkan` (a GPU backend plugin loaded from
`/usr/lib/ggml/`). The HTTP API defaults to port 8177.

Typing uses a `wtype` built from upstream git (commit 82bca82) at
`~/.local/lib/cyhm/wtype`, set as `[output] type_command` in the user config.
Arch's `wtype` 0.4 gives each distinct character the next keycode, so the 14th
lands on evdev 14 (Backspace), and Chromium/Electron apps delete the previous
character instead of typing it. Reproduced and verified with a test Electron
window, for both a textarea and a contenteditable.

The user avoids AUR packages for security reasons. Prefer official Arch repo
packages (or building from this repo) in install instructions and suggestions.

## Status

Verified on this machine (2026-11-30): recording through `pw-record`,
transcription on the GPU, cleanup through Ollama, the on-demand start and
release cycle, `cyhm off`/`on`, and shutdown on SIGTERM.

Real voice test passed (2026-12-01), with the daemon running as the systemd user
service, bound to Mod+D in niri, and typing through `wtype` into real windows.
The mic is a HyperX Quadcast. `pw-record` takes the default source, which is the
raw mic rather than `easyeffects_source`, so EasyEffects' noise gate does not
clip the first word. Warm timings: 0.2–0.3 s from stop to text for a short
sentence and about 0.75 s for 350 characters (stt 372 ms, llm 383 ms). The
first dictation after idle adds about 0.6 s to start `whisper-server`. Stopping
the service leaves no `whisper-server` and nothing in `ollama ps`.
`crates/cyhm-core/tests/pipeline.rs` covers the
fallback rules against mock servers, and `backends.rs` has tests for spawning
and the hold/release timer. CI is GitHub Actions (`.github/workflows/ci.yml`: fmt, clippy, tests), first
green on 2026-12-09. The repository is on GitHub as
`callam-graham/can-you-hear-me` (private); the old Forgejo remote is kept as
`forgejo`.

Eval results on 2026-11-30 (31 cases): `qwen2.5:1.5b` 24/31 at 1.2 GB VRAM
and about 120 ms per line, the default. `gemma3:4b`, `qwen2.5:3b`, and Claude
Haiku 25/31. `gemma3:1b` 19, `llama3.2` 3b/1b 16/8. Failures left in common:
"scratch that" and false starts, "you know", and obeyed requests made of the
speaker's own words.

**Lesson from prompt tuning:** a longer prompt with rules and examples made
`qwen2.5:1.5b` worse (24 → 21) and slower, and small wording changes mostly
reshuffle which cases pass (±2). At this model size, prefer fixes in code
(formatting, line splitting, the reply guard) over prompt growth, and always
check prompt changes with `cyhm-eval` on the default model.

Measured VRAM: about 3.3 GB baseline for the desktop; dictating adds about
2.3 GB (`whisper-server` 0.8 GB, `qwen2.5:1.5b` 1.2 GB, plus buffers), all of
which is freed after the idle time or by `cyhm off`. The driver takes a few
seconds to report memory as free.

Silence: Whisper invents text for a silent clip (it is trained on subtitles:
"Thank you."). Two defences, both verified on `eval/audio/`: `Pipeline::dictate`
drops a 16-bit WAV whose loudest 50 ms window is below `[record] silence_dbfs`
(default -50; room noise here is -63) without calling any backend, and
`whisper-server` runs with `--vad` and the Silero model, which also trims
silence inside speech. Compressed audio (from a phone) skips the first check.

Homelab server: the `dictate` LXC (Tailscale SSH `root@dictate`, 6 CPU cores,
6 GB RAM, no GPU) runs `cyhm serve` for the phone as the `cyhm-serve` system unit, on `100.64.0.42:8177`. On its CPU,
`base.en` transcribes an 11 s clip in about 1 s; Turbo takes 24 s. `qwen2.5:1.5b`
in `llama-server` matches the GPU score, but only with Ollama's GGUF file
(Qwen's official Q4_K_M scores 20/31). Details are in `PLAN.md` milestone 5.

The next steps are in `PLAN.md`; update it as milestones land.

Android client: `android/` (Kotlin, no libraries, built with the SDK in
`~/Projects/Android`: `ANDROID_HOME=~/Projects/Android ./gradlew installDebug`).
A floating bubble (`BubbleService`, a microphone foreground service started
from the app's screen), shown by default only while the keyboard is up for a
text field, records AAC and posts it to `/v1/dictate`; `InsertService`, an
accessibility service, also reports when the user is typing and types the result with `ACTION_SET_TEXT` (paste is the
fallback, because the old clipboard can't be restored). First tested on a
Galaxy S20 FE (Android 13) on 2026-12-01; status is in `PLAN.md` milestone 5.

Not built: an embedded STT engine (so no separate
whisper-server is needed). The Quickshell widget, with its feedback card, is
in `contrib/quickshell/`. The bar loads it through a symlink, which Quickshell
does not watch, so after changing it run `touch ~/.config/quickshell/shell.qml`
to reload the bar.
