import Quickshell
import QtQuick
import Quickshell.Io
import "Model.js" as Model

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
    function run(name, fn) { steps.push({ name: name, fn: fn }) }
    function waitFor(name, cond, then) { steps.push({ name: name, cond: cond, fn: then }) }

    function modelChecks() {
      var st = Model.initialState()
      check("initial daemonOn is false", st.daemonOn, false)
      check("initial view is null", st.view, null)
      var s = Model.parseSettings('{"provider":{"active":"openai","model":"gpt"},"providers":[{"id":"openai","local":false}],"mouth":{"provider":"kokoro","local":true},"autonomy":{"mode":"dry-run"},"overlay":{"enabled":true},"usage":{"today":"2026-12-22","providers":{}}}')
      check("parses provider", s.provider.active, "openai")
      check("parses local mouth", s.mouth.local, true)
      check("parses overlay", s.overlay.enabled, true)
      check("broken json is null", Model.parseSettings("nope"), null)
      check("catalog parsed", Model.parseCatalog('[{"id":"openai","local":false}]')[0].id, "openai")
      check("valid key mouth.provider", Model.validKey("mouth.provider"), true)
      check("valid key provider.openai.enabled", Model.validKey("provider.openai.enabled"), true)
      check("invalid key api_key", Model.validKey("api_key"), false)
      check("set argv fixed", Model.setArgv("mouth.rate", "1.0", false).join("|"), "settings|set|mouth.rate|1.0")
      check("set argv yes", Model.setArgv("provider.openai.enabled", "true", true).join("|"), "settings|set|provider.openai.enabled|true|--yes")
      check("unknown key gives no argv", Model.setArgv("folders.allow", "/", false).length, 0)
      check("remote warning for remote enable", Model.remoteWarning(s, "provider.openai.enabled", "true"), "remote.warning")
      check("local enable has no warning", Model.remoteWarning(s, "provider.ollama.enabled", "true"), "")
      check("disabled remote has no warning", Model.remoteWarning(s, "provider.openai.enabled", "false"), "")
      check("remote active warns", Model.remoteWarning(s, "provider.active", "openai"), "remote.warning")
      var localActive = {"provider":{"active":"ollama","model":""},"providers":[{"id":"ollama","local":true},{"id":"openai","local":false},{"id":"anthropic","local":false}]}
      check("local to remote active warns", Model.remoteWarning(localActive, "provider.active", "openai"), "remote.warning")
      check("local to local active has no warning", Model.remoteWarning(localActive, "provider.active", "ollama"), "")
      check("local active model has no warning", Model.remoteWarning(localActive, "provider.model", "llama3"), "")
      check("set-key argv fixed", Model.setKeyArgv("openai").join("|"), "settings|set-key|openai")
      check("apply argv fixed", Model.applyArgv().join("|"), "reload")
    }

    Component.onCompleted: {
      console.log("model")
      modelChecks()
      waitFor("settings loaded", function() { return service.view !== null && service.catalog.length === 2 }, function() {
        check("provider parsed from CLI", service.view.provider.active, "ollama")
        check("catalog parsed from CLI", service.catalog[0].id, "openai")
        check("daemon down shows off", service.daemonOn, false)
        check("daemon off is not an error", service.view !== null, true)
        removeDown.running = true
        waitFor("daemon up", function() { return service.daemonOn }, function() {
          check("daemon on", service.daemonOn, true)
          // Remote activation must ask first and not call the CLI.
          check("remote needs confirmation", service.setValue("provider.openai.enabled", "true"), false)
          check("pending remote stored", service.pendingRemoteKey, "provider.openai.enabled")
          service.confirmRemote()
          // Local toggle and voice go straight through.
          service.setValue("provider.ollama.enabled", "false")
          service.setValue("mouth.provider", "kokoro")
          service.setKey("openai", "SEGREDO_XYZ")
          service.apply()
          waitFor("actions settled", function() { return !service._active && service._queue.length === 0 }, function() {
            console.log(failures === 0 ? "ALL OK" : failures + " FAILED")
            Qt.exit(failures === 0 ? 0 : 1)
          })
        })
      })
      pump.start()
    }

    property Timer pump: Timer {
      interval: 100
      repeat: true
      property int ticks: 0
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
  }

  Service {
    id: service
    omaskyBin: Quickshell.env("FAKE_OMASKY")
    Component.onCompleted: refresh()
  }
}
