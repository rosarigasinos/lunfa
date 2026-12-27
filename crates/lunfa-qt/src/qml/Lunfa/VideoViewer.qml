// A video over the whole window (#237), in the same dark viewer as pictures. Qt
// Multimedia plays it from a loopback URL that serves the decrypted bytes from memory
// that the core gives (OpenVideo, hub/video.rs), so nothing decrypted touches the disk.
//
// Main.qml loads this file with a Loader: if Qt Multimedia isn't installed, only the
// video viewer is missing (Main says so), not the whole window.
//
// Keys: Space or K plays and pauses, ←/→ seek 5 s, ↑/↓ change the volume, M mutes,
// F toggles full screen, Esc leaves full screen, then closes.
import QtQuick
import QtQuick.Controls.Fusion
import QtMultimedia

Rectangle {
    id: viewer

    property bool open: false
    // The loopback URL, or empty.
    property string source: ""
    // A problem the hub found (no URL then), shown instead of the video.
    property string problem: ""
    // How much has arrived, 0..1: a video still downloading plays as it comes (#238).
    property real arrived: 1

    signal closeRequested()

    // For the smoke check: how far it has played, and what the player said went wrong.
    readonly property int playedMs: player.position
    // The URL carries the clip's token: never let it into an error text or a log.
    readonly property string playerError: viewer.source.length > 0
        ? player.errorString.split(viewer.source).join("…") : player.errorString
    // A decoded frame reached the video sink (its size is known): the picture is there
    // even where the renderer can't draw it (the software one in offscreen smoke runs).
    readonly property bool framed: output.sourceRect.width > 0 && output.sourceRect.height > 0
    readonly property bool fullScreen: Window.window !== null
        && Window.window.visibility === Window.FullScreen
    // What the window was before full screen, to go back to.
    property int windowedVisibility: Window.Windowed

    visible: open
    color: "#e6000000"
    focus: open

    onOpenChanged: if (!open) leave()

    function leave() {
        player.stop()
        if (fullScreen)
            toggleFullScreen()
    }
    function toggleFullScreen() {
        const w = Window.window
        if (w === null)
            return
        if (w.visibility === Window.FullScreen) {
            w.visibility = viewer.windowedVisibility
        } else {
            viewer.windowedVisibility = w.visibility
            w.visibility = Window.FullScreen
        }
    }
    function togglePlay() {
        if (player.playbackState === MediaPlayer.PlayingState)
            player.pause()
        else
            player.play()
    }
    function seekBy(ms) {
        player.position = Math.max(0, Math.min(player.duration, player.position + ms))
    }
    function timeText(ms) {
        const s = Math.max(0, Math.floor(ms / 1000))
        const m = Math.floor(s / 60)
        const h = Math.floor(m / 60)
        const two = (n) => (n < 10 ? "0" : "") + n
        return h > 0 ? h + ":" + two(m % 60) + ":" + two(s % 60) : m + ":" + two(s % 60)
    }

    Keys.onEscapePressed: {
        if (viewer.fullScreen)
            viewer.toggleFullScreen()
        else
            viewer.closeRequested()
    }
    Keys.onSpacePressed: viewer.togglePlay()
    Keys.onLeftPressed: viewer.seekBy(-5000)
    Keys.onRightPressed: viewer.seekBy(5000)
    Keys.onUpPressed: audio.volume = Math.min(1, audio.volume + 0.1)
    Keys.onDownPressed: audio.volume = Math.max(0, audio.volume - 0.1)
    Keys.onPressed: (event) => {
        if (event.key === Qt.Key_K) {
            viewer.togglePlay()
        } else if (event.key === Qt.Key_M) {
            audio.muted = !audio.muted
        } else if (event.key === Qt.Key_F) {
            viewer.toggleFullScreen()
        } else {
            return
        }
        event.accepted = true
    }

    MediaPlayer {
        id: player
        source: viewer.open ? viewer.source : ""
        videoOutput: output
        audioOutput: AudioOutput { id: audio }
        // Plays as soon as it opens; the last clip's kept picture goes first.
        onSourceChanged: {
            output.clearOutput()
            if (source.toString().length > 0)
                play()
        }
    }

    // a11y: backdrop (Esc and the ✕ close it)
    MouseArea {
        anchors.fill: parent
        onClicked: viewer.closeRequested()
        onWheel: (wheel) => wheel.accepted = true
    }

    VideoOutput {
        id: output
        anchors { left: parent.left; right: parent.right; top: parent.top; bottom: controls.top }
        anchors.margins: viewer.fullScreen ? 0 : 40
        fillMode: VideoOutput.PreserveAspectFit
        // The last picture stays up when the clip ends, until it plays again or closes.
        endOfStreamPolicy: VideoOutput.KeepLastFrame

        // A click on the picture plays or pauses; a double click is full screen.
        // a11y: the controls below do the same, with names
        MouseArea {
            anchors.centerIn: parent
            width: output.contentRect.width
            height: output.contentRect.height
            onClicked: viewer.togglePlay()
            onDoubleClicked: viewer.toggleFullScreen()
        }
    }

    BusyIndicator {
        anchors.centerIn: output
        // Also while the core fetches the video and has no URL yet.
        running: viewer.open && viewer.problem.length === 0 && player.error === MediaPlayer.NoError
            && (viewer.source.length === 0
                || player.mediaStatus === MediaPlayer.LoadingMedia
                || player.mediaStatus === MediaPlayer.BufferingMedia
                || player.mediaStatus === MediaPlayer.StalledMedia)
        visible: running
    }

    // What went wrong: the hub's sentence, or the player's.
    Rectangle {
        readonly property string text: viewer.problem.length > 0 ? viewer.problem
            : player.error !== MediaPlayer.NoError
                ? qsTr("This video can't be played: %1").arg(viewer.playerError || qsTr("unknown problem"))
                : ""
        visible: text.length > 0
        anchors.centerIn: output
        width: Math.min(viewer.width - 80, problemText.implicitWidth + 24)
        height: problemText.implicitHeight + 12
        radius: 12
        color: "#cc000000"

        Text {
            id: problemText
            anchors.centerIn: parent
            width: Math.min(implicitWidth, viewer.width - 104)
            text: parent.text
            color: "white"
            textFormat: Text.PlainText
            wrapMode: Text.Wrap
            horizontalAlignment: Text.AlignHCenter
            font.pixelSize: Theme.fontBody
        }
    }

    // Play, the seek bar, the time, the volume and full screen.
    Rectangle {
        id: controls
        anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
        height: 52
        color: "#cc24282e"
        palette.windowText: "white"
        palette.buttonText: "white"

        // Keeps clicks here from closing the viewer.
        // a11y: background of the controls
        MouseArea { anchors.fill: parent }

        Row {
            id: left
            anchors { left: parent.left; leftMargin: 12; verticalCenter: parent.verticalCenter }
            spacing: 8

            ToolButton {
                text: player.playbackState === MediaPlayer.PlayingState ? Theme.icon.pause : Theme.icon.play
                font.family: Theme.iconFont
                font.pixelSize: 18
                Accessible.name: player.playbackState === MediaPlayer.PlayingState
                    ? qsTr("Pause") : qsTr("Play")
                onClicked: viewer.togglePlay()
            }
            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: viewer.timeText(player.position) + " / " + viewer.timeText(player.duration)
                color: "white"
                font.pixelSize: Theme.fontSmall
                font.features: { "tnum": 1 }
            }
        }

        Slider {
            id: seek
            anchors {
                left: left.right; leftMargin: 12
                right: right.left; rightMargin: 12
                verticalCenter: parent.verticalCenter
            }
            from: 0
            to: Math.max(1, player.duration)
            enabled: player.seekable
            Accessible.name: qsTr("Position")
            // Follows the video, except while dragged.
            Binding on value {
                value: player.position
                when: !seek.pressed
                restoreMode: Binding.RestoreNone
            }
            onMoved: player.position = value

            // What has arrived so far, a lighter fill along the groove, while it downloads.
            Rectangle {
                id: arrivedFill
                visible: viewer.arrived < 1
                x: seek.leftPadding
                y: seek.topPadding + seek.availableHeight / 2 - height / 2
                width: seek.availableWidth * Math.max(0, Math.min(1, viewer.arrived))
                height: 4
                radius: 2
                color: "white"
                opacity: 0.5
                Accessible.role: Accessible.ProgressBar
                Accessible.name: qsTr("Downloaded: %1%").arg(Math.round(viewer.arrived * 100))
            }
        }

        Row {
            id: right
            anchors { right: parent.right; rightMargin: 12; verticalCenter: parent.verticalCenter }
            spacing: 4

            ToolButton {
                text: audio.muted || audio.volume === 0 ? Theme.icon.volumeOff : Theme.icon.volume
                font.family: Theme.iconFont
                font.pixelSize: 16
                Accessible.name: audio.muted ? qsTr("Unmute") : qsTr("Mute")
                onClicked: audio.muted = !audio.muted
            }
            Slider {
                width: 90
                anchors.verticalCenter: parent.verticalCenter
                from: 0
                to: 1
                value: audio.volume
                Accessible.name: qsTr("Volume")
                onMoved: {
                    audio.volume = value
                    audio.muted = false
                }
            }
            ToolButton {
                text: viewer.fullScreen ? Theme.icon.leaveFullScreen : Theme.icon.fullScreen
                font.family: Theme.iconFont
                font.pixelSize: 16
                Accessible.name: viewer.fullScreen ? qsTr("Leave full screen") : qsTr("Full screen")
                onClicked: viewer.toggleFullScreen()
            }
        }
    }

    Text {
        anchors { top: parent.top; right: parent.right; margins: 16 }
        text: Theme.icon.close
        font.family: Theme.iconFont
        color: "white"
        font.pixelSize: 20
        Accessible.role: Accessible.Button
        Accessible.name: qsTr("Close video")
        Accessible.onPressAction: viewer.closeRequested()

        // a11y: the ✕ above
        MouseArea {
            anchors.fill: parent
            anchors.margins: -8
            onClicked: viewer.closeRequested()
        }
    }
}
