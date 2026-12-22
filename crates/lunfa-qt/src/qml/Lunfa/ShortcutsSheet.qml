// The keyboard cheat sheet (#41): every action in the registry (shortcuts.rs) with the
// keys it has now, overrides included. Esc or a click outside closes it.
//
// An Item over the window rather than a Popup: popups draw in the window's overlay, which
// screenshots of `page` don't include.
import QtQuick
import QtQuick.Controls.Fusion

Item {
    id: sheet

    // From the hub, in the same order.
    property var ids: []
    property var labels: []
    property var keys: []

    readonly property bool opened: visible
    function open() { visible = true; forceActiveFocus() }
    function close() { visible = false }

    anchors.fill: parent
    visible: false
    z: 10
    Keys.onEscapePressed: sheet.close()

    // Dims the window; a click outside the card closes the sheet.
    Rectangle {
        anchors.fill: parent
        color: "#80000000"
        // a11y: backdrop (Esc closes)
        MouseArea {
            anchors.fill: parent
            acceptedButtons: Qt.AllButtons
            onClicked: sheet.close()
            onWheel: (wheel) => wheel.accepted = true
        }
    }

    Rectangle {
        anchors.centerIn: parent
        width: Math.min(520, sheet.width - 48)
        height: content.implicitHeight + 44
        radius: 12
        color: Theme.sidebar
        border.color: Theme.divider
        // Clicks on the card stay on it.
        MouseArea { anchors.fill: parent }

    Column {
        id: content
        anchors { left: parent.left; right: parent.right; top: parent.top; margins: 22 }
        spacing: 12

        Text {
            text: qsTr("Keyboard shortcuts")
            color: Theme.text
            font.pixelSize: 18
            font.weight: Font.DemiBold
        }

        Column {
            width: parent.width
            spacing: 2

            Repeater {
                model: sheet.ids.length

                delegate: Item {
                    id: row
                    required property int index
                    readonly property string keyText: sheet.keys.length > index ? sheet.keys[index] : ""

                    width: parent.width
                    height: Math.max(label.implicitHeight, keyRow.implicitHeight) + 10

                    Text {
                        id: label
                        anchors { left: parent.left; right: keyRow.left; rightMargin: 16; verticalCenter: parent.verticalCenter }
                        text: sheet.labels.length > row.index ? sheet.labels[row.index] : ""
                        color: Theme.text
                        wrapMode: Text.Wrap
                        font.pixelSize: Theme.fontBody
                    }

                    // Each key sequence as a key cap; "off" when the person turned it off.
                    Row {
                        id: keyRow
                        anchors { right: parent.right; verticalCenter: parent.verticalCenter }
                        spacing: 6

                        Repeater {
                            model: row.keyText.length > 0 ? row.keyText.split(", ") : [qsTr("off")]

                            delegate: Rectangle {
                                required property string modelData
                                width: cap.implicitWidth + 12
                                height: cap.implicitHeight + 6
                                radius: 5
                                color: Theme.field
                                border.color: Theme.divider

                                Text {
                                    id: cap
                                    anchors.centerIn: parent
                                    text: parent.modelData
                                    color: row.keyText.length > 0 ? Theme.text : Theme.secondary
                                    font.pixelSize: Theme.fontSmall
                                }
                            }
                        }
                    }
                }
            }
        }

        Text {
            width: parent.width
            wrapMode: Text.Wrap
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
            text: qsTr("Change them in Settings, from the ⋮ menu.")
        }
    }
}
}
