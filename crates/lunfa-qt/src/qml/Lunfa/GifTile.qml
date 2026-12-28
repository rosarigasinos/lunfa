// A GIF in its bubble: Signal sends a GIF as a short silent MP4, and it plays here,
// muted and looped, as on the phone. Reads the row Rust made (attachments.rs, FileRow,
// kind "gif"). The hub serves it on loopback while the tile exists (hub/gif.rs): the
// tile asks when it is made and lets go when it goes, and `gifs` holds the URLs that
// play now. Until one plays (and if Qt Multimedia is missing) a still placeholder shows.
// A click opens it in the video viewer.
import QtQuick

Item {
    id: tile

    required property var info
    property string messageKey: ""
    // The conversation pane: its `gifs` and its show/hide/open calls.
    property var media: null

    readonly property string url: media !== null ? (media.gifs[messageKey + "\n" + info.key] || "") : ""
    readonly property real ratio: info.ratio > 0 ? Math.min(Math.max(info.ratio, 0.4), 1.6) : 0.75

    implicitWidth: 240
    implicitHeight: Math.round(width * ratio)

    Component.onCompleted: if (media !== null) media.showGif(messageKey, info.key)
    Component.onDestruction: if (media !== null) media.hideGif(messageKey, info.key)

    Rectangle {
        anchors.fill: parent
        radius: 8
        color: Theme.accentFill
        opacity: 0.35
    }

    Loader {
        id: player
        anchors.fill: parent
        active: tile.url !== ""
        source: "GifPlayer.qml"
        onLoaded: item.source = Qt.binding(() => tile.url)
    }

    // "GIF", in a corner, while it plays too (as Signal shows it).
    Rectangle {
        anchors { left: parent.left; bottom: parent.bottom; margins: 6 }
        width: gifLabel.implicitWidth + 12
        height: gifLabel.implicitHeight + 4
        radius: height / 2
        color: "#99202020"

        Text {
            id: gifLabel
            anchors.centerIn: parent
            text: qsTr("GIF")
            color: "white"
            font.pixelSize: Theme.fontSmall
            font.weight: Font.DemiBold
        }
    }

    // a11y: the tile is a button that opens the viewer
    MouseArea {
        anchors.fill: parent
        cursorShape: Qt.PointingHandCursor
        enabled: tile.media !== null
        onClicked: tile.media.openVideo(tile.messageKey, tile.info.key)
        Accessible.role: Accessible.Button
        Accessible.name: qsTr("GIF, open in the viewer")
        Accessible.onPressAction: tile.media.openVideo(tile.messageKey, tile.info.key)
    }
}
