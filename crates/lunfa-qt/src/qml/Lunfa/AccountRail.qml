// The linked accounts, down the window's left edge: one click shows another account's
// chats. Every account stays connected, so each shows its own unread count.
// Shown only with two or more accounts (Main.qml).
//
// Reads the hub's `accountList` (hub.rs, sync_accounts): [{id, label, menuText, initials,
// unread, current}]. Ctrl+Shift+1..9 picks an account by its place.
import QtQuick
import QtQuick.Controls

Rectangle {
    id: rail

    // The parsed account list.
    property var accounts: []

    signal accountPicked(string accountId)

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

                width: 44
                height: 44

                activeFocusOnTab: true
                Keys.onReturnPressed: rail.accountPicked(entry.modelData.id)
                Keys.onEnterPressed: rail.accountPicked(entry.modelData.id)
                Keys.onSpacePressed: rail.accountPicked(entry.modelData.id)
                Accessible.role: Accessible.Button
                Accessible.name: entry.modelData.unread > 0
                    ? qsTr("%1: %n unread", "", entry.modelData.unread).arg(entry.modelData.label)
                    : entry.modelData.label
                Accessible.checkable: true
                Accessible.checked: entry.modelData.current
                Accessible.onPressAction: rail.accountPicked(entry.modelData.id)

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
                    opacity: entry.modelData.current || area.containsMouse ? 1 : 0.7
                }

                Rectangle {
                    visible: entry.modelData.unread > 0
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
                    onClicked: rail.accountPicked(entry.modelData.id)
                }

                ToolTip.visible: area.containsMouse
                ToolTip.delay: 400
                ToolTip.text: entry.modelData.unread > 0
                    ? qsTr("%1: %n unread", "", entry.modelData.unread).arg(entry.modelData.label)
                    : entry.modelData.label

                Shortcut {
                    // Not while the rail is hidden: one account, or the app lock covers it.
                    enabled: entry.index < 9 && rail.visible
                    sequence: "Ctrl+Shift+" + (entry.index + 1)
                    onActivated: rail.accountPicked(entry.modelData.id)
                }
            }
        }
    }
}
