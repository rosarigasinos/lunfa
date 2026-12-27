// The linked accounts, down the window's left edge: one click shows another account's
// chats. Every account stays connected, so each shows its own unread count.
// Shown only with two or more accounts (Main.qml).
//
// Reads the hub's `accountList` (hub.rs, sync_accounts): [{id, label, menuText, initials,
// unread, current, problem}]. Ctrl+Shift+1..9 picks an account by its place.
//
// The "+" under them links one more account (the link dialog, #213).
//
// An account that didn't open at startup (`problem` says why) is greyed out with a red
// mark; a click on it tries it again instead of showing its (empty) chats.
import QtQuick
import QtQuick.Controls.Fusion

Rectangle {
    id: rail

    // The parsed account list.
    property var accounts: []

    signal accountPicked(string accountId)
    // The "+" under the accounts: link another one.
    signal addRequested()
    // An account that didn't open was clicked: try opening it again.
    signal retryRequested()
    function choose(entry) {
        if (entry.problem.length > 0)
            rail.retryRequested()
        else
            rail.accountPicked(entry.id)
    }

    color: Theme.dark ? "#16191d" : "#eef1f4"

    Rectangle {
        anchors { right: parent.right; top: parent.top; bottom: parent.bottom }
        width: 1
        color: Theme.divider
    }

    Column {
        anchors { top: parent.top; topMargin: 10; horizontalCenter: parent.horizontalCenter }
        spacing: 10

        Repeater {
            model: rail.accounts

            delegate: Item {
                id: entry

                required property var modelData
                required property int index
                readonly property bool broken: modelData.problem.length > 0
                // The phone unlinked it (#50): it still opens, read only.
                readonly property bool unlinked: modelData.unlinked === true && !broken
                // What the tooltip and a screen reader say.
                readonly property string tip: broken
                    ? qsTr("%1 didn't open: %2. Click to try again.").arg(modelData.label).arg(modelData.problem)
                    : unlinked
                    ? qsTr("%1 was unlinked from its phone: messages don't arrive or send.").arg(modelData.label)
                    : modelData.unread > 0
                    ? qsTr("%1: %n unread", "", modelData.unread).arg(modelData.label)
                    : modelData.label

                width: 44
                height: 44

                activeFocusOnTab: true
                Keys.onReturnPressed: rail.choose(entry.modelData)
                Keys.onEnterPressed: rail.choose(entry.modelData)
                Keys.onSpacePressed: rail.choose(entry.modelData)
                Accessible.role: Accessible.Button
                Accessible.name: entry.tip
                Accessible.checkable: true
                Accessible.checked: entry.modelData.current
                Accessible.onPressAction: rail.choose(entry.modelData)

                FocusRing { ringRadius: 22 }

                // Which one is shown: a bar on the edge, as Telegram marks its folders.
                Rectangle {
                    visible: entry.modelData.current
                    x: -(rail.width - entry.width) / 2
                    anchors.verticalCenter: parent.verticalCenter
                    width: 3
                    height: 28
                    radius: 1.5
                    color: Theme.accent
                }

                Avatar {
                    anchors.centerIn: parent
                    size: 40
                    initials: entry.modelData.initials
                    tint: entry.index + 4
                    opacity: entry.broken ? 0.4 : (entry.modelData.current || area.containsMouse ? 1 : 0.7)
                }

                // Didn't open: a red "!" where the unread count would be.
                Rectangle {
                    visible: entry.broken
                    anchors { right: parent.right; top: parent.top; rightMargin: -4; topMargin: -3 }
                    width: 18
                    height: 18
                    radius: 9
                    color: Theme.danger
                    border.color: rail.color
                    border.width: 2

                    Text {
                        anchors.centerIn: parent
                        text: "!"
                        color: Theme.accentText
                        font.pixelSize: Theme.fontSmall - 1
                        font.weight: Font.Bold
                    }
                }

                // Unlinked: a broken-link mark at the bottom, so the unread count still shows.
                Rectangle {
                    visible: entry.unlinked
                    anchors { right: parent.right; bottom: parent.bottom; rightMargin: -4; bottomMargin: -3 }
                    width: 18
                    height: 18
                    radius: 9
                    color: Theme.danger
                    border.color: rail.color
                    border.width: 2

                    Text {
                        anchors.centerIn: parent
                        text: Theme.icon.close
                        font.family: Theme.iconFont
                        color: Theme.accentText
                        font.pixelSize: Theme.fontSmall - 3
                        font.weight: Font.Bold
                    }
                }

                Rectangle {
                    visible: entry.modelData.unread > 0 && !entry.broken
                    anchors { right: parent.right; top: parent.top; rightMargin: -4; topMargin: -3 }
                    height: 18
                    width: Math.max(height, count.implicitWidth + 10)
                    radius: height / 2
                    color: Theme.accentFill
                    border.color: rail.color
                    border.width: 2

                    Text {
                        id: count
                        anchors.centerIn: parent
                        text: entry.modelData.unread > 99 ? "99+" : entry.modelData.unread
                        color: Theme.accentText
                        font.pixelSize: Theme.fontSmall - 1
                        font.weight: Font.DemiBold
                    }
                }

                MouseArea {
                    id: area
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: rail.choose(entry.modelData)
                }

                ToolTip.visible: area.containsMouse
                ToolTip.delay: 400
                ToolTip.text: entry.tip

                Shortcut {
                    // Not while the rail is hidden: one account, or the app lock covers it.
                    enabled: entry.index < 9 && rail.visible
                    sequence: "Ctrl+Shift+" + (entry.index + 1)
                    onActivated: rail.choose(entry.modelData)
                }
            }
        }

        // Link another account.
        Item {
            id: add
            width: 44
            height: 44

            activeFocusOnTab: true
            Keys.onReturnPressed: rail.addRequested()
            Keys.onEnterPressed: rail.addRequested()
            Keys.onSpacePressed: rail.addRequested()
            Accessible.role: Accessible.Button
            Accessible.name: qsTr("Add account")
            Accessible.onPressAction: rail.addRequested()

            FocusRing { ringRadius: 22 }

            Rectangle {
                anchors.centerIn: parent
                width: 40
                height: 40
                radius: 20
                color: addArea.containsMouse ? Theme.hover : "transparent"
                border.color: Theme.divider
                border.width: 1

                Text {
                    anchors.centerIn: parent
                    text: "+"
                    color: Theme.secondary
                    font.pixelSize: 22
                }
            }

            MouseArea {
                id: addArea
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: rail.addRequested()
            }

            ToolTip.visible: addArea.containsMouse
            ToolTip.delay: 400
            ToolTip.text: qsTr("Add account")
        }
    }
}
