import QtQuick
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "Model.js" as Model

// Bar button with the Omasky settings panel. Fixed argv only; no shell.
BarWidget {
  id: root
  moduleName: "omasky.settings"
  implicitWidth: button.implicitWidth
  implicitHeight: button.implicitHeight

  readonly property string omaskyBin: String(setting("omaskyBin", "omasky"))
  property bool popupOpen: false
  property string keyId: ""
  property string keySecret: ""

  function close() { popupOpen = false }

  Translations { id: strings; directory: Qt.resolvedUrl("i18n") }

  Service {
    id: service
    omaskyBin: root.omaskyBin
    onRemoteRequested: function(key, value) { confirmDialog.open = true }
  }

  onPopupOpenChanged: if (popupOpen) service.refresh()

  WidgetButton {
    id: button
    anchors.fill: parent
    bar: root.bar
    text: "OMK"
    foreground: Commons.Color.accent
    tooltipText: strings.t("tooltip")
    onPressed: function(mouseButton) { root.popupOpen = !root.popupOpen }
  }

  PopupCard {
    id: popup
    anchorItem: root
    bar: root.bar
    owner: root
    open: root.popupOpen
    contentWidth: popup.fittedContentWidth(Style.space(360))
    contentHeight: popup.fittedContentHeight(column.implicitHeight)

    readonly property var view: service.view
    readonly property bool off: !service.daemonOn

    Column {
      id: column
      width: parent.width
      spacing: Style.space(10)

      Text {
        textFormat: Text.PlainText
        text: strings.t("title") + " — " + (popup.off ? strings.t("off") : "ok")
        color: Commons.Color.popups.text
        font.family: Style.font.family
        font.pixelSize: Style.font.subtitle
        font.bold: true
      }
      Text {
        visible: popup.off
        width: parent.width
        textFormat: Text.PlainText
        text: strings.t("off.hint")
        wrapMode: Text.WordWrap
        color: Util.alpha(Commons.Color.popups.text, 0.65)
        font.family: Style.font.family
        font.pixelSize: Style.font.caption
      }

      Text {
        visible: popup.view !== null
        width: parent.width
        textFormat: Text.PlainText
        text: popup.view
          ? strings.t("provider") + ": " + popup.view.provider.active + " / " + popup.view.provider.model
          : ""
        color: Commons.Color.popups.text
        font.family: Style.font.family
        font.pixelSize: Style.font.body
      }

      Repeater {
        model: popup.view ? popup.view.providers : []
        delegate: Row {
          width: parent.width
          spacing: Style.space(6)
          Text {
            width: parent.width - toggle.width - keyButton.width - 16
            textFormat: Text.PlainText
            elide: Text.ElideRight
            text: modelData.id + " " + (modelData.local ? "(local)" : "(remoto)")
            color: Commons.Color.popups.text
            font.family: Style.font.family
            font.pixelSize: Style.font.caption
          }
          ActionPill {
            id: toggle
            label: modelData.enabled ? strings.t("enabled") : strings.t("off")
            onActivated: service.setValue("provider." + modelData.id + ".enabled",
                                          modelData.enabled ? "false" : "true")
          }
          ActionPill {
            id: keyButton
            label: strings.t("key")
            onActivated: service.setKey(modelData.id, keySecret)
          }
        }
      }

      // Masked key field: never in argv, never in a log.
      Rectangle {
        visible: popup.view ? popup.view.providers.length > 0 : false
        width: parent.width
        height: Style.space(34)
        radius: Style.cornerRadius
        border.width: 1
        border.color: Commons.Color.accent
        color: "transparent"
        TextInput {
          id: keyInput
          anchors.fill: parent
          anchors.leftMargin: Style.space(8)
          echoMode: TextInput.Password
          text: root.keySecret
          onTextChanged: root.keySecret = text
          color: Commons.Color.popups.text
          font.family: Style.font.family
          font.pixelSize: Style.font.body
          Text {
            visible: keyInput.text === ""
            textFormat: Text.PlainText
            text: strings.t("key.placeholder")
            color: Util.alpha(Commons.Color.popups.text, 0.5)
            font.family: Style.font.family
            font.pixelSize: Style.font.caption
          }
        }
      }

      // Voice / autonomy / overlay fields
      Row {
        visible: popup.view !== null
        spacing: Style.space(6)
        Text {
          textFormat: Text.PlainText
          text: popup.view ? strings.t("voice") + ": " + popup.view.mouth.voice : ""
          color: Commons.Color.popups.text
          font.family: Style.font.family
          font.pixelSize: Style.font.caption
        }
        ActionPill {
          label: popup.view && popup.view.mouth.provider === "kokoro" ? "kokoro" : "edge-tts"
          onActivated: service.setValue("mouth.provider",
            popup.view && popup.view.mouth.provider === "kokoro" ? "edge-tts" : "kokoro")
        }
      }

      Text {
        visible: popup.view !== null
        textFormat: Text.PlainText
        text: popup.view
          ? strings.t("autonomy") + ": " + popup.view.autonomy.mode + " | "
            + strings.t("overlay") + ": " + (popup.view.overlay.enabled ? "on" : "off")
          : ""
        color: Commons.Color.popups.text
        font.family: Style.font.family
        font.pixelSize: Style.font.caption
      }

      Text {
        visible: popup.view !== null
        width: parent.width
        textFormat: Text.PlainText
        text: popup.view ? strings.t("usage") + ": " + JSON.stringify(popup.view.usage.providers) : ""
        wrapMode: Text.WordWrap
        color: Commons.Color.popups.text
        font.family: Style.font.family
        font.pixelSize: Style.font.caption
      }

      Row {
        spacing: Style.space(8)
        ActionPill { label: strings.t("apply"); onActivated: service.apply() }
        ActionPill { label: strings.t("refresh"); onActivated: service.refresh() }
      }
    }
  }

  PopupCard {
    id: confirmDialog
    anchorItem: root
    bar: root.bar
    owner: root
    open: false
    contentWidth: confirmDialog.fittedContentWidth(Style.space(300))
    contentHeight: confirmDialog.fittedContentHeight(confirmColumn.implicitHeight)
    Column {
      id: confirmColumn
      width: parent.width
      spacing: Style.space(10)
      Text {
        width: parent.width
        textFormat: Text.PlainText
        text: strings.t("remote.warning")
        wrapMode: Text.WordWrap
        color: Commons.Color.popups.text
        font.family: Style.font.family
        font.pixelSize: Style.font.body
      }
      Row {
        spacing: Style.space(8)
        ActionPill {
          label: strings.t("remote.confirm")
          filled: true
          onActivated: { confirmDialog.open = false; service.confirmRemote() }
        }
        ActionPill {
          label: strings.t("remote.cancel")
          onActivated: { confirmDialog.open = false; service.cancelRemote() }
        }
      }
    }
  }

  component ActionPill: Rectangle {
    id: pill
    property string label: ""
    property bool filled: false
    signal activated()
    implicitWidth: pillText.implicitWidth + Style.space(20)
    implicitHeight: pillText.implicitHeight + Style.space(10)
    radius: Style.cornerRadius
    color: filled ? Commons.Color.accent : (pillMouse.containsMouse ? Util.alpha(Commons.Color.accent, 0.16) : "transparent")
    border.width: 1
    border.color: Commons.Color.accent
    Text {
      id: pillText
      anchors.centerIn: parent
      textFormat: Text.PlainText
      text: pill.label
      color: pill.filled ? Commons.Color.popups.background : Commons.Color.popups.text
      font.family: Style.font.family
      font.pixelSize: Style.font.caption
    }
    MouseArea {
      id: pillMouse
      anchors.fill: parent
      hoverEnabled: true
      cursorShape: Qt.PointingHandCursor
      onClicked: pill.activated()
    }
  }
}
