// The startup screen: each step of SPEC.md's startup with its time, and what failed.
//
// It shows only while there is nothing else to show (before the chats are read), when a
// step failed, or when an account didn't open; Main.qml waits a moment before showing it,
// so a fast start never flashes it. Every value comes from the hub (startup.rs); the
// buttons report back with signals.
import QtQuick
import QtQuick.Controls.Fusion

Rectangle {
    id: screen

    // The step under way: -1 before the first, 5 once ready (startup.rs, STEPS).
    property int step: -1
    // Each step's time in ms; -1 for a step not started.
    property var stepMs: []
    // What failed, newest last; the first is the failed step's reason while it lasts.
    property var errors: []
    // A step failed, and startup waits for Retry.
    property bool failed: false
    // The step an account failed in, or -1: marked ✕ even once startup went on.
    property int errorStep: -1
    // Startup is over (ready).
    readonly property bool done: screen.step >= 5
    // This run's newest log lines, once Show log asked for them.
    property string log: ""

    signal continueRequested()
    signal retryRequested()
    signal logRequested()

    color: Theme.backdrop

    // Clicks and wheel events stop here, not on the chats underneath.
    MouseArea { anchors.fill: parent; acceptedButtons: Qt.AllButtons; onWheel: (wheel) => wheel.accepted = true }

    readonly property var labels: [
        qsTr("Unlocking the keyring"),
        qsTr("Opening your messages"),
        qsTr("Showing your chats"),
        qsTr("Connecting to Signal"),
        qsTr("Receiving new messages"),
    ]

    // "0.4 s", "12 s", "1 min 5 s".
    function duration(ms) {
        if (ms < 0)
            return ""
        if (ms < 10000)
            return qsTr("%1 s").arg((ms / 1000).toFixed(1))
        const s = Math.floor(ms / 1000)
        if (s < 60)
            return qsTr("%1 s").arg(s)
        return qsTr("%1 min %2 s").arg(Math.floor(s / 60)).arg(s % 60)
    }

    Rectangle {
        id: card
        anchors.centerIn: parent
        width: Math.min(440, screen.width - 48)
        height: column.implicitHeight + 48
        radius: 12
        color: Theme.sidebar
        border.color: Theme.divider

        Column {
            id: column
            anchors { left: parent.left; right: parent.right; top: parent.top; margins: 24 }
            spacing: 14

            Column {
                width: parent.width
                spacing: 4

                Text {
                    text: "Lunfa"
                    color: Theme.text
                    font.pixelSize: 22
                    font.weight: Font.DemiBold
                }
                Text {
                    width: parent.width
                    wrapMode: Text.Wrap
                    color: Theme.secondary
                    font.pixelSize: Theme.fontBody
                    text: screen.failed
                        ? qsTr("Startup stopped.")
                        : (screen.done ? qsTr("Started, but not everything opened.") : qsTr("Starting…"))
                }
            }

            Column {
                width: parent.width
                spacing: 2

                Repeater {
                    model: screen.labels.length

                    delegate: Item {
                        id: row
                        required property int index
                        readonly property bool isFailed: (index === screen.step && screen.failed)
                            || index === screen.errorStep
                        readonly property bool isDone: index < screen.step && !isFailed
                        readonly property bool isActive: index === screen.step
                        readonly property int ms: screen.stepMs.length > index ? screen.stepMs[index] : -1

                        width: column.width
                        height: 30

                        // ✓ done, spinner under way, ✕ failed, ○ not yet.
                        Item {
                            id: mark
                            anchors { left: parent.left; verticalCenter: parent.verticalCenter }
                            width: 20; height: 20

                            Text {
                                anchors.centerIn: parent
                                visible: !row.isActive || row.isFailed
                                text: row.isFailed ? Theme.icon.close : (row.isDone ? Theme.icon.check : "○")
                                font.family: Theme.iconFont
                                color: row.isFailed ? Theme.danger : (row.isDone ? Theme.accent : Theme.badgeMuted)
                                font.pixelSize: 14
                                font.weight: Font.DemiBold
                            }
                            BusyIndicator {
                                anchors.centerIn: parent
                                width: 20; height: 20
                                visible: row.isActive && !row.isFailed
                                running: visible
                            }
                        }

                        Text {
                            anchors { left: mark.right; leftMargin: 10; right: time.left; rightMargin: 8; verticalCenter: parent.verticalCenter }
                            elide: Text.ElideRight
                            text: screen.labels[row.index]
                            color: row.isFailed ? Theme.danger : (row.isDone || row.isActive ? Theme.text : Theme.secondary)
                            font.pixelSize: Theme.fontBody
                            font.weight: row.isActive ? Font.DemiBold : Font.Normal
                        }

                        Text {
                            id: time
                            anchors { right: parent.right; verticalCenter: parent.verticalCenter }
                            // A step the core skipped shows no time.
                            text: (row.isActive || ((row.isDone || row.isFailed) && row.ms > 0)) ? screen.duration(row.ms) : ""
                            color: Theme.secondary
                            font.pixelSize: Theme.fontSmall
                            font.features: ({ "tnum": 1 })
                        }
                    }
                }
            }

            // The KeePassXC case that made Flare hang (SPEC.md, Startup): say where to
            // look while the keyring step takes long.
            Text {
                width: parent.width
                visible: screen.step === 0 && !screen.failed
                    && screen.stepMs.length > 0 && screen.stepMs[0] >= 3000
                wrapMode: Text.Wrap
                color: Theme.secondary
                font.pixelSize: Theme.fontSmall
                text: Qt.platform.os === "linux"
                    ? qsTr("Waiting for the keyring. If it asks to unlock or to allow access, answer it. With KeePassXC, check that a group is exposed to Secret Service. Lunfa gives up after 60 s.")
                    : qsTr("Waiting for the keyring. If it asks to unlock or to allow access, answer it. Lunfa gives up after 60 s.")
            }

            // What failed, in the core's words.
            Rectangle {
                width: parent.width
                visible: screen.errors.length > 0
                height: errorColumn.implicitHeight + 20
                radius: 8
                color: Theme.dangerSoft

                Column {
                    id: errorColumn
                    anchors { left: parent.left; right: parent.right; top: parent.top; margins: 10 }
                    spacing: 6

                    Repeater {
                        model: screen.errors
                        delegate: TextEdit {
                            required property string modelData
                            width: errorColumn.width
                            text: modelData
                            readOnly: true
                            selectByMouse: true
                            wrapMode: TextEdit.Wrap
                            color: Theme.text
                            font.pixelSize: Theme.fontSmall
                        }
                    }
                }
            }

            // Show log: this run's lines, selectable, so they can be copied into an issue.
            // They hold no message text, numbers or keys (lunfa_core::logging).
            ScrollView {
                id: logView
                property bool open: false
                width: parent.width
                height: 180
                visible: open && screen.log.length > 0
                clip: true

                TextArea {
                    text: screen.log
                    readOnly: true
                    selectByMouse: true
                    wrapMode: TextEdit.WrapAnywhere
                    font.family: "monospace"
                    font.pixelSize: 11
                    color: Theme.text
                    background: Rectangle { color: Theme.field; radius: 6 }
                }
            }

            Row {
                anchors.right: parent.right
                spacing: 8
                visible: screen.failed || screen.errors.length > 0

                Button {
                    text: logView.open ? qsTr("Hide log") : qsTr("Show log")
                    flat: true
                    onClicked: {
                        logView.open = !logView.open
                        if (logView.open)
                            screen.logRequested()
                    }
                }
                Button {
                    visible: screen.failed || (screen.done && screen.errors.length > 0)
                    text: qsTr("Retry")
                    highlighted: true
                    onClicked: screen.retryRequested()
                }
                Button {
                    visible: screen.done && !screen.failed
                    text: qsTr("Continue without it")
                    highlighted: true
                    onClicked: screen.continueRequested()
                }
            }
        }
    }
}
