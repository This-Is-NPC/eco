pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Layouts
import Eco.Core
import Eco.Kit

// CleanupDialog edits what finalized lines are cleaned with after
// transcription: off, the on-device tagger, or a chat model that removes
// fillers and stutters, fixes punctuation and keeps every number, negation,
// name and code, within a time limit. SAVED hands the settings on; the
// section saves them.
ModalDialog {
  id: dialog

  property var cleanup: ({ mode: "off", model: "", timeout_ms: 1500 })
  property var models: []
  readonly property bool on: cleanup.mode !== "off"
  readonly property bool llm: cleanup.mode === "llm"
  signal saved(var cleanup)

  // Opens on `current`, a copy: what is changed here is not until SAVED.
  function ask(current, chatModels) {
    const given = current || {}
    const mode = ["off", "local", "llm"].includes(given.mode) ? given.mode : "off"
    cleanup = {
      mode: mode,
      model: given.model || "",
      timeout_ms: given.timeout_ms || 1500
    }
    models = chatModels || []
    open()
  }

  contentItem: DialogPanel {
    dialogOpen: dialog.visible
    implicitHeight: form.implicitHeight + 56
    title: I18n.t("settings.cleanup")
    active: true

    ColumnLayout {
      id: form
      anchors.fill: parent
      spacing: 18

      Label {
        Layout.fillWidth: true
        text: I18n.t("settings.cleanup_note")
        color: Theme.dim
        font.pixelSize: 11
        wrapMode: Text.Wrap
      }

      PickRow {
        Layout.fillWidth: true
        text: I18n.t("settings.cleanup_mode")
        options: ["off", "local", "llm"]
        current: dialog.cleanup.mode
        describe: mode => mode === "llm" ? I18n.t("settings.cleanup_llm") : mode === "local" ? I18n.t("settings.cleanup_local") : I18n.t("settings.cleanup_off")
        onPicked: mode => dialog.cleanup = Object.assign({}, dialog.cleanup, { mode: mode })
      }

      PickRow {
        Layout.fillWidth: true
        visible: dialog.llm
        text: I18n.t("settings.cleanup_model")
        options: ["", ...dialog.models]
        current: dialog.cleanup.model
        reason: dialog.models.length > 0 ? "" : I18n.t("settings.needs_chat")
        describe: name => name || I18n.t("settings.cleanup_model_auto")
        onPicked: name => dialog.cleanup = Object.assign({}, dialog.cleanup, { model: name })
      }

      NumberField {
        Layout.fillWidth: true
        visible: dialog.on
        label: I18n.t("settings.cleanup_timeout")
        number: dialog.cleanup.timeout_ms
        minimum: 100
        onNumberEdited: ms => dialog.cleanup = Object.assign({}, dialog.cleanup, { timeout_ms: Math.min(30000, ms) })
      }

      DialogFooter {
        primaryIcon: "check"
        primaryText: I18n.t("config.save")
        onCancelled: dialog.close()
        onAccepted: {
          dialog.close()
          dialog.saved(dialog.cleanup)
        }
      }
    }
  }
}
