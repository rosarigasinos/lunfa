// A message's time and, for ours, its ticks. ⏱ when it disappears (#38).
import QtQuick

Row {
    id: meta

    property string time: ""
    property string status: ""
    property bool mine: false
    property bool disappears: false
    // Drawn on a picture's dark pill: white text.
    property bool onPicture: false

    spacing: 4

    Text {
        visible: meta.disappears
        text: "⏱"
        color: meta.onPicture ? "white" : (meta.mine ? Theme.secondaryMine : Theme.secondary)
        font.pixelSize: Theme.fontSmall - 1
        Accessible.name: qsTr("Disappears")
    }

    Text {
        text: meta.time
        color: meta.onPicture ? "white" : (meta.mine ? Theme.secondaryMine : Theme.secondary)
        font.pixelSize: Theme.fontSmall - 1
    }

    Text {
        visible: meta.mine && meta.status.length > 0
        text: {
            switch (meta.status) {
            case "sending": return "◷"
            case "sent": return "✓"
            case "delivered":
            case "read": return "✓✓"
            case "failed": return qsTr("! Not sent")
            default: return ""
            }
        }
        // Only ours have ticks: the colours for our bubble.
        color: meta.status === "read" ? (meta.onPicture ? "#9fd0ff" : Theme.accentMine)
             : meta.status === "failed" ? Theme.dangerMine
             : (meta.onPicture ? "white" : Theme.secondaryMine)
        font.pixelSize: Theme.fontSmall - 1
        font.weight: Font.DemiBold
    }
}
