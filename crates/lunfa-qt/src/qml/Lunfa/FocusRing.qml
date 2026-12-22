// The keyboard focus ring: drawn around its parent while the parent has the focus, which
// only Tab gives (a click on these custom controls doesn't take focus). Fusion's own
// controls draw theirs; this is for the hand-drawn ones.
import QtQuick

Rectangle {
    // Rounder for round things.
    property real ringRadius: 6

    anchors.fill: parent
    anchors.margins: -3
    radius: ringRadius + 3
    color: "transparent"
    border.color: Theme.accent
    border.width: 2
    visible: parent.activeFocus
    z: 100
}
