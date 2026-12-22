// A round avatar with initials. Note to Self gets a bookmark instead.
import QtQuick
import QtQuick.Shapes

Rectangle {
    id: avatar

    property string initials: ""
    property int tint: 0
    property bool noteToSelf: false
    property int size: Theme.avatarSize

    width: size
    height: size
    radius: size / 2
    color: noteToSelf ? Theme.accentFill : Theme.tint(tint)

    Text {
        anchors.centerIn: parent
        visible: !avatar.noteToSelf
        text: avatar.initials
        color: "white"
        font.pixelSize: Math.round(avatar.size * 0.38)
        font.weight: Font.DemiBold
    }

    // A bookmark, drawn so it needs no icon font.
    Shape {
        visible: avatar.noteToSelf
        anchors.centerIn: parent
        width: avatar.size * 0.34
        height: avatar.size * 0.44
        preferredRendererType: Shape.CurveRenderer

        ShapePath {
            fillColor: "white"
            strokeWidth: -1
            startX: 0; startY: 0
            PathLine { x: avatar.size * 0.34; y: 0 }
            PathLine { x: avatar.size * 0.34; y: avatar.size * 0.44 }
            PathLine { x: avatar.size * 0.17; y: avatar.size * 0.31 }
            PathLine { x: 0; y: avatar.size * 0.44 }
            PathLine { x: 0; y: 0 }
        }
    }
}
