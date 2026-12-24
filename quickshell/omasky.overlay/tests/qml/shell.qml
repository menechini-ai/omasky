import Quickshell
import QtQuick
import Quickshell.Io
import "Model.js" as Model
import "Geometry.js" as Geometry
import "Theme.js" as Theme
import "BarModel.js" as BarModel

// Drives the real Model.js, Geometry.js, Theme.js and Feed.qml. The Python
// side owns the fake directory and checks the fake hyprctl argv log.
ShellRoot {
  Item {
    id: harness

    property string dir: Quickshell.env("FAKE_DIR")
    property int expectedEvents: Number(Quickshell.env("EXPECTED_EVENTS") || "0")
    property int failures: 0
    property int step: 0
    property int waited: 0
    property var steps: []
    property var feedLines: []
    property var geometries: []
    property int gaveUpCount: 0
    property int attemptsBefore: 0
    property var feedErrors: []
    property bool finished: false

    function rep(ch, n) {
      var s = ""
      for (var i = 0; i < n; i++) s += ch
      return s
    }
    function ev(obj) { return JSON.stringify(obj) }
    function same(errs, got, want, label) {
      if (String(got) !== String(want))
        errs.push(label + ": got " + JSON.stringify(got) + ", wanted " + JSON.stringify(want))
    }
    function ok(errs, cond, label) {
      if (!cond) errs.push(label)
    }
    function hasBad(s) {
      return /[\u0000-\u001f\u007f\u061c\u200e\u200f\u2028\u2029\u202a-\u202e\u2066-\u2069]/.test(String(s))
    }
    function report(name, errs) {
      if (errs.length === 0) {
        console.log("  ok   " + name)
      } else {
        failures++
        console.log("  FAIL " + name + ": " + errs.join("; "))
      }
    }
    function suite(name, fn) {
      var errs = []
      try { fn(errs) } catch (e) { errs.push("exception: " + e) }
      report(name, errs)
    }
    function st(name, now) {
      return Model.reduce(Model.initial(), ev({ type: "state", state: name }), now || 0)
    }
    function finish() {
      if (finished) return
      finished = true
      console.log(failures === 0 ? "ALL OK" : failures + " FAILED")
      Qt.exit(failures === 0 ? 0 : 1)
    }

    // (a) Pure reducer checks, CA8 to CA16.
    function modelChecks() {
      suite("estados_do_daemon_viram_sete_da_gota", function(errs) {
        var map = {
          idle: "idle", listening: "listening", transcribing: "thinking",
          thinking: "thinking", executing: "working", speaking: "working",
          confirming: "paused", interrupted: "idle", error: "error"
        }
        var seven = { idle: true, listening: true, thinking: true, working: true, paused: true, error: true, done: true }
        for (var key in map) {
          var s = st(key, 1000)
          var view = Model.orbView(s.orb)
          same(errs, view.name, map[key], "state " + key + " orb")
          ok(errs, seven[s.orb] === true, "state " + key + " fell outside the seven")
        }
        same(errs, Model.orbView("nope").name, "idle", "unknown orb falls back to idle")
      })

      suite("so_anima_em_escuta_pensando_trabalhando", function(errs) {
        ok(errs, !Model.isAnimating(st("idle", 0)), "idle should not animate")
        ok(errs, Model.isAnimating(st("listening", 0)), "listening should animate")
        ok(errs, Model.isAnimating(st("transcribing", 0)), "transcribing should animate")
        ok(errs, Model.isAnimating(st("thinking", 0)), "thinking should animate")
        ok(errs, Model.isAnimating(st("executing", 0)), "executing should animate")
        ok(errs, Model.isAnimating(st("speaking", 0)), "speaking should animate")
        ok(errs, !Model.isAnimating(st("confirming", 0)), "confirming should not animate")
        ok(errs, !Model.isAnimating(st("interrupted", 0)), "interrupted should not animate")
        ok(errs, !Model.isAnimating(st("error", 0)), "error should not animate")
        var done = Model.reduce(st("executing", 0), ev({ type: "state", state: "idle" }), 100)
        ok(errs, !Model.isAnimating(done), "done should not animate")
        var states = ["listening", "thinking", "working", "idle", "paused", "error", "done"]
        var want = { listening: true, thinking: true, working: true, idle: false, paused: false, error: false, done: false }
        for (var i = 0; i < states.length; i++) {
          same(errs, Model.isAnimating({ orb: states[i], mode: "normal" }), want[states[i]], "isAnimating " + states[i])
        }
      })

      suite("concluido_so_apos_trabalho_sem_erro", function(errs) {
        var fromExec = Model.reduce(st("executing", 1000), ev({ type: "state", state: "idle" }), 1500)
        same(errs, fromExec.orb, "done", "executing to idle gives done")
        same(errs, Model.expire(fromExec, 2399).orb, "done", "done lasts 900 ms (before)")
        same(errs, Model.expire(fromExec, 2400).orb, "idle", "done lasts 900 ms (at deadline)")
        var fromSpeak = Model.reduce(st("speaking", 1000), ev({ type: "state", state: "idle" }), 1500)
        same(errs, fromSpeak.orb, "done", "speaking to idle gives done")
        var fromThinking = Model.reduce(st("thinking", 1000), ev({ type: "state", state: "idle" }), 1500)
        same(errs, fromThinking.orb, "idle", "thinking to idle is not done")
        var fromListen = Model.reduce(st("listening", 1000), ev({ type: "state", state: "idle" }), 1500)
        same(errs, fromListen.orb, "idle", "listening to idle is not done")
        var interrupted = Model.reduce(st("executing", 1000), ev({ type: "state", state: "interrupted" }), 1500)
        same(errs, interrupted.orb, "idle", "interrupted is never done")
        var errored = Model.reduce(st("executing", 1000), ev({ type: "error", message: "x" }), 1400)
        errored = Model.reduce(errored, ev({ type: "state", state: "idle" }), 1500)
        same(errs, errored.orb, "error", "error then idle is never done (the error stays visible)")
        same(errs, errored.doneUntil, 0, "error then idle arms no done ring")
        var spoke = Model.reduce(st("speaking", 1000), ev({ type: "state", state: "idle" }), 1500)
        same(errs, Model.nextDeadline(spoke), 2400, "done arms a 900 ms deadline")
      })

      suite("legendas_truncadas_e_sem_controle", function(errs) {
        var noisy = rep("a", 10) + "\u0000\u0007\u001f\u007f\u061c\u200e\u202e\u2066" + rep("b", 130)
        var s = Model.reduce(Model.initial(), ev({ type: "heard", text: noisy }), 100)
        same(errs, s.heard.length, 120, "heard is cut at 120")
        ok(errs, !hasBad(s.heard), "heard has no control or bidi")
        s = Model.reduce(st("executing", 0), ev({ type: "step", label: noisy, sensitive: false }), 100)
        same(errs, s.step.length, 60, "step is cut at 60")
        ok(errs, !hasBad(s.step), "step has no control or bidi")
        s = Model.reduce(st("executing", 0), ev({ type: "reply", text: rep("c", 300) }), 100)
        same(errs, s.reply.length, 200, "reply is cut at 200")
        ok(errs, !hasBad(s.reply), "reply has no control or bidi")
        var literal = "<b>x</b>"
        var a = Model.reduce(Model.initial(), ev({ type: "heard", text: literal }), 0)
        var b = Model.reduce(Model.reduce(st("executing", 0), ev({ type: "step", label: literal }), 0), ev({ type: "reply", text: literal }), 0)
        var c = Model.captions(b, "pt-BR")
        same(errs, Model.captions(a, "pt-BR").heard, literal, "markup stays literal in heard")
        same(errs, c.step, literal, "markup stays literal in step")
        same(errs, c.reply, literal, "markup stays literal in reply")
      })

      suite("legendas_expiram_no_prazo", function(errs) {
        var h = Model.reduce(Model.initial(), ev({ type: "heard", text: "oi" }), 1000)
        same(errs, Model.nextDeadline(h), 5000, "heard deadline is now+4000")
        same(errs, Model.expire(h, 4999).heard, "oi", "heard alive before 4000 ms")
        same(errs, Model.expire(h, 5000).heard, "", "heard gone at 4000 ms")

        var stepActive = Model.reduce(st("executing", 0), ev({ type: "step", label: "fazendo", sensitive: false }), 100)
        var stepIdle = Model.reduce(stepActive, ev({ type: "state", state: "idle" }), 2000)
        same(errs, stepIdle.stepUntil, 5000, "step expires 3000 ms after idle")
        same(errs, Model.expire(stepIdle, 4999).step, "fazendo", "step alive before idle+3000")
        same(errs, Model.expire(stepIdle, 5000).step, "", "step gone at idle+3000")
        var stepAlreadyIdle = Model.reduce(Model.initial(), ev({ type: "step", label: "parado", sensitive: false }), 1000)
        same(errs, Model.expire(stepAlreadyIdle, 3999).step, "parado", "idle step alive before 3000")
        same(errs, Model.expire(stepAlreadyIdle, 4000).step, "", "idle step gone at 3000")

        var r10 = Model.reduce(st("executing", 0), ev({ type: "reply", text: rep("r", 10) }), 1000)
        same(errs, Model.nextDeadline(r10), 3950, "short reply deadline is 2500+45*len")
        same(errs, Model.expire(r10, 3949).reply.length, 10, "short reply alive before deadline")
        same(errs, Model.expire(r10, 3950).reply, "", "short reply gone at deadline")
        var r200 = Model.reduce(st("executing", 0), ev({ type: "reply", text: rep("r", 200) }), 1000)
        same(errs, Model.nextDeadline(r200), 10000, "long reply deadline is capped at 9000")
        same(errs, Model.expire(r200, 9999).reply.length, 200, "long reply alive before 9000")
        same(errs, Model.expire(r200, 10000).reply, "", "long reply gone at 9000")

        var mix = Model.reduce(Model.reduce(Model.initial(), ev({ type: "heard", text: "a" }), 1000), ev({ type: "step", label: "b" }), 1000)
        mix = Model.reduce(mix, ev({ type: "reply", text: rep("c", 10) }), 1000)
        same(errs, Model.nextDeadline(mix), 3950, "nextDeadline picks the smallest deadline")
      })

      suite("reuniao_e_notas_ocultam_tudo", function(errs) {
        var s = st("listening", 1000)
        s = Model.reduce(s, ev({ type: "heard", text: "oi" }), 1000)
        s = Model.reduce(s, ev({ type: "step", label: "passo", sensitive: false }), 1100)
        s = Model.reduce(s, ev({ type: "reply", text: "resposta" }), 1200)
        s = Model.reduce(s, ev({ type: "mode", mode: "meeting" }), 1300)
        var c = Model.captions(s, "pt-BR")
        same(errs, s.mode, "meeting", "mode meeting")
        same(errs, c.heard + c.step + c.reply, "", "meeting hides captions")
        same(errs, Model.shown(s, 1300), false, "meeting hides surface")
        same(errs, Model.isAnimating(s), false, "meeting stops animation")
        s = Model.reduce(s, ev({ type: "heard", text: "ignorado" }), 1400)
        s = Model.reduce(s, ev({ type: "step", label: "ignorado" }), 1400)
        s = Model.reduce(s, ev({ type: "reply", text: "ignorado" }), 1400)
        c = Model.captions(s, "pt-BR")
        same(errs, s.heard + s.step + s.reply, "", "meeting ignores heard, step and reply")
        same(errs, c.heard + c.step + c.reply, "", "meeting stays empty")
        s = Model.reduce(s, ev({ type: "mode", mode: "notes" }), 1500)
        same(errs, s.mode, "notes", "mode notes")
        same(errs, Model.shown(s, 1500), false, "notes hide surface")
        s = Model.reduce(s, ev({ type: "mode", mode: "normal" }), 1600)
        c = Model.captions(s, "pt-BR")
        same(errs, s.mode, "normal", "mode back to normal")
        same(errs, c.heard + c.step + c.reply, "", "normal comes back clean")
        same(errs, Model.shown(s, 1600), false, "normal idle stays hidden")
        var unknown = Model.reduce(Model.initial(), ev({ type: "mode", mode: "desconhecido" }), 1700)
        same(errs, unknown.mode, "normal", "unknown mode counts as normal")
      })

      suite("passo_sensivel_esconde_o_texto_da_resposta", function(errs) {
        var s = st("executing", 1000)
        s = Model.reduce(s, ev({ type: "step", label: "lendo a tela", sensitive: true }), 1000)
        s = Model.reduce(s, ev({ type: "reply", text: "segredo-da-tela" }), 1100)
        var pt = Model.captions(s, "pt-BR")
        var en = Model.captions(s, "en-US")
        same(errs, pt.reply, "Respondendo...", "sensitive reply is the fixed pt phrase")
        same(errs, en.reply, "Answering...", "sensitive reply is the fixed en phrase")
        ok(errs, JSON.stringify(s).indexOf("segredo-da-tela") < 0, "sensitive text is not kept in state")
        ok(errs, JSON.stringify(pt).indexOf("segredo-da-tela") < 0, "sensitive text is not shown")
        ok(errs, Model.expire(s, 4230).replySensitive === false, "sensitive reply expires")
        var normal = st("listening", 2000)
        normal = Model.reduce(normal, ev({ type: "step", label: "executando um comando", sensitive: false }), 2000)
        normal = Model.reduce(normal, ev({ type: "reply", text: "texto publico" }), 2100)
        same(errs, Model.captions(normal, "pt-BR").reply, "texto publico", "normal reply stays visible")
      })

      suite("passo_sensivel_e_pegajoso_no_turno", function(errs) {
        var s = st("executing", 1000)
        s = Model.reduce(s, ev({ type: "step", label: "lendo a tela", sensitive: true }), 1000)
        s = Model.reduce(s, ev({ type: "step", label: "mudando de janela", sensitive: false }), 1050)
        ok(errs, s.stepSensitive === true, "a later non sensitive step keeps the flag")
        s = Model.reduce(s, ev({ type: "reply", text: "texto-do-ocr" }), 1100)
        same(errs, Model.captions(s, "pt-BR").reply, "Respondendo...", "reply stays hidden")
        ok(errs, JSON.stringify(s).indexOf("texto-do-ocr") < 0, "ocr text is not kept")
        var listening = Model.reduce(s, ev({ type: "state", state: "listening" }), 2000)
        ok(errs, listening.stepSensitive === false, "listening starts a clean turn")
        var text = Model.reduce(Model.reduce(s, ev({ type: "state", state: "idle" }), 3000),
                                ev({ type: "state", state: "thinking" }), 3100)
        ok(errs, text.stepSensitive === false, "a text turn (thinking from idle) starts clean")
        text = Model.reduce(text, ev({ type: "step", label: "executando um comando", sensitive: false }), 3200)
        text = Model.reduce(text, ev({ type: "reply", text: "publico" }), 3300)
        same(errs, Model.captions(text, "pt-BR").reply, "publico", "new turn reply is visible")
      })

      suite("erro_continua_visivel_depois_do_idle", function(errs) {
        var s = st("executing", 5000)
        s = Model.reduce(s, ev({ type: "state", state: "error" }), 5000)
        s = Model.reduce(s, ev({ type: "error", message: "x" }), 5000)
        s = Model.reduce(s, ev({ type: "state", state: "idle" }), 5001)
        same(errs, s.orb, "error", "orb stays error after idle")
        same(errs, Model.captions(s, "pt-BR").reply, "Algo deu errado", "fixed text still shown")
        same(errs, Model.shown(s, 6000), true, "surface still shown")
        same(errs, Model.expire(s, 7399).orb, "error", "still error before 2.4 s")
        same(errs, Model.nextDeadline(s) > 0, true, "deadline is scheduled")
        var after = Model.expire(s, 7400)
        same(errs, after.orb, "idle", "back to idle at 2.4 s")
        same(errs, Model.shown(after, 7400), false, "hidden afterwards")
        var next = Model.reduce(s, ev({ type: "state", state: "listening" }), 5500)
        same(errs, next.orb, "listening", "a new turn replaces the error")
      })

      suite("erro_sacode_uma_vez_com_texto_fixo", function(errs) {
        var s = st("executing", 2000)
        s = Model.reduce(s, ev({ type: "error", message: "detalhe-secreto-xyz" }), 2000)
        same(errs, s.orb, "error", "error orb")
        ok(errs, s.shakeOnce === true, "error shakes once")
        same(errs, s.shakeUntil, 2400, "shake lasts about 400 ms")
        same(errs, Model.captions(s, "pt-BR").reply, "Algo deu errado", "fixed pt error text")
        same(errs, Model.captions(s, "en-US").reply, "Something went wrong", "fixed en error text")
        ok(errs, JSON.stringify(s).indexOf("detalhe-secreto-xyz") < 0, "error message is not stored")
        ok(errs, JSON.stringify(Model.captions(s, "pt-BR")).indexOf("detalhe-secreto-xyz") < 0, "error message is not shown")
        ok(errs, Model.expire(s, 2399).shakeOnce === true, "shake still running before 400 ms")
        var after = Model.expire(s, 2400)
        ok(errs, after.shakeOnce === false, "shake ends at 400 ms")
        ok(errs, Model.expire(after, 2500).shakeOnce === false, "shake does not restart")
        same(errs, Model.captions(after, "pt-BR").reply, "Algo deu errado", "fixed text stays with error orb")
      })

      suite("superficie_so_existe_com_atividade", function(errs) {
        var s0 = Model.initial()
        same(errs, Model.shown(s0, 0), false, "initial idle is hidden")
        var listening = st("listening", 0)
        same(errs, Model.shown(listening, 0), true, "active state is shown")
        var idle = Model.reduce(listening, ev({ type: "state", state: "idle" }), 1000)
        same(errs, Model.shown(idle, 2499), true, "idle stays for 1.5 s")
        same(errs, Model.shown(idle, 2500), false, "idle hides after 1.5 s")
        var withCaption = Model.reduce(idle, ev({ type: "heard", text: "oi" }), 1100)
        same(errs, Model.shown(withCaption, 3000), true, "caption keeps surface shown")
        var expired = Model.expire(withCaption, 5100)
        same(errs, Model.shown(expired, 5100), false, "surface hides after caption expires")
        same(errs, Model.shown(st("confirming", 0), 0), true, "paused is shown")
        same(errs, Model.shown(st("error", 0), 0), true, "error is shown")
        var done = Model.reduce(st("executing", 0), ev({ type: "state", state: "idle" }), 100)
        same(errs, Model.shown(done, 500), true, "done ring is shown")
      })

      suite("foco_de_workspace_emite_passo_antes_da_resposta", function(errs) {
        var lines = [
          ev({ type: "state", state: "executing" }),
          ev({ type: "step", label: "mudando para o workspace 2",
               target: { kind: "workspace", id: 2 }, sensitive: false }),
          ev({ type: "reply", text: "feito" })
        ]
        var s = Model.initial()
        var sawTargetBeforeReply = false
        for (var i = 0; i < lines.length; i++) {
          s = Model.reduce(s, lines[i], 1000 + i)
          if (i === 0) {
            ok(errs, s.stepTarget === null, "no step target before the step event")
          } else if (i === 1) {
            ok(errs, s.stepTarget && s.stepTarget.kind === "workspace", "workspace target kind")
            same(errs, s.stepTarget && s.stepTarget.id, 2, "workspace target id")
            same(errs, s.stepSensitive, false, "workspace step is not sensitive")
            sawTargetBeforeReply = s.stepTarget !== null && s.step === "mudando para o workspace 2"
          } else if (i === 2) {
            ok(errs, sawTargetBeforeReply, "step with target arrives before reply")
            same(errs, s.stepTarget && s.stepTarget.id, 2, "step target survives until reply")
          }
        }
        same(errs, s.step, "mudando para o workspace 2", "step label stays visible")
        same(errs, s.reply, "feito", "reply is shown")
      })

      suite("intent_do_usuario_emite_passo_generico", function(errs) {
        var phrase = "apaga tudo --argv-secreto"
        var s = Model.reduce(st("executing", 1000),
          ev({ type: "step", label: "executando um comando", sensitive: false }), 1001)
        s = Model.reduce(s, ev({ type: "reply", text: "pronto" }), 1002)
        var c = Model.captions(s, "pt-BR")
        same(errs, c.step, "executando um comando", "generic step label")
        ok(errs, c.step.indexOf("apaga") < 0 && c.step.indexOf("--argv") < 0,
          "step carries no user phrase or argv")
        same(errs, c.reply, "pronto", "reply follows the generic step")
        var fixtureSteps = []
        for (var i = 0; i < harness.feedLines.length; i++) {
          var parsed = null
          try { parsed = JSON.parse(harness.feedLines[i]) } catch (e) {}
          if (parsed && parsed.type === "step") fixtureSteps.push(parsed)
        }
        for (var j = 0; j < fixtureSteps.length; j++) {
          ok(errs, typeof fixtureSteps[j].label === "string" &&
            fixtureSteps[j].label.indexOf(phrase) < 0,
            "fixture step does not echo command text")
        }
      })

      suite("orb_e_caption_carregam_em_cada_estado_sem_erro", function(errs) {
        var states = ["idle", "listening", "thinking", "working", "paused", "error", "done"]
        for (var i = 0; i < states.length; i++) {
          orbProbe.orb = states[i]
          same(errs, orbProbe.orb, states[i], "orb set to " + states[i])
          ok(errs, typeof orbProbe.animated === "boolean", "animated flag on " + states[i])
          ok(errs, orbProbe.width > 0 && orbProbe.height > 0, "orb has size on " + states[i])
          ok(errs, String(orbProbe.tone).length > 0, "orb has a tone on " + states[i])
        }
        var longText = rep("legenda longa sem controle ", 10)
        captionProbe.text = longText
        ok(errs, captionProbe.text === longText, "caption accepts long text")
        ok(errs, captionProbe.width > 0 && captionProbe.height > 0, "caption has size")
        captionsProbe.state = {
          orb: "working", daemonState: "executing", mode: "normal",
          heard: longText, heardUntil: 0,
          step: rep("passo ", 20), stepUntil: 0, stepTarget: null, stepSensitive: false,
          reply: longText, replyUntil: 0, replySensitive: false,
          shakeOnce: false, shakeUntil: 0, doneUntil: 0, idleUntil: 0
        }
        same(errs, captionsProbe.heardText.length, 120, "Captions caps heard at 120")
        same(errs, captionsProbe.stepText.length, 60, "Captions caps step at 60")
        same(errs, captionsProbe.replyText.length, 200, "Captions caps reply at 200")
        ok(errs, captionsProbe.hasAny, "Captions has text")
        ok(errs, captionsProbe.box.width > 0 && captionsProbe.box.height > 0,
          "Captions box has a size")
      })
    }

    // (c) BarModel.js, the bar's pure logic. Interface fixed by these tests:
    //   reduce(state, line, now) -> new state from one JSON event line; state may start {}.
    //   request("confirm", id, accept) -> JSON request string with cmd "confirm".
    //   focus(state) -> true only when the daemon state is idle or interrupted.
    //   strings(lang) -> object mapping each text key to its text in pt-BR or en-US.
    //   visibleText(text) -> text with newlines as ⏎ and bidi characters as \u{XXXX}.
    function barModelChecks() {
      suite("bar_guarda_legendas_e_limpa_ao_fechar", function(errs) {
        var s = BarModel.reduce({}, ev({ type: "bar", open: true }), 1000)
        s = BarModel.reduce(s, ev({ type: "heard", text: "falei" }), 1000)
        s = BarModel.reduce(s, ev({ type: "step", label: "passo", sensitive: false }), 1001)
        s = BarModel.reduce(s, ev({ type: "reply", text: "resposta" }), 1002)
        same(errs, s.heard, "falei", "heard is kept")
        same(errs, s.step, "passo", "step is kept")
        same(errs, s.reply, "resposta", "reply is kept")
        var closed = BarModel.reduce(s, ev({ type: "bar", open: false }), 1003)
        same(errs, closed.heard, "", "heard is cleared when the bar closes")
        same(errs, closed.step, "", "step is cleared when the bar closes")
        same(errs, closed.reply, "", "reply is cleared when the bar closes")
      })

      suite("bar_confirmar_e_cancelar_usam_o_id_exibido", function(errs) {
        var s = BarModel.reduce({}, ev({ type: "bar", open: true }), 1000)
        s = BarModel.reduce(s, ev({ type: "confirm_request", id: 7, name: "close_active_window", ttl_secs: 10 }), 1000)
        ok(errs, s !== null && typeof s === "object", "confirm request reduces to a state")
        var allow = JSON.parse(BarModel.request("confirm", 7, true))
        same(errs, allow.cmd, "confirm", "allow is a confirm request")
        same(errs, allow.accept, true, "allow accepts")
        same(errs, allow.id, 7, "allow carries the displayed id")
        var cancel = JSON.parse(BarModel.request("confirm", 7, false))
        same(errs, cancel.cmd, "confirm", "cancel is a confirm request")
        same(errs, cancel.accept, false, "cancel refuses")
        same(errs, cancel.id, 7, "cancel carries the displayed id")
      })

      suite("bar_foco_so_em_idle_ou_interrupted", function(errs) {
        var states = ["idle", "listening", "transcribing", "thinking", "executing",
                      "speaking", "confirming", "interrupted", "error"]
        for (var i = 0; i < states.length; i++) {
          var open = BarModel.reduce({}, ev({ type: "bar", open: true }), 1000)
          var s = BarModel.reduce(open, ev({ type: "state", state: states[i] }), 1001)
          var want = states[i] === "idle" || states[i] === "interrupted"
          same(errs, !!BarModel.focus(s), want, "focus in " + states[i])
        }
      })

      suite("bar_quebra_linha_e_bidi_visiveis", function(errs) {
        same(errs, BarModel.visibleText("a\nb"), "a⏎b", "newline becomes the return symbol")
        same(errs, BarModel.visibleText("texto normal"), "texto normal", "plain text is unchanged")
        same(errs, BarModel.visibleText("a\u202eb"), "a\\u{202E}b", "U+202E is shown escaped")
        ok(errs, BarModel.visibleText("a\nb").indexOf("\n") < 0, "no raw newline remains")
        ok(errs, BarModel.visibleText("a\u202eb").indexOf("\u202e") < 0, "no raw bidi remains")
      })

      suite("bar_texto_invisivel_e_controle_visiveis", function(errs) {
        same(errs, BarModel.visibleText("a\tb"), "a\\u{0009}b", "tab is shown escaped")
        same(errs, BarModel.visibleText("\u0000\u0007\u001f"), "\\u{0000}\\u{0007}\\u{001F}", "C0 controls are shown escaped")
        same(errs, BarModel.visibleText("\u007f\u0080\u009f"), "\\u{007F}\\u{0080}\\u{009F}", "DEL and C1 controls are shown escaped")
        same(errs, BarModel.visibleText("\u200b\u200c\u200d\u200e\u200f"), "\\u{200B}\\u{200C}\\u{200D}\\u{200E}\\u{200F}", "invisible separators are shown escaped")
        same(errs, BarModel.visibleText("\u2060\ufeff"), "\\u{2060}\\u{FEFF}", "word joiner and BOM are shown escaped")
        same(errs, BarModel.visibleText("texto normal"), "texto normal", "plain text is unchanged")
        same(errs, BarModel.visibleText("a\nb"), "a⏎b", "newline stays the return symbol")
      })

      suite("bar_permitir_so_apos_pending_com_mesmo_id", function(errs) {
        var c = BarModel.pendingCheck(7)
        ok(errs, BarModel.pendingCanAllow(c, 7) === false, "fresh check cannot allow")
        var ask = BarModel.pendingAsk(c, 3)
        ok(errs, ask.ask === true, "first pending request is sent")
        c = ask.check
        same(errs, c.attempts, 1, "first attempt counted")
        ok(errs, BarModel.pendingCanAllow(c, 7) === false, "in flight keeps allow disabled")
        c = BarModel.pendingAnswer(c, { type: "pending", id: 8 })
        ok(errs, BarModel.pendingCanAllow(c, 7) === false, "other id keeps allow disabled")
        ask = BarModel.pendingAsk(c, 3)
        ok(errs, ask.ask === true, "asks again after a mismatched id")
        c = ask.check
        same(errs, c.attempts, 2, "second attempt counted")
        c = BarModel.pendingAnswer(c, { type: "error", message: "no" })
        ok(errs, BarModel.pendingCanAllow(c, 7) === false, "failure keeps allow disabled")
        ask = BarModel.pendingAsk(c, 3)
        ok(errs, ask.ask === true, "asks again after a failure")
        c = ask.check
        same(errs, c.attempts, 3, "third attempt counted")
        c = BarModel.pendingAnswer(c, { type: "pending", id: 7 })
        ok(errs, BarModel.pendingCanAllow(c, 7) === true, "same id enables allow")
        ok(errs, BarModel.pendingCanAllow(c, 8) === false, "allow stays bound to the displayed id")
        ok(errs, BarModel.pendingAsk(c, 3).ask === false, "no more asks once confirmed")
        var limited = BarModel.pendingCheck(9)
        for (var i = 0; i < 3; i++) {
          var next = BarModel.pendingAsk(limited, 3)
          ok(errs, next.ask === true, "retry " + i + " stays within the limit")
          limited = BarModel.pendingAnswer(next.check, { type: "error" })
        }
        ok(errs, BarModel.pendingAsk(limited, 3).ask === false, "retries stop at the limit")
        ok(errs, BarModel.pendingCanAllow(limited, 9) === false, "allow stays disabled at the limit")
      })

      suite("bar_textos_pt_e_en_tem_as_mesmas_chaves", function(errs) {
        var pt = BarModel.strings("pt-BR")
        var en = BarModel.strings("en-US")
        ok(errs, pt !== null && typeof pt === "object" && !Array.isArray(pt), "pt-BR strings is an object")
        ok(errs, en !== null && typeof en === "object" && !Array.isArray(en), "en-US strings is an object")
        var ptKeys = Object.keys(pt || {}).sort()
        var enKeys = Object.keys(en || {}).sort()
        ok(errs, ptKeys.length > 0, "strings are not empty")
        same(errs, ptKeys.join(","), enKeys.join(","), "pt-BR and en-US have the same keys")
        for (var i = 0; i < ptKeys.length; i++) {
          var key = ptKeys[i]
          ok(errs, typeof pt[key] === "string" && pt[key].length > 0, "pt-BR " + key + " is non-empty")
          ok(errs, typeof en[key] === "string" && en[key].length > 0, "en-US " + key + " is non-empty")
        }
      })

      suite("bar_ocultacao_temporaria_preserva_conteudo", function(errs) {
        var s = BarModel.reduce({}, ev({ type: "bar", open: true }), 1000)
        s = BarModel.reduce(s, ev({ type: "confirm_request", id: 7, name: "type_text", ttl_secs: 10 }), 1000)
        s = BarModel.reduce(s, ev({ type: "state", state: "confirming" }), 1001)
        s = BarModel.reduce(s, ev({ type: "heard", text: "falei" }), 1001)
        s = BarModel.reduce(s, ev({ type: "step", label: "passo", sensitive: false }), 1002)
        s = BarModel.reduce(s, ev({ type: "reply", text: "resposta" }), 1003)
        var hidden = BarModel.reduce(s, ev({ type: "bar", open: false, hidden: true }), 1004)
        same(errs, hidden.open, false, "hidden event keeps window invisible")
        same(errs, hidden.hidden, true, "temporary hide is marked hidden")
        same(errs, hidden.heard, "falei", "hidden keeps heard")
        same(errs, hidden.step, "passo", "hidden keeps step")
        same(errs, hidden.reply, "resposta", "hidden keeps reply")
        ok(errs, hidden.pending && hidden.pending.id === 7, "hidden keeps pending")
        var durante = BarModel.reduce(hidden, ev({ type: "heard", text: "durante" }), 1005)
        same(errs, durante.heard, "durante", "temporary hiding still accepts heard")
        var shown = BarModel.reduce(durante, ev({ type: "bar", open: true }), 1006)
        same(errs, shown.open, true, "restore opens the bar")
        same(errs, shown.hidden, false, "restore clears hidden")
        same(errs, shown.heard, "durante", "restore keeps captions")
        same(errs, shown.step, "passo", "restore keeps step")
        same(errs, shown.reply, "resposta", "restore keeps reply")
        ok(errs, shown.pending && shown.pending.id === 7, "restore keeps pending")
        var closed = BarModel.reduce(shown, ev({ type: "bar", open: false }), 1007)
        same(errs, closed.open, false, "close closes the bar")
        same(errs, closed.hidden, false, "close is not hidden")
        same(errs, closed.heard, "", "close clears heard")
        same(errs, closed.step, "", "close clears step")
        same(errs, closed.reply, "", "close clears reply")
        same(errs, closed.pending, null, "close clears pending")
      })

      suite("bar_fechada_ignora_legendas", function(errs) {
        var s = BarModel.reduce({}, ev({ type: "heard", text: "fechada" }), 1000)
        same(errs, s.heard, "", "closed initial ignores heard")
        s = BarModel.reduce(s, ev({ type: "step", label: "passo" }), 1000)
        same(errs, s.step, "", "closed initial ignores step")
        s = BarModel.reduce(s, ev({ type: "reply", text: "resposta" }), 1000)
        same(errs, s.reply, "", "closed initial ignores reply")
        s = BarModel.reduce(s, ev({ type: "bar", open: true }), 1000)
        s = BarModel.reduce(s, ev({ type: "bar", open: false }), 1001)
        s = BarModel.reduce(s, ev({ type: "heard", text: "fechada" }), 1002)
        s = BarModel.reduce(s, ev({ type: "step", label: "passo" }), 1002)
        s = BarModel.reduce(s, ev({ type: "reply", text: "resposta" }), 1002)
        same(errs, s.heard + s.step + s.reply, "", "closed bar ignores captions")
      })

      suite("bar_traduz_pedido_e_mantem_conteudo_cru", function(errs) {
        var pt = BarModel.strings("pt-BR")
        var en = BarModel.strings("en-US")
        for (var i = 0; i < ["type_text", "text", "alias", "value", "active_window"].length; i++) {
          var key = ["type_text", "text", "alias", "value", "active_window"][i]
          ok(errs, typeof pt[key] === "string" && pt[key] !== key, "pt-BR translates " + key)
          ok(errs, typeof en[key] === "string" && en[key] !== key, "en-US translates " + key)
        }
        same(errs, BarModel.label("type_text", "pt-BR"), pt.type_text, "action label pt")
        same(errs, BarModel.label("type_text", "en-US"), en.type_text, "action label en")
        same(errs, BarModel.label("text", "pt-BR"), pt.text, "field key label pt")
        same(errs, BarModel.label("active_window", "pt-BR"), pt.active_window, "active_window label pt")
        ok(errs, BarModel.label("type_text:browser", "pt-BR").indexOf("type_text") < 0,
          "action with alias is translated")
        same(errs, BarModel.fieldValue("text", "type_text", "pt-BR"), "type_text", "text content is not translated")
        same(errs, BarModel.fieldValue("text", "active_window", "en-US"), "active_window", "content active_window literal is not translated")
        same(errs, BarModel.fieldValue("alias", "active_window", "pt-BR"), pt.active_window, "alias active_window is translated")
        same(errs, BarModel.fieldValue("alias", "active_window", "en-US"), en.active_window, "alias active_window en is translated")
        same(errs, BarModel.fieldValue("alias", "browser", "pt-BR"), "browser", "unknown alias falls back raw")
        var ctrl = "a\u202eb"
        same(errs, BarModel.label(ctrl, "pt-BR"), BarModel.visibleText(ctrl), "unknown action falls back escaped")
        same(errs, BarModel.fieldValue("text", ctrl, "pt-BR"), BarModel.visibleText(ctrl), "field content falls back escaped")
      })
    }

    // (b) Theme and geometry checks, CA17 to CA20.
    function geometryChecks() {
      suite("tema_le_colors_toml_e_cai_no_padrao", function(errs) {
        var text = "# comentario\naccent = \"#112233\"\nbackground = \"#010203\"\nforeground = \"#aabbcc\"\nyellow = \"#ddeeff\"\nred = \"#ff0000\"\nmuted = \"#445566\"\n"
        var t = Theme.parse(text)
        same(errs, t.accent, "#112233", "accent role")
        same(errs, t.background, "#010203", "background role")
        same(errs, t.foreground, "#aabbcc", "foreground role")
        same(errs, t.warning, "#ddeeff", "warning comes from yellow")
        same(errs, t.urgent, "#ff0000", "urgent comes from red")
        same(errs, t.muted, "#445566", "muted role")
        same(errs, Object.keys(t).length, 6, "exactly six roles")
        var bad = Theme.parse("accent = \"#zzzzzz\"\nbackground = \"nope\"\nyellow = \"#12345\"\n")
        same(errs, bad.accent, "#cacccc", "invalid accent falls back")
        same(errs, bad.background, "#101315", "invalid background falls back")
        same(errs, bad.warning, "#c4a35a", "invalid yellow falls back")
        same(errs, bad.urgent, "#a55555", "missing red falls back")
        same(errs, bad.muted, "#707880", "missing muted falls back")
        same(errs, bad.foreground, "#cacccc", "missing foreground falls back")
        var empty = Theme.parse("")
        same(errs, JSON.stringify(empty), JSON.stringify({ foreground: "#cacccc", background: "#101315", accent: "#cacccc", warning: "#c4a35a", urgent: "#a55555", muted: "#707880" }), "empty theme uses shell defaults")
      })

      var screens = [
        { x: 0, y: 0, width: 1920, height: 1080 },
        { x: 1920, y: 0, width: 1920, height: 1080 },
        { x: 3840, y: 0, width: 1920, height: 1080 }
      ]
      var monitorsJson = JSON.stringify([
        { id: 0, x: 0, y: 0, width: 1920, height: 1080, scale: 1, transform: 0, focused: true, activeWorkspace: { id: 2, name: "dois" }, name: "HDMI-A-1" },
        { id: 1, x: 1920, y: 0, width: 1920, height: 1080, scale: 1, transform: 0, focused: false, activeWorkspace: { id: 3, name: "tres" }, name: "DP-1" },
        { id: 2, x: 3840, y: 0, width: 1920, height: 1080, scale: 1, transform: 0, focused: false, activeWorkspace: { id: 4, name: "quatro" }, name: "DP-2" }
      ])
      var clientsJson = JSON.stringify([
        { at: [100, 100], size: [800, 600], monitor: 0, workspace: { id: 2, name: "dois" }, focusHistoryID: 5, mapped: true, hidden: false, class: "app-ficticio", title: "titulo-ficticio", pid: 4242, address: "0xdeadbeef" },
        { at: [400, 200], size: [600, 400], monitor: 0, workspace: { id: 2, name: "dois" }, focusHistoryID: 2, mapped: true, hidden: false, class: "app-ficticio", title: "outro-ficticio", pid: 4243, address: "0xfeedface" },
        { at: [0, 0], size: [100, 100], monitor: 0, workspace: { id: 2 }, focusHistoryID: 0, mapped: false, hidden: false, class: "app-ficticio", title: "titulo-ficticio", pid: 4244, address: "0x1" },
        { at: [0, 0], size: [100, 100], monitor: 0, workspace: { id: 2 }, focusHistoryID: 0, mapped: true, hidden: true, class: "app-ficticio", title: "titulo-ficticio", pid: 4245, address: "0x2" },
        { at: [2000, 100], size: [800, 600], monitor: 1, workspace: { id: 3, name: "tres" }, focusHistoryID: 1, mapped: true, hidden: false, class: "app-ficticio", title: "titulo-ficticio", pid: 4246, address: "0x3" },
        { at: [10, 10], size: [200, 200], monitor: 2, workspace: { id: 9 }, focusHistoryID: 0, mapped: true, hidden: false, class: "app-ficticio", title: "titulo-ficticio", pid: 4247, address: "0x4" }
      ])
      var activeJson = JSON.stringify({
        at: [300, 200], size: [400, 300], monitor: 0, workspace: { id: 2, name: "dois" },
        focusHistoryID: 1, mapped: true, hidden: false,
        class: "app-ficticio", title: "titulo-ficticio", pid: 4242, address: "0xdeadbeef"
      })

      suite("geometria_da_janela_ativa_e_do_workspace", function(errs) {
        var data = {
          monitors: Geometry.parseMonitors(monitorsJson),
          clients: Geometry.parseClients(clientsJson),
          active: Geometry.parseActive(activeJson)
        }
        same(errs, data.monitors.length, 3, "three monitors parsed")
        same(errs, data.clients.length, 6, "six clients parsed")
        var active = Geometry.resolve({ kind: "active_window" }, data, screens)
        same(errs, JSON.stringify(active), JSON.stringify({ x: 500, y: 350, screen: 0 }), "active window center is local to its screen")
        var ws2 = Geometry.resolve({ kind: "workspace", id: 2 }, data, screens)
        same(errs, JSON.stringify(ws2), JSON.stringify({ x: 700, y: 400, screen: 0 }), "visible workspace uses most focused mapped window")
        var ws3 = Geometry.resolve({ kind: "workspace", id: 3 }, data, screens)
        same(errs, JSON.stringify(ws3), JSON.stringify({ x: 480, y: 400, screen: 1 }), "workspace center converts to second screen")
        var ws4 = Geometry.resolve({ kind: "workspace", id: 4 }, data, screens)
        same(errs, JSON.stringify(ws4), JSON.stringify({ x: 960, y: 540, screen: 2 }), "workspace with no window uses monitor center")
        same(errs, Geometry.resolve({ kind: "workspace", id: 9 }, data, screens), null, "hidden workspace does not fly")
        same(errs, Geometry.resolve({ kind: "workspace", id: 10 }, data, screens), null, "unknown workspace does not fly")
        same(errs, JSON.stringify(Geometry.home(screens[0])), JSON.stringify({ x: 960, y: 960 }), "home is centered 120 px above the bottom")
      })

      suite("geometria_guarda_so_numeros", function(errs) {
        function inspect(value, where) {
          if (value === null) return
          if (Array.isArray(value)) {
            for (var i = 0; i < value.length; i++) inspect(value[i], where + "[" + i + "]")
            return
          }
          if (typeof value === "object") {
            for (var key in value) {
              if (key === "class" || key === "title" || key === "pid" || key === "address")
                errs.push(where + " leaked " + key)
              inspect(value[key], where + "." + key)
            }
            return
          }
          if (typeof value !== "number" && typeof value !== "boolean")
            errs.push(where + " is not a number or boolean")
        }
        var m = Geometry.parseMonitors(monitorsJson)
        var c = Geometry.parseClients(clientsJson)
        var a = Geometry.parseActive(activeJson)
        inspect(m, "monitors")
        inspect(c, "clients")
        inspect(a, "active")
        ok(errs, JSON.stringify(m).indexOf("app-ficticio") < 0 && JSON.stringify(c).indexOf("titulo-ficticio") < 0, "strings from hyprctl are dropped")
        same(errs, Geometry.parseClients("not json").length, 0, "invalid clients json is empty")
        same(errs, Geometry.parseActive("[]"), null, "invalid active json is null")
      })

      suite("caixa_da_legenda_cabe_na_tela", function(errs) {
        var screen = { x: 50, y: 20, width: 1000, height: 700 }
        var size = { width: 300, height: 80 }
        var corners = [{ x: 0, y: 0 }, { x: 1000, y: 0 }, { x: 0, y: 700 }, { x: 1000, y: 700 }]
        for (var i = 0; i < corners.length; i++) {
          var orb = { x: corners[i].x, y: corners[i].y, width: 48, height: 48 }
          var box = Geometry.captionBox(orb, size, screen, 32)
          ok(errs, box.x >= 32 && box.y >= 32, "corner " + i + " top/left clamp")
          ok(errs, box.x + box.width <= screen.width - 32 + 0.001, "corner " + i + " right clamp")
          ok(errs, box.y + box.height <= screen.height - 32 + 0.001, "corner " + i + " bottom clamp")
          ok(errs, box.width <= size.width && box.height <= size.height, "corner " + i + " keeps caption size")
        }
      })
    }

    function run(name, fn) { steps.push({ name: name, fn: fn }) }
    function waitFor(name, cond, then) { steps.push({ name: name, cond: cond, fn: then }) }

    Component.onCompleted: {
      console.log("model")
      modelChecks()
      console.log("geometry")
      geometryChecks()
      console.log("bar")
      barModelChecks()

      waitFor("fixture played", function() {
        return harness.expectedEvents > 0 && harness.feedLines.length >= harness.expectedEvents
      }, function() {
        var errs = []
        same(errs, harness.feedLines.length, harness.expectedEvents, "all fixture lines reach the Feed")
        same(errs, feed.state.orb, "error", "fixture ends in the error state")
        same(errs, Model.captions(feed.state, "pt-BR").reply, "Algo deu errado", "error caption is fixed")
        ok(errs, JSON.stringify(feed.state).indexOf("texto sensivel") < 0, "sensitive fixture reply never appears")
        ok(errs, harness.geometries.length > 0, "Feed emits geometry")
        var sawWorkspaceTarget = false
        var sawActiveTarget = false
        for (var gi = 0; gi < harness.geometries.length; gi++) {
          var g = harness.geometries[gi]
          if (g.reason === "target" && g.target.kind === "workspace") sawWorkspaceTarget = true
          if (g.reason === "target" && g.target.kind === "active_window") sawActiveTarget = true
        }
        ok(errs, sawWorkspaceTarget && sawActiveTarget, "target steps emit geometry")
        harness.feedErrors = errs
        harness.attemptsBefore = feed.attempts
        harness.makeDown.running = true
      })
      waitFor("gave up after retries", function() { return harness.gaveUpCount > 0 }, function() {
        var errs = harness.feedErrors
        same(errs, harness.gaveUpCount, 1, "gaveUp fires once")
        same(errs, feed.attempts - harness.attemptsBefore, 3, "three reconnection attempts")
        same(errs, feed.gaveUpEmitted, true, "Feed stops retrying")
        same(errs, feed.state.mode, "normal", "state survives the outage")
        report("feed_le_o_fixture_e_desiste_com_daemon_parado", errs)
        harness.finish()
      })
      pump.restart()
    }

    function tick() {
      if (finished) return
      pump.ticks++
      if (step >= steps.length) {
        failures++
        console.log("  FAIL unexpected end of steps")
        finish()
        return
      }
      var s = steps[step]
      if (s.cond && !s.cond()) {
        waited++
        if (waited > 250) {
          failures++
          console.log("  FAIL timeout waiting: " + s.name)
          finish()
          return
        }
        pump.restart()
        return
      }
      waited = 0
      step++
      s.fn()
      if (!finished && step < steps.length) pump.restart()
    }

    property Timer pump: Timer {
      interval: 100
      repeat: false
      property int ticks: 0
      onTriggered: harness.tick()
    }

    property Process makeDown: Process { command: ["touch", harness.dir + "/down"] }
  }

  Feed {
    id: feed
    omaskyBin: Quickshell.env("FAKE_OMASKY")
    hyprctlBin: Quickshell.env("FAKE_HYPRCTL")
    onLine: function(raw) { harness.feedLines.push(raw) }
    onGeometry: function(data) { harness.geometries.push(data) }
    onGaveUp: harness.gaveUpCount++
  }

  Orb {
    id: orbProbe
    width: 48
    height: 48
    orb: "idle"
    theme: Theme.parse("")
  }

  Caption {
    id: captionProbe
    width: 420
    height: 40
    text: ""
    theme: Theme.parse("")
  }

  Captions {
    id: captionsProbe
    lang: "pt-BR"
    theme: Theme.parse("")
    orb: ({ x: 0, y: 0, width: 48, height: 48 })
    screen: ({ width: 1280, height: 720 })
  }
}
