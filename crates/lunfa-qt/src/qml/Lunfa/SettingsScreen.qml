// The settings screen, Telegram Desktop style: one card over the dimmed window, sections
// with accent-coloured headers, a switch or a choice per row.
//
// - Notifications: Signal Desktop's settings (notify.rs, Prefs), saved as they change.
// - Keyboard shortcuts: every action in the registry (shortcuts.rs). Click a key to give
//   it new keys: the next key press is taken (Esc cancels, Backspace turns it off). The
//   hub turns the press into Qt's key text, moves it off any action that had it, and says
//   so in `shortcutNote`. Changes apply at once and are saved.
//
// It reads and writes the hub directly: every value and every check lives there. An Item
// over the window rather than a Popup, so screenshots of the window include it.
import QtQuick
import QtQuick.Controls.Fusion

Item {
    id: settings

    required property var hub

    // The action waiting for its new keys, or "".
    property string listeningId: ""

    readonly property bool opened: visible
    function open() {
        visible = true
        forceActiveFocus()
    }
    function close() {
        listeningId = ""
        hub.clearShortcutNote()
        visible = false
    }
    function listen(id) {
        hub.clearShortcutNote()
        listeningId = id
        keyCatcher.forceActiveFocus()
    }
    // Shows the end: the shortcuts.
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
                text: "✕"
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
