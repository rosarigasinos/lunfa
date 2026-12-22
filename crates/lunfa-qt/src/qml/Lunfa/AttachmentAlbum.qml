// A message's pictures, laid out together (#33). Rust decides the layout
// (attachments.rs: tile positions as fractions of the album); this file only draws it.
//
// Each tile shows, in order: the blurhash's colour with the file size, then the
// thumbnail. The tile never changes size, so nothing on screen moves as pictures arrive.
import QtQuick
import QtQuick.Controls

Item {
    id: album

    // The album from the message's `attachments` role: {width, ratio, tiles: [...]}.
    required property var info
    required property string messageKey
    // ConversationPane: thumbnail(), problem(), retry(), openPicture() and the
    // attachmentLoaded signal.
    required property var media

    // Gap between tiles, in pixels.
    readonly property real gap: 2

    Repeater {
        // A count, not the array: a new array for the same tiles (a state change) keeps
        // the tiles, and with them their loaded thumbnails.
        model: album.info ? album.info.tiles.length : 0

        delegate: Item {
            id: tile

            required property int index
            readonly property var spec: album.info ? album.info.tiles[index] : null
            readonly property string key: spec ? spec.key : ""
            readonly property string ident: album.messageKey + "\n" + key
            property string url: ""
            property string problem: ""
            readonly property bool failed: url.length === 0
                && (problem.length > 0 || (spec !== null && spec.state === "failed"))

            x: spec ? Math.round(spec.x * album.width) : 0
            y: spec ? Math.round(spec.y * album.height) : 0
            width: spec ? Math.round((spec.x + spec.w) * album.width) - x - (spec.x + spec.w < 0.999 ? album.gap : 0) : 0
            height: spec ? Math.round((spec.y + spec.h) * album.height) - y - (spec.y + spec.h < 0.999 ? album.gap : 0) : 0

            function refresh() {
                if (key.length === 0)
                    return
                url = album.media.thumbnail(album.messageKey, key)
                problem = url.length > 0 ? "" : album.media.problem(album.messageKey, key)
            }
            Component.onCompleted: refresh()
            // Delegates are reused for other messages (ListView.reuseItems).
            onIdentChanged: refresh()

            Connections {
                target: album.media
                // The hub is still busy while this runs: only take the values.
                function onAttachmentLoaded(message, attachment, url, problem) {
                    if (message === album.messageKey && attachment === tile.key) {
                        tile.url = url
                        tile.problem = problem
                    }
                }
            }

            // Placeholder: the blurhash's colour, or a neutral one...
            Rectangle {
                anchors.fill: parent
                color: tile.spec && tile.spec.color.length > 0 ? tile.spec.color : Theme.field
            }

            // ...and over it the blurhash itself: a tiny bitmap, stretched and smoothed.
            Image {
                anchors.fill: parent
                visible: picture.status !== Image.Ready || picture.opacity < 1
                source: tile.spec ? tile.spec.blur : ""
                fillMode: Image.Stretch
                smooth: true
                cache: false
            }

            Image {
                id: picture
                anchors.fill: parent
                source: tile.url
                fillMode: Image.PreserveAspectCrop
                asynchronous: true
                // Decode no bigger than the tile is drawn.
                sourceSize.width: Math.ceil(tile.width * Screen.devicePixelRatio)
                sourceSize.height: Math.ceil(tile.height * Screen.devicePixelRatio)
                opacity: status === Image.Ready ? 1 : 0
                Behavior on opacity { NumberAnimation { duration: 150 } }
            }

            // While loading: the size, on a dark pill.
            Rectangle {
                visible: picture.status !== Image.Ready && !tile.failed
                anchors { left: parent.left; top: parent.top; margins: 6 }
                width: sizeLabel.implicitWidth + 12
                height: sizeLabel.implicitHeight + 4
                radius: height / 2
                color: "#80000000"

                Text {
                    id: sizeLabel
                    anchors.centerIn: parent
                    text: tile.spec ? tile.spec.size : ""
                    color: "white"
                    font.pixelSize: Theme.fontSmall - 1
                }
            }

            // Failed: what went wrong, and a retry.
            Column {
                visible: tile.failed
                anchors.centerIn: parent
                width: parent.width - 12
                spacing: 4

                Rectangle {
                    anchors.horizontalCenter: parent.horizontalCenter
                    width: 36
                    height: 36
                    radius: 18
                    color: "#99000000"

                    Text {
                        anchors.centerIn: parent
                        text: "↻"
                        color: "white"
                        font.pixelSize: 20
                    }
                }

                Text {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    text: tile.problem.length > 0 ? tile.problem : qsTr("Couldn't load")
                    color: "white"
                    style: Text.Raised
                    styleColor: "#80000000"
                    wrapMode: Text.Wrap
                    font.pixelSize: Theme.fontSmall
                    font.weight: Font.DemiBold
                }
            }

            Accessible.role: Accessible.Button
            Accessible.name: tile.failed ? qsTr("Picture, couldn't load: retry") : qsTr("Open picture")
            Accessible.onPressAction: tileArea.clicked(null)

            MouseArea {
                id: tileArea
                anchors.fill: parent
                cursorShape: tile.failed || tile.url.length > 0 ? Qt.PointingHandCursor : Qt.ArrowCursor
                onClicked: {
                    if (tile.failed) {
                        tile.problem = ""
                        album.media.retry(album.messageKey, tile.key)
                    } else {
                        album.media.openPicture(album.messageKey, tile.key)
                    }
                }
            }
        }
    }
}
