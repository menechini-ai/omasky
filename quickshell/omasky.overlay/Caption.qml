import QtQuick
import "Theme.js" as Theme

// A single caption capsule. Always plain text: event strings never become rich
// text or markup.
Rectangle {
  id: root

  property string text: ""
  property string role: "foreground"
  property var theme: Theme.parse("")
  readonly property color textColor: {
    var t = theme
    if (t && typeof t === "object" && typeof t[role] === "string" &&
        /^#[0-9a-fA-F]{6}$/.test(t[role]))
      return t[role]
    var fallback = Theme.parse("")
    if (fallback && typeof fallback[role] === "string") return fallback[role]
    return "#cacccc"
  }
  readonly property color capsuleColor: {
    var t = theme
    if (t && typeof t === "object" && typeof t.background === "string" &&
        /^#[0-9a-fA-F]{6}$/.test(t.background))
      return t.background
    return Theme.parse("").background
  }

  implicitWidth: 420
  implicitHeight: 40
  visible: text !== ""
  radius: height / 2
  color: capsuleColor
  clip: true

  Text {
    id: label
    anchors.fill: parent
    anchors.leftMargin: 16
    anchors.rightMargin: 16
    verticalAlignment: Text.AlignVCenter
    horizontalAlignment: Text.AlignLeft
    textFormat: Text.PlainText
    text: root.text
    color: root.textColor
    elide: Text.ElideRight
    wrapMode: Text.NoWrap
    font.pixelSize: 14
  }
}
