// Import from Telegram (#87): read a Telegram Desktop export, then say where each of its
// chats goes: into a Signal chat (the hub pre-selects a phone-number match), into a chat
// only Lunfa shows, or nowhere. The core keeps the staged import and the choices
// (hub/telegram.rs); this only draws them and reports what the person picks.
import QtQuick
import QtQuick.Controls.Fusion
import QtQuick.Layouts

Dialog {
    id: dialog

    // "" (pick a folder), "opening", "reading", "ready", "importing", "cancelling" or
    // "done".
    property string state_: ""
    // Reading: 0..1, or -1 when the size isn't known yet.
    property real progress: -1
    property string problem: ""
    // [{key, name, kind, counts, dates, preview: [..], to, target, target_name,
    //   suggestion, suggestion_name, suggested_by}]
    property var chats: []
    property string summary: ""
    // Importing: messages saved so far, of how many; done: what was imported.
    property int importDone: 0
    property int importTotal: 0
    property string doneText: ""
    // The Signal chats a Telegram chat can go to: [{chat, title, kind}].
    property var targets: []

    signal folderRequested()
    signal matchChosen(string key, string to, string chat)
    // One choice for many rows: "skip_groups", "skip_unmatched", "accept_suggestions".
    signal bulkChosen(string action)
    signal discardRequested()
    signal importRequested()
    signal cancelRequested()

    // The choices one row offers, with the current one marked.
    function options(row) {
        const list = []
        if (row.suggestion.length > 0)
            list.push({
                label: qsTr("Signal: %1 (%2)").arg(row.suggestion_name || qsTr("a chat")).arg(row.suggested_by),
                to: "signal", chat: row.suggestion
            })
        if (row.to === "signal" && row.target !== row.suggestion)
            list.push({ label: qsTr("Signal: %1").arg(row.target_name), to: "signal", chat: row.target })
        list.push({ label: qsTr("A Lunfa-only chat"), to: "local", chat: "" })
        list.push({ label: qsTr("Don't import"), to: "skip", chat: "" })
        list.push({ label: qsTr("Another Signal chat…"), to: "pick", chat: "" })
        return list
    }
    function current(row, list) {
        return list.findIndex(o => o.to === row.to && (o.to !== "signal" || o.chat === row.target))
    }

    anchors.centerIn: parent
    modal: true
    width: Math.min(parent ? parent.width - 48 : 680, 680)
    height: Math.min(parent ? parent.height - 48 : 640, 640)
    padding: 20
    topPadding: 8
    title: qsTr("Import from Telegram")
    background: Rectangle {
        color: Theme.header
        radius: 8
        border.color: Theme.divider
    }
    header: Label {
        text: dialog.title
        color: Theme.text
        font.pixelSize: Theme.fontTitle + 2
        font.bold: true
        padding: 20
        bottomPadding: 8
    }
    // A row, not a DialogButtonBox: that box keeps hidden buttons' places, so Close
    // alone sat in the middle on the folder and done steps.
    footer: Pane {
        background: Item {}
        padding: 12
        RowLayout {
            anchors.fill: parent
            spacing: 6
            Button {
                text: qsTr("Discard import")
                visible: dialog.state_ === "ready"
                onClicked: dialog.discardRequested()
            }
            Button {
                text: dialog.state_ === "cancelling" ? qsTr("Stopping…") : qsTr("Stop import")
                visible: dialog.state_ === "importing" || dialog.state_ === "cancelling"
                enabled: dialog.state_ === "importing"
                onClicked: dialog.cancelRequested()
            }
            Item { Layout.fillWidth: true }
            Button {
                text: dialog.state_ === "done" ? qsTr("Done") : qsTr("Close")
                onClicked: dialog.close()
            }
            Button {
                text: qsTr("Import")
                visible: dialog.state_ === "ready"
                highlighted: true
                onClicked: dialog.importRequested()
            }
        }
    }

    // Pick a folder: what to export from Telegram Desktop, and the button.
    ColumnLayout {
        anchors.fill: parent
        visible: dialog.state_ === ""
        spacing: 12

        Label {
            Layout.fillWidth: true
            wrapMode: Text.Wrap
            color: Theme.text
            text: qsTr("Bring your Telegram chats into Lunfa. In Telegram Desktop, open Settings › Advanced › Export Telegram data, choose “Machine-readable JSON”, and export. Then pick the folder it made.")
        }
        Label {
            Layout.fillWidth: true
            wrapMode: Text.Wrap
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
            text: qsTr("Nothing changes until you import: first you'll see each chat and choose where it goes. Imported messages stay on this computer; Signal and your phone don't get them.")
        }
        Label {
            Layout.fillWidth: true
            visible: dialog.problem.length > 0
            wrapMode: Text.Wrap
            color: Theme.danger
            text: dialog.problem
        }
        Button {
            text: qsTr("Choose export folder…")
            onClicked: dialog.folderRequested()
        }
        Item { Layout.fillHeight: true }
    }

    // Opening a staged import, or reading the export.
    ColumnLayout {
        anchors.centerIn: parent
        width: parent.width * 0.7
        visible: dialog.state_ === "opening" || dialog.state_ === "reading"
            || dialog.state_ === "importing" || dialog.state_ === "cancelling"
        spacing: 10

        Label {
            Layout.alignment: Qt.AlignHCenter
            color: Theme.secondary
            text: dialog.state_ === "reading" ? qsTr("Reading the export…")
                : dialog.state_ === "cancelling" ? qsTr("Stopping the import…")
                : dialog.state_ === "importing"
                ? (dialog.importTotal > 0
                   ? qsTr("Importing %1 of %2 messages…").arg(dialog.importDone.toLocaleString(Qt.locale(), "f", 0))
                         .arg(dialog.importTotal.toLocaleString(Qt.locale(), "f", 0))
                   : qsTr("Importing…"))
                : qsTr("Opening…")
        }
        ProgressBar {
            Layout.fillWidth: true
            visible: dialog.state_ === "reading" || dialog.state_ === "importing"
                || dialog.state_ === "cancelling"
            indeterminate: dialog.state_ === "reading" || dialog.state_ === "cancelling"
                ? dialog.progress < 0 || dialog.progress >= 1
                : dialog.importTotal <= 0
            value: dialog.state_ === "reading" ? Math.max(0, dialog.progress)
                : dialog.importTotal > 0 ? dialog.importDone / dialog.importTotal : 0
            Accessible.name: dialog.state_ === "reading" ? qsTr("Reading the export") : qsTr("Importing")
        }
        Label {
            Layout.fillWidth: true
            visible: dialog.state_ === "importing"
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.Wrap
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
            text: qsTr("You can close this: the import goes on, and the chats fill in as it saves. Stop it and nothing of it is kept; your choices stay for next time.")
        }
        Label {
            Layout.fillWidth: true
            visible: (dialog.state_ === "importing" || dialog.state_ === "cancelling")
                && dialog.problem.length > 0
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.Wrap
            color: Theme.danger
            text: dialog.problem
        }
    }

    // Imported.
    ColumnLayout {
        anchors.centerIn: parent
        width: parent.width * 0.8
        visible: dialog.state_ === "done"
        spacing: 10

        Label {
            Layout.alignment: Qt.AlignHCenter
            text: qsTr("Imported")
            color: Theme.text
            font.pixelSize: Theme.fontTitle + 2
            font.bold: true
        }
        Label {
            Layout.fillWidth: true
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.Wrap
            color: Theme.secondary
            text: dialog.doneText
        }
    }

    // The staged chats and where each goes.
    ColumnLayout {
        anchors.fill: parent
        visible: dialog.state_ === "ready"
        spacing: 8

        Label {
            Layout.fillWidth: true
            wrapMode: Text.Wrap
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
            text: dialog.summary
        }
        Label {
            Layout.fillWidth: true
            wrapMode: Text.Wrap
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
            text: qsTr("Imported messages stay on this computer: Signal and your phone don't get them. You can remove an import later in Settings.")
        }
        // Choices for many chats at once. A button with nothing left to change is disabled,
        // not hidden, so the others never move under the mouse.
        Flow {
            Layout.fillWidth: true
            spacing: 6
            Button {
                readonly property int count: dialog.chats.filter(c => (c.suggestion || "").length > 0
                    && !(c.to === "signal" && c.target === c.suggestion)).length
                enabled: count > 0
                flat: true
                text: qsTr("Use every suggested chat (%1)").arg(count)
                onClicked: dialog.bulkChosen("accept_suggestions")
            }
            Button {
                readonly property int count: dialog.chats.filter(c => (c.kind === "Group" || c.kind === "Channel")
                    && c.to !== "skip").length
                enabled: count > 0
                flat: true
                text: qsTr("Skip groups and channels (%1)").arg(count)
                onClicked: dialog.bulkChosen("skip_groups")
            }
            Button {
                readonly property int count: dialog.chats.filter(c => c.to === "local").length
                enabled: count > 0
                flat: true
                text: qsTr("Skip chats with no Signal match (%1)").arg(count)
                onClicked: dialog.bulkChosen("skip_unmatched")
            }
        }
        Label {
            Layout.fillWidth: true
            visible: dialog.problem.length > 0
            wrapMode: Text.Wrap
            color: Theme.danger
            text: dialog.problem
        }

        ListView {
            id: list
            Layout.fillWidth: true
            Layout.fillHeight: true
            clip: true
            spacing: 2
            boundsBehavior: Flickable.StopAtBounds
            ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }
            // By count: a changed choice redraws its row in place, the list keeps its place.
            model: dialog.chats.length
            Accessible.role: Accessible.List
            Accessible.name: qsTr("Telegram chats")

            delegate: Rectangle {
                id: row
                required property int index
                readonly property var chat: dialog.chats[index] || ({})
                readonly property var choices: chat.key !== undefined ? dialog.options(chat) : []
                width: ListView.view.width - 12
                height: rowColumn.implicitHeight + 16
                radius: 6
                color: index % 2 === 0 ? "transparent" : Theme.hover

                ColumnLayout {
                    id: rowColumn
                    anchors { left: parent.left; right: goesTo.left; top: parent.top; margins: 8 }
                    spacing: 2

                    RowLayout {
                        spacing: 6
                        Layout.fillWidth: true
                        Label {
                            text: row.chat.name || row.chat.kind || ""
                            font.bold: true
                            color: Theme.text
                            elide: Text.ElideRight
                            Layout.maximumWidth: rowColumn.width - kindLabel.width - 6
                        }
                        Label {
                            id: kindLabel
                            text: row.chat.name ? row.chat.kind : ""
                            color: Theme.secondary
                            font.pixelSize: Theme.fontSmall
                        }
                    }
                    Label {
                        Layout.fillWidth: true
                        text: [row.chat.counts, row.chat.dates].filter(t => t && t.length > 0).join(" · ")
                        color: Theme.secondary
                        font.pixelSize: Theme.fontSmall
                        elide: Text.ElideRight
                    }
                    // A name-only match isn't chosen for them: say it's there.
                    Label {
                        Layout.fillWidth: true
                        visible: (row.chat.suggestion || "").length > 0
                            && !(row.chat.to === "signal" && row.chat.target === row.chat.suggestion)
                        text: qsTr("Maybe the Signal chat %1 (%2): pick it on the right.")
                            .arg(row.chat.suggestion_name).arg(row.chat.suggested_by)
                        color: Theme.accent
                        font.pixelSize: Theme.fontSmall
                        wrapMode: Text.Wrap
                    }
                    Repeater {
                        model: row.chat.preview || []
                        delegate: Label {
                            required property string modelData
                            Layout.fillWidth: true
                            text: modelData
                            textFormat: Text.PlainText
                            color: Theme.secondary
                            font.pixelSize: Theme.fontSmall
                            font.italic: true
                            elide: Text.ElideRight
                        }
                    }
                }

                ComboBox {
                    id: goesTo
                    anchors { right: parent.right; rightMargin: 8; top: parent.top; topMargin: 8 }
                    width: 230
                    model: row.choices
                    textRole: "label"
                    currentIndex: dialog.current(row.chat, row.choices)
                    Accessible.name: qsTr("Where %1 goes").arg(row.chat.name || "")
                    onActivated: (i) => {
                        const choice = row.choices[i]
                        // Shows the saved choice again until the hub says otherwise.
                        currentIndex = Qt.binding(() => dialog.current(row.chat, row.choices))
                        if (choice.to === "pick")
                            picker.openFor(row.chat.key, goesTo)
                        else
                            dialog.matchChosen(row.chat.key, choice.to, choice.chat)
                    }
                }
            }
        }
    }

    // Another Signal chat: a filtered list of the account's chats.
    Popup {
        id: picker
        property string key: ""
        // A person's or bot's chat goes to a direct chat or your notes, not a group;
        // a group or channel goes to a group.
        property bool oneToOne: false
        property bool group: false
        function openFor(key, anchor) {
            picker.key = key
            const row = dialog.chats.find(c => c.key === key)
            picker.oneToOne = row !== undefined && (row.kind === "Person" || row.kind === "Bot")
            picker.group = row !== undefined && (row.kind === "Group" || row.kind === "Channel")
            filter.text = ""
            const at = anchor.mapToItem(dialog.contentItem, 0, anchor.height)
            picker.x = Math.min(at.x, dialog.contentItem.width - picker.width)
            picker.y = Math.min(at.y, dialog.contentItem.height - picker.height)
            picker.open()
            filter.forceActiveFocus()
        }
        parent: dialog.contentItem
        width: 260
        height: 300
        padding: 6
        modal: true
        background: Rectangle {
            color: Theme.header
            radius: 6
            border.color: Theme.divider
        }

        ColumnLayout {
            anchors.fill: parent
            spacing: 4
            TextField {
                id: filter
                Layout.fillWidth: true
                placeholderText: qsTr("Find a Signal chat")
                selectByMouse: true
                Accessible.name: qsTr("Find a Signal chat")
                Keys.onReturnPressed: if (found.count > 0) found.itemAtIndex(0).choose()
            }
            ListView {
                id: found
                Layout.fillWidth: true
                Layout.fillHeight: true
                clip: true
                ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }
                model: {
                    const q = filter.text.trim().toLowerCase()
                    return dialog.targets.filter(t => (!picker.oneToOne || t.kind !== "group")
                        && (!picker.group || t.kind === "group")
                        && (q.length === 0 || t.title.toLowerCase().includes(q)))
                }
                delegate: ItemDelegate {
                    required property var modelData
                    width: ListView.view.width
                    text: modelData.title
                    function choose() {
                        dialog.matchChosen(picker.key, "signal", modelData.chat)
                        picker.close()
                    }
                    onClicked: choose()
                }
            }
        }
    }
}
