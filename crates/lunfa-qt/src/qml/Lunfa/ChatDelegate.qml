// One chat-list row. Reads only its roles (chats.rs, ChatRow).
import QtQuick

Rectangle {
    id: row

    required property string key
    required property string title
    required property string preview
    required property string time
    // Empty, a count, or "999+" (chats.rs).
    required property string badge
    required property int unread
    required property string initials
    required property int tint
    required property string kind
    property bool selected: false

    signal activated()

    readonly property color primary: selected ? Theme.accentText : Theme.text
    readonly property color muted: selected ? Qt.rgba(1, 1, 1, 0.75) : Theme.secondary

    // What a screen reader says: name, unread count, last message.
    Accessible.role: Accessible.ListItem
    Accessible.name: (row.unread > 0 ? qsTr("%1, %n unread", "", row.unread).arg(row.title) : row.title)
        + (row.preview.length > 0 ? ". " + row.preview : "")
    Accessible.selected: row.selected
    Accessible.onPressAction: row.activated()

    height: Theme.rowHeight
    color: selected ? Theme.selected : (mouse.containsMouse ? Theme.hover : "transparent")

    MouseArea {
        id: mouse
        anchors.fill: parent
        hoverEnabled: true
        onClicked: row.activated()
    }

    Avatar {
        id: avatar
        anchors { left: parent.left; leftMargin: 10; verticalCenter: parent.verticalCenter }
        initials: row.initials
        tint: row.tint
        noteToSelf: row.kind === "note_to_self"
    }

    // Comfortable: title over preview. Compact: the same, smaller, preview only if room.
    Item {
        anchors {
            left: avatar.right; leftMargin: 10
            right: parent.right; rightMargin: 12
            verticalCenter: parent.verticalCenter
        }
        height: titleText.height + 3 + previewText.height

        Text {
            id: timeText
            anchors { right: parent.right; baseline: titleText.baseline }
            text: row.time
            color: row.muted
            font.pixelSize: Theme.fontSmall
        }

        Text {
            id: titleText
            anchors { left: parent.left; right: timeText.left; rightMargin: 8; top: parent.top }
            text: row.title
            color: row.primary
            elide: Text.ElideRight
            textFormat: Text.PlainText
            font.pixelSize: Theme.fontTitle
            font.weight: Font.DemiBold
        }

        Text {
            id: previewText
            anchors { left: parent.left; right: unreadPill.visible ? unreadPill.left : parent.right; rightMargin: unreadPill.visible ? 8 : 0; top: titleText.bottom; topMargin: 3 }
            text: row.preview
            color: row.muted
            elide: Text.ElideRight
            maximumLineCount: 1
            textFormat: Text.PlainText
            font.pixelSize: Theme.fontBody
        }

        Rectangle {
            id: unreadPill
            anchors { right: parent.right; verticalCenter: previewText.verticalCenter }
            visible: row.badge.length > 0
            height: 20
            width: Math.max(height, countText.implicitWidth + 12)
            radius: height / 2
            color: row.selected ? Theme.accentText : Theme.accentFill

            Text {
                id: countText
                anchors.centerIn: parent
                text: row.badge
                color: row.selected ? Theme.accentFill : Theme.accentText
                font.pixelSize: Theme.fontSmall
                font.weight: Font.DemiBold
            }
        }
    }
}
