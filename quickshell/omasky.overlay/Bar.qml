import QtQuick
import Quickshell
import Quickshell.Wayland
import Quickshell.Io
import "BarModel.js" as BarModel
import "Theme.js" as Theme

PanelWindow {
  id: root

  property var state: BarModel.initial()
  property string lang: "pt-BR"
  property var theme: Theme.parse("")
  property string omaskyBin: Quickshell.env("OMASKY_OVERLAY_BIN") || "omasky"
  property var targetScreen: null
  property string errorText: ""
  property int maxPendingAttempts: 3
  property var pendingCheck: BarModel.pendingCheck(-1)
  property var queue: []
  property bool busy: false

  readonly property bool open: state !== null && state.open === true
  readonly property var strings: BarModel.strings(lang)
  readonly property var pending: state && state.pending ? state.pending : null
  readonly property bool hasPending: pending !== null && state.daemonState === "confirming"
  readonly property var pendingFields: pending && pending.fields ? pending.fields : []
  readonly property bool allowEnabled: root.hasPending &&
    BarModel.pendingCanAllow(root.pendingCheck, root.pending ? root.pending.id : -1)
  readonly property string heardText: BarModel.visibleText(state ? state.heard : "")
  readonly property string stepText: BarModel.visibleText(state ? state.step : "")
  readonly property string replyText: BarModel.visibleText(state ? state.reply : "")
  readonly property string pendingTitle: BarModel.label(pending ? pending.name : "", root.lang)

  visible: open
  color: root.theme.background
  screen: root.targetScreen ? root.targetScreen : (Quickshell.screens.length > 0 ? Quickshell.screens[0] : null)
  anchors {
    bottom: true
  }
  margins {
    bottom: 24
  }
  implicitWidth: Math.min(720, root.targetScreen ? Math.max(300, root.targetScreen.width - 64) : 720)
  implicitHeight: Math.min(520, content.implicitHeight + 32)
  exclusionMode: ExclusionMode.Ignore
  exclusiveZone: 0
  WlrLayershell.namespace: "omasky-bar"
  WlrLayershell.layer: WlrLayer.Overlay
  WlrLayershell.keyboardFocus: open && BarModel.focus(state) ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None

  function applyLine(raw) {
    root.state = BarModel.reduce(root.state, raw, Date.now())
  }

  onStateChanged: root.syncPending()
  onOpenChanged: {
    if (!root.open) root.errorText = ""
    root.pendingCheck = BarModel.pendingCheck(-1)
    root.syncPending()
  }

  function syncPending() {
    if (!root.open) return
    var st = root.state || BarModel.initial()
    if (st.daemonState === "confirming") {
      var id = st.pending ? Number(st.pending.id) : -1
      if (id >= 0 && root.pendingCheck.id !== id)
        root.pendingCheck = BarModel.pendingCheck(id)
      root.askPending()
    } else {
      root.pendingCheck = BarModel.pendingCheck(-1)
    }
  }

  function askPending() {
    var step = BarModel.pendingAsk(root.pendingCheck, root.maxPendingAttempts)
    root.pendingCheck = step.check
    if (step.ask) root.enqueue(JSON.stringify({ cmd: "pending" }))
  }

  function enqueue(payload) {
    root.queue = root.queue.concat([String(payload)])
    root.nextRequest()
  }

  function nextRequest() {
    if (root.busy || root.queue.length === 0) return
    var payload = root.queue[0]
    root.queue = root.queue.slice(1)
    root.busy = true
    requestComponent.createObject(root, { payload: payload, running: true })
  }

  function errorMessage(resp, errText) {
    if (resp && resp.type === "error") {
      var message = typeof resp.message === "string" && resp.message.length > 0
        ? resp.message : root.strings.error
      return BarModel.visibleText(message)
    }
    var text = String(errText === undefined || errText === null ? "" : errText).trim()
    return BarModel.visibleText(text.length > 0 ? text : root.strings.error)
  }

  function finishRequest(outText, errText, exitCode, reqPayload) {
    var raw = String(outText === undefined || outText === null ? "" : outText).trim()
    var resp = null
    if (raw !== "") {
      try { resp = JSON.parse(raw) } catch (e) { resp = null }
    }
    var reqCmd = ""
    try {
      var req = JSON.parse(String(reqPayload === undefined || reqPayload === null ? "" : reqPayload))
      if (req && typeof req.cmd === "string") reqCmd = req.cmd
    } catch (e) { reqCmd = "" }
    if (reqCmd === "pending") {
      if (resp && resp.type === "pending" && root.pendingCheck.id < 0)
        root.pendingCheck = BarModel.pendingCheck(Number(resp.id))
      var matched = resp && resp.type === "pending" &&
        root.pendingCheck.id >= 0 &&
        Number(resp.id) === root.pendingCheck.id
      root.pendingCheck = BarModel.pendingAnswer(root.pendingCheck, resp)
      if (matched) {
        root.errorText = ""
        root.state = BarModel.reduce(root.state, raw, Date.now())
      } else {
        var failed = (resp && resp.type === "error") || exitCode !== 0
        root.errorText = failed ? root.errorMessage(resp, errText) : ""
        root.askPending()
      }
      return
    }
    if (resp && (resp.type === "error" || resp.type === "ok" || resp.type === "pending")) {
      root.errorText = resp.type === "error" ? root.errorMessage(resp, errText) : ""
    } else if (exitCode !== 0) {
      root.errorText = root.errorMessage(resp, errText)
    }
  }

  function send() {
    if (field.text.length === 0) return
    var value = field.text
    field.text = ""
    root.enqueue(JSON.stringify({ cmd: "bar_send", text: value }))
  }

  function speak() {
    root.enqueue(JSON.stringify({ cmd: "toggle" }))
  }

  function allow() {
    if (!root.allowEnabled) return
    root.confirm(true)
  }

  function cancel() {
    root.confirm(false)
  }

  function confirm(accept) {
    if (!root.pending) return
    if (accept && !root.allowEnabled) return
    root.enqueue(BarModel.request("confirm", root.pending.id, accept))
  }

  function closeBar() {
    root.enqueue(JSON.stringify({ cmd: "bar", open: false }))
  }

  Component {
    id: requestComponent
    Process {
      id: requestProcess
      property string payload: ""
      property bool done: false
      command: [root.omaskyBin, "bar", "request"]
      stdinEnabled: true
      stdout: StdioCollector { id: requestOut; waitForEnd: true }
      stderr: StdioCollector { id: requestErr; waitForEnd: true }
      onStarted: function() {
        requestProcess.write(requestProcess.payload + "\n")
        requestProcess.stdinEnabled = false
      }
      onExited: function(exitCode) {
        if (requestProcess.done) return
        requestProcess.done = true
        root.finishRequest(requestOut.text, requestErr.text, exitCode, requestProcess.payload)
        requestProcess.destroy()
        root.busy = false
        root.nextRequest()
      }
      onRunningChanged: {
        if (requestProcess.running || requestProcess.done) return
        Qt.callLater(function() {
          if (requestProcess.done || requestProcess.running) return
          requestProcess.done = true
          root.finishRequest(requestOut.text, requestErr.text, 1, requestProcess.payload)
          requestProcess.destroy()
          root.busy = false
          root.nextRequest()
        })
      }
    }
  }

  Column {
    id: content
    x: 16
    y: 16
    width: root.width - 32
    spacing: 10

    Row {
      width: parent.width
      spacing: 8

      Rectangle {
        width: parent.width - sendButton.width - speakButton.width - parent.spacing * 2
        height: 42
        radius: 8
        color: root.theme.background
        border.width: 1
        border.color: root.theme.muted

        Text {
          anchors.left: parent.left
          anchors.leftMargin: 10
          anchors.verticalCenter: parent.verticalCenter
          visible: field.text.length === 0
          text: root.strings.inputHint
          textFormat: Text.PlainText
          color: root.theme.muted
          font.pixelSize: 15
        }

        TextInput {
          id: field
          anchors.fill: parent
          anchors.leftMargin: 10
          anchors.rightMargin: 10
          verticalAlignment: TextInput.AlignVCenter
          color: root.theme.foreground
          selectionColor: root.theme.accent
          selectedTextColor: root.theme.background
          font.pixelSize: 15
          clip: true
          focus: root.open && BarModel.focus(root.state)
          onAccepted: root.send()
          Keys.onEscapePressed: function(event) {
            root.closeBar()
            event.accepted = true
          }
        }
      }

      Rectangle {
        id: sendButton
        width: 72
        height: 42
        radius: 8
        color: root.theme.accent

        Text {
          anchors.centerIn: parent
          text: root.strings.send
          textFormat: Text.PlainText
          color: root.theme.background
          font.pixelSize: 13
        }

        MouseArea {
          anchors.fill: parent
          onClicked: root.send()
        }
      }

      Rectangle {
        id: speakButton
        width: 78
        height: 42
        radius: 8
        color: root.theme.muted

        Text {
          anchors.centerIn: parent
          text: root.state && root.state.daemonState === "listening"
            ? root.strings.stop : root.strings.speak
          textFormat: Text.PlainText
          color: root.theme.background
          font.pixelSize: 13
        }

        MouseArea {
          anchors.fill: parent
          onClicked: root.speak()
        }
      }
    }

    Text {
      visible: root.errorText.length > 0
      width: parent.width
      text: root.strings.error + ": " + root.errorText
      textFormat: Text.PlainText
      wrapMode: Text.Wrap
      color: root.theme.urgent
      font.pixelSize: 13
    }

    Rectangle {
      visible: root.hasPending
      width: parent.width
      implicitHeight: pendingColumn.implicitHeight + 20
      radius: 10
      color: root.theme.background
      border.width: 1
      border.color: root.theme.warning

      Column {
        id: pendingColumn
        x: 10
        y: 10
        width: parent.width - 20
        spacing: 8

        Flickable {
          id: pendingFlick
          width: parent.width
          height: Math.min(180, pendingBody.implicitHeight)
          contentWidth: width
          contentHeight: pendingBody.implicitHeight
          clip: true
          boundsBehavior: Flickable.StopAtBounds
          interactive: contentHeight > height

          Column {
            id: pendingBody
            width: pendingFlick.width
            spacing: 8

            Text {
              width: parent.width
              text: root.strings.pending
              textFormat: Text.PlainText
              color: root.theme.warning
              font.pixelSize: 13
              font.bold: true
            }

            Text {
              width: parent.width
              text: root.pendingTitle
              textFormat: Text.PlainText
              wrapMode: Text.Wrap
              color: root.theme.foreground
              font.pixelSize: 14
              font.bold: true
            }

            Repeater {
              model: root.pendingFields
              delegate: Text {
                width: pendingBody.width
                text: BarModel.label(modelData.key, root.lang) + ": " +
                  BarModel.fieldValue(modelData.key, modelData.value, root.lang)
                textFormat: Text.PlainText
                wrapMode: Text.Wrap
                color: root.theme.foreground
                font.pixelSize: 13
              }
            }
          }
        }

        Row {
          id: pendingButtons
          spacing: 10

          Rectangle {
            id: allowButton
            width: 110
            height: 38
            radius: 8
            color: root.allowEnabled ? root.theme.accent : root.theme.muted

            Text {
              anchors.centerIn: parent
              text: root.strings.allow
              textFormat: Text.PlainText
              color: root.theme.background
              font.pixelSize: 13
            }

            MouseArea {
              anchors.fill: parent
              enabled: root.allowEnabled
              onClicked: root.allow()
            }
          }

          Rectangle {
            id: cancelButton
            width: 110
            height: 38
            radius: 8
            color: root.theme.urgent

            Text {
              anchors.centerIn: parent
              text: root.strings.cancel
              textFormat: Text.PlainText
              color: root.theme.background
              font.pixelSize: 13
            }

            MouseArea {
              anchors.fill: parent
              onClicked: root.cancel()
            }
          }
        }
      }
    }

    Text {
      visible: root.heardText.length > 0
      width: parent.width
      text: root.strings.heard + ": " + root.heardText
      textFormat: Text.PlainText
      wrapMode: Text.Wrap
      color: root.theme.foreground
      font.pixelSize: 13
    }

    Text {
      visible: root.stepText.length > 0
      width: parent.width
      text: root.strings.step + ": " + root.stepText
      textFormat: Text.PlainText
      wrapMode: Text.Wrap
      color: root.theme.accent
      font.pixelSize: 13
    }

    Flickable {
      id: replyFlick
      visible: root.replyText.length > 0
      width: parent.width
      height: Math.min(220, replyLabel.implicitHeight)
      contentWidth: width
      contentHeight: replyLabel.implicitHeight
      clip: true
      boundsBehavior: Flickable.StopAtBounds

      Text {
        id: replyLabel
        width: replyFlick.width
        text: root.replyText
        textFormat: Text.PlainText
        wrapMode: Text.Wrap
        color: root.theme.foreground
        font.pixelSize: 14
      }
    }
  }
}
