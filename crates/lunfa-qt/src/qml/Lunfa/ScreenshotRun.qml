// Screenshot runs (`lunfa --screenshot <path>`, what `cargo smoke` drives): wait `delay`
// ms, do the steps of `mode`, then save one frame to `path` and quit. A check that fails
// logs why and quits with 1.
//
// The modes are a table: main.rs (screenshot_mode) turns each `--screenshot-*` flag into
// a mode name and its argument, and `modes` below says what that mode does. A new mode
// is one entry there and, if it needs more steps than a click, one Timer here.
import QtQuick
import QtQuick.Controls.Fusion

Item {
    id: run

    required property var appWindow
    required property Item page
    required property var chatList
    required property var conversation
    required property var viewer
    // The video viewer's Loader (Main.qml).
    required property var video
    required property var settingsScreen
    required property var shortcutsSheet
    // Empty: not a screenshot run, and nothing here runs.
    required property string path
    required property int delay
    required property string mode
    required property string arg

    // What each mode does once the delay is over. `arg` is the mode's flag value.
    readonly property var modes: ({
        // Just the window.
        "": (arg) => run.takeScreenshot(),
        // `--screenshot-search <text>`: type this into the chat search first.
        "search": (arg) => {
            run.chatList.startSearch(arg)
            Qt.callLater(run.takeScreenshot)
        },
        // `--screenshot-search-from <text>`: search for it from the first person called
        // "ana", in the last 12 months, and fail unless both chips show and it finds some
        // (#42).
        "search-from": (arg) => {
            run.chatList.startSearch(arg)
            // Now, not after the field's typing pause, so the filters join these words.
            run.appWindow.hub.searchMessages(arg, "")
            const people = run.chatList.searchPeople("ana")
            if (people.length === 0) {
                console.error("no one called ana to search from")
                Qt.exit(1)
                return
            }
            run.appWindow.hub.setSearchSender(people[0].chat)
            run.appWindow.hub.setSearchDates("year")
            searchFromCheck.start()
        },
        // `--screenshot-search-account <text>`: search for it in the second account only,
        // and fail unless the account chip shows and it finds some (#42).
        "search-account": (arg) => {
            run.chatList.startSearch(arg)
            run.appWindow.hub.searchMessages(arg, "")
            const accounts = run.chatList.searchAccounts
            if (accounts.length < 2) {
                console.error("the account chip needs two accounts (--demo-two-accounts)")
                Qt.exit(1)
                return
            }
            searchAccountCheck.want = accounts[1].id
            run.appWindow.hub.setSearchAccount(accounts[1].id)
            searchAccountCheck.start()
        },
        // `--screenshot-scroll-check`: scroll up, switch chats and back, and fail unless
        // the chat opens where it was left (#41).
        "scroll-check": (arg) => scrollCheck.start(),
        // `--screenshot-settings`: open the settings screen, waiting for search's keys.
        // `--screenshot-real-account`: the settings at the real-account switch.
        "real-account": (arg) => {
            run.settingsScreen.open()
            realAccountShot.start()
        },
        "settings": (arg) => {
            run.settingsScreen.open()
            run.settingsScreen.listen("search")
            settingsShot.start()
        },
        // `--screenshot-edit-jump`: click the newest quote, start editing our last
        // message, and fail unless the quoted message lights up and the edit bar shows (#41).
        "edit-jump": (arg) => editJumpCheck.start(),
        // `--screenshot-compose`: open the message menu on the newest message, then reply
        // to the newest message from someone else and react to it, and fail unless the
        // menu opened, the reply bar shows and our reaction is drawn (#36).
        "compose": (arg) => composeCheck.start(),
        // `--screenshot-backup`: import the demo's made-up Signal backup, photos and files
        // copied, and fail unless it finishes (#45; the demo takes about 5 s).
        "backup": (arg) => {
            run.grabbed = run.appWindow.contentItem.parent.parent
            run.appWindow.openBackupImport()
            run.appWindow.hub.chooseBackupFolder("demo:backup")
            if (!run.appWindow.hub.startBackupImport("0".repeat(64))) {
                console.error("the backup import did not start")
                Qt.exit(1)
            }
            backupCheck.start()
        },
        // `--screenshot-new-chat`: open the new-chat dialog and filter it to "val"; fail
        // unless Valentina, who has no chat yet, is the one left.
        "new-chat": (arg) => {
            run.grabbed = run.appWindow.contentItem.parent.parent
            run.appWindow.openNewChat()
            run.appWindow.hub.filterNewChat("val")
            newChatCheck.start()
        },
        // `--screenshot-backup-make`: make a Signal backup in the demo's folder, and fail
        // unless it finishes (#284; the demo takes about 5 s).
        "backup-make": (arg) => {
            run.grabbed = run.appWindow.contentItem.parent.parent
            run.appWindow.openBackupMake()
            run.appWindow.hub.chooseBackupMakeFolder("demo:backup-target")
            run.appWindow.hub.startBackupMake()
            backupMakeCheck.start()
        },
        // `--screenshot-forward`: Forward… on the newest message that can go, pick two
        // chats, and fail unless the dialog counts them.
        "forward": (arg) => {
            run.grabbed = run.appWindow.contentItem.parent.parent
            const hub = run.appWindow.hub
            const key = run.conversation.loadedKeys().find((k) => run.appWindow.openForward(k))
            const rows = key === undefined ? [] : JSON.parse(hub.forwardTargets)
            if (rows.length < 2 || !hub.toggleForwardTarget(rows[0].chat) || !hub.toggleForwardTarget(rows[1].chat)
                    || hub.forwardPicked !== 2 || hub.forwardState !== "picking") {
                console.error("the forward dialog did not pick two chats: " + hub.forwardState + " " + hub.forwardTargets)
                Qt.exit(1)
                return
            }
            Qt.callLater(run.takeScreenshot)
        },
        // `--screenshot-safety-held`: with Ana's safety number changed, send to her, and
        // fail unless the send is held and the dialog names her.
        "safety-held": (arg) => {
            run.grabbed = run.appWindow.contentItem.parent.parent
            if (!run.appWindow.hub.sendText("hola")) {
                console.error("the send did not start")
                Qt.exit(1)
                return
            }
            safetyCheck.held = true
            safetyCheck.start()
        },
        // `--screenshot-safety-number`: the shield's view of Ana's (changed) number.
        "safety-number": (arg) => {
            run.grabbed = run.appWindow.contentItem.parent.parent
            run.appWindow.hub.showSafetyNumber()
            safetyCheck.held = false
            safetyCheck.start()
        },
        // `--screenshot-find`: find in the open chat, step to the second hit, and fail
        // unless the bar counts it (#42).
        "find": (arg) => {
            run.conversation.openFind("lago")
            findCheck.start()
        },
        // `--screenshot-telegram`: Import from Telegram on the demo's made-up export, and
        // fail unless its chats show (#87).
        "telegram": (arg) => {
            // The dialog is a popup, drawn above the page: grab the whole window.
            run.grabbed = run.appWindow.contentItem.parent.parent
            run.appWindow.openTelegramImport()
            run.appWindow.hub.stageTelegram("demo:telegram")
            telegramCheck.start()
        },
        // `--screenshot-shortcuts`: open the cheat sheet.
        "shortcuts": (arg) => {
            run.shortcutsSheet.open()
            Qt.callLater(run.takeScreenshot)
        },
        // `--screenshot-failed-send <text>`: send it (the send must fail), then check that
        // the error shows and covers no message, at the smallest and a large window size
        // (#60), and that it closes when another chat opens.
        "failed-send": (arg) => {
            run.appWindow.hub.sendText(arg)
            screenshotChecks.start()
        },
        // `--screenshot-open-picture <message>/<attachment>`: open that picture in the
        // viewer, and fail unless the whole picture shows (#33).
        "open-picture": (arg) => {
            const parts = arg.split("/")
            run.appWindow.hub.openPicture(parts[0], parts[1] || "")
            pictureCheck.start()
        },
        // `--screenshot-video`: play a video, and fail unless it plays past 1 s
        // and a decoded frame reached the video sink (#237): proves Qt Multimedia and its
        // FFmpeg backend decode H.264 and AAC here. The software renderer of offscreen
        // runs can't draw video, so the screenshot shows no picture; a real window does.
        // `--screenshot-video <message>/<attachment>`: that video of the open chat.
        "video": (arg) => {
            const parts = arg.split("/")
            run.appWindow.hub.openVideo(parts[0], parts[1] || "")
            videoCheck.start()
        },
        // `--screenshot-emoji`: pick 🧉 once, open the composer's emoji picker, and fail
        // unless it opens with 🧉 in its recent tab.
        "emoji": (arg) => {
            run.grabbed = run.appWindow.contentItem.parent.parent
            run.appWindow.hub.emojiUsed("🧉")
            run.conversation.openEmoji()
            emojiCheck.start()
        },
    })

    Timer {
        id: emojiCheck
        interval: 400
        onTriggered: {
            const tabs = JSON.parse(run.appWindow.hub.emojiSections())
            if (!run.conversation.emojiOpen || tabs[0].id !== "recent" || tabs[0].emoji[0] !== "🧉") {
                console.error("the emoji picker did not open with 🧉 in its recent tab")
                Qt.exit(1)
                return
            }
            run.takeScreenshot()
        }
    }

    Timer {
        interval: run.delay
        running: run.path.length > 0
        onTriggered: {
            const start = run.modes[run.mode]
            if (start === undefined) {
                console.error("unknown screenshot mode: " + run.mode)
                Qt.exit(1)
                return
            }
            start(run.arg)
        }
    }

    // `--screenshot-settings`: once the rows have wrapped to their width, show the end.
    Timer {
        id: settingsShot
        interval: 300
        onTriggered: {
            run.settingsScreen.scrollToEnd()
            Qt.callLater(run.takeScreenshot)
        }
    }

    // `--screenshot-real-account`: fail unless the switch shows (the demo has one).
    Timer {
        id: realAccountShot
        interval: 300
        onTriggered: {
            if (!run.settingsScreen.showRealAccount()) {
                console.error("the real-account switch isn't shown")
                Qt.exit(1)
                return
            }
            Qt.callLater(run.takeScreenshot)
        }
    }

    Timer {
        id: backupMakeCheck
        property int tries: 0
        interval: 100
        repeat: true
        onTriggered: {
            const hub = run.appWindow.hub
            if (hub.backupMakeState === "done") {
                stop()
                Qt.callLater(run.takeScreenshot)
            } else if (++tries > 120) {
                stop()
                console.error("the backup was not made: " + hub.backupMakeState + " " + hub.backupMakeProblem)
                Qt.exit(1)
            }
        }
    }

    Timer {
        id: backupCheck
        property int tries: 0
        interval: 100
        repeat: true
        onTriggered: {
            if (run.appWindow.hub.backupState === "done") {
                stop()
                Qt.callLater(run.takeScreenshot)
            } else if (++tries > 120) {
                stop()
                console.error("the backup import did not finish: " + run.appWindow.hub.backupProblem)
                Qt.exit(1)
            }
        }
    }
    Timer {
        id: searchFromCheck
        property int tries: 0
        interval: 100
        repeat: true
        onTriggered: {
            const pane = run.chatList
            if (pane.searchState === "found" && pane.searchSender !== "" && pane.searchDates === "year") {
                stop()
                Qt.callLater(run.takeScreenshot)
            } else if (++tries > 50) {
                stop()
                console.error("search from a person: state " + pane.searchState + ", from \""
                              + pane.searchSender + "\", dates \"" + pane.searchDates + "\"")
                Qt.exit(1)
            }
        }
    }

    Timer {
        id: searchAccountCheck
        property string want: ""
        property int tries: 0
        interval: 100
        repeat: true
        onTriggered: {
            const pane = run.chatList
            if (pane.searchState === "found" && pane.searchAccount === want) {
                stop()
                Qt.callLater(run.takeScreenshot)
            } else if (++tries > 50) {
                stop()
                console.error("search in one account: state " + pane.searchState + ", account \""
                              + pane.searchAccount + "\"")
                Qt.exit(1)
            }
        }
    }

    Timer {
        id: newChatCheck
        property int tries: 0
        interval: 100
        repeat: true
        onTriggered: {
            const hub = run.appWindow.hub
            const rows = JSON.parse(hub.newChatContacts)
            if (hub.newChatState === "ready" && rows.length === 1 && rows[0].name === "Valentina" && !rows[0].hasChat) {
                stop()
                Qt.callLater(run.takeScreenshot)
            } else if (++tries > 50) {
                stop()
                console.error("the new-chat dialog did not narrow to Valentina: " + hub.newChatState + " " + hub.newChatContacts)
                Qt.exit(1)
            }
        }
    }
    Timer {
        id: safetyCheck
        property bool held: false
        property int tries: 0
        interval: 100
        repeat: true
        onTriggered: {
            const hub = run.appWindow.hub
            const ok = held ? hub.safetyHeld && hub.safetyHeldNames === "Ana" && hub.safetyHeldAccept
                : hub.safetyState === "shown" && hub.safetyQr.length > 0
            if (ok) {
                stop()
                // The popup's open animation first.
                Qt.callLater(run.takeScreenshot)
            } else if (++tries > 50) {
                stop()
                console.error("the safety number did not show: held " + hub.safetyHeld + " " + hub.safetyHeldNames + ", view " + hub.safetyState + " " + hub.safetyProblem)
                Qt.exit(1)
            }
        }
    }
    Timer {
        id: findCheck
        property int tries: 0
        property bool stepped: false
        interval: 100
        repeat: true
        onTriggered: {
            const hub = run.appWindow.hub
            if (!stepped && hub.findState === "found") {
                stepped = true
                hub.findStep(true)
            } else if (stepped && hub.findPosition.startsWith("2 of ")) {
                stop()
                // The timeline scrolls to the hit first.
                Qt.callLater(run.takeScreenshot)
            } else if (++tries > 50) {
                stop()
                console.error("find in chat did not reach its second hit: " + hub.findState
                    + " " + hub.findPosition)
                Qt.exit(1)
            }
        }
    }
    Timer {
        id: telegramCheck
        property int tries: 0
        interval: 100
        repeat: true
        onTriggered: {
            if (run.appWindow.hub.telegramState === "ready"
                    && JSON.parse(run.appWindow.hub.telegramChats).length > 0) {
                stop()
                Qt.callLater(run.takeScreenshot)
            } else if (++tries > 50) {
                stop()
                console.error("the Telegram import's chats did not show")
                Qt.exit(1)
            }
        }
    }

    // Screenshot runs with a failed send: once the error is in, look at the window at the
    // smallest and a large size, then at the usual size for the picture.
    Timer {
        id: screenshotChecks
        property int step: 0
        readonly property var sizes: [
            [run.appWindow.minimumWidth, run.appWindow.minimumHeight],
            [1920, 1200],
            [1040, 700],
        ]
        interval: 400
        repeat: true
        onTriggered: {
            if (step > 0) {
                const size = sizes[step - 1][0] + "x" + sizes[step - 1][1]
                let problem = ""
                if (!run.conversation.errorShown)
                    problem = "the failed send shows no error at " + size
                else if (run.conversation.errorBarOverlapsMessages())
                    problem = "the error bar covers a message at " + size
                if (problem.length > 0) {
                    console.error(problem)
                    Qt.exit(1)
                    return
                }
            }
            if (step === sizes.length) {
                stop()
                run.takeScreenshot()
                return
            }
            run.appWindow.width = sizes[step][0]
            run.appWindow.height = sizes[step][1]
            step += 1
        }
    }

    // Screenshot runs with a picture open: wait for the whole picture, then take the shot.
    // `--screenshot-video`: wait until the clip has played a second, then pause it there.
    Timer {
        id: videoCheck
        property int tries: 0
        interval: 200
        repeat: true
        onTriggered: {
            const v = run.video.item
            const why = run.video.status === Loader.Error ? "VideoViewer.qml did not load (no Qt Multimedia?)"
                : v === null ? ""
                : v.problem.length > 0 ? v.problem
                : v.playerError.length > 0 ? v.playerError
                : ""
            if (v !== null && v.playedMs >= 1000 && v.framed) {
                stop()
                v.togglePlay()
                Qt.callLater(run.takeScreenshot)
            } else if (why.length > 0 || ++tries > 75) {
                stop()
                console.error("the video did not play: " + (why.length > 0 ? why
                              : "at " + (v !== null ? v.playedMs : 0) + " ms after 15 s, "
                                + (v !== null && v.framed ? "frames arrived" : "no frame arrived")))
                Qt.exit(1)
            }
        }
    }

    Timer {
        id: pictureCheck
        property int tries: 0
        interval: 200
        repeat: true
        onTriggered: {
            if (run.viewer.loaded) {
                stop()
                run.takeScreenshot()
            } else if (++tries > 50 || run.viewer.problem.length > 0 || !run.viewer.open) {
                stop()
                console.error("the picture viewer did not show the picture: "
                              + (run.viewer.problem.length > 0 ? run.viewer.problem : "not loaded"))
                Qt.exit(1)
            }
        }
    }

    // The edit-and-jump check: jump to the newest quote's message, then edit the last one.
    Timer {
        id: editJumpCheck
        property int step: 0
        property string target: ""
        interval: 300
        repeat: true
        onTriggered: {
            let problem = ""
            if (step === 0) {
                target = run.conversation.firstQuoteKey()
                if (target.length === 0)
                    problem = "no quote with a message to jump to in this chat"
                else
                    run.conversation.jumpTo(target)
            } else if (step === 1) {
                if (run.conversation.flashKey !== target)
                    problem = "the quoted message " + target + " did not light up"
                else if (!run.conversation.editLastMessage() || run.appWindow.hub.editingText.length === 0)
                    problem = "Up did not start editing our last message"
            } else {
                stop()
                run.takeScreenshot()
                return
            }
            if (problem.length > 0) {
                stop()
                console.error(problem)
                Qt.exit(1)
                return
            }
            step += 1
        }
    }

    // The compose check's steps: the menu, then a reply and a reaction from the demo core.
    Timer {
        id: composeCheck
        property int step: 0
        property string target: ""
        property int waited: 0
        interval: 300
        repeat: true
        onTriggered: {
            let problem = ""
            if (step === 0) {
                if (!run.conversation.openMenuOnNewest())
                    problem = "the message menu did not open"
            } else if (step === 1) {
                if (!run.conversation.menuOpen)
                    problem = "the message menu closed by itself"
                run.conversation.closeMenu()
                target = run.conversation.replyToNewestTheirs()
                if (target.length === 0)
                    problem = "no message from someone else to reply to"
                else if (run.appWindow.hub.replyingName.length === 0)
                    problem = "the reply bar did not show"
                else
                    run.appWindow.hub.react(target, "👍")
            } else {
                if (run.conversation.ourReactionOn(target) !== "👍") {
                    if (++waited <= 10)
                        return
                    problem = "our reaction on " + target + " was not drawn"
                }
                if (problem.length === 0) {
                    stop()
                    run.takeScreenshot()
                    return
                }
            }
            if (problem.length > 0) {
                stop()
                console.error(problem)
                Qt.exit(1)
                return
            }
            step += 1
        }
    }

    // The scroll check's steps, a moment apart so rows load and the place is reported.
    Timer {
        id: scrollCheck
        property int step: 0
        property string chat: ""
        property string left: ""
        property int waited: 0
        interval: 700
        repeat: true
        onTriggered: {
            switch (step) {
            case 0:
                chat = run.appWindow.hub.currentChatId
                run.conversation.scrollToRow(30)
                break
            case 1:
                left = run.conversation.bottomKey()
                run.appWindow.hub.openChat(run.chatList.otherChatId(chat))
                break
            case 2:
                run.appWindow.hub.openChat(chat)
                break
            default:
                // The chat's page can wait behind slower core commands (the other chat's
                // thumbnails), so give the restore up to 10 more ticks.
                const back = run.conversation.bottomKey()
                if (back !== left && left.length > 0 && ++waited <= 10)
                    return
                stop()
                if (left.length === 0 || back !== left) {
                    console.error("the chat didn't open where it was left: " + left + " then " + back)
                    Qt.exit(1)
                    return
                }
                run.takeScreenshot()
                return
            }
            step += 1
        }
    }

    // What the picture shows: the page, or the whole window with its popups.
    property Item grabbed: run.page
    function takeScreenshot() {
        const started = run.grabbed.grabToImage(function (result) {
            const saved = result.saveToFile(run.path)
            if (!saved)
                console.error("could not save the screenshot to " + run.path)
            if (saved && run.mode === "failed-send")
                run.checkErrorClosesOnChatSwitch()
            else
                Qt.exit(saved ? 0 : 1)
        })
        if (!started) {
            console.error("could not start the screenshot")
            Qt.exit(1)
        }
    }

    // Screenshot runs with a failed send, after the picture: an error belongs to its chat,
    // so opening another chat closes it.
    function checkErrorClosesOnChatSwitch() {
        const other = run.chatList.otherChatId(run.appWindow.hub.currentChatId)
        if (other.length === 0) {
            console.error("no other chat to switch to")
            Qt.exit(1)
            return
        }
        run.appWindow.hub.openChat(other)
        if (run.conversation.errorShown) {
            console.error("the error bar still shows after switching chats")
            Qt.exit(1)
            return
        }
        Qt.exit(0)
    }
}
