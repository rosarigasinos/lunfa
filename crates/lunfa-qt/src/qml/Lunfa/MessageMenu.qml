// The message menu: right click on a bubble, or the Menu key on the message the keyboard
// is on. A strip of quick reactions on top (Signal's six, and + for any other emoji), then Reply, Copy text, Edit and
// Delete. What it offers comes from the hub (hub.rs, messageActions); it only draws.
import QtQuick
import QtQuick.Controls.Fusion

Menu {
    id: menu

    // The message it is for, and what the hub says it may do with it.
    property string key: ""
    property var actions: ({})

    // Signal's six default reactions.
    readonly property var quickReactions: ["❤️", "👍", "👎", "😂", "😮", "😢"]

    // Wide enough for the whole strip of reactions.
    width: Math.max(implicitWidth, 7 * 34 + 6 * 2 + 24)

    signal reactRequested(string key, string emoji)
    // + on the strip: react with an emoji from the picker.
    signal moreReactionsRequested(string key)
    signal replyRequested(string key)
    signal forwardRequested(string key)
    signal copyRequested(string key)
    signal editRequested(string key)
    signal deleteRequested(string key)

    // Opens for message `key` at the mouse, or at `x`, `y` in `parentItem` when given.
    // Nothing to offer (a deleted message in a group, say): no empty box.
    function openFor(key, actions, parentItem, x, y) {
        if (!Object.values(actions).some((on) => on === true))
            return
        menu.key = key
        menu.actions = actions
        if (parentItem !== undefined && parentItem !== null)
            menu.popup(parentItem, x, y)
        else
            menu.popup()
    }

    // The quick reactions. Ours is ringed; picking it again takes it off.
    MenuItem {
        id: strip
        visible: menu.actions.react === true
        height: visible ? implicitHeight : 0
        enabled: visible
        // The row of emoji takes the clicks, not the item.
        hoverEnabled: false
        background: Item {}
        Accessible.ignored: true
        contentItem: Row {
            spacing: 2
            Repeater {
                model: menu.quickReactions

                delegate: Rectangle {
                    id: chip
                    required property string modelData
                    readonly property bool ours: menu.actions.reaction === modelData
                    width: 34
                    height: 34
                    radius: 17
                    color: chipMouse.containsMouse ? Theme.field : "transparent"
                    border.color: ours ? Theme.accent : "transparent"
                    border.width: 2
                    Accessible.role: Accessible.Button
                    Accessible.name: ours ? qsTr("Remove reaction %1").arg(modelData) : qsTr("React with %1").arg(modelData)
                    Accessible.onPressAction: chip.pick()

                    function pick() {
                        menu.reactRequested(menu.key, chip.modelData)
                        menu.close()
                    }

                    Text {
                        anchors.centerIn: parent
                        text: chip.modelData
                        textFormat: Text.PlainText
                        font.pixelSize: 20
                    }

                    MouseArea {
                        id: chipMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: chip.pick()
                    }
                }
            }
            // Any other emoji: the picker. Ringed when ours is not one of the six.
            Rectangle {
                id: more
                readonly property string ours: menu.actions.reaction || ""
                readonly property bool oursElsewhere: ours.length > 0 && menu.quickReactions.indexOf(ours) < 0
                width: 34
                height: 34
                radius: 17
                color: moreMouse.containsMouse ? Theme.field : "transparent"
                border.color: oursElsewhere ? Theme.accent : "transparent"
                border.width: 2
                Accessible.role: Accessible.Button
                Accessible.name: oursElsewhere ? qsTr("Your reaction %1; pick another").arg(ours) : qsTr("More reactions")
                Accessible.onPressAction: more.pick()

                function pick() {
                    menu.moreReactionsRequested(menu.key)
                    menu.close()
                }

                Text {
                    anchors.centerIn: parent
                    text: more.oursElsewhere ? more.ours : "+"
                    textFormat: Text.PlainText
                    color: Theme.secondary
                    font.pixelSize: more.oursElsewhere ? 20 : 22
                }

                MouseArea {
                    id: moreMouse
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: more.pick()
                }
            }
        }
    }

    MenuSeparator {
        visible: strip.visible
        height: visible ? implicitHeight : 0
    }

    MenuItem {
        text: qsTr("Reply")
        visible: menu.actions.reply === true
        height: visible ? implicitHeight : 0
        onTriggered: menu.replyRequested(menu.key)
    }
    MenuItem {
        text: qsTr("Forward…")
        visible: menu.actions.forward === true
        height: visible ? implicitHeight : 0
        onTriggered: menu.forwardRequested(menu.key)
    }
    MenuItem {
        text: qsTr("Copy text")
        visible: menu.actions.copy === true
        height: visible ? implicitHeight : 0
        onTriggered: menu.copyRequested(menu.key)
    }
    MenuItem {
        text: qsTr("Edit")
        visible: menu.actions.edit === true
        height: visible ? implicitHeight : 0
        onTriggered: menu.editRequested(menu.key)
    }
    MenuItem {
        text: qsTr("Delete…")
        visible: menu.actions.delete === true
        height: visible ? implicitHeight : 0
        onTriggered: menu.deleteRequested(menu.key)
    }
}
