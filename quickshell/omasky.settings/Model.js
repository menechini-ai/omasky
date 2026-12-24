// Pure logic of the Omasky settings plugin: no QML, so the harness can test it.
// Never stores or logs an API key: keys travel only through stdin of a fixed CLI call.

var ALLOWED_KEYS = [
  "provider.active", "provider.model",
  "mouth.provider", "mouth.voice", "mouth.rate", "mouth.volume",
  "autonomy.mode", "overlay.enabled"
]

function initialState() {
  return {
    daemonOn: false,
    view: null,
    catalog: [],
    pendingRemote: null,
    message: ""
  }
}

function parseSettings(raw) {
  try {
    var v = JSON.parse(String(raw))
    if (!v || typeof v !== "object") return null
    var providers = Array.isArray(v.providers) ? v.providers : []
    return {
      provider: v.provider && typeof v.provider === "object" ? {
        active: String(v.provider.active || ""), model: String(v.provider.model || "")
      } : { active: "", model: "" },
      providers: providers.map(function (p) {
        return {
          id: String(p.id || ""), name: String(p.name || ""),
          protocol: String(p.protocol || ""), enabled: p.enabled === true,
          default_model: String(p.default_model || ""),
          local: p.local === true, key_source: String(p.key_source || "none")
        }
      }),
      mouth: {
        provider: String((v.mouth || {}).provider || "edge-tts"),
        voice: String((v.mouth || {}).voice || ""),
        rate: String((v.mouth || {}).rate || ""),
        volume: String((v.mouth || {}).volume || ""),
        local: (v.mouth || {}).local === true
      },
      autonomy: { mode: String((v.autonomy || {}).mode || "confirm") },
      overlay: { enabled: (v.overlay || {}).enabled === true },
      folders: Array.isArray((v.folders || {}).allow) ? v.folders.allow : [],
      usage: v.usage || { today: "", providers: {} }
    }
  } catch (e) { return null }
}

function parseCatalog(raw) {
  try {
    var list = JSON.parse(String(raw))
    return Array.isArray(list) ? list.map(function (t) {
      return {
        id: String(t.id || ""), name: String(t.name || ""),
        protocol: String(t.protocol || ""), base_url: String(t.base_url || ""),
        api_key_env: String(t.api_key_env || ""), local: t.local === true
      }
    }) : []
  } catch (e) { return [] }
}

// Allowed keys: the fixed set plus provider.<id>.enabled/default_model.
function validKey(key) {
  var k = String(key || "")
  if (ALLOWED_KEYS.indexOf(k) >= 0) return true
  if (!k.startsWith("provider.")) return false
  var rest = k.slice("provider.".length)
  var dot = rest.lastIndexOf(".")
  if (dot <= 0) return false
  var id = rest.slice(0, dot), field = rest.slice(dot + 1)
  return /^[A-Za-z0-9_-]{1,64}$/.test(id) && (field === "enabled" || field === "default_model")
}

// Fixed argv for `settings set`; never emits --yes unless confirmed.
function setArgv(key, value, yes) {
  if (!validKey(key)) return []
  var v = String(value === undefined || value === null ? "" : value)
  if (v.indexOf("\u0000") >= 0) return []
  var argv = ["settings", "set", String(key), v]
  if (yes === true) argv.push("--yes")
  return argv
}

// A remote provider activation/definition needs explicit confirmation first.
// Returns the warning text key or "" when no confirmation is needed.
function remoteWarning(view, key, value) {
  if (!view) return ""
  var k = String(key || ""), v = String(value === undefined ? "" : value)
  var find = function (id) {
    var list = view.providers || []
    for (var i = 0; i < list.length; i++) if (list[i].id === id) return list[i]
    return null
  }
  if (k === "provider.active") {
    var target = find(v)
    if (!target || target.local) return ""
    return "remote.warning"
  }
  if (k === "provider.model") {
    var p = find((view.provider || {}).active)
    if (!p || p.local) return ""
    if (v === "") return ""
    return "remote.warning"
  }
  if (k.startsWith("provider.")) {
    var rest = k.slice("provider.".length)
    var dot = rest.lastIndexOf(".")
    if (dot <= 0) return ""
    var id = rest.slice(0, dot), field = rest.slice(dot + 1)
    var p2 = find(id)
    if (!p2 || p2.local) return ""
    if (field === "enabled" && v === "true") return "remote.warning"
    if (field === "default_model" && v !== "") return "remote.warning"
  }
  return ""
}

// Fixed argv for the masked key: the value goes to stdin, never argv.
function setKeyArgv(id) {
  if (!/^[A-Za-z0-9_-]{1,64}$/.test(String(id || ""))) return []
  return ["settings", "set-key", String(id)]
}

function applyArgv() { return ["reload"] }
function getArgv() { return ["settings", "get", "--json"] }
function catalogArgv() { return ["providers", "catalog", "--json"] }
function statusArgv() { return ["status"] }

if (typeof module !== "undefined") {
  module.exports = {
    initialState: initialState, parseSettings: parseSettings, parseCatalog: parseCatalog,
    validKey: validKey, setArgv: setArgv, remoteWarning: remoteWarning,
    setKeyArgv: setKeyArgv, applyArgv: applyArgv, getArgv: getArgv,
    catalogArgv: catalogArgv, statusArgv: statusArgv
  }
}
