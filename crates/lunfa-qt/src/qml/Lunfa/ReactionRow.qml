// A message's reactions (#32): one pill per emoji with its count; ours is highlighted.
// Hover shows who reacted. A click reacts with that emoji too, or takes ours off (#36).
import QtQuick
import QtQuick.Controls.Fusion

Flow {
    id: row

    // From MessageRow.extras' `reactions`: [{emoji, count, mine, names}].
    property var reactions: []
    signal picked(string emoji)

    spacing: 4

    Repeater {
        model: row.reactions

        delegate: Rectangle {
            id: pill
            required property var modelData

            width: label.implicitWidth + 12
            height: label.implicitHeight + 4
            radius: height / 2
            color: pill.modelData.mine ? Qt.alpha(Theme.accent, 0.22) : Theme.field
            border.color: pill.modelData.mine ? Theme.accent : "transparent"

            Text {
                id: label
                anchors.centerIn: parent
                text: pill.modelData.count > 1
                    ? pill.modelData.emoji + " " + pill.modelData.count
                    : pill.modelData.emoji
                textFormat: Text.PlainText
                color: Theme.text
                font.pixelSize: Theme.fontBody
            }

            Accessible.role: Accessible.Button
            Accessible.name: (pill.modelData.mine ? qsTr("Remove reaction %1") : qsTr("React with %1"))
                .arg(pill.modelData.emoji) + ", " + pill.modelData.names
            Accessible.onPressAction: row.picked(pill.modelData.emoji)

            HoverHandler { id: hover; cursorShape: Qt.PointingHandCursor }
            TapHandler { onTapped: row.picked(pill.modelData.emoji) }
            ToolTip.visible: hover.hovered
            ToolTip.delay: 400
            ToolTip.text: pill.modelData.names
        }
    }
}
