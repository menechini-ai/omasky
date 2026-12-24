.pragma library
// Pure logic of the Omasky on-screen companion: no QML, so the harness can
// drive it with an injected `now`. Captions live only in memory.

var MAX_HEARD = 120
var MAX_STEP = 60
var MAX_REPLY = 200
var HEARD_MS = 4000
var STEP_IDLE_MS = 3000
var REPLY_BASE_MS = 2500
var REPLY_PER_CHAR_MS = 45
var REPLY_MAX_MS = 9000
var ERROR_SHAKE_MS = 400
var ERROR_HOLD_MS = 2000
var DONE_MS = 900
var IDLE_MS = 1500

var VIEWS = {
  idle: { name: "idle", animated: false, colorRole: "muted" },
  listening: { name: "listening", animated: true, colorRole: "accent" },
  thinking: { name: "thinking", animated: true, colorRole: "accent" },
  working: { name: "working", animated: true, colorRole: "accent" },
  paused: { name: "paused", animated: false, colorRole: "warning" },
  error: { name: "error", animated: false, colorRole: "urgent" },
  done: { name: "done", animated: false, colorRole: "accent" }
}

var DAEMON_MAP = {
  idle: "idle", listening: "listening", transcribing: "thinking",
  thinking: "thinking", executing: "working", speaking: "working",
  confirming: "paused", interrupted: "idle", error: "error"
}

var STRINGS = {
  "pt-BR": { waiting: "Esperando seu sim", error: "Algo deu errado", answering: "Respondendo..." },
  "en-US": { waiting: "Waiting for your yes", error: "Something went wrong", answering: "Answering..." }
}

function langKey(lang) {
  var s = String(lang === undefined || lang === null ? "" : lang).toLowerCase()
  return s.indexOf("en") === 0 ? "en-US" : "pt-BR"
}

function textFor(lang) { return STRINGS[langKey(lang)] }

function clean(value, max) {
  var s = String(value === undefined || value === null ? "" : value)
  s = s.replace(/[\u0000-\u001f\u007f\u061c\u200e\u200f\u2028\u2029\u202a-\u202e\u2066-\u2069]/g, "")
  return s.slice(0, max)
}

function cloneTarget(target) {
  if (!target || typeof target !== "object") return null
  if (target.kind === "active_window") return { kind: "active_window" }
  if (target.kind === "workspace") return { kind: "workspace", id: target.id }
  return null
}

function cleanTarget(target) {
  if (!target || typeof target !== "object" || Array.isArray(target)) return null
  if (target.kind === "active_window") return { kind: "active_window" }
  if (target.kind === "workspace") {
    var id = Number(target.id)
    if (isFinite(id) && Math.floor(id) === id && id >= 1 && id <= 10)
      return { kind: "workspace", id: id }
  }
  return null
}

function initial() {
  return {
    orb: "idle",
    daemonState: "idle",
    mode: "normal",
    heard: "", heardUntil: 0,
    step: "", stepUntil: 0, stepTarget: null, stepSensitive: false,
    reply: "", replyUntil: 0, replySensitive: false,
    shakeOnce: false, shakeUntil: 0, errorUntil: 0,
    doneUntil: 0, idleUntil: 0
  }
}

function copyState(current) {
  var base = initial()
  if (current && typeof current === "object") {
    if (typeof current.orb === "string") base.orb = current.orb
    if (typeof current.daemonState === "string") base.daemonState = current.daemonState
    if (typeof current.mode === "string") base.mode = current.mode
    if (typeof current.heard === "string") base.heard = current.heard
    if (isFinite(current.heardUntil)) base.heardUntil = Number(current.heardUntil)
    if (typeof current.step === "string") base.step = current.step
    if (isFinite(current.stepUntil)) base.stepUntil = Number(current.stepUntil)
    base.stepTarget = cloneTarget(current.stepTarget)
    base.stepSensitive = current.stepSensitive === true
    if (typeof current.reply === "string") base.reply = current.reply
    if (isFinite(current.replyUntil)) base.replyUntil = Number(current.replyUntil)
    base.replySensitive = current.replySensitive === true
    base.shakeOnce = current.shakeOnce === true
    if (isFinite(current.shakeUntil)) base.shakeUntil = Number(current.shakeUntil)
    if (isFinite(current.errorUntil)) base.errorUntil = Number(current.errorUntil)
    if (isFinite(current.doneUntil)) base.doneUntil = Number(current.doneUntil)
    if (isFinite(current.idleUntil)) base.idleUntil = Number(current.idleUntil)
  }
  return base
}

function clearCaptions(next) {
  next.heard = ""; next.heardUntil = 0
  next.step = ""; next.stepUntil = 0; next.stepTarget = null; next.stepSensitive = false
  next.reply = ""; next.replyUntil = 0; next.replySensitive = false
}

function idleLike(s) {
  return s.orb === "idle" || s.daemonState === "idle" || s.daemonState === "interrupted"
}

function expire(current, now) {
  var next = copyState(current)
  now = Number(now)
  if (!isFinite(now)) now = 0
  if (next.heard !== "" && next.heardUntil > 0 && now >= next.heardUntil) {
    next.heard = ""; next.heardUntil = 0
  }
  if (next.step !== "" && next.stepUntil > 0 && now >= next.stepUntil) {
    next.step = ""; next.stepUntil = 0; next.stepTarget = null
  }
  if ((next.reply !== "" || next.replySensitive) && next.replyUntil > 0 && now >= next.replyUntil) {
    next.reply = ""; next.replyUntil = 0; next.replySensitive = false
  }
  if (next.orb === "done" && next.doneUntil > 0 && now >= next.doneUntil) {
    next.orb = "idle"; next.doneUntil = 0
  }
  if (next.orb === "error" && next.daemonState === "idle" && now >= next.errorUntil) {
    next.orb = "idle"; next.errorUntil = 0
  }
  if (next.shakeOnce && next.shakeUntil > 0 && now >= next.shakeUntil) {
    next.shakeOnce = false; next.shakeUntil = 0
  }
  if (next.idleUntil > 0 && now >= next.idleUntil) next.idleUntil = 0
  return next
}

function reduce(current, line, now) {
  now = Number(now)
  if (!isFinite(now)) now = 0
  var next = expire(current, now)
  var ev
  try { ev = JSON.parse(String(line)) } catch (e) { return next }
  if (!ev || typeof ev !== "object" || Array.isArray(ev)) return next
  var type = ev.type

  if (type === "mode") {
    var mode = typeof ev.mode === "string" ? ev.mode : "normal"
    if (mode !== "meeting" && mode !== "notes") mode = "normal"
    if (mode !== "normal") {
      next.mode = mode
      next.orb = "idle"; next.daemonState = "idle"
      next.doneUntil = 0; next.idleUntil = 0
      next.shakeOnce = false; next.shakeUntil = 0; next.errorUntil = 0
      clearCaptions(next)
    } else if (next.mode !== "normal") {
      next.mode = "normal"
      next.orb = "idle"; next.daemonState = "idle"
      next.doneUntil = 0; next.idleUntil = 0
      next.shakeOnce = false; next.shakeUntil = 0; next.errorUntil = 0
      clearCaptions(next)
    }
    return next
  }

  if (next.mode !== "normal") {
    // Meeting and notes hide everything and ignore heard, reply and step.
    if (type === "state" && typeof ev.state === "string" && DAEMON_MAP.hasOwnProperty(ev.state)) {
      next.daemonState = ev.state
      next.orb = DAEMON_MAP[ev.state]
      if (ev.state === "listening") next.stepSensitive = false
    }
    return next
  }

  if (type === "state" && typeof ev.state === "string") {
    var raw = ev.state
    var prevRaw = next.daemonState
    var prevOrb = next.orb
    var orb = DAEMON_MAP.hasOwnProperty(raw) ? DAEMON_MAP[raw] : "idle"
    next.doneUntil = 0
    var holdError = raw === "idle" && prevOrb === "error" && now < next.errorUntil
    if (orb !== "error" && !holdError) next.errorUntil = 0
    if (holdError) {
      // The daemon goes error -> idle at once: keep the error visible for a while.
      next.orb = "error"
      next.idleUntil = 0
    } else if (raw === "idle" && (prevRaw === "executing" || prevRaw === "speaking")) {
      next.orb = "done"
      next.doneUntil = now + DONE_MS
      next.idleUntil = now + IDLE_MS
      if (next.step !== "" && next.stepUntil === 0) next.stepUntil = now + STEP_IDLE_MS
    } else {
      next.orb = orb
      if (raw === "idle" || raw === "interrupted") {
        next.idleUntil = now + IDLE_MS
        if (next.step !== "" && next.stepUntil === 0) next.stepUntil = now + STEP_IDLE_MS
      } else {
        next.idleUntil = 0
      }
    }
    if (raw === "listening" || (orb === "thinking" && (prevRaw === "idle" || prevRaw === "interrupted")))
      next.stepSensitive = false
    if (raw === "error") {
      clearCaptions(next)
      next.idleUntil = 0
      if (prevOrb !== "error" || !next.shakeOnce) {
        next.shakeOnce = true
        next.shakeUntil = now + ERROR_SHAKE_MS
        next.errorUntil = next.shakeUntil + ERROR_HOLD_MS
      }
    }
    next.daemonState = raw
    return next
  }

  if (type === "heard") {
    if (typeof ev.text !== "string") return next
    var heard = clean(ev.text, MAX_HEARD)
    next.heard = heard
    next.heardUntil = heard === "" ? 0 : now + HEARD_MS
    return next
  }

  if (type === "step") {
    if (typeof ev.label !== "string") return next
    var label = clean(ev.label, MAX_STEP)
    if (label === "") return next
    next.step = label
    next.stepTarget = cleanTarget(ev.target)
    next.stepSensitive = next.stepSensitive || ev.sensitive === true
    next.stepUntil = idleLike(next) ? now + STEP_IDLE_MS : 0
    return next
  }

  if (type === "reply") {
    if (typeof ev.text !== "string") return next
    if (next.stepSensitive) {
      next.reply = ""
      next.replySensitive = true
      next.replyUntil = now + Math.min(REPLY_MAX_MS, REPLY_BASE_MS + REPLY_PER_CHAR_MS * 14)
    } else {
      var reply = clean(ev.text, MAX_REPLY)
      next.reply = reply
      next.replySensitive = false
      next.replyUntil = reply === "" ? 0
        : now + Math.min(REPLY_MAX_MS, REPLY_BASE_MS + REPLY_PER_CHAR_MS * reply.length)
    }
    return next
  }

  if (type === "confirm_request") {
    next.orb = "paused"
    next.daemonState = "confirming"
    next.doneUntil = 0
    next.idleUntil = 0
    return next
  }

  if (type === "error") {
    next.orb = "error"
    next.daemonState = "error"
    next.doneUntil = 0
    next.idleUntil = 0
    clearCaptions(next)
    if (!next.shakeOnce || now >= next.shakeUntil) {
      next.shakeOnce = true
      next.shakeUntil = now + ERROR_SHAKE_MS
      next.errorUntil = next.shakeUntil + ERROR_HOLD_MS
    }
    return next
  }

  return next
}

function orbView(orb) {
  var key = typeof orb === "string" ? orb : (orb && typeof orb === "object" ? orb.orb : "idle")
  var v = VIEWS.hasOwnProperty(key) ? VIEWS[key] : VIEWS.idle
  return { name: v.name, orb: v.name, animated: v.animated, colorRole: v.colorRole }
}

function isAnimating(state) {
  if (state && typeof state === "object") {
    if (state.mode !== undefined && state.mode !== "normal") return false
    return orbView(state.orb).animated
  }
  return orbView(state).animated
}

function captions(state, lang) {
  var s = state || initial()
  var tx = textFor(lang)
  if (s.mode !== "normal") return { heard: "", step: "", reply: "" }
  if (s.orb === "paused") return { heard: "", step: "", reply: tx.waiting }
  if (s.orb === "error") return { heard: "", step: "", reply: tx.error }
  return {
    heard: s.heard || "",
    step: s.step || "",
    reply: s.replySensitive ? tx.answering : (s.reply || "")
  }
}

function shown(state, now) {
  if (!state || typeof state !== "object" || state.mode !== "normal") return false
  now = Number(now)
  if (!isFinite(now)) now = 0
  var orb = state.orb
  if (orb === "done" && state.doneUntil > 0 && now >= state.doneUntil) orb = "idle"
  if (orb !== "idle") return true
  var liveHeard = state.heard !== "" && (state.heardUntil <= 0 || now < state.heardUntil)
  var liveStep = state.step !== "" && (state.stepUntil <= 0 || now < state.stepUntil)
  var liveReply = (state.reply !== "" || state.replySensitive) &&
    (state.replyUntil <= 0 || now < state.replyUntil)
  if (liveHeard || liveStep || liveReply) return true
  return state.idleUntil > now
}

function nextDeadline(state) {
  if (!state || typeof state !== "object" || state.mode !== "normal") return 0
  var best = 0
  function add(t) {
    if (typeof t === "number" && isFinite(t) && t > 0 && (best === 0 || t < best)) best = t
  }
  if (state.heard !== "" && state.heardUntil > 0) add(state.heardUntil)
  if (state.step !== "" && state.stepUntil > 0) add(state.stepUntil)
  if ((state.reply !== "" || state.replySensitive) && state.replyUntil > 0) add(state.replyUntil)
  if (state.orb === "done" && state.doneUntil > 0) add(state.doneUntil)
  if (state.shakeOnce && state.shakeUntil > 0) add(state.shakeUntil)
  if (state.orb === "error" && state.daemonState === "idle" && state.errorUntil > 0) add(state.errorUntil)
  if (state.orb === "idle" && state.idleUntil > 0) add(state.idleUntil)
  return best
}

if (typeof module !== "undefined") {
  module.exports = {
    initial: initial, reduce: reduce, expire: expire, nextDeadline: nextDeadline,
    orbView: orbView, isAnimating: isAnimating, shown: shown, captions: captions,
    clean: clean
  }
}
