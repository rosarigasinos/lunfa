// The open chat's scheduled messages (#39), under the header's 🕓: when each goes, its
// text, and Send now, Edit and Delete. Missed or failed ones say why.
import QtQuick
import QtQuick.Controls.Fusion

Popup {
    id: panel

    // [{key, text, when, state, problem}] (hub.rs, chatScheduled)
    property var items: []

    signal sendNowRequested(string key)
    signal editRequested(string key)
    signal deleteRequested(string key)

    width: 360
    padding: 0
    background: Rectangle {
        color: Theme.header
        radius: 8
        border.color: Theme.divider
    }

    contentItem: ListView {
        id: list
        implicitHeight: Math.min(contentHeight, 420)
        clip: true
        model: panel.items
        Accessible.role: Accessible.List
        Accessible.name: qsTr("Scheduled messages")

        header: Text {
            width: list.width
            padding: 12
            text: qsTr("Scheduled messages")
            color: Theme.text
            font.pixelSize: Theme.fontBody
            font.weight: Font.DemiBold
        }

        delegate: Item {
            id: row
            required property var modelData
            width: list.width
            height: column.implicitHeight + 16
            Accessible.role: Accessible.ListItem
            Accessible.name: row.modelData.when + ": " + row.modelData.text
                + (row.modelData.files.length > 0 ? ". " + row.modelData.files : "")
                + (row.modelData.problem.length > 0 ? ". " + row.modelData.problem : "")

            Rectangle {
                anchors { left: parent.left; right: parent.right; top: parent.top }
                height: 1
                color: Theme.divider
            }

            Column {
                id: column
                x: 12
                y: 8
                width: parent.width - 24
                spacing: 3

                Text {
                    text: Theme.icon.clock + " " + row.modelData.when
                    font.family: Theme.iconFont
                    color: row.modelData.state === "waiting" ? Theme.accent : Theme.danger
                    font.pixelSize: Theme.fontSmall
                    font.weight: Font.DemiBold
                }
                Text {
                    visible: text.length > 0
                    width: parent.width
                    text: row.modelData.text
                    textFormat: Text.PlainText
                    wrapMode: Text.Wrap
                    maximumLineCount: 3
                    elide: Text.ElideRight
                    color: Theme.text
                    font.pixelSize: Theme.fontBody
                }
                // The files it sends (#39): kept by Lunfa, so moving the originals is fine.
                Text {
                    visible: row.modelData.files.length > 0
                    width: parent.width
                    text: row.modelData.files
                    textFormat: Text.PlainText
                    elide: Text.ElideMiddle
                    color: Theme.secondary
                    font.pixelSize: Theme.fontSmall
                    ToolTip.visible: filesHover.hovered && row.modelData.file_names.indexOf("\n") > 0
                    ToolTip.text: row.modelData.file_names
                    ToolTip.delay: 400
                    HoverHandler { id: filesHover }
                }
                Text {
                    visible: row.modelData.problem.length > 0
                    width: parent.width
                    text: row.modelData.problem
                    textFormat: Text.PlainText
                    wrapMode: Text.Wrap
                    color: Theme.danger
                    font.pixelSize: Theme.fontSmall
                }
                Row {
                    spacing: 16
                    topPadding: 2
                    Repeater {
                        model: [
                            { label: qsTr("Send now"), act: "send" },
                            { label: qsTr("Edit"), act: "edit" },
                            { label: qsTr("Delete"), act: "delete" },
                        ]
                        delegate: Text {
                            id: action
                            required property var modelData
                            text: modelData.label
                            color: modelData.act === "delete" ? Theme.danger : Theme.accent
                            font.pixelSize: Theme.fontSmall
                            Accessible.role: Accessible.Button
                            Accessible.name: modelData.label
                            Accessible.onPressAction: action.run()
                            function run() {
                                const key = row.modelData.key
                                if (action.modelData.act === "send")
                                    panel.sendNowRequested(key)
                                else if (action.modelData.act === "edit")
                                    panel.editRequested(key)
                                else
                                    panel.deleteRequested(key)
                            }
                            MouseArea {
                                anchors.fill: parent
                                anchors.margins: -6
                                cursorShape: Qt.PointingHandCursor
                                onClicked: action.run()
                            }
                        }
                    }
                }
            }
        }
    }
}
