// An icon from the bundled icon font followed by words in the normal font. One Text in
// the icon font would draw the words in whatever fallback font Qt picks (often a
// monospace one), so the two are separate.
import QtQuick

Row {
    id: iconText

    property string icon: ""
    property string text: ""
    property color color: Theme.text
    property int pixelSize: Theme.fontSmall
    property int iconPixelSize: pixelSize
    property int weight: Font.Normal

    spacing: 4

    Text {
        anchors.verticalCenter: parent.verticalCenter
        visible: iconText.icon.length > 0
        text: iconText.icon
        font.family: Theme.iconFont
        font.pixelSize: iconText.iconPixelSize
        color: iconText.color
    }
    Text {
        anchors.verticalCenter: parent.verticalCenter
        visible: iconText.text.length > 0
        text: iconText.text
        textFormat: Text.PlainText
        font.pixelSize: iconText.pixelSize
        font.weight: iconText.weight
        color: iconText.color
    }
}
