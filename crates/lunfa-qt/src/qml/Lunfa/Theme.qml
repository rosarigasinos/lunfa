// Colours, sizes and type: every drawing decision the panes share lives here, so a
// second look (say an IRC-style message list) is new tokens plus its own delegate,
// not edits all over the panes.
pragma Singleton
import QtQuick

QtObject {
    id: theme

    // "light", "dark", or "" to follow the system (Main.qml sets it from
    // LUNFA_COLOR_SCHEME, for checking both looks without changing the desktop).
    property string colorScheme: ""
    readonly property bool dark: colorScheme === "dark"
        || (colorScheme !== "light" && Application.styleHints.colorScheme === Qt.ColorScheme.Dark)

    // Surfaces
    readonly property color sidebar: dark ? "#1b1e23" : "#ffffff"
    readonly property color backdrop: dark ? "#121418" : "#e9edf1"
    readonly property color header: dark ? "#1b1e23" : "#ffffff"
    readonly property color divider: dark ? "#2a2e35" : "#e1e5ea"
    readonly property color hover: dark ? "#252a31" : "#f1f3f5"
    readonly property color selected: dark ? "#2d5f91" : accent
    readonly property color field: dark ? "#23272e" : "#f1f3f5"

    // Text
    readonly property color text: dark ? "#e8eaed" : "#1b1f24"
    // Every text colour reads at 4.5:1 or more on the surfaces it's drawn on (WCAG AA;
    // the check is `theme_colours_meet_contrast` in main.rs).
    readonly property color secondary: dark ? "#8d96a0" : "#636c77"
    readonly property color accentText: "#ffffff"

    // Accents and states
    readonly property color accent: dark ? "#4a9ae8" : "#246bbc"
    // Filled shapes with white on them (badges, the send button): in dark, `accent` is
    // light enough to read as text on the dark surfaces, too light under white text.
    readonly property color accentFill: dark ? "#1b78d2" : accent
    readonly property color danger: dark ? "#f2706a" : "#c1332c"
    // The error bar above the composer (ConversationPane.qml).
    readonly property color dangerSoft: dark ? "#3a2326" : "#fbe4e2"
    readonly property color badgeMuted: dark ? "#4a525c" : "#687889"
    readonly property color staging: "#b5600b"

    // Bubbles
    readonly property color bubbleTheirs: dark ? "#23272e" : "#ffffff"
    readonly property color bubbleMine: dark ? "#2a4f75" : "#d8e9fd"
    // A time, ticks and "Not sent" on our own bubble, which is darker (dark) or bluer
    // (light) than the surfaces `secondary`, `accent` and `danger` are made for.
    readonly property color secondaryMine: dark ? "#b8bec4" : "#5f6873"
    readonly property color accentMine: dark ? "#8cc2f4" : "#246bbc"
    readonly property color dangerMine: dark ? "#ffb0ab" : "#b02a24"
    readonly property color dayPill: dark ? "#2a2e35cc" : "#c9d2dbcc"

    // Avatar colours; Rust picks an index (format.rs, TINT_COUNT = 8).
    readonly property var tints: dark
        ? ["#d26a5d", "#c68830", "#9b7fd6", "#4fa36b", "#4899e8", "#cc6b9b", "#3ea3a4", "#8a8f99"]
        : ["#e17055", "#ca8621", "#8e6fd8", "#3e9b5c", "#3d8be0", "#d35d97", "#2f9fa0", "#7c8591"]
    function tint(index) {
        return tints[Math.max(0, Math.min(tints.length - 1, index))]
    }

    // Sizes
    readonly property int listWidth: 280
    readonly property int rowHeight: 48
    readonly property int avatarSize: 32
    readonly property int headerHeight: 56
    readonly property int bubbleRadius: 8
    readonly property int bubblePadding: 7
    readonly property int bubbleMaxWidth: 560

    // Type
    readonly property int fontTitle: 14
    readonly property int fontBody: 13
    readonly property int fontSmall: 12

    // Icons: Lucide's icon font (ISC, icons/LICENSE-lucide.txt), cut down to the icons
    // below, shipped inside the app so they never depend on the fonts installed (a
    // machine with only DejaVu drew the old Unicode glyphs as empty boxes). Use them as
    // `font.family: Theme.iconFont` and `text: Theme.icon.search`. A Text that mixes an
    // icon and words still draws the words: Qt falls back to the normal font for them.
    readonly property FontLoader iconLoader: FontLoader { source: "icons/lucide.ttf" }
    readonly property string iconFont: iconLoader.name
    readonly property var icon: ({
        "alert": "\ue077",
        "bellOff": "\ue05a",
        "check": "\ue06c",
        "checkCheck": "\ue38e",
        "chevronDown": "\ue06d",
        "chevronUp": "\ue070",
        "clock": "\ue087",
        "close": "\ue1b2",
        "download": "\ue0b2",
        "edit": "\ue1f9",
        "emoji": "\ue164",
        "fullScreen": "\ue113",
        "leaveFullScreen": "\ue11b",
        "menu": "\ue0b7",
        "mic": "\ue118",
        "newChat": "\ue172",
        "pause": "\ue12e",
        "paperclip": "\ue12d",
        "phone": "\ue133",
        "play": "\ue13c",
        "plus": "\ue13d",
        "reply": "\ue22a",
        "retry": "\ue149",
        "search": "\ue151",
        "send": "\ue4f2",
        "shield": "\ue158",
        "shieldAlert": "\ue1fe",
        "shieldCheck": "\ue1ff",
        "timer": "\ue1e0",
        "trash": "\ue18e",
        "video": "\ue1a5",
        "volume": "\ue1ab",
        "volumeOff": "\ue1ac",
        "warning": "\ue193"
    })
}
