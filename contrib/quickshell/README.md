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

## Feedback card

With `[history]` in the cyhm config, a card under the bar asks "Did that come
out right?" after some dictations:

- **Good** and **Bad** rate it.
- **Edit…** opens the text to correct. Ctrl+Enter saves, and Escape goes back.
  A changed text is saved as `bad` with the correction. Unchanged, it counts
  as `good`.

The correction is what training uses. To keep the card from becoming a chore,
it always asks when cleanup may have gone wrong, and otherwise asks about a
random 25% (`askRate`):

- a fallback was used, or the raw transcript was typed;
- the text is 200 characters or more;
- the model added words, or dropped many that aren't fillers.

Middle click the button to rate the last dictation at any time.

The card goes away after 8 s (`cardSeconds`); hovering stops the countdown,
and it closes when a new recording starts. It takes no keyboard focus, so the
window you dictated into keeps it, except while you edit. It sits on the Top
layer, so a fullscreen game covers it. With one bar per monitor, set
`feedbackCard: false` on all but one.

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
