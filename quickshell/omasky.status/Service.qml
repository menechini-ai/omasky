import QtQuick
import Quickshell.Io
import "Model.js" as Model

// Talks to the daemon only through the `omasky` CLI: `events` stays connected,
// actions are one-shot processes with a fixed argv and no shell.
Item {
  id: root

  property string omaskyBin: "omasky"
  // The harness replaces this to point at a fake binary.
  property var command: [omaskyBin, "events"]

  property string uiState: "off"
  property bool connected: false
  property string heard: ""
  property string reply: ""
  property int pendingId: -1
  property string shortcut: ""
  property bool overlayAvailable: false
  property bool overlayOn: false

  function _apply(line) {
    var next = Model.reduce({
      uiState: uiState, heard: heard, reply: reply, pendingId: pendingId,
      overlayAvailable: overlayAvailable, overlayOn: overlayOn
    }, line)
    connected = true
    uiState = next.uiState
    heard = next.heard
    reply = next.reply
    pendingId = next.pendingId
    overlayAvailable = next.overlayAvailable
    overlayOn = next.overlayOn
  }

  function _enqueue(argv) {
    // Queue: quick clicks neither overwrite each other nor race out of order.
    if (_queue.length >= 16) return
    _queue.push([omaskyBin].concat(argv))
    _next()
  }
  function _act(verb) { _enqueue([verb]) }
  property var _queue: []
  property bool _busy: false
  function _next() {
    if (_busy || _queue.length === 0) return
    _busy = true
    actionComponent.createObject(root, { command: _queue.shift(), running: true })
  }
  function toggle() { _act("toggle") }
  function confirm() { _act("confirm") }
  function deny() { _act("deny") }
  function cancel() { _act("cancel") }
  function overlay(on) { _enqueue(["overlay", on ? "on" : "off"]) }

  function refreshShortcut() {
    if (shortcutProcess.running) return
    shortcutProcess.running = true
  }

  Process {
    id: eventsProcess
    command: root.command
    running: true
    stdout: SplitParser {
      onRead: function(line) { root._apply(line) }
    }
    // Exit 1 is the daemon being down: not an error, just "off".
    onExited: function(exitCode) {
      root.connected = false
      root.uiState = "off"
      root.pendingId = -1
    }
  }

  // Reconnects only while disconnected; no timer runs when connected.
  Timer {
    interval: 5000
    repeat: true
    running: !root.connected && !eventsProcess.running
    onTriggered: eventsProcess.running = true
  }

  Component {
    id: actionComponent
    Process {
      property bool done: false
      // Runs once, on exit or when the binary could not even start.
      function finish() {
        if (done) return
        done = true
        root._busy = false
        destroy()
        root._next()
      }
      onExited: finish()
      onRunningChanged: if (!running) finish()
    }
  }

  Process {
    id: shortcutProcess
    command: [root.omaskyBin, "discover", "shortcuts", "Omasky", "--json"]
    stdout: StdioCollector {
      id: shortcutOut
      waitForEnd: true
    }
    onExited: function(exitCode) {
      if (exitCode === 0) root.shortcut = Model.shortcutKeys(shortcutOut.text)
    }
  }
}
