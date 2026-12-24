import QtQuick
import "Model.js" as Model
import "Theme.js" as Theme

// The droplet: seven states driven by Model.orbView. Only listening, thinking
// and working animate continuously; error shakes once and done draws one ring.
Item {
  id: root

  property string orb: "idle"
  property string mode: "normal"
  property var theme: Theme.parse("")
  readonly property var view: Model.orbView(orb)
  readonly property bool animated: mode === "normal" &&
    Model.isAnimating({ orb: orb, mode: mode })
  readonly property color tone: colorFor(view.colorRole)

  property real listenPhase: 0
  property real breathPhase: 0
  property real pulsePhase: 0
  property real donePhase: 1
  property real shakeX: 0

  width: 32
  height: 32

  function colorFor(role) {
    var t = theme
    if (t && typeof t === "object" && typeof t[role] === "string" &&
        /^#[0-9a-fA-F]{6}$/.test(t[role]))
      return t[role]
    var fallback = Theme.parse("")
    if (fallback && typeof fallback[role] === "string") return fallback[role]
    return "#cacccc"
  }

  onOrbChanged: {
    if (orb === "error") {
      shakeAnim.restart()
    } else {
      shakeAnim.stop()
      shakeX = 0
    }
    if (orb === "done") {
      donePhase = 0
      doneAnim.restart()
    } else {
      doneAnim.stop()
      donePhase = 1
    }
  }

  Component.onCompleted: {
    if (orb === "error") shakeAnim.start()
    if (orb === "done") {
      donePhase = 0
      doneAnim.restart()
    }
  }

  // Listening: three rings on a fixed 1.4 s cycle.
  NumberAnimation {
    id: listenAnim
    target: root
    property: "listenPhase"
    from: 0
    to: 1
    duration: 1400
    loops: Animation.Infinite
    running: root.animated && root.orb === "listening"
  }

  // Thinking: a slow breathing glow.
  NumberAnimation {
    id: breathAnim
    target: root
    property: "breathPhase"
    from: 0
    to: 1
    duration: 1800
    loops: Animation.Infinite
    running: root.animated && root.orb === "thinking"
  }

  // Working: a soft pulse.
  NumberAnimation {
    id: pulseAnim
    target: root
    property: "pulsePhase"
    from: 0
    to: 1
    duration: 1100
    loops: Animation.Infinite
    running: root.animated && root.orb === "working"
  }

  // Done: a single 900 ms ring.
  NumberAnimation {
    id: doneAnim
    target: root
    property: "donePhase"
    from: 0
    to: 1
    duration: 900
    easing.type: Easing.OutCubic
  }

  // Error: one ~400 ms shake.
  SequentialAnimation {
    id: shakeAnim
    NumberAnimation { target: root; property: "shakeX"; to: -5; duration: 60 }
    NumberAnimation { target: root; property: "shakeX"; to: 5; duration: 80 }
    NumberAnimation { target: root; property: "shakeX"; to: -4; duration: 80 }
    NumberAnimation { target: root; property: "shakeX"; to: 4; duration: 80 }
    NumberAnimation { target: root; property: "shakeX"; to: 0; duration: 100 }
  }

  Item {
    id: visual
    width: root.width
    height: root.height
    x: root.shakeX

    Rectangle {
      id: outer
      anchors.centerIn: parent
      width: visual.width
      height: visual.height
      radius: width / 2
      color: "transparent"
      border.width: 2
      border.color: root.tone
      opacity: {
        if (root.orb === "thinking")
          return 0.22 + 0.38 * (0.5 - 0.5 * Math.cos(root.breathPhase * 2 * Math.PI))
        if (root.orb === "working")
          return 0.22 + 0.38 * (0.5 - 0.5 * Math.cos(root.pulsePhase * 2 * Math.PI))
        if (root.orb === "paused") return 0.72
        if (root.orb === "error") return 0.72
        if (root.orb === "done") return 0.9 * (1 - root.donePhase)
        if (root.orb === "listening") return 0
        return 0.25
      }
      scale: {
        if (root.orb === "thinking")
          return 1 + 0.12 * (0.5 - 0.5 * Math.cos(root.breathPhase * 2 * Math.PI))
        if (root.orb === "working")
          return 1 + 0.10 * (0.5 - 0.5 * Math.cos(root.pulsePhase * 2 * Math.PI))
        if (root.orb === "done") return 0.72 + 0.85 * root.donePhase
        return 1
      }
    }

    Repeater {
      model: 3
      Rectangle {
        required property int index
        anchors.centerIn: parent
        width: visual.width
        height: visual.height
        radius: width / 2
        color: "transparent"
        border.width: 2
        border.color: root.tone
        visible: root.orb === "listening"
        readonly property real ringPhase: (((root.listenPhase + index / 3) % 1) + 1) % 1
        scale: 0.55 + ringPhase * 0.85
        opacity: root.orb === "listening" ? (1 - ringPhase) * 0.65 : 0
      }
    }
  }
}
