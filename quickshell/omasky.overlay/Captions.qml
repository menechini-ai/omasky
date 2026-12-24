import QtQuick
import "Model.js" as Model
import "Geometry.js" as Geometry
import "Theme.js" as Theme

// Heard, step and reply captions. The caps, expiry and mode hiding live in
// Model.js; here they are shown as plain-text capsules positioned by
// Geometry.captionBox. Nothing is stored or written.
Item {
  id: root

  property var state: Model.initial()
  property string lang: "pt-BR"
  property var theme: Theme.parse("")
  property var orb: ({ x: 0, y: 0, width: 32, height: 32 })
  property var screen: ({ width: 0, height: 0 })
  property int margin: 32
  property bool shown: true

  readonly property var cap: Model.captions(state, lang)
  readonly property string heardText: Model.clean(cap.heard, 120)
  readonly property string stepText: Model.clean(cap.step, 60)
  readonly property string replyText: Model.clean(cap.reply, 200)
  readonly property bool hasAny:
    heardText !== "" || stepText !== "" || replyText !== ""
  readonly property int rows:
    (heardText !== "" ? 1 : 0) + (stepText !== "" ? 1 : 0) + (replyText !== "" ? 1 : 0)
  readonly property real captionWidth:
    Math.max(0, Math.min(560, Number(screen.width || 0) - 2 * margin))
  readonly property real captionHeight:
    rows * 36 + Math.max(0, rows - 1) * 6
  readonly property var box: Geometry.captionBox(
    orb, { width: captionWidth, height: captionHeight }, screen, margin)

  x: box.x
  y: box.y
  width: box.width
  height: box.height
  visible: shown && hasAny

  Column {
    id: stack
    width: root.width
    spacing: 6

    Caption {
      width: stack.width
      height: 36
      text: root.heardText
      role: "foreground"
      theme: root.theme
      visible: root.heardText !== ""
    }

    Caption {
      width: stack.width
      height: 36
      text: root.stepText
      role: "accent"
      theme: root.theme
      visible: root.stepText !== ""
    }

    Caption {
      width: stack.width
      height: 36
      text: root.replyText
      role: "foreground"
      theme: root.theme
      visible: root.replyText !== ""
    }
  }
}
