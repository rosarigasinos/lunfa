// The message field. Enter sends, Shift+Enter starts a new line. Up in an empty field
// edits our last message (Telegram's way), and the message menu's Edit edits any of ours:
// a bar above the field says so, Enter saves and Esc (Main.qml) or ✕ stops. Replying
// shows the same bar with the quoted message; the next send quotes it.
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
    // Who wrote the message we reply to ("You" for us) and its text; "" when not replying.
    property string replyingName: ""
    property string replyingText: ""
    signal replyCancelled()
    readonly property bool replying: replyingName.length > 0 && !editing
    // What was typed before an edit began: back in the field when the edit ends.
    property var draftBeforeEdit: null
    // Leaves editing: the field gets back what was typed before (it held the edit, not
    // a draft).
    function stopEditing() {
        const before = composer.draftBeforeEdit
        composer.draftBeforeEdit = null
        if (before !== null && before.text.length > 0)
            composer.restore(before.text, before.cursor)
        else
            field.clear()
    }
    // Puts message text `text` in the field to edit (the hub already set editingText).
    function beginEdit(text) {
        if (text.length === 0)
            return false
        if (!composer.editing || composer.draftBeforeEdit === null)
            composer.draftBeforeEdit = { text: field.text, cursor: field.cursorPosition }
        field.text = text
        field.cursorPosition = field.length
        field.forceActiveFocus()
        return true
    }
    // Starts editing our last message, if the field is empty and there is one. Returns
    // whether it did.
    function startEditLast() {
        if (field.length > 0 || composer.editing)
            return false
        return composer.beginEdit(composer.editLast())
    }

    function clear() {
        composer.draftBeforeEdit = null
        field.clear()
    }

    // Right click on the send button: schedule the text instead (#39). The parent opens
    // the dialog and clears the field when the hub took it.
    signal scheduleRequested(string text)

    // The files picked for the next send ([{name, size}], hub.rs pickedFiles); the field's
    // text is their caption. 📎 asks Main.qml for a file dialog.
    property var pickedFiles: []
    readonly property bool hasFiles: pickedFiles.length > 0
    signal attachRequested()
    // Groups take text only for now (#255): no 📎 there.
    property bool filesAllowed: true
    signal fileRemoved(int index)
    // View-once (#38): the picked photo or video goes once, and whether it may (one photo
    // or video in a one-to-one chat; hub.rs pickedOnce, pickedOnceAllowed).
    property bool pickedOnce: false
    property bool pickedOnceAllowed: false
    signal viewOnceToggled(bool on)
    // Shows a chat's saved draft.
    function restore(text, cursor) {
        field.text = text
        field.cursorPosition = Math.max(0, Math.min(cursor, field.length))
    }
    function focusField() { field.forceActiveFocus() }
    readonly property alias text: field.text
    readonly property bool fieldFocused: field.activeFocus

    function submit() {
        if (field.text.trim().length === 0 && (!composer.hasFiles || composer.editing))
            return
        const wasEditing = composer.editing
        if (composer.send(field.text)) {
            if (!wasEditing)
                field.clear()
            else if (composer.draftBeforeEdit !== null)
                composer.stopEditing()
        }
    }
    // The hub ended the edit (saved, or the message went): back to what was typed.
    onEditingChanged: if (!editing && draftBeforeEdit !== null) stopEditing()

    // ✕ on the bar: stop editing or replying.
    function closeBar() {
        if (composer.editing) {
            composer.stopEditing()
            composer.editCancelled()
        } else {
            composer.replyCancelled()
        }
        field.forceActiveFocus()
    }

    implicitHeight: Math.min(scroll.contentHeight, 140) + 20 + editBar.height + filesBar.height
    color: Theme.header

    // Above the field: "Edit message" and the text as it was, or "Reply to Ana" and the
    // message replied to.
    Item {
        id: editBar
        anchors { left: parent.left; right: parent.right; top: parent.top }
        height: composer.editing || composer.replying ? 44 : 0
        visible: height > 0
        clip: true

        Text {
            id: editIcon
            anchors { left: parent.left; leftMargin: 16; verticalCenter: parent.verticalCenter }
            text: composer.editing ? "✎" : "↩"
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
                width: parent.width
                text: composer.editing ? qsTr("Edit message") : qsTr("Reply to %1").arg(composer.replyingName)
                textFormat: Text.PlainText
                elide: Text.ElideRight
                color: Theme.accent
                font.pixelSize: Theme.fontSmall
                font.weight: Font.DemiBold
            }
            Text {
                width: parent.width
                text: composer.editing ? composer.editingText : composer.replyingText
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
            Accessible.name: composer.editing ? qsTr("Stop editing") : qsTr("Stop replying")
            Accessible.onPressAction: composer.closeBar()

            MouseArea {
                anchors.fill: parent
                anchors.margins: -8
                cursorShape: Qt.PointingHandCursor
                onClicked: composer.closeBar()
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

            // ① View once: the other person can open it once; we can't open it at all.
            Rectangle {
                id: onceChip
                // Clicked: the tooltip stays away until the pointer leaves (it covered the
                // error bar's text; QA on #222).
                property bool clicked: false
                visible: composer.pickedOnceAllowed
                width: onceLabel.implicitWidth + 20
                height: 28
                radius: 14
                color: composer.pickedOnce ? Theme.accentFill : Theme.field
                Accessible.role: Accessible.CheckBox
                Accessible.name: qsTr("View once")
                Accessible.checkable: true
                Accessible.checked: composer.pickedOnce
                Accessible.onPressAction: composer.viewOnceToggled(!composer.pickedOnce)
                Accessible.onToggleAction: composer.viewOnceToggled(!composer.pickedOnce)

                Text {
                    id: onceLabel
                    anchors.centerIn: parent
                    text: qsTr("① View once")
                    color: composer.pickedOnce ? "white" : Theme.text
                    font.pixelSize: Theme.fontSmall
                }
                MouseArea {
                    anchors.fill: parent
                    cursorShape: Qt.PointingHandCursor
                    onClicked: {
                        onceChip.clicked = true
                        composer.viewOnceToggled(!composer.pickedOnce)
                    }
                }
                ToolTip.visible: onceHover.hovered && !onceChip.clicked
                ToolTip.delay: 600
                ToolTip.text: composer.pickedOnce
                    ? qsTr("They can open it once. You can't open it after sending.")
                    : qsTr("Send it so it can be opened only once")
                HoverHandler {
                    id: onceHover
                    onHoveredChanged: if (!hovered) onceChip.clicked = false
                }
            }
        }
    }

    // 📎: pick files to send. Not while editing (an edit changes only text).
    Text {
        id: attachButton
        anchors { left: parent.left; leftMargin: 14; bottom: parent.bottom; bottomMargin: 17 }
        visible: !composer.editing && composer.filesAllowed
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
            placeholderText: composer.pickedOnce && !composer.editing ? qsTr("View-once goes without a caption")
                : composer.hasFiles && !composer.editing ? qsTr("Add a caption") : qsTr("Message")
            Accessible.name: composer.editing ? qsTr("Edit message")
                : composer.replying ? qsTr("Reply to %1").arg(composer.replyingName) : qsTr("Message")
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
            // A view-once photo can't wait for later (hub/schedule.rs says why): say so
            // here, before a time is picked for nothing.
            MenuItem {
                text: composer.pickedOnce ? qsTr("Schedule message… (not with view-once)")
                                          : qsTr("Schedule message…")
                enabled: !composer.pickedOnce
                onTriggered: composer.scheduleRequested(field.text)
            }
        }
    }
}
