# can-you-hear-me

Self-hosted dictation: press a key, talk, and lightly edited text is typed into
the focused window. Speech-to-text and the cleanup LLM are swappable backends,
grouped into profiles with automatic fallback.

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
sudo pacman -S pipewire wtype wl-clipboard libnotify ollama
cargo install --path crates/cyhm
mkdir -p ~/.config/cyhm && cp config.example.toml ~/.config/cyhm/config.toml
```

Local backends:

```sh
# Speech to text: whisper.cpp built with Vulkan (AUR: whisper.cpp-vulkan)
whisper-server -m ggml-large-v3-turbo.bin --port 8178 \
  --inference-path /v1/audio/transcriptions
# Cleanup LLM
ollama pull gemma3:4b
```

Run `cyhm daemon` (from niri's `spawn-at-startup` or a systemd user unit) and
bind a key in `~/.config/niri/config.kdl`:

```kdl
binds {
    Mod+D { spawn "cyhm" "toggle"; }
    Mod+Shift+D { spawn "cyhm" "cancel"; }
}
```

## Commands

| Command | Effect |
| --- | --- |
| `cyhm daemon` | Run the background service |
| `cyhm serve` | Run only the HTTP API, for a server with no mic or desktop |
| `cyhm toggle` / `start` / `stop` | Control recording; stopping inserts the text |
| `cyhm cancel` | Discard the recording or abandon processing |
| `cyhm status [--follow]` | Status as JSON, optionally one line per change |
| `cyhm profile [NAME]` | Show or switch the active profile |
| `cyhm file clip.wav` | Run the pipeline on an audio file, no daemon needed |
| `cyhm polish "some text"` | Clean up text only, no daemon needed |

`cyhm status --follow` is meant for a status bar: each line looks like
`{"state":"recording","profile":"local","last_error":null}` with `state` one of
`idle`, `recording`, `processing`. A bar button can run `cyhm toggle`.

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

`POST /v1/polish` takes a plain-text body instead. Both accept `?profile=NAME`.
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
