// Schedule a message (#39): quick choices ("In 1 hour", "Tomorrow, 09:00") or a day and a
// time. Also edits a schedule: then the text is in the dialog too. What it offers comes
// from the hub (hub.rs, scheduleOptions); it only draws and reports the choice.
import QtQuick
import QtQuick.Controls.Fusion
import QtQuick.Layouts

Dialog {
    id: dialog

    // {presets: [{label, date, hour, minute}], days: [{label, date}]}
    property var options: ({ presets: [], days: [] })
    // Editing a schedule: its key; "" for a new one (the composer's text).
    property string key: ""
    readonly property bool editing: key.length > 0

    // The day, hour and minute picked, and (editing) the text: the parent asks the hub,
    // which says whether it was taken. When it was, the dialog closes.
    property var submit: function (text, date, hour, minute) { return false }

    function openNew(options) {
        dialog.key = ""
        dialog.options = options
        textArea.text = ""
        dialog.pick(options.presets.length > 0 ? options.presets[options.presets.length - 1] : null)
        dialog.open()
    }

    function openEdit(key, options, fields) {
        dialog.key = key
        dialog.options = options
        textArea.text = fields.text || ""
        dialog.pick(fields)
        dialog.open()
    }

    // Shows `slot` ({date, hour, minute}) in the day and time fields.
    function pick(slot) {
        if (slot === null || slot === undefined)
            return
        const days = dialog.options.days || []
        const index = days.findIndex(d => d.date === slot.date)
        dayBox.currentIndex = Math.max(0, index)
        hourBox.value = slot.hour
        minuteBox.value = slot.minute
    }

    function choose(date, hour, minute) {
        if (dialog.submit(textArea.text, date, hour, minute))
            dialog.close()
    }

    anchors.centerIn: parent
    modal: true
    width: 420
    padding: 20
    topPadding: 8
    title: editing ? qsTr("Edit scheduled message") : qsTr("Schedule message")
    background: Rectangle {
        color: Theme.header
        radius: 8
        border.color: Theme.divider
    }

    ColumnLayout {
        width: dialog.availableWidth
        spacing: 12

        TextArea {
            id: textArea
            visible: dialog.editing
            Layout.fillWidth: true
            Layout.preferredHeight: 80
            wrapMode: TextArea.Wrap
            textFormat: TextArea.PlainText
            placeholderText: qsTr("Message")
            Accessible.name: qsTr("Message")
        }

        Label {
            visible: !dialog.editing
            text: qsTr("Lunfa sends it at that time, if it's running then.")
            wrapMode: Text.Wrap
            Layout.fillWidth: true
            color: Theme.secondary
            font.pixelSize: Theme.fontSmall
        }

        Flow {
            Layout.fillWidth: true
            spacing: 6
            visible: !dialog.editing
            Repeater {
                model: dialog.options.presets || []
                delegate: Button {
                    required property var modelData
                    text: modelData.label
                    onClicked: dialog.choose(modelData.date, modelData.hour, modelData.minute)
                }
            }
        }

        RowLayout {
            Layout.fillWidth: true
            spacing: 6

            ComboBox {
                id: dayBox
                Layout.fillWidth: true
                model: dialog.options.days || []
                textRole: "label"
                Accessible.name: qsTr("Day")
            }
            SpinBox {
                id: hourBox
                from: 0
                to: 23
                editable: true
                Accessible.name: qsTr("Hour")
                textFromValue: (value) => String(value).padStart(2, "0")
            }
            Label { text: ":" }
            SpinBox {
                id: minuteBox
                from: 0
                to: 59
                stepSize: 5
                editable: true
                Accessible.name: qsTr("Minute")
                textFromValue: (value) => String(value).padStart(2, "0")
            }
        }
    }

    footer: DialogButtonBox {
        Button {
            text: qsTr("Cancel")
            DialogButtonBox.buttonRole: DialogButtonBox.RejectRole
        }
        Button {
            text: dialog.editing ? qsTr("Save") : qsTr("Schedule")
            highlighted: true
            onClicked: {
                const days = dialog.options.days || []
                const day = days[dayBox.currentIndex]
                if (day !== undefined)
                    dialog.choose(day.date, hourBox.value, minuteBox.value)
            }
        }
    }
}
