// QML draws, Rust thinks: everything shown here comes from `hub`, `chats` and `messages`
// (crates/lunfa-qt/src/hub.rs, models.rs), and every action calls a hub slot that sends a
// core Command. Only this file talks to the hub; the panes get plain properties.
import QtCore
import QtQuick
import QtQuick.Controls.Fusion
import QtQuick.Dialogs
import Qt.labs.platform as Platform

ApplicationWindow {
    id: window

    required property var hub
    required property var chats
    required property var messages
    // `lunfa --screenshot <path>`: save one frame there and quit, after the mode's steps
    // (ScreenshotRun.qml; main.rs, screenshot_mode). Empty path: a normal run.
    required property string screenshotPath
    required property int screenshotDelay
    required property string screenshotMode
    required property string screenshotArg
    // LUNFA_COLOR_SCHEME: "light", "dark", or "" to follow the system.
    required property string colorScheme
    // The platform can show a tray icon (main.rs, tray_available).
    required property bool trayAvailable
    // Starting Lunfa again shows this window (Linux; main.rs, activation_name).
    required property bool reopenable
    // `lunfa --hidden`: start in the background, for autostart.
    required property bool startHidden

    // Closing the window keeps Lunfa running where the window can come back: from the
    // tray, or by starting Lunfa again (hub/background.rs).
    readonly property bool canHide: (trayLoader.active || window.reopenable)
        && Qt.platform.pluginName !== "offscreen"
    // Qt 6 closes every window before it quits, and a refused close cancels the quit:
    // Quit lets this one close.
    property bool quitting: false
    onClosing: (close) => {
        if (!window.quitting && window.hub.keepRunning && window.canHide) {
            close.accepted = false
            window.hide()
        }
    }
    function quit() {
        window.quitting = true
        Qt.quit()
    }

    width: 1040
    height: 700
    minimumWidth: 640
    minimumHeight: 420
    visible: !(window.startHidden && window.canHide)
    title: window.hub.server === "staging" ? "Lunfa (STAGING)" : "Lunfa"
    color: Theme.backdrop

    Binding { target: Theme; property: "colorScheme"; value: window.colorScheme }

    // The few stock controls (text field, scroll bars, spinner) take their colours from
    // the theme too, so they match in light and dark.
    palette.window: Theme.backdrop
    palette.base: Theme.field
    palette.button: Theme.header
    palette.highlight: Theme.accentFill
    palette.highlightedText: Theme.accentText
    palette.placeholderText: Theme.secondary
    palette.mid: Theme.divider
    palette.dark: Theme.secondary
    // Text colours are set per group: a plain `palette.text` sets disabled controls too,
    // and setting it again (when the scheme changes) would undo a disabled colour.
    palette.active.windowText: Theme.text
    palette.inactive.windowText: Theme.text
    palette.disabled.windowText: Theme.secondary
    palette.active.text: Theme.text
    palette.inactive.text: Theme.text
    palette.disabled.text: Theme.secondary
    palette.active.buttonText: Theme.text
    palette.inactive.buttonText: Theme.text
    palette.disabled.buttonText: Theme.secondary

    // The open chat's newest messages are on screen in the active window. The hub
    // decides what to mark read from this (hub.rs, setViewing).
    readonly property bool viewingChat: window.active && conversation.atBottom
    onViewingChatChanged: window.hub.setViewing(window.viewingChat)

    Component.onCompleted: {
        window.hub.refresh()
        window.hub.setViewing(window.viewingChat)
    }

    // The page and, over it, the lock screen: what a screenshot saves (ScreenshotRun.qml).
    Item {
        id: frame
        anchors.fill: parent

        // Use of the window, for auto-lock: the pointer moving or pressing anywhere.
        // Passive, so every item still gets its events.
        HoverHandler { onPointChanged: window.noteUse() }
        PointHandler { onActiveChanged: window.noteUse() }

        Item {
            id: page
            anchors.fill: parent
            focus: true
            // The app lock covers everything (#44): not drawn at all, so nothing shows through.
            visible: window.hub.lockCover === ""

            // Type-to-search: a printable key that no field took goes to the chat search.
            Keys.onPressed: (event) => {
                if (event.text.length === 1 && event.text >= " " && event.text !== "?"
                        && !(event.modifiers & (Qt.ControlModifier | Qt.AltModifier | Qt.MetaModifier))) {
                    chatList.startSearch(event.text)
                    event.accepted = true
                }
            }

            // Two or more linked accounts: a rail to switch between them (#43).
            AccountRail {
                id: accountRail
                readonly property var parsed: JSON.parse(window.hub.accountList)
                visible: parsed.length > 1
                anchors { left: parent.left; top: parent.top; bottom: parent.bottom }
                width: visible ? 64 : 0
                accounts: parsed
                onAccountPicked: (accountId) => window.hub.switchAccount(accountId)
                onRetryRequested: window.hub.retryStartup()
                onAddRequested: window.beginLink(false)
            }

            ChatListPane {
                id: chatList
                anchors { left: accountRail.right; top: parent.top; bottom: parent.bottom }
                width: Theme.listWidth
                model: window.chats
                currentChatId: window.hub.currentChatId
                server: window.hub.server
                demo: window.hub.backend.startsWith("demo")
                emptyText: window.hub.accounts === "none linked"
                    ? qsTr("No Signal account is linked yet. Link one with:\nlunfa-cli link")
                    : (window.hub.chatCount === 0 && window.hub.accounts !== "…" ? qsTr("No chats yet") : "")
                connection: window.hub.connection
                historyKind: window.hub.historyKind
                historyText: window.hub.historyText
                historyProgress: window.hub.historyProgress
                onHistoryDismissed: window.hub.dismissHistory()
                connectionDetail: window.hub.startupErrors.length > 0 ? window.hub.startupErrors[0] : ""
                onRetryRequested: window.hub.retryStartup()
                onRelinkRequested: window.beginLink(true)
                onChatActivated: (chatId) => window.hub.openChat(chatId)
                filterText: window.hub.chatFilter
                onFilterEdited: (text) => window.hub.setChatFilter(text)
                onListHovered: (hovered) => window.hub.setChatListHovered(hovered)
                onFilterAccepted: window.hub.openFirstMatch()
                searchHits: JSON.parse(window.hub.searchHits)
                searchState: window.hub.searchState
                searchMore: window.hub.searchMore
                onSearchRequested: (text, kind) => window.hub.searchMessages(text, kind)
                onSearchMoreRequested: window.hub.searchMoreHits()
                onSearchHitOpened: (index) => window.hub.openSearchHit(index)
                searchSender: window.hub.searchSender
                searchDates: window.hub.searchDates
                searchPeople: (text) => JSON.parse(window.hub.searchPeople(text))
                onSearchSenderPicked: (chat) => window.hub.setSearchSender(chat)
                onSearchDatesPicked: (range) => window.hub.setSearchDates(range)
                onSearchFiltersCleared: window.hub.clearSearchFilters()
                searchAccounts: accountRail.parsed
                searchAccount: window.hub.searchAccount
                onSearchAccountPicked: (account) => window.hub.setSearchAccount(account)
                onSettingsRequested: settingsScreen.open()
                onNewChatRequested: newChatDialog.begin()
                onTelegramImportRequested: window.openTelegramImport()
                onBackupImportRequested: window.openBackupImport()
                onBackupMakeRequested: window.openBackupMake()
                onQuitRequested: window.quit()
                onAddAccountRequested: window.beginLink(false)
            }

            ConversationPane {
                id: conversation
                anchors { left: chatList.right; right: parent.right; top: parent.top; bottom: parent.bottom }
                model: window.messages
                chatId: window.hub.currentChatId
                uploads: JSON.parse(window.hub.uploadProgress)
                gifs: JSON.parse(window.hub.gifUrls)
                title: window.hub.currentChatTitle
                kind: window.hub.currentChatKind
                initials: window.hub.currentChatInitials
                tint: window.hub.currentChatTint
                typing: window.hub.currentChatTyping
                unreadBadge: window.hub.currentChatBadge
                muted: window.hub.currentChatMuted
                findKeys: window.keysFor("find_in_chat").join(", ")
                findState: window.hub.findState
                findPosition: window.hub.findPosition
                findOlder: window.hub.findOlder
                findNewer: window.hub.findNewer
                findKey: window.hub.findKey
                findStyled: function (key) { return window.hub.findStyled(key) }
                onFindRequested: (query) => window.hub.findInChat(query)
                onFindStepped: (older) => window.hub.findStep(older)
                onFindClosed: window.hub.closeFind()
                timer: window.hub.currentChatTimer
                timerText: window.hub.currentChatTimerText
                timerChoices: window.hub.timerChoices()
                onTimerChosen: (seconds) => window.hub.setChatTimer(seconds)
                receipts: window.hub.currentChatReceipts
                onReceiptsToggled: (on) => window.hub.setChatReceipts(on)
                gate: window.hub.currentChatGate
                account: window.hub.currentAccount
                onAcceptRequested: (account, chat) => window.hub.acceptChat(account, chat)
                onRelinkRequested: window.beginLink(true)
                onBlockRequested: (account, chat) => window.hub.blockChat(account, chat)
                onUnblockRequested: (account, chat) => window.hub.unblockChat(account, chat)
                onDeleteChatRequested: (account, chat) => window.hub.deleteChat(account, chat)
                hasOlder: window.hub.hasOlder
                loadingOlder: window.hub.loadingOlder
                atLatest: window.hub.atLatest
                haveChats: window.hub.chatCount > 0
                send: function (text) { return window.hub.sendText(text) }
                onLoadOlderRequested: window.hub.loadOlder()
                onLoadLatestRequested: window.hub.loadLatest()
                onLoadNewerRequested: window.hub.loadNewer()
                // Scrolled for the person (a restore, the unread line): what's on screen may
                // now include the newest without viewingChat changing, so report it again.
                onPlaced: window.hub.setViewing(window.viewingChat)
                onJumpRequested: (key, from) => window.hub.jumpToQuote(key, from)
                canJumpBack: window.hub.canJumpBack
                onJumpBackRequested: window.hub.jumpBack()
                editingText: window.hub.editingText
                scheduled: JSON.parse(window.hub.chatScheduled)
                scheduledAttention: window.hub.chatScheduledAttention
                scheduleOptions: function () { return JSON.parse(window.hub.scheduleOptions()) }
                scheduleSend: function (text, date, hour, minute) { return window.hub.scheduleSend(text, date, hour, minute) }
                scheduledFields: function (key) { return JSON.parse(window.hub.scheduledFields(key)) }
                editScheduled: function (key, text, date, hour, minute) { return window.hub.editScheduled(key, text, date, hour, minute) }
                onSendScheduledNow: (key) => window.hub.sendScheduledNow(key)
                onCancelScheduled: (key) => window.hub.cancelScheduled(key)
                pickedFiles: JSON.parse(window.hub.pickedFiles)
                onAttachRequested: attachDialog.open()
                pickedOnce: window.hub.pickedOnce
                pickedOnceAllowed: window.hub.pickedOnceAllowed
                onViewOnceToggled: (on) => window.hub.setViewOnce(on)
                onFileRemoved: (index) => window.hub.removeFile(index)
                onFilesDropped: (urls) => window.hub.addFiles(urls)
                editLast: function () { return window.hub.editLast() }
                mentionMatches: function (query) { return window.hub.mentionMatches(query) }
                pickMention: function (recipient) { return window.hub.pickMention(recipient) }
                emojiSections: function () { return window.hub.emojiSections() }
                emojiMatches: function (query) { return window.hub.emojiMatches(query) }
                onEmojiUsed: (emoji) => window.hub.emojiUsed(emoji)
                voiceAllowed: window.hub.voiceAllowed
                voiceUrl: window.hub.voiceUrl
                voiceKeptMs: window.hub.voiceKeptMs
                startVoice: function (extension) { window.hub.startVoiceNote(extension) }
                onVoiceSent: (durationMs) => window.hub.sendVoiceNote(durationMs)
                onVoiceCancelled: window.hub.cancelVoiceNote()
                onVoiceFailed: (message) => window.hub.voiceNoteFailed(message)
                onEditCancelled: window.hub.cancelEdit()
                replyingName: window.hub.replyingName
                replyingText: window.hub.replyingText
                onReplyCancelled: window.hub.cancelReply()
                actions: function (key) { return JSON.parse(window.hub.messageActions(key)) }
                messageText: function (key) { return window.hub.messageText(key) }
                startEdit: function (key) { return window.hub.startEdit(key) }
                startReply: function (key) { return window.hub.startReply(key) }
                stepReplyTo: function (older) { return window.hub.stepReply(older) }
                onReactRequested: (key, emoji) => window.hub.react(key, emoji)
                onDeleteRequested: (key, forEveryone) => window.hub.deleteMessage(key, forEveryone)
                onForwardRequested: (key) => window.openForward(key)
                onSafetyNumberRequested: window.hub.showSafetyNumber()
                thumbnail: function (message, attachment) { return window.hub.attachmentThumbnail(message, attachment) }
                problem: function (message, attachment) { return window.hub.attachmentProblem(message, attachment) }
                onRetryRequested: (message, attachment) => window.hub.retryAttachment(message, attachment)
                onPictureOpened: (message, attachment) => window.hub.openPicture(message, attachment)
                onViewOnceRequested: (message) => window.hub.openViewOnce(message)
                onSendRetryRequested: (key) => window.hub.retrySend(key)
                onSaveRequested: (message, attachment) => saveDialog.ask(message, attachment)
                voiceKey: window.hub.voiceKey
                voiceState: window.hub.voiceState
                voiceProgress: window.hub.voiceProgress
                voiceTime: window.hub.voiceTime
                voiceDuration: function (message, attachment) { return window.hub.voiceDuration(message, attachment) }
                onVoiceToggled: (message, attachment) => window.hub.toggleVoice(message, attachment)
                onVideoOpened: (message, attachment) => window.hub.openVideo(message, attachment)
                onGifShown: (message, attachment) => window.hub.showGif(message, attachment)
                onGifHidden: (message, attachment) => window.hub.hideGif(message, attachment)
                onDraftEdited: (text, cursor) => window.hub.setDraft(text, cursor)
                onScrollAnchorChanged: (key, offset) => window.hub.setScrollAnchor(key, offset)
            }

            ShortcutsSheet {
                id: shortcutsSheet
                ids: window.hub.shortcutIds
                labels: window.hub.shortcutLabels
                keys: window.hub.shortcutKeys
            }

            PictureViewer {
                id: viewer
                anchors.fill: parent
                z: 10
                open: window.hub.viewerOpen
                source: window.hub.viewerSource
                preview: window.hub.viewerPreview
                problem: window.hub.viewerProblem
                pictureWidth: window.hub.viewerWidth
                pictureHeight: window.hub.viewerHeight
                placeholder: window.hub.viewerColor
                once: window.hub.viewerOnce
                onCloseRequested: window.hub.closeViewer()
                onOpenChanged: if (open) forceActiveFocus()
                onSaveRequested: {
                    const keys = window.hub.viewerKeys()
                    if (keys.length === 2)
                        saveDialog.ask(keys[0], keys[1])
                }
            }

            // A video (#237). Loaded only when one opens, so a Qt without Qt Multimedia
            // loses the video viewer, not the window: the note below says what's missing.
            Loader {
                id: videoLoader
                anchors.fill: parent
                z: 11
                active: window.hub.videoOpen
                source: "VideoViewer.qml"
                onLoaded: item.forceActiveFocus()
                // Why it didn't load, in Qt's words: a missing package often shows only
                // as a library a plugin couldn't open (libpulse.so.0, say).
                property string problem: ""
                onStatusChanged: {
                    if (status !== Loader.Error)
                        return
                    const component = Qt.createComponent(source)
                    problem = component.errorString().trim()
                    console.warn("the video viewer didn't load: " + problem)
                }
            }
            Binding {
                target: videoLoader.item
                property: "open"
                value: window.hub.videoOpen
                when: videoLoader.status === Loader.Ready
            }
            Binding {
                target: videoLoader.item
                property: "source"
                value: window.hub.videoSource
                when: videoLoader.status === Loader.Ready
            }
            Binding {
                target: videoLoader.item
                property: "arrived"
                value: window.hub.videoArrived
                when: videoLoader.status === Loader.Ready
            }
            Binding {
                target: videoLoader.item
                property: "problem"
                value: window.hub.videoProblem
                when: videoLoader.status === Loader.Ready
            }
            Connections {
                target: videoLoader.item
                ignoreUnknownSignals: true
                function onCloseRequested() { window.hub.closeVideo() }
            }
            Rectangle {
                anchors.fill: parent
                z: 11
                visible: window.hub.videoOpen && videoLoader.status === Loader.Error
                color: "#f0000000"
                focus: visible
                Keys.onEscapePressed: window.hub.closeVideo()

                Column {
                    anchors.centerIn: parent
                    width: Math.min(parent.width - 80, 640)
                    spacing: 14
                    Text {
                        width: parent.width
                        text: qsTr("Lunfa couldn't load Qt Multimedia, which plays videos. On Arch Linux it needs qt6-multimedia, qt6-multimedia-ffmpeg and libpulse; anything Qt names below is missing too.")
                        color: "white"
                        wrapMode: Text.Wrap
                        horizontalAlignment: Text.AlignHCenter
                        font.pixelSize: Theme.fontBody
                    }
                    // Qt's own words: the plugin and the library it couldn't open.
                    Text {
                        width: parent.width
                        visible: videoLoader.problem.length > 0
                        text: videoLoader.problem
                        textFormat: Text.PlainText
                        color: "#d0d0d0"
                        wrapMode: Text.WrapAnywhere
                        horizontalAlignment: Text.AlignHCenter
                        font.pixelSize: Theme.fontSmall
                        font.family: "monospace"
                    }
                }
                // a11y: backdrop (Esc closes it)
                MouseArea {
                    anchors.fill: parent
                    onClicked: window.hub.closeVideo()
                }
            }

            // 📎: pick files to send in the open chat (#35).
            FileDialog {
                id: attachDialog
                title: qsTr("Send files")
                fileMode: FileDialog.OpenFiles
                onAccepted: {
                    window.hub.addFiles(attachDialog.selectedFiles.map(u => u.toString()).join("\n"))
                    conversation.focusComposer()
                }
                // The caption is typed next: give the field the keys back.
                onRejected: conversation.focusComposer()
            }

            // Save as… (#33): asks where, starting in Downloads with the attachment's own
            // name, then the hub fetches the whole file and writes it there.
            FileDialog {
                id: saveDialog
                property string messageKey: ""
                property string attachmentKey: ""
                title: qsTr("Save as")
                fileMode: FileDialog.SaveFile

                function ask(messageKey, attachmentKey) {
                    const name = window.hub.attachmentSaveName(messageKey, attachmentKey)
                    if (name.length === 0)
                        return
                    saveDialog.messageKey = messageKey
                    saveDialog.attachmentKey = attachmentKey
                    saveDialog.currentFolder = StandardPaths.writableLocation(StandardPaths.DownloadLocation)
                    saveDialog.selectedFile = saveDialog.currentFolder + "/" + encodeURIComponent(name)
                    saveDialog.open()
                }

                onAccepted: window.hub.saveAttachment(saveDialog.messageKey, saveDialog.attachmentKey,
                                                      saveDialog.selectedFile.toString())
            }

            // Import a Signal backup (#45): the SignalBackups folder and the recovery key.
            FolderDialog {
                id: backupFolder
                title: qsTr("SignalBackups folder")
                onAccepted: window.hub.chooseBackupFolder(backupFolder.selectedFolder.toString())
            }
            BackupImportDialog {
                id: backupDialog
                state_: window.hub.backupState
                folder: window.hub.backupFolder
                progress: window.hub.backupProgress
                problem: window.hub.backupProblem
                media: window.hub.backupMedia
                missing: window.hub.backupMissing
                copy: window.hub.backupCopy
                fraction: window.hub.backupFraction
                onCopyChosen: (copy) => window.hub.setBackupCopy(copy)
                onCancelRequested: window.hub.cancelBackupImport()
                // The demo has no backup on disk: it takes its own made-up one.
                onFolderRequested: {
                    if (window.hub.backend.startsWith("demo"))
                        window.hub.chooseBackupFolder("demo:backup")
                    else
                        backupFolder.open()
                }
                start: function (key) { return window.hub.startBackupImport(key) }
                onClosed_: window.hub.closeBackup()
            }

            // Make a Signal backup (#284): a folder, the restore warning, the progress.
            FolderDialog {
                id: backupMakeFolder
                title: qsTr("Where the backup goes")
                onAccepted: window.hub.chooseBackupMakeFolder(backupMakeFolder.selectedFolder.toString())
            }
            BackupMakeDialog {
                id: backupMakeDialog
                state_: window.hub.backupMakeState
                folder: window.hub.backupMakeFolder
                progress: window.hub.backupMakeText
                problem: window.hub.backupMakeProblem
                fraction: window.hub.backupMakeFraction
                // The demo writes nothing to disk: it takes its own made-up folder.
                onFolderRequested: {
                    if (window.hub.backend.startsWith("demo"))
                        window.hub.chooseBackupMakeFolder("demo:backup-target")
                    else
                        backupMakeFolder.open()
                }
                onStartRequested: window.hub.startBackupMake()
                onClosed_: window.hub.closeBackupMake()
            }

            // Import from Telegram (#87): the export's folder, then where each chat goes.
            FolderDialog {
                id: telegramFolder
                title: qsTr("Telegram export folder")
                onAccepted: window.hub.stageTelegram(telegramFolder.selectedFolder.toString())
            }
            TelegramImportDialog {
                id: telegramDialog
                state_: window.hub.telegramState
                progress: window.hub.telegramProgress
                problem: window.hub.telegramProblem
                chats: JSON.parse(window.hub.telegramChats)
                summary: window.hub.telegramSummary
                targets: JSON.parse(window.hub.telegramTargets)
                // The demo has no export on disk: it reads its own made-up one.
                onFolderRequested: {
                    if (window.hub.backend.startsWith("demo"))
                        window.hub.stageTelegram("demo:telegram")
                    else
                        telegramFolder.open()
                }
                onMatchChosen: (key, to, chat) => window.hub.setTelegramMatch(key, to, chat)
                onBulkChosen: (action) => window.hub.bulkTelegram(action)
                onDiscardRequested: window.hub.discardTelegram()
                onImportRequested: window.hub.commitTelegram()
                onCancelRequested: window.hub.cancelTelegram()
                importDone: window.hub.telegramImportDone
                importTotal: window.hub.telegramImportTotal
                doneText: window.hub.telegramDoneText
                onClosed: window.hub.closeTelegram()
            }

            SettingsScreen {
                id: settingsScreen
                hub: window.hub
                canHide: window.canHide
                trayShown: trayLoader.active
            }

            // Linking an account from the window (#213): the welcome screen on first run,
            // and the dialog it and "Add account" open.
            WelcomeScreen {
                anchors.fill: parent
                visible: window.hub.accounts === "none linked" && !window.hub.startupBlocking
                staging: window.hub.server === "staging"
                onLinkRequested: window.beginLink(false)
            }

            NewChatDialog {
                id: newChatDialog
                phase: window.hub.newChatState
                contacts: JSON.parse(window.hub.newChatContacts)
                problem: window.hub.newChatProblem
                onOpenRequested: window.hub.openNewChat()
                onFilterEdited: (query) => window.hub.filterNewChat(query)
                onStartRequested: (recipient) => window.hub.startChat(recipient)
                onCloseRequested: window.hub.closeNewChat()
            }

            ForwardDialog {
                id: forwardDialog
                phase: window.hub.forwardState
                targets: JSON.parse(window.hub.forwardTargets)
                picked: window.hub.forwardPicked
                preview: window.hub.forwardPreview
                problem: window.hub.forwardProblem
                onFilterEdited: (query) => window.hub.filterForward(query)
                onToggleRequested: (chat) => window.hub.toggleForwardTarget(chat)
                onSendRequested: (comment) => window.hub.sendForward(comment)
                onCloseRequested: window.hub.closeForward()
            }

            HeldSendDialog {
                id: heldSendDialog
                held: window.hub.safetyHeld
                names: window.hub.safetyHeldNames
                canAccept: window.hub.safetyHeldAccept
                accepting: window.hub.safetyAccepting
                direct: conversation.kind === "direct"
                onSendAnywayRequested: window.hub.sendAnyway()
                onCancelRequested: window.hub.cancelHeldSend()
                onViewRequested: window.hub.showSafetyNumber()
            }

            SafetyNumberDialog {
                id: safetyNumberDialog
                phase: window.hub.safetyState
                name: conversation.title
                digits: window.hub.safetyDigits
                qr: window.hub.safetyQr
                verified: window.hub.safetyVerified
                changed: window.hub.safetyChanged
                problem: window.hub.safetyProblem
                onCloseRequested: window.hub.closeSafetyNumber()
            }

            LinkDialog {
                id: linkDialog
                phase: window.hub.linkState
                qr: window.hub.linkQr
                problem: window.hub.linkProblem
                countdown: window.hub.linkCountdown
                relinkName: window.hub.relinkName
                onStartRequested: (deviceName, history) => window.hub.startLink(deviceName, history)
                onCancelRequested: window.hub.cancelLink()
                onTicked: window.hub.linkTick()
            }

            // Covers the window while there is nothing to show yet, or startup failed. A fast
            // start never shows it: it waits a moment first, unless something failed.
            StartupScreen {
                id: startupScreen
                anchors.fill: parent
                visible: window.hub.startupBlocking && (startupDelay.elapsed || window.hub.startupErrors.length > 0)
                step: window.hub.startupStep
                stepMs: window.hub.startupStepMs
                errors: window.hub.startupErrors
                failed: window.hub.startupFailed
                errorStep: window.hub.startupErrorStep
                log: window.hub.startupLog
                onContinueRequested: window.hub.continueStartup()
                onRetryRequested: window.hub.retryStartup()
                onLogRequested: window.hub.showLog()
            }
        }

        // The app lock (#44): instead of everything else, while Lunfa is locked or startup
        // needs the passphrase.
        LockScreen {
            anchors.fill: parent
            visible: !window.unlocked
            cover: window.hub.lockCover
            busy: window.hub.lockBusy
            problem: window.hub.lockProblem
            onUnlockRequested: (passphrase) => window.hub.unlockApp(passphrase)
        }
    }

    // ---------------------------------------------------------------- shortcuts
    // Every key comes from the hub's registry (shortcuts.rs), overrides included.
    function keysFor(id) {
        const i = window.hub.shortcutIds.indexOf(id)
        if (i < 0)
            return []
        const keys = window.hub.shortcutKeys[i]
        return keys.length > 0 ? keys.split(", ") : []
    }

    // Shortcuts work only while nothing covers the window (the app lock, #44).
    readonly property bool unlocked: window.hub.lockCover === ""

    Shortcut {
        sequences: window.keysFor("quit")
        onActivated: window.quit()
    }
    Shortcut {
        sequences: window.keysFor("lock")
        enabled: window.unlocked && window.hub.appLockEnabled
        onActivated: window.hub.lockApp()
    }

    // Typing in a text field: plain keys like "?" are text there, not shortcuts.
    readonly property bool typing: window.activeFocusItem !== null
        && window.activeFocusItem.hasOwnProperty("cursorPosition")

    Shortcut {
        enabled: window.unlocked
        sequences: window.keysFor("next_chat")
        onActivated: window.hub.openAdjacentChat(1)
    }
    Shortcut {
        enabled: window.unlocked
        sequences: window.keysFor("previous_chat")
        onActivated: window.hub.openAdjacentChat(-1)
    }
    Shortcut {
        enabled: window.unlocked && window.hub.currentChatId.length > 0
        sequences: window.keysFor("reply_older")
        onActivated: conversation.stepReply(true)
    }
    Shortcut {
        enabled: window.unlocked && window.hub.currentChatId.length > 0
        sequences: window.keysFor("reply_newer")
        onActivated: conversation.stepReply(false)
    }
    Shortcut {
        enabled: window.unlocked && window.hub.currentAccount.length > 0
        sequences: window.keysFor("new_chat")
        onActivated: newChatDialog.begin()
    }
    Shortcut {
        enabled: window.unlocked
        sequences: window.keysFor("search")
        onActivated: chatList.startSearch("")
    }
    Shortcut {
        enabled: window.unlocked && window.hub.currentChatId.length > 0
        sequences: window.keysFor("find_in_chat")
        onActivated: conversation.openFind()
    }
    Shortcut {
        enabled: window.unlocked
        sequences: window.keysFor("recent_chat")
        onActivated: window.hub.walkRecentChats(false)
    }
    Shortcut {
        enabled: window.unlocked
        sequences: window.keysFor("recent_chat_forward")
        onActivated: window.hub.walkRecentChats(true)
    }
    Shortcut {
        enabled: window.unlocked
        sequences: window.keysFor("settings")
        onActivated: settingsScreen.opened ? settingsScreen.close() : settingsScreen.open()
    }
    Shortcut {
        enabled: window.unlocked
        sequences: window.keysFor("shortcuts")
        onActivated: shortcutsSheet.opened ? shortcutsSheet.close() : shortcutsSheet.open()
    }
    Shortcut {
        sequence: "?"
        enabled: window.unlocked && (!window.typing && !shortcutsSheet.opened && !settingsScreen.opened)
        onActivated: shortcutsSheet.open()
    }
    // Esc closes one layer at a time: the picture viewer, the error bar, an edit or a
    // reply, then the chat.
    // The sheet and menus close themselves first.
    Shortcut {
        sequences: window.keysFor("close")
        enabled: window.unlocked && (!shortcutsSheet.opened && !settingsScreen.opened)
        onActivated: {
            // The video viewer: out of full screen first, then closed.
            if (window.hub.videoOpen) {
                if (videoLoader.item !== null && videoLoader.item.fullScreen)
                    videoLoader.item.toggleFullScreen()
                else
                    window.hub.closeVideo()
            } else if (viewer.open)
                window.hub.closeViewer()
            else if (!conversation.cancelVoice() && !conversation.closeEmoji() && !conversation.closeMentions() && !conversation.closeError() && !conversation.closeFind() && !conversation.cancelEdit() && !conversation.cancelReply()
                     && !chatList.clearSearch())
                window.hub.closeChat()
        }
    }

    Timer {
        id: startupDelay
        property bool elapsed: false
        interval: 400
        running: window.hub.startupBlocking && !elapsed
        onTriggered: elapsed = true
    }

    // A voice note's progress moves while it plays, and its end is noticed (#33).
    Timer {
        interval: 200
        repeat: true
        running: window.hub.voiceState === "playing"
        onTriggered: window.hub.voiceTick()
    }

    // The step under way's time counts up while the screen shows.
    Timer {
        interval: 100
        repeat: true
        running: startupScreen.visible && !window.hub.startupFailed
        onTriggered: window.hub.tickStartup()
    }

    Connections {
        target: window.hub
        // The conversation pane shows it above the composer, never over a message (#60).
        function onErrorOccurred(requestId, message) { conversation.showError(message) }
        // A save worked, for one.
        function onNotice(message) { conversation.showNotice(message) }
        // A thumbnail arrived or failed: the tile showing it takes it.
        function onAttachmentLoaded(message, attachment, url, problem) {
            conversation.attachmentLoaded(message, attachment, url, problem)
        }
        // A notification was clicked.
        function onRaiseRequested() { window.bringToFront() }
        // Another chat opened: its draft comes back.
        function onDraftRestored(text, cursor) { conversation.restoreDraft(text, cursor) }
        // The chat opened where it was left.
        function onScrollRestore(index, offset) { conversation.restoreScroll(index, offset) }
        // The chat opened with unread messages: at the first of them.
        function onScrollToUnread(index) { conversation.showUnread(index) }
        // A quote was clicked: show the message it points to.
        function onMessageJump(index) { conversation.showMessage(index) }
        // A notification asks for attention: the taskbar flashes, the Dock bounces, or
        // the window manager marks the window urgent. Not while the window is in use.
        function onAttentionRequested(msec) {
            if (!window.active)
                window.alert(msec)
        }
    }

    function bringToFront() {
        window.show()
        window.raise()
        window.requestActivate()
    }

    // The tray icon. Only where the platform has a tray without Qt Widgets (never offscreen,
    // where Qt Labs Platform would log a critical error instead).
    Loader {
        id: trayLoader
        active: window.trayAvailable && Qt.platform.pluginName !== "offscreen"
        sourceComponent: Platform.SystemTrayIcon {
            visible: true
            icon.source: Qt.resolvedUrl(window.hub.trayIcon)
            tooltip: window.hub.unreadTotal <= 0 ? "Lunfa"
                : window.hub.badgeCount === "chats"
                ? qsTr("Lunfa: %n unread chat(s)", "", window.hub.unreadTotal)
                : qsTr("Lunfa: %n unread", "", window.hub.unreadTotal)

            onActivated: (reason) => {
                if (reason !== Platform.SystemTrayIcon.Trigger)
                    return
                if (window.visible && window.active)
                    window.hide()
                else
                    window.bringToFront()
            }
            // The fallback notification (desktop.rs, TrayNotifier) was clicked.
            onMessageClicked: window.hub.trayMessageClicked()

            menu: Platform.Menu {
                id: trayMenu
                Platform.MenuItem {
                    text: qsTr("Open Lunfa")
                    onTriggered: window.bringToFront()
                }
                // Two or more accounts: one line each, with its unread count; picking one
                // shows its chats (#27). The same list as the account rail.
                Platform.MenuSeparator { visible: accountRail.parsed.length > 1 }
                Platform.MenuSeparator {
                    id: trayAccountsEnd
                    visible: accountRail.parsed.length > 1
                }
                // The accounts' lines, inserted before trayAccountsEnd (a Platform.Menu
                // takes no repeater of its own).
                Instantiator {
                    model: accountRail.parsed.length > 1 ? accountRail.parsed : []
                    delegate: Platform.MenuItem {
                        required property var modelData
                        text: modelData.menuText
                        checkable: true
                        checked: modelData.current
                        onTriggered: {
                            window.hub.switchAccount(modelData.id)
                            window.bringToFront()
                            checked = Qt.binding(() => modelData.current)
                        }
                    }
                    onObjectAdded: (index, item) => trayMenu.insertItem(
                        trayMenu.items.indexOf(trayAccountsEnd), item)
                    onObjectRemoved: (index, item) => trayMenu.removeItem(item)
                }
                // Telegram Desktop's tray toggle: notifications off without opening
                // the window.
                Platform.MenuItem {
                    text: qsTr("Desktop notifications")
                    checkable: true
                    checked: window.hub.notificationsEnabled
                    onTriggered: {
                        window.hub.setNotificationsEnabled(!window.hub.notificationsEnabled)
                        checked = Qt.binding(() => window.hub.notificationsEnabled)
                    }
                }
                Platform.MenuSeparator {}
                Platform.MenuItem {
                    text: qsTr("Quit")
                    onTriggered: window.quit()
                }
            }
        }
    }

    Connections {
        target: window.hub
        enabled: trayLoader.item !== null
        function onTrayMessage(title, body) { trayLoader.item.showMessage(title, body) }
    }

    // Auto-lock (#44): the hub counts the time since the window was last used and
    // locks it when the chosen time has passed. QML only reports use, at most every
    // few seconds: the pointer (above), focus moving, the window coming to the front;
    // typing counts in the hub (setDraft).
    property real lastUseNote: 0
    function noteUse() {
        const now = Date.now()
        if (now - lastUseNote < 5000)
            return
        lastUseNote = now
        window.hub.noteActivity()
    }
    onActiveChanged: if (active) noteUse()
    onActiveFocusItemChanged: noteUse()
    Timer {
        interval: 15000
        repeat: true
        running: window.unlocked && window.hub.appLockEnabled && window.hub.autoLockMinutes > 0
        onTriggered: window.hub.checkIdle()
    }

    // "14:05" turns into "Yesterday" at midnight.
    Timer {
        interval: 60000
        repeat: true
        running: true
        onTriggered: window.hub.refreshTimes()
    }

    // Screenshot runs (`cargo smoke`): the mode's steps, then the picture.
    // Import a Signal backup (#45).
    // Opens the link dialog: for a new account, or (`again`) for the shown one the
    // phone unlinked (#50).
    function beginLink(again) {
        if (window.hub.prepareLink(again))
            linkDialog.begin()
    }

    function openBackupImport() {
        window.hub.openBackup()
        backupDialog.open()
    }

    // Make a Signal backup (#284).
    function openBackupMake() {
        window.hub.openBackupMake()
        backupMakeDialog.open()
    }

    // Import from Telegram (#87): the staged import, or the folder step.
    function openNewChat() {
        newChatDialog.begin()
    }

    // The message menu's Forward… (and `--screenshot-forward`).
    function openForward(key) {
        if (!window.hub.openForward(key))
            return false
        forwardDialog.begin()
        return true
    }

    function openTelegramImport() {
        window.hub.openTelegram()
        telegramDialog.open()
    }

    ScreenshotRun {
        appWindow: window
        page: frame
        chatList: chatList
        conversation: conversation
        viewer: viewer
        video: videoLoader
        settingsScreen: settingsScreen
        shortcutsSheet: shortcutsSheet
        path: window.screenshotPath
        delay: window.screenshotDelay
        mode: window.screenshotMode
        arg: window.screenshotArg
    }
}
