// Starting a chat (the pencil in the chat list, ⋮ › New chat…, Ctrl+N): the shown account's
// contacts by name, filtered as you type; Enter or a click opens the chat, making it
// if they have none yet. Only names show, never phone numbers. The hub runs it
// (hub/new_chat.rs): `phase` is "" (closed), "loading", "ready", "opening" or "failed".
import QtQuick
import QtQuick.Controls.Fusion
import QtQuick.Layouts

Popup {
    id: dialog

    property string phase: ""
    // [{recipient, name, initials, tint, hasChat}]
    property var contacts: []
    property string problem: ""
    signal openRequested()
    signal filterEdited(string query)
    signal startRequested(string recipient)
    signal closeRequested()

    property int current: 0
    onContactsChanged: current = Math.min(current, Math.max(0, contacts.length - 1))
    // The hub opened the chat (or the account changed): close.
    onPhaseChanged: if (phase === "" && opened) close()

    function begin() {
        filter.text = ""
        dialog.current = 0
        dialog.openRequested()
        dialog.open()
    }
    function pick(index) {
        if (index >= 0 && index < dialog.contacts.length && dialog.phase === "ready")
            dialog.startRequested(dialog.contacts[index].recipient)
    }

    anchors.centerIn: Overlay.overlay
    width: Math.min(420, (parent ? parent.width : 420) - 48)
    height: Math.min(520, (parent ? parent.height : 520) - 48)
    modal: true
    focus: true
    padding: 20
    closePolicy: Popup.CloseOnEscape | Popup.CloseOnPressOutside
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
            text: qsTr("New chat")
            color: Theme.text
            font.pixelSize: 18
            font.weight: Font.DemiBold
            Accessible.role: Accessible.Heading
            Accessible.name: text
        }

        TextField {
            id: filter
            Layout.fillWidth: true
            placeholderText: qsTr("Search contacts")
            Accessible.name: qsTr("Search contacts")
            onTextChanged: {
                dialog.current = 0
                dialog.filterEdited(text)
            }
            Keys.onDownPressed: dialog.current = Math.min(dialog.contacts.length - 1, dialog.current + 1)
            Keys.onUpPressed: dialog.current = Math.max(0, dialog.current - 1)
            Keys.onReturnPressed: dialog.pick(dialog.current)
            Keys.onEnterPressed: dialog.pick(dialog.current)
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

        Item {
            Layout.fillWidth: true
            Layout.fillHeight: true

            BusyIndicator {
                anchors.centerIn: parent
                running: dialog.phase === "loading" || dialog.phase === "opening"
                visible: running
            }

            Text {
                anchors.centerIn: parent
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.Wrap
                visible: dialog.phase === "ready" && dialog.contacts.length === 0
                text: filter.text.trim().length > 0 ? qsTr("No contact is called that.")
                    : qsTr("No contacts yet. People you've talked to, or saved on your phone, show here.")
                color: Theme.secondary
                font.pixelSize: Theme.fontBody
            }

            ListView {
                id: list
                anchors.fill: parent
                visible: dialog.phase === "ready" || dialog.phase === "failed"
                clip: true
                model: dialog.contacts
                currentIndex: dialog.current
                boundsBehavior: Flickable.StopAtBounds
                ScrollBar.vertical: ScrollBar {}
                Accessible.role: Accessible.List
                Accessible.name: qsTr("Contacts")
                onCurrentIndexChanged: positionViewAtIndex(currentIndex, ListView.Contain)

                delegate: Rectangle {
                    id: row
                    required property var modelData
                    required property int index
                    width: list.width
                    height: Theme.rowHeight
                    radius: 6
                    color: index === dialog.current ? Theme.hover : "transparent"
                    Accessible.role: Accessible.ListItem
                    Accessible.name: modelData.hasChat ? modelData.name : qsTr("%1, no chat yet").arg(modelData.name)
                    Accessible.onPressAction: dialog.pick(index)

                    Avatar {
                        id: avatar
                        anchors { left: parent.left; leftMargin: 8; verticalCenter: parent.verticalCenter }
                        initials: row.modelData.initials
                        tint: row.modelData.tint
                    }
                    Column {
                        anchors { left: avatar.right; leftMargin: 10; right: parent.right; rightMargin: 8; verticalCenter: parent.verticalCenter }
                        Text {
                            width: parent.width
                            text: row.modelData.name
                            textFormat: Text.PlainText
                            color: Theme.text
                            font.pixelSize: Theme.fontBody + 1
                            elide: Text.ElideRight
                        }
                        Text {
                            visible: !row.modelData.hasChat
                            text: qsTr("No chat yet")
                            color: Theme.secondary
                            font.pixelSize: Theme.fontSmall
                        }
                    }
                    MouseArea {
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onEntered: dialog.current = row.index
                        onClicked: dialog.pick(row.index)
                    }
                }
            }
        }
    }
}
