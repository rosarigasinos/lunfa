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

    // Right click on the send button: schedule the text instead (#39). The parent opens
    // the dialog and clears the field when the hub took it.
    signal scheduleRequested(string text)
    // Shows a chat's saved draft.
    function restore(text, cursor) {
        field.text = text
        field.cursorPosition = Math.max(0, Math.min(cursor, field.length))
    }
    function focusField() { field.forceActiveFocus() }
    readonly property alias text: field.text

    function submit() {
        if (field.text.trim().length === 0)
            return
        if (composer.send(field.text))
            field.clear()
    }

    implicitHeight: Math.min(scroll.contentHeight, 140) + 20 + editBar.height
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

    ScrollView {
        id: scroll
        anchors {
            left: parent.left; leftMargin: 12
            right: sendButton.left; rightMargin: 8
            top: editBar.bottom; topMargin: 10
            bottom: parent.bottom; bottomMargin: 10
        }

        TextArea {
            id: field
            placeholderText: qsTr("Message")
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
        opacity: field.text.trim().length > 0 ? 1 : 0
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
            acceptedButtons: Qt.LeftButton | Qt.RightButton
            onClicked: (mouse) => {
                if (mouse.button === Qt.RightButton && !composer.editing)
                    sendMenu.popup()
                else
                    composer.submit()
            }
        }

        Menu {
            id: sendMenu
            MenuItem {
                text: qsTr("Schedule message…")
                onTriggered: composer.scheduleRequested(field.text)
            }
        }
    }
}
