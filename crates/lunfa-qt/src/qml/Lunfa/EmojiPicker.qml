// The composer's emoji picker: a search box, a tab per category (recent ones first once
// something was picked) and a grid of emoji. Picking one puts it in the field and keeps
// the picker open, so a few can go in a row; Esc or a click outside closes it. What it
// lists comes from the hub (hub/emoji.rs); it only draws.
import QtQuick
import QtQuick.Controls.Fusion

Popup {
    id: picker

    // function() -> JSON [{id, icon, title, emoji: [..]}]; function(query) -> JSON [..].
    property var loadSections: function () { return "[]" }
    property var findEmoji: function (query) { return "[]" }
    signal picked(string emoji)

    property var sections: []
    property var found: []
    readonly property bool searching: search.text.trim().length > 0
    // The tab whose emoji are at the top of the grid.
    property int currentSection: 0

    readonly property int cell: 36
    readonly property int columns: 9

    width: columns * cell + 2 * padding + 12
    height: 360
    padding: 8
    modal: false
    focus: true
    closePolicy: Popup.CloseOnEscape | Popup.CloseOnPressOutsideParent

    background: Rectangle {
        radius: 10
        color: Theme.header
        border.color: Theme.divider
    }

    onAboutToShow: {
        picker.sections = JSON.parse(picker.loadSections())
        search.text = ""
        picker.currentSection = 0
        list.positionViewAtBeginning()
    }
    onOpened: search.forceActiveFocus()

    function take(emoji) {
        picker.picked(emoji)
    }

    contentItem: Item {
        TextField {
            id: search
            anchors { left: parent.left; right: parent.right; top: parent.top }
            placeholderText: qsTr("Search emoji")
            Accessible.name: qsTr("Search emoji")
            onTextChanged: picker.found = picker.searching ? JSON.parse(picker.findEmoji(text)) : []
            // Enter takes the first one found.
            Keys.onReturnPressed: if (picker.found.length > 0) picker.take(picker.found[0])
            Keys.onEnterPressed: if (picker.found.length > 0) picker.take(picker.found[0])
        }

        // One tab per category; it scrolls the grid there.
        Row {
            id: tabs
            anchors { left: parent.left; right: parent.right; top: search.bottom; topMargin: 6 }
            visible: !picker.searching
            height: visible ? 32 : 0
            spacing: 2
            Repeater {
                model: picker.sections
                delegate: Rectangle {
                    id: tab
                    required property var modelData
                    required property int index
                    readonly property bool current: index === picker.currentSection
                    width: Math.floor((tabs.width - (picker.sections.length - 1) * tabs.spacing) / Math.max(1, picker.sections.length))
                    height: 32
                    radius: 6
                    color: current ? Theme.field : tabMouse.containsMouse ? Theme.hover : "transparent"
                    Accessible.role: Accessible.PageTab
                    Accessible.name: modelData.title
                    Accessible.onPressAction: tab.go()
                    function go() {
                        picker.currentSection = tab.index
                        list.positionViewAtIndex(tab.index, ListView.Beginning)
                    }
                    Text {
                        anchors.centerIn: parent
                        text: tab.modelData.icon
                        textFormat: Text.PlainText
                        font.pixelSize: 18
                        opacity: tab.current ? 1 : 0.6
                    }
                    Rectangle {
                        visible: tab.current
                        anchors { left: parent.left; right: parent.right; bottom: parent.bottom; margins: 4 }
                        height: 2
                        color: Theme.accent
                    }
                    MouseArea {
                        id: tabMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: tab.go()
                    }
                    ToolTip.visible: tabMouse.containsMouse
                    ToolTip.delay: 600
                    ToolTip.text: modelData.title
                }
            }
        }

        // Every category, one after the other, each a heading and its grid.
        ListView {
            id: list
            anchors { left: parent.left; right: parent.right; top: tabs.bottom; topMargin: 4; bottom: parent.bottom }
            visible: !picker.searching
            clip: true
            model: picker.sections
            boundsBehavior: Flickable.StopAtBounds
            ScrollBar.vertical: ScrollBar {}
            onContentYChanged: {
                const at = list.indexAt(10, list.contentY + 10)
                if (at >= 0)
                    picker.currentSection = at
            }
            delegate: Column {
                id: section
                required property var modelData
                width: list.width
                Text {
                    leftPadding: 4
                    topPadding: 6
                    bottomPadding: 4
                    text: section.modelData.title
                    textFormat: Text.PlainText
                    color: Theme.secondary
                    font.pixelSize: Theme.fontSmall
                    font.bold: true
                }
                Grid {
                    columns: picker.columns
                    Repeater {
                        model: section.modelData.emoji
                        delegate: EmojiCell {}
                    }
                }
            }
        }

        // What the search found.
        Flickable {
            id: results
            anchors { left: parent.left; right: parent.right; top: search.bottom; topMargin: 8; bottom: parent.bottom }
            visible: picker.searching
            clip: true
            contentHeight: resultGrid.height
            Grid {
                id: resultGrid
                columns: picker.columns
                Repeater {
                    model: picker.found
                    delegate: EmojiCell {}
                }
            }
            Text {
                visible: picker.found.length === 0
                anchors.horizontalCenter: parent.horizontalCenter
                y: 24
                text: qsTr("No emoji found")
                color: Theme.secondary
                font.pixelSize: Theme.fontBody
            }
        }
    }

    // One emoji to pick.
    component EmojiCell: Rectangle {
        id: emojiCell
        required property string modelData
        width: picker.cell
        height: picker.cell
        radius: 6
        color: cellMouse.containsMouse ? Theme.hover : "transparent"
        Accessible.role: Accessible.Button
        Accessible.name: modelData
        Accessible.onPressAction: picker.take(emojiCell.modelData)
        Text {
            anchors.centerIn: parent
            text: emojiCell.modelData
            textFormat: Text.PlainText
            font.pixelSize: 22
        }
        MouseArea {
            id: cellMouse
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: picker.take(emojiCell.modelData)
        }
    }
}
