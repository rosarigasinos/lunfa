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
    // @-mentions in groups (#255). Typing @ and a name lists the group's members that
    // match; picking one types "@Name " and the hub remembers whom, to send a mention.
    // function(query) -> JSON [{recipient, name}]; function(recipient) -> the name.
    property bool mentionsAllowed: false
    property var mentionMatches: function (query) { return "[]" }
    property var pickMention: function (recipient) { return "" }
    property var mentionList: []
    property int mentionIndex: 0
    // Where the "@" being completed is in the text; -1 when not completing.
    property int mentionAt: -1
    readonly property bool mentioning: mentionList.length > 0

    function updateMentions() {
        const found = composer.mentionsAllowed
            ? field.text.substring(0, field.cursorPosition).match(/(^|\s)@([^\s@]{0,30})$/) : null
        if (found === null) {
            composer.closeMentions()
            return
        }
        composer.mentionAt = field.cursorPosition - found[2].length - 1
        composer.mentionList = JSON.parse(composer.mentionMatches(found[2]))
        composer.mentionIndex = Math.min(composer.mentionIndex, Math.max(0, composer.mentionList.length - 1))
    }
    // Esc: closes the list if it shows. Returns whether it did.
    function closeMentions() {
        const was = composer.mentioning
        composer.mentionList = []
        composer.mentionAt = -1
        composer.mentionIndex = 0
        return was
    }
    function chooseMention(index) {
        if (index < 0 || index >= composer.mentionList.length || composer.mentionAt < 0)
            return
        const name = composer.pickMention(composer.mentionList[index].recipient)
        const at = composer.mentionAt
        composer.closeMentions()
        if (name.length === 0)
            return
        field.remove(at, field.cursorPosition)
        field.insert(at, "@" + name + " ")
        field.cursorPosition = at + name.length + 2
    }

    // The emoji picker (☺ beside the field). function() -> JSON tabs; function(query) ->
    // JSON list; emojiUsed(emoji) tells the hub one went in (it keeps the recent ones).
    property var emojiSections: function () { return "[]" }
    property var emojiMatches: function (query) { return "[]" }
    signal emojiUsed(string emoji)
    function insertEmoji(emoji) {
        field.remove(field.selectionStart, field.selectionEnd)
        field.insert(field.cursorPosition, emoji)
        composer.emojiUsed(emoji)
    }
    // Esc: closes the picker if it shows. Returns whether it did.
    function closeEmoji() {
        const was = emojiPicker.opened
        emojiPicker.close()
        return was
    }

    // Not while a gate's bar stands in (the parent hides and disables the composer).
    function focusField() { if (composer.visible && composer.enabled) field.forceActiveFocus() }
    readonly property alias text: field.text
    readonly property bool fieldFocused: field.activeFocus

    // ---- voice notes. The mic shows where the send button would, while there is nothing
    // to send. The hub asks the core for a file (startVoice(extension)) and names it in
    // `voiceUrl`; the recorder writes it; the send button sends it (voiceSent) and the
    // bin throws it away (voiceCancelled). The core deletes the file either way.
    property bool voiceAllowed: false
    property string voiceUrl: ""
    // A recording whose send failed for now (its length in ms): Send tries it again.
    property int voiceKeptMs: 0
    property var startVoice: function (extension) {}
    signal voiceSent(int durationMs)
    signal voiceCancelled()
    signal voiceFailed(string message)
    readonly property var recorder: voiceLoader.item
    readonly property bool canRecord: voiceAllowed && recorder !== null && recorder.available
        && recorder.extension !== ""
    // From the click until the file is sent or thrown away.
    property bool voiceAsked: false
    readonly property bool voiceActive: voiceAsked || voiceUrl !== "" || voiceKeptMs > 0
    // Shorter than this, the click was a slip: thrown away, not sent.
    readonly property int voiceMinMs: 700

    function beginVoice() {
        if (!composer.canRecord || composer.voiceActive)
            return
        composer.closeEmoji()
        composer.voiceAsked = true
        composer.startVoice(composer.recorder.extension)
    }
    function sendVoice() {
        if (composer.recorder !== null && composer.recorder.recording)
            composer.recorder.stop()
        else if (composer.voiceKeptMs > 0)
            composer.voiceSent(composer.voiceKeptMs)
    }
    // Esc or the bin. True if a recording was there to stop.
    function cancelVoice() {
        if (!composer.voiceActive)
            return false
        if (composer.recorder !== null && composer.recorder.recording)
            composer.recorder.cancel()
        composer.voiceAsked = false
        composer.voiceCancelled()
        return true
    }
    onVoiceUrlChanged: {
        if (voiceUrl !== "" && recorder !== null) {
            recorder.start(voiceUrl)
        } else if (voiceUrl === "") {
            // The hub threw it away (another chat, the lock): stop without sending.
            if (recorder !== null && recorder.recording)
                recorder.cancel()
            voiceAsked = false
        }
    }

    Loader {
        id: voiceLoader
        // Missing QtMultimedia: no recorder, no mic button.
        source: "VoiceRecorder.qml"
        asynchronous: true
    }
    Connections {
        target: voiceLoader.item
        function onFinished(durationMs) {
            composer.voiceAsked = false
            if (durationMs < composer.voiceMinMs)
                composer.voiceCancelled()
            else
                composer.voiceSent(durationMs)
        }
        function onFailed(message) {
            composer.voiceAsked = false
            composer.voiceFailed(message)
        }
    }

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
            text: composer.editing ? Theme.icon.edit : Theme.icon.reply
            font.family: Theme.iconFont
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
            text: Theme.icon.close
            font.family: Theme.iconFont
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
                            text: Theme.icon.close
                            font.family: Theme.iconFont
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
        visible: !composer.editing
        width: visible ? 24 : 0
        horizontalAlignment: Text.AlignHCenter
        text: Theme.icon.paperclip
        font.family: Theme.iconFont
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

    // While recording: a red dot, the time so far, and the bin; the send button sends.
    Rectangle {
        id: voiceBar
        visible: composer.voiceActive
        z: 2
        color: composer.color
        anchors {
            left: parent.left; right: sendButton.left; rightMargin: 8
            top: filesBar.bottom; bottom: parent.bottom
        }
        Accessible.role: Accessible.StaticText
        Accessible.name: composer.voiceKeptMs > 0
            ? qsTr("Voice message not sent yet, %1").arg(voiceTime.text)
            : qsTr("Recording a voice message, %1").arg(voiceTime.text)

        Text {
            id: binButton
            anchors { left: parent.left; leftMargin: 14; verticalCenter: parent.verticalCenter }
            text: Theme.icon.trash
            font.family: Theme.iconFont
            font.pixelSize: 20
            color: binMouse.containsMouse ? Theme.danger : Theme.secondary
            Accessible.role: Accessible.Button
            Accessible.name: qsTr("Throw the recording away")
            Accessible.onPressAction: composer.cancelVoice()
            MouseArea {
                id: binMouse
                anchors.fill: parent
                anchors.margins: -6
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: composer.cancelVoice()
            }
        }
        Rectangle {
            id: voiceDot
            anchors { left: binButton.right; leftMargin: 18; verticalCenter: parent.verticalCenter }
            width: 10
            height: 10
            radius: 5
            color: composer.voiceKeptMs > 0 ? Theme.secondary : Theme.danger
            SequentialAnimation on opacity {
                running: voiceBar.visible && composer.recorder !== null && composer.recorder.recording
                loops: Animation.Infinite
                NumberAnimation { to: 0.25; duration: 600 }
                NumberAnimation { to: 1; duration: 600 }
            }
        }
        Text {
            id: voiceTime
            anchors { left: voiceDot.right; leftMargin: 8; verticalCenter: parent.verticalCenter }
            readonly property int seconds: Math.floor((composer.voiceKeptMs > 0 ? composer.voiceKeptMs
                : composer.recorder !== null ? composer.recorder.durationMs : 0) / 1000)
            text: Math.floor(seconds / 60) + ":" + String(seconds % 60).padStart(2, "0")
            color: Theme.text
            font.pixelSize: Theme.fontBody
            font.features: { "tnum": 1 }
        }
        Text {
            anchors { left: voiceTime.right; leftMargin: 14; right: parent.right; verticalCenter: parent.verticalCenter }
            text: composer.voiceKeptMs > 0
                ? qsTr("Not sent yet. Send it again, or throw it away with Esc.")
                : qsTr("Recording. Send it, or throw it away with Esc.")
            elide: Text.ElideRight
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
        }
    }

    ScrollView {
        id: scroll
        anchors {
            left: attachButton.right; leftMargin: attachButton.visible ? 10 : 12
            right: emojiButton.left; rightMargin: 6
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
            onTextChanged: {
                if (!composer.editing)
                    composer.draftEdited(text, cursorPosition)
                composer.updateMentions()
            }
            onCursorPositionChanged: {
                if (!composer.editing)
                    composer.draftEdited(text, cursorPosition)
                composer.updateMentions()
            }

            // Up in an empty field: edit our last message. With the mention list open,
            // Up and Down pick in it, and Enter or Tab takes the name.
            Keys.onUpPressed: (event) => {
                if (composer.mentioning) {
                    composer.mentionIndex = Math.max(0, composer.mentionIndex - 1)
                    event.accepted = true
                } else {
                    event.accepted = composer.startEditLast()
                }
            }
            Keys.onDownPressed: (event) => {
                if (composer.mentioning) {
                    composer.mentionIndex = Math.min(composer.mentionList.length - 1, composer.mentionIndex + 1)
                    event.accepted = true
                } else {
                    event.accepted = false
                }
            }
            Keys.onTabPressed: (event) => {
                if (composer.mentioning) {
                    composer.chooseMention(composer.mentionIndex)
                    event.accepted = true
                } else {
                    event.accepted = false
                }
            }

            Keys.onReturnPressed: (event) => {
                if (composer.mentioning && !(event.modifiers & Qt.ShiftModifier)) {
                    composer.chooseMention(composer.mentionIndex)
                    event.accepted = true
                } else if (event.modifiers & Qt.ShiftModifier) {
                    event.accepted = false
                } else {
                    composer.submit()
                    event.accepted = true
                }
            }
            Keys.onEnterPressed: (event) => {
                if (composer.mentioning && !(event.modifiers & Qt.ShiftModifier)) {
                    composer.chooseMention(composer.mentionIndex)
                    event.accepted = true
                } else if (event.modifiers & Qt.ShiftModifier) {
                    event.accepted = false
                } else {
                    composer.submit()
                    event.accepted = true
                }
            }
        }
    }

    // ☺: the emoji picker, above the composer at its right.
    Text {
        id: emojiButton
        anchors { right: sendButton.left; rightMargin: 8; bottom: parent.bottom; bottomMargin: 17 }
        width: 24
        horizontalAlignment: Text.AlignHCenter
        text: Theme.icon.emoji
        font.family: Theme.iconFont
        color: emojiPicker.opened || emojiMouse.containsMouse ? Theme.accent : Theme.secondary
        font.pixelSize: 22
        Accessible.role: Accessible.Button
        Accessible.name: qsTr("Emoji")
        Accessible.onPressAction: composer.toggleEmoji()
        MouseArea {
            id: emojiMouse
            anchors.fill: parent
            anchors.margins: -6
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: composer.toggleEmoji()
        }
    }
    readonly property bool emojiOpen: emojiPicker.opened
    function toggleEmoji() {
        if (emojiPicker.opened)
            emojiPicker.close()
        else
            emojiPicker.open()
    }

    EmojiPicker {
        id: emojiPicker
        x: composer.width - width - 8
        y: -height - 6
        loadSections: composer.emojiSections
        findEmoji: composer.emojiMatches
        onPicked: (emoji) => composer.insertEmoji(emoji)
        // Typing goes on in the field.
        onClosed: field.forceActiveFocus()
    }

    // Round send button; shows only when there is something to send.
    Rectangle {
        id: sendButton
        anchors { right: parent.right; rightMargin: 12; bottom: parent.bottom; bottomMargin: 12 }
        width: 36
        height: 36
        radius: 18
        color: Theme.accentFill
        opacity: field.text.trim().length > 0 || (composer.hasFiles && !composer.editing)
            || composer.voiceActive ? 1 : 0
        visible: opacity > 0
        Behavior on opacity { NumberAnimation { duration: 120 } }
        // Not a Tab stop: Enter in the field sends.
        Accessible.role: Accessible.Button
        Accessible.name: composer.editing ? qsTr("Save edit")
            : composer.voiceActive ? qsTr("Send voice message") : qsTr("Send")
        Accessible.onPressAction: composer.voiceActive ? composer.sendVoice() : composer.submit()

        // An arrow, drawn so it needs no icon font.
        Text {
            anchors.centerIn: parent
            anchors.horizontalCenterOffset: 1
            text: composer.editing ? Theme.icon.check : Theme.icon.send
            font.family: Theme.iconFont
            color: Theme.accentText
            font.pixelSize: 16
        }

        MouseArea {
            anchors.fill: parent
            cursorShape: Qt.PointingHandCursor
            acceptedButtons: Qt.LeftButton | Qt.RightButton
            onClicked: (mouse) => {
                if (composer.voiceActive) {
                    if (mouse.button === Qt.LeftButton)
                        composer.sendVoice()
                } else if (mouse.button === Qt.RightButton && !composer.editing)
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

    // The mic, where the send button is while there's nothing to send: click to record.
    Rectangle {
        id: micButton
        anchors.fill: sendButton
        radius: 18
        visible: !sendButton.visible && !composer.editing && composer.canRecord
        color: micMouse.containsMouse ? Theme.hover : "transparent"
        Accessible.role: Accessible.Button
        Accessible.name: qsTr("Record a voice message")
        Accessible.onPressAction: composer.beginVoice()
        Text {
            anchors.centerIn: parent
            text: Theme.icon.mic
            font.family: Theme.iconFont
            font.pixelSize: 20
            color: micMouse.containsMouse ? Theme.accent : Theme.secondary
        }
        MouseArea {
            id: micMouse
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: composer.beginVoice()
        }
        ToolTip.visible: micMouse.containsMouse
        ToolTip.delay: 600
        ToolTip.text: qsTr("Record a voice message")
    }

    // The mention list, above the composer, near the field's left edge.
    Rectangle {
        id: mentionPopup
        visible: composer.mentioning
        z: 10
        x: scroll.x
        anchors.bottom: parent.top
        anchors.bottomMargin: 4
        width: 260
        height: mentionColumn.implicitHeight + 8
        radius: 8
        color: Theme.header
        border.color: Theme.divider
        Accessible.role: Accessible.List
        Accessible.name: qsTr("People to mention")

        Column {
            id: mentionColumn
            x: 4
            y: 4
            width: parent.width - 8
            Repeater {
                model: composer.mentionList
                delegate: Rectangle {
                    id: mentionRow
                    required property var modelData
                    required property int index
                    width: mentionColumn.width
                    height: 36
                    radius: 6
                    color: index === composer.mentionIndex ? Theme.hover : "transparent"
                    Accessible.role: Accessible.ListItem
                    Accessible.name: modelData.name
                    Accessible.onPressAction: composer.chooseMention(index)
                    Avatar {
                        id: mentionAvatar
                        anchors { left: parent.left; leftMargin: 6; verticalCenter: parent.verticalCenter }
                        size: 24
                        initials: mentionRow.modelData.initials
                        tint: mentionRow.modelData.tint
                    }
                    Text {
                        anchors { left: mentionAvatar.right; leftMargin: 8; right: parent.right; rightMargin: 6; verticalCenter: parent.verticalCenter }
                        text: mentionRow.modelData.name
                        color: Theme.text
                        font.pixelSize: Theme.fontBody
                        elide: Text.ElideRight
                    }
                    MouseArea {
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onEntered: composer.mentionIndex = mentionRow.index
                        onClicked: composer.chooseMention(mentionRow.index)
                    }
                }
            }
        }
    }
}
