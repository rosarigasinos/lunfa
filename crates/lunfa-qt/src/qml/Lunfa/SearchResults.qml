// Message search (#42): under the chats that match the search, the messages that do,
// newest first, from every account. Kind chips narrow it; a click opens the message in
// its chat. The hub searches; this only draws `hits` (hub.rs searchHits).
// Two more chips filter it: "From…" (one person, picked from a list) and a time range.
// Either works with no words too: everything Ana sent last week. With two or more
// accounts a third chip keeps one account's messages.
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
    // The "From" person's name and the range id ("" when off), and the people the
    // picker offers for some text: [{chat, title, initials, tint}] (hub searchPeople).
    property string sender: ""
    property string dates: ""
    property var peopleFor: function (text) { return [] }
    signal senderPicked(string chat)
    signal datesPicked(string range)
    // The linked accounts ([{id, label}], hub accountList) and the one picked ("" all).
    property var accounts: []
    property string account: ""
    signal accountPicked(string account)
    function accountLabel(id) {
        for (const entry of results.accounts)
            if (entry.id === id)
                return entry.label
        return ""
    }

    readonly property var dateRanges: [
        { id: "week", label: qsTr("Last 7 days") },
        { id: "month", label: qsTr("Last 30 days") },
        { id: "year", label: qsTr("Last 12 months") },
        { id: "older", label: qsTr("Over a year ago") }
    ]
    function dateLabel(id) {
        for (const range of results.dateRanges)
            if (range.id === id)
                return range.label
        return ""
    }

    // A round-ended chip; `on` fills it with the accent.
    component Chip: Rectangle {
        id: chip
        property string label
        property bool on: false
        signal picked()
        width: chipText.implicitWidth + 18
        height: 24
        radius: 12
        color: chip.on ? Theme.accentFill : Theme.field
        Accessible.name: chip.label
        Accessible.onPressAction: chip.picked()
        Text {
            id: chipText
            anchors.centerIn: parent
            text: chip.label
            color: chip.on ? "white" : Theme.text
            font.pixelSize: Theme.fontSmall
        }
        MouseArea {
            anchors.fill: parent
            cursorShape: Qt.PointingHandCursor
            onClicked: chip.picked()
        }
    }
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
            delegate: Chip {
                id: kindChip
                required property var modelData
                label: kindChip.modelData.label
                on: results.kind === kindChip.modelData.kind
                Accessible.role: Accessible.RadioButton
                Accessible.checked: kindChip.on
                onPicked: results.kindPicked(kindChip.modelData.kind)
            }
        }

        // On, a filter chip says what it keeps and clears with a click.
        Chip {
            id: fromChip
            objectName: "searchFromChip"
            label: results.sender !== "" ? qsTr("From %1").arg(results.sender) + "  ✕" : qsTr("From…")
            on: results.sender !== ""
            Accessible.role: Accessible.Button
            onPicked: {
                if (fromChip.on) {
                    results.senderPicked("")
                } else {
                    personField.clear()
                    people.open()
                }
            }

            Popup {
                id: people
                y: fromChip.height + 4
                width: 240
                padding: 6
                property var list: []
                property int current: 0
                onOpened: {
                    people.list = results.peopleFor("")
                    people.current = 0
                    personField.forceActiveFocus()
                }
                function pick(index) {
                    if (index < 0 || index >= people.list.length)
                        return
                    results.senderPicked(people.list[index].chat)
                    people.close()
                }
                background: Rectangle {
                    color: Theme.sidebar
                    radius: 8
                    border.color: Theme.divider
                }
                contentItem: Column {
                    spacing: 4
                    TextField {
                        id: personField
                        width: parent.width
                        placeholderText: qsTr("Who sent it?")
                        Accessible.name: qsTr("Search people")
                        onTextEdited: {
                            people.list = results.peopleFor(personField.text)
                            people.current = 0
                        }
                        Keys.onDownPressed: people.current = Math.min(people.current + 1, people.list.length - 1)
                        Keys.onUpPressed: people.current = Math.max(people.current - 1, 0)
                        Keys.onReturnPressed: people.pick(people.current)
                        Keys.onEnterPressed: people.pick(people.current)
                    }
                    Text {
                        visible: people.list.length === 0
                        width: parent.width
                        padding: 8
                        text: qsTr("No one by that name")
                        color: Theme.secondary
                        font.pixelSize: Theme.fontSmall
                    }
                    Repeater {
                        model: people.list
                        delegate: Rectangle {
                            id: person
                            required property var modelData
                            required property int index
                            width: personField.width
                            height: 36
                            radius: 6
                            color: person.index === people.current ? Theme.hover : "transparent"
                            Accessible.role: Accessible.ListItem
                            Accessible.name: person.modelData.title
                            Accessible.onPressAction: people.pick(person.index)
                            Avatar {
                                id: personAvatar
                                anchors { left: parent.left; leftMargin: 6; verticalCenter: parent.verticalCenter }
                                size: 24
                                initials: person.modelData.initials
                                tint: person.modelData.tint
                            }
                            Text {
                                anchors { left: personAvatar.right; leftMargin: 8; right: parent.right; rightMargin: 6; verticalCenter: parent.verticalCenter }
                                text: person.modelData.title
                                textFormat: Text.PlainText
                                color: Theme.text
                                font.pixelSize: Theme.fontBody
                                elide: Text.ElideRight
                            }
                            MouseArea {
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onEntered: people.current = person.index
                                onClicked: people.pick(person.index)
                            }
                        }
                    }
                }
            }
        }

        Chip {
            id: dateChip
            objectName: "searchDateChip"
            label: results.dates !== "" ? results.dateLabel(results.dates) + "  ✕" : qsTr("Any time")
            on: results.dates !== ""
            Accessible.role: Accessible.Button
            onPicked: dateChip.on ? results.datesPicked("") : dateMenu.open()
            Menu {
                id: dateMenu
                y: dateChip.height + 4
                Repeater {
                    model: results.dateRanges
                    delegate: MenuItem {
                        required property var modelData
                        text: modelData.label
                        onTriggered: results.datesPicked(modelData.id)
                    }
                }
            }
        }

        Chip {
            id: accountChip
            objectName: "searchAccountChip"
            visible: results.accounts.length > 1
            label: results.account !== "" ? qsTr("In %1").arg(results.accountLabel(results.account)) + "  ✕" : qsTr("All accounts")
            on: results.account !== ""
            Accessible.role: Accessible.Button
            onPicked: accountChip.on ? results.accountPicked("") : accountMenu.open()
            Menu {
                id: accountMenu
                y: accountChip.height + 4
                Repeater {
                    model: results.accounts
                    delegate: MenuItem {
                        required property var modelData
                        text: modelData.label
                        onTriggered: results.accountPicked(modelData.id)
                    }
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
