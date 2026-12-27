// The settings screen, Telegram Desktop style: one card over the dimmed window, sections
// with accent-coloured headers, a switch or a choice per row.
//
// - Notifications: Signal Desktop's settings (notify.rs, Prefs), saved as they change.
// - Keyboard shortcuts: every action in the registry (shortcuts.rs). Click a key to give
//   it new keys: the next key press is taken (Esc cancels, Backspace turns it off). The
//   hub turns the press into Qt's key text, moves it off any action that had it, and says
//   so in `shortcutNote`. Changes apply at once and are saved.
// - App lock (#44): turn it on with a passphrase typed twice, after saying plainly that a
//   forgotten one can't be recovered; change it; turn it off; lock now. The hub checks
//   the passphrases (lock.rs) and the core moves the keys; fields empty once sent.
//   Auto-lock after a while without use, off by default.
//
// It reads and writes the hub directly: every value and every check lives there. An Item
// over the window rather than a Popup, so screenshots of the window include it.
import QtQuick
import QtQuick.Controls.Fusion

Item {
    id: settings

    required property var hub
    // Whether closing can hide the window, and whether a tray icon shows (Main.qml).
    property bool canHide: false
    property bool trayShown: false

    // The action waiting for its new keys, or "".
    property string listeningId: ""

    readonly property bool opened: visible
    function open() {
        visible = true
        hub.listTelegramImports()
        forceActiveFocus()
    }
    function close() {
        listeningId = ""
        hub.clearShortcutNote()
        lockForm.reset()
        oldCopiesPassphrase.clear()
        visible = false
    }
    // A half-typed passphrase never outlives a lock of the window.
    Connections {
        target: settings.hub
        function onLockChanged() {
            if (settings.hub.lockCover !== "")
                oldCopiesPassphrase.clear()
        }
    }
    function listen(id) {
        hub.clearShortcutNote()
        listeningId = id
        keyCatcher.forceActiveFocus()
    }
    // Shows the end: the shortcuts.
    // The real-account switch at the top, for `--screenshot-real-account`; false if hidden.
    function showRealAccount() {
        if (!realAccountTitle.visible)
            return false
        flick.contentY = Math.min(realAccountTitle.y, Math.max(0, flick.contentHeight - flick.height))
        return true
    }
    function scrollToEnd() {
        flick.contentY = Math.max(0, flick.contentHeight - flick.height)
    }
    function stopListening() {
        listeningId = ""
        settings.forceActiveFocus()
    }

    anchors.fill: parent
    visible: false
    z: 10
    Keys.onEscapePressed: settings.close()

    // Dims the window; a click outside the card closes the screen.
    Rectangle {
        anchors.fill: parent
        color: "#80000000"
        // a11y: backdrop (Esc closes; screen readers use the card)
        MouseArea {
            anchors.fill: parent
            acceptedButtons: Qt.AllButtons
            onClicked: settings.close()
            onWheel: (wheel) => wheel.accepted = true
        }
    }

    // While waiting for new keys, every key press comes here first, shortcuts included.
    Item {
        id: keyCatcher
        Keys.onShortcutOverride: (event) => event.accepted = settings.listeningId.length > 0
        Keys.onPressed: (event) => {
            event.accepted = true
            const plain = event.modifiers === Qt.NoModifier
            if (event.key === Qt.Key_Escape && plain) {
                settings.stopListening()
            } else if (event.key === Qt.Key_Backspace && plain) {
                settings.hub.turnOffShortcut(settings.listeningId)
                settings.stopListening()
            } else if (settings.hub.pressShortcutKeys(settings.listeningId, event.key, event.modifiers)) {
                settings.stopListening()
            }
        }
    }

    Rectangle {
        id: card
        anchors.centerIn: parent
        width: Math.min(560, settings.width - 48)
        height: Math.min(header.height + body.implicitHeight + 24, settings.height - 48)
        radius: 12
        color: Theme.sidebar
        border.color: Theme.divider
        clip: true
        // Clicks on the card stay on it. a11y: card background, nothing to name
        MouseArea { anchors.fill: parent; onClicked: settings.stopListening() }

        Item {
            id: header
            anchors { left: parent.left; right: parent.right; top: parent.top }
            height: 56

            Text {
                anchors { left: parent.left; leftMargin: 22; verticalCenter: parent.verticalCenter }
                text: qsTr("Settings")
                color: Theme.text
                font.pixelSize: 18
                font.weight: Font.DemiBold
            }
            ToolButton {
                anchors { right: parent.right; rightMargin: 10; verticalCenter: parent.verticalCenter }
                text: Theme.icon.close
                font.family: Theme.iconFont
                Accessible.name: qsTr("Close")
                onClicked: settings.close()
            }
            Rectangle {
                anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
                height: 1
                color: Theme.divider
            }
        }

        Flickable {
            id: flick
            clip: true
            anchors { left: parent.left; right: parent.right; top: header.bottom; bottom: parent.bottom }
            contentHeight: body.implicitHeight + 44
            boundsBehavior: Flickable.StopAtBounds
            ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }

            Column {
                id: body
                anchors { left: parent.left; right: parent.right; top: parent.top; margins: 22 }
                spacing: 4

                // ---------------------------------------------------- notifications
                SectionTitle { text: qsTr("Notifications") }

                SwitchRow {
                    text: qsTr("Desktop notifications")
                    checked: settings.hub.notificationsEnabled
                    onToggled: (on) => settings.hub.setNotificationsEnabled(on)
                }

                Hint { text: qsTr("What a notification shows") }
                Repeater {
                    model: [
                        { level: "name_and_message", label: qsTr("Name and message") },
                        { level: "name_only", label: qsTr("Name only") },
                        { level: "nothing", label: qsTr("No name or message") }
                    ]
                    delegate: ChoiceRow {
                        required property var modelData
                        text: modelData.label
                        enabled: settings.hub.notificationsEnabled
                        checked: settings.hub.notificationPrivacy === modelData.level
                        onPicked: settings.hub.setNotificationPrivacy(modelData.level)
                    }
                }

                SwitchRow {
                    // Signal Desktop's "Play notification sounds": the desktop's own sound.
                    // Offered only where Lunfa can ask for it (notify.rs).
                    visible: settings.hub.soundAvailable
                    text: qsTr("Play a sound")
                    enabled: settings.hub.notificationsEnabled
                    checked: settings.hub.notificationSound
                    onToggled: (on) => settings.hub.setNotificationSound(on)
                }
                SwitchRow {
                    // Telegram Desktop's "Reactions" switch (notify.rs, Prefs::reactions).
                    text: qsTr("Reactions to my messages")
                    enabled: settings.hub.notificationsEnabled
                    checked: settings.hub.reactionNotifications
                    onToggled: (on) => settings.hub.setReactionNotifications(on)
                }
                // What a muted chat still does (notify.rs, Prefs::muted_*); Signal
                // Desktop's defaults: not in the badge, mentions and replies notify.
                SwitchRow {
                    text: qsTr("Muted chats: notify when I'm mentioned")
                    enabled: settings.hub.notificationsEnabled
                    checked: settings.hub.mutedMentions
                    onToggled: (on) => settings.hub.setMutedPref("mentions", on)
                }
                SwitchRow {
                    text: qsTr("Muted chats: notify replies to my messages")
                    enabled: settings.hub.notificationsEnabled
                    checked: settings.hub.mutedReplies
                    onToggled: (on) => settings.hub.setMutedPref("replies", on)
                }
                SwitchRow {
                    // Independent of notifications: with them off, the taskbar still flashes.
                    text: qsTr("Draw attention to the window")
                    checked: settings.hub.drawAttention
                    onToggled: (on) => settings.hub.setDrawAttention(on)
                }

                Hint { text: qsTr("The unread badge counts") }
                Repeater {
                    model: [
                        { count: "messages", label: qsTr("Unread messages") },
                        { count: "chats", label: qsTr("Unread chats") }
                    ]
                    delegate: ChoiceRow {
                        required property var modelData
                        text: modelData.label
                        checked: settings.hub.badgeCount === modelData.count
                        onPicked: settings.hub.setBadgeCount(modelData.count)
                    }
                }
                SwitchRow {
                    // Off in Signal Desktop ("Include muted chats in badge count").
                    text: qsTr("Include muted chats")
                    checked: settings.hub.mutedInBadge
                    onToggled: (on) => settings.hub.setMutedPref("badge", on)
                }

                // ---------------------------------------------------- window
                // Closing the window (hub/background.rs): Telegram Desktop keeps running.
                SectionTitle { text: qsTr("Window"); topPadding: 18 }
                SwitchRow {
                    text: qsTr("Keep running when the window is closed")
                    checked: settings.hub.keepRunning
                    onToggled: (on) => settings.hub.setKeepRunning(on)
                }
                Hint {
                    text: !settings.canHide
                        ? qsTr("There's no tray here and no other way to bring the window back, so closing it quits Lunfa.")
                        : settings.hub.keepRunning
                        ? (settings.trayShown
                           ? qsTr("Lunfa stays in the tray and keeps notifying. Quit from the tray, from ⋮ › Quit or with Ctrl+Q.")
                           : qsTr("Lunfa keeps running and notifying. Start it again to bring the window back; quit from ⋮ › Quit or with Ctrl+Q."))
                        : qsTr("Closing the window quits Lunfa: no notifications until you start it again.")
                }

                // ---------------------------------------------------- read receipts
                // #85: who gets read receipts from Lunfa; the hub writes the words.
                SectionTitle {
                    visible: settings.hub.readReceiptsNote !== ""
                    text: qsTr("Read receipts")
                    topPadding: 18
                }
                Hint {
                    visible: settings.hub.readReceiptsNote !== ""
                    text: settings.hub.readReceiptsNote
                }

                // ---------------------------------------------------- Telegram imports
                // #87: what was imported from Telegram, each removable (hub/telegram.rs).
                SectionTitle {
                    id: importsTitle
                    readonly property var imports: JSON.parse(settings.hub.telegramImports)
                    visible: imports.length > 0
                    text: qsTr("Telegram imports")
                    topPadding: 18
                }
                Hint {
                    visible: importsTitle.visible
                    text: qsTr("Removing an import deletes the messages it brought in. Your Signal messages stay. Move a chat to put its messages in another chat.")
                }
                Repeater {
                    model: importsTitle.imports
                    delegate: Column {
                      id: importBlock
                      required property var modelData
                      spacing: 2
                      Row {
                        id: importRow
                        readonly property var modelData: importBlock.modelData
                        property bool confirming: false
                        spacing: 8
                        topPadding: 4
                        Label {
                            anchors.verticalCenter: parent.verticalCenter
                            text: importRow.modelData.label
                            color: Theme.text
                        }
                        Button {
                            text: importRow.confirming ? qsTr("Remove for good") : qsTr("Remove…")
                            flat: !importRow.confirming
                            onClicked: {
                                if (importRow.confirming)
                                    settings.hub.removeTelegramImport(importRow.modelData.batch)
                                importRow.confirming = !importRow.confirming
                            }
                        }
                        Button {
                            visible: importRow.confirming
                            text: qsTr("Keep it")
                            flat: true
                            onClicked: importRow.confirming = false
                        }
                      }
                      // Each chat it brought, where its messages are, and Move….
                      Repeater {
                        model: importBlock.modelData.chats || []
                        delegate: Row {
                            id: savedRow
                            required property var modelData
                            leftPadding: 16
                            spacing: 8
                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                text: savedRow.modelData.label
                                color: Theme.text
                                font.pixelSize: Theme.fontSmall + 1
                            }
                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                text: savedRow.modelData.place
                                color: Theme.secondary
                                font.pixelSize: Theme.fontSmall + 1
                            }
                            Button {
                                id: moveButton
                                text: qsTr("Move…")
                                flat: true
                                Accessible.name: qsTr("Move %1").arg(savedRow.modelData.label)
                                onClicked: moveMenu.popup(moveButton, 0, moveButton.height)
                                Menu {
                                    id: moveMenu
                                    MenuItem {
                                        text: qsTr("Into another Signal chat…")
                                        onTriggered: movePicker.openFor(importBlock.modelData.batch,
                                                                        savedRow.modelData, moveButton)
                                    }
                                    MenuItem {
                                        text: qsTr("Into a Lunfa-only chat of its own")
                                        enabled: !savedRow.modelData.local
                                        onTriggered: settings.hub.rematchTelegramChat(
                                            importBlock.modelData.batch, savedRow.modelData.key, "local", "")
                                    }
                                    MenuItem {
                                        text: qsTr("Remove its messages")
                                        onTriggered: settings.hub.rematchTelegramChat(
                                            importBlock.modelData.batch, savedRow.modelData.key, "skip", "")
                                    }
                                }
                            }
                        }
                      }
                    }
                }

                // ---------------------------------------------------- real account
                // Only release builds on Signal's production servers have this switch
                // (off by default): the core refuses a real account's link until it's on.
                SectionTitle {
                    id: realAccountTitle
                    visible: settings.hub.productionLinkShown
                    text: qsTr("Real Signal account")
                    topPadding: 18
                }
                SwitchRow {
                    objectName: "productionLinkSwitch"
                    visible: settings.hub.productionLinkShown
                    text: qsTr("Allow linking a real Signal account")
                    checked: settings.hub.productionLink
                    onToggled: (on) => settings.hub.setProductionLink(on)
                }
                Hint {
                    visible: settings.hub.productionLinkShown
                    text: qsTr("Lunfa is unofficial and still young. Turn this on only after it has worked for you with a test account on Signal's staging servers. Keep Signal Desktop linked too, so you can go back to it. To stop, unlink Lunfa from your phone.")
                }

                // ---------------------------------------------------- app lock
                SectionTitle { text: qsTr("App lock"); topPadding: 18 }

                Hint {
                    text: settings.hub.appLockEnabled
                        ? qsTr("On. Lunfa asks for your passphrase when it starts and after you lock it (%1). Your accounts' keys are protected by the passphrase, not the keyring.").arg(lockKeys)
                        : qsTr("Off. With the app lock on, Lunfa asks for a passphrase when it starts and when you lock it, and the passphrase protects your accounts' keys instead of the system keyring.")
                    readonly property string lockKeys: {
                        const i = settings.hub.shortcutIds.indexOf("lock")
                        return i >= 0 && settings.hub.shortcutKeys[i] !== "" ? settings.hub.shortcutKeys[i].split(", ")[0] : qsTr("no key")
                    }
                }

                Row {
                    visible: lockForm.mode === ""
                    spacing: 8
                    topPadding: 6
                    Button {
                        visible: !settings.hub.appLockEnabled
                        text: qsTr("Turn on the app lock…")
                        onClicked: lockForm.show("enable")
                    }
                    Button {
                        visible: settings.hub.appLockEnabled
                        text: qsTr("Lock now")
                        onClicked: { settings.close(); settings.hub.lockApp() }
                    }
                    Button {
                        visible: settings.hub.appLockEnabled
                        text: qsTr("Change passphrase…")
                        flat: true
                        onClicked: lockForm.show("change")
                    }
                    Button {
                        visible: settings.hub.appLockEnabled
                        text: qsTr("Turn off…")
                        flat: true
                        onClicked: lockForm.show("disable")
                    }
                }

                // Auto-lock (#44): off by default; Telegram Desktop's choices
                // (lock.rs AUTO_LOCK_CHOICES).
                Hint {
                    visible: settings.hub.appLockEnabled && lockForm.mode === ""
                    topPadding: 6
                    text: qsTr("Lock by itself when not used for")
                }
                Repeater {
                    model: settings.hub.appLockEnabled && lockForm.mode === "" ? [
                        { minutes: 0, label: qsTr("Never") },
                        { minutes: 1, label: qsTr("1 minute") },
                        { minutes: 5, label: qsTr("5 minutes") },
                        { minutes: 60, label: qsTr("1 hour") },
                        { minutes: 300, label: qsTr("5 hours") }
                    ] : []
                    delegate: ChoiceRow {
                        required property var modelData
                        text: modelData.label
                        checked: settings.hub.autoLockMinutes === modelData.minutes
                        onPicked: settings.hub.setAutoLock(modelData.minutes)
                    }
                }

                // The form for the change picked above.

                // The lock is on, but an old keyring copy of a key is left (core's
                // `old_key_copies`): ask before removing it, as it breaks old copies.
                Column {
                    visible: settings.hub.lockOldCopies
                    width: body.width
                    spacing: 8
                    Hint {
                        color: Theme.danger
                        text: qsTr("The system keyring still holds an older copy of this account's key. Until it's removed, anyone who can read your keyring can open your messages without the passphrase. Removing it also stops any backup copy of this data folder that you haven't opened since from opening.")
                    }
                    TextField {
                        id: oldCopiesPassphrase
                        width: Math.min(body.width, 320)
                        echoMode: TextInput.Password
                        placeholderText: qsTr("Your passphrase")
                        onAccepted: removeOldButton.clicked()
                    }
                    Hint {
                        visible: settings.hub.lockSettingProblem !== "" && lockForm.mode === ""
                        color: Theme.danger
                        text: settings.hub.lockSettingProblem
                    }
                    Row {
                        spacing: 8
                        Button {
                            id: removeOldButton
                            text: qsTr("Remove the old copy")
                            highlighted: true
                            enabled: !settings.hub.lockSettingBusy
                            onClicked: {
                                settings.hub.removeOldKeyCopies(oldCopiesPassphrase.text)
                                oldCopiesPassphrase.clear()
                            }
                        }
                        Button {
                            text: qsTr("Not now")
                            onClicked: {
                                oldCopiesPassphrase.clear()
                                settings.hub.dismissOldKeyCopies()
                            }
                        }
                    }
                }
                Column {
                    id: lockForm
                    // "", "enable", "change" or "disable".
                    property string mode: ""
                    width: body.width
                    spacing: 8
                    topPadding: 6
                    visible: mode !== ""

                    function show(m) {
                        reset()
                        mode = m
                        const first = m === "enable" ? newField : oldField
                        first.forceActiveFocus()
                    }
                    function reset() {
                        mode = ""
                        oldField.text = ""
                        newField.text = ""
                        repeatField.text = ""
                        understood.checked = false
                        settings.hub.clearLockProblem()
                    }
                    function submit() {
                        if (settings.hub.lockSettingBusy)
                            return
                        if (mode === "enable") {
                            if (!understood.checked)
                                return
                            settings.hub.enableAppLock(newField.text, repeatField.text)
                        } else if (mode === "change") {
                            settings.hub.changeAppLock(oldField.text, newField.text, repeatField.text)
                        } else if (mode === "disable") {
                            settings.hub.disableAppLock(oldField.text)
                        }
                        oldField.text = ""
                        newField.text = ""
                        repeatField.text = ""
                    }

                    // Done: the hub has the new state and no problem.
                    Connections {
                        target: settings.hub
                        function onLockChanged() {
                            if (lockForm.mode !== "" && !settings.hub.lockSettingBusy
                                    && settings.hub.lockSettingProblem === ""
                                    && settings.hub.appLockEnabled === (lockForm.mode !== "disable"))
                                lockForm.mode = ""
                        }
                    }

                    // The warning comes first, before anything is typed.
                    Rectangle {
                        visible: lockForm.mode === "enable"
                        width: parent.width
                        height: warning.implicitHeight + 20
                        radius: 8
                        color: "transparent"
                        border.color: Theme.danger
                        Text {
                            id: warning
                            anchors { left: parent.left; right: parent.right; verticalCenter: parent.verticalCenter; margins: 10 }
                            wrapMode: Text.Wrap
                            color: Theme.text
                            font.pixelSize: Theme.fontBody
                            text: qsTr("If you forget this passphrase, nobody can recover it, not even Lunfa. You would have to link this computer again from your phone, and the messages Lunfa kept here could not be opened.")
                        }
                    }

                    PassField {
                        id: oldField
                        visible: lockForm.mode === "change" || lockForm.mode === "disable"
                        placeholderText: lockForm.mode === "change" ? qsTr("Current passphrase") : qsTr("Passphrase")
                    }
                    PassField {
                        id: newField
                        visible: lockForm.mode === "enable" || lockForm.mode === "change"
                        placeholderText: lockForm.mode === "change" ? qsTr("New passphrase") : qsTr("Passphrase (at least 8 characters)")
                    }
                    PassField {
                        id: repeatField
                        visible: newField.visible
                        placeholderText: qsTr("The same passphrase again")
                    }
                    CheckBox {
                        id: understood
                        visible: lockForm.mode === "enable"
                        width: parent.width
                        text: qsTr("I understand that a forgotten passphrase can't be recovered")
                        font.pixelSize: Theme.fontBody
                    }

                    Text {
                        width: parent.width
                        visible: settings.hub.lockSettingProblem !== ""
                        text: settings.hub.lockSettingProblem
                        wrapMode: Text.Wrap
                        color: Theme.danger
                        font.pixelSize: Theme.fontSmall
                        Accessible.role: Accessible.AlertMessage
                        Accessible.name: text
                    }

                    Row {
                        spacing: 8
                        Button {
                            text: lockForm.mode === "enable" ? qsTr("Turn on")
                                : (lockForm.mode === "change" ? qsTr("Change passphrase") : qsTr("Turn off"))
                            highlighted: true
                            enabled: !settings.hub.lockSettingBusy && (lockForm.mode !== "enable" || understood.checked)
                            onClicked: lockForm.submit()
                        }
                        Button {
                            text: qsTr("Cancel")
                            flat: true
                            enabled: !settings.hub.lockSettingBusy
                            onClicked: lockForm.reset()
                        }
                        BusyIndicator {
                            width: 28
                            height: 28
                            running: settings.hub.lockSettingBusy
                            visible: running
                            Accessible.name: qsTr("Working")
                        }
                    }
                }

                // ---------------------------------------------------- shortcuts
                SectionTitle {
                    text: qsTr("Keyboard shortcuts")
                    topPadding: 18
                }
                Hint { text: qsTr("Click keys to change them. Esc cancels, Backspace turns one off.") }

                Repeater {
                    model: settings.hub.shortcutIds.length

                    delegate: Item {
                        id: row
                        required property int index
                        readonly property string actionId: settings.hub.shortcutIds[index]
                        readonly property string keyText: settings.hub.shortcutKeys.length > index ? settings.hub.shortcutKeys[index] : ""
                        readonly property bool custom: keyText !== settings.hub.shortcutDefaults[index]
                        readonly property bool listening: settings.listeningId === actionId

                        width: body.width
                        height: Math.max(label.implicitHeight, keys.height) + 12

                        Text {
                            id: label
                            anchors { left: parent.left; right: reset.visible ? reset.left : keys.left; rightMargin: 12; verticalCenter: parent.verticalCenter }
                            text: settings.hub.shortcutLabels[row.index]
                            color: Theme.text
                            wrapMode: Text.Wrap
                            font.pixelSize: Theme.fontBody
                        }

                        // Back to the default keys; only where they differ.
                        Text {
                            id: reset
                            anchors { right: keys.left; rightMargin: 10; verticalCenter: parent.verticalCenter }
                            visible: row.custom && !row.listening
                            text: qsTr("Reset")
                            color: Theme.accent
                            font.pixelSize: Theme.fontSmall
                            Accessible.role: Accessible.Button
                            Accessible.name: qsTr("Reset the keys for: %1").arg(label.text)
                            Accessible.onPressAction: settings.hub.resetShortcut(row.actionId)
                            MouseArea {
                                anchors.fill: parent
                                cursorShape: Qt.PointingHandCursor
                                onClicked: settings.hub.resetShortcut(row.actionId)
                            }
                        }

                        // The keys as one key cap; a click waits for new ones.
                        Rectangle {
                            id: keys
                            anchors { right: parent.right; verticalCenter: parent.verticalCenter }
                            width: Math.max(cap.implicitWidth + 16, 72)
                            height: cap.implicitHeight + 8
                            radius: 5
                            color: row.listening ? Theme.accentFill : Theme.field
                            border.color: row.listening ? Theme.accent : Theme.divider
                            Accessible.role: Accessible.Button
                            Accessible.name: qsTr("Change the keys for: %1").arg(label.text)
                            Accessible.description: cap.text
                            Accessible.onPressAction: row.listening ? settings.stopListening() : settings.listen(row.actionId)

                            Text {
                                id: cap
                                anchors.centerIn: parent
                                text: row.listening ? qsTr("Press keys…")
                                    : (row.keyText.length > 0 ? row.keyText : qsTr("off"))
                                color: row.listening ? Theme.accentText
                                    : (row.keyText.length > 0 ? Theme.text : Theme.secondary)
                                font.pixelSize: Theme.fontSmall
                            }
                            MouseArea {
                                anchors.fill: parent
                                cursorShape: Qt.PointingHandCursor
                                onClicked: row.listening ? settings.stopListening() : settings.listen(row.actionId)
                            }
                        }
                    }
                }

                // What the last change did besides the obvious, or why it was refused.
                Text {
                    width: body.width
                    visible: settings.hub.shortcutNote.length > 0
                    wrapMode: Text.Wrap
                    color: Theme.secondary
                    font.pixelSize: Theme.fontSmall
                    text: settings.hub.shortcutNote
                }

                Text {
                    topPadding: 8
                    text: qsTr("Reset all shortcuts")
                    color: Theme.accent
                    font.pixelSize: Theme.fontSmall
                    Accessible.role: Accessible.Button
                    Accessible.name: text
                    Accessible.onPressAction: settings.hub.resetAllShortcuts()
                    MouseArea {
                        anchors.fill: parent
                        cursorShape: Qt.PointingHandCursor
                        onClicked: settings.hub.resetAllShortcuts()
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------ row types
    // A passphrase field: dots, no prediction, Enter sends the form.
    // A Signal chat for a saved Telegram chat to move into: a filtered list.
    Popup {
        id: movePicker
        property string batch: ""
        property var saved: ({})
        function openFor(batch, saved, anchor) {
            movePicker.batch = batch
            movePicker.saved = saved
            moveFilter.text = ""
            const at = anchor.mapToItem(settings, 0, anchor.height)
            movePicker.x = Math.min(at.x, settings.width - movePicker.width - 8)
            movePicker.y = Math.min(at.y, settings.height - movePicker.height - 8)
            movePicker.open()
            moveFilter.forceActiveFocus()
        }
        parent: settings
        width: 260
        height: 300
        padding: 6
        modal: true
        background: Rectangle {
            color: Theme.header
            radius: 6
            border.color: Theme.divider
        }
        Column {
            anchors.fill: parent
            spacing: 4
            TextField {
                id: moveFilter
                width: parent.width
                placeholderText: qsTr("Find a Signal chat")
                selectByMouse: true
                Accessible.name: qsTr("Find a Signal chat")
                Keys.onReturnPressed: if (moveFound.count > 0) moveFound.itemAtIndex(0).choose()
            }
            ListView {
                id: moveFound
                width: parent.width
                height: parent.height - moveFilter.height - 4
                clip: true
                ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }
                model: {
                    const q = moveFilter.text.trim().toLowerCase()
                    // A person's or bot's chat goes to a direct chat or your notes; a group
                    // or channel to a group.
                    const oneToOne = movePicker.saved.kind === "Person" || movePicker.saved.kind === "Bot"
                    const group = movePicker.saved.kind === "Group" || movePicker.saved.kind === "Channel"
                    return JSON.parse(settings.hub.telegramTargets).filter(t => !t.local
                        && t.chat !== movePicker.saved.chat
                        && (!oneToOne || t.kind !== "group")
                        && (!group || t.kind === "group")
                        && (q.length === 0 || t.title.toLowerCase().includes(q)))
                }
                delegate: ItemDelegate {
                    required property var modelData
                    width: ListView.view.width
                    text: modelData.title
                    function choose() {
                        settings.hub.rematchTelegramChat(movePicker.batch, movePicker.saved.key,
                                                         "signal", modelData.chat)
                        movePicker.close()
                    }
                    onClicked: choose()
                }
            }
        }
    }

    component PassField: TextField {
        id: passField
        width: Math.min(body.width, 360)
        echoMode: TextInput.Password
        passwordCharacter: "•"
        enabled: !settings.hub.lockSettingBusy
        inputMethodHints: Qt.ImhSensitiveData | Qt.ImhNoPredictiveText | Qt.ImhNoAutoUppercase
        color: Theme.text
        topPadding: 8
        bottomPadding: 8
        background: Rectangle {
            radius: 6
            color: Theme.field
            border.color: passField.activeFocus ? Theme.accent : Theme.divider
        }
        Accessible.name: placeholderText
        onAccepted: lockForm.submit()
    }

    component SectionTitle: Text {
        bottomPadding: 6
        color: Theme.accent
        font.pixelSize: Theme.fontTitle
        font.weight: Font.DemiBold
    }

    component Hint: Text {
        width: body.width
        topPadding: 8
        bottomPadding: 2
        wrapMode: Text.Wrap
        color: Theme.secondary
        font.pixelSize: Theme.fontSmall
    }

    // A label and a switch; the whole row toggles. `checked` follows the hub's value.
    component SwitchRow: Item {
        id: switchRow
        property alias text: rowLabel.text
        property bool checked: false
        signal toggled(bool on)

        width: body.width
        height: visible ? 36 : 0
        opacity: enabled ? 1 : 0.5

        Text {
            id: rowLabel
            anchors { left: parent.left; right: toggle.left; rightMargin: 12; verticalCenter: parent.verticalCenter }
            elide: Text.ElideRight
            color: Theme.text
            font.pixelSize: Theme.fontBody
        }
        Switch {
            id: toggle
            anchors { right: parent.right; verticalCenter: parent.verticalCenter }
            checked: switchRow.checked
            Accessible.name: rowLabel.text
            // Ask the hub, then follow its value again rather than the click.
            onToggled: {
                switchRow.toggled(checked)
                checked = Qt.binding(() => switchRow.checked)
            }
        }
        // a11y: the Switch carries the name and the action; this only widens the click
        MouseArea {
            anchors { left: parent.left; right: toggle.left; top: parent.top; bottom: parent.bottom }
            onClicked: if (switchRow.enabled) switchRow.toggled(!switchRow.checked)
        }
    }

    // One of a few: a radio button with its label. `checked` follows the hub's value.
    component ChoiceRow: Item {
        id: choiceRow
        property alias text: radio.text
        property bool checked: false
        signal picked()

        width: body.width
        height: 30
        opacity: enabled ? 1 : 0.5

        RadioButton {
            id: radio
            anchors { left: parent.left; verticalCenter: parent.verticalCenter }
            checked: choiceRow.checked
            font.pixelSize: Theme.fontBody
            onClicked: {
                choiceRow.picked()
                checked = Qt.binding(() => choiceRow.checked)
            }
        }
    }
}
