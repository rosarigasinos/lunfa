// Make a Signal backup (#284, on the core's #281 and #282): a folder, what restoring it
// does and what it leaves out, then the backup's progress and what it holds. Signal for
// Android or iOS restores it when installed again, with the account's recovery key.
import QtQuick
import QtQuick.Controls.Fusion
import QtQuick.Layouts

Dialog {
    id: dialog

    // From the hub: "" (folder step), "starting", "waiting", "writing", "checking",
    // "done", "failed".
    property string state_: ""
    property string folder: ""
    property string progress: ""
    property string problem: ""
    // How far the writing is, 0..1; below 0 while there's nothing to measure.
    property real fraction: -1
    readonly property bool busy: state_ === "starting" || state_ === "waiting"
        || state_ === "writing" || state_ === "checking"

    signal folderRequested()
    signal startRequested()
    signal closed_()

    // Centred across, its top fixed as lines come and go (as the import's, #266).
    x: parent ? Math.round((parent.width - width) / 2) : 0
    y: parent ? Math.round(Math.max(24, parent.height * 0.12)) : 0
    modal: true
    // A click beside it doesn't close it: the result would go unseen.
    closePolicy: Popup.CloseOnEscape
    width: Math.min(parent ? parent.width - 48 : 580, 580)
    padding: 20
    topPadding: 8
    title: qsTr("Make a Signal backup")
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
                objectName: "backupMakeButton"
                text: qsTr("Make backup")
                visible: dialog.state_ === ""
                enabled: dialog.folder.length > 0 && understood.checked
                highlighted: true
                onClicked: dialog.startRequested()
            }
        }
    }
    onOpened: understood.checked = false
    onClosed: dialog.closed_()

    ColumnLayout {
        width: parent.width
        spacing: 12

        // Step 1: what it is, what a restore does, and where it goes.
        Label {
            Layout.fillWidth: true
            visible: dialog.state_ === ""
            wrapMode: Text.Wrap
            color: Theme.text
            text: qsTr("Save this account's chats in Signal's own backup format, so Signal on a new phone can restore them. It opens with your recovery key, the one Signal shows under Settings › Chats › Backups.")
        }

        // The warning: a restore replaces the phone's history with Lunfa's, which is less.
        Rectangle {
            Layout.fillWidth: true
            visible: dialog.state_ === ""
            implicitHeight: warning.implicitHeight + 24
            radius: 6
            color: Theme.dangerSoft
            Accessible.role: Accessible.StaticText
            Accessible.name: warningTitle.text + " " + warningText.text
            ColumnLayout {
                id: warning
                anchors { left: parent.left; right: parent.right; top: parent.top; margins: 12 }
                spacing: 6
                Label {
                    id: warningTitle
                    Layout.fillWidth: true
                    wrapMode: Text.Wrap
                    color: Theme.danger
                    font.bold: true
                    text: qsTr("Restoring it replaces everything on that phone")
                }
                Label {
                    id: warningText
                    Layout.fillWidth: true
                    wrapMode: Text.Wrap
                    color: Theme.text
                    text: qsTr("A phone that restores this backup keeps only what's in it, and Lunfa has less than your phone. Use it when the phone's own backup is gone, not to sync. It leaves out:")
                }
                Label {
                    Layout.fillWidth: true
                    wrapMode: Text.Wrap
                    color: Theme.text
                    textFormat: Text.PlainText
                    text: qsTr("• Photos and files older than what Lunfa got when it was linked (about 45 days), unless they were imported\n• Stickers, call lines and group changes\n• Disappearing messages that go within a day, and view-once media\n• Chats imported from Telegram\n• Some settings, chat colours, wallpapers and sticker packs")
                }
            }
        }

        RowLayout {
            Layout.fillWidth: true
            visible: dialog.state_ === ""
            spacing: 8
            Button {
                text: dialog.folder.length > 0 ? qsTr("Change folder…") : qsTr("Choose folder…")
                onClicked: dialog.folderRequested()
            }
            Label {
                Layout.fillWidth: true
                textFormat: Text.PlainText
                text: dialog.folder.length > 0 ? dialog.folder
                    : qsTr("It goes in a SignalBackups folder there")
                color: Theme.secondary
                elide: Text.ElideMiddle
            }
        }
        CheckBox {
            id: understood
            objectName: "backupMakeUnderstood"
            Layout.fillWidth: true
            visible: dialog.state_ === ""
            text: qsTr("I understand that restoring it replaces the phone's history")
        }

        // Working, or done.
        Label {
            Layout.fillWidth: true
            visible: dialog.state_ !== "" && dialog.state_ !== "failed"
            wrapMode: Text.Wrap
            color: Theme.text
            textFormat: Text.PlainText
            text: dialog.state_ === "starting" && dialog.progress.length === 0
                ? qsTr("Starting…") : dialog.progress
        }
        ProgressBar {
            Layout.fillWidth: true
            visible: dialog.busy
            indeterminate: dialog.fraction < 0
            value: Math.max(0, dialog.fraction)
            Accessible.name: qsTr("Making the backup")
        }
        Label {
            Layout.fillWidth: true
            visible: dialog.busy
            wrapMode: Text.Wrap
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
            text: qsTr("You can close this and keep using Lunfa: the backup goes on. Nothing is kept unless it's complete and Signal's reader accepts it.")
        }
        RowLayout {
            Layout.fillWidth: true
            visible: dialog.state_ === "done"
            spacing: 8
            Label {
                Layout.fillWidth: true
                textFormat: Text.PlainText
                text: dialog.folder
                color: Theme.secondary
                elide: Text.ElideMiddle
            }
        }
        Label {
            Layout.fillWidth: true
            visible: dialog.state_ === "done"
            wrapMode: Text.Wrap
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
            text: qsTr("To restore it, copy the whole SignalBackups folder to the new phone and choose to restore from an on-device backup while setting Signal up.")
        }

        Label {
            Layout.fillWidth: true
            visible: dialog.problem.length > 0
            wrapMode: Text.Wrap
            color: Theme.danger
            textFormat: Text.PlainText
            text: dialog.problem
        }
    }
}
