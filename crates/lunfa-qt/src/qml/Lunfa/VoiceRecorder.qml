// Records a voice note to the file the core named (voice_note_path). Loaded by a Loader
// in Composer.qml, so a Qt without QtMultimedia only loses the mic button.
//
// The file lives in the core's 0700 voice folder; the core sends and deletes it, or
// deletes it when the recording is thrown away. QML only writes it.
import QtQuick
import QtMultimedia

Item {
    id: voice

    // A microphone is there to record from.
    readonly property bool available: devices.audioInputs.length > 0
    // "m4a" (AAC in MPEG-4) where Qt can encode it, else "ogg" (Opus), else "".
    readonly property string extension: {
        var formats = recorder.mediaFormat.supportedFileFormats(MediaFormat.Encode)
        if (formats.indexOf(MediaFormat.MPEG4) >= 0)
            return "m4a"
        if (formats.indexOf(MediaFormat.Ogg) >= 0)
            return "ogg"
        return ""
    }
    readonly property bool recording: recorder.recorderState === MediaRecorder.RecordingState
    readonly property int durationMs: recorder.duration

    // The file is complete: send it.
    signal finished(int durationMs)
    // Recording stopped with an error: throw the file away.
    signal failed(string message)

    // True while stop() means "send" rather than "throw away".
    property bool keep: false

    function start(path) {
        var format = recorder.mediaFormat
        if (path.endsWith(".ogg")) {
            format.fileFormat = MediaFormat.Ogg
            format.audioCodec = MediaFormat.AudioCodec.Opus
        } else {
            format.fileFormat = MediaFormat.MPEG4
            format.audioCodec = MediaFormat.AudioCodec.AAC
        }
        recorder.mediaFormat = format
        recorder.outputLocation = "file://" + path
        voice.keep = true
        recorder.record()
    }
    // Stops and keeps the file (finished follows once it's written).
    function stop() {
        voice.keep = true
        recorder.stop()
    }
    // Stops and drops it: no finished.
    function cancel() {
        voice.keep = false
        recorder.stop()
    }

    MediaDevices { id: devices }

    CaptureSession {
        audioInput: AudioInput {}
        recorder: MediaRecorder {
            id: recorder
            // Speech: Signal's apps send mono at a modest bitrate.
            quality: MediaRecorder.NormalQuality
            audioChannelCount: 1
            onRecorderStateChanged: {
                if (recorderState === MediaRecorder.StoppedState && voice.keep) {
                    voice.keep = false
                    voice.finished(duration)
                }
            }
            onErrorOccurred: (error, errorString) => {
                voice.keep = false
                voice.failed(errorString)
            }
        }
    }
}
