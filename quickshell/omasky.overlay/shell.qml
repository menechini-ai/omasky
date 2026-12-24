// Adapted from skydive-omarchy src/overlay/shell.qml and src/overlay/Board.qml (commit e0291ac), MIT License, Copyright (c) 2026 Ivan Malison. See THIRD_PARTY.md.
import QtQuick
import Quickshell
import Quickshell.Io
import "Model.js" as Model
import "Geometry.js" as Geometry
import "Theme.js" as Theme

// Standalone renderer process: reads `omasky events` through Feed, reads the
// active Omarchy theme, and shows one click-through surface per monitor.
ShellRoot {
  id: root

  property string lang: Quickshell.env("OMASKY_OVERLAY_LANG") || "pt-BR"
  property var theme: Theme.parse("")
  property int activeScreen: 0
  property real orbX: 0
  property real orbY: 0
  property real startX: 0
  property real startY: 0
  property real targetX: 0
  property real targetY: 0
  property real flightProgress: 0

  readonly property var state: feed.state
  readonly property bool shown: Model.shown(state, Date.now())

  function screenAtIndex(index) {
    var list = Quickshell.screens
    if (!list || list.length === 0) return null
    if (index >= 0 && index < list.length) return list[index]
    return list[0]
  }

  function screenIndexOf(screen) {
    var list = Quickshell.screens
    if (!list) return 0
    for (var i = 0; i < list.length; i++) {
      if (list[i] === screen) return i
    }
    return 0
  }

  function homeFor(index) {
    var sc = screenAtIndex(index)
    return sc ? Geometry.home(sc) : { x: 0, y: 0 }
  }

  function goHome(index) {
    var h = homeFor(index)
    orbX = h.x
    orbY = h.y
    startX = h.x
    startY = h.y
    targetX = h.x
    targetY = h.y
    flightProgress = 0
  }

  function screenForMonitor(monitors, focused) {
    var list = Quickshell.screens
    if (!list || list.length === 0) return 0
    if (Array.isArray(monitors) && focused >= 0 && focused < monitors.length) {
      var mon = monitors[focused]
      if (mon) {
        for (var i = 0; i < list.length; i++) {
          var sc = list[i]
          if (Math.round(Number(sc.x)) === Math.round(Number(mon.x)) &&
              Math.round(Number(sc.y)) === Math.round(Number(mon.y)) &&
              Math.round(Number(sc.width)) === Math.round(Number(mon.width)) &&
              Math.round(Number(sc.height)) === Math.round(Number(mon.height)))
            return i
        }
      }
    }
    return 0
  }

  function handleGeometry(data) {
    if (!data || typeof data !== "object") return
    if (data.reason === "wake") {
      var host = screenForMonitor(data.monitors, Number(data.focused))
      activeScreen = host
      flightAnim.stop()
      goHome(host)
      return
    }
    if (data.reason === "target") {
      var point = data.point
      if (!point || typeof point.x !== "number" || typeof point.y !== "number") return
      var target = Number(point.screen)
      if (!isFinite(target) || target < 0 || target >= Quickshell.screens.length) target = 0
      if (target !== activeScreen) {
        activeScreen = target
        goHome(target)
      } else {
        startX = orbX
        startY = orbY
      }
      targetX = point.x
      targetY = point.y
      flightProgress = 0
      flightAnim.restart()
    }
  }

  function applyFlight() {
    orbX = startX + (targetX - startX) * flightProgress
    orbY = startY + (targetY - startY) * flightProgress
  }

  Component.onCompleted: goHome(screenAtIndex(0) ? screenIndexOf(screenAtIndex(0)) : 0)

  // 420 ms OutCubic flight, 1.2 s landing, then back to the rest point.
  SequentialAnimation {
    id: flightAnim
    NumberAnimation {
      target: root
      property: "flightProgress"
      from: 0
      to: 1
      duration: 420
      easing.type: Easing.OutCubic
    }
    PauseAnimation { duration: 1200 }
    NumberAnimation {
      target: root
      property: "flightProgress"
      from: 1
      to: 0
      duration: 420
      easing.type: Easing.OutCubic
    }
  }

  onFlightProgressChanged: applyFlight()

  FileView {
    id: themeFile
    path: (Quickshell.env("HOME") || "") + "/.local/state/omarchy/current/theme/colors.toml"
    watchChanges: true
    preload: true
    printErrors: false
    onLoaded: root.theme = Theme.parse(text())
    onFileChanged: reload()
    onLoadFailed: root.theme = Theme.parse("")
  }

  Feed {
    id: feed
    onLine: function(raw) { bar.applyLine(raw) }
    onGeometry: function(data) { root.handleGeometry(data) }
    onGaveUp: Qt.quit()
  }

  Bar {
    id: bar
    theme: root.theme
    lang: root.lang
    targetScreen: root.screenAtIndex(root.activeScreen)
  }

  Variants {
    model: Quickshell.screens

    Surface {
      required property var modelData
      readonly property int monitorIndex: root.screenIndexOf(modelData)
      screen: modelData
      theme: root.theme
      state: root.state
      lang: root.lang
      shown: root.shown
      active: monitorIndex === root.activeScreen
      orbX: active ? root.orbX : Geometry.home(modelData).x
      orbY: active ? root.orbY : Geometry.home(modelData).y
    }
  }
}
