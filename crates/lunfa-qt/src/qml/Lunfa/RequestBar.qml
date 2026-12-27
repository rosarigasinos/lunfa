// Stands in for the composer in a message request or a blocked chat (#208), as Signal
// Desktop's message-request bar does: what happened, and the ways on. Also for a chat
// imported from Telegram that only Lunfa has (#87): read only, nobody to send to.
import QtQuick
import QtQuick.Controls.Fusion

Rectangle {
    id: bar

    // "request", "blocked", "imported", "not_member", "admins_only" or "unlinked"
    // (hub.rs, currentChatGate).
    property string gate: ""
    property string name: ""
    signal acceptRequested()
    signal blockRequested()
    signal unblockRequested()
    signal deleteRequested()
    // "unlinked": Link again (#50).
    signal relinkRequested()

    color: Theme.header
    implicitHeight: column.implicitHeight + 24
    Accessible.role: Accessible.Grouping
    Accessible.name: explain.text

    Rectangle {
        anchors { left: parent.left; right: parent.right; top: parent.top }
        height: 1
        color: Theme.divider
    }

    Column {
        id: column
        anchors { left: parent.left; right: parent.right; verticalCenter: parent.verticalCenter; margins: 16 }
        spacing: 10

        Text {
            id: explain
            width: parent.width
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.Wrap
            color: Theme.secondary
            font.pixelSize: Theme.fontBody
            text: bar.gate === "unlinked"
                ? qsTr("This computer was unlinked from your phone, so it can't send or get messages. Link it again to carry on; your chats stay here.")
                : bar.gate === "imported"
                ? qsTr("Imported from Telegram. This chat is only in Lunfa, on this computer: it can't send messages.")
                : bar.gate === "not_member"
                ? qsTr("You're no longer in this group, so you can't send messages to it.")
                : bar.gate === "admins_only"
                ? qsTr("Only admins can send messages to this group.")
                : bar.gate === "blocked"
                ? qsTr("You blocked %1. They can't message or call you.").arg(bar.name)
                : qsTr("%1 wants to message you. Accept to reply: they won't know you've seen this until then.").arg(bar.name)
        }

        Row {
            anchors.horizontalCenter: parent.horizontalCenter
            spacing: 8
            // Only a request or a blocked chat has choices; the other gates are a line.
            visible: bar.gate === "request" || bar.gate === "blocked" || bar.gate === "unlinked"

            Button {
                visible: bar.gate === "unlinked"
                text: qsTr("Link again")
                highlighted: true
                onClicked: bar.relinkRequested()
            }
            Button {
                visible: bar.gate !== "unlinked"
                text: qsTr("Delete")
                onClicked: bar.deleteRequested()
            }
            Button {
                visible: bar.gate === "request"
                text: qsTr("Block")
                onClicked: bar.blockRequested()
            }
            Button {
                visible: bar.gate === "blocked"
                text: qsTr("Unblock")
                highlighted: true
                onClicked: bar.unblockRequested()
            }
            Button {
                visible: bar.gate === "request"
                text: qsTr("Accept")
                highlighted: true
                onClicked: bar.acceptRequested()
            }
        }
    }
}
