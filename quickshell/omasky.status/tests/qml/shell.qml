import Quickshell
import QtQuick
import Quickshell.Io
import "Model.js" as Model

// Drives the real Service against tests/fake-omasky.sh. The Python side owns
// the fake's directory: it creates `down` before the start, so the first
// connection fails, and reads argv.log after the run.
ShellRoot {
  Item {
    id: harness

    property string dir: Quickshell.env("FAKE_DIR")
    property int failures: 0
    property int step: 0
    property var steps: []
    property int waited: 0

    function check(name, got, want) {
      if (String(got) === String(want)) {
        console.log("  ok   " + name)
      } else {
        failures++
        console.log("  FAIL " + name + ": got " + JSON.stringify(got) + ", wanted " + JSON.stringify(want))
      }
    }

    function line(obj) { return JSON.stringify(obj) }

    // (a) The table the widget draws from.
    function viewChecks() {
      var states = ["idle", "listening", "transcribing", "thinking", "executing",
                    "speaking", "confirming", "interrupted", "error"]
      for (var i = 0; i < states.length; i++) {
        var v = Model.stateView(states[i])
        check("stateView " + states[i] + " label", v.label, states[i])
        check("stateView " + states[i] + " has glyph and color", v.glyph.length > 0 && v.colorKey.length > 0, true)
      }
      var off = Model.stateView("off")
      check("stateView off label", off.label, "off")
      check("stateView unknown falls back to off", Model.stateView("nope").label, "off")
      // The six states of the spec sheet, and off, read differently from one another.
      var six = ["off", "idle", "listening", "thinking", "speaking", "confirming", "error"]
      var keys = {}
      for (var j = 0; j < six.length; j++) keys[Model.stateView(six[j]).colorKey] = true
      check("off and the six sheet states have distinct color keys",
            Object.keys(keys).length, six.length)
    }

    // (b) and (c), through the real Service reducer.
    function reducerChecks() {
      var long = ""
      for (var i = 0; i < 700; i++) long += "x"
      service._apply(line({ type: "heard", text: long }))
      check("heard is cut at 600", service.heard.length, 600)
      service._apply(line({ type: "reply", text: long }))
      check("reply is cut at 600", service.reply.length, 600)
      service._apply(line({ type: "heard", text: "curto" }))
      check("short heard is kept whole", service.heard, "curto")
      service._apply(line({ type: "state", state: "confirming" }))
      service._apply(line({ type: "confirm_request", id: 42, name: "close_active_window", ttl_secs: 10 }))
      check("confirm_request shows the pending id", service.pendingId, 42)
      check("while confirming", service.uiState, "confirming")
      service._apply(line({ type: "state", state: "idle" }))
      check("leaving confirming clears the pending id", service.pendingId, -1)
      service._apply("not json")
      check("a broken line changes nothing", service.uiState, "idle")
      console.log("model_e_service_seguem_o_evento_overlay")
      service._apply(line({ type: "overlay", on: true }))
      check("overlay event on marks available", service.overlayAvailable, true)
      check("overlay event on marks overlay on", service.overlayOn, true)
      service._apply(line({ type: "unknown", on: false }))
      check("unknown event keeps overlay on", service.overlayOn, true)
      service._apply(line({ type: "overlay", on: false }))
      check("overlay event off keeps available", service.overlayAvailable, true)
      check("overlay event off marks overlay off", service.overlayOn, false)
    }

    function run(name, fn) { steps.push({ name: name, fn: fn }) }
    function waitFor(name, cond, then) {
      steps.push({ name: name, cond: cond, fn: then })
    }

    Component.onCompleted: {
      console.log("state map")
      viewChecks()

      console.log("daemon stopped")
      waitFor("the first events attempt has failed", function() { return pump.ticks > 5 }, function() {
        check("daemon down: connected is false", service.connected, false)
        check("daemon down: uiState is off", service.uiState, "off")
        check("daemon down: the view is off", Model.stateView(service.uiState).label, "off")
        removeDown.running = true
      })
      waitFor("reconnects once the daemon is back", function() { return service.connected && service.pendingId === 7 }, function() {
        check("reconnected: connected is true", service.connected, true)
        check("fixture played: last state is error", service.uiState, "error")
        check("fixture played: heard cut at 600", service.heard.length, 600)
        check("fixture played: reply cut at 600", service.reply.length, 600)
        check("fixture played: confirm_request id seen", service.pendingId, 7)
        check("without overlay event: overlayAvailable is false", service.overlayAvailable, false)
        check("without overlay event: overlayOn is false", service.overlayOn, false)
        console.log("reducer")
        reducerChecks()
        console.log("service_roda_overlay_on_e_off_com_argv_fixo")
      })
      // One click at a time, as a person would: the action process is shared.
      var verbs = ["toggle", "confirm", "deny", "cancel"]
      verbs.forEach(function(verb) {
        waitFor("click " + verb, function() { return pump.ticks > pump.mark + 3 }, function() {
          service[verb]()
          pump.mark = pump.ticks
        })
      })
      waitFor("click overlay on", function() { return pump.ticks > pump.mark + 3 }, function() {
        service.overlay(true)
        pump.mark = pump.ticks
      })
      waitFor("click overlay off", function() { return pump.ticks > pump.mark + 3 }, function() {
        service.overlay(false)
        pump.mark = pump.ticks
      })
      // Fast clicks, no spacing: every action must still reach the daemon.
      waitFor("rapid clicks", function() { return pump.ticks > pump.mark + 3 }, function() {
        console.log("rapid clicks")
        service.toggle(); service.confirm(); service.deny(); service.cancel()
        service.overlay(true); service.overlay(false)
        pump.mark = pump.ticks
      })
      waitFor("clicks settled", function() { return pump.ticks > pump.mark + 10 }, function() {
        console.log("shortcut")
        service.refreshShortcut()
      })
      waitFor("the shortcut is read", function() { return service.shortcut !== "" }, function() {
        check("refreshShortcut reads the key combo", service.shortcut, "SUPER SHIFT + V")
        console.log("daemon stops again")
        makeDown.running = true
      })
      waitFor("goes off after the daemon stops", function() { return !service.connected }, function() {
        check("stopped again: uiState is off", service.uiState, "off")
        check("stopped again: pending id cleared", service.pendingId, -1)
        removeDown.running = true
      })
      waitFor("reconnects a second time", function() { return service.connected }, function() {
        check("second reconnection", service.connected, true)
        console.log("action that cannot start")
        service.omaskyBin = "/nonexistent/omasky"
        for (var i = 0; i < 30; i++) service.toggle()
        check("queue is capped at 16", service._queue.length <= 16, true)
      })
      waitFor("the queue drains after start failures", function() { return !service._busy && service._queue.length === 0 }, function() {
        check("queue is not stuck", service._busy, false)
        console.log(failures === 0 ? "ALL OK" : failures + " FAILED")
        Qt.exit(failures === 0 ? 0 : 1)
      })
      pump.start()
    }

    // Walks the steps: each waits for its condition (up to 20 s) and then runs.
    property Timer pump: Timer {
      interval: 100
      repeat: true
      property int ticks: 0
      property int mark: 0
      onTriggered: {
        ticks++
        if (harness.step >= harness.steps.length) { stop(); return }
        var s = harness.steps[harness.step]
        if (s.cond && !s.cond()) {
          harness.waited++
          if (harness.waited > 200) {
            harness.failures++
            console.log("  FAIL timeout waiting: " + s.name)
            console.log(harness.failures + " FAILED")
            stop()
          }
          return
        }
        harness.waited = 0
        harness.step++
        s.fn()
      }
    }

    property Process removeDown: Process { command: ["rm", "-f", harness.dir + "/down"] }
    property Process makeDown: Process { command: ["touch", harness.dir + "/down"] }
  }

  Service {
    id: service
    omaskyBin: Quickshell.env("FAKE_OMASKY")
  }
}
