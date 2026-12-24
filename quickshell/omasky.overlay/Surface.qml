// Adapted from skydive-omarchy src/overlay/Board.qml (commit e0291ac), MIT License, Copyright (c) 2026 Ivan Malison. See THIRD_PARTY.md.
import QtQuick
import Quickshell
import Quickshell.Wayland
import "Model.js" as Model
import "Theme.js" as Theme

// One transparent, click-through layer surface per monitor. The window only
// maps while there is activity (`shown`), and never takes keyboard or pointer
// focus. Only the active monitor is opaque; the others crossfade out.
PanelWindow {
  id: surface

  property bool active: true
  property bool shown: true
  property var theme: Theme.parse("")
  property var state: Model.initial()
  property string lang: "pt-BR"
  property real orbX: width / 2
  property real orbY: Math.max(0, height - 120)
  property int orbSize: 32
  property int captionMargin: 32

  screen: Quickshell.screens.length > 0 ? Quickshell.screens[0] : null
  color: "transparent"
  anchors { top: true; bottom: true; left: true; right: true }
  exclusiveZone: 0
  exclusionMode: ExclusionMode.Ignore
  mask: Region {}
  WlrLayershell.namespace: "omasky-overlay"
  WlrLayershell.layer: WlrLayer.Overlay
  WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
  visible: shown && (active || content.opacity > 0.001)

  Item {
    id: content
    width: surface.width
    height: surface.height
    opacity: surface.active ? 1 : 0
    Behavior on opacity {
      NumberAnimation { duration: 240; easing.type: Easing.OutCubic }
    }

    Orb {
      id: orb
      width: surface.orbSize
      height: surface.orbSize
      x: surface.orbX - width / 2
      y: surface.orbY - height / 2
      orb: surface.state ? surface.state.orb : "idle"
      mode: surface.state ? surface.state.mode : "normal"
      theme: surface.theme
    }

    Captions {
      id: captions
      state: surface.state
      lang: surface.lang
      theme: surface.theme
      shown: surface.shown
      orb: ({ x: surface.orbX, y: surface.orbY, width: orb.width, height: orb.height })
      screen: ({ width: surface.width, height: surface.height })
      margin: surface.captionMargin
    }
  }
}
