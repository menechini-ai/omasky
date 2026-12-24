.pragma library
// Reads the Omarchy theme colors.toml (key = "#hex") and maps its keys to the
// six overlay roles. Invalid or missing values fall back to the shell defaults.

var DEFAULTS = {
  foreground: "#cacccc",
  background: "#101315",
  accent: "#cacccc",
  warning: "#c4a35a",
  urgent: "#a55555",
  muted: "#707880"
}

var ROLES = {
  accent: "accent",
  background: "background",
  foreground: "foreground",
  yellow: "warning",
  red: "urgent",
  muted: "muted"
}

function isHex(value) {
  return typeof value === "string" && /^#[0-9a-fA-F]{6}$/.test(value)
}

function defaults() {
  return {
    foreground: DEFAULTS.foreground,
    background: DEFAULTS.background,
    accent: DEFAULTS.accent,
    warning: DEFAULTS.warning,
    urgent: DEFAULTS.urgent,
    muted: DEFAULTS.muted
  }
}

function parse(text) {
  var out = defaults()
  var lines = String(text === undefined || text === null ? "" : text).split(/\r?\n/)
  for (var i = 0; i < lines.length; i++) {
    var line = lines[i]
    var m = /^\s*([A-Za-z0-9_]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s#]+))/.exec(line)
    if (!m) continue
    var key = m[1]
    var raw = m[2] !== undefined ? m[2] : (m[3] !== undefined ? m[3] : m[4])
    if (!ROLES.hasOwnProperty(key)) continue
    var role = ROLES[key]
    out[role] = isHex(raw) ? raw : DEFAULTS[role]
  }
  return out
}

if (typeof module !== "undefined") {
  module.exports = { parse: parse, DEFAULTS: DEFAULTS, ROLES: ROLES }
}
