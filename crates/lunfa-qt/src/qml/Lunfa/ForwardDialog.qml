// Forwarding a message (the message menu's Forward…): pick up to five of the shown
// account's chats, add a comment if you like, and send. Only chats you can write in are
// offered. The hub runs it (hub/forward.rs): `phase` is "" (closed), "picking",
// "sending" or "failed".
import QtQuick
import QtQuick.Controls.Fusion
import QtQuick.Layouts

Popup {
    id: dialog

    property string phase: ""
    // [{chat, title, initials, tint, group, picked}]
    property var targets: []
    property int picked: 0
    property string preview: ""
    property string problem: ""
    readonly property int pickedMax: 5
    signal filterEdited(string query)
    signal toggleRequested(string chat)
    signal sendRequested(string comment)
    signal closeRequested()

    property int current: 0
    onTargetsChanged: current = Math.min(current, Math.max(0, targets.length - 1))
    // The hub sent it (or the account changed): close.
    onPhaseChanged: if (phase === "" && opened) close()

    // Opens the dialog; the hub's openForward(key) said yes first.
    function begin() {
        filter.text = ""
        comment.text = ""
        dialog.current = 0
        dialog.open()
    }
    function toggle(index) {
        if (index >= 0 && index < dialog.targets.length && dialog.phase !== "sending")
            dialog.toggleRequested(dialog.targets[index].chat)
    }
    function send() {
        if (dialog.picked > 0 && dialog.phase !== "sending")
            dialog.sendRequested(comment.text)
    }

    anchors.centerIn: Overlay.overlay
    width: Math.min(440, (parent ? parent.width : 440) - 48)
    height: Math.min(600, (parent ? parent.height : 600) - 48)
    modal: true
    focus: true
    padding: 20
    closePolicy: Popup.CloseOnEscape
    onOpened: filter.forceActiveFocus()
    onClosed: if (dialog.phase !== "") dialog.closeRequested()

    background: Rectangle {
        radius: 12
        color: Theme.sidebar
        border.color: Theme.divider
    }

    contentItem: ColumnLayout {
        spacing: 12

        Text {
            text: qsTr("Forward message")
            color: Theme.text
            font.pixelSize: 18
            font.weight: Font.DemiBold
            Accessible.role: Accessible.Heading
            Accessible.name: text
        }

        // What goes: a quote-like line.
        Rectangle {
            Layout.fillWidth: true
            implicitHeight: previewText.implicitHeight + 12
            radius: 6
            color: Theme.hover
            visible: dialog.preview.length > 0
            Rectangle {
                width: 3
                height: parent.height
                radius: 1.5
                color: Theme.accent
            }
            Text {
                id: previewText
                anchors { left: parent.left; leftMargin: 12; right: parent.right; rightMargin: 8; verticalCenter: parent.verticalCenter }
                text: dialog.preview
                textFormat: Text.PlainText
                color: Theme.secondary
                font.pixelSize: Theme.fontBody
                elide: Text.ElideRight
                maximumLineCount: 2
                wrapMode: Text.Wrap
            }
        }

        TextField {
            id: filter
            Layout.fillWidth: true
            placeholderText: qsTr("Search chats")
            Accessible.name: qsTr("Search chats")
            onTextChanged: {
                dialog.current = 0
                dialog.filterEdited(text)
            }
            Keys.onDownPressed: dialog.current = Math.min(dialog.targets.length - 1, dialog.current + 1)
            Keys.onUpPressed: dialog.current = Math.max(0, dialog.current - 1)
            Keys.onReturnPressed: dialog.toggle(dialog.current)
            Keys.onEnterPressed: dialog.toggle(dialog.current)
        }

        Item {
            Layout.fillWidth: true
            Layout.fillHeight: true

            Text {
                anchors.centerIn: parent
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.Wrap
                visible: dialog.targets.length === 0
                text: filter.text.trim().length > 0 ? qsTr("No chat is called that.")
                    : qsTr("No chat to forward to.")
                color: Theme.secondary
                font.pixelSize: Theme.fontBody
            }

            ListView {
                id: list
                anchors.fill: parent
                clip: true
                model: dialog.targets
                currentIndex: dialog.current
                boundsBehavior: Flickable.StopAtBounds
                ScrollBar.vertical: ScrollBar {}
                Accessible.role: Accessible.List
                Accessible.name: qsTr("Chats")
                onCurrentIndexChanged: positionViewAtIndex(currentIndex, ListView.Contain)

                delegate: Rectangle {
                    id: row
                    required property var modelData
                    required property int index
                    readonly property bool full: !modelData.picked && dialog.picked >= dialog.pickedMax
                    width: list.width
                    height: Theme.rowHeight
                    radius: 6
                    color: index === dialog.current ? Theme.hover : "transparent"
                    opacity: full ? 0.5 : 1
                    Accessible.role: Accessible.CheckBox
                    Accessible.checkable: true
                    Accessible.checked: modelData.picked
                    Accessible.name: modelData.title
                    Accessible.onToggleAction: dialog.toggle(index)
                    Accessible.onPressAction: dialog.toggle(index)

                    Avatar {
                        id: avatar
                        anchors { left: parent.left; leftMargin: 8; verticalCenter: parent.verticalCenter }
                        initials: row.modelData.initials
                        tint: row.modelData.tint
                    }
                    Text {
                        anchors { left: avatar.right; leftMargin: 10; right: mark.left; rightMargin: 8; verticalCenter: parent.verticalCenter }
                        text: row.modelData.title
                        textFormat: Text.PlainText
                        color: Theme.text
                        font.pixelSize: Theme.fontBody + 1
                        elide: Text.ElideRight
                    }
                    // A tick in a circle when picked, an empty circle when not.
                    Rectangle {
                        id: mark
                        anchors { right: parent.right; rightMargin: 12; verticalCenter: parent.verticalCenter }
                        width: 22
                        height: 22
                        radius: 11
                        color: row.modelData.picked ? Theme.accent : "transparent"
                        border.color: row.modelData.picked ? Theme.accent : Theme.secondary
                        border.width: 1.5
                        Text {
                            anchors.centerIn: parent
                            visible: row.modelData.picked
                            text: Theme.icon.check
                            font.family: Theme.iconFont
                            font.pixelSize: 14
                            color: "white"
                        }
                    }
                    MouseArea {
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: row.full ? Qt.ArrowCursor : Qt.PointingHandCursor
                        onEntered: dialog.current = row.index
                        onClicked: dialog.toggle(row.index)
                    }
                }
            }
        }

        Text {
            Layout.fillWidth: true
            visible: dialog.phase === "failed"
            text: dialog.problem
            textFormat: Text.PlainText
            color: Theme.danger
            font.pixelSize: Theme.fontBody
            wrapMode: Text.Wrap
        }

        TextField {
            id: comment
            Layout.fillWidth: true
            placeholderText: qsTr("Add a message (optional)")
            Accessible.name: qsTr("Add a message")
            enabled: dialog.phase !== "sending"
            Keys.onReturnPressed: dialog.send()
            Keys.onEnterPressed: dialog.send()
        }

        RowLayout {
            Layout.fillWidth: true
            spacing: 8
            Text {
                Layout.fillWidth: true
                text: dialog.picked === 0 ? qsTr("Pick up to %1 chats").arg(dialog.pickedMax)
                    : qsTr("%1 of %2 picked").arg(dialog.picked).arg(dialog.pickedMax)
                color: Theme.secondary
                font.pixelSize: Theme.fontSmall
            }
            BusyIndicator {
                running: dialog.phase === "sending"
                visible: running
                implicitWidth: 24
                implicitHeight: 24
            }
            Button {
                text: qsTr("Cancel")
                onClicked: dialog.close()
            }
            Button {
                text: qsTr("Send")
                highlighted: true
                enabled: dialog.picked > 0 && dialog.phase !== "sending"
                onClicked: dialog.send()
            }
        }
    }
}
