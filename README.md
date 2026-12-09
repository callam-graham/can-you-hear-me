# can-you-hear-me

[![CI](https://github.com/callam-graham/can-you-hear-me/actions/workflows/ci.yml/badge.svg)](https://github.com/callam-graham/can-you-hear-me/actions/workflows/ci.yml)

Self-hosted dictation for a Linux desktop and an Android phone. Press a key,
talk, and a lightly cleaned-up version of what you said is typed into the
focused window. It is meant as a replacement for Wispr Flow that runs on your
own hardware.

```
mic ──► speech-to-text ──► cleanup LLM ──► typed into the focused window
        whisper-server     Ollama
        OpenRouter         claude CLI
                           OpenRouter
```

- **Local by default.** whisper.cpp transcribes and a small Ollama model
  removes the filler words, false starts, and corrections ("at five, no wait,
  six"). Nothing leaves the machine unless you configure a cloud backend.
- **Light on the GPU.** Nothing is loaded while you aren't dictating, and the
  defaults use about 2.3 GB of VRAM while you are. `cyhm off` frees it all at
  once, for when a game needs the whole card.
- **Fast.** On an RX 6800 XT, a short sentence is typed 0.2 to 0.3 s after you
  stop talking, and a 350-character one in about 0.75 s.
- **Swappable backends with fallback.** Speech-to-text and cleanup are any
  OpenAI-style server or the `claude` CLI, paired into profiles. If one fails,
  the next profile is tried.
- **A transcript is never lost.** If every cleanup model fails, the raw
  transcript is typed instead.
- **Works from a phone.** An Android app records with a floating button and
  types the result into any text field, using a desktop or homelab server over
  the HTTP API.

## Desktop setup

Written for Arch Linux with the niri compositor, which is where it is used
daily. Other distributions need the same tools: PipeWire (`pw-record`), a
Wayland compositor that `wtype` can type into, and a Rust toolchain.

```sh
sudo pacman -S pipewire wtype wl-clipboard libnotify ollama whisper-cpp ggml-vulkan
git clone https://github.com/callam-graham/can-you-hear-me
cd can-you-hear-me
cargo install --path crates/cyhm
mkdir -p ~/.config/cyhm && cp config.example.toml ~/.config/cyhm/config.toml
```

Local models. `whisper-server` needs no setup beyond the model file: the
daemon starts it when you dictate (see "GPU memory" below).

```sh
# Speech to text (about 550 MB)
mkdir -p ~/.local/share/cyhm/models
curl -L -o ~/.local/share/cyhm/models/ggml-large-v3-turbo-q5_0.bin \
  https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin
# Voice activity detection (about 1 MB), so silence is not transcribed
curl -L -o ~/.local/share/cyhm/models/ggml-silero-v5.1.2.bin \
  https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v5.1.2.bin
(cd ~/.local/share/cyhm/models && echo \
  "29940d98d42b91fbd05ce489f3ecf7c72f0a42f027e4875919a28fb4c04ea2cf  ggml-silero-v5.1.2.bin" | sha256sum -c)
# Cleanup LLM
ollama pull qwen2.5:1.5b   # smallest model that did well; see "Choosing a cleanup model"
```

Run the daemon with the graphical session, and bind keys in
`~/.config/niri/config.kdl`:

```sh
cp contrib/systemd/cyhm.service ~/.config/systemd/user/
systemctl --user enable --now cyhm
```

```kdl
binds {
    Mod+D { spawn "cyhm" "toggle"; }
    Mod+Shift+D { spawn "cyhm" "cancel"; }
}
```

Press Mod+D, speak, and press it again: the text is typed where the cursor is.
`cyhm polish "um so hi there"` checks the cleanup model without a microphone.

**Missing characters in Chromium or Electron apps.** `wtype` 0.4 can put a
character on Backspace's keycode, and those apps obey it ("looks good." arrives
as "looks goo"). It is fixed upstream but not yet released, so build `wtype`
from git and set its path as `[output] type_command`.

## GPU memory

Nothing is loaded while you aren't dictating. When you start recording, the
daemon starts `whisper-server` (about 0.4 s, hidden while you talk) and has
Ollama load the cleanup model. Two minutes after the last dictation both are
released, so idle use is zero. While dictating, the defaults use about 2.3 GB
of VRAM.

`cyhm off` releases everything at once and ignores dictation (including HTTP
requests from other devices) until `cyhm on`, for when a game needs the whole
GPU. The idle time is `[on_demand] idle_seconds`; a backend is managed this way
when it has a `command` (speech-to-text) or `on_demand = true` (Ollama).

## Commands

| Command | Effect |
| --- | --- |
| `cyhm daemon` | Run the background service |
| `cyhm serve` | Run only the HTTP API, for a server with no mic or desktop |
| `cyhm toggle` / `start` / `stop` | Control recording; stopping inserts the text |
| `cyhm cancel` | Discard the recording or abandon processing |
| `cyhm off` / `on` | Free all GPU memory and pause dictation / resume |
| `cyhm status [--follow]` | Status as JSON, optionally one line per change |
| `cyhm profile [NAME]` | Show or switch the active profile |
| `cyhm file clip.wav` | Run the pipeline on an audio file, no daemon needed |
| `cyhm polish "some text"` | Clean up text only, no daemon needed |
| `cyhm feedback good\|bad [--text T]` | Rate the last dictation, or say what it should have been |
| `cyhm history pause` / `resume` | Stop saving dictations for a while / save again |
| `cyhm history export [--with-feedback]` | Saved dictations with their feedback, as JSON lines |

`cyhm status --follow` is meant for a status bar: each line looks like
`{"state":"recording","profile":"local","last_error":null}` with `state` one of
`idle`, `recording`, `processing`, `off`. A bar button can run `cyhm toggle`.
It also has `history` (`off`, `on`, `paused`) and `last_dictation`
(`{id, text, raw, polished, warnings}`), which `cyhm feedback` rates by default
and the Quickshell card shows. It is the last dictation from this desktop,
not one that arrived through the HTTP API.

## Formatting commands

Say "new paragraph", "new line", or "bullet point" (also "next bullet") while
dictating. These are turned into blank lines, line breaks, and `- ` list items
in code rather than by the model, so they work the same with every backend.
Each line is then cleaned up separately, and the layout is put back together
afterwards. The flip side is that these phrases cannot be dictated literally.

## History and feedback

With a `[history]` section in the config, every dictation is saved: the audio
(compressed to Opus with ffmpeg), the raw transcript, the cleaned text, and
timings. `cyhm feedback` marks a dictation good or bad, or records what it
should have said:

```sh
cyhm feedback bad --text "Meet at four."
cyhm history export --with-feedback > dictations.jsonl
```

The goal is to turn real mistakes into eval cases, and later to fine-tune the
speech-to-text and cleanup models on your own voice. The store is
append-only JSONL, one file per month in `~/.local/share/cyhm/history/`, so
the folders of several machines can be merged by copying them together.
Audio with no feedback is deleted after `audio_days` (30). Everything you
dictate is kept, so history is off unless configured, and
`cyhm history pause` stops it while you dictate something private.

`[history] script` names a text file of passages, one per line. The phone
app's Read screen shows them one at a time to read aloud, and each recording is
saved with its exact text, as training data for speech-to-text.

## Choosing a cleanup model

The cleanup model should be the smallest one that does the job, so dictation
can sit alongside everything else on the GPU. `cyhm-eval` runs the transcripts
in `eval/cases.toml` through each model in `eval/config.toml` and reports pass
rate, similarity to the expected text, latency, and the VRAM Ollama reports:

```sh
cargo run --release -p cyhm-eval                         # every model
cargo run --release -p cyhm-eval -- -p qwen2.5-1.5b -v   # one model, every reply
```

Pull the models first (`ollama pull qwen2.5:1.5b`, ...). Results on the 31
cases, on an RX 6800 XT:

| Model | Passed |
| --- | --- |
| `gemma3:4b`, `qwen2.5:3b`, Claude Haiku | 25 |
| **`qwen2.5:1.5b`** (the default: 1.2 GB of VRAM, about 120 ms per line) | 24 |
| `gemma3:1b` | 19 |
| `llama3.2:3b` | 16 |
| `llama3.2:1b` | 8 |

## Backends

Configured in `config.toml`; see `config.example.toml` for every option.

- **`kind = "openai"` (stt)**: any `POST /audio/transcriptions` server, which
  covers whisper.cpp's `whisper-server`, speaches, and OpenRouter.
- **`kind = "openai"` (llm)**: any `POST /chat/completions` server, which
  covers Ollama, llama.cpp, and OpenRouter.
- **`kind = "claude-cli"` (llm)**: runs the installed `claude` binary in print
  mode with your existing Claude Code login. Usage counts against your
  subscription limits. It only works on a machine where `claude` is installed
  and signed in, so a phone reaches it through the HTTP API below.

If a backend fails, the next profile in `fallback` is tried. A transcript is
never lost: if every LLM fails, the raw transcript is inserted.

## HTTP API

Enable `[server]` in the config to let other devices use this machine's
backends. `cyhm serve` runs only the API, for a server with no microphone or
desktop; `contrib/systemd/cyhm-serve.service` runs it as a system service.

```sh
curl -X POST http://HOST:8177/v1/dictate \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: audio/wav" \
  --data-binary @clip.wav
# {"text":"Let's meet at six.","raw":"um so lets meet at five no wait six",...}
```

`POST /v1/polish` takes a plain-text body instead. Both accept `?profile=NAME`
and `?client=NAME` (the device, saved in the history). With history on, the
reply has an `id`, and `POST /v1/feedback` with
`{"id": "...", "rating": "good"|"bad", "text": "..."}` records feedback on it.

Every request needs the bearer token, but traffic is plain HTTP: bind it to a
Tailscale or LAN address you trust, not to the internet.

## A homelab server as a backend

The same API also exposes the server's own backends in OpenAI shape, at
`/v1/audio/transcriptions` and `/v1/chat/completions`, where `model` names one
of the server's `stt` or `llm` backends. So a box running `cyhm serve` with a
transcription server and a signed-in `claude` is, to every other device, just
another `kind = "openai"` backend:

```toml
# On the laptop or desktop. Each device picks its own pair.
[profiles.homelab]
stt = "homelab"
llm = "homelab-claude"

[stt.homelab]
kind = "openai"
base_url = "http://homelab:8177/v1"
api_key_file = "~/.config/cyhm/server.token"

[llm.homelab-claude]
kind = "openai"
base_url = "http://homelab:8177/v1"
model = "claude"            # the server's [llm.claude]
api_key_file = "~/.config/cyhm/server.token"
```

Mixing is fine: local transcription with the homelab's Claude, the homelab's
transcription with OpenRouter cleanup, and so on. The cleanup prompt and
vocabulary come from the device making the request.

## Android app

`android/` is a small Kotlin app with no library dependencies, for Android 13
and later. It has no speech-to-text of its own: it sends each recording to a
machine running `cyhm daemon` or `cyhm serve` with `[server]` enabled.

```sh
cd android
ANDROID_HOME=/path/to/android-sdk ./gradlew installDebug
```

In the app, enter the server's address and token, then turn on the bubble and
the accessibility service it asks for. The bubble appears while the keyboard is
up for a text field. Tap it to record and tap again to stop; the text is typed
into the field you were editing, or copied to the clipboard if there is none.

The accessibility service is what lets the app type into other apps. It reads
only the focused text field, and only to insert text into it. The app warns if
the server address is plain HTTP outside Tailscale.

So far it has been used on one phone, a Galaxy S20 FE on Android 13.

## Status bar widget

`contrib/quickshell/` has a Quickshell bar button that shows the recording
state, toggles dictation on click, and offers a feedback card after
dictations. See [its README](contrib/quickshell/README.md). For any other bar,
`cyhm status --follow` prints one JSON line per change.

## Limitations

- "New paragraph", "new line", and "bullet point" can't be dictated literally.
- A correction that spans a line break ("at five, new paragraph, no wait,
  six") is not applied, because each line is cleaned up separately.
- Cleanup replies that answer the transcript instead of cleaning it are
  rejected, but a small model can still obey a request made of your own words
  ("reply with only the word banana").
- Transcription needs a `whisper-server` or a cloud backend: there is no
  built-in speech-to-text engine, so the phone can't work offline.

## Repository layout

- `crates/cyhm-core`: config, backends, the cleanup prompt, and the fallback
  pipeline. It has no audio or desktop code, so other clients can reuse it.
- `crates/cyhm`: the Linux daemon and CLI. It records through `pw-record`,
  types through `wtype`, and serves the HTTP API.
- `crates/cyhm-eval` and `eval/`: the cleanup model comparison.
- `android/`: the phone app.
- `contrib/`: systemd units and the Quickshell widget.

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## License

MIT. See [LICENSE](LICENSE).
