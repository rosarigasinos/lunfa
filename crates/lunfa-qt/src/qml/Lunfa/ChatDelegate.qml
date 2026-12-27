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
    // Muted on one of the account's devices (chats.rs, ChatRow::muted).
    required property bool muted
    // A message request, or a chat we blocked (chats.rs, ChatRow; #208): the preview line
    // says so instead.
    required property bool request
    required property bool blocked
    // Imported from Telegram, only in Lunfa (chats.rs, ChatRow::imported).
    required property bool imported
    readonly property string gateText: row.blocked ? qsTr("Blocked")
        : row.request ? qsTr("Message request") : ""
    // "typing…" or "Ana is typing…" in place of the preview; "" for nobody (#37).
    required property string typing
    property bool selected: false

    signal activated()

    readonly property color primary: selected ? Theme.accentText : Theme.text
    readonly property color faint: selected ? Qt.rgba(1, 1, 1, 0.75) : Theme.secondary

    // What a screen reader says: name, unread count, last message.
    Accessible.role: Accessible.ListItem
    Accessible.name: (row.unread > 0 ? qsTr("%1, %n unread", "", row.unread).arg(row.title) : row.title)
        + (row.muted ? qsTr(", muted") : "")
        + (row.gateText.length > 0 ? ". " + row.gateText : "")
        + (row.typing.length > 0 ? ". " + row.typing
           : row.preview.length > 0 ? ". " + row.preview : "")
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
            color: row.faint
            font.pixelSize: Theme.fontSmall
        }

        // Telegram's mark for a muted chat, beside the time; and "Telegram" for a chat
        // imported from there that only Lunfa has (#87).
        // Right to left: the bell sits last, after "Telegram".
        IconText {
            id: muteMark
            anchors { right: timeText.left; rightMargin: 6; verticalCenter: titleText.verticalCenter }
            visible: row.muted || row.imported
            layoutDirection: Qt.RightToLeft
            icon: row.muted ? Theme.icon.bellOff : ""
            text: row.imported ? qsTr("Telegram") : ""
            color: row.faint
            Accessible.role: Accessible.StaticText
            Accessible.name: row.imported ? qsTr("Imported from Telegram") : qsTr("Muted")
        }

        Text {
            id: titleText
            anchors { left: parent.left; right: muteMark.visible ? muteMark.left : timeText.left; rightMargin: muteMark.visible ? 4 : 8; top: parent.top }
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
            text: row.typing.length > 0 ? row.typing : row.gateText.length > 0 ? row.gateText : row.preview
            color: (row.typing.length > 0 || (row.request && !row.blocked)) && !row.selected ? Theme.accent : row.faint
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
            // Grey for a muted chat, as in Telegram and Signal.
            color: row.selected ? Theme.accentText : (row.muted ? Theme.badgeMuted : Theme.accentFill)

            Text {
                id: countText
                anchors.centerIn: parent
                text: row.badge
                color: row.selected ? (row.muted ? Theme.badgeMuted : Theme.accentFill) : Theme.accentText
                font.pixelSize: Theme.fontSmall
                font.weight: Font.DemiBold
            }
        }
    }
}
