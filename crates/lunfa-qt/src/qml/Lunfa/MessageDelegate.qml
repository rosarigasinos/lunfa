// One message: an optional day header, then the bubble.
// Reads only its roles (timeline.rs, MessageRow).
import QtQuick
import QtQuick.Controls.Fusion

Item {
    id: message

    required property string key
    required property bool mine
    required property string sender
    required property string text
    required property string time
    required property string status
    required property bool show_sender
    required property string day
    required property bool grouped
    required property int tint
    // JSON from attachments.rs (`describe`), or empty.
    required property string attachments
    // ConversationPane: loads thumbnails and opens pictures.
    property var media: null
    // How to draw it, and what else it carries (#32; timeline.rs, extras_json).
    required property string kind
    required property string extras
    // "3 unread messages" on the first message that was unread when the chat opened.
    required property string unread

    readonly property var more: extras.length > 0 ? JSON.parse(extras) : ({})
    // How far our files are uploading, 0..1, or -1 (hub/uploads.rs, via the pane).
    readonly property real upload: media !== null && media.uploads[key] !== undefined
        ? media.uploads[key] : -1
    // Group changes, timer changes and calls: a centred line, not a bubble.
    readonly property bool isEvent: kind === "group_update" || kind === "timer" || kind === "call"
        || kind === "safety_number"
    readonly property bool isDeleted: kind === "deleted"
    readonly property bool isSticker: kind === "sticker"
    readonly property var reactions: more.reactions || []
    // View-once media (#38): {state: "unopened" | "viewed", media: "photo" | "video" | "media"}.
    readonly property var viewOnce: more.viewOnce !== undefined ? more.viewOnce : null
    readonly property bool canOpenOnce: viewOnce !== null && viewOnce.state === "unopened" && viewOnce.media === "photo"
    // Ours can't be opened, so it says what went rather than "Viewed".
    readonly property string viewOnceText: viewOnce === null ? ""
        : mine ? (viewOnce.media === "video" ? qsTr("View-once video") : qsTr("View-once photo"))
        : viewOnce.state === "viewed" ? qsTr("Viewed")
        : viewOnce.media === "photo" ? qsTr("View photo")
        : viewOnce.media === "video" ? qsTr("View-once video: open it on your phone")
        : qsTr("View-once media: open it on your phone")

    // Space left and right of the messages (ListView sets the delegate's x itself).
    property real sideMargin: 16
    readonly property real viewWidth: width - 2 * sideMargin

    readonly property real topGap: grouped ? 2 : 6
    readonly property real maxBubble: Math.min(Theme.bubbleMaxWidth, viewWidth * 0.72)

    readonly property var parsed: attachments.length > 0 ? JSON.parse(attachments) : null
    readonly property var album: parsed && parsed.album ? parsed.album : null
    readonly property var files: parsed ? parsed.files : []
    // A sticker with its image draws its emoji only as the image's fallback.
    readonly property bool stickerImage: isSticker && album !== null
    // A deleted message shows a line saying so instead of its text.
    readonly property bool hasText: (text.length > 0 && !stickerImage) || isDeleted
    // Only pictures: the time sits on the picture.
    readonly property bool mediaOnly: album !== null && !hasText && files.length === 0
        && more.quote === undefined && reactions.length === 0
    // Space between a picture and the bubble's edge.
    readonly property real mediaInset: 3
    // How wide a voice note or file row asks to be.
    readonly property real fileRowWidth: 240
    readonly property real albumWidth: album !== null ? Math.min(album.width, maxBubble - 2 * mediaInset) : 0

    implicitHeight: column.implicitHeight + topGap

    // The message menu (#36), at the bubble's corner when the keyboard asks, or at the
    // mouse after a right click.
    function openMenu(x, y) {
        if (message.media === null || message.isEvent)
            return
        if (x === undefined)
            message.media.openMenu(message.key, bubble, message.mine ? 0 : bubble.width, bubble.height / 2)
        else
            message.media.openMenu(message.key, null)
    }

    // What a screen reader says: who, what, when; "You" for ours, with how far it got.
    Accessible.role: Accessible.ListItem
    Accessible.name: (isEvent ? "" : (mine ? qsTr("You") : (sender.length > 0 ? sender : qsTr("Them"))) + ": ")
        + (isDeleted ? qsTr("This message was deleted")
           : text.length > 0 ? text
           : album !== null ? qsTr("Picture")
           : files.length > 0 ? files[0].name
           : isSticker ? qsTr("Sticker") : "")
        + ". " + time + (mine && status.length > 0 ? ", " + status : "")

    // A quote led here: the row lights up for a moment (ConversationPane, showMessage).
    Rectangle {
        anchors.fill: parent
        color: Theme.accent
        opacity: message.media !== null && message.media.flashKey === message.key ? 0.16 : 0
        visible: opacity > 0
        Behavior on opacity { NumberAnimation { duration: 400 } }
    }

    Column {
        id: column
        x: message.sideMargin
        y: message.topGap
        width: message.viewWidth
        spacing: 0

        // Day header
        Item {
            width: parent.width
            height: message.day.length > 0 ? dayLabel.height + 16 : 0
            visible: message.day.length > 0

            Rectangle {
                anchors.centerIn: parent
                width: dayLabel.implicitWidth + 20
                height: dayLabel.implicitHeight + 6
                radius: height / 2
                color: Theme.dayPill

                Text {
                    id: dayLabel
                    anchors.centerIn: parent
                    text: message.day
                    color: Theme.dark ? Theme.text : "#3d4650"
                    font.pixelSize: Theme.fontSmall
                    font.weight: Font.DemiBold
                }
            }
        }

        // The "unread messages" line, across the whole width (Telegram's bar).
        Item {
            width: parent.width
            height: visible ? unreadBand.height + 8 : 0
            visible: message.unread.length > 0
            Accessible.role: Accessible.StaticText
            Accessible.name: message.unread

            Rectangle {
                id: unreadBand
                x: -message.sideMargin
                y: 4
                width: parent.width + 2 * message.sideMargin
                height: unreadLabel.implicitHeight + 10
                color: Theme.dayPill

                Text {
                    id: unreadLabel
                    anchors.centerIn: parent
                    text: message.unread
                    color: Theme.dark ? Theme.text : "#3d4650"
                    font.pixelSize: Theme.fontSmall
                    font.weight: Font.DemiBold
                }
            }
        }

        // A group change or a call, centred like the day header.
        Item {
            width: parent.width
            visible: message.isEvent
            height: visible ? eventPill.height + 4 : 0

            Rectangle {
                id: eventPill
                anchors.centerIn: parent
                width: Math.min(parent.width - 40, eventRow.implicitWidth + 24)
                height: eventRow.implicitHeight + 8
                radius: height / 2
                color: Theme.dayPill

                // The icon in the icon font and the words in the normal one: a fallback
                // font for words in the icon font's place looks wrong.
                Row {
                    id: eventRow
                    anchors.centerIn: parent
                    spacing: 5
                    Text {
                        id: eventIcon
                        anchors.verticalCenter: parent.verticalCenter
                        visible: text.length > 0
                        text: message.kind === "call" ? Theme.icon.phone
                            : message.kind === "timer" ? Theme.icon.timer
                            : message.kind === "safety_number" ? Theme.icon.shieldAlert : ""
                        font.family: Theme.iconFont
                        font.pixelSize: Theme.fontSmall
                        color: eventLabel.color
                    }
                    Text {
                        id: eventLabel
                        width: Math.min(implicitWidth, eventPill.parent.width - 64
                            - (eventIcon.visible ? eventIcon.width + eventRow.spacing : 0))
                        // The core wrote this text ("Lucía added Ana"), but names come from
                        // strangers: plain text.
                        text: message.text
                            + (message.more.callActive === true ? "  ·  " + qsTr("In progress") : "")
                            + "  ·  " + message.time
                        textFormat: Text.PlainText
                        elide: Text.ElideRight
                        horizontalAlignment: Text.AlignHCenter
                        color: Theme.dark ? Theme.text : "#3d4650"
                        font.pixelSize: Theme.fontSmall
                    }
                }
                // A changed safety number in a chat with that person: click to see it.
                MouseArea {
                    anchors.fill: parent
                    enabled: message.kind === "safety_number" && message.media !== null
                        && message.media.kind === "direct"
                    cursorShape: enabled ? Qt.PointingHandCursor : Qt.ArrowCursor
                    Accessible.role: Accessible.Button
                    Accessible.name: qsTr("View safety number")
                    Accessible.ignored: !enabled
                    Accessible.onPressAction: if (enabled) message.media.safetyNumberRequested()
                    onClicked: message.media.safetyNumberRequested()
                }
            }
        }

        // Bubble
        Item {
            width: parent.width
            visible: !message.isEvent
            height: visible ? bubble.height : 0

            Rectangle {
                id: bubble

                // Right click: the message menu. Double click: reply (Telegram's way).
                // Taps leave links, quotes and pictures to their own handlers.
                TapHandler {
                    acceptedButtons: Qt.RightButton
                    onTapped: message.openMenu(0, 0)
                }
                TapHandler {
                    acceptedButtons: Qt.LeftButton
                    onDoubleTapped: if (message.media !== null) message.media.reply(message.key)
                }

                x: message.mine ? parent.width - width : 0
                width: message.album !== null
                    ? message.albumWidth + 2 * message.mediaInset
                    : Math.min(message.maxBubble, Math.max(message.hasText ? body.implicitWidth : 0,
                                                           nameText.visible ? nameText.implicitWidth : 0,
                                                           message.files.length > 0 ? message.fileRowWidth : 0,
                                                           onceRow.visible ? onceRow.implicitWidth : 0,
                                                           quote.visible ? quote.implicitWidth : 0,
                                                           reactionRow.visible ? reactionRow.implicitWidth : 0,
                                                           deliveryRow.visible ? deliveryRow.implicitWidth : 0,
                                                           resendRow.visible ? resendRow.implicitWidth : 0,
                                                           meta.implicitWidth) + 2 * Theme.bubblePadding)
                height: content.implicitHeight + content.y + (message.mediaOnly ? message.mediaInset : Theme.bubblePadding)
                radius: Theme.bubbleRadius
                // A sticker is drawn without a bubble.
                color: message.isSticker ? "transparent"
                    : message.mine ? Theme.bubbleMine : Theme.bubbleTheirs

                Column {
                    id: content
                    // Pictures sit close to the bubble's edge; text keeps its padding.
                    y: message.album !== null && !nameText.visible ? message.mediaInset : Theme.bubblePadding
                    width: bubble.width
                    spacing: 4

                    Text {
                        id: nameText
                        x: Theme.bubblePadding
                        visible: message.show_sender
                        text: message.sender
                        color: Theme.tint(message.tint)
                        font.pixelSize: Theme.fontSmall + 1
                        font.weight: Font.DemiBold
                        textFormat: Text.PlainText
                        elide: Text.ElideRight
                        width: Math.min(implicitWidth, bubble.width - 2 * Theme.bubblePadding)
                    }

                    AttachmentAlbum {
                        id: albumView
                        visible: message.album !== null
                        x: message.mediaInset
                        width: message.albumWidth
                        height: message.album !== null ? Math.round(message.albumWidth * message.album.ratio) : 0
                        info: message.album
                        messageKey: message.key
                        media: message.media
                        fallback: message.stickerImage ? message.text : ""

                        // Our pictures uploading (#35): a ring that fills as the core
                        // reports bytes sent; it spins until the first report.
                        UploadRing {
                            z: 2
                            anchors.centerIn: parent
                            visible: message.mine && message.status === "sending"
                            progress: message.upload
                        }

                        // Time and ticks on the picture when there is nothing under it.
                        Rectangle {
                            z: 1
                            visible: message.mediaOnly
                            anchors { right: parent.right; bottom: parent.bottom; margins: 6 }
                            width: overlayMeta.implicitWidth + 12
                            height: overlayMeta.implicitHeight + 4
                            radius: height / 2
                            color: "#80000000"

                            MessageMeta {
                                id: overlayMeta
                                anchors.centerIn: parent
                                time: message.time
                                status: message.status
                                mine: message.mine
                                disappears: message.more.disappears === true
                                onPicture: true
                            }
                        }
                    }

                    Column {
                        id: fileColumn
                        visible: message.files.length > 0
                        x: Theme.bubblePadding
                        width: bubble.width - 2 * Theme.bubblePadding
                        spacing: 4

                        Repeater {
                            model: message.files

                            // A GIF plays in the bubble; everything else is a row.
                            Loader {
                                id: fileItem
                                required property var modelData
                                width: fileColumn.width
                                sourceComponent: modelData.kind === "gif" && modelData.state !== "failed"
                                                 && modelData.state !== "not_imported"
                                                 ? gifComponent : rowComponent

                                Component {
                                    id: gifComponent
                                    GifTile {
                                        info: fileItem.modelData
                                        messageKey: message.key
                                        media: message.media
                                    }
                                }

                                Component {
                                    id: rowComponent
                                    AttachmentRow {
                                        info: fileItem.modelData
                                        mine: message.mine
                                        messageKey: message.key
                                        media: message.media
                                        // A file of ours uploading: a thin bar under it (#35).
                                        upload: message.mine && message.status === "sending" ? message.upload : -2
                                        onSaveRequested: {
                                            if (message.media !== null)
                                                message.media.saveAttachment(message.key, fileItem.modelData.key)
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // View-once (#38): opens once in the viewer, then reads "Viewed".
                    Row {
                        id: onceRow
                        visible: message.viewOnce !== null
                        x: Theme.bubblePadding
                        spacing: 8

                        Text {
                            anchors.verticalCenter: parent.verticalCenter
                            text: message.viewOnce !== null && message.viewOnce.media === "video" ? Theme.icon.video : "①"
                            // ① is in every text font; the video mark is an icon.
                            font.family: message.viewOnce !== null && message.viewOnce.media === "video" ? Theme.iconFont : Qt.application.font.family
                            color: message.canOpenOnce ? Theme.accent : Theme.secondary
                            font.pixelSize: Theme.fontBody + 2
                            Accessible.ignored: true
                        }
                        Text {
                            id: onceLabel
                            anchors.verticalCenter: parent.verticalCenter
                            text: message.viewOnceText
                            color: message.canOpenOnce ? (message.mine ? Theme.accentMine : Theme.accent) : (message.mine ? Theme.secondaryMine : Theme.secondary)
                            font.pixelSize: Theme.fontBody
                            font.weight: message.canOpenOnce ? Font.DemiBold : Font.Normal
                            font.italic: message.viewOnce !== null && message.viewOnce.state === "viewed"
                            Accessible.role: message.canOpenOnce ? Accessible.Button : Accessible.StaticText
                            Accessible.name: text
                            Accessible.onPressAction: if (message.canOpenOnce && message.media !== null) message.media.openViewOnce(message.key)

                            MouseArea {
                                anchors.fill: parent
                                enabled: message.canOpenOnce
                                cursorShape: Qt.PointingHandCursor
                                onClicked: if (message.media !== null) message.media.openViewOnce(message.key)
                            }
                        }
                    }

                    // The message it replies to.
                    QuoteBlock {
                        id: quote
                        visible: message.more.quote !== undefined
                        x: Theme.bubblePadding
                        width: bubble.width - 2 * Theme.bubblePadding
                        quote: message.more.quote || ({})
                        story: message.kind === "story_reply"
                        onActivated: (key) => { if (message.media !== null) message.media.jumpTo(key, message.key) }
                    }

                    // Message text is plain text: never rich text from strangers. With
                    // mentions or web links, Rust escapes every character and adds only
                    // the mention's markup and `<a href>` around http(s) links
                    // (timeline.rs, styled_with_mentions; links.rs).
                    Text {
                        id: body
                        // The find hit (#42): its whole text, escaped in Rust, with the
                        // matching words on a marker. Links come back when the find moves on.
                        readonly property string found: message.media !== null
                            && message.media.findKey === message.key && !message.isDeleted
                            ? message.media.findStyled(message.key) : ""
                        visible: message.hasText
                        x: Theme.bubblePadding
                        width: bubble.width - 2 * Theme.bubblePadding
                        text: message.isDeleted ? qsTr("This message was deleted")
                            : found.length > 0 ? found
                            : message.more.styled !== undefined
                                ? message.more.styled.replace(/color="mention"/g, 'color="' + Theme.accent + '"')
                                : message.text
                        textFormat: found.length > 0 ? Text.RichText
                            : message.more.styled !== undefined && !message.isDeleted
                            ? Text.StyledText : Text.PlainText
                        // A long link breaks anywhere rather than running out of the bubble.
                        wrapMode: Text.WrapAtWordBoundaryOrAnywhere
                        color: message.isDeleted ? Theme.secondary : Theme.text
                        linkColor: message.mine ? Theme.accentMine : Theme.accent
                        font.italic: message.isDeleted
                        font.pixelSize: message.isSticker ? 48 : Theme.fontBody
                        lineHeight: 1.1
                        // Opens in the browser. Rust only makes http(s) links; checked again.
                        onLinkActivated: (link) => {
                            if (/^https?:\/\//i.test(link))
                                Qt.openUrlExternally(link)
                        }
                        HoverHandler {
                            cursorShape: body.hoveredLink.length > 0 ? Qt.PointingHandCursor : Qt.ArrowCursor
                        }
                        ToolTip.visible: body.hoveredLink.length > 0
                        ToolTip.delay: 600
                        ToolTip.text: body.hoveredLink
                    }

                    ReactionRow {
                        id: reactionRow
                        visible: message.reactions.length > 0
                        x: Theme.bubblePadding
                        width: bubble.width - 2 * Theme.bubblePadding
                        reactions: message.reactions
                        onPicked: (emoji) => { if (message.media !== null) message.media.react(message.key, emoji) }
                    }

                    // Time and ticks
                    MessageMeta {
                        id: meta
                        visible: !message.mediaOnly
                        x: bubble.width - Theme.bubblePadding - implicitWidth
                        time: message.time
                        status: message.status
                        mine: message.mine
                        disappears: message.more.disappears === true
                    }

                    // Our text that didn't go: Retry sends it again at its own time,
                    // so it never shows twice for them (hub/resend.rs).
                    Row {
                        id: resendRow
                        visible: message.more.resend === true
                        x: Theme.bubblePadding
                        spacing: 6
                        Text {
                            text: qsTr("Not sent")
                            color: Theme.dangerMine
                            font.pixelSize: Theme.fontSmall
                        }
                        Text {
                            text: qsTr("Retry")
                            color: Theme.accentMine
                            font.pixelSize: Theme.fontSmall
                            font.bold: true
                            Accessible.role: Accessible.Button
                            Accessible.name: qsTr("Send it again")
                            Accessible.onPressAction: if (message.media !== null) message.media.retrySend(message.key)
                            MouseArea {
                                anchors.fill: parent
                                anchors.margins: -6
                                cursorShape: Qt.PointingHandCursor
                                onClicked: if (message.media !== null) message.media.retrySend(message.key)
                            }
                        }
                    }

                    // Our group message that missed someone (#255): who, and Retry.
                    Row {
                        id: deliveryRow
                        readonly property var delivery: message.more.delivery === undefined ? null : message.more.delivery
                        visible: delivery !== null
                        x: Theme.bubblePadding
                        spacing: 6
                        Text {
                            text: deliveryRow.delivery === null ? ""
                                : qsTr("Didn't reach %1").arg(deliveryRow.delivery.missed)
                            color: Theme.dangerMine
                            font.pixelSize: Theme.fontSmall
                            width: Math.min(implicitWidth, message.maxBubble - 2 * Theme.bubblePadding
                                            - (retryText.visible ? retryText.implicitWidth + 6 : 0))
                            elide: Text.ElideRight
                        }
                        Text {
                            id: retryText
                            visible: deliveryRow.delivery !== null && deliveryRow.delivery.retry !== false
                            text: qsTr("Retry")
                            color: Theme.accentMine
                            font.pixelSize: Theme.fontSmall
                            font.bold: true
                            Accessible.role: Accessible.Button
                            Accessible.name: qsTr("Send again to the people it missed")
                            Accessible.onPressAction: if (message.media !== null) message.media.retrySend(message.key)
                            MouseArea {
                                anchors.fill: parent
                                anchors.margins: -6
                                cursorShape: Qt.PointingHandCursor
                                onClicked: if (message.media !== null) message.media.retrySend(message.key)
                            }
                        }
                    }
                }
            }
        }
    }
}
