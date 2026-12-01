// A bar button for the cyhm dictation daemon. Needs BarButton.qml and
// Theme.qml from the same Quickshell config; see README.md here.
//
// Left click toggles recording, right click switches cyhm off (freeing the
// GPU) or back on, and scrolling cycles through the configured profiles.
// With [history] on, a card under the bar sometimes asks whether the last
// dictation came out right; middle click opens it for the last one.
import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import Quickshell
import Quickshell.Io
import Quickshell.Wayland

BarButton {
    id: root

    /// The cyhm binary; the bar's PATH may not include ~/.cargo/bin.
    property string cyhm: "cyhm"

    // From `cyhm status --follow`. "offline" means the daemon is not reachable.
    property string daemonState: "offline"
    property string profile: ""
    property var profiles: []
    property string lastError: ""

    property int seconds: 0
    /// A short-lived note: a command's error, or the profile just chosen.
    property string note: ""

    /// Show the feedback card from this bar. With one bar per monitor, set it
    /// on one of them only, or each bar opens its own card.
    property bool feedbackCard: true
    /// Share of ordinary dictations the card asks about. Dictations that look
    /// risky (see shouldAsk) are always asked about.
    property real askRate: 0.25
    /// Seconds before an untouched card goes away.
    property int cardSeconds: 8

    /// `last_dictation` from the status: {id, text, raw, polished, warnings}.
    property var last: null
    /// False until the first status line after (re)connecting, whose last
    /// dictation happened before this widget was watching.
    property bool caughtUp: false
    property bool cardOpen: false
    property bool editing: false

    function run(args) {
        if (action.running) return
        note = ""
        action.command = [cyhm].concat(args)
        action.running = true
    }

    function flash(text) {
        note = text
        noteTimer.restart()
    }

    function words(text) {
        return (text.toLowerCase().match(/[a-z0-9']+/g) ?? [])
    }

    /// Ask when cleanup may have gone wrong: a fallback or raw text, a long
    /// dictation, or a reply that added words or dropped many. Otherwise ask
    /// about a random share, so good results are rated too.
    function shouldAsk(dictation) {
        if (dictation.warnings.length || !dictation.polished || dictation.text.length >= 200) return true
        const fillers = new Set(["um", "uh", "er", "ah", "hmm", "like", "so", "you", "know", "i", "mean", "actually", "basically"])
        const raw = words(dictation.raw)
        const clean = words(dictation.text)
        const rawSet = new Set(raw)
        const cleanSet = new Set(clean)
        const added = clean.filter(word => !rawSet.has(word)).length
        const dropped = raw.filter(word => !cleanSet.has(word) && !fillers.has(word)).length
        if (added >= 2 || (raw.length && dropped / raw.length > 0.35)) return true
        return Math.random() < askRate
    }

    function openCard() {
        if (!feedbackCard || !last) return
        editing = false
        editor.text = last.text
        cardOpen = true
        cardTimer.restart()
    }

    function closeCard() {
        cardOpen = false
        editing = false
    }

    /// Sends feedback on the dictation the card shows, then closes it.
    function rate(rating, corrected) {
        if (!last || sender.running) return
        const args = [cyhm, "feedback", rating, "--id", last.id]
        if (corrected !== undefined) args.push("--text", corrected)
        sender.command = args
        sender.running = true
        closeCard()
    }

    function saveEdit() {
        const corrected = editor.text.trim()
        if (!corrected || corrected === last.text.trim()) rate("good")
        else rate("bad", corrected)
    }

    text: {
        if (note) return "MIC  " + note
        switch (daemonState) {
        case "recording": return "● " + Math.floor(seconds / 60) + ":" + String(seconds % 60).padStart(2, "0")
        case "processing": return "MIC  …"
        case "off": return "MIC  off"
        case "offline": return "MIC  —"
        default: return lastError ? "MIC  !" : "MIC"
        }
    }
    textColor: daemonState === "recording" || lastError ? Theme.danger
        : daemonState === "off" || daemonState === "offline" ? Theme.muted
        : Theme.accent
    tip: {
        if (daemonState === "offline") return "cyhm is not running · systemctl --user start cyhm"
        const lines = [
            daemonState === "off" ? "Dictation off, GPU memory free · right click to turn on"
                : "Click to " + (daemonState === "recording" ? "stop and type" : "dictate") + " · right click frees the GPU",
            "Profile: " + profile + (profiles.length > 1 ? " · scroll to switch" : ""),
        ]
        if (lastError) lines.push("Last error: " + lastError)
        if (last) lines.push("Middle click to rate the last dictation")
        return lines.join("\n")
    }

    onClicked: run(["toggle"])

    // BarButton only handles the left button; this takes the rest and lets
    // left clicks and hovering through to it.
    MouseArea {
        anchors.fill: parent
        acceptedButtons: Qt.RightButton | Qt.MiddleButton
        onClicked: event => {
            if (event.button === Qt.MiddleButton) root.cardOpen ? root.closeCard() : root.openCard()
            else root.run([root.daemonState === "off" ? "on" : "off"])
        }
        onWheel: event => {
            if (root.profiles.length < 2 || root.daemonState === "offline") return
            const step = event.angleDelta.y > 0 ? -1 : 1
            const index = root.profiles.indexOf(root.profile)
            const next = root.profiles[(index + step + root.profiles.length) % root.profiles.length]
            root.run(["profile", next])
            root.flash(next)
        }
    }

    Process {
        id: follow
        command: [root.cyhm, "status", "--follow"]
        running: true
        stdout: SplitParser {
            onRead: line => {
                try {
                    const status = JSON.parse(line)
                    if (status.error) return
                    if (status.state === "recording" && root.daemonState !== "recording") {
                        root.seconds = 0
                        // Starting another dictation answers the card for this one.
                        if (!root.editing) root.closeCard()
                    }
                    const last = status.last_dictation ?? null
                    const fresh = last && (!root.last || root.last.id !== last.id)
                    root.last = last
                    if (fresh && root.caughtUp && root.shouldAsk(last)) root.openCard()
                    root.caughtUp = true
                    root.daemonState = status.state
                    root.profile = status.profile
                    root.profiles = status.profiles ?? []
                    root.lastError = status.last_error ?? ""
                } catch (error) { console.warn("cyhm status: " + line) }
            }
        }
        // The daemon is down or restarting: keep trying, quietly.
        onExited: (code, status) => {
            root.daemonState = "offline"
            root.caughtUp = false
            restart.start()
        }
    }
    Timer { id: restart; interval: 3000; onTriggered: follow.running = true }

    Process {
        id: action
        stdout: StdioCollector {}
        stderr: StdioCollector {
            onStreamFinished: {
                // `cyhm` prints "Error: busy: ..." and the like.
                const message = text.trim().replace(/^Error:\s*/, "")
                if (message) root.flash(message.length > 28 ? message.slice(0, 27) + "…" : message)
            }
        }
    }

    Process {
        id: sender
        stdout: StdioCollector {}
        stderr: StdioCollector {
            onStreamFinished: {
                const message = text.trim().replace(/^Error:\s*/, "")
                if (message) root.flash(message.length > 28 ? message.slice(0, 27) + "…" : message)
            }
        }
        onExited: (code, status) => { if (code === 0) root.flash("thanks ✓") }
    }

    Timer { id: noteTimer; interval: 2500; onTriggered: root.note = "" }
    Timer {
        id: cardTimer
        interval: root.cardSeconds * 1000
        running: root.cardOpen && !root.editing && !cardHover.hovered
        onTriggered: root.closeCard()
    }

    // Under the bar on the right, like the bar's menus. It takes no keyboard
    // focus, so the window that was just typed into keeps it, except while
    // the text is being edited. On the Top layer, so a fullscreen game hides it.
    PanelWindow {
        id: card
        visible: root.cardOpen
        anchors { top: true; right: true }
        margins { top: 40; right: 12 }
        implicitWidth: 440
        implicitHeight: cardContents.implicitHeight + 28
        exclusiveZone: 0
        color: "transparent"
        WlrLayershell.namespace: "cyhm-feedback"
        WlrLayershell.layer: WlrLayer.Top
        WlrLayershell.keyboardFocus: root.editing ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None

        Rectangle {
            anchors.fill: parent
            color: Theme.surface; radius: 12
            border.color: Theme.border; border.width: 1
            HoverHandler { id: cardHover }

            ColumnLayout {
                id: cardContents
                anchors { left: parent.left; right: parent.right; top: parent.top; margins: 14 }
                spacing: 10

                RowLayout {
                    Layout.fillWidth: true
                    Text {
                        Layout.fillWidth: true
                        text: root.editing ? "What should it have said?" : "Did that come out right?"
                        color: Theme.accent; font.family: Theme.font; font.pixelSize: 16; font.bold: true
                    }
                    BarButton { text: "×"; tip: "Skip"; onClicked: root.closeCard() }
                }

                Text {
                    visible: !root.editing
                    Layout.fillWidth: true
                    text: root.last ? root.last.text : ""
                    wrapMode: Text.Wrap; maximumLineCount: 5; elide: Text.ElideRight
                    color: Theme.foreground; font.family: Theme.font; font.pixelSize: 15
                }
                Text {
                    visible: !root.editing && root.last && (!root.last.polished || root.last.warnings.length > 0)
                    Layout.fillWidth: true
                    text: !root.last ? "" : !root.last.polished ? "Not cleaned up: the raw transcript was typed"
                        : "Cleaned up after a fallback"
                    wrapMode: Text.Wrap
                    color: Theme.muted; font.family: Theme.font; font.pixelSize: 13
                }

                ScrollView {
                    visible: root.editing
                    Layout.fillWidth: true
                    Layout.preferredHeight: Math.min(220, Math.max(80, editor.implicitHeight))
                    TextArea {
                        id: editor
                        wrapMode: TextEdit.Wrap
                        focus: root.editing
                        color: Theme.foreground; selectionColor: Theme.border; selectedTextColor: Theme.foreground
                        font.family: Theme.font; font.pixelSize: 15
                        background: Rectangle { color: Theme.background; radius: 8; border.color: Theme.hover }
                        Keys.onEscapePressed: root.editing = false
                        Keys.onPressed: event => {
                            if ((event.key === Qt.Key_Return || event.key === Qt.Key_Enter)
                                && (event.modifiers & Qt.ControlModifier)) {
                                root.saveEdit()
                                event.accepted = true
                            }
                        }
                    }
                }

                RowLayout {
                    Layout.fillWidth: true
                    spacing: 6
                    BarButton {
                        visible: !root.editing; text: "Good"; textColor: Theme.accent
                        onClicked: root.rate("good")
                    }
                    BarButton {
                        visible: !root.editing; text: "Bad"; textColor: Theme.danger
                        tip: "It was wrong; Edit says how"
                        onClicked: root.rate("bad")
                    }
                    BarButton {
                        visible: !root.editing; text: "Edit…"
                        tip: "Correct it; the correction is what training uses"
                        onClicked: {
                            editor.text = root.last.text
                            root.editing = true
                            editor.forceActiveFocus()
                            editor.cursorPosition = editor.length
                        }
                    }
                    BarButton {
                        visible: root.editing; text: "Save"; textColor: Theme.accent; tip: "Ctrl+Enter"
                        onClicked: root.saveEdit()
                    }
                    BarButton {
                        visible: root.editing; text: "Cancel"; tip: "Escape"
                        onClicked: root.editing = false
                    }
                    Item { Layout.fillWidth: true }
                }

                // Time left before the card goes away; it stops while hovered.
                Rectangle {
                    visible: !root.editing
                    Layout.fillWidth: true
                    Layout.preferredHeight: 2
                    color: Theme.hover
                    Rectangle {
                        id: countdown
                        height: parent.height; color: Theme.border
                        width: parent.width
                    }
                    NumberAnimation {
                        target: countdown; property: "width"
                        from: countdown.parent.width; to: 0
                        duration: root.cardSeconds * 1000
                        running: cardTimer.running
                    }
                }
            }
        }
    }
    Timer {
        interval: 1000; repeat: true; running: root.daemonState === "recording"
        onTriggered: root.seconds++
    }
}
