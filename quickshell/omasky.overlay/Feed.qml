import QtQuick
import Quickshell
import Quickshell.Io
import "Model.js" as Model
import "Geometry.js" as Geometry

// Reads `omasky events` as a Process and asks the geometry of the desktop only
// when a step has a target or when the overlay leaves idle. No shell, no
// network, no files: every command has a fixed argv.
Item {
  id: root

  property string omaskyBin: Quickshell.env("OMASKY_OVERLAY_BIN") || "omasky"
  property string hyprctlBin: "hyprctl"
  property var command: [omaskyBin, "events"]
  property int maxHyprBytes: 524288
  property int hyprTimeoutMs: 1500

  property var state: Model.initial()
  property bool connected: false
  property bool gaveUpEmitted: false
  property int attempts: 0
  property int retries: 0

  property var _monitors: []
  property var _clients: []
  property var _active: null
  property var _hyprQueue: []
  property var _pendingHypr: null
  property bool _hyprOverflow: false
  property bool _hyprTimedOut: false
  property bool _eventsInFlight: false

  signal line(string line)
  signal geometry(var data)
  signal gaveUp()

  Component.onCompleted: root._startEvents()

  function _startEvents() {
    if (root.gaveUpEmitted || eventsProcess.running || root._eventsInFlight) return
    root.attempts++
    root._eventsInFlight = true
    eventsProcess.running = true
  }

  function _eventsExited(exitCode) {
    if (!root._eventsInFlight) return
    root._eventsInFlight = false
    root.connected = false
    if (root.gaveUpEmitted) return
    if (root.retries >= 3) {
      root.gaveUpEmitted = true
      root.gaveUp()
      return
    }
    root.retries++
    retryTimer.restart()
  }

  function _scheduleExpiry() {
    var deadline = Model.nextDeadline(root.state)
    if (deadline > 0) {
      expiryTimer.interval = Math.max(0, deadline - Date.now())
      expiryTimer.restart()
    } else {
      expiryTimer.stop()
    }
  }

  function _applyLine(raw) {
    var now = Date.now()
    var previous = root.state
    var next = Model.reduce(previous, raw, now)
    root.state = next
    root.line(raw)
    root._scheduleExpiry()

    var ev = null
    try { ev = JSON.parse(String(raw)) } catch (e) { return }
    if (!ev || typeof ev !== "object" || Array.isArray(ev)) return
    if (next.mode !== "normal") return
    if (ev.type === "step" && next.stepTarget) {
      root._queryTarget(next.stepTarget)
      return
    }
    if (previous.orb === "idle" && next.orb !== "idle") root._queryWake()
  }

  function _onEventLine(raw) {
    root.connected = true
    root.retries = 0
    root._applyLine(raw)
  }

  function _queryWake() {
    root._hypr("monitors", function(text) {
      var monitors = Geometry.parseMonitors(text)
      root._monitors = monitors
      var focused = -1
      for (var i = 0; i < monitors.length; i++) {
        if (monitors[i].focused) { focused = i; break }
      }
      root.geometry({ reason: "wake", monitors: monitors, focused: focused })
    })
  }

  function _queryTarget(target) {
    if (target.kind === "active_window") {
      root._hypr("activewindow", function(text) {
        var active = Geometry.parseActive(text)
        root._active = active
        var result = Geometry.resolve(target, {
          monitors: root._monitors, clients: root._clients, active: active
        }, Quickshell.screens)
        root.geometry({ reason: "target", target: target, point: result })
      })
      return
    }
    if (target.kind === "workspace") {
      root._hypr("monitors", function(mtext) {
        var monitors = Geometry.parseMonitors(mtext)
        root._monitors = monitors
        root._hypr("clients", function(ctext) {
          var clients = Geometry.parseClients(ctext)
          root._clients = clients
          var result = Geometry.resolve(target, {
            monitors: monitors, clients: clients, active: root._active
          }, Quickshell.screens)
          root.geometry({ reason: "target", target: target, point: result })
        })
      })
    }
  }

  function _hypr(kind, cb) {
    root._hyprQueue.push({ kind: kind, cb: cb })
    root._nextHypr()
  }

  function _nextHypr() {
    if (root._pendingHypr || root._hyprQueue.length === 0) return
    if (hyprProcess.running) return
    var job = root._hyprQueue.shift()
    root._pendingHypr = job
    root._hyprOverflow = false
    root._hyprTimedOut = false
    hyprProcess.command = [root.hyprctlBin, "-j", job.kind]
    hyprProcess.running = true
    hyprTimer.restart()
  }

  function _hyprSize() {
    var d = hyprOut.data
    if (d === undefined || d === null) return hyprOut.text.length
    if (typeof d === "number") return d
    if (typeof d.length === "number") return d.length
    if (typeof d.byteLength === "number") return d.byteLength
    return hyprOut.text.length
  }

  function _finishHypr(exitCode) {
    hyprTimer.stop()
    var job = root._pendingHypr
    if (!job) { root._nextHypr(); return }
    root._pendingHypr = null
    var text = ""
    if (!root._hyprOverflow && !root._hyprTimedOut && exitCode === 0) {
      if (root._hyprSize() <= root.maxHyprBytes) text = hyprOut.text
    }
    job.cb(text)
    root._nextHypr()
  }

  function _hyprOverflowed() {
    if (!root._pendingHypr) return
    root._hyprOverflow = true
    var job = root._pendingHypr
    root._pendingHypr = null
    job.cb("")
    hyprProcess.running = false
  }

  Process {
    id: eventsProcess
    command: root.command
    stdout: SplitParser {
      onRead: function(line) { root._onEventLine(line) }
    }
    onExited: function(exitCode) { root._eventsExited(exitCode) }
  }

  Timer {
    id: retryTimer
    interval: 1000
    repeat: false
    onTriggered: root._startEvents()
  }

  Timer {
    id: expiryTimer
    repeat: false
    onTriggered: {
      root.state = Model.expire(root.state, Date.now())
      root._scheduleExpiry()
    }
  }

  Process {
    id: hyprProcess
    stdout: StdioCollector {
      id: hyprOut
      waitForEnd: false
      onDataChanged: {
        if (root._hyprSize() > root.maxHyprBytes) root._hyprOverflowed()
      }
    }
    onExited: function(exitCode) { root._finishHypr(exitCode) }
  }

  Timer {
    id: hyprTimer
    interval: root.hyprTimeoutMs
    repeat: false
    onTriggered: {
      var job = root._pendingHypr
      if (!job) return
      root._hyprTimedOut = true
      root._pendingHypr = null
      hyprTimer.stop()
      job.cb("")
      hyprProcess.running = false
    }
  }
}
