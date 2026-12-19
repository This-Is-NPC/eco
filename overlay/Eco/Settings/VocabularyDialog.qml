pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Layouts
import Eco.Core
import Eco.Kit

// VocabularyDialog edits the words transcription is biased toward: the
// user's glossary, sent with each request beside the names of the people eco
// knows. SAVED hands the list on; the section saves it.
ModalDialog {
  id: dialog

  property var terms: []
  signal saved(var terms)

  // Opens on `current`, a copy: what is dropped here is not until SAVED.
  function ask(current) {
    terms = current.slice()
    open()
  }

  contentItem: DialogPanel {
    dialogOpen: dialog.visible
    implicitHeight: form.implicitHeight + 56
    title: I18n.t("settings.vocabulary")
    active: true

    ColumnLayout {
      id: form
      anchors.fill: parent
      spacing: 18

      Label {
        Layout.fillWidth: true
        text: I18n.t("settings.vocabulary_note")
        color: Theme.dim
        font.pixelSize: 11
        wrapMode: Text.Wrap
      }
      TagInput {
        Layout.fillWidth: true
        tags: dialog.terms
        onAdded: tag => dialog.terms = dialog.terms.concat([tag])
        onRemoved: tag => dialog.terms = dialog.terms.filter(kept => kept !== tag)
      }
      DialogFooter {
        primaryIcon: "check"
        primaryText: I18n.t("config.save")
        onCancelled: dialog.close()
        onAccepted: {
          dialog.close()
          dialog.saved(dialog.terms)
        }
      }
    }
  }
}
