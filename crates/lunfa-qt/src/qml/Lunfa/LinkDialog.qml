// Linking an account (#213): the device name and history choice, then the QR code to scan
// with the phone, the steps, a countdown and Cancel. Opened from the welcome screen and
// from "Add account" in the menu.
//
// The hub runs it (hub/link.rs): `phase` is "" (not linking: the form), "waiting",
// "showing" (the code is up) or "failed" (`problem` says why). The code arrives as a
// `data:` URL drawn from memory (linking.rs); nothing is written to disk.
import QtQuick
import QtQuick.Controls.Fusion
import QtQuick.Layouts

Popup {
    id: dialog

    property string phase: ""
    property string qr: ""
    property string problem: ""
    property string countdown: ""
    // Linking an unlinked account again (#50): its name; "" for a new account.
    property string relinkName: ""
    readonly property bool again: relinkName.length > 0

    signal startRequested(string deviceName, bool history)
    signal cancelRequested()
    // Each second while the code shows, for the countdown.
    signal ticked()

    // A link was running when the dialog last looked: going back to "" then means it
    // linked (or was cancelled), so the dialog closes onto the account.
    property bool running: false

    onPhaseChanged: {
        const nowRunning = phase === "waiting" || phase === "showing"
        if (dialog.running && phase === "" && dialog.opened)
            dialog.close()
        dialog.running = nowRunning
    }

    function begin() {
        nameField.text = qsTr("Lunfa")
        // Linking again keeps the chats here: the phone's history is only for a new one.
        historySwitch.checked = !dialog.again
        dialog.open()
    }

    function start() {
        dialog.startRequested(nameField.text, historySwitch.checked)
    }

    anchors.centerIn: Overlay.overlay
    width: Math.min(560, (parent ? parent.width : 560) - 48)
    modal: true
    focus: true
    padding: 28
    closePolicy: Popup.CloseOnEscape
    onOpened: if (dialog.phase === "") nameField.forceActiveFocus()
    // Esc or Close while a link runs stops it.
    onClosed: if (dialog.phase !== "") dialog.cancelRequested()

    background: Rectangle {
        radius: 12
        color: Theme.sidebar
        border.color: Theme.divider
    }

    Timer {
        interval: 1000
        repeat: true
        running: dialog.opened && dialog.phase === "showing"
        onTriggered: dialog.ticked()
    }

    contentItem: ColumnLayout {
        spacing: 14

        Text {
            Layout.fillWidth: true
            text: dialog.phase === "showing" ? qsTr("Scan this code with your phone")
                : dialog.again ? qsTr("Link %1 again").arg(dialog.relinkName) : qsTr("Link your phone")
            color: Theme.text
            font.pixelSize: 20
            font.weight: Font.DemiBold
            wrapMode: Text.Wrap
            Accessible.role: Accessible.Heading
            Accessible.name: text
        }

        // ---------------------------------------------------------------- the form
        Text {
            Layout.fillWidth: true
            visible: dialog.phase === ""
            text: dialog.again
                ? qsTr("Scan the code with the same phone as before. The chats already here stay; new messages arrive and you can send again.")
                : qsTr("Lunfa becomes a linked device of your Signal account, like Signal Desktop. Your phone stays the main device.")
            color: Theme.secondary
            font.pixelSize: Theme.fontBody
            wrapMode: Text.Wrap
        }

        Text {
            visible: dialog.phase === ""
            text: qsTr("Device name, as your phone lists it")
            color: Theme.text
            font.pixelSize: Theme.fontSmall
        }

        TextField {
            id: nameField
            Layout.fillWidth: true
            visible: dialog.phase === ""
            maximumLength: 50
            color: Theme.text
            topPadding: 8
            bottomPadding: 8
            background: Rectangle {
                radius: 6
                color: Theme.field
                border.color: nameField.activeFocus ? Theme.accent : Theme.divider
            }
            Accessible.name: qsTr("Device name")
            onAccepted: dialog.start()
        }

        Switch {
            id: historySwitch
            Layout.fillWidth: true
            visible: dialog.phase === ""
            checked: true
            text: qsTr("Import history if your phone sends it")
            Accessible.name: text
        }

        Text {
            Layout.fillWidth: true
            visible: dialog.phase === ""
            text: historySwitch.checked
                ? qsTr("Your phone asks whether to transfer your message history. It can take a few minutes. Disappearing and view-once messages stay behind.")
                : dialog.again ? qsTr("The chats here stay. Messages sent while unlinked may be missing.")
                : qsTr("Only new messages arrive here.")
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
            wrapMode: Text.Wrap
        }

        // ---------------------------------------------------------------- waiting
        RowLayout {
            visible: dialog.phase === "waiting"
            spacing: 10
            BusyIndicator {
                Layout.preferredWidth: 28
                Layout.preferredHeight: 28
                running: dialog.phase === "waiting"
                Accessible.name: qsTr("Getting a code")
            }
            Text {
                text: qsTr("Getting a code from Signal…")
                color: Theme.secondary
                font.pixelSize: Theme.fontBody
            }
        }

        // ---------------------------------------------------------------- the code
        RowLayout {
            Layout.fillWidth: true
            visible: dialog.phase === "showing"
            spacing: 24

            // White around the code whatever the theme: phones read dark on light best.
            Rectangle {
                Layout.preferredWidth: 236
                Layout.preferredHeight: 236
                Layout.alignment: Qt.AlignTop
                color: "#ffffff"
                radius: 8

                Image {
                    anchors.fill: parent
                    anchors.margins: 4
                    source: dialog.qr
                    smooth: false
                    fillMode: Image.PreserveAspectFit
                    Accessible.role: Accessible.Graphic
                    Accessible.name: qsTr("QR code to scan with Signal on your phone")
                }
            }

            ColumnLayout {
                Layout.fillWidth: true
                Layout.alignment: Qt.AlignTop
                spacing: 10

                Repeater {
                    model: [
                        qsTr("Open Signal on your phone."),
                        qsTr("Go to Settings, then Linked devices."),
                        qsTr("Tap + (Link new device), and point the phone at this code."),
                        historySwitch.checked
                            ? qsTr("When it asks, choose Transfer message history.")
                            : qsTr("When it asks, choose not to transfer history.")
                    ]
                    delegate: RowLayout {
                        id: step
                        required property string modelData
                        required property int index
                        Layout.fillWidth: true
                        spacing: 8
                        Text {
                            Layout.alignment: Qt.AlignTop
                            text: (step.index + 1) + "."
                            color: Theme.accent
                            font.pixelSize: Theme.fontBody
                            font.weight: Font.DemiBold
                        }
                        Text {
                            Layout.fillWidth: true
                            text: step.modelData
                            color: Theme.text
                            font.pixelSize: Theme.fontBody
                            wrapMode: Text.Wrap
                        }
                    }
                }

                Text {
                    Layout.topMargin: 6
                    // Signal drops an unscanned code after about 90 s; the core sends a new one.
                    text: qsTr("A new code comes in %1 if this one isn't scanned").arg(dialog.countdown)
                    color: Theme.secondary
                    font.pixelSize: Theme.fontSmall
                    Accessible.role: Accessible.StaticText
                    Accessible.name: text
                }
            }
        }

        // ---------------------------------------------------------------- failed
        Text {
            Layout.fillWidth: true
            visible: dialog.phase === "failed"
            text: dialog.problem
            color: Theme.danger
            font.pixelSize: Theme.fontBody
            wrapMode: Text.Wrap
            Accessible.role: Accessible.AlertMessage
            Accessible.name: text
        }

        // ---------------------------------------------------------------- buttons
        RowLayout {
            Layout.fillWidth: true
            Layout.topMargin: 6
            spacing: 8

            Item { Layout.fillWidth: true }

            Button {
                text: dialog.phase === "failed" ? qsTr("Close") : qsTr("Cancel")
                onClicked: dialog.close()
            }
            Button {
                visible: dialog.phase === "" || dialog.phase === "failed"
                text: dialog.phase === "failed" ? qsTr("Try again") : qsTr("Show the code")
                highlighted: true
                onClicked: dialog.start()
            }
        }
    }
}
