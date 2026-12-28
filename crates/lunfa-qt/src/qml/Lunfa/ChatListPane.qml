// The left pane: app header and the chat list.
//
// Delegates read only their model roles and this pane's properties, never `hub`: the
// pane reports clicks with `chatActivated` and Main.qml calls the hub.
import QtQuick
import QtQuick.Controls.Fusion

Rectangle {
    id: pane

    required property var model
    property string currentChatId: ""
    property string server: ""
    property bool demo: false
    property string emptyText: ""
    // The history import banner (HistoryBanner.qml).
    property string historyKind: ""
    property string historyText: ""
    property real historyProgress: -1
    signal historyDismissed()

    // "", "offline", "connecting", "catching_up", "unlinked" or "failed" (hub.rs,
    // connection).
    property string connection: ""
    // Why the connection line says "failed".
    property string connectionDetail: ""
    signal retryRequested()
    // "unlinked": the header's Link again (#50).
    signal relinkRequested()
    // Shown only once it has lasted a moment, so a quick connect stays calm (SPEC.md,
    // The Telegram feel).
    property string shownConnection: ""
    onConnectionChanged: {
        if (pane.connection.length === 0) {
            connectionDelay.stop()
            pane.shownConnection = ""
        } else if (pane.shownConnection.length > 0 || pane.connection === "failed" || pane.connection === "unlinked") {
            pane.shownConnection = pane.connection
        } else {
            connectionDelay.restart()
        }
    }
    Timer {
        id: connectionDelay
        interval: 1000
        onTriggered: pane.shownConnection = pane.connection
    }

    // The search text, from the hub (type-to-search, #41).
    property string filterText: ""
    signal filterEdited(string text)
    // Enter in the search field: open the first match.
    signal filterAccepted()

    // Message search (#42): the hits under the chats (SearchResults.qml). The pane asks
    // `searchRequested` a moment after the typing stops, and for the next page at the end.
    property var searchHits: []
    property string searchState: ""
    property bool searchMore: false
    property string searchKind: ""
    signal searchRequested(string text, string kind)
    signal searchMoreRequested()
    signal searchHitOpened(int index)
    // Its filters (SearchResults.qml): the hub keeps them, the pane draws and asks.
    property string searchSender: ""
    property string searchDates: ""
    property var searchPeople: function (text) { return [] }
    signal searchSenderPicked(string chat)
    signal searchDatesPicked(string range)
    signal searchFiltersCleared()
    property var searchAccounts: []
    property string searchAccount: ""
    signal searchAccountPicked(string account)
    onFilterTextChanged: searchDelay.restart()
    Timer {
        id: searchDelay
        interval: 200
        onTriggered: pane.searchRequested(pane.filterText, pane.searchKind)
    }
    onSearchKindChanged: pane.searchRequested(pane.filterText, pane.searchKind)

    // Type-to-search: focus the field and put the first key typed in it.
    function startSearch(text) {
        search.forceActiveFocus()
        if (text.length > 0) {
            search.insert(search.cursorPosition, text)
            pane.filterEdited(search.text)
        }
    }
    // Esc: clears the search if there is one. Returns whether it did.
    function clearSearch() {
        if (search.text.length === 0 && !search.activeFocus && pane.searchKind === ""
                && pane.searchSender === "" && pane.searchDates === "" && pane.searchAccount === "")
            return false
        search.clear()
        search.focus = false
        pane.searchKind = ""
        pane.searchFiltersCleared()
        pane.filterEdited("")
        return true
    }

    signal chatActivated(string chatId)
    // The mouse came over the chat list or left it: rows hold still meanwhile (#41).
    signal listHovered(bool hovered)
    // ⋮ → Settings.
    signal settingsRequested()
    signal newChatRequested()
    signal telegramImportRequested()
    signal backupImportRequested()
    signal backupMakeRequested()
    signal quitRequested()
    signal addAccountRequested()

    color: Theme.sidebar

    Item {
        id: header
        anchors { left: parent.left; right: parent.right; top: parent.top }
        height: Theme.headerHeight

        Row {
            anchors { left: parent.left; leftMargin: 16; verticalCenter: parent.verticalCenter }
            spacing: 8

            BusyIndicator {
                anchors.verticalCenter: parent.verticalCenter
                visible: pane.shownConnection.length > 0 && pane.shownConnection !== "failed"
                    && pane.shownConnection !== "unlinked"
                running: visible
                width: 18; height: 18
            }

            // While connecting, the header says so instead of the app's name, as
            // Telegram Desktop does.
            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: pane.shownConnection === "connecting" ? qsTr("Connecting…")
                    : pane.shownConnection === "catching_up" ? qsTr("Updating…")
                    : pane.shownConnection === "offline" ? qsTr("Waiting for network…")
                    : pane.shownConnection === "failed" ? qsTr("Not connected")
                    : pane.shownConnection === "unlinked" ? qsTr("Unlinked")
                    : "Lunfa"
                color: pane.shownConnection === "failed" || pane.shownConnection === "unlinked" ? Theme.danger
                    : pane.shownConnection.length > 0 ? Theme.secondary : Theme.text
                font.pixelSize: pane.shownConnection.length > 0 ? 14 : 18
                font.weight: Font.DemiBold
                Accessible.role: Accessible.StaticText

                // Why it isn't connected, in the core's words.
                HoverHandler { id: connectionHover }
                ToolTip.visible: connectionHover.hovered && (pane.shownConnection === "unlinked"
                    || (pane.connectionDetail.length > 0 && pane.shownConnection === "failed"))
                ToolTip.delay: 400
                ToolTip.text: pane.shownConnection === "unlinked"
                    ? qsTr("Your phone unlinked this computer, or Signal did. Messages don't arrive or send here until you link it again. The chats you have stay readable.")
                    : pane.connectionDetail
            }

            // Startup stopped after the chats showed (connecting failed): try again. A
            // link, not a button, so the header keeps room for the badges.
            Text {
                anchors.verticalCenter: parent.verticalCenter
                visible: pane.shownConnection === "failed"
                text: qsTr("Retry")
                color: Theme.accent
                font.pixelSize: Theme.fontBody
                font.underline: retryArea.containsMouse
                Accessible.role: Accessible.Button
                Accessible.name: text
                Accessible.onPressAction: pane.retryRequested()

                MouseArea {
                    id: retryArea
                    anchors.fill: parent
                    anchors.margins: -4
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: pane.retryRequested()
                }
            }

            // Unlinked from the phone: link again (#50).
            Text {
                anchors.verticalCenter: parent.verticalCenter
                visible: pane.shownConnection === "unlinked"
                text: qsTr("Link again")
                color: Theme.accent
                font.pixelSize: Theme.fontBody
                font.underline: relinkArea.containsMouse
                Accessible.role: Accessible.Button
                Accessible.name: text
                Accessible.onPressAction: pane.relinkRequested()

                MouseArea {
                    id: relinkArea
                    anchors.fill: parent
                    anchors.margins: -4
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: pane.relinkRequested()
                }
            }

            // Staging is Signal's test environment: say so loudly, so a test account is
            // never mistaken for a real one.
            Badge {
                anchors.verticalCenter: parent.verticalCenter
                visible: pane.server === "staging"
                color: Theme.staging
                text: qsTr("STAGING")
            }

            // Demo data is fake: never let it pass for a real account.
            Badge {
                anchors.verticalCenter: parent.verticalCenter
                visible: pane.demo
                color: Theme.badgeMuted
                text: qsTr("DEMO")
            }
        }

        // New chat (the bundled pencil icon): start a chat with a contact.
        ToolButton {
            id: newChatButton
            anchors { right: menuButton.left; verticalCenter: parent.verticalCenter }
            text: Theme.icon.newChat
            font.family: Theme.iconFont
            font.pixelSize: 18
            Accessible.name: qsTr("New chat")
            ToolTip.visible: hovered
            ToolTip.delay: 600
            ToolTip.text: qsTr("New chat")
            onClicked: pane.newChatRequested()
        }

        // The app menu: a stock button and menu, in the platform's style (docs/design.md).
        ToolButton {
            id: menuButton
            anchors { right: parent.right; rightMargin: 8; verticalCenter: parent.verticalCenter }
            text: Theme.icon.menu
            font.family: Theme.iconFont
            font.pixelSize: 18
            Accessible.name: qsTr("Menu")
            ToolTip.visible: hovered
            ToolTip.delay: 600
            ToolTip.text: qsTr("Menu")
            onClicked: appMenu.open()

            Menu {
                id: appMenu
                x: menuButton.width - width
                y: menuButton.height

                MenuItem {
                    text: qsTr("New chat…")
                    onTriggered: pane.newChatRequested()
                }
                MenuItem {
                    text: qsTr("Add account…")
                    onTriggered: pane.addAccountRequested()
                }
                MenuItem {
                    text: qsTr("Import Signal backup…")
                    onTriggered: pane.backupImportRequested()
                }
                MenuItem {
                    text: qsTr("Make Signal backup…")
                    onTriggered: pane.backupMakeRequested()
                }
                MenuItem {
                    text: qsTr("Import from Telegram…")
                    onTriggered: pane.telegramImportRequested()
                }
                MenuItem {
                    text: qsTr("Settings")
                    onTriggered: pane.settingsRequested()
                }
                MenuSeparator {}
                MenuItem {
                    text: qsTr("Quit")
                    onTriggered: pane.quitRequested()
                }
            }
        }
    }

    // A shown chat other than `chatId`, or "" (screenshot runs use it to switch chats).
    function otherChatId(chatId) {
        for (let i = 0; i < list.count; ++i) {
            const item = list.itemAtIndex(i)
            if (item !== null && item.key !== chatId)
                return item.key
        }
        return ""
    }

    TextField {
        id: search
        anchors { left: parent.left; right: parent.right; top: header.bottom; leftMargin: 10; rightMargin: 10 }
        placeholderText: qsTr("Search")
        selectByMouse: true
        height: 32
        leftPadding: 12
        rightPadding: 12
        color: Theme.text
        font.pixelSize: Theme.fontBody
        background: Rectangle {
            radius: 16
            color: Theme.field
            border.color: search.activeFocus ? Theme.accent : "transparent"
        }
        text: pane.filterText
        onTextEdited: pane.filterEdited(text)
        onAccepted: pane.filterAccepted()
        Keys.onEscapePressed: (event) => {
            pane.clearSearch()
            event.accepted = true
        }
        Accessible.name: qsTr("Search chats")
    }

    HistoryBanner {
        id: historyBanner
        anchors { left: parent.left; right: parent.right; top: search.bottom; topMargin: historyBanner.shown ? 6 : 0; rightMargin: 1 }
        kind: pane.historyKind
        text: pane.historyText
        progress: pane.historyProgress
        onDismissed: pane.historyDismissed()
    }

    ListView {
        id: list
        anchors { left: parent.left; right: parent.right; top: historyBanner.bottom; topMargin: 6; bottom: parent.bottom }
        clip: true
        model: pane.model
        reuseItems: true
        boundsBehavior: Flickable.StopAtBounds
        ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }

        HoverHandler {
            onHoveredChanged: pane.listHovered(hovered)
        }
        // A chat taking its new place slides there.
        move: Transition { NumberAnimation { properties: "y"; duration: 160; easing.type: Easing.OutCubic } }
        displaced: Transition { NumberAnimation { properties: "y"; duration: 160; easing.type: Easing.OutCubic } }

        // Keyboard: Tab reaches the list, Up/Down move through it, Enter opens a chat.
        activeFocusOnTab: true
        keyNavigationEnabled: true
        highlightFollowsCurrentItem: true
        currentIndex: -1
        onActiveFocusChanged: if (activeFocus && currentIndex < 0 && count > 0) currentIndex = 0
        Keys.onReturnPressed: if (currentItem) pane.chatActivated(currentItem.key)
        Keys.onEnterPressed: if (currentItem) pane.chatActivated(currentItem.key)
        Keys.onSpacePressed: if (currentItem) pane.chatActivated(currentItem.key)
        Accessible.role: Accessible.List
        Accessible.name: qsTr("Chats")

        // The keyboard's place in the list, only while the list has the focus.
        highlight: Item {
            z: 2
            FocusRing { ringRadius: 0; anchors.margins: 1; visible: list.activeFocus }
        }

        delegate: ChatDelegate {
            width: ListView.view.width
            selected: key === pane.currentChatId
            onActivated: pane.chatActivated(key)
        }

        footer: SearchResults {
            width: list.width
            hits: pane.searchHits
            state_: pane.searchState
            more: pane.searchMore
            kind: pane.searchKind
            onKindPicked: (kind) => pane.searchKind = kind
            sender: pane.searchSender
            dates: pane.searchDates
            peopleFor: pane.searchPeople
            onSenderPicked: (chat) => pane.searchSenderPicked(chat)
            onDatesPicked: (range) => pane.searchDatesPicked(range)
            accounts: pane.searchAccounts
            account: pane.searchAccount
            onAccountPicked: (account) => pane.searchAccountPicked(account)
            onHitOpened: (index) => pane.searchHitOpened(index)
        }
        // With a filter every change resets the model (chats.rs), and a reset puts the
        // view back at the top. While message hits show under the chats, keep the place
        // in them: opening a hit marks its chat read, which is such a change.
        property real keptY: -1
        Connections {
            target: list.model
            function onModelAboutToBeReset() {
                list.keptY = pane.searchState !== "" ? list.contentY : -1
            }
            function onModelReset() {
                if (list.keptY >= 0)
                    Qt.callLater(list.restoreY)
            }
        }
        function restoreY() {
            if (keptY < 0)
                return
            forceLayout()
            contentY = Math.min(keptY, Math.max(originY, originY + contentHeight - height))
            keptY = -1
        }
        // The end of the hits: the next page.
        onAtYEndChanged: if (atYEnd && pane.searchMore) pane.searchMoreRequested()
    }

    Text {
        anchors.centerIn: list
        width: list.width - 48
        visible: list.count === 0 && pane.searchState === ""
            && (pane.emptyText.length > 0 || pane.filterText.length > 0)
        text: pane.filterText.length > 0 ? qsTr("No chat called “%1”").arg(pane.filterText) : pane.emptyText
        color: Theme.secondary
        horizontalAlignment: Text.AlignHCenter
        wrapMode: Text.Wrap
        font.pixelSize: Theme.fontBody
    }

    Rectangle {
        anchors { right: parent.right; top: parent.top; bottom: parent.bottom }
        width: 1
        color: Theme.divider
    }
}
