import QtQuick
import Quickshell.Io
import "Model.js" as Model

// Talks to the settings only through the `omasky` CLI with fixed argv and no shell.
// Keys are written to the child's stdin; nothing secret is kept in properties.
Item {
  id: root

  property string omaskyBin: "omasky"
  property var command: [omaskyBin, "settings", "get", "--json"]

  property bool daemonOn: false
  property bool busy: false
  property var view: null
  property var catalog: []
  property string pendingRemoteKey: ""
  property string pendingRemoteValue: ""
  property string message: ""

  signal remoteRequested(string key, string value)

  function refresh() {
    if (getProcess.running) return
    getProcess.running = true
    if (!statusProcess.running) statusProcess.running = true
    if (!catalogProcess.running) catalogProcess.running = true
  }

  function _enqueue(argv, stdinText) {
    if (argv.length === 0) return
    if (_queue.length >= 16) return
    _queue.push({ argv: [omaskyBin].concat(argv), stdinText: stdinText || "" })
    _next()
  }
  property var _queue: []
  property bool _active: false
  function _next() {
    if (_active || _queue.length === 0) return
    _active = true
    var job = _queue.shift()
    actionComponent.createObject(root, {
      command: job.argv, stdinText: job.stdinText, running: true
    })
  }

  // Requests `settings set`. Remote requires explicit confirmation first.
  function setValue(key, value) {
    var warn = Model.remoteWarning(view, key, value)
    if (warn !== "") {
      pendingRemoteKey = key
      pendingRemoteValue = value
      remoteRequested(key, value)
      return false
    }
    submitValue(key, value, false)
    return true
  }
  function submitValue(key, value, yes) {
    _enqueue(Model.setArgv(key, value, yes === true))
  }
  function confirmRemote() {
    if (pendingRemoteKey === "") return
    var k = pendingRemoteKey, v = pendingRemoteValue
    pendingRemoteKey = ""
    pendingRemoteValue = ""
    submitValue(k, v, true)
  }
  function cancelRemote() { pendingRemoteKey = ""; pendingRemoteValue = "" }

  // Key comes from the masked field; goes only to the process stdin.
  function setKey(id, secret) {
    if (secret === "" || String(secret).indexOf("\n") >= 0) return
    _enqueue(Model.setKeyArgv(id), String(secret) + "\n")
  }
  function apply() { _enqueue(Model.applyArgv(), "") }

  Process {
    id: statusProcess
    command: [root.omaskyBin, "status"]
    onExited: function(exitCode) { root.daemonOn = exitCode === 0 }
  }

  Process {
    id: eventsProcess
    command: [root.omaskyBin, "events"]
    running: true
    onRunningChanged: if (running) root.daemonOn = true
    onExited: function(exitCode) {
      // Daemon down is "off", not an error; reconnect only after a delay.
      root.daemonOn = false
      reconnectTimer.running = true
    }
  }
  Timer {
    id: reconnectTimer
    interval: 5000
    repeat: false
    onTriggered: if (!eventsProcess.running) eventsProcess.running = true
  }

  Process {
    id: getProcess
    command: [root.omaskyBin, "settings", "get", "--json"]
    stdout: StdioCollector { id: getOut; waitForEnd: true }
    onExited: function(exitCode) {
      if (exitCode === 0) {
        var parsed = Model.parseSettings(getOut.text)
        if (parsed) root.view = parsed
      }
    }
  }

  Process {
    id: catalogProcess
    command: [root.omaskyBin, "providers", "catalog", "--json"]
    stdout: StdioCollector { id: catalogOut; waitForEnd: true }
    onExited: function(exitCode) {
      if (exitCode === 0) root.catalog = Model.parseCatalog(catalogOut.text)
    }
  }

  Component {
    id: actionComponent
    Process {
      property bool done: false
      property string stdinText: ""
      stdinEnabled: true
      function finish(code) {
        if (done) return
        done = true
        root._active = false
        if (code === 0) root.message = "ok"
        else root.message = "erro"
        destroy()
        root._next()
        if (code === 0) root.refresh()
      }
      onStarted: function() {
        if (stdinText !== "") write(stdinText)
        stdinEnabled = false
      }
      onExited: function(code) { finish(code) }
      onRunningChanged: if (!running && !done) finish(1)
    }
  }
}
