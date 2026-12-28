// Plays a GIF's loopback URL muted (no audio output) and looped. Loaded by GifTile only
// when there is a URL, so a Qt without Qt Multimedia keeps the still placeholder.
import QtQuick
import QtMultimedia

Item {
    id: gif

    property url source
    readonly property bool playing: media.playbackState === MediaPlayer.PlayingState

    MediaPlayer {
        id: media
        source: gif.source
        loops: MediaPlayer.Infinite
        videoOutput: output
        onSourceChanged: if (gif.source.toString() !== "") play()
    }

    VideoOutput {
        id: output
        anchors.fill: parent
        fillMode: VideoOutput.PreserveAspectCrop
    }
}
