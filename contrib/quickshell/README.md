# Quickshell bar button

`Dictation.qml` shows the cyhm daemon's state in a Quickshell bar. It follows
`cyhm status --follow`, so it updates immediately and reconnects (every 3 s)
when the daemon restarts.

| Shows | Meaning |
|---|---|
| `MIC` | ready |
| `● 0:12` | recording, with the time so far |
| `MIC  …` | transcribing and cleaning up |
| `MIC  !` | the last dictation failed; the tooltip says why |
| `MIC  off` | `cyhm off`: nothing is loaded on the GPU |
| `MIC  —` | the daemon is not running |

Left click toggles recording, right click switches cyhm off or on, and the
scroll wheel cycles through profiles (until the daemon restarts).

It extends `BarButton.qml` and uses the `Theme` singleton from the user's
config in `~/.config/quickshell/`. To add it, link it there and put it in the
bar's `Row`:

```sh
ln -s "$PWD/contrib/quickshell/Dictation.qml" ~/.config/quickshell/
```

```qml
Dictation {}
```

Set `cyhm: "/path/to/cyhm"` if `cyhm` is not on the bar's `PATH`.
