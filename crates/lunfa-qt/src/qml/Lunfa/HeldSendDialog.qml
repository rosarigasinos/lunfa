// A send the core held because someone's safety number changed: say so, and offer
// Signal's choice. "Send anyway" accepts the new number and sends the same message
// again; Cancel leaves it failed. The hub runs it (hub/safety.rs).
import QtQuick
import QtQuick.Controls.Fusion
import QtQuick.Layouts

Popup {
    id: dialog

    property bool held: false
    // "Ana", or "Ana and Bruno"; "" while the hub asks the core who it is.
    property string names: ""
    property bool canAccept: false
    property bool accepting: false
    // The open chat is with one person: their number can be shown.
    property bool direct: false
    signal sendAnywayRequested()
    signal cancelRequested()
    signal viewRequested()

    onHeldChanged: {
        if (held && !opened)
            open()
        else if (!held && opened)
            close()
    }

    anchors.centerIn: Overlay.overlay
    width: Math.min(420, (parent ? parent.width : 420) - 48)
    modal: true
    focus: true
    padding: 20
    closePolicy: Popup.CloseOnEscape
    onClosed: if (dialog.held) dialog.cancelRequested()

    background: Rectangle {
        radius: 12
        color: Theme.sidebar
        border.color: Theme.divider
    }

    contentItem: ColumnLayout {
        spacing: 14

        IconText {
            icon: Theme.icon.shieldAlert
            text: qsTr("Safety number changed")
            color: Theme.danger
            pixelSize: 18
            weight: Font.DemiBold
            Accessible.role: Accessible.Heading
            Accessible.name: text
        }

        BusyIndicator {
            Layout.alignment: Qt.AlignHCenter
            running: dialog.names.length === 0 || dialog.accepting
            visible: running
        }

        Text {
            Layout.fillWidth: true
            visible: dialog.names.length > 0
            wrapMode: Text.Wrap
            textFormat: Text.PlainText
            color: Theme.text
            font.pixelSize: Theme.fontBody
            text: qsTr("Your message wasn't sent. The safety number with %1 changed: they may have reinstalled Signal or got a new phone, or someone may be in between. Send it anyway if you trust this, or check the number with them first.").arg(dialog.names)
        }

        RowLayout {
            Layout.fillWidth: true
            spacing: 8
            Button {
                visible: dialog.direct
                text: qsTr("View safety number")
                enabled: !dialog.accepting
                onClicked: dialog.viewRequested()
            }
            Item { Layout.fillWidth: true }
            Button {
                text: qsTr("Cancel")
                enabled: !dialog.accepting
                onClicked: dialog.close()
            }
            Button {
                text: qsTr("Send anyway")
                highlighted: true
                enabled: dialog.canAccept && !dialog.accepting
                onClicked: dialog.sendAnywayRequested()
            }
        }
    }
}
