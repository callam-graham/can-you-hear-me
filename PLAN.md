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

**Decided 2026-12-01:**
- **Input method: a floating button, in the style of Wispr Flow.** A small
  bubble drawn over other apps (`SYSTEM_ALERT_WINDOW`) starts and stops
  recording. An `AccessibilityService` puts the text into the focused field.
  The app is sideloaded, so Google Play's limits on accessibility services
  don't apply. Inserting text (changed while building it):
  - `ACTION_SET_TEXT` comes first, with the new value built from the node's
    text and selection, then `ACTION_SET_SELECTION` puts the cursor after the
    insert. Pasting was the plan, but the old clipboard can't be put back:
    Android only lets the focused app or the keyboard read it.
  - `ACTION_PASTE` is the fallback for fields that refuse SET_TEXT.
  - If neither works (no field, some WebViews, games), leave the text on the
    clipboard and say so with a toast.
  - Show the bubble only while the keyboard is up for an editable,
    non-password field (on by default, a checkbox in the app). The
    accessibility service sees focus and window changes; the keyboard is part
    of the test because many apps keep a field focused after it is put away.
    The bubble never hides mid-dictation.
- **Language.** Kotlin, with plain Android APIs. The Rust core is only worth
  bringing in (through uniffi) for on-device transcription.
- **When the server is `off` or unreachable:** show the error on the bubble and
  keep the recording so it can be retried. The servers are the desktop and the
  homelab `dictate` container (`cyhm serve`, CPU only); try them in order.

**Risk to check first** (passed on Android 13, see below): whether Android 14+ lets the microphone be used from
a foreground service that a tap on an overlay starts. Mic access is a
"while in use" permission, and the overlay alone may not count as the app being
in use. Prototype this before anything else. If it fails, a tap on the bubble
can briefly open a transparent activity to start recording.

**Milestones.** 1 and 2 are done; 3 is partly done.
1. ✅ App skeleton: settings screen for server URLs, token (stored with Android
   Keystore-backed encrypted preferences) and profile; a "test connection"
   button that calls `/v1/health`. Prototype the overlay plus microphone
   foreground service on a real phone.
2. ✅ Bubble: tap to record 16 kHz mono (AAC/m4a, which
   `Audio::from_content_type` already maps), tap again to stop and
   `POST /v1/dictate`, then insert through the accessibility service.
3. Polish: long press to cancel, an error display better than a toast, a
   retry of the last clip (it stays in the cache), and trying the desktop
   before `dictate`. Done already: dragging with the position remembered, a
   recording colour, haptics, and showing the bubble only while typing
   (built 2026-12-02, not yet tried on the phone).
4. Later: on-device fallback with whisper.cpp for Android and a tiny model,
   inserting the raw transcript when the server is unreachable.

**Server-side work this needs:**
- `/v1/dictate` already exists. Bind `[server] listen` to the desktop's
  Tailscale address and set a token.
- Check that m4a from the phone transcribes through `whisper-server` (it
  converts with ffmpeg, which the package depends on).
- Note that `cyhm off` makes the phone get a 503, by design.

**The `dictate` container (measured 2026-12-01).** A Proxmox LXC on the
homelab: Debian 13, 6 cores of a Ryzen 7 5825U (AVX2, no GPU), 6 GB RAM,
reached as `root@dictate` over Tailscale SSH. whisper.cpp v1.9.6 and llama.cpp
b12907 are built from source in `/opt/src` with `GGML_NATIVE`. The models are in
`/opt/models`. Nothing runs as a service yet. Timings below use 6 threads:

| Speech-to-text | 11 s clip | 33 s clip | Peak RSS |
|---|---|---|---|
| `base.en` | 1.0 s | 1.7 s | 270 MB |
| `small.en` | 3.6 s | 5.0 s | 660 MB |
| `small.en-q5_1` | 4.6 s | 5.7 s | 380 MB |
| `large-v3-turbo-q5_0` (the desktop's model) | 24 s | 25 s | 770 MB |

- **Cleanup:** `qwen2.5:1.5b` in `llama-server` (`-t 6 -c 8192 --parallel 4
  --jinja`) scores 24/31, the same as on the desktop GPU. The median is 660 ms
  per case and the slowest is 3.6 s (a long ramble, many lines queued on the
  CPU). Peak RSS is 2.0 GB.
- **Use Ollama's GGUF, not Qwen's.** Qwen's official
  `qwen2.5-1.5b-instruct-q4_k_m.gguf` scored only 20/31 on the same server.
  Ollama's blob (`sha256-183715c4…`) is a different Q4_K_M file. Adding
  Ollama-style `repeat_penalty = 1.1` made Qwen's file worse (14/31).
- **Memory:** both servers together use about 2.3 GB, so RAM isn't the limit.
  The CPU is: Turbo is unusable here.

**Set up 2026-12-01.** `cyhm serve` runs as the `cyhm-serve` system unit
(`contrib/systemd/cyhm-serve.service`) as user `cyhm`, from
`/etc/cyhm/config.toml`, on `100.64.0.42:8177` (Tailscale only). The bearer
token is in `/etc/cyhm/token`. It uses `base.en` and `llama-server`, both
started on demand (`idle_seconds = 900`). `ffmpeg` is from Debian, and
`whisper-server --convert` accepts m4a. `cyhm` is built in `/opt/src/cyhm`
with Debian's `rustup`, and whisper.cpp and llama.cpp are linked statically.
Results, measured from the desktop:
- An 11 s clip takes 1.9 s warm (stt 1.0 s, llm 0.9 s) and 2.7 s cold.
  llama-server takes 2.1 s to start, at the same time as whisper.
- The m4a is transcribed at the same speed.
- A wrong token gets 401.
- Stopping the unit leaves neither server running.

To update it: `git archive HEAD | ssh root@dictate 'tar x -C /opt/src/cyhm'`,
then run `cargo build --release -p cyhm` there, copy the binary to
`/usr/local/bin/`, and restart the unit.

**First phone test, 2026-12-01.** The app is in `android/` (Kotlin, no
libraries; AGP 9.5.3, minSdk 33). The SDK is in `~/Projects/Android` (`ANDROID_HOME`). On a Galaxy
S20 FE (Android 13), a tap on the bubble over another app recorded (the
service is started from the app's screen, so it keeps while-in-use mic
access) and the server got the clip. With no field focused, the text went to
the clipboard, as designed. To set a debug build up without typing the token,
write `files/setup.json` with `run-as` (see `MainActivity.importSetupFile`).
- The clip was 4.5 s of 16 kHz AAC, with speech from 0.7 s. stt took 1.0 s;
  the llm took 2.9 s, cold.
- `base.en` heard "is the test" for "This is a test". The cause was Silero
  VAD's 30 ms default padding, not the model or the recorder: the same clip
  without VAD, with `small.en`, or with `--vad-speech-pad-ms 100` or more was
  right. All configs now use 200 ms. Silence and room noise still give no
  text.
- Not tested yet: inserting into a real field, Android 14+, and how the
  bubble survives the phone sleeping.

**Real phone clips (4, 2026-12-01):** typing into a focused field worked,
including in Obsidian and into the middle of existing text. Run through `cyhm
file` on `dictate`, `base.en` took about 1.1 s per clip and made two mistakes: "and
a Obsidian" for "in an Obsidian note" and "already-breathisting" for
"already pre-existing". `small.en` took about 3.6 s and fixed the first
("re-existing" for the second). The cleanup model fixed neither. (A plain
`curl` to whisper-server's `/inference` dropped every sentence after the
first; cyhm's own requests don't, so compare models through `cyhm file`.)

Still open: choosing between `base.en` and `small.en` on more real clips of the
user's voice; on four clips, `small.en` is better but about 2.5 s slower. The cleanup model also rewrote the JFK quote ("ask what" became
"but what"), which is worth an eval case.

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

## 7. History and feedback, for evals and fine-tuning

**Landed 2026-12-01: the store and the feedback API.** `[history]` saves every
dictation (audio as Opus, raw transcript, cleaned text, timings, host,
client) as append-only JSONL, and feedback (good/bad plus the corrected text)
as separate events. Available as `cyhm feedback`, `POST /v1/feedback`, and
`cyhm history pause|resume|export`. Checked end to end against a local
`cyhm serve` and a daemon on a separate socket. Not checked live: a desktop
dictation through the mic being saved (the code path is one call).

Next:
1. **Quickshell feedback card ✅ (2026-12-01).** It is in `Dictation.qml`, as
   described in `contrib/quickshell/README.md`. Checked in a separate
   Quickshell instance with a fake `cyhm`: the card, the edit view, closing
   by itself, and the exact `cyhm feedback` commands for an edited and an
   unchanged text. Not checked: real clicks (nothing here can click in a
   Wayland window), and whether `askRate = 0.25` feels right after a week.
2. **Android.** The same card on the bubble, plus implicit corrections: the
   accessibility service watches the field for about 30 s after inserting and
   sends any edit to the inserted span as `text`, with no rating.
3. **Mining.** A `cyhm-eval` helper that turns exported records with a
   corrected text into candidate `eval/cases.toml` entries, and suggests words
   for `[polish] vocabulary` from repeated corrections.
4. **Reading script** (built 2026-12-01). For speech-to-text, a read
   passage gives exact labels, which a dictation can't. The phone app's
   Read screen shows one passage at a time from `GET /v1/script`, posts the
   clip to `/v1/reading`, and shows what the current model heard and its
   word error rate; "I misread it" rates the reading `bad` so training skips
   it. The script itself is private and not in the repo: about 215
   passages written from the user's Mattermost posts (personal messages and
   instructions to the `wheatley` agent) and Claude Code prompts, kept in
   `~/.local/share/cyhm/corpus/` with those exports, and installed on
   `dictate` as `/etc/cyhm/script.txt`. It mixes short personal messages,
   long agent instructions, names and tool names, numbers and times, and
   spoken commands with self-corrections. Read at a normal pace it is
   roughly 30 to 40 minutes.
5. **Fine-tuning,** once there are a few hundred corrected pairs: LoRA on the
   cleanup model (check ROCm support in the training stack first). For
   Whisper, fine-tune `base.en` on the readings (rated `bad` ones left out)
   once there are about 20 minutes, convert it back to ggml, and compare it
   with stock `base.en` and `small.en` on held-out readings and real clips.

## Backlog

- `cyhm check`: ping every configured backend and report what is missing.
- An overall deadline for processing, so a chain of slow fallbacks cannot keep
  you waiting for minutes.
- Speech-to-text model size: compare `ggml-small.en` and `ggml-base.en` with
  the 550 MB turbo model on real clips (also relevant to on-device Android).
- Try Parakeet (shipped in the `whisper-cpp` package) as a smaller, faster
  English speech-to-text option; it has no server yet.
- Tune `[on_demand] idle_seconds` after a week of use.
