// How far our files are uploading (#35), Telegram style: a ring that fills on a dark
// disc, over the picture. `progress` is 0..1 (the hub never lets it go back); below 0
// nothing is known yet, and it spins.
import QtQuick

Item {
    id: ring

    property real progress: -1
    // Eases toward the newest value, so 250 ms steps read as a smooth fill.
    property real shown: Math.max(0, progress)
    Behavior on shown { NumberAnimation { duration: 240; easing.type: Easing.OutCubic } }

    implicitWidth: 44
    implicitHeight: 44
    Accessible.role: Accessible.ProgressBar
    Accessible.name: progress >= 0 ? qsTr("Sending, %1%").arg(Math.round(progress * 100)) : qsTr("Sending")

    Rectangle {
        anchors.fill: parent
        radius: width / 2
        color: "#80000000"
    }

    // A Canvas, not a Shape: it draws with every Qt Quick backend, the software one too.
    Canvas {
        id: arc
        anchors.fill: parent
        anchors.margins: 5
        // A sliver while nothing is known, turning.
        RotationAnimation on rotation {
            running: ring.visible && ring.progress < 0
            from: 0; to: 360; duration: 1000; loops: Animation.Infinite
        }
        readonly property real sweep: ring.progress < 0 ? 0.25 : Math.max(0.01, ring.shown)
        onSweepChanged: requestPaint()
        onPaint: {
            const ctx = getContext("2d")
            ctx.reset()
            ctx.strokeStyle = "white"
            ctx.lineWidth = 3
            ctx.lineCap = "round"
            ctx.beginPath()
            const r = Math.min(width, height) / 2 - 2
            ctx.arc(width / 2, height / 2, r, -Math.PI / 2, -Math.PI / 2 + 2 * Math.PI * sweep, false)
            ctx.stroke()
        }
    }
}
