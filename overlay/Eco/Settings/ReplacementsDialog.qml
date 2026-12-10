pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Layouts
import Eco.Core
import Eco.Kit

// ReplacementsDialog edits what finalized transcription lines are rewritten
// with: each rule the text often misheard and how to spell it instead. A rule
// matches any case and whole words unless its chips say otherwise. SAVED hands
// the rules on; the section saves them.
ModalDialog {
  id: dialog

  maxWidth: 680
  property var rules: []
  // Fields change their rule in place so they keep the keyboard; this moves so
  // what reads the rules binds again.
  property int changes: 0
  readonly property var trouble: {
    changes
    return Draft.replacementProblems(rules)
  }
  readonly property bool complete: trouble.missing.length === 0 && !trouble.repeated
  signal saved(var rules)

  // Opens on `current`, a copy: what is changed here is not until SAVED.
  function ask(current) {
    rules = (current || []).map(rule => ({
      from: rule.from || "", to: rule.to || "",
      case_sensitive: !!rule.case_sensitive, whole_word: rule.whole_word !== false
    }))
    changes++
    open()
  }
  function edit(index, fields) {
    Object.assign(rules[index], fields)
    changes++
  }
  function toggle(index, field) {
    const next = rules.slice()
    next[index] = Object.assign({}, next[index])
    next[index][field] = !next[index][field]
    rules = next
  }
  function drop(index) {
    rules = rules.filter((rule, i) => i !== index)
  }
  function add() {
    rules = rules.concat([{ from: "", to: "", case_sensitive: false, whole_word: true }])
  }
  // The rules as they are saved: trimmed, both sides filled, blanks gone.
  function settled() {
    return rules.filter(rule => rule.from.trim() || rule.to.trim()).map(rule => ({
      from: rule.from.trim(), to: rule.to.trim(),
      case_sensitive: !!rule.case_sensitive, whole_word: rule.whole_word !== false
    }))
  }

  contentItem: DialogPanel {
    dialogOpen: dialog.visible
    implicitHeight: form.implicitHeight + 56
    title: I18n.t("settings.replacements")
    active: true

    ColumnLayout {
      id: form
      anchors.fill: parent
      spacing: 18

      Label {
        Layout.fillWidth: true
        text: I18n.t("settings.replacements_note")
        color: Theme.dim
        font.pixelSize: 11
        wrapMode: Text.Wrap
      }

      ScrollPage {
        id: scroll
        Layout.fillWidth: true
        Layout.preferredHeight: Math.min(rows.implicitHeight, 340)
        visible: dialog.rules.length > 0
        contentHeight: rows.implicitHeight

        ColumnLayout {
          id: rows
          width: scroll.width
          spacing: 16
          Repeater {
            model: dialog.rules
            delegate: ColumnLayout {
              id: entry
              required property var modelData
              required property int index
              Layout.fillWidth: true
              spacing: 8

              RowLayout {
                Layout.fillWidth: true
                spacing: 8
                Field {
                  Layout.fillWidth: true
                  label: I18n.t("settings.replacement_from")
                  value: entry.modelData.from
                  onEdited: text => dialog.edit(entry.index, { from: text })
                }
                Field {
                  Layout.fillWidth: true
                  label: I18n.t("settings.replacement_to")
                  value: entry.modelData.to
                  onEdited: text => dialog.edit(entry.index, { to: text })
                }
                IconButton {
                  Layout.alignment: Qt.AlignBottom
                  name: "trash"
                  quiet: true
                  tip: I18n.t("settings.replacement_remove")
                  onClicked: dialog.drop(entry.index)
                }
              }
              RowLayout {
                Layout.fillWidth: true
                spacing: 6
                Chip {
                  text: I18n.t("settings.replacement_case")
                  checked: entry.modelData.case_sensitive
                  onClicked: dialog.toggle(entry.index, "case_sensitive")
                }
                Chip {
                  text: I18n.t("settings.replacement_whole")
                  checked: entry.modelData.whole_word
                  onClicked: dialog.toggle(entry.index, "whole_word")
                }
                Item { Layout.fillWidth: true }
                FieldError {
                  text: dialog.trouble.missing.includes(entry.index) ? I18n.t("settings.invalid_replacements") : ""
                }
              }
            }
          }
        }
      }

      Chip {
        icon: "plus"
        text: I18n.t("settings.replacement_add")
        onClicked: dialog.add()
      }

      DialogFooter {
        primaryIcon: "check"
        primaryText: I18n.t("config.save")
        primaryEnabled: dialog.complete
        onCancelled: dialog.close()
        onAccepted: {
          dialog.close()
          dialog.saved(dialog.settled())
        }
      }
    }
  }
}
