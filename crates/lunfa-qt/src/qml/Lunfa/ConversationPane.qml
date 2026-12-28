// The right pane: the open chat's header, its messages and the composer.
//
// The message model is newest first and the view draws bottom to top: new messages go in
// at row 0 (the bottom) and older pages are appended (the top), so loading history never
// moves what is on screen. Delegates read only their roles; the pane asks for more with
// signals and Main.qml calls the hub.
import QtQuick
import QtQuick.Controls.Fusion
import QtQuick.Layouts

Rectangle {
    id: pane

    required property var model
    property string chatId: ""
    // Our uploads, `{message key: 0..1}` (hub uploadProgress), read by each bubble.
    property var uploads: ({})
    // GIFs playing in their bubbles, `{"<message>\n<attachment>": url}` (hub gifUrls).
    property var gifs: ({})
    property string title: ""
    property string kind: ""
    property string initials: ""
    property int tint: 0
    // Scheduled sends (#39): the open chat's ([{key, text, when, state, problem}], hub.rs
    // chatScheduled), how many need the person, and calls into the hub.
    property var scheduled: []
    property int scheduledAttention: 0
    property var scheduleOptions: function () { return ({ presets: [], days: [] }) }
    property var scheduleSend: function (text, date, hour, minute) { return false }
    property var scheduledFields: function (key) { return ({}) }
    property var editScheduled: function (key, text, date, hour, minute) { return false }
    signal sendScheduledNow(string key)
    signal cancelScheduled(string key)
    // Sending files (#35): the picked ones, parsed (hub.rs, pickedFiles).
    property var pickedFiles: []
    signal attachRequested()
    signal fileRemoved(int index)
    // View-once (#38): see Composer.qml.
    property bool pickedOnce: false
    property bool pickedOnceAllowed: false
    signal viewOnceToggled(bool on)
    // file: URLs dropped on the chat, one per line.
    signal filesDropped(string urls)
    // "typing…" or "Ana is typing…" under the title; "" for nobody (#37).
    property string typing: ""
    property bool hasOlder: false
    property bool loadingOlder: false
    property bool atLatest: true
    // Whether there is any chat to pick (the hint below says to pick one).
    property bool haveChats: false
    // function(text) -> bool
    property var send: function (text) { return false }

    signal loadOlderRequested()
    signal loadLatestRequested()
    // Below the newest loaded message, after a jump to an older one.
    signal loadNewerRequested()
    // A reply's quote was clicked: show message `key`, quoted by reply `from` (hub.rs,
    // jumpToQuote). The ↓ button then goes back to `from` first.
    signal jumpRequested(string key, string from)
    function jumpTo(key, from) { pane.jumpRequested(key, from || "") }
    property bool canJumpBack: false
    // The open chat's unread badge ("" for none) and whether it's muted (hub.rs,
    // currentChatBadge): drawn on the ↓ button, as Telegram and Signal do.
    property string unreadBadge: ""
    property bool muted: false
    signal jumpBackRequested()

    // Disappearing messages (#38): the chat's timer in seconds (0 off) and in words, the
    // menu's choices as JSON ([{seconds, label}], hub.rs timerChoices), and a pick.
    // Read receipts for a few people (#85): "on" or "off" while Signal's setting is off
    // in a one-to-one chat (hub.rs currentChatReceipts), "" when the switch doesn't apply.
    property string receipts: ""
    signal receiptsToggled(bool on)

    // Find in this chat (#42): the bar under the header. The hub searches (debounced
    // here), steps through the hits and opens the timeline at each.
    property string findKeys: ""
    property string findState: ""
    property string findPosition: ""
    property bool findOlder: false
    property bool findNewer: false
    // The shown hit's key, and function(key) -> its text with the match marked (rich
    // text, escaped in Rust), "" for other messages.
    property string findKey: ""
    property var findStyled: function (key) { return "" }
    signal findRequested(string query)
    signal findStepped(bool older)
    signal findClosed()
    readonly property bool finding: findBar.visible
    // `text`, when given, is typed in for you (the smoke run).
    function openFind(text) {
        if (!pane.open)
            return
        findBar.visible = true
        findField.forceActiveFocus()
        if (text !== undefined) {
            findField.text = text
            pane.findRequested(text)
        }
        findField.selectAll()
    }
    // Esc: closes the bar; false when it wasn't open.
    function closeFind() {
        if (!findBar.visible)
            return false
        findBar.visible = false
        findField.clear()
        findDebounce.stop()
        pane.findClosed()
        pane.focusComposer()
        return true
    }
    property int timer: 0
    property string timerText: ""
    property string timerChoices: "[]"
    signal timerChosen(int seconds)
    // A message request ("request") or a blocked chat ("blocked"): a bar with what to do
    // stands in for the composer (hub.rs, currentChatGate; #208).
    property string gate: ""
    // The account whose chat this is (hub.rs, currentAccount): the actions name it and the
    // chat as they were when the person chose, whatever shows by then.
    property string account: ""
    signal acceptRequested(string account, string chat)
    // The phone unlinked this account: link it again (#50).
    signal relinkRequested()
    signal blockRequested(string account, string chat)
    signal unblockRequested(string account, string chat)
    signal deleteChatRequested(string account, string chat)
    // Accepted or unblocked: the composer is back, ready to type.
    onGateChanged: {
        if (pane.gate === "" && pane.open)
            Qt.callLater(composer.focusField)
    }

    // Editing (Up in an empty composer): the edited message's text as it was, "" when not
    // editing. function() -> the text to edit, or "" (hub.rs, editLast).
    property string editingText: ""
    property var editLast: function () { return "" }
    // @-mentions in groups (#255): function(query) -> JSON, function(recipient) -> name.
    property var mentionMatches: function (query) { return "[]" }
    property var pickMention: function (recipient) { return "" }
    // Esc: closes the mention list if it shows. Returns whether it did.
    function closeMentions() { return composer.closeMentions() }
    // The composer's emoji picker (hub/emoji.rs).
    property var emojiSections: function () { return "[]" }
    property var emojiMatches: function (query) { return "[]" }
    signal emojiUsed(string emoji)
    // Voice notes (hub/voice_note.rs): see Composer.qml.
    property bool voiceAllowed: false
    property string voiceUrl: ""
    property int voiceKeptMs: 0
    property var startVoice: function (extension) {}
    signal voiceSent(int durationMs)
    signal voiceCancelled()
    signal voiceFailed(string message)
    // Esc: stops and throws away a recording. Returns whether there was one.
    function cancelVoice() { return composer.cancelVoice() }
    function closeEmoji() {
        if (reactPicker.opened) {
            reactPicker.close()
            return true
        }
        return composer.closeEmoji()
    }
    // React to message `key` with any emoji: the picker, in the middle of the pane.
    function openReactPicker(key) {
        reactPicker.key = key
        reactPicker.open()
    }
    readonly property bool reactPickerOpen: reactPicker.opened
    function openEmoji() { if (!composer.emojiOpen) composer.toggleEmoji() }
    readonly property bool emojiOpen: composer.emojiOpen
    signal editCancelled()
    // Esc: stops editing if it is. Returns whether it was.
    function cancelEdit() {
        if (pane.editingText.length === 0)
            return false
        composer.stopEditing()
        pane.editCancelled()
        return true
    }

    // Replying (the message menu's Reply, or a double click): who wrote the message and
    // its text, "" when not replying (hub.rs, replyingName).
    property string replyingName: ""
    property string replyingText: ""
    signal replyCancelled()
    // Esc: stops replying if it is. Returns whether it was.
    function cancelReply() {
        if (pane.replyingName.length === 0 || pane.editingText.length > 0)
            return false
        pane.replyCancelled()
        return true
    }

    // The message menu (#36). function(key) -> what it offers, parsed (hub.rs,
    // messageActions); function(key) -> the text to copy; function(key) -> the text to
    // edit, or "" (hub.rs, startEdit); function(key) -> bool (hub.rs, startReply).
    property var actions: function (key) { return ({}) }
    property var messageText: function (key) { return "" }
    property var startEdit: function (key) { return "" }
    property var startReply: function (key) { return false }
    // function(older) -> the row of the message now replied to, or -1 (hub.rs, stepReply).
    property var stepReplyTo: function (older) { return -1 }
    // Ctrl+Up / Ctrl+Down: pick the message to reply to; it lights up in the middle.
    function stepReply(older) {
        const row = pane.stepReplyTo(older)
        if (row >= 0)
            pane.showMessage(row)
        composer.focusField()
    }
    // Back to typing, after a dialog closes. Focus comes back to our window a little
    // after the dialog's accepted/rejected, and a focus asked for before that is lost:
    // ask again until the field has it (at most half a second).
    function focusComposer() {
        if (!pane.open)
            return
        refocusTimer.tries = 0
        refocusTimer.restart()
    }
    Timer {
        id: refocusTimer
        property int tries: 0
        interval: 50
        repeat: true
        onTriggered: {
            composer.focusField()
            tries += 1
            if (composer.fieldFocused || tries >= 10)
                stop()
        }
    }
    signal reactRequested(string key, string emoji)
    signal deleteRequested(string key, bool forEveryone)
    // The message menu's Forward…: Main opens the forward dialog.
    signal forwardRequested(string key)
    // The shield, or a click on a "safety number changed" line: Main shows the number.
    signal safetyNumberRequested()
    // Bubbles call these through their `media` property.
    function openMenu(key, item, x, y) {
        messageMenu.openFor(key, pane.actions(key), item, x, y)
    }
    function react(key, emoji) { pane.reactRequested(key, emoji) }
    signal sendRetryRequested(string key)
    function retrySend(key) { pane.sendRetryRequested(key) }
    function reply(key) {
        if (pane.startReply(key))
            composer.focusField()
    }

    // Screenshot checks: open the menu on the newest message. Returns whether it did.
    function openMenuOnNewest() {
        const item = timeline.itemAtIndex(0)
        if (item === null)
            return false
        item.openMenu()
        return messageMenu.opened || messageMenu.visible
    }
    // Screenshot checks: the loaded messages' keys, newest first.
    function loadedKeys() {
        const keys = []
        for (let i = 0; i < timeline.count; ++i) {
            const item = timeline.itemAtIndex(i)
            if (item === null)
                break
            if (!item.isEvent)
                keys.push(item.key)
        }
        return keys
    }
    // Screenshot checks: reply to the newest message from someone else. Returns its key,
    // or "" when there was none to reply to.
    function replyToNewestTheirs() {
        for (let i = 0; i < timeline.count; ++i) {
            const item = timeline.itemAtIndex(i)
            if (item === null)
                break
            if (!item.mine && !item.isEvent && pane.startReply(item.key))
                return item.key
        }
        return ""
    }
    // Screenshot checks: our reaction's emoji on loaded message `key`, or "".
    function ourReactionOn(key) {
        for (let i = 0; i < timeline.count; ++i) {
            const item = timeline.itemAtIndex(i)
            if (item === null)
                break
            if (item.key !== key)
                continue
            const mine = item.reactions.find(r => r.mine)
            return mine === undefined ? "" : mine.emoji
        }
        return ""
    }
    readonly property bool menuOpen: messageMenu.opened
    function closeMenu() { messageMenu.close() }

    // Screenshot checks: start editing our last message, as Up does. Returns whether it did.
    function editLastMessage() { return composer.startEditLast() }
    // Screenshot checks: the key of the newest loaded message a quote points to, or "".
    function firstQuoteKey() {
        for (let i = 0; i < timeline.count; ++i) {
            const item = timeline.itemAtIndex(i)
            if (item === null)
                break
            const quote = item.more.quote
            if (quote !== undefined && (quote.key || "").length > 0)
                return quote.key
        }
        return ""
    }

    // The message a quote pointed to: row `index` in the middle of the view, flashed so
    // the eye finds it. Applied once its row is in the model.
    property string flashKey: ""
    function showMessage(index) {
        timeline.pendingJump = index
        timeline.stick = false
        Qt.callLater(timeline.applyJump)
    }
    Timer {
        id: flashTimer
        interval: 1200
        onTriggered: pane.flashKey = ""
    }
    signal draftEdited(string text, int cursor)
    // Where the view is scrolled to (#41): the message at its bottom edge and how far
    // below that edge its bottom is; "" when at the bottom.
    signal scrollAnchorChanged(string key, int offset)

    // Back to where this chat was left: row `index` (newest is 0) with its bottom `offset`
    // pixels below the view's bottom edge (hub.rs, scrollRestore). After the rows are in.
    function restoreScroll(index, offset) {
        timeline.pendingRestore = { index: index, offset: offset }
        timeline.stick = false
        Qt.callLater(timeline.applyRestore)
    }

    // The chat opened with unread messages: row `index` (newest is 0), the first of them,
    // goes near the top of the view, its "unread messages" line showing (hub.rs,
    // scrollToUnread). After the rows are in.
    function showUnread(index) {
        timeline.pendingRestore = { index: index, top: true }
        timeline.stick = false
        Qt.callLater(timeline.applyRestore)
    }
    // Emitted once a restore or the unread line has been scrolled to: what is on screen
    // changed without the person scrolling.
    signal placed()

    // Reports the place a moment after scrolling stops.
    Timer {
        id: anchorTimer
        interval: 250
        onTriggered: {
            if (!pane.open || timeline.count === 0)
                return
            if (timeline.atYEnd && pane.atLatest) {
                pane.scrollAnchorChanged("", 0)
                return
            }
            const bottom = timeline.contentY + timeline.height - 1
            const index = timeline.indexAt(timeline.width / 2, bottom)
            const item = index >= 0 ? timeline.itemAtIndex(index) : null
            if (item === null)
                return
            pane.scrollAnchorChanged(item.key, Math.round(item.y + item.height - (timeline.contentY + timeline.height)))
        }
    }

    // Where a screenshot check scrolled to: the key of the message at the bottom edge.
    function bottomKey() {
        const index = timeline.indexAt(timeline.width / 2, timeline.contentY + timeline.height - 1)
        const item = index >= 0 ? timeline.itemAtIndex(index) : null
        return item === null ? "" : item.key
    }
    // Screenshot checks: scroll so row `index` is in view.
    function scrollToRow(index) {
        timeline.stick = false
        timeline.positionViewAtIndex(index, ListView.Center)
    }

    // Shows the open chat's saved draft (hub.rs, draftRestored).
    function restoreDraft(text, cursor) { composer.restore(text, cursor) }

    // Esc: closes the error bar if it shows. Returns whether it did.
    function closeError() {
        if (!errorBar.shown)
            return false
        errorTimer.stop()
        errorBar.message = ""
        return true
    }

    // Attachments (#33). Message bubbles reach these through their `media` property.
    // function(messageKey, attachmentKey) -> data: URL of the thumbnail, or "" while it
    // loads (asking starts the load).
    property var thumbnail: function (messageKey, attachmentKey) { return "" }
    // function(messageKey, attachmentKey) -> why it couldn't be loaded, or "".
    property var problem: function (messageKey, attachmentKey) { return "" }
    signal retryRequested(string messageKey, string attachmentKey)
    signal pictureOpened(string messageKey, string attachmentKey)
    // A view-once photo's "View photo" (#38).
    signal viewOnceRequested(string messageKey)
    function openViewOnce(messageKey) { pane.viewOnceRequested(messageKey) }
    // Main.qml forwards the hub's signal here. Handlers only take the values.
    signal attachmentLoaded(string message, string attachment, string url, string problem)
    function retry(messageKey, attachmentKey) { pane.retryRequested(messageKey, attachmentKey) }
    function openPicture(messageKey, attachmentKey) { pane.pictureOpened(messageKey, attachmentKey) }
    // Save as… on a file row: Main.qml asks where, then tells the hub.
    signal saveRequested(string messageKey, string attachmentKey)
    function saveAttachment(messageKey, attachmentKey) { pane.saveRequested(messageKey, attachmentKey) }

    // Voice notes (#33): what plays, from the hub (`message\nattachment`; "", "loading",
    // "playing" or "paused"; 0 to 1; "0:03"). Rows ask to play or pause through
    // toggleVoice and read how long a played note lasts through voiceDuration.
    property string voiceKey: ""
    property string voiceState: ""
    property real voiceProgress: 0
    property string voiceTime: ""
    property var voiceDuration: function (messageKey, attachmentKey) { return "" }
    signal voiceToggled(string messageKey, string attachmentKey)
    function toggleVoice(messageKey, attachmentKey) { pane.voiceToggled(messageKey, attachmentKey) }
    // A video row's ▶ (#237): Main.qml opens the viewer.
    signal videoOpened(string messageKey, string attachmentKey)
    function openVideo(messageKey, attachmentKey) { pane.videoOpened(messageKey, attachmentKey) }
    // A GIF's tile was made, or went: Main.qml tells the hub, which serves it meanwhile.
    signal gifShown(string messageKey, string attachmentKey)
    signal gifHidden(string messageKey, string attachmentKey)
    function showGif(messageKey, attachmentKey) { pane.gifShown(messageKey, attachmentKey) }
    function hideGif(messageKey, attachmentKey) { pane.gifHidden(messageKey, attachmentKey) }

    // Shows `message` in the error bar above the composer for a few seconds (#60). The bar
    // takes layout space, so it never covers a message: the timeline gets shorter and,
    // when it was at the bottom, stays there.
    function showError(message) {
        errorBar.notice = false
        errorBar.message = message
        errorTimer.restart()
    }

    // Shows good news the same way, without the alarm ("Saved Plan.pdf").
    function showNotice(message) {
        errorBar.notice = true
        errorBar.message = message
        errorTimer.restart()
    }

    readonly property bool errorShown: errorBar.shown && !errorBar.notice

    // The error bar and the newest messages share no pixels. Main.qml checks this in
    // screenshot runs (cargo smoke), at the smallest and a large window size.
    function errorBarOverlapsMessages() {
        if (!errorBar.visible || errorBar.height <= 0)
            return false
        const bar = errorBar.mapToItem(pane, 0, 0, errorBar.width, errorBar.height)
        const view = timeline.mapToItem(pane, 0, 0, timeline.width, timeline.height)
        for (let i = 0; i < timeline.count; ++i) {
            const item = timeline.itemAtIndex(i)
            if (item === null)
                break
            const r = item.mapToItem(pane, 0, 0, item.width, item.height)
            // Only the part the timeline shows (it clips).
            const top = Math.max(r.y, view.y)
            const bottom = Math.min(r.y + r.height, view.y + view.height)
            if (bottom <= top)
                continue
            if (top < bar.y + bar.height && bottom > bar.y
                    && r.x < bar.x + bar.width && r.x + r.width > bar.x)
                return true
        }
        return false
    }

    readonly property bool open: chatId.length > 0
    // The newest messages are on screen: the view is at the bottom.
    readonly property bool atBottom: open && atLatest && timeline.atYEnd

    color: Theme.backdrop

    // ---------------------------------------------------------------- find bar
    Rectangle {
        id: findBar
        visible: false
        anchors { left: parent.left; right: parent.right; top: header.bottom }
        height: 44
        color: Theme.header
        z: 1

        Rectangle {
            anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
            height: 1
            color: Theme.divider
        }
        Timer {
            id: findDebounce
            interval: 200
            onTriggered: pane.findRequested(findField.text)
        }
        RowLayout {
            anchors { fill: parent; leftMargin: 14; rightMargin: 8 }
            spacing: 4

            TextField {
                id: findField
                Layout.fillWidth: true
                placeholderText: qsTr("Find in this chat")
                Accessible.name: qsTr("Find in this chat")
                onTextEdited: findDebounce.restart()
                // Enter: the next older hit; Shift+Enter: back to a newer one.
                function step(event) {
                    // A query still in the debounce goes first (it's ignored if unchanged).
                    findDebounce.stop()
                    pane.findRequested(findField.text)
                    pane.findStepped(!(event.modifiers & Qt.ShiftModifier))
                }
                Keys.onReturnPressed: (event) => step(event)
                Keys.onEnterPressed: (event) => step(event)
                Keys.onUpPressed: pane.findStepped(true)
                Keys.onDownPressed: pane.findStepped(false)
                Keys.onEscapePressed: pane.closeFind()
            }
            Label {
                text: pane.findState === "searching" ? qsTr("Searching…")
                    : pane.findState === "none" ? qsTr("No results")
                    : pane.findPosition
                color: pane.findState === "none" ? Theme.danger : Theme.secondary
                font.pixelSize: Theme.fontSmall
                Layout.minimumWidth: 64
                horizontalAlignment: Text.AlignHCenter
                Accessible.role: Accessible.StaticText
                Accessible.name: text
            }
            ToolButton {
                text: Theme.icon.chevronUp
                font.family: Theme.iconFont
                enabled: pane.findOlder
                Accessible.name: qsTr("Older result")
                ToolTip.visible: hovered
                ToolTip.delay: 600
                ToolTip.text: qsTr("Older (Enter)")
                onClicked: pane.findStepped(true)
            }
            ToolButton {
                text: Theme.icon.chevronDown
                font.family: Theme.iconFont
                enabled: pane.findNewer
                Accessible.name: qsTr("Newer result")
                ToolTip.visible: hovered
                ToolTip.delay: 600
                ToolTip.text: qsTr("Newer (Shift+Enter)")
                onClicked: pane.findStepped(false)
            }
            ToolButton {
                text: Theme.icon.close
                font.family: Theme.iconFont
                Accessible.name: qsTr("Close find")
                onClicked: pane.closeFind()
            }
        }
    }

    // ---------------------------------------------------------------- header
    Rectangle {
        id: header
        visible: pane.open
        anchors { left: parent.left; right: parent.right; top: parent.top }
        height: Theme.headerHeight
        color: Theme.header
        z: 1

        Avatar {
            id: headerAvatar
            anchors { left: parent.left; leftMargin: 14; verticalCenter: parent.verticalCenter }
            size: 36
            initials: pane.initials
            tint: pane.tint
            noteToSelf: pane.kind === "note_to_self"
        }

        // 🕓 N: this chat's scheduled messages; red when one was missed or failed.
        Rectangle {
            id: scheduledChip
            anchors { right: parent.right; rightMargin: 14; verticalCenter: parent.verticalCenter }
            visible: pane.scheduled.length > 0
            width: chipLabel.implicitWidth + 18
            height: 28
            radius: 14
            color: pane.scheduledAttention > 0 ? Theme.dangerSoft : Theme.field
            Accessible.role: Accessible.Button
            Accessible.name: qsTr("%n scheduled message(s)", "", pane.scheduled.length)
            Accessible.onPressAction: scheduledPanel.open()

            IconText {
                id: chipLabel
                anchors.centerIn: parent
                icon: Theme.icon.clock
                text: String(pane.scheduled.length)
                color: pane.scheduledAttention > 0 ? Theme.danger : Theme.text
            }
            MouseArea {
                anchors.fill: parent
                cursorShape: Qt.PointingHandCursor
                onClicked: scheduledPanel.open()
            }

            ScheduledPanel {
                id: scheduledPanel
                x: parent.width - width
                y: parent.height + 8
                items: pane.scheduled
                onSendNowRequested: (key) => { pane.sendScheduledNow(key); scheduledPanel.close() }
                onDeleteRequested: (key) => pane.cancelScheduled(key)
                onEditRequested: (key) => {
                    scheduledPanel.close()
                    scheduleDialog.openEdit(key, pane.scheduleOptions(), pane.scheduledFields(key))
                }
            }
        }

        Column {
            anchors { left: headerAvatar.right; leftMargin: 10; right: findButton.left; rightMargin: 14; verticalCenter: parent.verticalCenter }
            spacing: 1

            Text {
                width: parent.width
                text: pane.title
                color: Theme.text
                elide: Text.ElideRight
                textFormat: Text.PlainText
                font.pixelSize: Theme.fontTitle
                font.weight: Font.DemiBold
            }

            Text {
                visible: text.length > 0
                text: pane.typing.length > 0 ? pane.typing : pane.kind === "group" ? qsTr("Group") : ""
                textFormat: Text.PlainText
                elide: Text.ElideRight
                width: parent.width
                color: pane.typing.length > 0 ? Theme.accent : Theme.secondary
                font.pixelSize: Theme.fontSmall
                Accessible.role: Accessible.StaticText
                Accessible.name: text
            }
        }

        // 🔍: find in this chat (#42).
        Button {
            id: findButton
            anchors { right: safetyButton.left; rightMargin: 2; verticalCenter: parent.verticalCenter }
            flat: true
            text: Theme.icon.search
            font.family: Theme.iconFont
            font.pixelSize: Theme.fontTitle
            palette.buttonText: findBar.visible ? Theme.accent : Theme.secondary
            Accessible.name: qsTr("Find in this chat")
            ToolTip.visible: hovered
            ToolTip.delay: 600
            ToolTip.text: qsTr("Find in this chat (%1)").arg(pane.findKeys)
            onClicked: findBar.visible ? pane.closeFind() : pane.openFind()
        }

        // The shield: this person's safety number, to compare or scan.
        Button {
            id: safetyButton
            anchors { right: receiptsButton.left; rightMargin: 2; verticalCenter: parent.verticalCenter }
            visible: pane.kind === "direct" && pane.gate !== "imported"
            width: visible ? implicitWidth : 0
            flat: true
            text: Theme.icon.shield
            font.family: Theme.iconFont
            font.pixelSize: Theme.fontTitle
            palette.buttonText: Theme.secondary
            Accessible.name: qsTr("Safety number with %1").arg(pane.title)
            ToolTip.visible: hovered
            ToolTip.delay: 600
            ToolTip.text: Accessible.name
            onClicked: pane.safetyNumberRequested()
        }

        // ✓✓: send this person read receipts though Signal's setting is off (#85).
        Button {
            id: receiptsButton
            anchors { right: timerButton.left; rightMargin: 2; verticalCenter: parent.verticalCenter }
            visible: pane.receipts !== "" && pane.gate !== "imported"
            width: visible ? implicitContentWidth + 20 : 0
            flat: true
            text: Theme.icon.checkCheck
            font.family: Theme.iconFont
            font.pixelSize: Theme.fontBody
            palette.buttonText: pane.receipts === "on" ? Theme.accent : Theme.secondary
            font.weight: pane.receipts === "on" ? Font.DemiBold : Font.Normal
            Accessible.role: Accessible.CheckBox
            Accessible.checkable: true
            Accessible.checked: pane.receipts === "on"
            Accessible.name: pane.receipts === "on"
                ? qsTr("Read receipts to %1: on").arg(pane.title)
                : qsTr("Read receipts to %1: off").arg(pane.title)
            ToolTip.visible: hovered
            ToolTip.delay: 600
            ToolTip.text: pane.receipts === "on"
                ? qsTr("%1 gets read receipts for what you read in Lunfa, and you see their read ticks. Click to stop.").arg(pane.title)
                : qsTr("Your read receipts are off in Signal. Click to send them to %1 anyway, for what you read in Lunfa.").arg(pane.title)
            // Not checkable: the hub's answer sets the look, so a failed change can't leave
            // it showing the wrong state.
            onClicked: pane.receiptsToggled(pane.receipts !== "on")
        }

        // Disappearing messages (#38): the timer, and a menu to change it. Not in groups
        // yet (the core can't change a group's timer).
        Button {
            id: timerButton
            anchors { right: scheduledChip.visible ? scheduledChip.left : parent.right; rightMargin: scheduledChip.visible ? 4 : 10; verticalCenter: parent.verticalCenter }
            // Not for a chat imported from Telegram: nobody there to tell (#87).
            visible: pane.kind !== "group" && pane.gate !== "imported"
            width: visible ? implicitWidth : 0
            flat: true
            // Off: the icon alone, big enough to find.
            contentItem: IconText {
                icon: Theme.icon.timer
                text: pane.timer > 0 ? pane.timerText : ""
                pixelSize: Theme.fontBody
                iconPixelSize: pane.timer > 0 ? Theme.fontBody : Theme.fontTitle
                color: pane.timer > 0 ? Theme.accent : Theme.secondary
            }
            Accessible.name: pane.timer > 0
                ? qsTr("Disappearing messages: %1").arg(pane.timerText)
                : qsTr("Disappearing messages: off")
            // Not over the menu's first item while the menu is open.
            ToolTip.visible: hovered && !timerMenu.visible
            ToolTip.delay: 600
            ToolTip.text: Accessible.name
            onClicked: timerMenu.popup(timerButton, 0, timerButton.height)

            Menu {
                id: timerMenu
                title: qsTr("Disappearing messages")

                Repeater {
                    model: JSON.parse(pane.timerChoices)
                    delegate: MenuItem {
                        required property var modelData
                        text: modelData.seconds === 0 ? qsTr("Off") : modelData.label
                        checkable: true
                        checked: modelData.seconds === pane.timer
                        onTriggered: pane.timerChosen(modelData.seconds)
                    }
                }
            }
        }

        Rectangle {
            anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
            height: 1
            color: Theme.divider
        }
    }

    // ---------------------------------------------------------------- messages
    ListView {
        id: timeline
        visible: pane.open
        anchors {
            left: parent.left; right: parent.right
            top: header.bottom; bottom: errorBar.top
        }
        clip: true
        model: pane.model
        verticalLayoutDirection: ListView.BottomToTop
        reuseItems: true
        cacheBuffer: 800
        boundsBehavior: Flickable.StopAtBounds
        ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }

        readonly property real sideMargin: Math.max(16, (width - 760) / 2)
        Accessible.role: Accessible.List
        Accessible.name: qsTr("Messages")

        // Keyboard reading (#41, accessibility): Tab reaches the messages; Up/Down walk them
        // one at a time (a screen reader reads each, MessageDelegate's Accessible.name),
        // Page Up/Down a screenful, Home the oldest loaded, End the newest; Enter on a
        // reply shows the message it quotes.
        activeFocusOnTab: true
        keyNavigationEnabled: true
        currentIndex: -1
        highlightFollowsCurrentItem: true
        highlightMoveDuration: 0
        // Start from the message at the bottom of the view: where the reader is.
        onActiveFocusChanged: {
            if (activeFocus && (currentIndex < 0 || currentIndex >= count) && count > 0)
                currentIndex = Math.max(0, indexAt(width / 2, contentY + height - 16))
        }
        // A screenful, in rows: the view's height over a typical message.
        readonly property int pageRows: Math.max(1, Math.floor(height / 56))
        Keys.onPressed: (event) => {
            if (count === 0)
                return
            switch (event.key) {
            case Qt.Key_PageUp:
                currentIndex = Math.min(count - 1, currentIndex + pageRows)
                break
            case Qt.Key_PageDown:
                currentIndex = Math.max(0, currentIndex - pageRows)
                break
            case Qt.Key_Home:
                currentIndex = count - 1
                break
            case Qt.Key_End:
                currentIndex = 0
                positionViewAtBeginning()
                break
            case Qt.Key_Menu:
                if (currentItem !== null)
                    currentItem.openMenu()
                break
            case Qt.Key_F10:
                if (!(event.modifiers & Qt.ShiftModifier) || currentItem === null)
                    return
                currentItem.openMenu()
                break
            case Qt.Key_Return:
            case Qt.Key_Enter: {
                const item = currentItem
                if (item === null || item.more.quote === undefined || !item.more.quote.key)
                    return
                pane.jumpTo(item.more.quote.key, item.key)
                break
            }
            default:
                return
            }
            event.accepted = true
        }
        // The keyboard's place, only while the messages have the focus.
        highlight: Item {
            z: 2
            Rectangle {
                anchors { fill: parent; leftMargin: timeline.sideMargin - 6; rightMargin: timeline.sideMargin - 6; topMargin: 1; bottomMargin: 1 }
                radius: Theme.bubbleRadius + 2
                color: "transparent"
                border.color: Theme.accent
                border.width: 2
                visible: timeline.activeFocus
            }
        }

        delegate: MessageDelegate {
            width: timeline.width
            sideMargin: timeline.sideMargin
            media: pane
        }

        // Stay at the bottom while new messages come in, if we were there. Inserts and
        // older pages never change contentY (rows are added below or above it), so only
        // scrolling, by the user or by us, updates `stick`.
        property bool stick: true
        onContentYChanged: {
            stick = atYEnd
            Qt.callLater(maybeLoadOlder)
            anchorTimer.restart()
        }
        // Deferred: a scroll can change contentHeight (new delegates) before contentY's
        // handler has cleared `stick`.
        function keepAtBottom() {
            if (stick && !atYEnd)
                positionViewAtBeginning()
        }
        onContentHeightChanged: Qt.callLater(keepAtBottom)
        // The composer growing a line, or the error bar showing, makes the view shorter.
        onHeightChanged: Qt.callLater(keepAtBottom)
        onCountChanged: {
            Qt.callLater(maybeLoadOlder)
            Qt.callLater(applyRestore)
            Qt.callLater(applyJump)
        }

        // A message to show (showMessage), once its row is in the model.
        property int pendingJump: -1
        function applyJump() {
            const index = pendingJump
            if (index < 0 || index >= count)
                return
            pendingJump = -1
            stick = false
            positionViewAtIndex(index, ListView.Center)
            forceLayout()
            const item = itemAtIndex(index)
            if (item === null)
                return
            pane.flashKey = item.key
            flashTimer.restart()
        }

        // A place to go back to (restoreScroll), applied once its row is in the model:
        // the hub's signal can arrive before the rows do.
        property var pendingRestore: null
        function applyRestore() {
            const place = pendingRestore
            if (place === null || place.index >= count)
                return
            pendingRestore = null
            stick = false
            // Bottom to top: the end of the list is the top of the view.
            positionViewAtIndex(place.index, place.top ? ListView.End : ListView.Contain)
            const item = itemAtIndex(place.index)
            if (item !== null && !place.top)
                contentY = item.y + item.height - height - place.offset
            returnToBounds()
            Qt.callLater(pane.placed)
        }
        onAtYEndChanged: {
            if (atYEnd && !pane.atLatest)
                pane.loadNewerRequested()
        }

        // Near the top: ask for the page above. The hub ignores repeats.
        function maybeLoadOlder() {
            if (pane.hasOlder && !pane.loadingOlder && count > 0 && contentY - originY < height)
                pane.loadOlderRequested()
        }

        // Bottom to top, the header is at the bottom and the footer at the top. Both stay
        // the same height while loading, so nothing on screen moves.
        header: Item { width: timeline.width; height: 8 }
        footer: Item {
            width: timeline.width
            height: pane.hasOlder ? 40 : 8
            BusyIndicator {
                anchors.centerIn: parent
                running: pane.loadingOlder
                visible: running
                width: 24
                height: 24
            }
        }
    }

    // Back to the newest message.
    Rectangle {
        id: toBottom
        anchors { right: parent.right; rightMargin: 18; bottom: errorBar.top; bottomMargin: 14 }
        width: 40
        height: 40
        radius: 20
        color: Theme.header
        border.color: Theme.divider
        opacity: pane.open && (!timeline.atYEnd || !pane.atLatest || pane.canJumpBack) && timeline.count > 0 ? 1 : 0
        visible: opacity > 0
        Behavior on opacity { NumberAnimation { duration: 120 } }

        Accessible.role: Accessible.Button
        Accessible.name: pane.canJumpBack ? qsTr("Back to where you were")
            : pane.unreadBadge.length > 0 ? qsTr("Go to the newest message, %1 unread").arg(pane.unreadBadge)
            : qsTr("Go to the newest message")
        Accessible.onPressAction: jumpArea.clicked(null)

        Text {
            anchors.centerIn: parent
            text: Theme.icon.chevronDown
            font.family: Theme.iconFont
            color: Theme.secondary
            font.pixelSize: 22
            anchors.verticalCenterOffset: -4
        }

        // Unread messages below, as in the chat's row: grey when muted.
        Rectangle {
            visible: pane.unreadBadge.length > 0 && !pane.canJumpBack
            anchors { horizontalCenter: parent.horizontalCenter; verticalCenter: parent.top }
            height: 20
            width: Math.max(height, unreadText.implicitWidth + 12)
            radius: height / 2
            color: pane.muted ? Theme.badgeMuted : Theme.accentFill

            Text {
                id: unreadText
                anchors.centerIn: parent
                text: pane.unreadBadge
                color: Theme.accentText
                font.pixelSize: Theme.fontSmall
                font.weight: Font.DemiBold
            }
        }

        MouseArea {
            id: jumpArea
            anchors.fill: parent
            cursorShape: Qt.PointingHandCursor
            onClicked: {
                if (pane.canJumpBack) {
                    pane.jumpBackRequested()
                    return
                }
                if (!pane.atLatest)
                    pane.loadLatestRequested()
                timeline.positionViewAtBeginning()
            }
        }
    }

    // ---------------------------------------------------------------- errors
    // A strip between the messages and the composer. Errors are rare, so it takes space
    // only while it shows; a click dismisses it.
    Rectangle {
        id: errorBar
        property string message: ""
        // A notice (something worked) rather than an error.
        property bool notice: false
        readonly property bool shown: message.length > 0
        anchors { left: parent.left; right: parent.right; bottom: requestBar.visible ? requestBar.top : composer.top }
        height: shown ? errorRow.implicitHeight + 16 : 0
        clip: true
        visible: height > 0
        color: notice ? Theme.field : Theme.dangerSoft
        Behavior on height { NumberAnimation { duration: 120; easing.type: Easing.OutCubic } }
        // Read out when it appears; pressing it dismisses it, like a click.
        Accessible.role: Accessible.AlertMessage
        Accessible.name: errorBar.message
        Accessible.description: qsTr("Click to dismiss")
        Accessible.onPressAction: errorBar.message = ""

        Rectangle {
            anchors { left: parent.left; right: parent.right; top: parent.top }
            height: 1
            color: Theme.divider
        }

        Row {
            id: errorRow
            anchors {
                left: parent.left; leftMargin: timeline.sideMargin
                right: parent.right; rightMargin: timeline.sideMargin
                top: parent.top; topMargin: 8
            }
            spacing: 8

            Rectangle {
                id: errorIcon
                width: 18
                height: 18
                radius: 9
                color: errorBar.notice ? Theme.accent : Theme.danger

                Text {
                    anchors.centerIn: parent
                    text: errorBar.notice ? Theme.icon.check : Theme.icon.alert
                    font.family: Theme.iconFont
                    color: Theme.dark ? Theme.backdrop : "white"
                    font.pixelSize: Theme.fontSmall
                    font.weight: Font.Bold
                }
            }

            Text {
                id: errorText
                width: errorRow.width - errorIcon.width - closeText.width - 2 * errorRow.spacing
                text: errorBar.message
                color: Theme.text
                wrapMode: Text.Wrap
                maximumLineCount: 3
                elide: Text.ElideRight
                textFormat: Text.PlainText
                font.pixelSize: Theme.fontBody
            }

            Text {
                id: closeText
                text: Theme.icon.close
                font.family: Theme.iconFont
                color: Theme.secondary
                font.pixelSize: Theme.fontBody
            }
        }

        MouseArea {
            anchors.fill: parent
            cursorShape: Qt.PointingHandCursor
            onClicked: errorBar.message = ""
        }

        Timer {
            id: errorTimer
            interval: 5000
            onTriggered: errorBar.message = ""
        }
    }

    RequestBar {
        id: requestBar
        visible: pane.open && pane.gate !== ""
        anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
        height: visible ? implicitHeight : 0
        gate: pane.gate
        name: pane.title
        onAcceptRequested: pane.acceptRequested(pane.account, pane.chatId)
        onBlockRequested: chatActionDialog.ask("block")
        onUnblockRequested: chatActionDialog.ask("unblock")
        onDeleteRequested: chatActionDialog.ask("delete")
        onRelinkRequested: pane.relinkRequested()
    }

    // Block, Unblock and Delete ask first: each reaches our other devices, and Delete
    // can't be undone (Signal Desktop asks for all three).
    Dialog {
        id: chatActionDialog
        property string action: ""
        property string account: ""
        property string chat: ""
        property string name: ""
        function ask(what) {
            action = what
            account = pane.account
            chat = pane.chatId
            name = pane.title
            open()
        }
        anchors.centerIn: parent
        modal: true
        width: 440
        padding: 20
        topPadding: 8
        title: action === "block" ? qsTr("Block %1?").arg(name)
            : action === "unblock" ? qsTr("Unblock %1?").arg(name)
            : qsTr("Delete this chat?")
        background: Rectangle {
            color: Theme.header
            radius: 8
            border.color: Theme.divider
        }
        Label {
            width: chatActionDialog.availableWidth
            wrapMode: Text.Wrap
            color: Theme.text
            font.pixelSize: Theme.fontBody
            text: chatActionDialog.action === "block"
                ? qsTr("They won't be able to message or call you. Your other devices block them too.")
                : chatActionDialog.action === "unblock"
                ? qsTr("They can message and call you again, and the chat counts as accepted: they see when you've read their messages.")
                : qsTr("The chat and its messages go from all your devices. %1 isn't told.").arg(chatActionDialog.name)
        }
        footer: DialogButtonBox {
            Button {
                text: qsTr("Cancel")
                DialogButtonBox.buttonRole: DialogButtonBox.RejectRole
            }
            Button {
                text: chatActionDialog.action === "block" ? qsTr("Block")
                    : chatActionDialog.action === "unblock" ? qsTr("Unblock") : qsTr("Delete")
                DialogButtonBox.buttonRole: DialogButtonBox.AcceptRole
                onClicked: {
                    const d = chatActionDialog
                    if (d.action === "block")
                        pane.blockRequested(d.account, d.chat)
                    else if (d.action === "unblock")
                        pane.unblockRequested(d.account, d.chat)
                    else
                        pane.deleteChatRequested(d.account, d.chat)
                }
            }
        }
    }

    Composer {
        id: composer
        visible: pane.open && pane.gate === ""
        // A hidden field must not keep the focus or take Enter (a gate's bar stands in).
        enabled: visible
        anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
        height: visible ? implicitHeight : 0
        onDraftEdited: (text, cursor) => pane.draftEdited(text, cursor)
        editingText: pane.editingText
        onScheduleRequested: (text) => {
            // Picked files can go alone: the text is their caption (#39).
            if (text.trim().length === 0 && pane.pickedFiles.length === 0) {
                pane.showError(qsTr("Type the message, or pick files, to schedule first."))
                return
            }
            scheduleDialog.openNew(pane.scheduleOptions())
        }
        pickedFiles: pane.pickedFiles
        onAttachRequested: pane.attachRequested()
        onFileRemoved: (index) => pane.fileRemoved(index)
        pickedOnce: pane.pickedOnce
        pickedOnceAllowed: pane.pickedOnceAllowed
        onViewOnceToggled: (on) => pane.viewOnceToggled(on)
        editLast: pane.editLast
        mentionsAllowed: pane.kind === "group"
        mentionMatches: pane.mentionMatches
        pickMention: pane.pickMention
        emojiSections: pane.emojiSections
        emojiMatches: pane.emojiMatches
        onEmojiUsed: (emoji) => pane.emojiUsed(emoji)
        voiceAllowed: pane.voiceAllowed
        voiceUrl: pane.voiceUrl
        voiceKeptMs: pane.voiceKeptMs
        startVoice: pane.startVoice
        onVoiceSent: (durationMs) => pane.voiceSent(durationMs)
        onVoiceCancelled: pane.voiceCancelled()
        onVoiceFailed: (message) => pane.voiceFailed(message)
        onEditCancelled: pane.editCancelled()
        replyingName: pane.replyingName
        replyingText: pane.replyingText
        onReplyCancelled: pane.replyCancelled()
        // After a send, show the bottom, where the message appears.
        send: function (text) {
            const taken = pane.send(text)
            if (taken)
                Qt.callLater(timeline.positionViewAtBeginning)
            return taken
        }
    }

    ScheduleDialog {
        id: scheduleDialog
        submit: function (text, date, hour, minute) {
            if (scheduleDialog.editing)
                return pane.editScheduled(scheduleDialog.key, text, date, hour, minute)
            const taken = pane.scheduleSend(composer.text, date, hour, minute)
            if (taken)
                composer.clear()
            return taken
        }
    }

    // Files dropped anywhere on an open chat are picked for the next send.
    DropArea {
        anchors.fill: parent
        enabled: pane.open
        onEntered: (drag) => { drag.accepted = drag.hasUrls }
        onDropped: (drop) => {
            if (!drop.hasUrls)
                return
            pane.filesDropped(drop.urls.map(u => u.toString()).join("\n"))
            drop.acceptProposedAction()
            composer.focusField()
        }
        Rectangle {
            anchors.fill: parent
            visible: parent.containsDrag
            color: Qt.alpha(Theme.accent, 0.12)
            border.color: Theme.accent
            border.width: 2
            Text {
                anchors.centerIn: parent
                text: qsTr("Drop files to send them")
                color: Theme.accent
                font.pixelSize: Theme.fontTitle
            }
        }
    }

    // Reacting with an emoji that isn't among the menu's six: one pick, then it closes.
    EmojiPicker {
        id: reactPicker
        property string key: ""
        x: Math.round((pane.width - width) / 2)
        y: Math.round((pane.height - height) / 2)
        loadSections: pane.emojiSections
        findEmoji: pane.emojiMatches
        onPicked: (emoji) => {
            pane.react(reactPicker.key, emoji)
            pane.emojiUsed(emoji)
            reactPicker.close()
        }
        onClosed: composer.focusField()
    }

    MessageMenu {
        id: messageMenu
        onReactRequested: (key, emoji) => pane.react(key, emoji)
        onMoreReactionsRequested: (key) => pane.openReactPicker(key)
        onReplyRequested: (key) => pane.reply(key)
        onForwardRequested: (key) => pane.forwardRequested(key)
        onCopyRequested: (key) => {
            const text = pane.messageText(key)
            if (text.length === 0)
                return
            clipboard.text = text
            clipboard.selectAll()
            clipboard.copy()
            clipboard.text = ""
        }
        onEditRequested: (key) => composer.beginEdit(pane.startEdit(key))
        onDeleteRequested: (key) => {
            deleteDialog.key = key
            deleteDialog.forEveryone = pane.actions(key).delete_for_everyone === true
            deleteDialog.open()
        }
    }

    // QML has no clipboard API: a hidden field copies for the menu's Copy text.
    TextEdit {
        id: clipboard
        visible: false
        textFormat: TextEdit.PlainText
    }

    // Delete…: for me, or for everyone when Signal still allows it (Signal Desktop's
    // dialog has the same two choices).
    Dialog {
        id: deleteDialog
        property string key: ""
        property bool forEveryone: false
        anchors.centerIn: parent
        modal: true
        width: 440
        padding: 20
        topPadding: 8
        title: qsTr("Delete message?")
        background: Rectangle {
            color: Theme.header
            radius: 8
            border.color: Theme.divider
        }
        Label {
            width: deleteDialog.availableWidth
            wrapMode: Text.Wrap
            color: Theme.text
            font.pixelSize: Theme.fontBody
            text: deleteDialog.forEveryone
                ? qsTr("Delete it only on your devices, or for everyone in this chat.")
                : qsTr("It goes from your devices. The others in the chat still have it.")
        }
        footer: DialogButtonBox {
            Button {
                text: qsTr("Cancel")
                DialogButtonBox.buttonRole: DialogButtonBox.RejectRole
            }
            Button {
                text: qsTr("Delete for me")
                DialogButtonBox.buttonRole: DialogButtonBox.AcceptRole
                onClicked: pane.deleteRequested(deleteDialog.key, false)
            }
            Button {
                visible: deleteDialog.forEveryone
                text: qsTr("Delete for everyone")
                DialogButtonBox.buttonRole: DialogButtonBox.AcceptRole
                onClicked: pane.deleteRequested(deleteDialog.key, true)
            }
        }
    }

    // A new chat: start at the bottom with an empty field, ready to type. An error
    // belongs to the chat it happened in, so switching chats closes it.
    onChatIdChanged: {
        // The hub closed the find when the chat changed.
        if (findBar.visible) {
            findBar.visible = false
            findField.clear()
        }
        errorTimer.stop()
        errorBar.message = ""
        timeline.stick = true
        timeline.pendingRestore = null
        timeline.pendingJump = -1
        pane.flashKey = ""
        scheduleDialog.close()
        messageMenu.close()
        deleteDialog.close()
        composer.clear()
        chatActionDialog.close()
        // Later: when the first chat opens, `open` and the composer's `visible` still read
        // false here, and a hidden field can't take the focus (#187 QA: the keys went to
        // the chat search after a click on a chat).
        if (chatId.length > 0)
            Qt.callLater(composer.focusField)
    }

    // ---------------------------------------------------------------- no chat open
    Rectangle {
        visible: !pane.open && pane.haveChats
        anchors.centerIn: parent
        width: hint.implicitWidth + 24
        height: hint.implicitHeight + 10
        radius: height / 2
        color: Theme.dayPill

        Text {
            id: hint
            anchors.centerIn: parent
            text: qsTr("Select a chat to start messaging")
            color: Theme.dark ? Theme.text : "#3d4650"
            font.pixelSize: Theme.fontBody
        }
    }
}
