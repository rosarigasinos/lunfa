// The right pane: the open chat's header, its messages and the composer.
//
// The message model is newest first and the view draws bottom to top: new messages go in
// at row 0 (the bottom) and older pages are appended (the top), so loading history never
// moves what is on screen. Delegates read only their roles; the pane asks for more with
// signals and Main.qml calls the hub.
import QtQuick
import QtQuick.Controls.Fusion

Rectangle {
    id: pane

    required property var model
    property string chatId: ""
    property string title: ""
    property string kind: ""
    property string initials: ""
    property int tint: 0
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

    // A message request ("request") or a blocked chat ("blocked"): a bar with what to do
    // stands in for the composer (hub.rs, currentChatGate; #208).
    property string gate: ""
    // The account whose chat this is (hub.rs, currentAccount): the actions name it and the
    // chat as they were when the person chose, whatever shows by then.
    property string account: ""
    signal acceptRequested(string account, string chat)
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
    signal editCancelled()
    // Esc: stops editing if it is. Returns whether it was.
    function cancelEdit() {
        if (pane.editingText.length === 0)
            return false
        composer.stopEditing()
        pane.editCancelled()
        return true
    }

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

        Column {
            anchors { left: headerAvatar.right; leftMargin: 10; right: parent.right; rightMargin: 14; verticalCenter: parent.verticalCenter }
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
                text: pane.kind === "group" ? qsTr("Group") : ""
                color: Theme.secondary
                font.pixelSize: Theme.fontSmall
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
            text: "⌄"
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
                    text: errorBar.notice ? "✓" : "!"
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
                text: "✕"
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
        anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
        height: visible ? implicitHeight : 0
        onDraftEdited: (text, cursor) => pane.draftEdited(text, cursor)
        editingText: pane.editingText
        editLast: pane.editLast
        onEditCancelled: pane.editCancelled()
        // After a send, show the bottom, where the message appears.
        send: function (text) {
            const taken = pane.send(text)
            if (taken)
                Qt.callLater(timeline.positionViewAtBeginning)
            return taken
        }
    }

    // A new chat: start at the bottom with an empty field, ready to type. An error
    // belongs to the chat it happened in, so switching chats closes it.
    onChatIdChanged: {
        errorTimer.stop()
        errorBar.message = ""
        timeline.stick = true
        timeline.pendingRestore = null
        timeline.pendingJump = -1
        pane.flashKey = ""
        composer.clear()
        chatActionDialog.close()
        if (pane.open)
            composer.focusField()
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
