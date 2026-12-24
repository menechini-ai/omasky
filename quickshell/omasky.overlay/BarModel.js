.pragma library
// Pure logic of the Omasky bar: no QML, so the harness can drive it with an
// injected `now`. Typed text and pending requests live only in memory.

var STRINGS = {
  "pt-BR": {
    inputHint: "Digite ou fale...",
    send: "Enviar",
    speak: "Falar",
    stop: "Parar",
    allow: "Permitir",
    cancel: "Cancelar",
    pending: "Confirmação pendente",
    heard: "Ouvido",
    step: "Passo",
    reply: "Resposta",
    error: "Algo deu errado",
    busy: "Ocupado",
    empty: "Nada ainda",
    type_text: "Digitar texto",
    send_shortcut: "Enviar atalho",
    click_text: "Clicar em texto",
    fill_field: "Preencher campo",
    tmux_send: "Enviar ao tmux",
    run_task: "Rodar tarefa",
    read_screen: "Ler tela",
    read_workspace: "Ler workspace",
    read_window: "Ler janela",
    list_directory: "Listar pasta",
    read_tmux: "Ler tmux",
    read_page_text: "Ler página",
    close_window: "Fechar janela",
    close_active_window: "Fechar janela ativa",
    focus_workspace: "Ir para workspace",
    move_window_to_workspace: "Mover janela para workspace",
    next_workspace: "Próximo workspace",
    previous_workspace: "Workspace anterior",
    switch_workspace: "Trocar workspace",
    focus_direction: "Mover foco",
    toggle_fullscreen: "Alternar tela cheia",
    toggle_maximized: "Alternar maximizado",
    toggle_floating: "Alternar flutuante",
    read_workspace_reveal: "Ir ao workspace e voltar",
    list_folder: "Listar pasta",
    web_search: "Pesquisar na web",
    open_url: "Abrir site",
    text: "Texto",
    alias: "Janela",
    field: "Campo",
    value: "Valor",
    shortcut: "Atalho",
    target: "Alvo",
    task: "Tarefa",
    workspace: "Área de trabalho",
    folder: "Pasta",
    active_window: "Janela ativa"
  },
  "en-US": {
    inputHint: "Type or speak...",
    send: "Send",
    speak: "Speak",
    stop: "Stop",
    allow: "Allow",
    cancel: "Cancel",
    pending: "Pending confirmation",
    heard: "Heard",
    step: "Step",
    reply: "Answer",
    error: "Something went wrong",
    busy: "Busy",
    empty: "Nothing yet",
    type_text: "Type text",
    send_shortcut: "Send shortcut",
    click_text: "Click text",
    fill_field: "Fill field",
    tmux_send: "Send to tmux",
    run_task: "Run task",
    read_screen: "Read screen",
    read_workspace: "Read workspace",
    read_window: "Read window",
    list_directory: "List directory",
    read_tmux: "Read tmux",
    read_page_text: "Read page",
    close_window: "Close window",
    close_active_window: "Close active window",
    focus_workspace: "Focus workspace",
    move_window_to_workspace: "Move window to workspace",
    next_workspace: "Next workspace",
    previous_workspace: "Previous workspace",
    switch_workspace: "Switch workspace",
    focus_direction: "Move focus",
    toggle_fullscreen: "Toggle fullscreen",
    toggle_maximized: "Toggle maximized",
    toggle_floating: "Toggle floating",
    read_workspace_reveal: "Go to workspace and back",
    list_folder: "List folder",
    web_search: "Web search",
    open_url: "Open site",
    text: "Text",
    alias: "Window",
    field: "Field",
    value: "Value",
    shortcut: "Shortcut",
    target: "Target",
    task: "Task",
    workspace: "Workspace",
    folder: "Folder",
    active_window: "Active window"
  }
}

function langKey(lang) {
  var s = String(lang === undefined || lang === null ? "" : lang).toLowerCase()
  return s.indexOf("en") === 0 ? "en-US" : "pt-BR"
}

function strings(lang) {
  return STRINGS[langKey(lang)]
}

function initial() {
  return {
    open: false,
    hidden: false,
    daemonState: "idle",
    mode: "normal",
    heard: "",
    step: "",
    reply: "",
    pending: null,
    pendingUntil: 0
  }
}

function copyPending(pending) {
  if (!pending || typeof pending !== "object" || Array.isArray(pending)) return null
  var id = Number(pending.id)
  if (!isFinite(id) || Math.floor(id) !== id || id < 0) return null
  var ttl = Number(pending.ttl_secs)
  if (!isFinite(ttl) || ttl < 0) ttl = 0
  var out = {
    id: id,
    name: typeof pending.name === "string" ? pending.name : "",
    fields: [],
    ttl_secs: ttl
  }
  if (Array.isArray(pending.fields)) {
    for (var i = 0; i < pending.fields.length; i++) {
      var field = pending.fields[i]
      if (field && typeof field === "object" &&
          typeof field.key === "string" && typeof field.value === "string")
        out.fields.push({ key: field.key, value: field.value })
    }
  }
  return out
}

function copyState(current) {
  var base = initial()
  if (current && typeof current === "object" && !Array.isArray(current)) {
    base.open = current.open === true
    base.hidden = current.hidden === true
    if (typeof current.daemonState === "string") base.daemonState = current.daemonState
    if (typeof current.mode === "string") base.mode = current.mode
    if (typeof current.heard === "string") base.heard = current.heard
    if (typeof current.step === "string") base.step = current.step
    if (typeof current.reply === "string") base.reply = current.reply
    base.pending = copyPending(current.pending)
    if (base.pending && isFinite(Number(current.pendingUntil)))
      base.pendingUntil = Number(current.pendingUntil)
  }
  return base
}

function clearCaptions(next) {
  next.heard = ""
  next.step = ""
  next.reply = ""
}

function clearPending(next) {
  next.pending = null
  next.pendingUntil = 0
}

function expireState(current, now) {
  var next = copyState(current)
  if (next.pending && next.pendingUntil > 0 && now >= next.pendingUntil) clearPending(next)
  return next
}

function reduce(current, line, now) {
  now = Number(now)
  if (!isFinite(now)) now = 0
  var next = expireState(current, now)
  var ev
  try { ev = JSON.parse(String(line)) } catch (e) { return next }
  if (!ev || typeof ev !== "object" || Array.isArray(ev)) return next
  var type = ev.type

  if (type === "bar") {
    var hidden = ev.hidden === true && ev.open !== true
    next.hidden = hidden
    next.open = ev.open === true
    if (!next.open && !hidden) {
      clearCaptions(next)
      clearPending(next)
    }
    return next
  }

  if (type === "state") {
    if (typeof ev.state === "string") next.daemonState = ev.state
    return next
  }

  if (type === "mode") {
    var mode = typeof ev.mode === "string" ? ev.mode : "normal"
    if (mode !== "meeting" && mode !== "notes") mode = "normal"
    if (mode !== "normal" || next.mode !== "normal") {
      clearCaptions(next)
      clearPending(next)
    }
    next.mode = mode
    return next
  }

  if (next.mode !== "normal" && (type === "heard" || type === "step" || type === "reply"))
    return next

  if (!next.open && !next.hidden &&
      (type === "heard" || type === "step" || type === "reply"))
    return next

  if (type === "heard") {
    if (typeof ev.text === "string") next.heard = ev.text
    return next
  }

  if (type === "step") {
    if (typeof ev.label === "string") next.step = ev.label
    return next
  }

  if (type === "reply") {
    if (typeof ev.text === "string") next.reply = ev.text
    return next
  }

  if (type === "confirm_request" || type === "pending") {
    var pending = copyPending(ev)
    if (pending) {
      if (next.pending && next.pending.id === pending.id && type === "confirm_request")
        pending.fields = next.pending.fields
      next.pending = pending
      next.pendingUntil = pending.ttl_secs > 0 ? now + pending.ttl_secs * 1000 : 0
    } else if (type === "pending") {
      clearPending(next)
    }
    return next
  }

  return next
}

function request(cmd, id, accept) {
  var req = { cmd: String(cmd) }
  if (req.cmd === "confirm") {
    req.accept = accept === true
    var n = Number(id)
    if (id !== undefined && id !== null && isFinite(n) &&
        Math.floor(n) === n && n >= 0)
      req.id = n
  }
  return JSON.stringify(req)
}

function pendingCheck(id) {
  var n = Number(id)
  if (!isFinite(n) || Math.floor(n) !== n || n < 0) n = -1
  return { id: n, acked: false, attempts: 0, inFlight: false }
}

function copyCheck(check) {
  var base = pendingCheck(check && check.id)
  if (check && typeof check === "object") {
    base.acked = check.acked === true
    base.attempts = isFinite(Number(check.attempts)) ? Number(check.attempts) : 0
    base.inFlight = check.inFlight === true
  }
  return base
}

function pendingAsk(check, limit) {
  var next = copyCheck(check)
  var max = Number(limit)
  if (!isFinite(max) || max < 1) max = 3
  if (next.acked || next.inFlight || next.attempts >= max)
    return { check: next, ask: false }
  next.attempts++
  next.inFlight = true
  return { check: next, ask: true }
}

function pendingAnswer(check, resp) {
  var next = copyCheck(check)
  next.inFlight = false
  var id = resp && typeof resp === "object" ? Number(resp.id) : NaN
  if (next.id >= 0 && resp && resp.type === "pending" &&
      isFinite(id) && Math.floor(id) === id && id === next.id)
    next.acked = true
  return next
}

function pendingCanAllow(check, shownId) {
  if (!check || typeof check !== "object" || check.acked !== true || check.id < 0)
    return false
  var n = Number(shownId)
  return isFinite(n) && Math.floor(n) === n && n === check.id
}

function focus(state) {
  if (!state || typeof state !== "object") return false
  return state.daemonState === "idle" || state.daemonState === "interrupted"
}

function isBidi(code) {
  return code === 0x061c || code === 0x200e || code === 0x200f ||
    (code >= 0x202a && code <= 0x202e) || (code >= 0x2066 && code <= 0x2069)
}

function isInvisibleOrControl(code) {
  return code <= 0x1f ||
    (code >= 0x7f && code <= 0x9f) ||
    (code >= 0x200b && code <= 0x200f) ||
    code === 0x2060 || code === 0xfeff
}

function hex4(code) {
  return ("0000" + code.toString(16).toUpperCase()).slice(-4)
}

function visibleText(value) {
  var s = String(value === undefined || value === null ? "" : value)
  var out = ""
  for (var i = 0; i < s.length; i++) {
    var code = s.charCodeAt(i)
    if (code === 13) {
      if (s.charCodeAt(i + 1) === 10) i++
      out += "\u23ce"
    } else if (code === 10 || code === 0x2028 || code === 0x2029) {
      out += "\u23ce"
    } else if (isBidi(code) || isInvisibleOrControl(code)) {
      out += "\\u{" + hex4(code) + "}"
    } else {
      out += s.charAt(i)
    }
  }
  return out
}

function hasOwn(obj, key) {
  return Object.prototype.hasOwnProperty.call(obj, key)
}

function label(value, lang) {
  var s = String(value === undefined || value === null ? "" : value)
  var table = strings(lang)
  if (hasOwn(table, s)) return table[s]
  var sep = s.indexOf(":")
  if (sep > 0) {
    var base = s.slice(0, sep)
    if (hasOwn(table, base)) return table[base] + visibleText(s.slice(sep))
  }
  return visibleText(s)
}

function fieldValue(key, value, lang) {
  if (String(key) === "alias") return label(value, lang)
  return visibleText(value)
}

if (typeof module !== "undefined") {
  module.exports = {
    initial: initial, reduce: reduce, request: request, focus: focus,
    strings: strings, visibleText: visibleText, label: label, fieldValue: fieldValue,
    pendingCheck: pendingCheck, pendingAsk: pendingAsk,
    pendingAnswer: pendingAnswer, pendingCanAllow: pendingCanAllow
  }
}
