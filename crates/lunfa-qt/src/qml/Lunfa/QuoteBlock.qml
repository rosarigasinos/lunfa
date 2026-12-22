// The message a reply quotes, drawn at the top of its bubble (#32). Plain text only.
import QtQuick

Rectangle {
    id: block

    // From MessageRow.extras' `quote`: {sender, text, attachment, mine, tint, key}.
    property var quote: ({})
    // A reply to a story: the quote names the story.
    property bool story: false
    // Clicked: show the quoted message. Only when it is on this device.
    signal activated(string key)
    readonly property bool canJump: !block.story && (block.quote.key || "").length > 0

    readonly property color barColor: block.quote.mine ? Theme.accent : Theme.tint(block.quote.tint || 0)

    implicitWidth: Math.max(who.implicitWidth, what.implicitWidth) + 14
    implicitHeight: column.implicitHeight + 8
    radius: 4
    color: Qt.alpha(block.barColor, Theme.dark ? 0.18 : 0.10)

    Rectangle {
        anchors { left: parent.left; top: parent.top; bottom: parent.bottom }
        width: 3
        radius: 1.5
        color: block.barColor
    }

    Column {
        id: column
        anchors { left: parent.left; leftMargin: 9; right: parent.right; rightMargin: 5; verticalCenter: parent.verticalCenter }
        spacing: 1

        Text {
            id: who
            width: Math.min(implicitWidth, column.width)
            text: block.story ? qsTr("%1 · Story").arg(block.quote.sender || "") : (block.quote.sender || "")
            textFormat: Text.PlainText
            elide: Text.ElideRight
            color: block.barColor
            font.pixelSize: Theme.fontSmall
            font.weight: Font.DemiBold
        }
        Text {
            id: what
            width: Math.min(implicitWidth, column.width)
            text: (block.quote.text && block.quote.text.length > 0)
                ? block.quote.text
                : (block.quote.attachment ? qsTr("Attachment") : qsTr("Message"))
            textFormat: Text.PlainText
            elide: Text.ElideRight
            maximumLineCount: 2
            wrapMode: Text.Wrap
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
        }
    }

    Accessible.role: block.canJump ? Accessible.Button : Accessible.StaticText
    Accessible.name: qsTr("Reply to %1: %2").arg(who.text).arg(what.text)
    Accessible.onPressAction: if (block.canJump) block.activated(block.quote.key)

    MouseArea {
        anchors.fill: parent
        enabled: block.canJump
        cursorShape: Qt.PointingHandCursor
        onClicked: block.activated(block.quote.key)
    }
}
