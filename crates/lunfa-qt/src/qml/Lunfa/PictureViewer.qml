// A picture over the whole window (#33): the thumbnail at once, then the whole picture
// when it arrives. Click anywhere or press Esc to close. Reads only its properties;
// Main.qml binds them to the hub.
import QtQuick
import QtQuick.Controls

Rectangle {
    id: viewer

    property bool open: false
    // data: URLs, or empty.
    property string source: ""
    property string preview: ""
    property string problem: ""
    // The picture's size, if known (0 otherwise), and its blurhash colour.
    property int pictureWidth: 0
    property int pictureHeight: 0
    property string placeholder: ""
    // A view-once photo (#38): no Save as…, and a note that it's gone once closed.
    property bool once: false

    signal closeRequested()
    // Save as… was clicked.
    signal saveRequested()

    // The whole picture is on screen.
    readonly property bool loaded: open && full.status === Image.Ready && full.opacity === 1

    visible: open
    color: "#e6000000"
    focus: open

    Keys.onEscapePressed: viewer.closeRequested()

    // The frame the picture fills: its shape, as large as fits with a margin.
    readonly property real ratio: pictureWidth > 0 && pictureHeight > 0
        ? pictureWidth / pictureHeight
        : (full.status === Image.Ready ? full.implicitWidth / Math.max(1, full.implicitHeight)
           : (thumb.status === Image.Ready ? thumb.implicitWidth / Math.max(1, thumb.implicitHeight) : 1))
    readonly property real maxW: width - 80
    readonly property real maxH: height - 80
    // Never blown up past twice the picture's own size.
    readonly property real natural: pictureWidth > 0 ? pictureWidth * 2 : maxW

    Item {
        id: frame
        anchors.centerIn: parent
        width: Math.min(viewer.maxW, viewer.maxH * viewer.ratio, viewer.natural)
        height: width / viewer.ratio

        Rectangle {
            anchors.fill: parent
            visible: thumb.status !== Image.Ready && full.opacity < 1
            color: viewer.placeholder.length > 0 ? viewer.placeholder : Theme.field
        }

        Image {
            id: thumb
            anchors.fill: parent
            source: viewer.preview
            fillMode: Image.PreserveAspectFit
            asynchronous: true
            smooth: true
            // Under the whole picture until it has faded in.
            visible: full.opacity < 1
        }

        Image {
            id: full
            anchors.fill: parent
            source: viewer.source
            fillMode: Image.PreserveAspectFit
            asynchronous: true
            // Not kept in Qt's image cache once the viewer closes.
            cache: false
            sourceSize.width: Math.ceil(frame.width * Screen.devicePixelRatio)
            sourceSize.height: Math.ceil(frame.height * Screen.devicePixelRatio)
            opacity: status === Image.Ready ? 1 : 0
            Behavior on opacity { NumberAnimation { duration: 150 } }
        }

        BusyIndicator {
            anchors.centerIn: parent
            running: viewer.open && viewer.problem.length === 0 && full.status !== Image.Ready
            visible: running
        }

        Rectangle {
            visible: viewer.problem.length > 0
            anchors.centerIn: parent
            width: problemText.implicitWidth + 24
            height: problemText.implicitHeight + 12
            radius: height / 2
            color: "#cc000000"

            Text {
                id: problemText
                anchors.centerIn: parent
                text: viewer.problem
                color: "white"
                textFormat: Text.PlainText
                font.pixelSize: Theme.fontBody
            }
        }
    }

    Text {
        anchors { top: parent.top; right: parent.right; margins: 16 }
        text: Theme.icon.close
        font.family: Theme.iconFont
        color: "white"
        font.pixelSize: 20
        Accessible.role: Accessible.Button
        Accessible.name: qsTr("Close picture")
        Accessible.onPressAction: viewer.closeRequested()
    }

    // a11y: backdrop (Esc and the ✕ close it)
    MouseArea {
        anchors.fill: parent
        onClicked: viewer.closeRequested()
        // Keep scrolling from reaching the timeline underneath.
        onWheel: (wheel) => wheel.accepted = true
    }

    // Above the click-to-close area.
    Text {
        visible: viewer.once
        anchors { top: parent.top; horizontalCenter: parent.horizontalCenter; topMargin: 16 }
        text: qsTr("View-once photo: it's gone when you close it.")
        color: "white"
        font.pixelSize: Theme.fontBody
    }

    ToolButton {
        visible: !viewer.once
        anchors { top: parent.top; right: parent.right; topMargin: 8; rightMargin: 48 }
        text: Theme.icon.download
        font.family: Theme.iconFont
        font.pixelSize: 20
        palette.buttonText: "white"
        Accessible.name: qsTr("Save as…")
        ToolTip.visible: hovered
        ToolTip.delay: 300
        ToolTip.text: qsTr("Save as…")
        onClicked: viewer.saveRequested()
    }
}
