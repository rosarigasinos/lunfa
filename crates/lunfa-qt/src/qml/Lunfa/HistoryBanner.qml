// The history import banner (#31): under the chat list's header while a newly linked
// account's message history comes over from the phone. The account works meanwhile, so
// it covers nothing. Text and progress come from the hub (history.rs); an ended import
// can be closed with ✕, one under way can't.
import QtQuick
import QtQuick.Controls.Fusion

Rectangle {
    id: banner

    // "" hidden, "working", "done" or "failed".
    property string kind: ""
    property string text: ""
    // 0 to 1 when the share done is known; -1 for a bar that only moves.
    property real progress: -1

    signal dismissed()

    readonly property bool shown: kind.length > 0
    readonly property bool working: kind === "working"

    height: shown ? content.implicitHeight + 20 : 0
    visible: shown
    clip: true
    color: kind === "failed" ? Theme.dangerSoft : Theme.field
    Behavior on height { NumberAnimation { duration: 150; easing.type: Easing.OutCubic } }

    Column {
        id: content
        anchors { left: parent.left; right: parent.right; top: parent.top; leftMargin: 14; rightMargin: banner.working ? 14 : 36; topMargin: 10 }
        spacing: 8

        Text {
            width: parent.width
            text: banner.text
            wrapMode: Text.Wrap
            color: Theme.text
            font.pixelSize: Theme.fontSmall
        }

        ProgressBar {
            width: parent.width
            visible: banner.working
            indeterminate: banner.progress < 0
            value: Math.max(0, banner.progress)
            Accessible.name: banner.text
        }
    }

    ToolButton {
        anchors { right: parent.right; top: parent.top; rightMargin: 2; topMargin: 2 }
        visible: !banner.working
        text: Theme.icon.close
        font.family: Theme.iconFont
        font.pixelSize: 12
        Accessible.name: qsTr("Close")
        onClicked: banner.dismissed()
    }

    Rectangle {
        anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
        height: 1
        color: Theme.divider
    }
}
