// Import a Signal backup (#45, on the core's #254): the SignalBackups folder a phone or
// Signal Desktop made, the account's recovery key, then the import's progress and
// result. The key goes to the hub once and the field is cleared; it is never shown
// unless the person asks.
import QtQuick
import QtQuick.Controls.Fusion
import QtQuick.Layouts

Dialog {
    id: dialog

    // From the hub: "" (folder and key), "starting", "importing", "done", "failed".
    property string state_: ""
    property string folder: ""
    property string progress: ""
    property string problem: ""
    readonly property bool busy: state_ === "starting" || state_ === "importing"

    signal folderRequested()
    // function(key) -> whether the import started; the field clears only then.
    property var start: function (key) { return false }
    signal closed_()

    // Centred across, but its top stays put as lines come and go, so the key field and
    // the Import button don't move under the pointer.
    x: parent ? Math.round((parent.width - width) / 2) : 0
    y: parent ? Math.round(Math.max(24, parent.height * 0.18)) : 0
    modal: true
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
            indeterminate: true
            Accessible.name: qsTr("Importing")
        }
        Label {
            Layout.fillWidth: true
            visible: dialog.busy
            wrapMode: Text.Wrap
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
            text: qsTr("You can close this and keep using Lunfa: the import goes on, and the chats appear when it's done.")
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
