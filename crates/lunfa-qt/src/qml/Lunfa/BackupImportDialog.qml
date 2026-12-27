// Import a Signal backup (#45, on the core's #254): the SignalBackups folder a phone or
// Signal Desktop made, the account's recovery key, then the import's progress and
// result. The key goes to the hub once and the field is cleared; it is never shown
// unless the person asks.
import QtQuick
import QtQuick.Controls.Fusion
import QtQuick.Layouts

Dialog {
    id: dialog

    // From the hub: "" (folder and key), "starting", "importing", "copying",
    // "cancelling", "stopped", "done", "failed".
    property string state_: ""
    property string folder: ""
    property string progress: ""
    property string problem: ""
    // What copying the photos and files costs, and what the backup lacks (#272).
    property string media: ""
    property string missing: ""
    property bool copy: true
    // How far the copy is, 0..1; below 0 while there's nothing to measure.
    property real fraction: -1
    readonly property bool busy: state_ === "starting" || state_ === "importing"
        || state_ === "copying" || state_ === "cancelling"

    signal folderRequested()
    signal copyChosen(bool copy)
    signal cancelRequested()
    // function(key) -> whether the import started; the field clears only then.
    property var start: function (key) { return false }
    signal closed_()

    // Centred across, but its top stays put as lines come and go, so the key field and
    // the Import button don't move under the pointer.
    x: parent ? Math.round((parent.width - width) / 2) : 0
    y: parent ? Math.round(Math.max(24, parent.height * 0.18)) : 0
    modal: true
    // A click beside it doesn't close it: the result would go unseen (QA, #273).
    closePolicy: Popup.CloseOnEscape
    width: Math.min(parent ? parent.width - 48 : 560, 560)
    padding: 20
    topPadding: 8
    title: qsTr("Import a Signal backup")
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
    footer: Pane {
        background: Item {}
        padding: 12
        RowLayout {
            anchors.fill: parent
            spacing: 6
            Button {
                text: dialog.state_ === "cancelling" ? qsTr("Stopping…") : qsTr("Stop import")
                visible: dialog.state_ === "importing" || dialog.state_ === "copying"
                    || dialog.state_ === "cancelling"
                enabled: dialog.state_ !== "cancelling"
                onClicked: dialog.cancelRequested()
            }
            Item { Layout.fillWidth: true }
            Button {
                text: dialog.state_ === "done" ? qsTr("Done") : qsTr("Close")
                onClicked: dialog.close()
            }
            Button {
                text: qsTr("Import")
                visible: dialog.state_ === ""
                enabled: dialog.folder.length > 0 && keyField.text.trim().length > 0
                highlighted: true
                onClicked: dialog.submit()
            }
        }
    }
    onClosed: {
        keyField.clear()
        keyField.echoMode = TextInput.Password
        dialog.closed_()
    }

    function submit() {
        if (dialog.start(keyField.text))
            keyField.clear()
    }

    ColumnLayout {
        width: parent.width
        spacing: 12

        // Step 1: what to pick and the key.
        Label {
            Layout.fillWidth: true
            visible: dialog.state_ === ""
            wrapMode: Text.Wrap
            color: Theme.text
            text: qsTr("Bring this account's history in from a Signal on-device backup, with its photos and files. Pick the SignalBackups folder Signal made on your phone or computer (copy it here first), and type the account's recovery key.")
        }
        RowLayout {
            Layout.fillWidth: true
            visible: dialog.state_ === ""
            spacing: 8
            Button {
                text: dialog.folder.length > 0 ? qsTr("Change folder…") : qsTr("Choose backup folder…")
                onClicked: dialog.folderRequested()
            }
            Label {
                Layout.fillWidth: true
                text: dialog.folder
                color: Theme.secondary
                elide: Text.ElideMiddle
            }
        }
        // The photos and files: what a copy costs, and the choice to leave them.
        Label {
            Layout.fillWidth: true
            visible: dialog.state_ === "" && dialog.media.length > 0
            wrapMode: Text.Wrap
            color: Theme.text
            text: dialog.media
        }
        ColumnLayout {
            Layout.fillWidth: true
            visible: dialog.state_ === "" && dialog.media.length > 0
                && !dialog.media.endsWith("…")
            spacing: 0
            RadioButton {
                text: qsTr("Copy them into Lunfa")
                checked: dialog.copy
                onClicked: dialog.copyChosen(true)
            }
            RadioButton {
                text: qsTr("Leave them in the backup folder (they stop loading if it moves)")
                checked: !dialog.copy
                onClicked: dialog.copyChosen(false)
            }
        }
        RowLayout {
            Layout.fillWidth: true
            visible: dialog.state_ === "" && dialog.missing.length > 0
            spacing: 6
            Label {
                Layout.alignment: Qt.AlignTop
                color: Theme.secondary
                font.pixelSize: Theme.fontSmall
                text: Theme.icon.warning
                font.family: Theme.iconFont
            }
            Label {
                Layout.fillWidth: true
                wrapMode: Text.Wrap
                color: Theme.secondary
                font.pixelSize: Theme.fontSmall
                text: dialog.missing
            }
        }
        RowLayout {
            Layout.fillWidth: true
            visible: dialog.state_ === ""
            spacing: 6
            TextField {
                id: keyField
                Layout.fillWidth: true
                placeholderText: qsTr("Recovery key (64 letters and digits)")
                echoMode: TextInput.Password
                inputMethodHints: Qt.ImhSensitiveData | Qt.ImhNoPredictiveText
                Accessible.name: qsTr("Recovery key")
                onAccepted: if (dialog.folder.length > 0) dialog.submit()
            }
            Button {
                text: keyField.echoMode === TextInput.Password ? qsTr("Show") : qsTr("Hide")
                onClicked: keyField.echoMode = keyField.echoMode === TextInput.Password
                    ? TextInput.Normal : TextInput.Password
            }
        }
        Label {
            Layout.fillWidth: true
            visible: dialog.state_ === ""
            wrapMode: Text.Wrap
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
            text: qsTr("Signal shows the recovery key under Settings › Chats › Backups. Lunfa only uses it to open the backup and never saves it. Messages already here are kept: importing again adds nothing twice.")
        }

        // Working, done or stopped.
        Label {
            Layout.fillWidth: true
            visible: dialog.state_ !== "" && dialog.state_ !== "failed"
            wrapMode: Text.Wrap
            color: Theme.text
            text: dialog.state_ === "starting" ? qsTr("Opening the backup…") : dialog.progress
        }
        ProgressBar {
            Layout.fillWidth: true
            visible: dialog.busy
            indeterminate: dialog.fraction < 0
            value: Math.max(0, dialog.fraction)
            Accessible.name: qsTr("Importing")
        }
        Label {
            Layout.fillWidth: true
            visible: dialog.busy
            wrapMode: Text.Wrap
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
            text: qsTr("You can close this and keep using Lunfa: the import goes on, and the chats appear when it's done. Stopping keeps what was imported.")
        }

        Label {
            Layout.fillWidth: true
            visible: dialog.problem.length > 0
            wrapMode: Text.Wrap
            color: Theme.danger
            text: dialog.problem
        }
    }
}
