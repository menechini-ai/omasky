import QtQuick
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "Model.js" as Model

// Bar button with the assistant state; a click opens a card to listen, stop,
// confirm and see the shortcut. Talks to the daemon only through Service.
BarWidget {
  id: root
  moduleName: "omasky.status"
  implicitWidth: button.implicitWidth
  implicitHeight: button.implicitHeight

  // Path of the omasky binary, from the widget settings in the manifest.
  readonly property string omaskyBin: String(setting("omaskyBin", "omasky"))
  // Overrides for `omarchy agent look plugin --set ...`.
  property string shownState: ""
  property bool popupOpen: false

  readonly property string uiState: shownState !== "" ? shownState : service.uiState
  readonly property var view: Model.stateView(uiState)
  readonly property bool listening: uiState === "listening"
  readonly property bool working: uiState === "thinking" || uiState === "transcribing" || uiState === "executing"
  readonly property bool pulsing: listening || working
  readonly property color stateColor: colorFor(view.colorKey)
  readonly property string shortcutCommand: "omasky shortcut set \"<keys>\""

  function close() { popupOpen = false }

  // Theme colors only: the Model gives a key, the Omarchy theme gives the color.
  function colorFor(key) {
    var fg = Commons.Color.popups.text
    if (key === "dim") return Util.alpha(fg, 0.4)
    if (key === "muted" || key === "muted2") return Util.alpha(fg, 0.65)
    if (key === "warning") return Commons.Color.warning
    if (key === "urgent") return Commons.Color.urgent
    return Commons.Color.accent
  }

  onPopupOpenChanged: if (popupOpen) service.refreshShortcut()

  Translations { id: strings; directory: Qt.resolvedUrl("i18n") }

  Service {
    id: service
    omaskyBin: root.omaskyBin
  }

  WidgetButton {
    id: button
    anchors.fill: parent
    bar: root.bar
    text: root.view.glyph
    foreground: root.stateColor
    dimmed: root.uiState === "off"
    tooltipText: strings.t("tooltip") + ": " + strings.t("state." + root.view.label)
    onPressed: function(mouseButton) { root.popupOpen = !root.popupOpen }

    SequentialAnimation on opacity {
      running: root.pulsing && Style.duration(1) > 0
      loops: Animation.Infinite
      NumberAnimation {
        to: 0.55
        duration: Style.duration(root.listening ? 700 : 1200)
        easing.type: Easing.OutCubic
      }
      NumberAnimation {
        to: 1
        duration: Style.duration(root.listening ? 700 : 1200)
        easing.type: Easing.OutCubic
      }
    }
  }

  PopupCard {
    id: popup
    anchorItem: root
    bar: root.bar
    owner: root
    open: root.popupOpen
    contentWidth: popup.fittedContentWidth(Style.space(320))
    contentHeight: popup.fittedContentHeight(column.implicitHeight)

    Column {
      id: column
      width: parent.width
      spacing: Style.space(16)

      Column {
        width: parent.width
        spacing: Style.space(2)
        Text {
          textFormat: Text.PlainText
          text: strings.t("title")
          color: Commons.Color.popups.text
          font.family: Style.font.family
          font.pixelSize: Style.font.subtitle
          font.bold: true
        }
        Text {
          textFormat: Text.PlainText
          text: strings.t("state." + root.view.label)
          color: root.stateColor
          font.family: Style.font.family
          font.pixelSize: Style.font.body
        }
      }

      Text {
        visible: root.uiState === "off"
        width: parent.width
        textFormat: Text.PlainText
        text: strings.t("off.hint")
        wrapMode: Text.WordWrap
        color: Util.alpha(Commons.Color.popups.text, 0.65)
        font.family: Style.font.family
        font.pixelSize: Style.font.caption
      }

      // Big round listen/stop button, the single accent of the card.
      Rectangle {
        id: round
        anchors.horizontalCenter: parent.horizontalCenter
        width: Style.space(72)
        height: width
        radius: width / 2
        color: root.listening ? Commons.Color.accent : Util.alpha(Commons.Color.accent, 0.16)
        border.width: 1
        border.color: Commons.Color.accent
        scale: roundMouse.pressed ? 0.96 : 1
        Behavior on color { ColorAnimation { duration: Style.duration(180); easing.type: Easing.OutCubic } }
        Behavior on scale {
          NumberAnimation { duration: Style.duration(120); easing.type: Easing.Bezier; easing.bezierCurve: Style.easeOut }
        }
        Text {
          anchors.centerIn: parent
          textFormat: Text.PlainText
          text: root.listening ? Model.stateView("off").glyph : Model.stateView("listening").glyph
          color: root.listening ? Commons.Color.popups.background : Commons.Color.accent
          font.family: Style.font.family
          font.pixelSize: Style.font.display
        }
        MouseArea {
          id: roundMouse
          anchors.fill: parent
          cursorShape: Qt.PointingHandCursor
          onClicked: service.toggle()
        }
      }
      Text {
        anchors.horizontalCenter: parent.horizontalCenter
        textFormat: Text.PlainText
        text: root.listening ? strings.t("action.stop") : strings.t("action.listen")
        color: Commons.Color.popups.text
        font.family: Style.font.family
        font.pixelSize: Style.font.caption
      }

      Row {
        visible: root.uiState === "confirming"
        anchors.horizontalCenter: parent.horizontalCenter
        spacing: Style.space(8)
        ActionPill { label: strings.t("action.yes"); filled: true; onActivated: service.confirm() }
        ActionPill { label: strings.t("action.no"); onActivated: service.deny() }
        ActionPill { label: strings.t("action.cancel"); onActivated: service.cancel() }
      }

      TextBlock { visible: service.heard !== ""; caption: strings.t("heard"); body: service.heard }
      TextBlock { visible: service.reply !== ""; caption: strings.t("reply"); body: service.reply }

      Column {
        visible: service.overlayAvailable
        width: parent.width
        spacing: Style.space(6)
        Text {
          width: parent.width
          textFormat: Text.PlainText
          text: strings.t("overlay.title")
          color: Commons.Color.popups.text
          font.family: Style.font.family
          font.pixelSize: Style.font.body
        }
        ActionPill {
          label: strings.t(service.overlayOn ? "overlay.off" : "overlay.on")
          onActivated: service.overlay(!service.overlayOn)
        }
      }

      Column {
        width: parent.width
        spacing: Style.space(6)
        Text {
          width: parent.width
          textFormat: Text.PlainText
          text: strings.t("shortcut") + (service.shortcut !== "" ? ": " + service.shortcut : "")
          elide: Text.ElideRight
          color: Commons.Color.popups.text
          font.family: Style.font.family
          font.pixelSize: Style.font.body
        }
        Text {
          width: parent.width
          textFormat: Text.PlainText
          text: strings.t("shortcut.change")
          wrapMode: Text.WordWrap
          color: Util.alpha(Commons.Color.popups.text, 0.65)
          font.family: Style.font.family
          font.pixelSize: Style.font.caption
        }
        ActionPill {
          label: strings.t("shortcut.copy")
          onActivated: if (!copyProcess.running) copyProcess.running = true
        }
      }
    }
  }

  // Fixed argv, no shell.
  Process {
    id: copyProcess
    command: ["wl-copy", root.shortcutCommand]
  }

  component TextBlock: Column {
    property string caption: ""
    property string body: ""
    width: parent ? parent.width : 0
    spacing: Style.space(2)
    Text {
      textFormat: Text.PlainText
      text: parent.caption
      color: Util.alpha(Commons.Color.popups.text, 0.65)
      font.family: Style.font.family
      font.pixelSize: Style.font.caption
    }
    Text {
      width: parent.width
      textFormat: Text.PlainText
      text: parent.body
      wrapMode: Text.WordWrap
      maximumLineCount: 4
      elide: Text.ElideRight
      color: Commons.Color.popups.text
      font.family: Style.font.family
      font.pixelSize: Style.font.body
    }
  }

  component ActionPill: Rectangle {
    id: pill
    property string label: ""
    property bool filled: false
    signal activated()
    implicitWidth: pillText.implicitWidth + Style.space(24)
    implicitHeight: pillText.implicitHeight + Style.space(12)
    radius: Style.cornerRadius
    color: filled ? Commons.Color.accent : (pillMouse.containsMouse ? Util.alpha(Commons.Color.accent, 0.16) : "transparent")
    border.width: 1
    border.color: Commons.Color.accent
    Behavior on color { ColorAnimation { duration: Style.duration(120); easing.type: Easing.OutCubic } }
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
