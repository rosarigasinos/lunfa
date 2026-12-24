// The app lock's screen (#44): covers the whole window while Lunfa is locked, or while
// startup needs the passphrase to open the databases. Nothing else is drawn meanwhile
// (Main.qml hides the page), so no chat, name or picture shows behind it.
//
// The passphrase goes to the hub on Enter or Unlock, and the field empties at once: QML
// never keeps it. The hub checks it (lock.rs); `busy` while the core does (about 1 s).
import QtQuick
import QtQuick.Controls.Fusion

Rectangle {
    id: lock

    // "startup": the passphrase opens the databases; "locked": the window was locked.
    property string cover: ""
    property bool busy: false
    property string problem: ""

    signal unlockRequested(string passphrase)

    color: Theme.backdrop

    function submit() {
        if (lock.busy)
            return
        const text = field.text
        field.text = ""
        lock.unlockRequested(text)
    }

    // The field has the keys whenever the screen shows.
    onVisibleChanged: if (visible) field.forceActiveFocus()
    onBusyChanged: if (!busy && visible) field.forceActiveFocus()

    // Clicks and wheel turns stop here.
    // a11y: only blocks input to what's behind; the controls below carry the names
    MouseArea { anchors.fill: parent; acceptedButtons: Qt.AllButtons; onWheel: (wheel) => wheel.accepted = true }

    Rectangle {
        id: card
        anchors.centerIn: parent
        width: Math.min(400, lock.width - 48)
        height: column.implicitHeight + 56
        radius: 12
        color: Theme.sidebar
        border.color: Theme.divider

        Column {
            id: column
            anchors { left: parent.left; right: parent.right; top: parent.top; margins: 28 }
            spacing: 14

            Image {
                anchors.horizontalCenter: parent.horizontalCenter
                source: "icons/tray.svg"
                sourceSize.width: 56
                sourceSize.height: 56
                Accessible.ignored: true
            }

            Text {
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                text: lock.cover === "startup" ? qsTr("Enter your passphrase") : qsTr("Lunfa is locked")
                color: Theme.text
                font.pixelSize: 20
                font.weight: Font.DemiBold
                Accessible.role: Accessible.Heading
                Accessible.name: text
            }

            Text {
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.Wrap
                color: Theme.secondary
                font.pixelSize: Theme.fontBody
                text: lock.cover === "startup"
                    ? qsTr("Your accounts are protected by the app lock's passphrase.")
                    : qsTr("Messages still arrive while it's locked. Notifications don't say who sent them.")
            }

            TextField {
                id: field
                width: parent.width
                echoMode: TextInput.Password
                passwordCharacter: "•"
                placeholderText: qsTr("Passphrase")
                enabled: !lock.busy
                inputMethodHints: Qt.ImhSensitiveData | Qt.ImhNoPredictiveText | Qt.ImhNoAutoUppercase
                color: Theme.text
                topPadding: 8
                bottomPadding: 8
                background: Rectangle {
                    radius: 6
                    color: Theme.field
                    border.color: field.activeFocus ? Theme.accent : Theme.divider
                }
                Accessible.name: qsTr("Passphrase")
                onAccepted: lock.submit()
            }

            Text {
                width: parent.width
                visible: lock.problem !== ""
                text: lock.problem
                wrapMode: Text.Wrap
                color: Theme.danger
                font.pixelSize: Theme.fontSmall
                Accessible.role: Accessible.AlertMessage
                Accessible.name: text
            }

            Item {
                width: parent.width
                height: unlockButton.implicitHeight

                BusyIndicator {
                    anchors { right: unlockButton.left; rightMargin: 8; verticalCenter: parent.verticalCenter }
                    width: 28
                    height: 28
                    running: lock.busy
                    visible: lock.busy
                    Accessible.name: qsTr("Checking the passphrase")
                }
                Button {
                    id: unlockButton
                    anchors.right: parent.right
                    text: qsTr("Unlock")
                    highlighted: true
                    enabled: !lock.busy
                    onClicked: lock.submit()
                }
            }

            Text {
                width: parent.width
                wrapMode: Text.Wrap
                color: Theme.secondary
                font.pixelSize: Theme.fontSmall
                text: qsTr("Forgot it? Nobody can recover it: you would link this computer again, and what Lunfa kept here could not be opened.")
            }
        }
    }
}
