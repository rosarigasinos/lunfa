// Message search (#42): under the chats that match the search, the messages that do,
// newest first, from every account. Kind chips narrow it; a click opens the message in
// its chat. The hub searches; this only draws `hits` (hub.rs searchHits).
import QtQuick
import QtQuick.Controls.Fusion

Column {
    id: results

    // [{chat, when, snippet}], snippet as StyledText: "Who: …" with the matches in bold.
    property var hits: []
    // "" (not searching), "searching", "none" or "found".
    property string state_: ""
    property bool more: false
    // "", "media", "files", "links" or "voice".
    property string kind: ""
    signal kindPicked(string kind)
    signal hitOpened(int index)
    signal moreRequested()

    visible: results.state_ !== ""
    spacing: 0

    Text {
        leftPadding: 16
        topPadding: 12
        bottomPadding: 6
        text: qsTr("Messages")
        color: Theme.accent
        font.pixelSize: Theme.fontSmall
        font.weight: Font.DemiBold
    }

    Flow {
        x: 12
        width: results.width - 24
        spacing: 6
        bottomPadding: 6
        Repeater {
            model: [
                { kind: "", label: qsTr("All") },
                { kind: "media", label: qsTr("Photos") },
                { kind: "files", label: qsTr("Files") },
                { kind: "links", label: qsTr("Links") },
                { kind: "voice", label: qsTr("Voice") }
            ]
            delegate: Rectangle {
                id: chip
                required property var modelData
                readonly property bool on: results.kind === modelData.kind
                width: chipText.implicitWidth + 18
                height: 24
                radius: 12
                color: chip.on ? Theme.accentFill : Theme.field
                Accessible.role: Accessible.RadioButton
                Accessible.name: chip.modelData.label
                Accessible.checked: chip.on
                Accessible.onPressAction: results.kindPicked(chip.modelData.kind)
                Text {
                    id: chipText
                    anchors.centerIn: parent
                    text: chip.modelData.label
                    color: chip.on ? "white" : Theme.text
                    font.pixelSize: Theme.fontSmall
                }
                MouseArea {
                    anchors.fill: parent
                    cursorShape: Qt.PointingHandCursor
                    onClicked: results.kindPicked(chip.modelData.kind)
                }
            }
        }
    }

    Text {
        visible: results.state_ === "searching" || results.state_ === "none"
        width: results.width
        topPadding: 10
        bottomPadding: 10
        horizontalAlignment: Text.AlignHCenter
        text: results.state_ === "searching" ? qsTr("Searching…") : qsTr("No messages found")
        color: Theme.secondary
        font.pixelSize: Theme.fontSmall
    }

    Repeater {
        model: results.hits
        delegate: Rectangle {
            id: hit
            required property var modelData
            required property int index
            width: results.width
            height: hitColumn.implicitHeight + 14
            color: hitArea.containsMouse ? Theme.hover : "transparent"
            Accessible.role: Accessible.ListItem
            Accessible.name: hit.modelData.chat + (hit.modelData.account ? ", " + hit.modelData.account : "") + ", " + hit.modelData.when
            Accessible.onPressAction: results.hitOpened(hit.index)

            Column {
                id: hitColumn
                anchors { left: parent.left; leftMargin: 16; right: parent.right; rightMargin: 12; verticalCenter: parent.verticalCenter }
                spacing: 2
                Item {
                    width: parent.width
                    height: hitTitle.implicitHeight
                    Text {
                        id: hitTitle
                        anchors { left: parent.left; right: hitWhen.left; rightMargin: 8 }
                        // In another account: its name after the chat's (#42).
                        text: hit.modelData.account ? hit.modelData.chat + " · " + hit.modelData.account
                                                    : hit.modelData.chat
                        textFormat: Text.PlainText
                        elide: Text.ElideRight
                        color: Theme.text
                        font.pixelSize: Theme.fontBody
                        font.weight: Font.DemiBold
                    }
                    Text {
                        id: hitWhen
                        anchors.right: parent.right
                        text: hit.modelData.when
                        color: Theme.secondary
                        font.pixelSize: Theme.fontSmall
                    }
                }
                Text {
                    width: parent.width
                    text: hit.modelData.snippet
                    textFormat: Text.StyledText
                    wrapMode: Text.Wrap
                    maximumLineCount: 2
                    elide: Text.ElideRight
                    color: Theme.secondary
                    font.pixelSize: Theme.fontSmall
                }
            }
            MouseArea {
                id: hitArea
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: results.hitOpened(hit.index)
            }
        }
    }

    // The end of the list asks for the next page.
    Item {
        width: results.width
        height: results.more ? 36 : 8
        Text {
            anchors.centerIn: parent
            visible: results.more
            text: qsTr("Loading more…")
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
        }
    }
}
