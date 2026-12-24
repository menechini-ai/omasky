// Pure logic of the Omasky plugin: no QML, so the harness can test it.
var MAX_TEXT = 600

// Nerd Font md- glyphs, beyond U+FFFF: built with String.fromCodePoint.
var MIC = String.fromCodePoint(0xF036C)
var MIC_OFF = String.fromCodePoint(0xF036D)
var MIC_OUTLINE = String.fromCodePoint(0xF036E)

var VIEWS = {
  off: { label: "off", glyph: MIC_OFF, colorKey: "dim" },
  idle: { label: "idle", glyph: MIC_OUTLINE, colorKey: "muted" },
  listening: { label: "listening", glyph: MIC, colorKey: "accent" },
  transcribing: { label: "transcribing", glyph: MIC, colorKey: "accentSoft" },
  thinking: { label: "thinking", glyph: MIC, colorKey: "accentSlow" },
  executing: { label: "executing", glyph: MIC, colorKey: "accentWork" },
  speaking: { label: "speaking", glyph: MIC, colorKey: "accentFull" },
  confirming: { label: "confirming", glyph: MIC, colorKey: "warning" },
  interrupted: { label: "interrupted", glyph: MIC_OUTLINE, colorKey: "muted2" },
  error: { label: "error", glyph: MIC_OFF, colorKey: "urgent" }
}

function stateView(state) {
  var v = Object.prototype.hasOwnProperty.call(VIEWS, String(state)) ? VIEWS[String(state)] : VIEWS.off
  return { label: v.label, glyph: v.glyph, colorKey: v.colorKey }
}

function clip(text) {
  return String(text === undefined || text === null ? "" : text).slice(0, MAX_TEXT)
}

function initialState() {
  return {
    uiState: "off", heard: "", reply: "", pendingId: -1,
    overlayAvailable: false, overlayOn: false
  }
}

// New state from one JSON line of `omasky events`. Never throws.
function reduce(current, line) {
  var next = {
    uiState: current.uiState, heard: current.heard,
    reply: current.reply, pendingId: current.pendingId,
    overlayAvailable: current.overlayAvailable === true,
    overlayOn: current.overlayOn === true
  }
  var ev
  try { ev = JSON.parse(String(line)) } catch (e) { return next }
  if (!ev || typeof ev !== "object") return next
  if (ev.type === "state" && typeof ev.state === "string") {
    next.uiState = Object.prototype.hasOwnProperty.call(VIEWS, ev.state) ? ev.state : "idle"
    if (next.uiState !== "confirming") next.pendingId = -1
  } else if (ev.type === "heard") {
    next.heard = clip(ev.text)
  } else if (ev.type === "reply") {
    next.reply = clip(ev.text)
  } else if (ev.type === "confirm_request") {
    var id = Number(ev.id)
    if (isFinite(id)) next.pendingId = id
  } else if (ev.type === "overlay" && typeof ev.on === "boolean") {
    next.overlayAvailable = true
    next.overlayOn = ev.on
  }
  return next
}

// "SUPER SHIFT + V" from `omasky discover shortcuts Omasky --json`.
function shortcutKeys(raw) {
  try {
    var list = JSON.parse(String(raw))
    return list && list.length > 0 ? clip(list[0].keys) : ""
  } catch (e) {
    return ""
  }
}

if (typeof module !== "undefined") {
  module.exports = {
    stateView: stateView, reduce: reduce, initialState: initialState,
    shortcutKeys: shortcutKeys, clip: clip
  }
}
