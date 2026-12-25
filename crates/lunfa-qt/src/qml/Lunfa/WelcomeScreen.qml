// First run (#213): no Signal account is linked yet. One button opens the link dialog.
import QtQuick
import QtQuick.Controls.Fusion

Rectangle {
    id: welcome

    // Signal's staging servers: test accounts only (debug builds).
    property bool staging: false

    signal linkRequested()

    color: Theme.backdrop

    onVisibleChanged: if (visible) linkButton.forceActiveFocus()

    // Clicks and wheel turns stop here.
    // a11y: only blocks input to what's behind; the controls below carry the names
    MouseArea { anchors.fill: parent; acceptedButtons: Qt.AllButtons; onWheel: (wheel) => wheel.accepted = true }

    Column {
        anchors.centerIn: parent
        width: Math.min(440, welcome.width - 48)
        spacing: 16

        Image {
            anchors.horizontalCenter: parent.horizontalCenter
            source: "icons/tray.svg"
            sourceSize.width: 72
            sourceSize.height: 72
            Accessible.ignored: true
        }

        Text {
            width: parent.width
            horizontalAlignment: Text.AlignHCenter
            text: qsTr("Welcome to Lunfa")
            color: Theme.text
            font.pixelSize: 24
            font.weight: Font.DemiBold
            Accessible.role: Accessible.Heading
            Accessible.name: text
        }

        Text {
            width: parent.width
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.Wrap
            text: qsTr("Link Lunfa to your Signal account by scanning a code with your phone. Lunfa is an unofficial client, not made by Signal.")
            color: Theme.secondary
            font.pixelSize: Theme.fontBody
        }

        Text {
            width: parent.width
            visible: welcome.staging
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.Wrap
            text: qsTr("This build uses Signal's staging servers: link a test account.")
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
        }

        Button {
            id: linkButton
            anchors.horizontalCenter: parent.horizontalCenter
            text: qsTr("Link your phone")
            highlighted: true
            // The one thing to do here: filled, and bigger than a dialog button.
            leftPadding: 28
            rightPadding: 28
            topPadding: 10
            bottomPadding: 10
            font.pixelSize: Theme.fontBody
            onClicked: welcome.linkRequested()
            contentItem: Text {
                text: linkButton.text
                font: linkButton.font
                color: "white"
                horizontalAlignment: Text.AlignHCenter
                verticalAlignment: Text.AlignVCenter
            }
            background: Rectangle {
                radius: 8
                color: linkButton.down ? Qt.darker(Theme.accentFill, 1.15) : Theme.accentFill
                border.width: linkButton.visualFocus ? 2 : 0
                border.color: Theme.text
            }
        }
    }
}
