// The safety number with the person in a direct chat (the header's shield, or a click on
// a "safety number changed" line): 60 digits to compare aloud and a code for their phone
// to scan. Verifying is done on the phone; this shows whether it was. The hub runs it
// (hub/safety.rs): `phase` is "" (closed), "loading", "shown" or "failed".
import QtQuick
import QtQuick.Controls.Fusion
import QtQuick.Layouts

Popup {
    id: dialog

    property string phase: ""
    property string name: ""
    property string digits: ""
    property string qr: ""
    // "default", "verified" or "unverified"
    property string verified: ""
    property bool changed: false
    property string problem: ""
    signal closeRequested()

    onPhaseChanged: {
        if (phase === "" && opened)
            close()
        else if (phase !== "" && !opened)
            open()
    }

    anchors.centerIn: Overlay.overlay
    width: Math.min(400, (parent ? parent.width : 400) - 48)
    modal: true
    focus: true
    padding: 20
    closePolicy: Popup.CloseOnEscape | Popup.CloseOnPressOutside
    onClosed: if (dialog.phase !== "") dialog.closeRequested()

    background: Rectangle {
        radius: 12
        color: Theme.sidebar
        border.color: Theme.divider
    }

    contentItem: ColumnLayout {
        spacing: 14

        IconText {
            icon: Theme.icon.shield
            text: qsTr("Safety number with %1").arg(dialog.name)
            pixelSize: 18
            weight: Font.DemiBold
            Accessible.role: Accessible.Heading
            Accessible.name: text
        }

        BusyIndicator {
            Layout.alignment: Qt.AlignHCenter
            running: dialog.phase === "loading"
            visible: running
        }

        Text {
            Layout.fillWidth: true
            visible: dialog.phase === "failed"
            text: dialog.problem
            textFormat: Text.PlainText
            color: Theme.danger
            font.pixelSize: Theme.fontBody
            wrapMode: Text.Wrap
        }

        // What it means, and whether it was checked.
        Text {
            Layout.fillWidth: true
            visible: dialog.phase === "shown"
            wrapMode: Text.Wrap
            textFormat: Text.PlainText
            color: dialog.changed ? Theme.danger : Theme.secondary
            font.pixelSize: Theme.fontBody
            text: dialog.verified === "verified"
                ? qsTr("You verified this number on your phone.")
                : dialog.changed
                ? qsTr("It changed: %1 may have reinstalled Signal or got a new phone. Compare it with them to be sure nobody is in between.").arg(dialog.name)
                : qsTr("Compare it with %1's phone, in person or on a call you trust. If both show the same, nobody is in between.").arg(dialog.name)
        }

        Image {
            Layout.alignment: Qt.AlignHCenter
            Layout.preferredWidth: 180
            Layout.preferredHeight: 180
            visible: dialog.phase === "shown" && dialog.qr.length > 0
            source: dialog.qr
            fillMode: Image.PreserveAspectFit
            smooth: false
            Accessible.role: Accessible.Graphic
            Accessible.name: qsTr("Code for %1's phone to scan").arg(dialog.name)
        }

        Text {
            Layout.alignment: Qt.AlignHCenter
            visible: dialog.phase === "shown"
            text: dialog.digits
            textFormat: Text.PlainText
            horizontalAlignment: Text.AlignHCenter
            color: Theme.text
            font.pixelSize: Theme.fontBody + 3
            font.family: "monospace"
            font.letterSpacing: 1
            lineHeight: 1.3
            Accessible.role: Accessible.StaticText
            Accessible.name: qsTr("Safety number: %1").arg(dialog.digits)
        }

        Text {
            Layout.fillWidth: true
            visible: dialog.phase === "shown" && dialog.verified !== "verified"
            wrapMode: Text.Wrap
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
            text: qsTr("To mark it verified, scan this code with Signal on your phone, in the chat with %1.").arg(dialog.name)
        }

        Button {
            Layout.alignment: Qt.AlignRight
            text: qsTr("Close")
            onClicked: dialog.close()
        }
    }
}
