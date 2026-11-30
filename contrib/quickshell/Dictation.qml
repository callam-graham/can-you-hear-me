// A bar button for the cyhm dictation daemon. Needs BarButton.qml and
// Theme.qml from the same Quickshell config; see README.md here.
//
// Left click toggles recording, right click switches cyhm off (freeing the
// GPU) or back on, and scrolling cycles through the configured profiles.
import QtQuick
import Quickshell.Io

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
        return lines.join("\n")
    }

    onClicked: run(["toggle"])

    // BarButton only handles the left button; this takes the rest and lets
    // left clicks and hovering through to it.
    MouseArea {
        anchors.fill: parent
        acceptedButtons: Qt.RightButton
        onClicked: root.run([root.daemonState === "off" ? "on" : "off"])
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
                    if (status.state === "recording" && root.daemonState !== "recording") root.seconds = 0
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

    Timer { id: noteTimer; interval: 2500; onTriggered: root.note = "" }
    Timer {
        interval: 1000; repeat: true; running: root.daemonState === "recording"
        onTriggered: root.seconds++
    }
}
