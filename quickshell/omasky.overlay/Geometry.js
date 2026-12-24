// Adapted from skydive-omarchy src/overlay/shell.qml and src/overlay/Board.qml (commit e0291ac), MIT License, Copyright (c) 2026 Ivan Malison. See THIRD_PARTY.md.
.pragma library
// Geometry helpers for the Overlay. They keep only numbers and booleans from
// hyprctl (never class, title, pid or address) and convert coordinates to the
// local space of a Quickshell screen.

function isNum(v) { return typeof v === "number" && isFinite(v) }
function numOr(v, fallback) { return isNum(v) ? v : fallback }
function pair(v) {
  if (!Array.isArray(v) || v.length < 2) return null
  if (!isNum(v[0]) || !isNum(v[1])) return null
  return [v[0], v[1]]
}

function parseJson(text, fallback) {
  if (typeof text !== "string") return text === undefined ? fallback : text
  try {
    var value = JSON.parse(text)
    return value === undefined || value === null ? fallback : value
  } catch (e) {
    return fallback
  }
}

function sanitizeClient(c) {
  if (!c || typeof c !== "object" || Array.isArray(c)) return null
  var at = pair(c.at)
  var size = pair(c.size)
  if (!at || !size) return null
  var wsId = 0
  if (c.workspace && typeof c.workspace === "object" && !Array.isArray(c.workspace))
    wsId = numOr(c.workspace.id, 0)
  return {
    at: [at[0], at[1]],
    size: [size[0], size[1]],
    monitor: numOr(c.monitor, -1),
    workspace: { id: wsId },
    focusHistoryID: numOr(c.focusHistoryID, 1000000000),
    mapped: c.mapped === true,
    hidden: c.hidden === true
  }
}

function sanitizeMonitor(m) {
  if (!m || typeof m !== "object" || Array.isArray(m)) return null
  if (!isNum(m.x) || !isNum(m.y) || !isNum(m.width) || !isNum(m.height)) return null
  var wsId = 0
  if (m.activeWorkspace && typeof m.activeWorkspace === "object" && !Array.isArray(m.activeWorkspace))
    wsId = numOr(m.activeWorkspace.id, 0)
  return {
    x: m.x, y: m.y, width: m.width, height: m.height,
    scale: numOr(m.scale, 1),
    transform: numOr(m.transform, 0),
    activeWorkspace: { id: wsId },
    focused: m.focused === true
  }
}

function parseMonitors(text) {
  var raw = parseJson(text, [])
  if (!Array.isArray(raw)) return []
  var out = []
  for (var i = 0; i < raw.length; i++) {
    var m = sanitizeMonitor(raw[i])
    if (m) out.push(m)
  }
  return out
}

function parseClients(text) {
  var raw = parseJson(text, [])
  if (!Array.isArray(raw)) return []
  var out = []
  for (var i = 0; i < raw.length; i++) {
    var c = sanitizeClient(raw[i])
    if (c) out.push(c)
  }
  return out
}

function parseActive(text) {
  var raw = parseJson(text, null)
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null
  return sanitizeClient(raw)
}

function locate(point, screens) {
  if (!Array.isArray(screens) || screens.length === 0) return null
  var chosen = 0
  for (var i = 0; i < screens.length; i++) {
    var s = screens[i]
    if (!s || typeof s !== "object") continue
    if (!isNum(s.x) || !isNum(s.y) || !isNum(s.width) || !isNum(s.height)) continue
    if (point[0] >= s.x && point[0] < s.x + s.width &&
        point[1] >= s.y && point[1] < s.y + s.height) {
      chosen = i
      break
    }
  }
  var sc = screens[chosen]
  if (!sc || typeof sc !== "object") return null
  return {
    x: point[0] - numOr(sc.x, 0),
    y: point[1] - numOr(sc.y, 0),
    screen: chosen
  }
}

function resolve(target, data, screens) {
  if (!target || typeof target !== "object") return null
  var d = data && typeof data === "object" ? data : {}
  var monitors = Array.isArray(d.monitors) ? d.monitors : []
  var clients = Array.isArray(d.clients) ? d.clients : []

  if (target.kind === "active_window") {
    var active = d.active || null
    if (!active || !pair(active.at) || !pair(active.size)) return null
    var ax = active.at[0] + active.size[0] / 2
    var ay = active.at[1] + active.size[1] / 2
    return locate([ax, ay], screens)
  }

  if (target.kind === "workspace") {
    var id = Number(target.id)
    if (!isFinite(id) || Math.floor(id) !== id || id < 1) return null
    var mon = null
    for (var i = 0; i < monitors.length; i++) {
      var m = monitors[i]
      if (m && m.activeWorkspace && m.activeWorkspace.id === id) { mon = m; break }
    }
    if (!mon) return null
    var best = null
    for (var j = 0; j < clients.length; j++) {
      var c = clients[j]
      if (!c || !c.workspace || c.workspace.id !== id) continue
      if (!c.mapped || c.hidden || c.workspace.id <= 0) continue
      if (!pair(c.at) || !pair(c.size)) continue
      if (!best || c.focusHistoryID < best.focusHistoryID) best = c
    }
    var point
    if (best) {
      point = [best.at[0] + best.size[0] / 2, best.at[1] + best.size[1] / 2]
    } else {
      point = [mon.x + mon.width / 2, mon.y + mon.height / 2]
    }
    return locate(point, screens)
  }

  return null
}

function home(screen) {
  var s = screen && typeof screen === "object" ? screen : {}
  var w = numOr(s.width, 0)
  var h = numOr(s.height, 0)
  return { x: w / 2, y: Math.max(0, h - 120) }
}

function captionBox(orb, size, screen, margin) {
  var sc = screen && typeof screen === "object" ? screen : {}
  var sw = numOr(sc.width, 0)
  var sh = numOr(sc.height, 0)
  var m = isNum(margin) ? margin : 32
  var w = 0, h = 0
  if (Array.isArray(size)) {
    w = numOr(size[0], 0); h = numOr(size[1], 0)
  } else if (size && typeof size === "object") {
    w = numOr(size.width, 0); h = numOr(size.height, 0)
  }
  var ox = sw / 2, oy = sh / 2, ow = 0, oh = 0
  if (Array.isArray(orb)) {
    ox = numOr(orb[0], ox); oy = numOr(orb[1], oy)
  } else if (orb && typeof orb === "object") {
    ox = numOr(orb.x, ox); oy = numOr(orb.y, oy)
    ow = numOr(orb.width, 0); oh = numOr(orb.height, 0)
  }
  var maxW = Math.max(0, sw - 2 * m)
  var maxH = Math.max(0, sh - 2 * m)
  var bw = Math.min(Math.max(0, w), maxW)
  var bh = Math.min(Math.max(0, h), maxH)
  var gap = 8
  var candidateX = ox - bw / 2
  var candidateY = oy + (oh > 0 ? oh / 2 : 24) + gap
  var lowX = m, highX = Math.max(m, sw - bw - m)
  var lowY = m, highY = Math.max(m, sh - bh - m)
  var x = Math.max(lowX, Math.min(candidateX, highX))
  var y = Math.max(lowY, Math.min(candidateY, highY))
  return { x: x, y: y, width: bw, height: bh }
}

if (typeof module !== "undefined") {
  module.exports = {
    parseMonitors: parseMonitors, parseClients: parseClients, parseActive: parseActive,
    resolve: resolve, captionBox: captionBox, home: home
  }
}
