// One attachment that is not a picture: a voice note, a file, a video (#33).
// Reads the row Rust made (attachments.rs, FileRow): {key, kind, name, detail, state}.
//
// Nothing here pretends to work: playing needs a command that doesn't exist yet, so the
// play button is disabled and says so. The ⤓ button asks for Save as… (`saveRequested`).
import QtQuick
import QtQuick.Controls

Item {
    id: row

    required property var info
    property bool mine: false

    // Save as… was clicked; the conversation pane asks where.
    signal saveRequested()

    readonly property bool voice: info.kind === "voice" || info.kind === "audio"

    implicitWidth: 240
    implicitHeight: 44

    Rectangle {
        id: icon
        anchors { left: parent.left; verticalCenter: parent.verticalCenter }
        width: 40
        height: 40
        radius: row.voice ? 20 : 8
        color: Theme.accentFill
        opacity: row.voice ? 0.45 : 1

        Text {
            anchors.centerIn: parent
            anchors.horizontalCenterOffset: row.voice ? 2 : 0
            text: row.voice ? "▶" : (row.info.kind === "video" ? "▶" : "")
            color: Theme.accentText
            font.pixelSize: 16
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
            enabled: row.voice
            hoverEnabled: true
        }

        ToolTip.visible: iconArea.containsMouse
        ToolTip.delay: 300
        ToolTip.text: qsTr("Playback comes later")
        Accessible.role: Accessible.Button
        Accessible.name: row.voice ? qsTr("Play (comes later)") : row.info.name
        Accessible.ignored: !row.voice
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

        Text {
            width: parent.width
            text: row.info.state === "failed" ? row.info.detail + " · " + qsTr("Couldn't load")
                                              : row.info.detail
            color: row.info.state === "failed" ? Theme.danger : Theme.secondary
            textFormat: Text.PlainText
            elide: Text.ElideRight
            font.pixelSize: Theme.fontSmall
        }
    }

    ToolButton {
        id: saveButton
        anchors { right: parent.right; verticalCenter: parent.verticalCenter }
        width: 32
        height: 32
        text: "⤓"
        font.pixelSize: 16
        Accessible.name: qsTr("Save as…")
        ToolTip.visible: hovered
        ToolTip.delay: 300
        ToolTip.text: qsTr("Save as…")
        onClicked: row.saveRequested()
    }
}
