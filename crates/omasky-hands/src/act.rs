//! Ações nos apps (Grupo A) e a recusa de senha/pagamento compartilhada com o tmux.
//!
//! Tudo por `argv` direto, sem shell: o texto digitado vai pelo stdin do `wtype`, o clique
//! usa `ydotool` com coordenadas validadas e o OCR TSV é lido em memória. Nenhuma mensagem
//! ou lista repete o texto capturado.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use omasky_intents::{Shortcut, WindowAlias};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

use crate::guard::{ScreenGuard, SystemGuard};
use crate::hypr::{HyprCmd, WindowAddress};
use crate::workspace::{
    MAX_CLIENTS_JSON, MAX_MONITORS_JSON, MonitorInfo, WinInfo, parse_monitors,
    visible_workspace_ids, window_geometry,
};
use crate::HandsError;

/// Classes fixas de gerenciadores de senha e bancos (minúsculas, sem o `.desktop`).
const SENSITIVE_CLASSES: &[&str] = &[
    "keepassxc",
    "keepassx",
    "keepass",
    "bitwarden",
    "1password",
    "enpass",
    "seahorse",
    "gnome-keyring",
    "kwallet",
    "kwalletmanager",
    "pass",
    "gopass",
    "banking",
    "bank",
    "nubank",
    "itau",
    "bradesco",
    "santander",
    "caixa",
    "bb",
    "inter",
    "c6bank",
    "mercadopago",
    "paypal",
];

/// Termos fixos pt/en (já normalizados: sem acento, minúsculos).
const SENSITIVE_TERMS: &[&str] = &[
    "senha",
    "senhas",
    "password",
    "passwords",
    "passphrase",
    "cartao",
    "cartao de credito",
    "card number",
    "numero do cartao",
    "cvv",
    "cvc",
    "codigo de seguranca",
    "security code",
    "iban",
    "chave pix",
    "pix",
    "pagamento",
    "payment",
    "checkout",
    "banco",
    "bank",
    "agencia",
    "conta corrente",
    "transferencia",
    "transfer",
    "boleto",
    "fatura",
    "saldo",
];

fn normalize(text: &str) -> String {
    let plain: String = text
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Classe de janela de gerenciador de senha/banco?
pub fn sensitive_class(class: &str) -> bool {
    let c = class.trim().to_ascii_lowercase();
    let c = c.strip_suffix(".desktop").unwrap_or(&c);
    SENSITIVE_CLASSES.contains(&c)
        || SENSITIVE_CLASSES
            .iter()
            .any(|s| c.contains(s) && s.len() >= 4)
}

/// Texto capturado contém algum termo de senha/pagamento (normalizado)?
pub fn sensitive_text(text: &str) -> bool {
    let norm = normalize(text);
    if norm.is_empty() {
        return false;
    }
    let padded = format!(" {norm} ");
    SENSITIVE_TERMS
        .iter()
        .any(|t| padded.contains(&format!(" {t} ")))
}

/// Recusa fechada: classe sensível, texto sensível ou captura vazia/indisponível.
pub fn refuses(class: Option<&str>, captured: &str) -> bool {
    if class.is_some_and(sensitive_class) {
        return true;
    }
    if normalize(captured).is_empty() {
        return true;
    }
    sensitive_text(captured)
}

pub const MAX_TYPE_CHARS: usize = 500;
pub const MAX_CLICK_CHARS: usize = 200;
pub const MAX_FIELD_CHARS: usize = 100;

/// Texto digitado/preenchido: 1 a 500 caracteres, sem NUL/controle fora de `\n`/`\t`.
pub fn valid_text(text: &str) -> bool {
    let n = text.chars().count();
    (1..=MAX_TYPE_CHARS).contains(&n)
        && !text.trim().is_empty()
        && text
            .chars()
            .all(|c| !c.is_control() || matches!(c, '\n' | '\t'))
}

/// Rótulo de campo: 1 a 100 caracteres, sem controle.
pub fn valid_label(label: &str) -> bool {
    let n = label.chars().count();
    (1..=MAX_FIELD_CHARS).contains(&n)
        && !label.trim().is_empty()
        && !label.chars().any(char::is_control)
}

/// Texto clicado: 1 a 200 caracteres, sem controle.
pub fn valid_click_text(text: &str) -> bool {
    let n = text.chars().count();
    (1..=MAX_CLICK_CHARS).contains(&n)
        && !text.trim().is_empty()
        && !text.chars().any(char::is_control)
}

/// `wtype -` lê o texto do stdin (nunca de argv).
pub fn type_text_argv() -> Vec<String> {
    vec!["wtype".into(), "-".into()]
}

/// Allowlist fechada de atalhos -> argv exato do `wtype`.
pub fn shortcut_argv(shortcut: Shortcut) -> Vec<String> {
    let args: &[&str] = match shortcut {
        Shortcut::Save => &["-M", "ctrl", "-k", "s"],
        Shortcut::Undo => &["-M", "ctrl", "-k", "z"],
        Shortcut::Redo => &["-M", "ctrl", "-M", "shift", "-k", "z"],
        Shortcut::Copy => &["-M", "ctrl", "-k", "c"],
        Shortcut::Paste => &["-M", "ctrl", "-k", "v"],
        Shortcut::SelectAll => &["-M", "ctrl", "-k", "a"],
        Shortcut::Cut => &["-M", "ctrl", "-k", "x"],
    };
    let mut argv = vec!["wtype".to_string()];
    argv.extend(args.iter().map(|s| s.to_string()));
    argv
}

/// `ydotool mousemove -a -x X -y Y` com coordenadas validadas.
pub fn move_argv(x: i32, y: i32) -> Result<Vec<String>, HandsError> {
    if !(0..=32767).contains(&x) || !(0..=32767).contains(&y) {
        return Err(HandsError::Failed("coordenadas de clique inválidas".into()));
    }
    Ok(vec![
        "ydotool".into(),
        "mousemove".into(),
        "-a".into(),
        "-x".into(),
        x.to_string(),
        "-y".into(),
        y.to_string(),
    ])
}

/// `ydotool click 0xC0` (botão esquerdo).
pub fn click_argv() -> Vec<String> {
    vec!["ydotool".into(), "click".into(), "0xC0".into()]
}

/// Palavra do OCR com caixa e linha/bloco.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrWord {
    pub block: u32,
    pub par: u32,
    pub line: u32,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub conf: i32,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OcrBox {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl OcrBox {
    fn union(a: Self, b: Self) -> Self {
        let x0 = a.left.min(b.left);
        let y0 = a.top.min(b.top);
        let x1 = (a.left + a.width).max(b.left + b.width);
        let y1 = (a.top + a.height).max(b.top + b.height);
        Self {
            left: x0,
            top: y0,
            width: (x1 - x0).max(1),
            height: (y1 - y0).max(1),
        }
    }

    pub fn center(self) -> (i32, i32) {
        (
            self.left.saturating_add(self.width / 2),
            self.top.saturating_add(self.height / 2),
        )
    }

    fn overlaps(self, other: Self) -> bool {
        self.left < other.left + other.width
            && other.left < self.left + self.width
            && self.top < other.top + other.height
            && other.top < self.top + self.height
    }
}

/// Parser puro do TSV do `tesseract --psm 11 tsv`. Ignora cabeçalho, linhas sem texto,
/// confiança negativa e caixas vazias. Nunca entra em pânico com entrada malformada.
pub fn parse_tsv(raw: &str) -> Vec<OcrWord> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 12 || cols[0].trim() != "5" {
            continue;
        }
        let Ok(block) = cols[2].parse::<u32>() else {
            continue;
        };
        let Ok(par) = cols[3].parse::<u32>() else {
            continue;
        };
        let Ok(lineno) = cols[4].parse::<u32>() else {
            continue;
        };
        let Ok(left) = cols[6].parse::<i32>() else {
            continue;
        };
        let Ok(top) = cols[7].parse::<i32>() else {
            continue;
        };
        let Ok(width) = cols[8].parse::<i32>() else {
            continue;
        };
        let Ok(height) = cols[9].parse::<i32>() else {
            continue;
        };
        let conf = cols[10].parse::<f64>().unwrap_or(-1.0);
        if !conf.is_finite() || conf < 0.0 {
            continue;
        }
        let text = cols[11..].join(" ");
        let text = text.trim();
        if text.is_empty() || width <= 0 || height <= 0 {
            continue;
        }
        let text: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let text = text.trim().to_string();
        if text.is_empty() {
            continue;
        }
        out.push(OcrWord {
            block,
            par,
            line: lineno,
            left,
            top,
            width,
            height,
            conf: conf.round() as i32,
            text,
        });
    }
    out
}

fn tokens(text: &str) -> Vec<String> {
    normalize(text)
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// Texto do OCR agrupado por bloco/par/linha (para sensibilidade e verificação).
pub fn words_text(words: &[OcrWord]) -> String {
    let mut groups: BTreeMap<(u32, u32, u32), Vec<&OcrWord>> = BTreeMap::new();
    for w in words {
        groups.entry((w.block, w.par, w.line)).or_default().push(w);
    }
    let mut out = String::new();
    for (_, mut ws) in groups {
        ws.sort_by_key(|w| w.left);
        let line: Vec<&str> = ws.iter().map(|w| w.text.as_str()).collect();
        out.push_str(&line.join(" "));
        out.push('\n');
    }
    out.trim_end().to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locate {
    Found(OcrBox),
    NotFound,
    Ambiguous,
}

impl Locate {
    pub fn is_found(self) -> bool {
        matches!(self, Self::Found(_))
    }
}

/// Acha uma única ocorrência do alvo (um ou mais tokens) nas linhas do OCR.
pub fn locate_unique(words: &[OcrWord], target: &str) -> Locate {
    let target_tokens = tokens(target);
    if target_tokens.is_empty() {
        return Locate::NotFound;
    }
    let mut groups: BTreeMap<(u32, u32, u32), Vec<(String, OcrBox)>> = BTreeMap::new();
    for w in words {
        for t in tokens(&w.text) {
            groups.entry((w.block, w.par, w.line)).or_default().push((
                t,
                OcrBox {
                    left: w.left,
                    top: w.top,
                    width: w.width,
                    height: w.height,
                },
            ));
        }
    }
    let mut found: Vec<OcrBox> = Vec::new();
    for (_, line) in groups {
        if line.len() < target_tokens.len() {
            continue;
        }
        for start in 0..=line.len() - target_tokens.len() {
            if line[start..start + target_tokens.len()]
                .iter()
                .zip(target_tokens.iter())
                .all(|((tok, _), want)| tok == want)
            {
                let mut bx = line[start].1;
                for (_, b) in &line[start + 1..start + target_tokens.len()] {
                    bx = OcrBox::union(bx, *b);
                }
                found.push(bx);
            }
        }
    }
    match found.as_slice() {
        [] => Locate::NotFound,
        [one] => Locate::Found(*one),
        _ => Locate::Ambiguous,
    }
}

const MAX_FIELD_GAP: i32 = 800;

/// Acha o campo candidato (caixa de palavra) à direita na mesma linha ou abaixo do rótulo.
/// O rótulo precisa ser único; empate ou nenhum candidato é recusa.
pub fn locate_field(words: &[OcrWord], label: &str) -> Locate {
    let label_box = match locate_unique(words, label) {
        Locate::Found(b) => b,
        other => return other,
    };
    let word_box = |w: &OcrWord| {
        (w.width > 0 && w.height > 0).then_some(OcrBox {
            left: w.left,
            top: w.top,
            width: w.width,
            height: w.height,
        })
    };
    let label_center_x = label_box.left + label_box.width / 2;
    let mut best: Option<(i32, OcrBox)> = None;
    let mut tie = false;
    for w in words {
        let Some(b) = word_box(w) else {
            continue;
        };
        if b.overlaps(label_box) {
            continue;
        }
        let cy = b.top + b.height / 2;
        let cx = b.left + b.width / 2;
        let score = if cy >= label_box.top
            && cy <= label_box.top + label_box.height
            && b.left >= label_box.left + label_box.width
        {
            let gap = b.left - (label_box.left + label_box.width);
            (gap <= MAX_FIELD_GAP).then_some(gap)
        } else if b.top >= label_box.top + label_box.height {
            let vgap = b.top - (label_box.top + label_box.height);
            let aligned = (cx - label_center_x).abs() <= label_box.width.max(b.width) + 200;
            (vgap <= MAX_FIELD_GAP && aligned).then_some(vgap.saturating_add(50))
        } else {
            None
        };
        let Some(score) = score else {
            continue;
        };
        match best {
            None => best = Some((score, b)),
            Some((old, _)) if score < old => {
                best = Some((score, b));
                tie = false;
            }
            Some((old, _)) if score == old => tie = true,
            _ => {}
        }
    }
    match best {
        None => Locate::NotFound,
        Some(_) if tie => Locate::Ambiguous,
        Some((_, b)) => Locate::Found(b),
    }
}

/// Converte o centro do box (em pixels do PNG) para coordenadas do layout lógico global.
pub fn map_center(
    origin: (i64, i64),
    scale: f64,
    box_: OcrBox,
) -> Result<(i32, i32), HandsError> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err(HandsError::Failed("escala do monitor inválida".into()));
    }
    let (cx, cy) = box_.center();
    let x = origin.0 + (cx as f64 * scale).round() as i64;
    let y = origin.1 + (cy as f64 * scale).round() as i64;
    if !(0..=32767).contains(&x) || !(0..=32767).contains(&y) {
        return Err(HandsError::Failed("coordenadas de clique inválidas".into()));
    }
    Ok((x as i32, y as i32))
}

/// Resultado da releitura por OCR (nunca contém o texto).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verify {
    Confirmed,
    NoChange,
    Unverified,
}

/// Recusa fixa de uma ação (sem texto/valor/rótulo).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActRefusal {
    Sensitive,
    NoMatch,
    Ambiguous,
    WindowNotFound,
    WindowOtherWorkspace,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActOutcome {
    Done(Verify),
    Refused(ActRefusal),
}

fn contains_phrase(haystack: &str, needle: &str) -> bool {
    let (h, n) = (normalize(haystack), normalize(needle));
    if n.is_empty() {
        return false;
    }
    format!(" {h} ").contains(&format!(" {n} "))
}

/// Releitura para `type_text`/`fill_field`: presença normalizada do texto/valor.
pub fn verify_presence(before: &str, after: Option<&str>, target: &str) -> Verify {
    let Some(after) = after else {
        return Verify::Unverified;
    };
    if contains_phrase(after, target) {
        return Verify::Confirmed;
    }
    if normalize(before) == normalize(after) {
        Verify::NoChange
    } else {
        Verify::Unverified
    }
}

/// Releitura para `click_text`/`send_shortcut`: só afirma mudança observada.
pub fn verify_change(before: &str, after: Option<&str>) -> Verify {
    let Some(after) = after else {
        return Verify::Unverified;
    };
    if normalize(before) == normalize(after) {
        Verify::NoChange
    } else {
        Verify::Confirmed
    }
}

/// Executor das ações do Grupo A, injetável no host e no daemon.
#[async_trait]
pub trait Act: Send + Sync {
    async fn type_text(
        &self,
        text: &str,
        alias: Option<WindowAlias>,
        token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError>;
    async fn send_shortcut(
        &self,
        shortcut: Shortcut,
        token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError>;
    async fn click_text(
        &self,
        text: &str,
        token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError>;
    async fn fill_field(
        &self,
        field: &str,
        value: &str,
        token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError>;
}

/// Ações desligadas: toda operação falha.
pub struct UnavailableAct;

#[async_trait]
impl Act for UnavailableAct {
    async fn type_text(
        &self,
        _text: &str,
        _alias: Option<WindowAlias>,
        _token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError> {
        Err(HandsError::Unavailable("ações desligadas".into()))
    }

    async fn send_shortcut(
        &self,
        _shortcut: Shortcut,
        _token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError> {
        Err(HandsError::Unavailable("ações desligadas".into()))
    }

    async fn click_text(
        &self,
        _text: &str,
        _token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError> {
        Err(HandsError::Unavailable("ações desligadas".into()))
    }

    async fn fill_field(
        &self,
        _field: &str,
        _value: &str,
        _token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError> {
        Err(HandsError::Unavailable("ações desligadas".into()))
    }
}

fn resolve_in_path(name: &str) -> PathBuf {
    std::env::var_os("PATH")
        .and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|d| d.join(name))
                .find(|p| p.is_absolute() && p.is_file())
        })
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Executor real: `wtype`, `ydotool`, `hyprctl`, `grim` e `tesseract`.
pub struct SystemAct {
    pub wtype: PathBuf,
    pub ydotool: PathBuf,
    pub hyprctl: PathBuf,
    pub grim: PathBuf,
    pub tesseract: PathBuf,
    pub guard: std::sync::Arc<dyn ScreenGuard>,
    pub timeout: Duration,
    pub max_png: u64,
    pub restore_budget: Duration,
}

impl Default for SystemAct {
    fn default() -> Self {
        Self {
            wtype: resolve_in_path("wtype"),
            ydotool: resolve_in_path("ydotool"),
            hyprctl: resolve_in_path("hyprctl"),
            grim: resolve_in_path("grim"),
            tesseract: resolve_in_path("tesseract"),
            guard: std::sync::Arc::new(SystemGuard::default()),
            timeout: Duration::from_secs(15),
            max_png: 32 * 1024 * 1024,
            restore_budget: Duration::from_secs(5),
        }
    }
}

const MAX_OCR_STDOUT: usize = 256 * 1024;
const MAX_ACTIVE_JSON: usize = 64 * 1024;

#[derive(Debug, Clone)]
struct TargetWindow {
    address: Option<WindowAddress>,
    class: String,
    geometry: String,
    origin: (i64, i64),
    scale: f64,
}

enum AliasProbe {
    Visible(TargetWindow),
    OtherWorkspace,
    NotFound,
}

fn pair(v: &Value, key: &str) -> Option<(i64, i64)> {
    match v.get(key)?.as_array()?.as_slice() {
        [a, b] => Some((a.as_i64()?, b.as_i64()?)),
        _ => None,
    }
}

fn parse_geometry_origin(geometry: &str) -> Option<(i64, i64)> {
    let (origin, _) = geometry.split_once(' ')?;
    let (x, y) = origin.split_once(',')?;
    Some((x.parse().ok()?, y.parse().ok()?))
}

fn window_from_value(v: &Value, monitors: &[MonitorInfo]) -> Option<TargetWindow> {
    let address = v
        .get("address")
        .and_then(Value::as_str)
        .and_then(|a| WindowAddress::new(a).ok());
    let class = v.get("class").and_then(Value::as_str).unwrap_or("").to_string();
    let (x, y) = pair(v, "at")?;
    let (w, h) = pair(v, "size")?;
    let monitor_id = v.get("monitor").and_then(Value::as_i64)?;
    let monitor = monitors.iter().find(|m| m.id == monitor_id)?;
    let win = WinInfo {
        class: class.clone(),
        title: None,
        focused: false,
        floating: false,
        hidden: false,
        at: (x, y),
        size: (w, h),
        monitor: monitor_id,
    };
    let geometry = window_geometry(&win, monitor)?;
    let origin = parse_geometry_origin(&geometry)?;
    Some(TargetWindow {
        address,
        class,
        geometry,
        origin,
        scale: monitor.scale,
    })
}

fn parse_active(json: &str, monitors: &[MonitorInfo]) -> Result<Option<TargetWindow>, HandsError> {
    let v: Value =
        serde_json::from_str(json).map_err(|_| HandsError::Failed("janela ativa inválida".into()))?;
    if v.as_object().is_some_and(|o| o.is_empty()) {
        return Ok(None);
    }
    window_from_value(&v, monitors)
        .map(Some)
        .ok_or_else(|| HandsError::Failed("janela ativa inválida".into()))
}

fn parse_alias(
    clients_json: &str,
    monitors: &[MonitorInfo],
    alias: WindowAlias,
) -> Result<AliasProbe, HandsError> {
    let items: Vec<Value> = serde_json::from_str(clients_json)
        .map_err(|_| HandsError::Failed("lista de janelas inválida".into()))?;
    let visible = visible_workspace_ids(monitors);
    let mut found: Vec<(i64, i64, TargetWindow)> = Vec::new();
    for c in &items {
        if c.get("mapped").and_then(Value::as_bool) == Some(false)
            || c.get("hidden").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let Some(ws) = c.pointer("/workspace/id").and_then(Value::as_i64) else {
            continue;
        };
        if ws < 0 {
            continue;
        }
        let class = c.get("class").and_then(Value::as_str).unwrap_or("");
        let lower = class.to_lowercase();
        if !alias.classes().contains(&lower.as_str()) {
            continue;
        }
        let Some(t) = window_from_value(c, monitors) else {
            continue;
        };
        let history = c
            .get("focusHistoryID")
            .and_then(Value::as_i64)
            .unwrap_or(i64::MAX);
        found.push((history, ws, t));
    }
    found.sort_by_key(|(h, ..)| *h);
    if let Some((_, _, t)) = found.iter().find(|(_, ws, _)| visible.contains(ws)) {
        return Ok(AliasProbe::Visible(t.clone()));
    }
    if found.iter().any(|(_, ws, _)| (1..=10).contains(ws)) {
        return Ok(AliasProbe::OtherWorkspace);
    }
    Ok(AliasProbe::NotFound)
}

struct Proc<'a> {
    bin: &'a Path,
    args: &'a [String],
    input: Option<Vec<u8>>,
    capture: bool,
    max_out: usize,
    timeout: Duration,
    token: &'a CancellationToken,
    label: &'a str,
}

async fn run_process(proc: Proc<'_>) -> Result<Vec<u8>, HandsError> {
    let Proc {
        bin,
        args,
        input,
        capture,
        max_out,
        timeout,
        token,
        label,
    } = proc;
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(if capture {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => HandsError::Unavailable(label.into()),
        _ => HandsError::Failed(format!("não foi possível iniciar o {label}")),
    })?;
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    let run = async move {
        let write = async {
            if let (Some(bytes), Some(sin)) = (input, stdin.as_mut()) {
                sin.write_all(&bytes)
                    .await
                    .map_err(|_| HandsError::Failed(format!("falha ao enviar ao {label}")))?;
            }
            if let Some(mut sin) = stdin.take() {
                let _ = sin.shutdown().await;
            }
            Ok::<(), HandsError>(())
        };
        let read = async {
            let Some(mut out) = stdout.take() else {
                return Ok(Vec::new());
            };
            let mut buf = Vec::new();
            (&mut out)
                .take(max_out as u64 + 1)
                .read_to_end(&mut buf)
                .await
                .map_err(|_| HandsError::Failed(format!("falha ao ler a saída do {label}")))?;
            if buf.len() > max_out {
                return Err(HandsError::Failed(format!("a saída do {label} excede o limite")));
            }
            tokio::io::copy(&mut out, &mut tokio::io::sink())
                .await
                .map_err(|_| HandsError::Failed(format!("falha ao ler a saída do {label}")))?;
            Ok::<Vec<u8>, HandsError>(buf)
        };
        let ((), buf) = tokio::try_join!(write, read)?;
        let status = child
            .wait()
            .await
            .map_err(|_| HandsError::Failed(format!("falha ao esperar o {label}")))?;
        if status.success() {
            Ok(buf)
        } else {
            Err(HandsError::Failed(format!("o {label} falhou")))
        }
    };
    tokio::select! {
        _ = token.cancelled() => Err(HandsError::Cancelled),
        r = tokio::time::timeout(timeout, run) => r.unwrap_or(Err(HandsError::Timeout)),
    }
}

impl SystemAct {
    async fn check_guard(&self, token: &CancellationToken) -> Result<(), HandsError> {
        self.guard
            .check(token)
            .await
            .map_err(HandsError::Blocked)
    }

    async fn hypr_json(
        &self,
        what: &str,
        max: usize,
        token: &CancellationToken,
    ) -> Result<String, HandsError> {
        let argv = vec!["-j".to_string(), what.to_string()];
        let out = run_process(Proc {
            bin: &self.hyprctl,
            args: &argv,
            input: None,
            capture: true,
            max_out: max,
            timeout: self.timeout,
            token,
            label: "hyprctl",
        })
        .await?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    async fn monitors(&self, token: &CancellationToken) -> Result<Vec<MonitorInfo>, HandsError> {
        let json = self
            .hypr_json("monitors", MAX_MONITORS_JSON, token)
            .await?;
        parse_monitors(&json)
    }

    async fn active_window(&self, token: &CancellationToken) -> Result<Option<TargetWindow>, HandsError> {
        let monitors = self.monitors(token).await?;
        let json = self.hypr_json("activewindow", MAX_ACTIVE_JSON, token).await?;
        parse_active(&json, &monitors)
    }

    async fn alias_window(
        &self,
        alias: WindowAlias,
        token: &CancellationToken,
    ) -> Result<AliasProbe, HandsError> {
        let monitors = self.monitors(token).await?;
        let json = self
            .hypr_json("clients", MAX_CLIENTS_JSON, token)
            .await?;
        parse_alias(&json, &monitors, alias)
    }

    async fn active_address(&self, token: &CancellationToken) -> Result<Option<WindowAddress>, HandsError> {
        let json = self.hypr_json("activewindow", MAX_ACTIVE_JSON, token).await?;
        let v: Value =
            serde_json::from_str(&json).map_err(|_| HandsError::Failed("janela ativa inválida".into()))?;
        if v.as_object().is_some_and(|o| o.is_empty()) {
            return Ok(None);
        }
        Ok(Some(
            v.get("address")
                .and_then(Value::as_str)
                .and_then(|a| WindowAddress::new(a).ok())
                .ok_or_else(|| HandsError::Failed("janela ativa inválida".into()))?,
        ))
    }

    async fn focus_address(
        &self,
        address: WindowAddress,
        token: &CancellationToken,
    ) -> Result<(), HandsError> {
        let bin = self.hyprctl.clone();
        let timeout = self.restore_budget.min(self.timeout);
        let cmd = HyprCmd::FocusWindow(address);
        let argv = vec!["dispatch".to_string(), cmd.expression()];
        match run_process(Proc {
            bin: &bin,
            args: &argv,
            input: None,
            capture: true,
            max_out: 4096,
            timeout,
            token,
            label: "hyprctl",
        })
        .await
        {
            Ok(out) => {
                let first = String::from_utf8_lossy(&out);
                if first.lines().next().unwrap_or("").trim() == "ok" {
                    Ok(())
                } else {
                    Err(HandsError::Failed("o Hyprland recusou o comando".into()))
                }
            }
            Err(e) => Err(e),
        }
    }

    async fn capture_png(
        &self,
        geometry: &str,
        token: &CancellationToken,
    ) -> Result<Vec<u8>, HandsError> {
        let argv = vec!["-g".to_string(), geometry.to_string(), "-".to_string()];
        run_process(Proc {
            bin: &self.grim,
            args: &argv,
            input: None,
            capture: true,
            max_out: self.max_png as usize,
            timeout: self.timeout,
            token,
            label: "grim",
        })
        .await
    }

    async fn capture_words(
        &self,
        target: &TargetWindow,
        token: &CancellationToken,
    ) -> Result<Vec<OcrWord>, HandsError> {
        let png = self.capture_png(&target.geometry, token).await?;
        let argv = vec![
            "stdin".to_string(),
            "stdout".to_string(),
            "-l".to_string(),
            "eng".to_string(),
            "--psm".to_string(),
            "11".to_string(),
            "tsv".to_string(),
        ];
        let raw = run_process(Proc {
            bin: &self.tesseract,
            args: &argv,
            input: Some(png),
            capture: true,
            max_out: MAX_OCR_STDOUT,
            timeout: self.timeout,
            token,
            label: "tesseract",
        })
        .await?;
        let raw = String::from_utf8_lossy(&raw);
        Ok(parse_tsv(&raw))
    }

    async fn capture_text(
        &self,
        target: &TargetWindow,
        token: &CancellationToken,
    ) -> Result<String, HandsError> {
        self.capture_words(target, token)
            .await
            .map(|w| words_text(&w))
    }

    async fn type_stdin(&self, text: &str, token: &CancellationToken) -> Result<(), HandsError> {
        let argv = type_text_argv()[1..].to_vec();
        run_process(Proc {
            bin: &self.wtype,
            args: &argv,
            input: Some(text.as_bytes().to_vec()),
            capture: false,
            max_out: 0,
            timeout: self.timeout,
            token,
            label: "wtype",
        })
        .await
        .map(|_| ())
    }

    async fn shortcut(&self, shortcut: Shortcut, token: &CancellationToken) -> Result<(), HandsError> {
        let argv = shortcut_argv(shortcut)[1..].to_vec();
        run_process(Proc {
            bin: &self.wtype,
            args: &argv,
            input: None,
            capture: false,
            max_out: 0,
            timeout: self.timeout,
            token,
            label: "wtype",
        })
        .await
        .map(|_| ())
    }

    async fn click_at(&self, x: i32, y: i32, token: &CancellationToken) -> Result<(), HandsError> {
        let mv = move_argv(x, y)?;
        run_process(Proc {
            bin: &self.ydotool,
            args: &mv[1..],
            input: None,
            capture: false,
            max_out: 0,
            timeout: self.timeout,
            token,
            label: "ydotool",
        })
        .await?;
        let click = click_argv();
        run_process(Proc {
            bin: &self.ydotool,
            args: &click[1..],
            input: None,
            capture: false,
            max_out: 0,
            timeout: self.timeout,
            token,
            label: "ydotool",
        })
        .await
        .map(|_| ())
    }

    async fn resolve_active(&self, token: &CancellationToken) -> Result<Option<TargetWindow>, HandsError> {
        self.active_window(token).await
    }
}

fn is_control_refusal(e: &HandsError) -> bool {
    matches!(e, HandsError::Cancelled | HandsError::Blocked(_))
}

async fn sensitive_filter(
    act: &SystemAct,
    target: &TargetWindow,
    token: &CancellationToken,
) -> Result<Result<Vec<OcrWord>, ActOutcome>, HandsError> {
    let words = match act.capture_words(target, token).await {
        Ok(w) => w,
        Err(e) if is_control_refusal(&e) => return Err(e),
        Err(_) => return Ok(Err(ActOutcome::Refused(ActRefusal::Sensitive))),
    };
    if refuses(Some(&target.class), &words_text(&words)) {
        return Ok(Err(ActOutcome::Refused(ActRefusal::Sensitive)));
    }
    Ok(Ok(words))
}

async fn after_text(
    act: &SystemAct,
    target: &TargetWindow,
    token: &CancellationToken,
) -> Option<String> {
    let never = CancellationToken::new();
    let mut t = token.clone();
    if t.is_cancelled() {
        t = never;
    }
    act.capture_text(target, &t).await.ok()
}

#[async_trait]
impl Act for SystemAct {
    async fn type_text(
        &self,
        text: &str,
        alias: Option<WindowAlias>,
        token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError> {
        if !valid_text(text) {
            return Err(HandsError::Failed("texto digitado inválido".into()));
        }
        self.check_guard(token).await?;
        let target = match alias {
            Some(a) => match self.alias_window(a, token).await? {
                AliasProbe::Visible(t) => t,
                AliasProbe::OtherWorkspace => {
                    return Ok(ActOutcome::Refused(ActRefusal::WindowOtherWorkspace));
                }
                AliasProbe::NotFound => {
                    return Ok(ActOutcome::Refused(ActRefusal::WindowNotFound));
                }
            },
            None => match self.resolve_active(token).await? {
                Some(t) => t,
                None => return Ok(ActOutcome::Refused(ActRefusal::WindowNotFound)),
            },
        };
        let before = match sensitive_filter(self, &target, token).await? {
            Ok(w) => w,
            Err(outcome) => return Ok(outcome),
        };
        let before_text = words_text(&before);
        let address = target.address;
        let origin = if alias.is_some() {
            self.active_address(token).await?
        } else {
            None
        };
        let mut focus_used = false;
        if alias.is_some()
            && let Some(addr) = address
            && origin != Some(addr)
        {
            if let Err(e) = self.focus_address(addr, token).await {
                if is_control_refusal(&e) {
                    return Err(e);
                }
                return Ok(ActOutcome::Refused(ActRefusal::WindowNotFound));
            }
            focus_used = true;
        }
        self.check_guard(token).await?;
        let typed = self.type_stdin(text, token).await;
        let mut restore_failed = false;
        if focus_used
            && let Some(orig) = origin
        {
            let restore = self.focus_address(orig, &CancellationToken::new()).await;
            if restore.is_err() {
                restore_failed = true;
            }
        }
        if restore_failed {
            return Err(HandsError::RestoreFailed);
        }
        typed?;
        let after = after_text(self, &target, token).await;
        Ok(ActOutcome::Done(verify_presence(
            &before_text,
            after.as_deref(),
            text,
        )))
    }

    async fn send_shortcut(
        &self,
        shortcut: Shortcut,
        token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError> {
        self.check_guard(token).await?;
        let target = match self.resolve_active(token).await? {
            Some(t) => t,
            None => return Ok(ActOutcome::Refused(ActRefusal::WindowNotFound)),
        };
        let before = match sensitive_filter(self, &target, token).await? {
            Ok(w) => w,
            Err(outcome) => return Ok(outcome),
        };
        let before_text = words_text(&before);
        self.check_guard(token).await?;
        self.shortcut(shortcut, token).await?;
        let after = after_text(self, &target, token).await;
        Ok(ActOutcome::Done(verify_change(
            &before_text,
            after.as_deref(),
        )))
    }

    async fn click_text(
        &self,
        text: &str,
        token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError> {
        if !valid_click_text(text) {
            return Err(HandsError::Failed("texto de clique inválido".into()));
        }
        self.check_guard(token).await?;
        let target = match self.resolve_active(token).await? {
            Some(t) => t,
            None => return Ok(ActOutcome::Refused(ActRefusal::WindowNotFound)),
        };
        let before = match sensitive_filter(self, &target, token).await? {
            Ok(w) => w,
            Err(outcome) => return Ok(outcome),
        };
        let before_text = words_text(&before);
        let bx = match locate_unique(&before, text) {
            Locate::Found(b) => b,
            Locate::NotFound => return Ok(ActOutcome::Refused(ActRefusal::NoMatch)),
            Locate::Ambiguous => return Ok(ActOutcome::Refused(ActRefusal::Ambiguous)),
        };
        let (x, y) = map_center(target.origin, target.scale, bx)?;
        self.check_guard(token).await?;
        match self.click_at(x, y, token).await {
            Ok(()) => {}
            Err(e) if is_control_refusal(&e) => return Err(e),
            Err(_) => return Ok(ActOutcome::Refused(ActRefusal::Unavailable)),
        }
        let after = after_text(self, &target, token).await;
        Ok(ActOutcome::Done(verify_change(
            &before_text,
            after.as_deref(),
        )))
    }

    async fn fill_field(
        &self,
        field: &str,
        value: &str,
        token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError> {
        if !valid_label(field) || !valid_text(value) {
            return Err(HandsError::Failed("campo ou valor inválido".into()));
        }
        self.check_guard(token).await?;
        let target = match self.resolve_active(token).await? {
            Some(t) => t,
            None => return Ok(ActOutcome::Refused(ActRefusal::WindowNotFound)),
        };
        let before = match sensitive_filter(self, &target, token).await? {
            Ok(w) => w,
            Err(outcome) => return Ok(outcome),
        };
        let before_text = words_text(&before);
        let bx = match locate_field(&before, field) {
            Locate::Found(b) => b,
            Locate::NotFound => return Ok(ActOutcome::Refused(ActRefusal::NoMatch)),
            Locate::Ambiguous => return Ok(ActOutcome::Refused(ActRefusal::Ambiguous)),
        };
        let (x, y) = map_center(target.origin, target.scale, bx)?;
        self.check_guard(token).await?;
        match self.click_at(x, y, token).await {
            Ok(()) => {}
            Err(e) if is_control_refusal(&e) => return Err(e),
            Err(_) => return Ok(ActOutcome::Refused(ActRefusal::Unavailable)),
        }
        self.check_guard(token).await?;
        if let Err(e) = self.shortcut(Shortcut::SelectAll, token).await {
            if is_control_refusal(&e) {
                return Err(e);
            }
            return Err(e);
        }
        self.check_guard(token).await?;
        self.type_stdin(value, token).await?;
        let after = after_text(self, &target, token).await;
        Ok(ActOutcome::Done(verify_presence(
            &before_text,
            after.as_deref(),
            value,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_sensiveis_reconhecem_minusculas_e_desktop() {
        for c in [
            "KeePassXC",
            "bitwarden.desktop",
            "1Password",
            "keepassxc.desktop",
            "seahorse",
            "nubank",
        ] {
            assert!(sensitive_class(c), "{c}");
        }
        for c in ["firefox", "foot", "kitty", "code", "Omarchy"] {
            assert!(!sensitive_class(c), "{c}");
        }
    }

    #[test]
    fn termos_casam_sem_caixa_acento_e_sem_eco() {
        for t in [
            "Digite sua SENHA",
            "Cartão de crédito",
            "card number 1234",
            "CVV: 123",
            "código de segurança",
            "PIX copia e cola",
            "Pagamento aprovado",
            "Iban",
            "Checkout",
        ] {
            assert!(sensitive_text(t), "{t}");
        }
        for t in ["echo oi", "relatório do dia", "terminal", "agenda"] {
            assert!(!sensitive_text(t), "{t}");
        }
        // Não casa por dentro de outra palavra.
        assert!(!sensitive_text("banconote pixote"));
    }

    #[test]
    fn ocr_vazio_ou_classe_sensivel_recusa_fechado() {
        assert!(refuses(Some("keepassxc"), "qualquer"));
        assert!(refuses(None, "   "));
        assert!(refuses(None, "senha"));
        assert!(!refuses(Some("firefox"), "relatório"));
    }
    use crate::guard::ScreenBlocked;
    use omasky_testutil::fake_bin;
    use serde_json::json;
    use std::sync::Arc;

    struct Allow;
    #[async_trait]
    impl ScreenGuard for Allow {
        async fn check(&self, _token: &CancellationToken) -> Result<(), ScreenBlocked> {
            Ok(())
        }
    }

    struct Block;
    #[async_trait]
    impl ScreenGuard for Block {
        async fn check(&self, _token: &CancellationToken) -> Result<(), ScreenBlocked> {
            Err(ScreenBlocked::Locked)
        }
    }

    fn tsv_word(
        block: u32,
        line: u32,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
        text: &str,
    ) -> String {
        format!("5\t1\t{block}\t1\t{line}\t1\t{left}\t{top}\t{width}\t{height}\t95\t{text}")
    }

    fn tsv(words: &[(u32, u32, i32, i32, i32, i32, &str)]) -> String {
        let header = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext";
        let mut out = header.to_string();
        for (b, l, left, top, w, h, t) in words {
            out.push('\n');
            out.push_str(&tsv_word(*b, *l, *left, *top, *w, *h, t));
        }
        out
    }

    const MON: &str = r#"[{"id":0,"name":"eDP-1","x":0,"y":0,"width":3840,"height":2160,"scale":2.0,"transform":0,"disabled":false,"dpmsStatus":true,"activeWorkspace":{"id":1,"name":"1"},"specialWorkspace":{"id":0,"name":""}}]"#;

    struct Rig {
        act: SystemAct,
    }

    fn rig(
        p: &Path,
        guard: Arc<dyn ScreenGuard>,
        before: &str,
        after: &str,
        active: &str,
        clients: &str,
    ) -> Rig {
        std::fs::write(p.join("before.tsv"), before).unwrap();
        std::fs::write(p.join("after.tsv"), after).unwrap();
        std::fs::write(p.join("active.json"), active).unwrap();
        std::fs::write(p.join("clients.json"), clients).unwrap();
        let hypr = fake_bin(
            p,
            "hyprctl",
            &format!(
                "if [ \"$1\" = \"-j\" ]; then\n  case \"$2\" in\n    monitors) cat {0}/mon.json;;\n    activewindow) cat {0}/active.json;;\n    clients) cat {0}/clients.json;;\n    *) exit 1;;\n  esac\nelse\n  echo \"$*\" >> {0}/dispatch.log\n  echo ok\nfi",
                p.display()
            ),
        );
        std::fs::write(p.join("mon.json"), MON).unwrap();
        let grim = fake_bin(p, "grim", "printf 'PNG' >&2\necho png");
        let tesseract = fake_bin(
            p,
            "tesseract",
            &format!(
                "cat > /dev/null\nif [ -f {0}/count ]; then cat {0}/after.tsv; else : > {0}/count; cat {0}/before.tsv; fi",
                p.display()
            ),
        );
        let wtype = fake_bin(
            p,
            "wtype",
            &format!(
                "printf '%s\\n' \"$*\" >> {0}/wtype.log\nif [ \"$1\" = \"-\" ]; then cat > {0}/stdin.log; fi",
                p.display()
            ),
        );
        let ydotool = fake_bin(
            p,
            "ydotool",
            &format!("printf '%s\\n' \"$*\" >> {}/ydotool.log", p.display()),
        );
        let act = SystemAct {
            wtype,
            ydotool,
            hyprctl: hypr,
            grim,
            tesseract,
            guard,
            timeout: Duration::from_secs(3),
            max_png: 32 * 1024 * 1024,
            restore_budget: Duration::from_secs(1),
        };
        Rig { act }
    }

    fn active_json(class: &str) -> String {
        json!({"address":"0x111","class":class,"at":[100,50],"size":[800,600],"monitor":0,"workspace":{"id":1}}).to_string()
    }

    fn no_clients() -> &'static str {
        "[]"
    }

    // T4 (CA2/A1/A2)
    #[test]
    fn type_text_e_shortcut_argv_exatos() {
        assert_eq!(type_text_argv(), ["wtype", "-"]);
        let esperado = [
            (Shortcut::Save, "ctrl s"),
            (Shortcut::Undo, "ctrl z"),
            (Shortcut::Redo, "ctrl shift z"),
            (Shortcut::Copy, "ctrl c"),
            (Shortcut::Paste, "ctrl v"),
            (Shortcut::SelectAll, "ctrl a"),
            (Shortcut::Cut, "ctrl x"),
        ];
        for (s, keys) in esperado {
            let mut argv = vec!["wtype".to_string()];
            for k in keys.split_whitespace() {
                argv.push(if k == "ctrl" || k == "shift" || k == "alt" {
                    "-M".into()
                } else {
                    k.into()
                });
            }
            // Reconstrói pelo formato esperado: -M ctrl [-M shift] -k tecla.
            let parts: Vec<&str> = keys.split_whitespace().collect();
            let mut want = vec!["wtype".to_string()];
            for p in &parts[..parts.len() - 1] {
                want.push("-M".into());
                want.push((*p).into());
            }
            want.push("-k".into());
            want.push(parts[parts.len() - 1].into());
            assert_eq!(shortcut_argv(s), want, "{s:?}");
            assert_eq!(shortcut_argv(s)[0], "wtype");
            assert!(shortcut_argv(s).iter().all(|a| !a.contains(';')));
            let _ = argv;
        }
        for bad in ["", "   ", &"a".repeat(501), "a\0b", "a\u{1b}b"] {
            assert!(!valid_text(bad), "{bad:?}");
        }
        assert!(valid_text("olá\nmundo\tok"));
        assert!(move_argv(0, 32767).is_ok());
        assert!(move_argv(-1, 0).is_err());
        assert!(move_argv(0, 32768).is_err());
        assert_eq!(
            move_argv(340, 170).unwrap(),
            ["ydotool", "mousemove", "-a", "-x", "340", "-y", "170"]
        );
        assert_eq!(click_argv(), ["ydotool", "click", "0xC0"]);
    }

    // T5 (CA3/A3/A4)
    #[test]
    fn tsv_parser_localiza_unico_ambiguo_ausente_e_campo() {
        let raw = tsv(&[
            (1, 1, 10, 10, 40, 20, "Nome"),
            (1, 1, 100, 10, 30, 20, "Campo"),
            (1, 2, 10, 80, 50, 20, "Enviar"),
        ]);
        let words = parse_tsv(&raw);
        assert_eq!(words.len(), 3);
        assert_eq!(words[0].text, "Nome");
        assert!(locate_unique(&words, "enviar").is_found());
        assert!(locate_unique(&words, "Enviar").is_found());
        assert_eq!(locate_unique(&words, "Ausente"), Locate::NotFound);
        let two = parse_tsv(&tsv(&[
            (1, 1, 10, 10, 40, 20, "Enviar"),
            (1, 2, 10, 80, 40, 20, "Enviar"),
        ]));
        assert_eq!(locate_unique(&two, "Enviar"), Locate::Ambiguous);
        assert!(matches!(locate_field(&words, "Nome"), Locate::Found(_)));
        let only_label = parse_tsv(&tsv(&[(1, 1, 10, 10, 40, 20, "Nome")]));
        assert_eq!(locate_field(&only_label, "Nome"), Locate::NotFound);
        let two_labels = parse_tsv(&tsv(&[
            (1, 1, 10, 10, 40, 20, "Nome"),
            (1, 2, 10, 80, 40, 20, "Nome"),
            (1, 2, 100, 80, 30, 20, "Campo"),
        ]));
        assert_eq!(locate_field(&two_labels, "Nome"), Locate::Ambiguous);
        // Matching sem caixa/acento: "ação" casa "AÇÃO".
        let acento = parse_tsv(&tsv(&[(1, 1, 10, 10, 40, 20, "AÇÃO")]));
        assert!(locate_unique(&acento, "ação").is_found());
        // Cabeçalho e linhas ruins são ignorados.
        assert!(parse_tsv("level\tpage_num\nlixo\ntexto\t1").is_empty());
    }

    #[test]
    fn centro_com_escala_e_origem_converte_coordenadas() {
        let b = OcrBox {
            left: 100,
            top: 50,
            width: 40,
            height: 20,
        };
        assert_eq!(map_center((100, 50), 1.0, b).unwrap(), (220, 110));
        assert_eq!(map_center((100, 50), 2.0, b).unwrap(), (340, 170));
        let out = OcrBox {
            left: 40000,
            top: 0,
            width: 40,
            height: 20,
        };
        assert!(map_center((0, 0), 1.0, out).is_err());
        assert!(map_center((0, 0), 0.0, b).is_err());
    }

    // T6 (CA4/A6)
    #[test]
    fn releitura_sem_texto_na_saida() {
        assert_eq!(verify_presence("antes", Some("antes ola mundo"), "olá mundo"), Verify::Confirmed);
        assert_eq!(verify_presence("antes", Some("antes"), "olá mundo"), Verify::NoChange);
        assert_eq!(verify_presence("antes", Some("outra coisa"), "olá mundo"), Verify::Unverified);
        assert_eq!(verify_presence("antes", None, "olá mundo"), Verify::Unverified);
        assert_eq!(verify_change("a", Some("b")), Verify::Confirmed);
        assert_eq!(verify_change("a", Some("a")), Verify::NoChange);
        assert_eq!(verify_change("a", None), Verify::Unverified);
    }

    // T4 (CA2/A1): digitar na janela ativa, stdin, sem echo em erro
    #[tokio::test]
    async fn type_text_usa_stdin_e_verifica_por_ocr() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let before = tsv(&[(1, 1, 10, 10, 50, 20, "Pronto")]);
        let after = tsv(&[
            (1, 1, 10, 10, 50, 20, "Pronto"),
            (1, 2, 10, 50, 40, 20, "olá"),
            (1, 2, 60, 50, 50, 20, "mundo"),
        ]);
        let r = rig(p, Arc::new(Allow), &before, &after, &active_json("firefox"), no_clients());
        let out = r
            .act
            .type_text("olá mundo", None, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, ActOutcome::Done(Verify::Confirmed));
        assert_eq!(std::fs::read_to_string(p.join("wtype.log")).unwrap(), "-\n");
        assert_eq!(std::fs::read_to_string(p.join("stdin.log")).unwrap(), "olá mundo");
    }

    #[tokio::test]
    async fn type_text_recusa_sensivel_e_guarda_sem_executar() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let before = tsv(&[(1, 1, 10, 10, 50, 20, "Senha")]);
        let after = before.clone();
        let r = rig(p, Arc::new(Allow), &before, &after, &active_json("firefox"), no_clients());
        let out = r
            .act
            .type_text("segredo", None, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, ActOutcome::Refused(ActRefusal::Sensitive));
        assert!(!p.join("wtype.log").exists());

        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = rig(p, Arc::new(Block), &before, &after, &active_json("firefox"), no_clients());
        let e = r
            .act
            .type_text("oi", None, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Blocked(ScreenBlocked::Locked)));
        assert!(!p.join("wtype.log").exists());
        assert!(!p.join("count").exists());

        // Classe de gerenciador de senha recusa fechado.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = rig(
            p,
            Arc::new(Allow),
            &tsv(&[(1, 1, 10, 10, 50, 20, "Ok")]),
            &tsv(&[(1, 1, 10, 10, 50, 20, "Ok")]),
            &active_json("KeePassXC"),
            no_clients(),
        );
        let out = r
            .act
            .type_text("oi", None, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, ActOutcome::Refused(ActRefusal::Sensitive));
    }

    #[tokio::test]
    async fn alias_visivel_foca_executa_e_restaura_foco() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let clients = json!([{
            "address":"0x222","class":"firefox","at":[100,50],"size":[800,600],
            "monitor":0,"workspace":{"id":1},"mapped":true,"hidden":false,"focusHistoryID":1
        }])
        .to_string();
        let before = tsv(&[(1, 1, 10, 10, 50, 20, "Pronto")]);
        let after = tsv(&[(1, 1, 10, 10, 50, 20, "oi")]);
        let r = rig(p, Arc::new(Allow), &before, &after, &active_json("foot"), &clients);
        let out = r
            .act
            .type_text("oi", Some(WindowAlias::Browser), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, ActOutcome::Done(Verify::Confirmed));
        let dispatch = std::fs::read_to_string(p.join("dispatch.log")).unwrap();
        let lines: Vec<&str> = dispatch.lines().collect();
        assert_eq!(lines.len(), 2, "{dispatch}");
        assert!(lines[0].contains(r#"hl.dsp.focus({ window = "address:0x222" })"#));
        assert!(lines[1].contains(r#"hl.dsp.focus({ window = "address:0x111" })"#));
        assert_eq!(std::fs::read_to_string(p.join("wtype.log")).unwrap(), "-\n");
        assert!(!dispatch.contains("move") && !dispatch.contains("workspace"));
    }

    #[tokio::test]
    async fn alias_em_outro_workspace_recusa_sem_disparar() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let clients = json!([{
            "address":"0x222","class":"firefox","at":[100,50],"size":[800,600],
            "monitor":0,"workspace":{"id":4},"mapped":true,"hidden":false,"focusHistoryID":1
        }])
        .to_string();
        let before = tsv(&[(1, 1, 10, 10, 50, 20, "Pronto")]);
        let r = rig(
            p,
            Arc::new(Allow),
            &before,
            &before,
            &active_json("foot"),
            &clients,
        );
        let out = r
            .act
            .type_text("oi", Some(WindowAlias::Browser), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, ActOutcome::Refused(ActRefusal::WindowOtherWorkspace));
        assert!(!p.join("dispatch.log").exists());
        assert!(!p.join("wtype.log").exists());
    }

    #[tokio::test]
    async fn atalho_envia_argv_fixo_e_compara_ocr() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let before = tsv(&[(1, 1, 10, 10, 50, 20, "antes")]);
        let after = tsv(&[(1, 1, 10, 10, 50, 20, "depois")]);
        let r = rig(p, Arc::new(Allow), &before, &after, &active_json("firefox"), no_clients());
        let out = r
            .act
            .send_shortcut(Shortcut::Save, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, ActOutcome::Done(Verify::Confirmed));
        assert_eq!(
            std::fs::read_to_string(p.join("wtype.log")).unwrap(),
            "-M ctrl -k s\n"
        );
        // Sem mudança visível -> NoChange.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = rig(p, Arc::new(Allow), &before, &before, &active_json("firefox"), no_clients());
        let out = r
            .act
            .send_shortcut(Shortcut::Undo, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, ActOutcome::Done(Verify::NoChange));
    }

    #[tokio::test]
    async fn click_text_usa_ydotool_uma_vez_e_coordenadas_certas() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        // centro (120,60) px; origem (100,50), escala 2 => (340,170)
        let before = tsv(&[(1, 1, 100, 50, 40, 20, "Enviar")]);
        let after = tsv(&[(1, 1, 10, 10, 50, 20, "Enviado")]);
        let r = rig(p, Arc::new(Allow), &before, &after, &active_json("firefox"), no_clients());
        let out = r
            .act
            .click_text("Enviar", &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, ActOutcome::Done(Verify::Confirmed));
        let log = std::fs::read_to_string(p.join("ydotool.log")).unwrap();
        assert_eq!(log, "mousemove -a -x 340 -y 170\nclick 0xC0\n");

        // Duas ocorrências: recusa e zero clique.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let two = tsv(&[
            (1, 1, 10, 10, 40, 20, "Enviar"),
            (1, 2, 10, 80, 40, 20, "Enviar"),
        ]);
        let r = rig(p, Arc::new(Allow), &two, &two, &active_json("firefox"), no_clients());
        let out = r
            .act
            .click_text("Enviar", &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, ActOutcome::Refused(ActRefusal::Ambiguous));
        assert!(!p.join("ydotool.log").exists());

        // ydotool ausente => recusa fixa (sem pânico/eco).
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = rig(
            p,
            Arc::new(Allow),
            &tsv(&[(1, 1, 10, 10, 40, 20, "Enviar")]),
            &tsv(&[(1, 1, 10, 10, 40, 20, "Enviar")]),
            &active_json("firefox"),
            no_clients(),
        );
        r.act.ydotool = p.join("nao-existe");
        let out = r
            .act
            .click_text("Enviar", &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, ActOutcome::Refused(ActRefusal::Unavailable));
    }

    #[tokio::test]
    async fn fill_field_clica_campo_ctrl_a_digita_e_confere() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let before = tsv(&[
            (1, 1, 10, 10, 40, 20, "Nome"),
            (1, 1, 100, 10, 30, 20, "Campo"),
        ]);
        let after = tsv(&[
            (1, 1, 10, 10, 40, 20, "Nome"),
            (1, 1, 100, 10, 30, 20, "Ana"),
        ]);
        let r = rig(p, Arc::new(Allow), &before, &after, &active_json("firefox"), no_clients());
        let out = r
            .act
            .fill_field("Nome", "Ana", &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, ActOutcome::Done(Verify::Confirmed));
        // centro do campo (115,20) px; origem (100,50), escala 2 => (330,90)
        let ylog = std::fs::read_to_string(p.join("ydotool.log")).unwrap();
        assert_eq!(ylog, "mousemove -a -x 330 -y 90\nclick 0xC0\n");
        let wlog = std::fs::read_to_string(p.join("wtype.log")).unwrap();
        assert_eq!(wlog, "-M ctrl -k a\n-\n");
        assert_eq!(std::fs::read_to_string(p.join("stdin.log")).unwrap(), "Ana");

        // Rótulo de senha recusa fechado sem clicar.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let before = tsv(&[
            (1, 1, 10, 10, 40, 20, "Senha"),
            (1, 1, 100, 10, 30, 20, "Campo"),
        ]);
        let r = rig(p, Arc::new(Allow), &before, &before, &active_json("firefox"), no_clients());
        let out = r
            .act
            .fill_field("Senha", "x", &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, ActOutcome::Refused(ActRefusal::Sensitive));
        assert!(!p.join("ydotool.log").exists());
        assert!(!p.join("wtype.log").exists());
    }

    #[tokio::test]
    async fn erro_do_wtype_e_fixo_sem_vazar_texto() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let before = tsv(&[(1, 1, 10, 10, 50, 20, "Ok")]);
        let after = before.clone();
        let mut r = rig(
            p,
            Arc::new(Allow),
            &before,
            &after,
            &active_json("firefox"),
            no_clients(),
        );
        r.act.wtype = fake_bin(p, "wtype", "echo 'SEGREDO_XYZ' >&2\nexit 1");
        let e = r
            .act
            .type_text("SEGREDO_XYZ", None, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(!e.to_string().contains("SEGREDO_XYZ"), "{e}");
    }

}
