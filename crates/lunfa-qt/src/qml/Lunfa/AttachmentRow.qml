// One attachment that is not a picture: a voice note, a file, a video (#33).
// Reads the row Rust made (attachments.rs, FileRow): {key, kind, name, detail, state, note}.
//
// A voice note or audio file plays here: the round button plays and pauses, the bar and
// the time show how far it is. The hub plays it (hub/voice.rs); this only draws its
// state, read from the conversation pane (`media`). The ⤓ button asks for Save as…
// (`saveRequested`).
import QtQuick
import QtQuick.Controls

Item {
    id: row

    required property var info
    property bool mine: false
    // The message's key, and the conversation pane that knows what is playing.
    property string messageKey: ""
    property var media: null
    // Our file uploading (#35): 0..1 fills the bar under the row, -1 is not known yet
    // (an empty track), and below that there is no bar.
    property real upload: -2

    // Save as… was clicked; the conversation pane asks where.
    signal saveRequested()

    // ▶: a voice note plays here, a video opens in the viewer (#237).
    function play() {
        if (row.video)
            row.media.openVideo(row.messageKey, row.info.key)
        else
            row.media.toggleVoice(row.messageKey, row.info.key)
    }

    readonly property bool voice: info.kind === "voice" || info.kind === "audio"
    // This row's sound is the one loading, playing or paused.
    readonly property bool current: voice && media !== null
                                    && media.voiceKey === messageKey + "\n" + info.key
    readonly property string playState: current ? media.voiceState : ""
    // How long it lasts, once it has been played (the state is read so this updates).
    readonly property string duration: voice && media !== null
                                       ? (media.voiceState, media.voiceDuration(messageKey, info.key))
                                       : ""
    readonly property bool video: info.kind === "video"
    readonly property bool canPlay: (voice || video) && media !== null && info.state !== "failed"
        && info.state !== "not_imported"

    implicitWidth: 240
    implicitHeight: 44

    Rectangle {
        id: icon
        anchors { left: parent.left; verticalCenter: parent.verticalCenter }
        width: 40
        height: 40
        radius: row.voice ? 20 : 8
        color: Theme.accentFill
        opacity: row.voice && !row.canPlay ? 0.45 : (iconArea.pressed ? 0.8 : 1)

        Text {
            visible: row.playState !== "playing"
            anchors.centerIn: parent
            anchors.horizontalCenterOffset: row.playState === "loading" ? 0 : (row.voice ? 2 : 0)
            text: row.playState === "loading" ? "…" : (row.voice || row.info.kind === "video" ? Theme.icon.play : "")
            font.family: Theme.iconFont
            color: Theme.accentText
            font.pixelSize: 16
        }

        // Pause: two bars, drawn so no font has to have the glyph.
        Row {
            visible: row.playState === "playing"
            anchors.centerIn: parent
            spacing: 4
            Repeater {
                model: 2
                Rectangle { width: 4; height: 14; radius: 1; color: Theme.accentText }
            }
        }

        // A sheet with a folded corner, for files.
        Rectangle {
            visible: !row.voice && row.info.kind !== "video"
            anchors.centerIn: parent
            width: 14
            height: 18
            radius: 2
            color: "transparent"
            border.color: Theme.accentText
            border.width: 2
        }

        MouseArea {
            id: iconArea
            anchors.fill: parent
            enabled: row.canPlay
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: row.play()
        }

        Accessible.role: Accessible.Button
        Accessible.name: row.video ? qsTr("Play video")
            : row.playState === "playing" ? qsTr("Pause") : qsTr("Play")
        Accessible.ignored: !row.voice && !row.video
        Accessible.onPressAction: if (row.canPlay) row.play()
    }

    Column {
        anchors {
            left: icon.right; leftMargin: 10
            right: saveButton.left; rightMargin: 4
            verticalCenter: parent.verticalCenter
        }
        spacing: 2

        Text {
            width: parent.width
            text: row.info.name
            color: Theme.text
            textFormat: Text.PlainText
            // Keep the extension in sight.
            elide: Text.ElideMiddle
            font.pixelSize: Theme.fontBody
            font.weight: Font.DemiBold
        }

        // How far it has played.
        Rectangle {
            visible: row.current && row.playState !== "loading"
            width: parent.width
            height: 3
            radius: 1.5
            color: Theme.secondary
            opacity: 0.35
            Rectangle {
                width: parent.width * (row.current ? row.media.voiceProgress : 0)
                height: parent.height
                radius: parent.radius
                color: Theme.accent
            }
        }

        Text {
            width: parent.width
            text: {
                if (row.info.state === "failed")
                    return row.info.detail + " · " + qsTr("Couldn't load")
                if (row.info.state === "not_imported")
                    return [row.info.detail, row.info.note].filter(t => t.length > 0).join(" · ")
                if (row.current && row.playState !== "loading")
                    return row.duration !== "" ? row.media.voiceTime + " / " + row.duration
                                               : row.media.voiceTime
                return row.duration !== "" ? row.duration + " · " + row.info.detail
                                           : row.info.detail
            }
            color: row.info.state === "failed" ? Theme.danger : Theme.secondary
            textFormat: Text.PlainText
            elide: Text.ElideRight
            font.pixelSize: Theme.fontSmall
        }
    }

    ToolButton {
        id: saveButton
        // A file the import left out has nothing to save.
        visible: row.info.state !== "not_imported"
        anchors { right: parent.right; verticalCenter: parent.verticalCenter }
        width: 32
        height: 32
        text: Theme.icon.download
        font.family: Theme.iconFont
        font.pixelSize: 16
        Accessible.name: qsTr("Save as…")
        ToolTip.visible: hovered
        ToolTip.delay: 300
        ToolTip.text: qsTr("Save as…")
        onClicked: row.saveRequested()
    }

    Rectangle {
        id: uploadTrack
        visible: row.upload > -2
        anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
        height: 3
        radius: 1.5
        color: Theme.divider
        clip: true
        Accessible.role: Accessible.ProgressBar
        Accessible.name: row.upload >= 0 ? qsTr("Sending, %1%").arg(Math.round(row.upload * 100))
                                         : qsTr("Sending")

        Rectangle {
            id: uploadFill
            property real shown: Math.max(0, row.upload)
            Behavior on shown { NumberAnimation { duration: 240; easing.type: Easing.OutCubic } }
            height: parent.height
            radius: parent.radius
            color: Theme.accent
            width: parent.width * shown
        }
    }
}
