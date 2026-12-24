// The message field. Enter sends, Shift+Enter starts a new line. Up in an empty field
// edits our last message (Telegram's way): a bar above the field says so, Enter saves and
// Esc (Main.qml) or ✕ stops.
//
// `send(text)` returns whether the hub took the text; only then does the field clear.
import QtQuick
import QtQuick.Controls.Fusion

Rectangle {
    id: composer

    // function(text) -> bool, set by the parent (it calls the hub).
    property var send: function (text) { return false }

    // The text or cursor changed: the hub keeps it as the chat's draft (#41). Not while
    // editing: an edit is not a draft.
    signal draftEdited(string text, int cursor)

    // The edited message's text as it was; "" when not editing.
    property string editingText: ""
    // function() -> the text of our last message to edit, or "" (none Signal lets us edit).
    property var editLast: function () { return "" }
    signal editCancelled()
    readonly property bool editing: editingText.length > 0
    // Leaves editing: the field empties (it held the edit, not a draft).
    function stopEditing() { field.clear() }
    // Starts editing our last message, if the field is empty and there is one. Returns
    // whether it did.
    function startEditLast() {
        if (field.length > 0 || composer.editing)
            return false
        const text = composer.editLast()
        if (text.length === 0)
            return false
        field.text = text
        field.cursorPosition = field.length
        field.forceActiveFocus()
        return true
    }

    function clear() { field.clear() }

    // The files picked for the next send ([{name, size}], hub.rs pickedFiles); the field's
    // text is their caption. 📎 asks Main.qml for a file dialog.
    property var pickedFiles: []
    readonly property bool hasFiles: pickedFiles.length > 0
    signal attachRequested()
    signal fileRemoved(int index)
    // Shows a chat's saved draft.
    function restore(text, cursor) {
        field.text = text
        field.cursorPosition = Math.max(0, Math.min(cursor, field.length))
    }
    function focusField() { field.forceActiveFocus() }

    function submit() {
        if (field.text.trim().length === 0 && (!composer.hasFiles || composer.editing))
            return
        if (composer.send(field.text))
            field.clear()
    }

    implicitHeight: Math.min(scroll.contentHeight, 140) + 20 + editBar.height + filesBar.height
    color: Theme.header

    // "Edit message" and the text as it was, above the field while editing.
    Item {
        id: editBar
        anchors { left: parent.left; right: parent.right; top: parent.top }
        height: composer.editing ? 44 : 0
        visible: composer.editing
        clip: true

        Text {
            id: editIcon
            anchors { left: parent.left; leftMargin: 16; verticalCenter: parent.verticalCenter }
            text: "✎"
            color: Theme.accent
            font.pixelSize: 18
        }

        Rectangle {
            id: editMark
            anchors { left: editIcon.right; leftMargin: 12; top: parent.top; topMargin: 6; bottom: parent.bottom; bottomMargin: 4 }
            width: 2
            color: Theme.accent
        }

        Column {
            anchors {
                left: editMark.right; leftMargin: 8
                right: editClose.left; rightMargin: 8
                verticalCenter: editMark.verticalCenter
            }
            Text {
                text: qsTr("Edit message")
                color: Theme.accent
                font.pixelSize: Theme.fontSmall
                font.weight: Font.DemiBold
            }
            Text {
                width: parent.width
                text: composer.editingText
                textFormat: Text.PlainText
                elide: Text.ElideRight
                maximumLineCount: 1
                color: Theme.secondary
                font.pixelSize: Theme.fontSmall
            }
        }

        Text {
            id: editClose
            anchors { right: parent.right; rightMargin: 18; verticalCenter: parent.verticalCenter }
            text: "✕"
            color: Theme.secondary
            font.pixelSize: Theme.fontBody
            Accessible.role: Accessible.Button
            Accessible.name: qsTr("Stop editing")
            Accessible.onPressAction: {
                composer.stopEditing()
                composer.editCancelled()
                field.forceActiveFocus()
            }

            MouseArea {
                anchors.fill: parent
                anchors.margins: -8
                cursorShape: Qt.PointingHandCursor
                onClicked: {
                    composer.stopEditing()
                    composer.editCancelled()
                    field.forceActiveFocus()
                }
            }
        }
    }

    Rectangle {
        anchors { left: parent.left; right: parent.right; top: parent.top }
        height: 1
        color: Theme.divider
    }

    // The picked files, one chip each with its size and a ✕.
    Item {
        id: filesBar
        anchors { left: parent.left; right: parent.right; top: editBar.bottom }
        height: composer.hasFiles && !composer.editing ? filesFlow.implicitHeight + 12 : 0
        visible: height > 0
        clip: true

        Flow {
            id: filesFlow
            anchors { left: parent.left; leftMargin: 12; right: parent.right; rightMargin: 12; top: parent.top; topMargin: 10 }
            spacing: 6

            Repeater {
                model: composer.pickedFiles

                delegate: Rectangle {
                    id: chip
                    required property var modelData
                    required property int index
                    width: Math.min(chipRow.implicitWidth + 16, filesFlow.width)
                    height: 28
                    radius: 14
                    color: Theme.field
                    Accessible.role: Accessible.StaticText
                    Accessible.name: chip.modelData.name + ", " + chip.modelData.size

                    Row {
                        id: chipRow
                        anchors { left: parent.left; leftMargin: 10; verticalCenter: parent.verticalCenter }
                        spacing: 6
                        Text {
                            width: Math.min(implicitWidth, filesFlow.width - 120)
                            text: chip.modelData.name
                            textFormat: Text.PlainText
                            elide: Text.ElideMiddle
                            color: Theme.text
                            font.pixelSize: Theme.fontSmall
                        }
                        Text {
                            text: chip.modelData.size
                            color: Theme.secondary
                            font.pixelSize: Theme.fontSmall
                        }
                        Text {
                            text: "✕"
                            color: Theme.secondary
                            font.pixelSize: Theme.fontSmall
                            Accessible.role: Accessible.Button
                            Accessible.name: qsTr("Remove %1").arg(chip.modelData.name)
                            Accessible.onPressAction: composer.fileRemoved(chip.index)
                            MouseArea {
                                anchors.fill: parent
                                anchors.margins: -6
                                cursorShape: Qt.PointingHandCursor
                                onClicked: composer.fileRemoved(chip.index)
                            }
                        }
                    }
                }
            }
        }
    }

    // 📎: pick files to send. Not while editing (an edit changes only text).
    Text {
        id: attachButton
        anchors { left: parent.left; leftMargin: 14; bottom: parent.bottom; bottomMargin: 17 }
        visible: !composer.editing
        width: visible ? 24 : 0
        horizontalAlignment: Text.AlignHCenter
        text: "📎"
        color: Theme.secondary
        font.pixelSize: 20
        Accessible.role: Accessible.Button
        Accessible.name: qsTr("Attach files")
        Accessible.onPressAction: composer.attachRequested()
        MouseArea {
            anchors.fill: parent
            anchors.margins: -6
            cursorShape: Qt.PointingHandCursor
            onClicked: composer.attachRequested()
        }
    }

    ScrollView {
        id: scroll
        anchors {
            left: attachButton.right; leftMargin: attachButton.visible ? 10 : 12
            right: sendButton.left; rightMargin: 8
            top: filesBar.bottom; topMargin: 10
            bottom: parent.bottom; bottomMargin: 10
        }

        TextArea {
            id: field
            placeholderText: composer.hasFiles && !composer.editing ? qsTr("Add a caption") : qsTr("Message")
            Accessible.name: composer.editing ? qsTr("Edit message") : qsTr("Message")
            placeholderTextColor: Theme.secondary
            color: Theme.text
            wrapMode: TextArea.Wrap
            textFormat: TextArea.PlainText
            font.pixelSize: Theme.fontBody + 1
            selectByMouse: true
            onTextChanged: if (!composer.editing) composer.draftEdited(text, cursorPosition)
            onCursorPositionChanged: if (!composer.editing) composer.draftEdited(text, cursorPosition)

            // Up in an empty field: edit our last message.
            Keys.onUpPressed: (event) => { event.accepted = composer.startEditLast() }

            Keys.onReturnPressed: (event) => {
                if (event.modifiers & Qt.ShiftModifier) {
                    event.accepted = false
                } else {
                    composer.submit()
                    event.accepted = true
                }
            }
            Keys.onEnterPressed: (event) => {
                if (event.modifiers & Qt.ShiftModifier) {
                    event.accepted = false
                } else {
                    composer.submit()
                    event.accepted = true
                }
            }
        }
    }

    // Round send button; shows only when there is something to send.
    Rectangle {
        id: sendButton
        anchors { right: parent.right; rightMargin: 12; bottom: parent.bottom; bottomMargin: 12 }
        width: 36
        height: 36
        radius: 18
        color: Theme.accentFill
        opacity: field.text.trim().length > 0 || (composer.hasFiles && !composer.editing) ? 1 : 0
        visible: opacity > 0
        Behavior on opacity { NumberAnimation { duration: 120 } }
        // Not a Tab stop: Enter in the field sends.
        Accessible.role: Accessible.Button
        Accessible.name: composer.editing ? qsTr("Save edit") : qsTr("Send")
        Accessible.onPressAction: composer.submit()

        // An arrow, drawn so it needs no icon font.
        Text {
            anchors.centerIn: parent
            anchors.horizontalCenterOffset: 1
            text: composer.editing ? "✓" : "➤"
            color: Theme.accentText
            font.pixelSize: 16
        }

        MouseArea {
            anchors.fill: parent
            cursorShape: Qt.PointingHandCursor
            onClicked: composer.submit()
        }
    }
}
