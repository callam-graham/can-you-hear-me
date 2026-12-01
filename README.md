# can-you-hear-me

Self-hosted dictation, meant as a replacement for Wispr Flow on a Linux desktop
and an Android phone: press a key, talk, and lightly edited text is typed into
the focused window. Speech-to-text and the cleanup LLM are swappable backends,
grouped into profiles with automatic fallback.

The local setup aims to be light. The cleanup model should be the smallest one
that still does the job well, so dictation can run alongside everything else on
the GPU instead of taking it over.

```
mic ──► speech-to-text ──► cleanup LLM ──► typed into the focused window
        whisper-server     Ollama
        OpenRouter         claude CLI
                           OpenRouter
```

## Layout

- `crates/cyhm-core`: config, backends, cleanup prompt, and the fallback
  pipeline. No audio or desktop code, so an Android app can reuse it.
- `crates/cyhm`: the Linux daemon and CLI. Records through `pw-record`, types
  through `wtype`, and optionally serves an HTTP API for other devices.

## Desktop setup (Arch, niri)

```sh
sudo pacman -S pipewire wtype wl-clipboard libnotify ollama whisper-cpp ggml-vulkan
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

## Formatting commands

Say "new paragraph", "new line", or "bullet point" (also "next bullet") while
dictating. These are turned into blank lines, line breaks, and `- ` list items
in code rather than by the model, so they work the same with every backend.
Each line is then cleaned up separately, and the layout is put back together
afterwards. The flip side is that these phrases cannot be dictated literally.

## Choosing a cleanup model

`cyhm-eval` runs the transcripts in `eval/cases.toml` through each model in
`eval/config.toml` and reports pass rate, similarity to the expected text,
latency, and the VRAM Ollama reports:

```sh
cargo run --release -p cyhm-eval                         # every model
cargo run --release -p cyhm-eval -- -p qwen2.5-1.5b -v   # one model, every reply
```

Pull the models first (`ollama pull qwen2.5:1.5b`, ...). The goal is the
smallest model that passes, not the best-scoring one.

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

Enable `[server]` in the config to let other devices use the desktop's backends.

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
Traffic is plain HTTP: bind it to a Tailscale or LAN address you trust.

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

## Not built yet

- Android client (keyboard or floating button) that records and calls the HTTP API.
- An embedded speech-to-text engine, so the desktop needs no separate
  `whisper-server` and the phone can transcribe offline.
- Quickshell widget.
