# Implementation plan

Written 2026-11-30, after the `cleanup-eval` branch (formatting in code,
per-line cleanup, reply guard, model eval, on-demand backends, `cyhm off`/`on`).
Milestones are in order: each one makes the next easier to check. Tick items
off as they land and record anything learned in CLAUDE.md.

## 1. Stop silence from being typed ✅

**Landed 2026-11-30.** Layers 1 and 2 are in; layer 3 was not needed. With
`whisper-server` alone, a 3 s digital silence came back as "Thank you." and
room noise as "."; with `--vad`, both give empty text. The cyhm gate drops
both before transcription (room noise here measures -63 dBFS loudest, so the
-50 dBFS default has 13 dB of margin). Still to check in milestone 2: a quiet
but real sentence gets through, and the daemon logs "no speech" for a silent
`cyhm start`/`stop`. No speech clip is in `eval/audio/` yet, since there was no
voice to record; add one then.

**Problem.** A silent recording makes Whisper invent a sentence (it learned
from subtitles: "Thanks for watching", "You're not making any money out of
it…"). The reply guard catches a confused model reply, but the fallback still
types something. Seen in the on-demand live test.

**Approach: three layers, cheapest first.**

1. **Loudness check before transcription** (`cyhm-core`).
   - Add `Audio::speech_level()` in `stt.rs`, returning the RMS and peak in
     dBFS for 16-bit PCM WAV and `None` for formats it cannot read (a phone may
     send m4a or ogg). Reuse the chunk walking in `record::wav_seconds`, moving
     it into core so both share it.
   - In `Pipeline::dictate`, return an empty `Dictation` without calling any
     backend when the level is below `[record] silence_dbfs` (new, default
     about -50 dBFS; tune on real clips). Empty text is already a no-op in the
     daemon.
   - Use 50 ms windows and take the loudest window rather than the whole-clip
     RMS, so a short word in a long silence still counts.
2. **Whisper's own voice detection** (`whisper-server --vad`).
   - Download the Silero VAD model (`ggml-silero-v5.1.2.bin`, about 1 MB, from
     the whisper.cpp Hugging Face repo) next to the Whisper model, and verify
     its SHA-256 against the published one.
   - Add `--vad --vad-model <path>` and `--suppress-nst` to the `command` in
     `config.example.toml` and the user config. This trims silence inside
     recordings too, which also speeds up transcription.
3. **Known-hallucination filter** (optional, only if 1 and 2 leave gaps).
   Drop a transcript that is exactly one of a short list of subtitle phrases
   ("Thanks for watching!", "Thank you.", "Subtitles by…") **and** came from a
   quiet clip.

**Tests.**
- Unit tests for `speech_level` on generated WAVs: digital silence, low noise,
  a tone, and a short tone inside 3 s of silence.
- Add `eval/audio/` with a few short clips (silence, room noise, one spoken
  sentence) and a `cyhm-eval --audio` mode, or a plain integration test, that
  asserts silence yields empty text.

**Done when** a silent `cyhm start`/`stop` types nothing, logs "no speech",
and a quiet but real sentence still gets through.

## 2. Real voice test ✅

**Passed 2026-12-01.** Installed with `cargo install` and the systemd user
service, bound to Mod+D. Dictation typed correctly through `wtype`, with no
fallbacks or errors in the log. The warm time from stop to text was 0.2–0.75 s,
well under the target, and the cold start adds about 0.6 s. Stopping the
service freed both backends. Not checked: a silent press logging "no speech" on
the live daemon (it is checked on files), logging out, and a spoken clip saved
to `eval/audio/`.

Manual, with checks to record in CLAUDE.md.

1. Install and run for real:
   ```sh
   cargo install --path crates/cyhm
   cp contrib/systemd/cyhm.service ~/.config/systemd/user/
   systemctl --user enable --now cyhm
   ```
   Add `Mod+D` toggle, `Mod+Shift+D` cancel, and `off`/`on` binds to
   `~/.config/niri/config.kdl`.
2. Dictate into a terminal, a browser text field, an Electron app, and a
   code editor. Include: a self-correction, "new paragraph", a bullet list,
   non-ASCII ("café", "naïve", an em dash), and a two-minute ramble.
3. Measure from the daemon log: first dictation after idle (cold) against the
   next one (warm). Target: under 1.5 s from stop to text when warm.
4. Check that `systemctl --user stop cyhm` and logging out leave no
   `whisper-server` running and no model in `ollama ps`.
5. Save every clip that went wrong; add its transcript to `eval/cases.toml`
   and, after milestone 1, the audio to `eval/audio/`.

**Known risks to look for:** `wtype` and non-ASCII under niri; EasyEffects'
noise gate cutting the first word; `wtype` typing into the wrong window if
focus changes during processing.

## 3. Merge `cleanup-eval` ✅

**Merged into `main` 2026-12-01** (fast-forward).

After milestones 1 and 2 pass: fast-forward `main` and push to the Forgejo
remote (`origin`, on the tailnet).

## 4. Automated tests for the tricky parts ✅ (CI unverified)

**Landed 2026-11-30.** Pipeline and backends tests as listed below; they run in
about 1.5 s and need no GPU or services. `cargo fmt` is adopted with
`rustfmt.toml` (width 110, which matched the existing code). The workflow is in
`.forgejo/workflows/ci.yml` but has not run: the repo is private and there was
no Forgejo token on this machine to check for a runner with the `docker` label.

**Pipeline fallback** (`cyhm-core`, `tests/pipeline.rs`). Add `axum` as a
dev-dependency and start mock `/audio/transcriptions` and `/chat/completions`
servers on random ports, each scripted to succeed, fail, hang, or reply with
an answer instead of a cleanup. Cover:
- stt failure moves to the next profile's stt;
- every llm failing returns the raw transcript, formatted, with
  `polished = false`;
- a rejected reply on any one line fails that backend as a whole;
- profiles that share a backend do not retry it;
- lines are cleaned separately and the layout is rebuilt.

**Backends** (`cyhm`, tests in `backends.rs`).
- Make `START_TIMEOUT` a field so tests can shorten it.
- Server already listening (a test `TcpListener`): nothing is spawned.
- Server that never listens (`sleep 60`): times out, is killed, and an error
  is returned.
- Server that exits at once (`false`): reports the exit status.
- `hold`/`release_later` counting, with `tokio::time::pause()`: no release while
  any holder remains; the timer restarts on a new hold; `release_now` overrides.
- Ollama load and unload requests hit a mock `/api/generate` with the right
  `keep_alive`.

**CI.** A Forgejo Actions workflow (`.forgejo/workflows/ci.yml`) running
`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and
`cargo test`. Check first that the Forgejo instance has a runner; if not, this
waits. (Decide on `cargo fmt`: the code is not rustfmt-clean today.)

## 5. Android client

The other half of replacing Wispr Flow. Plan the first version to use the
desktop (or a homelab box running `cyhm serve`) over Tailscale. On-device
transcription comes later, if at all.

**Decisions to make first:**
- **Input method.** A keyboard (Android IME) is the only way to insert text
  into any app reliably, and is what Wispr Flow does. A floating button with
  an accessibility service is the alternative, but it is fragile and Google
  Play restricts it. Proposed: a minimal IME with one large mic key and a
  "switch keyboard" key, used alongside the normal keyboard.
- **Language.** Kotlin, with plain Android APIs. The Rust core is only worth
  bringing in (through uniffi) for on-device transcription.
- **When the desktop is `off` or unreachable:** show the error on the key and
  keep the recording so it can be retried. Optionally fall back to a homelab
  `cyhm serve` profile.

**Milestones.**
1. App skeleton: settings screen for server URL, token (stored with Android
   Keystore-backed encrypted preferences) and profile; a "test connection"
   button that calls `/v1/health`.
2. IME: hold or tap the mic key, record 16 kHz mono (AAC/m4a, which
   `Audio::from_content_type` already maps), `POST /v1/dictate`, insert with
   `InputConnection.commitText`.
3. Polish: recording indicator, cancel, haptics, the last-error display, a
   retry of the last clip.
4. Later: on-device fallback with whisper.cpp for Android and a tiny model,
   inserting the raw transcript when the server is unreachable.

**Server-side work this needs:**
- `/v1/dictate` already exists. Bind `[server] listen` to the desktop's
  Tailscale address and set a token.
- Check that m4a from the phone transcribes through `whisper-server` (it
  converts with ffmpeg, which the package depends on).
- Note that `cyhm off` makes the phone get a 503, by design.

## 6. Quickshell widget ✅

**Landed 2026-11-30** as `contrib/quickshell/Dictation.qml`. Checked in a test
panel against a live daemon: offline, idle, recording with a timer, off, an
error, and reconnecting after the daemon restarts. Scrolling to switch profile
was not tested, since nothing here can send scroll events to a layer-shell
surface. The daemon's status now includes `profiles` for it. It is linked into
`~/.config/quickshell/` and sits first in the bar's right-hand row.

A bar button in the user's existing Quickshell config (alongside
`BarButton.qml`), kept in the repo under `contrib/quickshell/`.
- A `Process` running `cyhm status --follow`, parsing one JSON line per change.
- An icon for each state (`idle`, `recording`, `processing`, `off`), with the
  last error as a tooltip.
- Left click runs `cyhm toggle`; right click runs `cyhm off` or `cyhm on`;
  scroll or a menu switches profile.
- Restart the process if the daemon restarts; show a "not running" state.

## Backlog

- `cyhm check`: ping every configured backend and report what is missing.
- An overall deadline for processing, so a chain of slow fallbacks cannot keep
  you waiting for minutes.
- Speech-to-text model size: compare `ggml-small.en` and `ggml-base.en` with
  the 550 MB turbo model on real clips (also relevant to on-device Android).
- Try Parakeet (shipped in the `whisper-cpp` package) as a smaller, faster
  English speech-to-text option; it has no server yet.
- Tune `[on_demand] idle_seconds` after a week of use.
