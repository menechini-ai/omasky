//! O daemon: coordena voz, intents, política e execução, e atende o socket Unix.
//!
//! Cada pedido (ouvir, enviar texto, falar) abre um "turno" com um token de cancelamento.
//! Só o turno atual muda o estado; um turno cancelado nunca mexe nele (sem corrida com o
//! turno novo que o substituiu).

use std::collections::BTreeMap;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::autonomy::{self, Autonomy};
use crate::config::{self, Config};
use crate::desktop::{
    action_failed, announce, cmd_from_tool, confirmation_question, needs_confirmation, op_to_cmd,
    open_url_failed, risk_of, search_failed,
};
use crate::modes;
use crate::notes::{NoteOutcome, Notes, NotesError};
use crate::overlay::OverlayHost;
use crate::protocol::{Event, MAX_LINE, MAX_TEXT, PendingField, Request, Response};
use crate::state::{Mode, State, StateMachine};
use crate::step::Step;
use crate::task_service::{StartError, TaskService};
use crate::tasks::TaskSet;
use crate::tasks::text::{self as task_text, Outcome};
use crate::vision::{self, GrantTarget, ScreenGrant};
use omasky_brain::ORCHESTRATOR;
use omasky_brain::runner::{RunError, Runner, ToolEffect};
use omasky_ears::{EarsError, Stt};
use omasky_hands::Executor;
use omasky_hands::HandsError;
use omasky_hands::act::{
    Act, ActOutcome, UnavailableAct, valid_click_text, valid_label,
    valid_text as valid_act_text,
};
use omasky_hands::bar::{BarSurface, NoBar};
use omasky_hands::hypr::{Cycle, Desktop, HyprCmd, Unavailable};
use omasky_hands::screen::CaptureRoute;
use omasky_hands::screen::{Screen, UnavailableScreen, WindowProbe};
use omasky_hands::tmux::{SendVerified, Tmux, UnavailableTmux, valid_target, valid_text};
use omasky_intents::{
    Action, Answer, AutonomySwitch, DesktopOp, FolderKey, Intent, Intents, Lang, ModeSwitch,
    Origin, ScreenTarget, SearchScope, Shortcut, WindowAlias, confirmation, valid_task_id,
};
use omasky_mouth::{MouthError, Tts};
use omasky_policy::registry::Risk;
use omasky_policy::{Decision, Policy};

/// Origem dos pedidos que vêm de intents locais (os de agente levam o id do agente).
const INTENT_SOURCE: &str = "intent";

/// Agente que lê a tela e a ferramenta que ele usa.
const VISION: &str = "vision";
const READ_SCREEN: &str = "read_screen";
const READ_WINDOW: &str = "read_window";
const LIST_DIRECTORY: &str = "list_directory";
const LIST_FOLDER: &str = "list_folder";
const READ_WORKSPACE: &str = "read_workspace";
const READ_WORKSPACE_REVEAL: &str = "read_workspace_reveal";
const READ_TMUX: &str = "read_tmux";
const READ_PAGE_TEXT: &str = "read_page_text";
const TMUX_SEND: &str = "tmux_send";
const TYPE_TEXT: &str = "type_text";
const SEND_SHORTCUT: &str = "send_shortcut";
const CLICK_TEXT: &str = "click_text";
const FILL_FIELD: &str = "fill_field";
const ACT_TIMEOUT: Duration = Duration::from_secs(15);
/// Tempo entre sondas da barra escondida, prazo total e pausa antes de agir/capturar.
const BAR_HIDE_POLL: Duration = Duration::from_millis(50);
const BAR_HIDE_TIMEOUT: Duration = Duration::from_secs(1);
const BAR_HIDE_SETTLE: Duration = Duration::from_millis(300);

/// Ferramenta do agente `tasks` e origem dos pedidos do CLI.
const RUN_TASK: &str = "run_task";
const WEB_SEARCH: &str = "web_search";
const OPEN_URL: &str = "open_url";
const CLI_SOURCE: &str = "cli";

/// Erro de `SetOverlay on` sem a permissão `[overlay] enabled`.
const OVERLAY_DISABLED: &str = "overlay desligado; ative [overlay] enabled = true no config.toml";

/// Recusa de `BarSend` fora do modo normal (no mesmo lock que abre o turno).
const BAR_NORMAL_ONLY: &str = "barra só funciona no modo normal";

/// Fala fixa quando o agente raiz passa do limite de ferramentas ou do tempo do turno.
fn agent_limit_text(lang: Lang, timed_out: bool) -> &'static str {
    match (lang, timed_out) {
        (Lang::PtBr, false) => {
            "Não consegui concluir esse pedido porque ele passou do limite de ferramentas. Tente pedir de forma mais direta."
        }
        (Lang::PtBr, true) => {
            "Não consegui concluir esse pedido porque ele demorou demais. Tente pedir de forma mais direta."
        }
        (Lang::EnUs, false) => {
            "I couldn't finish that request because it hit the tool limit. Try asking more directly."
        }
        (Lang::EnUs, true) => {
            "I couldn't finish that request because it took too long. Try asking more directly."
        }
    }
}

/// Tempo para o usuário responder ao pedido de confirmação.
const CONFIRM_TTL: Duration = Duration::from_secs(10);

struct Turn {
    id: u64,
    token: CancellationToken,
    session: Option<u64>,
}

/// Leitura de workspace decidida pelo `probe`: o que o grant libera e se, no fim, vem a pergunta
/// do `reveal` (`Some(remote)`: o workspace não estava visível).
#[derive(Clone, Copy)]
struct WorkspacePlan {
    grant: GrantTarget,
    reveal: Option<bool>,
}

/// Ação do Grupo A pedida por intent ou agente, sempre confirmada antes de executar.
enum ActCall {
    TypeText {
        text: String,
        alias: Option<WindowAlias>,
    },
    Shortcut(Shortcut),
    ClickText(String),
    FillField {
        field: String,
        value: String,
    },
}

impl ActCall {
    fn tool(&self) -> &'static str {
        match self {
            Self::TypeText { .. } => TYPE_TEXT,
            Self::Shortcut(_) => SEND_SHORTCUT,
            Self::ClickText(_) => CLICK_TEXT,
            Self::FillField { .. } => FILL_FIELD,
        }
    }

    fn step(&self) -> Step {
        match self {
            Self::TypeText { .. } => Step::type_text(),
            Self::Shortcut(_) => Step::send_shortcut(),
            Self::ClickText(_) => Step::click_text(),
            Self::FillField { .. } => Step::fill_field(),
        }
    }

    fn alias(&self) -> Option<WindowAlias> {
        match self {
            Self::TypeText { alias, .. } => *alias,
            _ => None,
        }
    }
}

/// O que um pedido de confirmação executa depois do "sim".
enum PendingKind {
    Hypr(HyprCmd),
    ReadScreen(ScreenTarget),
    /// Leitura passiva do workspace (provider remoto: o "sim" vem antes de qualquer envio).
    ReadWorkspace(WorkspacePlan),
    /// Leitura da janela visível do alias (provider remoto: o "sim" vem antes da captura).
    ReadWindow(WindowAlias),
    /// Listagem da pasta (provider remoto: o "sim" vem antes de qualquer listagem).
    ListFolder(FolderKey),
    /// Leitura do painel do tmux (provider remoto: o "sim" vem antes da captura).
    ReadTmux,
    /// Leitura da seleção primária (provider remoto: o "sim" vem antes da leitura).
    ReadPage,
    /// Envio ao tmux pedido por agente (Dangerous): o "sim" vem antes de executar.
    TmuxSend {
        target: Option<String>,
        text: String,
    },
    /// Ação nos apps (Dangerous): o "sim" vem antes de executar.
    Act(ActCall),
    /// Ir ao workspace não visível, ler e voltar (Dangerous, uso único).
    RevealWorkspace {
        ws: u8,
        remote: bool,
        route: CaptureRoute,
    },
    /// Tarefa do `tasks.toml`; os parâmetros já foram validados contra as regexes.
    Task {
        id: String,
        params: BTreeMap<String, String>,
    },
}

impl PendingKind {
    fn risk(&self) -> &'static str {
        match self {
            Self::Hypr(cmd) => risk_name(cmd),
            Self::ReadScreen(_)
            | Self::ReadWorkspace(_)
            | Self::ReadWindow(_)
            | Self::ListFolder(_)
            | Self::ReadTmux
            | Self::ReadPage => "read",
            Self::RevealWorkspace { .. } | Self::TmuxSend { .. } | Self::Act(_) => "dangerous",
            Self::Task { .. } => "write",
        }
    }

    /// Campos do pedido para a resposta `pending` (nunca vão a evento nem log).
    fn fields(&self) -> Vec<PendingField> {
        fn field(key: &str, value: impl Into<String>) -> PendingField {
            PendingField {
                key: key.to_string(),
                value: value.into(),
            }
        }
        match self {
            Self::Act(ActCall::TypeText { text, alias }) => vec![
                field("text", text.clone()),
                field(
                    "alias",
                    alias.map(alias_name).unwrap_or("active_window"),
                ),
            ],
            Self::Act(ActCall::Shortcut(shortcut)) => {
                vec![field("shortcut", shortcut.as_str())]
            }
            Self::Act(ActCall::ClickText(text)) => vec![field("text", text.clone())],
            Self::Act(ActCall::FillField { field: name, value }) => {
                vec![field("field", name.clone()), field("value", value.clone())]
            }
            Self::TmuxSend { target, text } => {
                let mut out = Vec::with_capacity(2);
                if let Some(target) = target {
                    out.push(field("target", target.clone()));
                }
                out.push(field("text", text.clone()));
                out
            }
            Self::Task { id, params } => {
                let mut out = Vec::with_capacity(1 + params.len());
                out.push(field("task", id.clone()));
                for (key, value) in params {
                    out.push(field(key, value.clone()));
                }
                out
            }
            Self::ReadWorkspace(plan) => match plan.grant {
                GrantTarget::Workspace(ws, _) | GrantTarget::WorkspaceList(ws) => {
                    vec![field("workspace", ws.to_string())]
                }
                _ => Vec::new(),
            },
            Self::RevealWorkspace { ws, .. } => vec![field("workspace", ws.to_string())],
            Self::ListFolder(key) => vec![field("folder", folder_key_name(*key))],
            Self::Hypr(_)
            | Self::ReadScreen(_)
            | Self::ReadWindow(_)
            | Self::ReadTmux
            | Self::ReadPage => Vec::new(),
        }
    }
}

/// Pedido de confirmação pendente: um por vez, de uso único (`take()` sob o mutex).
struct Pending {
    id: u64,
    kind: PendingKind,
    /// Nome da intent ou da ferramenta (vai ao evento e ao anúncio; nunca argumentos).
    name: String,
    /// `intent` ou o id do agente que pediu.
    source: String,
    lang: Lang,
    /// Cancela o temporizador do TTL quando o pedido é resolvido.
    ttl: CancellationToken,
    /// Instante em que o TTL vence.
    expires_at: Instant,
}

struct Inner {
    machine: StateMachine,
    turn: Option<Turn>,
    pending: Option<Pending>,
    mode: Mode,
    autonomy: Autonomy,
}

/// Dados de um pedido de confirmação antes de ele ter id.
struct PendingSpec {
    kind: PendingKind,
    name: String,
    source: String,
    lang: Lang,
}

fn risk_name(cmd: &HyprCmd) -> &'static str {
    match risk_of(cmd) {
        Risk::Read => "read",
        Risk::Write => "write",
        Risk::Dangerous => "dangerous",
    }
}

/// Nome de auditoria da leitura de workspace (sem título, texto nem classe).
fn workspace_name(ws: u8) -> String {
    format!("{READ_WORKSPACE}:{ws}")
}

fn alias_name(alias: WindowAlias) -> &'static str {
    match alias {
        WindowAlias::Browser => "browser",
        WindowAlias::Terminal => "terminal",
        WindowAlias::Editor => "editor",
    }
}

/// Nome de auditoria da leitura de janela: só o alias, nunca classe nem título.
fn window_audit_name(alias: WindowAlias) -> String {
    format!("{READ_WINDOW}:{}", alias_name(alias))
}

/// Nome de auditoria de uma ação: só a ferramenta fixa e, no máximo, o alias.
fn act_audit_name(tool: &str, alias: Option<WindowAlias>) -> String {
    match alias {
        Some(a) => format!("{tool}:{}", alias_name(a)),
        None => tool.to_string(),
    }
}

/// Nome de auditoria da listagem: só a chave, nunca caminho nem nome de item.
fn folder_key_name(key: FolderKey) -> &'static str {
    match key {
        FolderKey::Downloads => "downloads",
        FolderKey::Documents => "documents",
        FolderKey::Desktop => "desktop",
        FolderKey::Pictures => "pictures",
    }
}

fn folder_audit_name(key: FolderKey) -> String {
    format!("{LIST_FOLDER}:{}", folder_key_name(key))
}

fn reveal_name(ws: u8) -> String {
    format!("{READ_WORKSPACE_REVEAL}:{ws}")
}

/// Valida os argumentos de `tmux_send` para o pedido de confirmação (sem ecoar valores).
fn tmux_send_args(args: &serde_json::Value) -> Result<(Option<String>, String), String> {
    let obj = args
        .as_object()
        .ok_or_else(|| "argumentos inválidos".to_string())?;
    if obj.keys().any(|k| k != "target" && k != "text") {
        return Err("argumento inesperado".to_string());
    }
    let target = match obj.get("target") {
        None => None,
        Some(v) => {
            let t = v.as_str().ok_or_else(|| "alvo inválido".to_string())?;
            if !valid_target(t) {
                return Err("alvo inválido".to_string());
            }
            Some(t.to_string())
        }
    };
    let text = obj
        .get("text")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "texto inválido".to_string())?;
    if !valid_text(text) {
        return Err("texto inválido".to_string());
    }
    Ok((target, text.to_string()))
}

/// Argumentos de `type_text` para o pedido de confirmação (sem ecoar o texto).
fn type_text_args(args: &serde_json::Value) -> Result<(String, Option<WindowAlias>), String> {
    let obj = args
        .as_object()
        .ok_or_else(|| "argumentos inválidos".to_string())?;
    if obj.keys().any(|k| k != "text" && k != "alias") {
        return Err("argumento inesperado".to_string());
    }
    let text = obj
        .get("text")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "texto inválido".to_string())?;
    if !valid_act_text(text) {
        return Err("texto inválido".to_string());
    }
    let alias = match obj.get("alias") {
        None => None,
        Some(v) => Some(match v.as_str() {
            Some("browser") => WindowAlias::Browser,
            Some("terminal") => WindowAlias::Terminal,
            Some("editor") => WindowAlias::Editor,
            _ => return Err("alias inválido".to_string()),
        }),
    };
    Ok((text.to_string(), alias))
}

fn shortcut_args(args: &serde_json::Value) -> Result<Shortcut, String> {
    let obj = args
        .as_object()
        .ok_or_else(|| "argumentos inválidos".to_string())?;
    if obj.keys().any(|k| k != "shortcut") {
        return Err("argumento inesperado".to_string());
    }
    obj.get("shortcut")
        .and_then(serde_json::Value::as_str)
        .and_then(Shortcut::parse)
        .ok_or_else(|| "atalho inválido".to_string())
}

fn click_text_args(args: &serde_json::Value) -> Result<String, String> {
    let obj = args
        .as_object()
        .ok_or_else(|| "argumentos inválidos".to_string())?;
    if obj.keys().any(|k| k != "text") {
        return Err("argumento inesperado".to_string());
    }
    let text = obj
        .get("text")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "texto inválido".to_string())?;
    if !valid_click_text(text) {
        return Err("texto inválido".to_string());
    }
    Ok(text.to_string())
}

fn fill_field_args(args: &serde_json::Value) -> Result<(String, String), String> {
    let obj = args
        .as_object()
        .ok_or_else(|| "argumentos inválidos".to_string())?;
    if obj.keys().any(|k| k != "field" && k != "value") {
        return Err("argumento inesperado".to_string());
    }
    let field = obj
        .get("field")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "campo inválido".to_string())?;
    let value = obj
        .get("value")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "valor inválido".to_string())?;
    if !valid_label(field) || !valid_act_text(value) {
        return Err("campo ou valor inválido".to_string());
    }
    Ok((field.to_string(), value.to_string()))
}

/// Ferramenta que o modelo chama, nome e risco de auditoria de cada leitura.
fn read_audit(grant: GrantTarget) -> (&'static str, String, &'static str) {
    match grant {
        GrantTarget::Screen | GrantTarget::ActiveWindow => {
            (READ_SCREEN, READ_SCREEN.to_string(), "read")
        }
        GrantTarget::Workspace(ws, _) | GrantTarget::WorkspaceList(ws) => {
            (READ_WORKSPACE, workspace_name(ws), "read")
        }
        GrantTarget::WorkspaceReveal(ws, _) => (READ_WORKSPACE, reveal_name(ws), "dangerous"),
        GrantTarget::Window(alias) => (READ_SCREEN, window_audit_name(alias), "read"),
        GrantTarget::Folder(key) => (LIST_DIRECTORY, folder_audit_name(key), "read"),
        GrantTarget::Tmux => (READ_TMUX, READ_TMUX.to_string(), "read"),
        GrantTarget::Page => (READ_PAGE_TEXT, READ_PAGE_TEXT.to_string(), "read"),
        GrantTarget::TmuxSend => (TMUX_SEND, TMUX_SEND.to_string(), "dangerous"),
        GrantTarget::TypeText => (TYPE_TEXT, TYPE_TEXT.to_string(), "dangerous"),
        GrantTarget::Shortcut => (SEND_SHORTCUT, SEND_SHORTCUT.to_string(), "dangerous"),
        GrantTarget::ClickText => (CLICK_TEXT, CLICK_TEXT.to_string(), "dangerous"),
        GrantTarget::FillField => (FILL_FIELD, FILL_FIELD.to_string(), "dangerous"),
    }
}

/// Tarefa fixa enviada ao `vision` (nunca a fala do usuário).
fn vision_task(lang: Lang, grant: GrantTarget) -> String {
    match grant {
        GrantTarget::Screen => vision::task(lang, ScreenTarget::Screen).to_string(),
        GrantTarget::ActiveWindow => vision::task(lang, ScreenTarget::ActiveWindow).to_string(),
        GrantTarget::Window(_) => vision::window_task(lang).to_string(),
        // A tarefa da pasta leva o caminho: quem chama usa `vision::folder_task`.
        GrantTarget::Folder(_) => String::new(),
        GrantTarget::Tmux => vision::tmux_task(lang).to_string(),
        GrantTarget::Page => vision::page_task(lang).to_string(),
        GrantTarget::TmuxSend
        | GrantTarget::TypeText
        | GrantTarget::Shortcut
        | GrantTarget::ClickText
        | GrantTarget::FillField => String::new(),
        GrantTarget::Workspace(ws, CaptureRoute::Image)
        | GrantTarget::WorkspaceReveal(ws, CaptureRoute::Image) => {
            vision::workspace_image_task(lang, ws)
        }
        GrantTarget::Workspace(ws, CaptureRoute::Ocr)
        | GrantTarget::WorkspaceList(ws)
        | GrantTarget::WorkspaceReveal(ws, CaptureRoute::Ocr) => vision::workspace_task(lang, ws),
    }
}

/// Nome de auditoria da tarefa (evento `action` e pedido de confirmação).
fn task_name(id: &str) -> String {
    format!("{RUN_TASK}:{id}")
}

/// Resumo derivado do OCR falado antes da pergunta fixa: curto e sem imitar uma pergunta.
fn bounded_summary(text: &str) -> String {
    text.chars()
        .take(MAX_SUMMARY_CHARS)
        .map(|c| if c == '?' { '.' } else { c })
        .collect()
}

const MAX_SUMMARY_CHARS: usize = 200;

fn outcome_status(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Finished => "finished",
        Outcome::Failed => "failed",
        Outcome::Timeout => "timeout",
        Outcome::Cancelled => "cancelled",
        Outcome::OutputLimit => "output_limit",
    }
}

/// `id` e `params` do `run_task` (só strings; o resto já foi barrado pelo host e pelo serviço).
fn task_args(args: &serde_json::Value) -> (String, BTreeMap<String, String>) {
    let id = args
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let params = args
        .get("params")
        .and_then(serde_json::Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default();
    (id.to_string(), params)
}

/// Valor que pode ser falado: `^[A-Za-z0-9_.-]{1,32}$`.
fn speakable(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Pergunta fixa; com parâmetros, só valores seguros são falados.
fn task_question(lang: Lang, id: &str, params: &BTreeMap<String, String>) -> String {
    if params.is_empty() || !valid_task_id(id) {
        return task_text::question(lang, id);
    }
    let details = if params.values().all(|v| speakable(v)) {
        params
            .iter()
            .map(|(k, v)| format!("{k} {v}"))
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        match lang {
            Lang::PtBr => "valores personalizados".to_string(),
            Lang::EnUs => "custom values".to_string(),
        }
    };
    match lang {
        Lang::PtBr => format!("Rodar a tarefa {id} com {details}? Diga sim ou não."),
        Lang::EnUs => format!("Run the task {id} with {details}? Say yes or no."),
    }
}

/// Recusa de `TaskRun` com rede aberta sem `confirmed_network`.
const NETWORK_NOT_CONFIRMED: &str =
    "esta tarefa tem rede aberta; confirme no terminal com `omasky tasks run <id> --yes`";

/// Recusa de `TaskRun` quando o `network` do daemon difere do que o CLI mostrou.
const TASK_CHANGED: &str = "a tarefa mudou desde que você a viu; reinicie o daemon e tente de novo";

/// Frase fixa por motivo de recusa; nunca cita valores nem caminhos.
fn start_error_text(lang: Lang, e: &StartError) -> &'static str {
    match (e, lang) {
        (StartError::Busy, _) => task_text::busy(lang),
        (StartError::Unavailable, _) => task_text::unavailable(lang),
        (StartError::Disabled, _) => task_text::disabled(lang),
        (StartError::AlreadyRunning, Lang::PtBr) => "A tarefa já está rodando.",
        (StartError::AlreadyRunning, Lang::EnUs) => "The task is already running.",
        (StartError::LogDirFull(_), Lang::PtBr) => {
            "O diretório de logs está cheio; apague logs antigos."
        }
        (StartError::LogDirFull(_), Lang::EnUs) => "The logs folder is full; delete old logs.",
        (StartError::Sandbox, Lang::PtBr) => {
            "A tarefa não pôde ser preparada: confira os binds e o diretório de logs."
        }
        (StartError::Sandbox, Lang::EnUs) => {
            "The task could not be prepared: check the binds and the logs folder."
        }
        (StartError::BadParam(_), Lang::PtBr) => "Parâmetro inválido.",
        (StartError::BadParam(_), Lang::EnUs) => "Invalid parameter.",
        (StartError::Unknown, Lang::PtBr) => "Tarefa desconhecida.",
        (StartError::Unknown, Lang::EnUs) => "Unknown task.",
    }
}

/// Nome estável da operação local, igual ao da ferramenta de agente equivalente.
fn op_name(op: DesktopOp) -> &'static str {
    match op {
        DesktopOp::FocusWorkspace(_) => "focus_workspace",
        DesktopOp::MoveWindowToWorkspace(_) => "move_window_to_workspace",
        DesktopOp::CloseWindow => "close_window",
        DesktopOp::ToggleFullscreen => "toggle_fullscreen",
        DesktopOp::ToggleMaximized => "toggle_maximized",
        DesktopOp::ToggleFloating => "toggle_floating",
        DesktopOp::NextWorkspace => "next_workspace",
        DesktopOp::PreviousWorkspace => "previous_workspace",
    }
}

/// Passo fixo de um comando de desktop (nunca carrega título, classe nem endereço de janela).
fn cmd_step(cmd: &HyprCmd) -> Step {
    let op = match cmd {
        HyprCmd::FocusWorkspace(w) => DesktopOp::FocusWorkspace(w.get()),
        HyprCmd::MoveWindowToWorkspace(w) => DesktopOp::MoveWindowToWorkspace(w.get()),
        HyprCmd::SwitchWorkspace(Cycle::Next) => DesktopOp::NextWorkspace,
        HyprCmd::SwitchWorkspace(Cycle::Previous) => DesktopOp::PreviousWorkspace,
        HyprCmd::ToggleFullscreen => DesktopOp::ToggleFullscreen,
        HyprCmd::ToggleMaximized => DesktopOp::ToggleMaximized,
        HyprCmd::ToggleFloating => DesktopOp::ToggleFloating,
        HyprCmd::CloseActiveWindow => DesktopOp::CloseWindow,
        HyprCmd::FocusWindow(_) | HyprCmd::FocusDirection(_) => return Step::command(),
    };
    Step::desktop(&op)
}

/// Passo de uma ferramenta de agente que terminou: leitura e tarefa são sensíveis.
fn tool_step(tool: &str) -> Step {
    match tool {
        READ_SCREEN | READ_WORKSPACE => Step::read_screen(),
        READ_TMUX => Step::read_tmux(),
        READ_PAGE_TEXT => Step::read_page(),
        TMUX_SEND => Step::tmux_send(),
        TYPE_TEXT => Step::type_text(),
        SEND_SHORTCUT => Step::send_shortcut(),
        CLICK_TEXT => Step::click_text(),
        FILL_FIELD => Step::fill_field(),
        RUN_TASK => Step::task(),
        WEB_SEARCH => Step::web_search(),
        OPEN_URL => Step::open_url(),
        _ => Step::tool(tool),
    }
}

/// Identifica o turno que está agindo.
#[derive(Clone)]
struct Ctx {
    id: u64,
    token: CancellationToken,
}

/// Resultado de `set_mode`.
struct Switched {
    /// O modo mudou (mesmo modo: nada acontece).
    changed: bool,
    /// O assistente estava gravando: o chamador cancela o STT depois do `lock`.
    was_listening: bool,
}

/// Frase falada depois da troca por voz; entrar em `meeting` é silencioso.
fn switch_phrase(switch: ModeSwitch, changed: bool, lang: Lang) -> Option<&'static str> {
    if !changed {
        return None;
    }
    match switch {
        ModeSwitch::Meeting => None,
        ModeSwitch::Notes => Some(modes::entered(lang)),
        ModeSwitch::Normal => Some(modes::normal(lang)),
    }
}

/// Fala fixa quando a barra não some da tela a tempo; nunca cita conteúdo.
fn bar_hide_failed(lang: Lang) -> &'static str {
    match lang {
        Lang::PtBr => "Não consegui esconder a barra; nada foi feito.",
        Lang::EnUs => "I couldn't hide the bar; nothing was done.",
    }
}

/// Texto de `GetMode`, `SetMode` e `Status`.
fn mode_text(mode: Mode) -> String {
    format!("modo: {}", mode.as_str())
}

pub struct Daemon {
    cfg: Config,
    intents: Intents,
    user_intents_allowed: bool,
    policy: Policy,
    stt: Arc<dyn Stt>,
    tts: Arc<dyn Tts>,
    exec: Arc<dyn Executor>,
    runner: Option<Arc<Runner>>,
    desktop: Arc<dyn Desktop>,
    tmux: Arc<dyn Tmux>,
    act: Arc<dyn Act>,
    bar_surface: Arc<dyn BarSurface>,
    grant: ScreenGrant,
    /// Leitor de workspace (só o `probe`; a leitura passa pelo agente `vision`).
    screen: Arc<dyn Screen>,
    /// `[vision] window_titles`: os títulos das janelas também vão ao agente.
    window_titles: bool,
    tasks: Option<(Arc<TaskService>, Arc<TaskSet>)>,
    /// Pasta de notas do modo notas.
    notes: Option<Arc<Notes>>,
    /// Host do overlay na tela (sem ele, `SetOverlay on` responde indisponível).
    overlay: Option<Arc<OverlayHost>>,
    confirm_ttl: Duration,
    inner: Mutex<Inner>,
    events: broadcast::Sender<Event>,
    shutdown: CancellationToken,
    /// Token do processo: quando presente, `Quit` também o cancela, mesmo que o pedido
    /// caia num daemon antigo durante um reload.
    process_shutdown: Option<CancellationToken>,
    reload: Arc<tokio::sync::Notify>,
    reloading: std::sync::atomic::AtomicBool,
    bar_open: AtomicBool,
    bar_hidden: AtomicBool,
    bar_actions: AtomicUsize,
    bar_lock: Mutex<()>,
    next_id: AtomicU64,
}

/// Restaura a barra ao sair de escopo (sucesso, erro, cancelamento ou timeout).
struct BarHideGuard<'a> {
    daemon: &'a Daemon,
}

impl Drop for BarHideGuard<'_> {
    fn drop(&mut self) {
        self.daemon.restore_bar();
    }
}

impl Daemon {
    pub fn new(cfg: Config, stt: Arc<dyn Stt>, tts: Arc<dyn Tts>, exec: Arc<dyn Executor>) -> Self {
        let autonomy = Autonomy::from_config(&cfg.autonomy.mode);
        Self {
            cfg,
            intents: Intents::builtin(),
            user_intents_allowed: true,
            policy: Policy,
            stt,
            tts,
            exec,
            runner: None,
            desktop: Arc::new(Unavailable),
            tmux: Arc::new(UnavailableTmux),
            act: Arc::new(UnavailableAct),
            bar_surface: Arc::new(NoBar),
            grant: ScreenGrant::new(),
            screen: Arc::new(UnavailableScreen),
            window_titles: false,
            tasks: None,
            notes: None,
            overlay: None,
            confirm_ttl: CONFIRM_TTL,
            inner: Mutex::new(Inner {
                machine: StateMachine::default(),
                turn: None,
                pending: None,
                mode: Mode::default(),
                autonomy,
            }),
            events: broadcast::channel(64).0,
            shutdown: CancellationToken::new(),
            process_shutdown: None,
            reload: Arc::new(tokio::sync::Notify::new()),
            reloading: std::sync::atomic::AtomicBool::new(false),
            bar_open: AtomicBool::new(false),
            bar_hidden: AtomicBool::new(false),
            bar_actions: AtomicUsize::new(0),
            bar_lock: Mutex::new(()),
            next_id: AtomicU64::new(1),
        }
    }

    /// Liga o orquestrador de agentes: frases sem intent passam a ir para ele.
    pub fn with_runner(mut self, runner: Arc<Runner>) -> Self {
        self.runner = Some(runner);
        self
    }

    /// Troca as intents (embutidas mais as do usuário) pela lista combinada.
    pub fn with_intents(mut self, intents: Intents) -> Self {
        self.intents = intents;
        self
    }

    /// Gancho para desligar as intents do usuário (ex.: durante uma reunião).
    pub fn with_user_intents_enabled(mut self, enabled: bool) -> Self {
        self.user_intents_allowed = enabled;
        self
    }

    /// `false` quando só as intents embutidas valem (fora do modo normal ou desligadas).
    pub fn user_intents_allowed(&self) -> bool {
        self.user_intents_allowed && self.mode() == Mode::Normal
    }

    /// Modo atual do daemon.
    pub fn mode(&self) -> Mode {
        self.lock().mode
    }

    /// Nível de autonomia atual do daemon.
    pub fn autonomy(&self) -> Autonomy {
        self.lock().autonomy
    }

    /// Liga a pasta de notas do modo notas.
    pub fn with_notes(mut self, notes: Arc<Notes>) -> Self {
        self.notes = Some(notes);
        self
    }

    /// Liga o host do overlay (o `qs` real no `start`; um falso nos testes).
    pub fn with_overlay(mut self, host: Arc<OverlayHost>) -> Self {
        self.overlay = Some(host);
        self
    }

    /// Para o overlay, se estiver ligado (chamado pelo `main` depois de `serve`).
    pub async fn overlay_shutdown(&self) {
        if let Some(host) = &self.overlay {
            host.shutdown().await;
        }
    }

    /// Encaminha cada mudança do host (ligou, desligou, morreu) como `Event::Overlay`.
    pub async fn watch_overlay(&self) {
        let Some(host) = &self.overlay else { return };
        let mut rx = host.subscribe();
        // O estado de partida é "desligado": uma troca anterior à assinatura não se perde.
        let mut last = false;
        loop {
            let now = *rx.borrow_and_update();
            if now != last {
                last = now;
                self.emit(Event::Overlay { on: now });
            }
            tokio::select! {
                () = self.shutdown.cancelled() => return,
                changed = rx.changed() => if changed.is_err() { return },
            }
        }
    }

    fn overlay_on(&self) -> bool {
        self.overlay.as_ref().is_some_and(|h| h.is_on())
    }

    fn overlay_text(&self) -> String {
        format!("overlay: {}", if self.overlay_on() { "on" } else { "off" })
    }

    /// `SetOverlay`: só com `[overlay] enabled`; liga ou desliga o processo do renderizador.
    async fn set_overlay(&self, on: bool) -> Response {
        if !self.cfg.overlay.enabled {
            return self.err(OVERLAY_DISABLED);
        }
        let Some(host) = &self.overlay else {
            return self.err("overlay indisponível");
        };
        if on {
            if let Err(e) = host.on().await {
                return self.err(e.to_string());
            }
        } else {
            host.off().await;
        }
        self.ok(Some(self.overlay_text()))
    }

    fn bar_visible(&self) -> bool {
        self.bar_open.load(Ordering::SeqCst)
            && !self.bar_hidden.load(Ordering::SeqCst)
            && self.bar_actions.load(Ordering::SeqCst) == 0
    }

    /// `Bar`: abre, fecha ou alterna a barra e publica o estado visível.
    fn bar(&self, open: Option<bool>) -> Response {
        let _bar = self.bar_lock.lock().unwrap_or_else(|e| e.into_inner());
        let open = open.unwrap_or_else(|| !self.bar_open.load(Ordering::SeqCst));
        self.bar_open.store(open, Ordering::SeqCst);
        self.emit(Event::Bar {
            open: self.bar_visible(),
            hidden: false,
        });
        self.ok(None)
    }

    /// Fecha a barra (usado no reload), emitindo só se ela estava visível.
    fn close_bar(&self) {
        let _bar = self.bar_lock.lock().unwrap_or_else(|e| e.into_inner());
        if !self.bar_open.swap(false, Ordering::SeqCst) {
            return;
        }
        if !self.bar_hidden.load(Ordering::SeqCst) {
            self.emit(Event::Bar {
                open: false,
                hidden: false,
            });
        }
    }

    /// Restaura a barra ao soltar o último guard; não reabre se o usuário a fechou.
    fn restore_bar(&self) {
        let _bar = self.bar_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.bar_actions.fetch_sub(1, Ordering::SeqCst) != 1 {
            return;
        }
        self.bar_hidden.store(false, Ordering::SeqCst);
        if self.bar_open.load(Ordering::SeqCst) {
            self.emit(Event::Bar {
                open: true,
                hidden: false,
            });
        }
    }

    /// Esconde a barra e espera ela sumir da tela; sem barra visível, só segura o guard.
    async fn hide_bar_for_action(
        &self,
        token: &CancellationToken,
    ) -> Result<Option<BarHideGuard<'_>>, HandsError> {
        let visible = {
            let _bar = self.bar_lock.lock().unwrap_or_else(|e| e.into_inner());
            let visible = self.bar_visible();
            self.bar_actions.fetch_add(1, Ordering::SeqCst);
            if visible {
                self.bar_hidden.store(true, Ordering::SeqCst);
            }
            visible
        };
        let guard = BarHideGuard { daemon: self };
        if !visible {
            return Ok(Some(guard));
        }
        self.emit(Event::Bar {
            open: false,
            hidden: true,
        });
        self.wait_bar_unmapped(token).await?;
        tokio::select! {
            _ = token.cancelled() => return Err(HandsError::Cancelled),
            _ = tokio::time::sleep(BAR_HIDE_SETTLE) => {}
        }
        Ok(Some(guard))
    }

    /// Sonda a barra a cada 50 ms até 1 s, até ela sumir da tela.
    async fn wait_bar_unmapped(&self, token: &CancellationToken) -> Result<(), HandsError> {
        let deadline = Instant::now() + BAR_HIDE_TIMEOUT;
        loop {
            if token.is_cancelled() {
                return Err(HandsError::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(HandsError::Timeout);
            }
            let mapped = tokio::select! {
                _ = token.cancelled() => return Err(HandsError::Cancelled),
                r = tokio::time::timeout(
                    deadline.saturating_duration_since(now),
                    self.bar_surface.mapped(token),
                ) => match r {
                    Ok(r) => r?,
                    Err(_) => return Err(HandsError::Timeout),
                },
            };
            if !mapped {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(HandsError::Timeout);
            }
            let step = BAR_HIDE_POLL.min(deadline.saturating_duration_since(now));
            tokio::select! {
                _ = token.cancelled() => return Err(HandsError::Cancelled),
                _ = tokio::time::sleep(step) => {}
            }
        }
    }

    /// `BarSend`: mesmo caminho de `send`, recusado fora do modo normal e em frases de controle.
    fn bar_send(self: &Arc<Self>, text: String) -> Response {
        debug!("bar_send recebido");
        if self.intents.find_control(&text).is_some() || self.intents.find_autonomy(&text).is_some() {
            return self.err("frase de controle não é aceita pela barra");
        }
        if self.mode() != Mode::Normal {
            return self.err(BAR_NORMAL_ONLY);
        }
        self.text_turn_with(text, State::Thinking, true, true)
    }

    /// Troca o desktop que executa as intents de janela e workspace (padrão `Unavailable`).
    pub fn with_desktop(mut self, desktop: Arc<dyn Desktop>) -> Self {
        self.desktop = desktop;
        self
    }

    /// Liga o tmux para o envio confirmado (`tmux_send`).
    pub fn with_tmux(mut self, tmux: Arc<dyn Tmux>) -> Self {
        self.tmux = tmux;
        self
    }

    /// Liga as ações do Grupo A (`wtype`/`ydotool`) usadas depois da confirmação.
    pub fn with_act(mut self, act: Arc<dyn Act>) -> Self {
        self.act = act;
        self
    }

    /// Liga a sonda da barra na tela (padrão: nunca mapeada).
    pub fn with_bar_surface(mut self, bar_surface: Arc<dyn BarSurface>) -> Self {
        self.bar_surface = bar_surface;
        self
    }

    /// Usa o `grant` compartilhado com o runner: só o daemon (por intent) o arma.
    pub fn with_vision(mut self, grant: ScreenGrant) -> Self {
        self.grant = grant;
        self
    }

    /// Liga o leitor de workspace (o mesmo do runner) e a opção `window_titles`.
    pub fn with_workspace(mut self, screen: Arc<dyn Screen>, window_titles: bool) -> Self {
        self.screen = screen;
        self.window_titles = window_titles;
        self
    }

    /// Liga as tarefas em segundo plano (fase 5a). Sem isto, `run_task` responde "desligadas".
    pub fn with_tasks(mut self, service: Arc<TaskService>, set: Arc<TaskSet>) -> Self {
        self.tasks = Some((service, set));
        self
    }

    /// Ajusta o tempo de espera da confirmação (padrão 10 s; usado nos testes).
    pub fn with_confirm_ttl(mut self, ttl: Duration) -> Self {
        self.confirm_ttl = ttl;
        self
    }

    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    /// Liga o encerramento do daemon ao token do processo (usado pelo supervisor de `start`).
    pub fn with_process_shutdown(mut self, token: CancellationToken) -> Self {
        self.process_shutdown = Some(token);
        self
    }

    /// `true` depois de um `Request::Reload` aceito e antes da troca para o daemon novo.
    pub fn reload_requested(&self) -> bool {
        self.reloading
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Limpa o pedido de reload quando a reconstrução falhou (o daemon anterior continua).
    pub fn clear_reload(&self) {
        self.reloading
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Encerra os streams/conexões do daemon antigo depois que o novo assumiu o socket.
    pub fn retire(&self) {
        self.shutdown.cancel();
    }

    /// Espera um `Reload` aceito ou o encerramento do processo.
    pub async fn wait_reload_or_shutdown(&self) {
        tokio::select! {
            _ = self.reload.notified() => {}
            _ = self.shutdown.cancelled() => {}
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn state(&self) -> State {
        self.lock().machine.state()
    }

    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    /// Passo atual para o overlay: rótulo fixo, só em modo normal (reunião e notas ficam mudos).
    /// Sai antes da ação e da resposta do mesmo turno.
    fn emit_step(&self, step: Step) {
        if self.mode() != Mode::Normal {
            return;
        }
        self.emit(Event::Step {
            label: step.label(self.cfg.general.language),
            target: step.target(),
            sensitive: step.sensitive(),
        });
    }

    /// Emite o passo planejado (exprimido pelo modo) e o `action` auditável `planned`.
    /// Devolve a fala fixa correspondente; nunca usa texto dito, título nem argv.
    fn emit_plan(&self, step: Step, source: &str, name: &str, risk: &str) -> String {
        let autonomy = self.autonomy();
        let lang = self.cfg.general.language;
        let label = step.label(lang);
        self.emit(Event::Step {
            label: autonomy.plan_label(&label),
            target: step.target(),
            sensitive: step.sensitive(),
        });
        self.action_event(source, name, risk, "planned");
        autonomy.plan_spoken(lang, &label)
    }

    async fn plan_reply(&self, ctx: &Ctx, step: Step, source: &str, name: &str, risk: &str) {
        let spoken = self.emit_plan(step, source, name, risk);
        self.reply(ctx, &spoken).await;
    }

    // --- transições -------------------------------------------------------------------

    /// Abre um turno saindo de `Idle`. Falha se o assistente estiver ocupado.
    fn begin(&self, to: State) -> Result<Ctx, String> {
        self.begin_checked(to, false)
    }

    /// Abre um turno vindo da barra: só em modo normal, conferido no mesmo lock.
    fn begin_bar(&self, to: State) -> Result<Ctx, String> {
        self.begin_checked(to, true)
    }

    fn begin_checked(&self, to: State, normal_only: bool) -> Result<Ctx, String> {
        let mut g = self.lock();
        if normal_only && g.mode != Mode::Normal {
            return Err(BAR_NORMAL_ONLY.into());
        }
        if g.machine.state() != State::Idle {
            return Err(format!(
                "ocupado ({:?}); use cancel ou listen para interromper",
                g.machine.state()
            ));
        }
        self.begin_locked(&mut g, to)
    }

    fn begin_locked(&self, g: &mut Inner, to: State) -> Result<Ctx, String> {
        g.machine.transition(to).map_err(|e| e.to_string())?;
        let ctx = Ctx {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            token: self.shutdown.child_token(),
        };
        g.turn = Some(Turn {
            id: ctx.id,
            token: ctx.token.clone(),
            session: None,
        });
        self.emit(Event::State { state: to });
        Ok(ctx)
    }

    /// Avança o estado, mas só se este turno ainda for o atual e não estiver cancelado.
    fn advance(&self, ctx: &Ctx, to: State) -> bool {
        let mut g = self.lock();
        if ctx.token.is_cancelled() || g.turn.as_ref().map(|t| t.id) != Some(ctx.id) {
            return false;
        }
        match g.machine.transition(to) {
            Ok(()) => {
                self.emit(Event::State { state: to });
                true
            }
            Err(e) => {
                warn!("{e}");
                false
            }
        }
    }

    fn finish(&self, ctx: &Ctx) {
        let mut g = self.lock();
        if g.turn.as_ref().map(|t| t.id) == Some(ctx.id) {
            g.turn = None;
            if g.machine.transition(State::Idle).is_ok() {
                self.emit(Event::State { state: State::Idle });
            }
        }
    }

    fn fail(&self, ctx: &Ctx, message: String) {
        let mut g = self.lock();
        if g.turn.as_ref().map(|t| t.id) != Some(ctx.id) {
            return;
        }
        warn!("erro no turno: {message}");
        g.turn = None;
        self.discard_pending(&mut g, "cancelled");
        let _ = g.machine.transition(State::Error);
        self.emit(Event::State {
            state: State::Error,
        });
        self.emit(Event::Error { message });
        let _ = g.machine.transition(State::Idle);
        self.emit(Event::State { state: State::Idle });
    }

    /// Cancela o turno atual e deixa o estado em `Interrupted`. Devolve o estado anterior.
    fn interrupt(&self) -> Option<State> {
        let mut g = self.lock();
        let before = g.machine.state();
        if before == State::Idle {
            return None;
        }
        if let Some(t) = g.turn.take() {
            t.token.cancel();
        }
        self.discard_pending(&mut g, "cancelled");
        let _ = g.machine.transition(State::Interrupted);
        self.emit(Event::State {
            state: State::Interrupted,
        });
        Some(before)
    }

    fn settle_interrupted(&self) {
        let mut g = self.lock();
        if g.machine.state() == State::Interrupted && g.machine.transition(State::Idle).is_ok() {
            self.emit(Event::State { state: State::Idle });
        }
    }

    // --- modos --------------------------------------------------------------------------

    /// Troca o modo de forma atômica: sob um só `lock` grava o modo, descarta o pedido
    /// pendente, cancela o turno atual (menos o `keep`, da própria frase de controle) e emite
    /// `Event::Mode`. Mesmo modo: sem evento de modo, mas o pedido pendente é descartado.
    fn set_mode(&self, mode: Mode, keep: Option<u64>) -> Result<Switched, &'static str> {
        let lang = self.cfg.general.language;
        if !self.cfg.modes.enabled {
            return Err(modes::modes_off(lang));
        }
        if mode == Mode::Notes {
            if !self.cfg.modes.notes.enabled {
                return Err(modes::notes_off(lang));
            }
            // Falha fechada: sem pasta segura o modo anterior permanece.
            let ready = self.notes.as_ref().is_some_and(|n| n.prepare().is_ok());
            if !ready {
                return Err(modes::notes_unavailable(lang));
            }
        }
        let mut g = self.lock();
        if g.mode == mode {
            // A frase de controle sempre cancela o pedido pendente, mesmo sem trocar o modo.
            let had_pending = g.pending.is_some();
            self.discard_pending(&mut g, "cancelled");
            if had_pending
                && g.machine.state() == State::Confirming
                && g.machine.transition(State::Idle).is_ok()
            {
                self.emit(Event::State { state: State::Idle });
            }
            return Ok(Switched {
                changed: false,
                was_listening: false,
            });
        }
        g.mode = mode;
        self.discard_pending(&mut g, "cancelled");
        let before = g.machine.state();
        let keeps_turn = keep.is_some() && g.turn.as_ref().map(|t| t.id) == keep;
        if !keeps_turn {
            if let Some(t) = g.turn.take() {
                t.token.cancel();
            }
            if before != State::Idle {
                for to in [State::Interrupted, State::Idle] {
                    if g.machine.transition(to).is_ok() {
                        self.emit(Event::State { state: to });
                    }
                }
            }
        }
        self.emit(Event::Mode { mode });
        Ok(Switched {
            changed: true,
            was_listening: !keeps_turn && before == State::Listening,
        })
    }

    /// Troca o nível de autonomia sob um só `lock`: grava, descarta o pedido pendente
    /// (`cancelled`), cancela o turno atual (menos o `keep`) e emite `Event::Autonomy`.
    fn set_autonomy(&self, autonomy: Autonomy, keep: Option<u64>) -> Switched {
        let mut g = self.lock();
        if g.autonomy == autonomy {
            let had_pending = g.pending.is_some();
            self.discard_pending(&mut g, "cancelled");
            if had_pending
                && g.machine.state() == State::Confirming
                && g.machine.transition(State::Idle).is_ok()
            {
                self.emit(Event::State { state: State::Idle });
            }
            return Switched {
                changed: false,
                was_listening: false,
            };
        }
        g.autonomy = autonomy;
        self.discard_pending(&mut g, "cancelled");
        let before = g.machine.state();
        let keeps_turn = keep.is_some() && g.turn.as_ref().map(|t| t.id) == keep;
        if !keeps_turn {
            if let Some(t) = g.turn.take() {
                t.token.cancel();
            }
            if before != State::Idle {
                for to in [State::Interrupted, State::Idle] {
                    if g.machine.transition(to).is_ok() {
                        self.emit(Event::State { state: to });
                    }
                }
            }
        }
        self.emit(Event::Autonomy { mode: autonomy });
        Switched {
            changed: true,
            was_listening: !keeps_turn && before == State::Listening,
        }
    }

    fn find_autonomy(&self, text: &str) -> Option<(&Intent, AutonomySwitch, Lang)> {
        let (intent, lang) = self.intents.find_autonomy(text)?;
        match intent.action {
            Action::SetAutonomy(switch) => Some((intent, switch, lang)),
            _ => None,
        }
    }

    fn autonomy_by_text(
        self: &Arc<Self>,
        text: String,
        intent: &Intent,
        switch: AutonomySwitch,
        lang: Lang,
    ) -> Response {
        self.emit(Event::Heard { text });
        self.emit(Event::Intent {
            name: intent.name.clone(),
        });
        let autonomy = Autonomy::from(switch);
        let switched = self.set_autonomy(autonomy, None);
        if switched.was_listening {
            let this = self.clone();
            tokio::spawn(async move {
                let _ = this.stt.cancel().await;
            });
        }
        if switched.changed
            && let Ok(ctx) = self.begin(State::Speaking)
        {
            let phrase = autonomy::entered(autonomy, lang);
            let this = self.clone();
            tokio::spawn(async move { this.speak_and_finish(&ctx, phrase).await });
        }
        self.ok(None)
    }

    async fn autonomy_turn(&self, ctx: &Ctx, switch: AutonomySwitch, lang: Lang) {
        let autonomy = Autonomy::from(switch);
        let switched = self.set_autonomy(autonomy, Some(ctx.id));
        if switched.changed {
            let phrase = autonomy::entered(autonomy, lang);
            self.reply(ctx, phrase).await;
        } else {
            self.finish(ctx);
        }
    }

    /// Frase de troca de modo; só vale com `[modes]` ligado (senão segue como frase comum).
    fn find_switch(&self, text: &str) -> Option<(&Intent, ModeSwitch, Lang)> {
        if !self.cfg.modes.enabled {
            return None;
        }
        let (intent, lang) = self.intents.find_control(text)?;
        match intent.action {
            Action::SetMode(switch) => Some((intent, switch, lang)),
            _ => None,
        }
    }

    /// Frase local sensível (ação ou busca): o texto nunca vai ao evento `heard`.
    fn sensitive_phrase(&self, text: &str) -> bool {
        self.intents.find_type_text(text).is_some()
            || self.intents.find_click_text(text).is_some()
            || self.intents.find_fill_field(text).is_some()
            || self
                .intents
                .find_web_search(text)
                .is_some_and(|(_, q, _)| omasky_policy::valid_query(&q))
    }

    /// O `heard` só sai fora do modo normal para frases de controle ou de parada.
    fn emit_heard(&self, mode: Mode, autonomy: Autonomy, text: &str) {
        if autonomy != Autonomy::Confirm {
            return;
        }
        if self.sensitive_phrase(text) {
            return;
        }
        if mode == Mode::Normal || self.intents.find_control(text).is_some() {
            self.emit(Event::Heard {
                text: text.to_string(),
            });
        }
    }

    /// Frase de troca de modo vinda de `send`: age já, mesmo com o assistente ocupado.
    fn mode_by_text(
        self: &Arc<Self>,
        text: String,
        intent: &Intent,
        switch: ModeSwitch,
        lang: Lang,
    ) -> Response {
        self.emit(Event::Heard { text });
        self.emit(Event::Intent {
            name: intent.name.clone(),
        });
        let switched = match self.set_mode(switch.into(), None) {
            Ok(s) => s,
            Err(message) => return self.err(message),
        };
        if switched.was_listening {
            let this = self.clone();
            tokio::spawn(async move {
                let _ = this.stt.cancel().await;
            });
        }
        if let Some(phrase) = switch_phrase(switch, switched.changed, lang)
            && let Ok(ctx) = self.begin(State::Speaking)
        {
            let this = self.clone();
            tokio::spawn(async move { this.speak_and_finish(&ctx, phrase).await });
        }
        self.ok(None)
    }

    /// Frase de troca de modo dita por voz, dentro do turno (`ctx` em `Thinking`).
    async fn mode_turn(&self, ctx: &Ctx, intent: &Intent, switch: ModeSwitch, lang: Lang) {
        self.emit(Event::Intent {
            name: intent.name.clone(),
        });
        match self.set_mode(switch.into(), Some(ctx.id)) {
            Err(message) => self.reply(ctx, message).await,
            Ok(s) => match switch_phrase(switch, s.changed, lang) {
                Some(phrase) => self.reply(ctx, phrase).await,
                None => self.finish(ctx),
            },
        }
    }

    // --- confirmação --------------------------------------------------------------------

    fn action_event(&self, source: &str, name: &str, risk: &str, status: &str) {
        self.emit(Event::Action {
            source: source.to_string(),
            name: name.to_string(),
            risk: risk.to_string(),
            status: status.to_string(),
        });
    }

    /// Tira o pedido pendente (uso único) e para o temporizador.
    fn take_pending(g: &mut Inner) -> Option<Pending> {
        let p = g.pending.take()?;
        p.ttl.cancel();
        Some(p)
    }

    /// Descarta o pedido pendente, se houver, e audita o motivo.
    fn discard_pending(&self, g: &mut Inner, status: &str) {
        if let Some(p) = Self::take_pending(g) {
            self.action_event(&p.source, &p.name, p.kind.risk(), status);
        }
    }

    /// Fim do TTL: só vale se o pedido ainda for o mesmo.
    fn expire(&self, id: u64) {
        let mut g = self.lock();
        if g.pending.as_ref().map(|p| p.id) != Some(id) {
            return;
        }
        self.discard_pending(&mut g, "expired");
        if g.machine.state() == State::Confirming && g.machine.transition(State::Idle).is_ok() {
            self.emit(Event::State { state: State::Idle });
        }
    }

    /// Resolve um pedido já retirado com "não" ou resposta incerta, sem executar.
    fn refuse(&self, p: &Pending, answer: Answer) {
        debug!("pedido de confirmação recusado");
        let status = if answer == Answer::No {
            "denied"
        } else {
            "cancelled"
        };
        self.action_event(&p.source, &p.name, p.kind.risk(), status);
    }

    /// Fala a pergunta e, só depois de falada, guarda o pedido, entra em `Confirming` e
    /// inicia o TTL. Se o turno foi cancelado no meio, não cria pedido.
    async fn ask_confirmation(
        self: &Arc<Self>,
        ctx: &Ctx,
        req: PendingSpec,
        announcements: Option<String>,
    ) {
        let question = match &req.kind {
            PendingKind::Hypr(_) => {
                confirmation_question(req.lang, req.source != INTENT_SOURCE).to_string()
            }
            PendingKind::ReadScreen(_) => vision::question(req.lang).to_string(),
            PendingKind::ReadWindow(_) => vision::window_question(req.lang).to_string(),
            PendingKind::ListFolder(_) => vision::folder_question(req.lang).to_string(),
            PendingKind::ReadWorkspace(plan) => {
                if matches!(plan.grant, GrantTarget::Workspace(_, CaptureRoute::Image)) {
                    vision::workspace_image_question(req.lang).to_string()
                } else {
                    vision::workspace_question(req.lang, self.window_titles).to_string()
                }
            }
            PendingKind::RevealWorkspace { remote, route, .. } => {
                if *route == CaptureRoute::Image {
                    vision::reveal_image_question(req.lang, *remote).to_string()
                } else {
                    vision::reveal_question(req.lang, *remote).to_string()
                }
            }
            PendingKind::ReadTmux => vision::tmux_question(req.lang).to_string(),
            PendingKind::ReadPage => vision::page_question(req.lang).to_string(),
            PendingKind::TmuxSend { .. } => {
                vision::tmux_send_question(req.lang, req.source != INTENT_SOURCE).to_string()
            }
            PendingKind::Act(act) => vision::act_question(
                req.lang,
                act.tool(),
                req.source != INTENT_SOURCE,
            )
            .to_string(),
            PendingKind::Task { id, params } => task_question(req.lang, id, params),
        };
        let text = match announcements {
            Some(a) => format!("{a} {question}"),
            None => question,
        };
        if !self.advance(ctx, State::Speaking) || !self.speak(ctx, &text).await {
            return;
        }
        let ttl = CancellationToken::new();
        let id = {
            let mut g = self.lock();
            if ctx.token.is_cancelled()
                || g.mode != Mode::Normal
                || g.autonomy != Autonomy::Confirm
                || g.turn.as_ref().map(|t| t.id) != Some(ctx.id)
                || g.machine.transition(State::Confirming).is_err()
            {
                return;
            }
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            g.turn = None;
            g.pending = Some(Pending {
                id,
                kind: req.kind,
                name: req.name.clone(),
                source: req.source,
                lang: req.lang,
                ttl: ttl.clone(),
                expires_at: Instant::now() + self.confirm_ttl,
            });
            self.emit(Event::ConfirmRequest {
                id,
                name: req.name.clone(),
                ttl_secs: self.confirm_ttl.as_secs(),
            });
            self.emit(Event::State {
                state: State::Confirming,
            });
            id
        };
        info!("confirmação pedida: id={id} ação={}", req.name);
        let (this, wait) = (self.clone(), self.confirm_ttl);
        tokio::spawn(async move {
            tokio::select! {
                _ = ttl.cancelled() => {}
                _ = tokio::time::sleep(wait) => this.expire(id),
            }
        });
    }

    /// Executa um pedido já confirmado (o `ctx` está em `Executing`) e anuncia o resultado.
    async fn run_confirmed(self: &Arc<Self>, ctx: &Ctx, p: Pending) {
        let cmd = match p.kind {
            PendingKind::Hypr(cmd) => cmd,
            PendingKind::ReadScreen(target) => {
                self.ask_vision(ctx, p.lang, target.into(), None).await;
                return;
            }
            PendingKind::ReadWorkspace(plan) => {
                self.ask_vision(ctx, p.lang, plan.grant, plan.reveal).await;
                return;
            }
            PendingKind::ReadWindow(alias) => {
                self.ask_vision(ctx, p.lang, alias.into(), None).await;
                return;
            }
            PendingKind::ListFolder(key) => {
                self.ask_vision(ctx, p.lang, GrantTarget::Folder(key), None)
                    .await;
                return;
            }
            PendingKind::RevealWorkspace { ws, route, .. } => {
                self.ask_vision(ctx, p.lang, GrantTarget::WorkspaceReveal(ws, route), None)
                    .await;
                return;
            }
            PendingKind::ReadTmux => {
                self.ask_vision(ctx, p.lang, GrantTarget::Tmux, None).await;
                return;
            }
            PendingKind::ReadPage => {
                self.ask_vision(ctx, p.lang, GrantTarget::Page, None).await;
                return;
            }
            PendingKind::TmuxSend { target, text } => {
                self.run_tmux_send_confirmed(ctx, &p.source, &p.name, p.lang, target, text)
                    .await;
                return;
            }
            PendingKind::Act(act) => {
                self.run_act_confirmed(ctx, &p.source, &p.name, p.lang, act)
                    .await;
                return;
            }
            PendingKind::Task { id, params } => {
                self.start_confirmed(ctx, &p.source, p.lang, id, params)
                    .await;
                return;
            }
        };
        let risk = risk_name(&cmd);
        self.emit_step(cmd_step(&cmd));
        match self.desktop.dispatch(&cmd, &ctx.token).await {
            Ok(()) => {
                self.action_event(&p.source, &p.name, risk, "executed");
                self.reply(ctx, &announce(&p.name, p.lang)).await;
            }
            Err(HandsError::Cancelled) => {
                self.action_event(&p.source, &p.name, risk, "cancelled");
            }
            Err(e) => {
                self.action_event(&p.source, &p.name, risk, "failed");
                self.fail(ctx, e.to_string());
            }
        }
    }

    /// Executa o `tmux_send` já confirmado: guarda, classe/termo e releitura, sem ecoar nada.
    async fn run_tmux_send_confirmed(
        &self,
        ctx: &Ctx,
        source: &str,
        name: &str,
        lang: Lang,
        target: Option<String>,
        text: String,
    ) {
        self.emit_step(Step::tmux_send());
        let hide = match self.hide_bar_for_action(&ctx.token).await {
            Ok(guard) => guard,
            Err(HandsError::Cancelled) => {
                self.action_event(source, name, "dangerous", "cancelled");
                return;
            }
            Err(_) => {
                self.action_event(source, name, "dangerous", "failed");
                self.reply(ctx, bar_hide_failed(lang)).await;
                return;
            }
        };
        let tmux: &dyn Tmux = &*self.tmux;
        let result = tokio::select! {
            _ = ctx.token.cancelled() => Err(HandsError::Cancelled),
            r = tokio::time::timeout(
                ACT_TIMEOUT,
                omasky_hands::tmux::send_verified(tmux, target.as_deref(), &text, &ctx.token),
            ) => match r {
                Ok(r) => r,
                Err(_) => Err(HandsError::Timeout),
            },
        };
        drop(hide);
        match result {
            Ok(SendVerified::Sent(changed)) => {
                self.action_event(source, name, "dangerous", "executed");
                self.reply(ctx, vision::tmux_send_verified(lang, changed)).await;
            }
            Ok(SendVerified::SensitiveRefused) => {
                self.action_event(source, name, "dangerous", "refused");
                self.reply(ctx, vision::sensitive_refused(lang)).await;
            }
            Err(HandsError::Cancelled) => {
                self.action_event(source, name, "dangerous", "cancelled");
            }
            Err(HandsError::Blocked(b)) => {
                self.action_event(source, name, "dangerous", "failed");
                self.reply(ctx, b.phrase(lang)).await;
            }
            Err(_) => {
                self.action_event(source, name, "dangerous", "failed");
                self.reply(ctx, vision::tmux_send_failed(lang)).await;
            }
        }
    }

    /// Executa a ação do Grupo A já confirmada, com frase fixa e sem ecoar conteúdo.
    async fn run_act_confirmed(
        &self,
        ctx: &Ctx,
        source: &str,
        name: &str,
        lang: Lang,
        act: ActCall,
    ) {
        let tool = act.tool();
        self.emit_step(act.step());
        let hide = match self.hide_bar_for_action(&ctx.token).await {
            Ok(guard) => guard,
            Err(HandsError::Cancelled) => {
                self.action_event(source, name, "dangerous", "cancelled");
                return;
            }
            Err(_) => {
                self.action_event(source, name, "dangerous", "failed");
                self.reply(ctx, bar_hide_failed(lang)).await;
                return;
            }
        };
        let exec = &*self.act;
        let fut = async {
            match act {
                ActCall::TypeText { text, alias } => {
                    exec.type_text(&text, alias, &ctx.token).await
                }
                ActCall::Shortcut(shortcut) => exec.send_shortcut(shortcut, &ctx.token).await,
                ActCall::ClickText(text) => exec.click_text(&text, &ctx.token).await,
                ActCall::FillField { field, value } => {
                    exec.fill_field(&field, &value, &ctx.token).await
                }
            }
        };
        let result = tokio::select! {
            _ = ctx.token.cancelled() => Err(HandsError::Cancelled),
            r = tokio::time::timeout(ACT_TIMEOUT, fut) => match r {
                Ok(r) => r,
                Err(_) => Err(HandsError::Timeout),
            },
        };
        drop(hide);
        match result {
            Ok(ActOutcome::Done(verify)) => {
                self.action_event(source, name, "dangerous", "executed");
                self.reply(ctx, vision::act_result(lang, tool, verify)).await;
            }
            Ok(ActOutcome::Refused(refusal)) => {
                self.action_event(source, name, "dangerous", "refused");
                self.reply(ctx, vision::act_refused(lang, refusal)).await;
            }
            Err(HandsError::Cancelled) => {
                self.action_event(source, name, "dangerous", "cancelled");
            }
            Err(HandsError::Blocked(b)) => {
                self.action_event(source, name, "dangerous", "failed");
                self.reply(ctx, b.phrase(lang)).await;
            }
            Err(HandsError::RestoreFailed) => {
                self.action_event(source, name, "dangerous", "restore_failed");
                self.reply(ctx, vision::restore_failed(lang)).await;
            }
            Err(_) => {
                self.action_event(source, name, "dangerous", "failed");
                self.reply(ctx, vision::act_failed(lang)).await;
            }
        }
    }

    /// Resposta ao pedido pendente dentro de um turno de voz (`ctx` em `Thinking`).
    async fn answer_pending(self: &Arc<Self>, ctx: &Ctx, p: Pending, answer: Answer) {
        if answer != Answer::Yes {
            self.refuse(&p, answer);
            self.finish(ctx);
        } else if self.advance(ctx, State::Executing) {
            self.run_confirmed(ctx, p).await;
        } else {
            self.action_event(&p.source, &p.name, p.kind.risk(), "cancelled");
        }
    }

    /// Resposta por texto (`send`) enquanto o estado é `Confirming`. `None`: não há pedido.
    fn answer_by_text(self: &Arc<Self>, text: &str) -> Option<Response> {
        let answer = confirmation(text);
        let (p, ctx) = {
            let mut g = self.lock();
            if g.machine.state() != State::Confirming {
                return None;
            }
            let p = Self::take_pending(&mut g)?;
            self.emit_heard(g.mode, g.autonomy, text);
            if answer == Answer::Yes {
                match self.begin_locked(&mut g, State::Executing) {
                    Ok(ctx) => (p, Some(ctx)),
                    Err(_) => {
                        self.refuse(&p, Answer::Unclear);
                        return Some(self.err("não foi possível confirmar agora"));
                    }
                }
            } else {
                self.refuse(&p, answer);
                if g.machine.transition(State::Idle).is_ok() {
                    self.emit(Event::State { state: State::Idle });
                }
                (p, None)
            }
        };
        if let Some(ctx) = ctx {
            let this = self.clone();
            tokio::spawn(async move { this.run_confirmed(&ctx, p).await });
        }
        Some(self.ok(None))
    }

    /// `Request::Pending`: detalhe do pedido atual só para quem perguntou.
    fn pending(&self) -> Response {
        let g = self.lock();
        let Some(p) = g.pending.as_ref() else {
            return self.err("não há pedido de confirmação pendente");
        };
        let remaining = p.expires_at.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return self.err("não há pedido de confirmação pendente");
        }
        let ttl_secs = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
        let name = p.name.split(':').next().unwrap_or(&p.name).to_string();
        Response::Pending {
            id: p.id,
            name,
            fields: p.kind.fields(),
            ttl_secs,
        }
    }

    /// `Request::Confirm`: aceita ou recusa o pedido atual (id opcional).
    fn confirm(self: &Arc<Self>, accept: bool, id: Option<u64>) -> Response {
        let (p, ctx) = {
            let mut g = self.lock();
            let Some(current) = g.pending.as_ref().map(|p| p.id) else {
                return self.err("não há pedido de confirmação pendente");
            };
            if id.is_some_and(|x| x != current) {
                return self.err("id de confirmação diferente do pedido atual");
            }
            let confirming = g.machine.state() == State::Confirming;
            if accept && !confirming {
                return self.err("ainda não dá para confirmar; diga sim ou use cancel");
            }
            let Some(p) = Self::take_pending(&mut g) else {
                return self.err("não há pedido de confirmação pendente");
            };
            if accept {
                match self.begin_locked(&mut g, State::Executing) {
                    Ok(ctx) => (p, Some(ctx)),
                    Err(e) => return self.err(e),
                }
            } else {
                self.refuse(&p, Answer::No);
                if confirming && g.machine.transition(State::Idle).is_ok() {
                    self.emit(Event::State { state: State::Idle });
                }
                (p, None)
            }
        };
        if let Some(ctx) = ctx {
            let this = self.clone();
            tokio::spawn(async move { this.run_confirmed(&ctx, p).await });
        }
        self.ok(None)
    }

    // --- tarefas em segundo plano -------------------------------------------------------

    /// Inicia a tarefa e audita `started`. O fim (`on_done`) só audita e, se o assistente
    /// estiver livre, fala a frase fixa; a saída da tarefa nunca passa por aqui.
    ///
    /// Com `turn` (o "sim" de um pedido), só inicia se o turno ainda for o atual, não estiver
    /// cancelado e o modo for o normal; a conferência e a partida acontecem sob o mesmo lock.
    /// `Ok(false)`: recusada, nada iniciou.
    fn start_task(
        self: &Arc<Self>,
        id: &str,
        params: BTreeMap<String, String>,
        source: &str,
        lang: Lang,
        turn: Option<&Ctx>,
    ) -> Result<bool, StartError> {
        let Some((service, _)) = &self.tasks else {
            return Err(StartError::Disabled);
        };
        let (this, task_id, src) = (self.clone(), id.to_string(), source.to_string());
        // Com o lock, o `finished` de uma tarefa muito rápida espera o `started` sair.
        let g = self.lock();
        if g.autonomy != Autonomy::Confirm {
            return Ok(false);
        }
        if let Some(ctx) = turn {
            let current = g.turn.as_ref().map(|t| t.id) == Some(ctx.id);
            if ctx.token.is_cancelled() || !current || g.mode != Mode::Normal {
                return Ok(false);
            }
        }
        service.start(id, params, source, move |outcome| {
            this.task_finished(&task_id, &src, lang, outcome);
        })?;
        self.action_event(source, &task_name(id), "write", "started");
        drop(g);
        Ok(true)
    }

    fn task_finished(self: &Arc<Self>, id: &str, source: &str, lang: Lang, outcome: Outcome) {
        drop(self.lock());
        self.action_event(source, &task_name(id), "write", outcome_status(outcome));
        if source == CLI_SOURCE {
            return;
        }
        // Só fala no modo normal e com o assistente livre; senão fica o evento.
        let ctx = {
            let mut g = self.lock();
            if g.mode != Mode::Normal || g.machine.state() != State::Idle {
                return;
            }
            self.begin_locked(&mut g, State::Speaking)
        };
        if let Ok(ctx) = ctx {
            let (this, text) = (self.clone(), task_text::finished(lang, id, outcome));
            tokio::spawn(async move { this.speak_and_finish(&ctx, &text).await });
        }
    }

    /// Depois do "sim": inicia em segundo plano (o turno não espera a tarefa).
    async fn start_confirmed(
        self: &Arc<Self>,
        ctx: &Ctx,
        source: &str,
        lang: Lang,
        id: String,
        params: BTreeMap<String, String>,
    ) {
        self.emit_step(Step::task());
        match self.start_task(&id, params, source, lang, Some(ctx)) {
            Ok(true) => self.reply(ctx, &task_text::started(lang, &id)).await,
            Ok(false) => self.action_event(source, &task_name(&id), "write", "cancelled"),
            Err(e) => {
                self.action_event(source, &task_name(&id), "write", "failed");
                self.reply(ctx, start_error_text(lang, &e)).await;
            }
        }
    }

    /// `Request::TaskRun`: ação explícita do CLI, sem voz de confirmação.
    fn task_run(
        self: &Arc<Self>,
        id: &str,
        params: BTreeMap<String, String>,
        confirmed_network: bool,
        expect_network: bool,
    ) -> Response {
        let lang = self.cfg.general.language;
        if self.mode() != Mode::Normal {
            return self.err(modes::tasks_blocked(lang));
        }
        if self.autonomy() != Autonomy::Confirm {
            return self.err(autonomy::tasks_blocked(lang));
        }
        let open_network = self
            .tasks
            .as_ref()
            .and_then(|(_, set)| set.get(id))
            .is_some_and(|t| t.spec.network);
        // O CLI leu o arquivo agora; este daemon, na partida. Se divergem, não roda.
        if open_network != expect_network {
            return self.err(TASK_CHANGED.to_string());
        }
        if open_network && !confirmed_network {
            return self.err(NETWORK_NOT_CONFIRMED.to_string());
        }
        self.emit_step(Step::task());
        match self.start_task(id, params, CLI_SOURCE, lang, None) {
            Ok(_) => self.ok(Some(task_text::started(lang, id))),
            // O CLI vê a pasta (é do próprio usuário); a voz nunca cita caminho.
            Err(e @ StartError::LogDirFull(_)) => self.err(format!("{e}.")),
            Err(e) => self.err(start_error_text(lang, &e)),
        }
    }

    /// Intent `tarefa_<id>`: sempre pergunta antes de rodar.
    async fn task_intent(self: &Arc<Self>, ctx: &Ctx, intent: &Intent, id: &str, lang: Lang) {
        if let Decision::Deny(reason) = self.policy.check(&intent.action) {
            self.fail(ctx, reason);
            return;
        }
        if self.autonomy() != Autonomy::Confirm {
            self.plan_reply(ctx, Step::task(), INTENT_SOURCE, RUN_TASK, "write")
                .await;
            return;
        }
        if self.tasks.is_none() {
            self.reply(ctx, task_text::disabled(lang)).await;
            return;
        }
        let req = PendingSpec {
            kind: PendingKind::Task {
                id: id.to_string(),
                params: BTreeMap::new(),
            },
            name: task_name(id),
            source: INTENT_SOURCE.to_string(),
            lang,
        };
        self.ask_confirmation(ctx, req, None).await;
    }

    /// `run_task` pedido por um agente: valida de novo e pergunta com a frase fixa.
    async fn task_from_agent(
        self: &Arc<Self>,
        ctx: &Ctx,
        agent: String,
        args: &serde_json::Value,
        announced: Option<String>,
    ) {
        let lang = self.cfg.general.language;
        let Some((_, set)) = &self.tasks else {
            self.reply(ctx, task_text::disabled(lang)).await;
            return;
        };
        let (id, params) = task_args(args);
        if let Decision::Deny(reason) = self.policy.check(&Action::RunTask(id.clone())) {
            self.fail(ctx, reason);
            return;
        }
        if set.prepare(&id, &params).is_err() {
            self.reply(ctx, action_failed(lang)).await;
            return;
        }
        let req = PendingSpec {
            name: task_name(&id),
            kind: PendingKind::Task { id, params },
            source: agent,
            lang,
        };
        self.ask_confirmation(ctx, req, announced).await;
    }

    // --- pedidos ----------------------------------------------------------------------

    pub async fn handle(self: &Arc<Self>, req: Request) -> Response {
        match req {
            Request::Status => {
                let mode = self.mode();
                self.ok((mode != Mode::Normal).then(|| mode_text(mode)))
            }
            Request::Listen => self.listen().await,
            Request::Stop => self.stop(),
            Request::Toggle => {
                if self.state() == State::Listening {
                    self.stop()
                } else {
                    self.listen().await
                }
            }
            Request::Cancel => {
                match self.interrupt() {
                    Some(State::Listening) => {
                        let _ = self.stt.cancel().await;
                    }
                    Some(_) => {}
                    None => return self.ok(Some("nada para cancelar".into())),
                }
                self.settle_interrupted();
                self.ok(Some("cancelado".into()))
            }
            Request::Say { .. } if self.mode() == Mode::Meeting => {
                self.err(modes::say_blocked(self.cfg.general.language))
            }
            Request::Say { text } => self.text_turn(text, State::Speaking, false),
            Request::Send { text } => self.text_turn(text, State::Thinking, true),
            Request::Bar { open } => self.bar(open),
            Request::BarSend { text } => self.bar_send(text),
            Request::Events => Response::Error {
                message: "events só vale em uma conexão dedicada".into(),
            },
            Request::Pending => self.pending(),
            Request::Confirm { accept, id } => self.confirm(accept, id),
            Request::TaskRun {
                id,
                params,
                confirmed_network,
                expect_network,
            } => self.task_run(&id, params, confirmed_network, expect_network),
            Request::TaskStatus => match &self.tasks {
                Some((service, _)) => self.ok(Some(service.status())),
                None => self.err(task_text::disabled(self.cfg.general.language)),
            },
            Request::TaskCancel { id } => match &self.tasks {
                Some((service, _)) => {
                    let text = match service.cancel(id.as_deref()) {
                        0 => "nenhuma tarefa rodando".to_string(),
                        n => format!("{n} tarefa(s) cancelada(s)"),
                    };
                    self.ok(Some(text))
                }
                None => self.err(task_text::disabled(self.cfg.general.language)),
            },
            Request::SetMode { mode } => match self.set_mode(mode, None) {
                Ok(switched) => {
                    if switched.was_listening {
                        let _ = self.stt.cancel().await;
                    }
                    self.ok(Some(mode_text(mode)))
                }
                Err(message) => self.err(message),
            },
            Request::GetMode => self.ok(Some(mode_text(self.mode()))),
            Request::GetAutonomy => {
                self.ok(Some(format!("autonomia: {}", self.autonomy().as_str())))
            }
            Request::SetOverlay { on } => self.set_overlay(on).await,
            Request::GetOverlay => self.ok(Some(self.overlay_text())),
            Request::Reload => {
                if self.state() != State::Idle {
                    return self.err("não dá para recarregar agora: espere a operação atual terminar");
                }
                if self.mode() != Mode::Normal {
                    return self.err("não dá para recarregar em modo reunião ou notas");
                }
                if self.reloading.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    return self.err("já há um recarregamento em andamento");
                }
                self.close_bar();
                self.reload.notify_one();
                self.ok(Some("recarregando".into()))
            }
            Request::Quit => {
                let token = self.shutdown.clone();
                let process = self.process_shutdown.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    token.cancel();
                    if let Some(process) = process {
                        process.cancel();
                    }
                });
                self.ok(Some("encerrando".into()))
            }
        }
    }

    fn ok(&self, message: Option<String>) -> Response {
        Response::Ok {
            state: self.state(),
            message,
        }
    }

    fn err(&self, message: impl Into<String>) -> Response {
        Response::Error {
            message: message.into(),
        }
    }

    async fn listen(self: &Arc<Self>) -> Response {
        // Falar de novo durante uma fala ou execução interrompe tudo (barge-in).
        let busy = match self.state() {
            State::Idle | State::Interrupted | State::Confirming => false,
            State::Listening => return self.err("já estou ouvindo"),
            _ => true,
        };
        if busy {
            self.interrupt();
        }
        let ctx = {
            let mut g = self.lock();
            match self.begin_locked_from_idle_or_interrupted(&mut g) {
                Ok(c) => c,
                Err(e) => return self.err(e),
            }
        };
        match self.stt.start().await {
            Ok(session) => {
                let still_current = {
                    let mut g = self.lock();
                    match g.turn.as_mut().filter(|t| t.id == ctx.id) {
                        Some(t) => {
                            t.session = Some(session);
                            true
                        }
                        None => false,
                    }
                };
                if !still_current {
                    // Cancelado enquanto a gravação começava: não deixa gravando.
                    let _ = self.stt.cancel().await;
                }
                self.ok(None)
            }
            Err(e) => {
                self.fail(&ctx, e.to_string());
                self.err(e.to_string())
            }
        }
    }

    fn begin_locked_from_idle_or_interrupted(&self, g: &mut Inner) -> Result<Ctx, String> {
        self.begin_locked(g, State::Listening)
    }

    fn stop(self: &Arc<Self>) -> Response {
        let (ctx, session) = {
            let mut g = self.lock();
            if g.machine.state() != State::Listening {
                return self.err("não estou ouvindo");
            }
            let Some(turn) = g.turn.as_ref() else {
                return self.err("não estou ouvindo");
            };
            let Some(session) = turn.session else {
                return self.err("a gravação ainda está começando; tente de novo");
            };
            let ctx = Ctx {
                id: turn.id,
                token: turn.token.clone(),
            };
            let _ = g.machine.transition(State::Transcribing);
            self.emit(Event::State {
                state: State::Transcribing,
            });
            (ctx, session)
        };
        let this = self.clone();
        tokio::spawn(async move { this.voice_turn(ctx, session).await });
        self.ok(None)
    }

    fn text_turn(self: &Arc<Self>, text: String, first: State, process: bool) -> Response {
        self.text_turn_with(text, first, process, false)
    }

    fn text_turn_with(
        self: &Arc<Self>,
        text: String,
        first: State,
        process: bool,
        from_bar: bool,
    ) -> Response {
        if text.trim().is_empty() || text.chars().count() > MAX_TEXT {
            return self.err(format!("texto vazio ou maior que {MAX_TEXT} caracteres"));
        }
        if process
            && !from_bar
            && let Some((intent, switch, lang)) = self.find_switch(&text)
        {
            return self.mode_by_text(text.clone(), intent, switch, lang);
        }
        if process
            && self.mode() == Mode::Normal
            && let Some((intent, switch, lang)) = self.find_autonomy(&text)
        {
            return self.autonomy_by_text(text.clone(), intent, switch, lang);
        }
        if process && let Some(resp) = self.answer_by_text(&text) {
            return resp;
        }
        let opened = if from_bar {
            self.begin_bar(first)
        } else {
            self.begin(first)
        };
        let ctx = match opened {
            Ok(c) => c,
            Err(e) => return self.err(e),
        };
        let this = self.clone();
        tokio::spawn(async move {
            if process {
                this.emit_heard(this.mode(), this.autonomy(), &text);
                this.process(ctx, text).await;
            } else {
                this.speak_and_finish(&ctx, &text).await;
            }
        });
        self.ok(None)
    }

    // --- turnos -----------------------------------------------------------------------

    async fn voice_turn(self: Arc<Self>, ctx: Ctx, session: u64) {
        match self.stt.finish(session, &ctx.token).await {
            Ok(text) => {
                if !self.advance(&ctx, State::Thinking) {
                    return;
                }
                self.emit_heard(self.mode(), self.autonomy(), &text);
                self.process(ctx, text).await;
            }
            Err(EarsError::Cancelled) => {}
            Err(e) => self.fail(&ctx, e.to_string()),
        }
    }

    /// Decide o que fazer com o texto: intent local ou, por enquanto, eco por voz.
    async fn process(self: &Arc<Self>, ctx: Ctx, text: String) {
        // Ordem: troca de modo, resposta ao pedido pendente, depois o que o modo permite.
        if let Some((intent, switch, lang)) = self.find_switch(&text) {
            self.mode_turn(&ctx, intent, switch, lang).await;
            return;
        }
        if self.mode() == Mode::Normal
            && let Some((intent, switch, lang)) = self.find_autonomy(&text)
        {
            info!("intent: {}", intent.name);
            self.emit(Event::Intent {
                name: intent.name.clone(),
            });
            self.autonomy_turn(&ctx, switch, lang).await;
            return;
        }
        let (pending, mode) = {
            let mut g = self.lock();
            (Self::take_pending(&mut g), g.mode)
        };
        if let Some(p) = pending {
            self.answer_pending(&ctx, p, confirmation(&text)).await;
            return;
        }
        // Fora do modo normal só a parada passa; em `notes` o resto vira nota e em `meeting`
        // é descartado em silêncio.
        if mode != Mode::Normal && self.intents.find_control(&text).is_none() {
            match mode {
                Mode::Notes => self.note_turn(&ctx, text).await,
                _ => self.finish(&ctx),
            }
            return;
        }
        let found = self
            .intents
            .find_with(&text, self.user_intents_allowed())
            .filter(|(i, _)| self.cfg.modes.enabled || !matches!(i.action, Action::SetMode(_)));
        let Some((intent, lang)) = found else {
            if self.mode() == Mode::Normal {
                if let Some((typed, alias, lang)) = self.intents.find_type_text(&text) {
                    info!("intent: {TYPE_TEXT}");
                    self.emit(Event::Intent {
                        name: TYPE_TEXT.to_string(),
                    });
                    let action = Action::TypeText {
                        text: typed.clone(),
                        alias,
                    };
                    let call = ActCall::TypeText {
                        text: typed,
                        alias,
                    };
                    self.act_intent(&ctx, &action, call, lang).await;
                    return;
                }
                if let Some((clicked, lang)) = self.intents.find_click_text(&text) {
                    info!("intent: {CLICK_TEXT}");
                    self.emit(Event::Intent {
                        name: CLICK_TEXT.to_string(),
                    });
                    let action = Action::ClickText(clicked.clone());
                    self.act_intent(&ctx, &action, ActCall::ClickText(clicked), lang).await;
                    return;
                }
                if let Some((field, value, lang)) = self.intents.find_fill_field(&text) {
                    info!("intent: {FILL_FIELD}");
                    self.emit(Event::Intent {
                        name: FILL_FIELD.to_string(),
                    });
                    let action = Action::FillField {
                        field: field.clone(),
                        value: value.clone(),
                    };
                    let call = ActCall::FillField { field, value };
                    self.act_intent(&ctx, &action, call, lang).await;
                    return;
                }
            }
            if self.mode() == Mode::Normal
                && let Some((scope, query, lang)) = self.intents.find_web_search(&text)
                && omasky_policy::valid_query(&query)
            {
                info!("intent: {WEB_SEARCH}");
                self.emit(Event::Intent {
                    name: WEB_SEARCH.to_string(),
                });
                self.web_search_intent(&ctx, scope, query, lang).await;
                return;
            }
            if let Some(runner) = &self.runner {
                self.ask_agent(runner, &ctx, &text).await;
                return;
            }
            let lang = self.cfg.general.language;
            let autonomy = self.autonomy();
            let echo = if autonomy != Autonomy::Confirm {
                autonomy::echo_blocked(autonomy, lang).to_string()
            } else {
                match lang {
                    Lang::PtBr => format!("Você disse: {text}"),
                    Lang::EnUs => format!("You said: {text}"),
                }
            };
            self.reply(&ctx, &echo).await;
            return;
        };
        info!("intent: {}", intent.name);
        self.emit(Event::Intent {
            name: intent.name.to_string(),
        });
        match &intent.action {
            Action::Exec { argv, detach } => {
                if let Decision::Deny(reason) = self.policy.check(&intent.action) {
                    self.fail(&ctx, reason);
                    return;
                }
                if self.autonomy() != Autonomy::Confirm {
                    self.plan_reply(&ctx, Step::command(), INTENT_SOURCE, "exec", "write")
                        .await;
                    return;
                }
                if !self.advance(&ctx, State::Executing) {
                    return;
                }
                self.emit_step(Step::command());
                match self.exec.run(argv, *detach, &ctx.token).await {
                    Ok(()) => {}
                    Err(HandsError::Cancelled) => return,
                    Err(e) => {
                        self.fail(&ctx, e.to_string());
                        return;
                    }
                }
            }
            Action::Desktop(op) => {
                self.desktop_intent(&ctx, intent, *op, lang).await;
                return;
            }
            Action::ReadScreen(target) => {
                self.screen_intent(&ctx, intent, *target, lang).await;
                return;
            }
            Action::ReadPage => {
                self.read_page_intent(&ctx, intent, lang).await;
                return;
            }
            Action::ReadTmux => {
                self.read_tmux_intent(&ctx, intent, lang).await;
                return;
            }
            Action::ReadWorkspace(ws) => {
                self.workspace_intent(&ctx, intent, *ws, lang).await;
                return;
            }
            Action::ReadWindow(alias) => {
                self.window_intent(&ctx, intent, *alias, lang).await;
                return;
            }
            Action::ListFolder(key) => {
                self.folder_intent(&ctx, intent, *key, lang).await;
                return;
            }
            Action::StopListening => {}
            // Já tratada no início; sem `[modes]` a frase nem chega aqui.
            Action::SetMode(_) => {
                self.finish(&ctx);
                return;
            }
            Action::SetAutonomy(switch) => {
                self.autonomy_turn(&ctx, *switch, lang).await;
                return;
            }
            Action::TypeText { text, alias } => {
                let call = ActCall::TypeText {
                    text: text.clone(),
                    alias: *alias,
                };
                self.act_intent(&ctx, &intent.action, call, lang).await;
                return;
            }
            Action::SendShortcut(shortcut) => {
                self.act_intent(&ctx, &intent.action, ActCall::Shortcut(*shortcut), lang)
                    .await;
                return;
            }
            Action::ClickText(text) => {
                self.act_intent(&ctx, &intent.action, ActCall::ClickText(text.clone()), lang)
                    .await;
                return;
            }
            Action::FillField { field, value } => {
                let call = ActCall::FillField {
                    field: field.clone(),
                    value: value.clone(),
                };
                self.act_intent(&ctx, &intent.action, call, lang).await;
                return;
            }
            Action::RunTask(id) => {
                self.task_intent(&ctx, intent, id, lang).await;
                return;
            }
            // Exaustividade: o `intents.toml` não cria `WebSearch` (só a extração local e a
            // ferramenta `web_search` do agente a produzem), mas o `match` cobre a variante.
            Action::WebSearch { scope, query } => {
                self.web_search_intent(&ctx, *scope, query.clone(), lang)
                    .await;
                return;
            }
        }
        self.reply(&ctx, intent.reply(lang)).await;
    }

    /// Modo notas: grava a frase como linha do dia. O texto nunca sai daqui: nem evento, nem
    /// fala, nem modelo; só o status auditável e, nas recusas, a frase fixa.
    async fn note_turn(&self, ctx: &Ctx, text: String) {
        if !self.advance(ctx, State::Executing) {
            return;
        }
        let lang = self.cfg.general.language;
        // Última chance de a troca de modo ou a interrupção valerem antes de gravar em disco.
        let still_notes = {
            let g = self.lock();
            let current = g.turn.as_ref().map(|t| t.id) == Some(ctx.id);
            !ctx.token.is_cancelled() && current && g.mode == Mode::Notes
        };
        if !still_notes {
            return;
        }
        let saved = match self.notes.clone() {
            Some(notes) => tokio::task::spawn_blocking(move || notes.append(&text))
                .await
                .unwrap_or(Err(NotesError::Io)),
            None => Err(NotesError::Io),
        };
        let (status, refusal) = match saved {
            Ok(NoteOutcome::Saved) => ("saved", None),
            Ok(NoteOutcome::Ignored) => ("ignored", None),
            Err(NotesError::LineTooLong) => ("refused_line", Some(modes::line_too_long(lang))),
            Err(NotesError::DayFull) => ("refused_day", Some(modes::day_full(lang))),
            Err(_) => ("failed", Some(modes::note_failed(lang))),
        };
        self.action_event("notes", "note", "write", status);
        match refusal {
            Some(phrase) => self.reply(ctx, phrase).await,
            None => self.finish(ctx),
        }
    }

    /// Pesquisa na web: em `confirm` executa direto pelo executor; em `dry-run`/`guide` só
    /// planeja. O termo nunca vai a evento, fala, log nem mensagem de erro.
    async fn web_search_intent(&self, ctx: &Ctx, scope: SearchScope, query: String, lang: Lang) {
        if self.autonomy() != Autonomy::Confirm {
            self.plan_reply(ctx, Step::web_search(), INTENT_SOURCE, WEB_SEARCH, "write")
                .await;
            return;
        }
        let argv = match omasky_policy::search_argv(scope, &query) {
            Ok(argv) => argv,
            Err(_) => {
                self.reply(ctx, search_failed(lang)).await;
                return;
            }
        };
        if !self.advance(ctx, State::Executing) {
            return;
        }
        self.emit_step(Step::web_search());
        match self.exec.run(&argv, true, &ctx.token).await {
            Ok(()) => {
                self.action_event(INTENT_SOURCE, WEB_SEARCH, "write", "executed");
                self.reply(ctx, &announce(WEB_SEARCH, lang)).await;
            }
            Err(HandsError::Cancelled) => {}
            Err(_) => {
                self.action_event(INTENT_SOURCE, WEB_SEARCH, "write", "failed");
                self.reply(ctx, search_failed(lang)).await;
            }
        }
    }

    /// Ação nos apps: em `confirm` pede o "sim" com frase fixa; em `dry-run`/`guide`
    /// só mostra o passo fixo. Nada é executado antes da confirmação.
    async fn act_intent(
        self: &Arc<Self>,
        ctx: &Ctx,
        action: &Action,
        call: ActCall,
        lang: Lang,
    ) {
        if let Decision::Deny(reason) = self.policy.check(action) {
            self.fail(ctx, reason);
            return;
        }
        let name = act_audit_name(call.tool(), call.alias());
        if self.autonomy() != Autonomy::Confirm {
            self.plan_reply(ctx, call.step(), INTENT_SOURCE, &name, "dangerous")
                .await;
            return;
        }
        let req = PendingSpec {
            kind: PendingKind::Act(call),
            name,
            source: INTENT_SOURCE.to_string(),
            lang,
        };
        self.ask_confirmation(ctx, req, None).await;
    }

    /// Intent de janela ou workspace: executa com a fala fixa ou pede confirmação.
    async fn desktop_intent(
        self: &Arc<Self>,
        ctx: &Ctx,
        intent: &Intent,
        op: DesktopOp,
        lang: Lang,
    ) {
        if let Decision::Deny(reason) = self.policy.check(&intent.action) {
            self.fail(ctx, reason);
            return;
        }
        let (cmd, name) = (op_to_cmd(&op), op_name(op));
        if self.autonomy() != Autonomy::Confirm {
            self.plan_reply(
                ctx,
                Step::desktop(&op),
                INTENT_SOURCE,
                name,
                risk_name(&cmd),
            )
            .await;
            return;
        }
        if needs_confirmation(&cmd) {
            let req = PendingSpec {
                kind: PendingKind::Hypr(cmd),
                name: name.to_string(),
                source: INTENT_SOURCE.to_string(),
                lang,
            };
            self.ask_confirmation(ctx, req, None).await;
            return;
        }
        if !self.advance(ctx, State::Executing) {
            return;
        }
        self.emit_step(Step::desktop(&op));
        match self.desktop.dispatch(&cmd, &ctx.token).await {
            Ok(()) => {
                self.action_event(INTENT_SOURCE, name, risk_name(&cmd), "executed");
                // Intent do usuário fala o próprio `reply`; embutida, o anúncio fixo.
                let spoken = match intent.origin() {
                    Origin::User => intent.reply(lang).to_string(),
                    Origin::Builtin => announce(name, lang),
                };
                self.reply(ctx, &spoken).await;
            }
            Err(HandsError::Cancelled) => {}
            Err(e) => {
                self.action_event(INTENT_SOURCE, name, risk_name(&cmd), "failed");
                self.fail(ctx, e.to_string());
            }
        }
    }

    /// "Leia a tela": local roda direto; com provider remoto pede o "sim" antes de capturar.
    async fn screen_intent(
        self: &Arc<Self>,
        ctx: &Ctx,
        intent: &Intent,
        target: ScreenTarget,
        lang: Lang,
    ) {
        if let Decision::Deny(reason) = self.policy.check(&intent.action) {
            self.fail(ctx, reason);
            return;
        }
        if self.autonomy() != Autonomy::Confirm {
            self.plan_reply(ctx, Step::read_screen(), INTENT_SOURCE, READ_SCREEN, "read")
                .await;
            return;
        }
        let Some(runner) = self.vision_runner() else {
            self.reply(ctx, vision::disabled(lang)).await;
            return;
        };
        if runner.describe(VISION).is_some_and(|i| i.remote) {
            let req = PendingSpec {
                kind: PendingKind::ReadScreen(target),
                name: READ_SCREEN.to_string(),
                source: INTENT_SOURCE.to_string(),
                lang,
            };
            self.ask_confirmation(ctx, req, None).await;
        } else if self.advance(ctx, State::Executing) {
            self.ask_vision(ctx, lang, target.into(), None).await;
        }
    }

    /// "Leia o tmux": local é lido direto; com provider remoto pergunta antes.
    async fn read_tmux_intent(
        self: &Arc<Self>,
        ctx: &Ctx,
        intent: &Intent,
        lang: Lang,
    ) {
        if let Decision::Deny(reason) = self.policy.check(&intent.action) {
            self.fail(ctx, reason);
            return;
        }
        if self.autonomy() != Autonomy::Confirm {
            self.plan_reply(ctx, Step::read_tmux(), INTENT_SOURCE, READ_TMUX, "read")
                .await;
            return;
        }
        let Some(runner) = self.vision_runner() else {
            self.reply(ctx, vision::disabled(lang)).await;
            return;
        };
        if runner.describe(VISION).is_some_and(|i| i.remote) {
            let req = PendingSpec {
                kind: PendingKind::ReadTmux,
                name: READ_TMUX.to_string(),
                source: INTENT_SOURCE.to_string(),
                lang,
            };
            self.ask_confirmation(ctx, req, None).await;
        } else if self.advance(ctx, State::Executing) {
            self.ask_vision(ctx, lang, GrantTarget::Tmux, None).await;
        }
    }

    /// "Leia a página": local lê a seleção direto; com provider remoto pergunta antes.
    async fn read_page_intent(
        self: &Arc<Self>,
        ctx: &Ctx,
        intent: &Intent,
        lang: Lang,
    ) {
        if let Decision::Deny(reason) = self.policy.check(&intent.action) {
            self.fail(ctx, reason);
            return;
        }
        if self.autonomy() != Autonomy::Confirm {
            self.plan_reply(
                ctx,
                Step::read_page(),
                INTENT_SOURCE,
                READ_PAGE_TEXT,
                "read",
            )
            .await;
            return;
        }
        let Some(runner) = self.vision_runner() else {
            self.reply(ctx, vision::disabled(lang)).await;
            return;
        };
        if runner.describe(VISION).is_some_and(|i| i.remote) {
            let req = PendingSpec {
                kind: PendingKind::ReadPage,
                name: READ_PAGE_TEXT.to_string(),
                source: INTENT_SOURCE.to_string(),
                lang,
            };
            self.ask_confirmation(ctx, req, None).await;
        } else if self.advance(ctx, State::Executing) {
            self.ask_vision(ctx, lang, GrantTarget::Page, None).await;
        }
    }

    /// "Analisa workspace N": o `probe` (sem modelo, sem título, sem captura) decide o que fazer.
    /// Local lê direto; remoto pergunta antes de qualquer captura (e da listagem, com títulos).
    /// Fora do modo normal esta intent nem chega aqui.
    async fn workspace_intent(self: &Arc<Self>, ctx: &Ctx, intent: &Intent, ws: u8, lang: Lang) {
        if let Decision::Deny(reason) = self.policy.check(&intent.action) {
            self.fail(ctx, reason);
            return;
        }
        if self.autonomy() != Autonomy::Confirm {
            self.plan_reply(
                ctx,
                Step::analyze_workspace(ws),
                INTENT_SOURCE,
                &workspace_name(ws),
                "read",
            )
            .await;
            return;
        }
        let Some(runner) = self.vision_runner() else {
            self.reply(ctx, vision::disabled(lang)).await;
            return;
        };
        self.workspace_flow(ctx, runner, ws, lang).await;
    }

    /// O `probe` do workspace decide: lista, leitura passiva ou pergunta (ver `workspace_intent`).
    async fn workspace_flow(self: &Arc<Self>, ctx: &Ctx, runner: &Arc<Runner>, ws: u8, lang: Lang) {
        let remote = runner.describe(VISION).is_some_and(|i| i.remote);
        let route = if runner.vision_uses_images() {
            CaptureRoute::Image
        } else {
            CaptureRoute::Ocr
        };
        let probe = match self.screen.probe_workspace(ws, &ctx.token).await {
            Ok(probe) => probe,
            Err(HandsError::Cancelled) => return,
            Err(_) => {
                warn!("sondagem do workspace falhou");
                self.reply(ctx, vision::read_failed(lang)).await;
                return;
            }
        };
        if probe.windows == 0 {
            self.reply(ctx, vision::workspace_empty(lang)).await;
            return;
        }
        // Sem janela legível (ou não visível) só a lista sai; nunca há captura.
        let list_only = !probe.visible || probe.readable == 0;
        let plan = WorkspacePlan {
            grant: if list_only {
                GrantTarget::WorkspaceList(ws)
            } else {
                GrantTarget::Workspace(ws, route)
            },
            reveal: (!probe.visible).then_some(remote),
        };
        if remote && (!list_only || self.window_titles) {
            let req = PendingSpec {
                kind: PendingKind::ReadWorkspace(plan),
                name: workspace_name(ws),
                source: INTENT_SOURCE.to_string(),
                lang,
            };
            self.ask_confirmation(ctx, req, None).await;
        } else if self.advance(ctx, State::Executing) {
            self.ask_vision(ctx, lang, plan.grant, plan.reveal).await;
        }
    }

    /// "Analisa o navegador/terminal/editor": `locate_window` (sem modelo, sem título) decide.
    /// Sem janela, fala fixa. Visível: local lê direto; remoto pergunta antes da captura.
    /// Em outro workspace, cai no fluxo do workspace (reveal opt-in e consentimento existentes).
    async fn window_intent(
        self: &Arc<Self>,
        ctx: &Ctx,
        intent: &Intent,
        alias: WindowAlias,
        lang: Lang,
    ) {
        if let Decision::Deny(reason) = self.policy.check(&intent.action) {
            self.fail(ctx, reason);
            return;
        }
        if self.autonomy() != Autonomy::Confirm {
            self.plan_reply(
                ctx,
                Step::analyze_window(),
                INTENT_SOURCE,
                READ_WINDOW,
                "read",
            )
            .await;
            return;
        }
        let Some(runner) = self.vision_runner() else {
            self.reply(ctx, vision::disabled(lang)).await;
            return;
        };
        let probe = match self.screen.locate_window(alias, &ctx.token).await {
            Ok(probe) => probe,
            Err(HandsError::Cancelled) => return,
            Err(_) => {
                warn!("busca de janela falhou");
                self.reply(ctx, vision::read_failed(lang)).await;
                return;
            }
        };
        match probe {
            WindowProbe::NotFound => self.reply(ctx, vision::window_not_found(lang)).await,
            WindowProbe::OtherWorkspace(ws) => self.workspace_flow(ctx, runner, ws, lang).await,
            WindowProbe::Visible if runner.describe(VISION).is_some_and(|i| i.remote) => {
                let req = PendingSpec {
                    kind: PendingKind::ReadWindow(alias),
                    name: window_audit_name(alias),
                    source: INTENT_SOURCE.to_string(),
                    lang,
                };
                self.ask_confirmation(ctx, req, None).await;
            }
            WindowProbe::Visible => {
                if self.advance(ctx, State::Executing) {
                    self.ask_vision(ctx, lang, alias.into(), None).await;
                }
            }
        }
    }

    /// "O que tem em Downloads": a chave é fixa, o modelo não decide listar. Local lista direto;
    /// remoto pergunta antes (frase fixa, sem nome de pasta). Nada de nome vai a evento.
    async fn folder_intent(
        self: &Arc<Self>,
        ctx: &Ctx,
        intent: &Intent,
        key: FolderKey,
        lang: Lang,
    ) {
        if let Decision::Deny(reason) = self.policy.check(&intent.action) {
            self.fail(ctx, reason);
            return;
        }
        if self.autonomy() != Autonomy::Confirm {
            self.plan_reply(
                ctx,
                Step::list_folder(),
                INTENT_SOURCE,
                &folder_audit_name(key),
                "read",
            )
            .await;
            return;
        }
        let Some(runner) = self.vision_runner() else {
            self.reply(ctx, vision::disabled(lang)).await;
            return;
        };
        if self.folder_root(key).is_none() {
            self.reply(ctx, vision::folder_not_found(lang)).await;
            return;
        }
        if runner.describe(VISION).is_some_and(|i| i.remote) {
            let req = PendingSpec {
                kind: PendingKind::ListFolder(key),
                name: folder_audit_name(key),
                source: INTENT_SOURCE.to_string(),
                lang,
            };
            self.ask_confirmation(ctx, req, None).await;
        } else if self.advance(ctx, State::Executing) {
            self.ask_vision(ctx, lang, GrantTarget::Folder(key), None)
                .await;
        }
    }

    /// Raiz permitida (existente) cujo nome de diretório pertence à chave.
    fn folder_root(&self, key: FolderKey) -> Option<PathBuf> {
        self.cfg
            .folders
            .allow_roots(&config::home())
            .into_iter()
            .find(|r| {
                r.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| key.dir_names().contains(&n.to_lowercase().as_str()))
            })
    }

    /// Fala o resumo da pasta; se ele cita um nome exato da listagem, troca pela contagem fixa.
    /// O filtro usa a MESMA listagem que o modelo viu (guardada pelo host), sem reler a pasta.
    async fn reply_folder_summary(&self, ctx: &Ctx, lang: Lang, _key: FolderKey, summary: &str) {
        let listing = self.grant.take_listing();
        match listing {
            Some(l) if vision::mentions_listed_name(summary, &l) => {
                self.reply(ctx, &vision::names_redacted(lang, &l)).await;
            }
            Some(_) => self.reply(ctx, summary).await,
            // Sem como conferir os nomes, nada do resumo é falado.
            None => self.reply(ctx, vision::folder_not_found(lang)).await,
        }
    }

    /// O runner, se o agente `vision` estiver ativo.
    fn vision_runner(&self) -> Option<&Arc<Runner>> {
        self.runner.as_ref().filter(|r| r.has_agent(VISION))
    }

    /// Roda o agente `vision` com a tarefa fixa e o `grant` de uma leitura (o `ctx` está em
    /// `Executing`). O texto lido nunca vai a evento, log nem histórico: só o resumo é falado.
    /// `reveal`: depois de uma listagem bem-sucedida, o resumo vem junto da pergunta do `reveal`.
    async fn ask_vision(
        self: &Arc<Self>,
        ctx: &Ctx,
        lang: Lang,
        grant: GrantTarget,
        reveal: Option<bool>,
    ) {
        let Some(runner) = self.vision_runner() else {
            self.reply(ctx, vision::disabled(lang)).await;
            return;
        };
        if let Some(info) = runner.describe(VISION) {
            self.emit(Event::Provider {
                agent: VISION.to_string(),
                provider: info.provider,
                model: info.model,
                remote: info.remote,
            });
        }
        // A resposta deste turno deriva de leitura de tela: o passo sensível sai antes de
        // qualquer `reply`.
        self.emit_step(match grant {
            GrantTarget::Screen | GrantTarget::ActiveWindow => Step::read_screen(),
            GrantTarget::Workspace(ws, _)
            | GrantTarget::WorkspaceList(ws)
            | GrantTarget::WorkspaceReveal(ws, _) => Step::analyze_workspace(ws),
            GrantTarget::Window(_) => Step::analyze_window(),
            GrantTarget::Folder(_) => Step::list_folder(),
            GrantTarget::Tmux => Step::read_tmux(),
            GrantTarget::Page => Step::read_page(),
            GrantTarget::TmuxSend => Step::tmux_send(),
            GrantTarget::TypeText => Step::type_text(),
            GrantTarget::Shortcut => Step::send_shortcut(),
            GrantTarget::ClickText => Step::click_text(),
            GrantTarget::FillField => Step::fill_field(),
        });
        let task = match grant {
            GrantTarget::Folder(key) => match self.folder_root(key) {
                Some(root) => vision::folder_task(lang, &root.display().to_string()),
                None => {
                    self.reply(ctx, vision::folder_not_found(lang)).await;
                    return;
                }
            },
            _ => vision_task(lang, grant),
        };
        let (tool, name, risk) = read_audit(grant);
        let hide = match self.hide_bar_for_action(&ctx.token).await {
            Ok(guard) => guard,
            Err(HandsError::Cancelled) => return,
            Err(_) => {
                self.action_event(VISION, &name, risk, "failed");
                self.reply(ctx, bar_hide_failed(lang)).await;
                return;
            }
        };
        let (result, consumed, restore_failed) = {
            let _grant = self.grant.arm(grant);
            let result = runner.run(VISION, &task, &ctx.token).await;
            (result, self.grant.consumed(), self.grant.restore_failed())
        };
        drop(hide);
        let failure = if restore_failed {
            vision::restore_failed(lang)
        } else {
            vision::read_failed(lang)
        };
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(RunError::Cancelled) => {
                if consumed && restore_failed {
                    // Cancelado sem conseguir devolver o estado: deixa a trilha e avisa.
                    self.action_event(VISION, &name, risk, "restore_failed");
                    self.reply(ctx, failure).await;
                }
                return;
            }
            Err(_) => {
                warn!("leitura de tela falhou");
                if consumed {
                    // A leitura pode ter ocorrido: deixa a trilha, sem texto.
                    let status = if restore_failed {
                        "restore_failed"
                    } else {
                        "failed"
                    };
                    self.action_event(VISION, &name, risk, status);
                }
                self.reply(ctx, failure).await;
                return;
            }
        };
        let read_ok = outcome.tools.iter().any(|t| t.tool == tool && t.ok);
        for t in outcome.tools {
            if t.tool == tool {
                let status = match (t.ok, restore_failed) {
                    (true, _) => "executed",
                    (false, true) => "restore_failed",
                    (false, false) => "failed",
                };
                self.action_event(&t.agent, &name, risk, status);
            }
            self.emit(Event::Tool {
                agent: t.agent,
                name: t.tool,
                ok: t.ok,
            });
        }
        if !read_ok {
            self.reply(ctx, failure).await;
            return;
        }
        let reveal_route = match grant {
            GrantTarget::Workspace(_, route) => route,
            _ if runner.vision_uses_images() => CaptureRoute::Image,
            _ => CaptureRoute::Ocr,
        };
        match (reveal, grant) {
            (Some(remote), GrantTarget::Workspace(ws, route)) => {
                let req = PendingSpec {
                    kind: PendingKind::RevealWorkspace { ws, remote, route },
                    name: reveal_name(ws),
                    source: INTENT_SOURCE.to_string(),
                    lang,
                };
                let summary = bounded_summary(&outcome.text);
                self.ask_confirmation(ctx, req, Some(summary)).await;
            }
            (Some(remote), GrantTarget::WorkspaceList(ws)) => {
                let req = PendingSpec {
                    kind: PendingKind::RevealWorkspace {
                        ws,
                        remote,
                        route: reveal_route,
                    },
                    name: reveal_name(ws),
                    source: INTENT_SOURCE.to_string(),
                    lang,
                };
                let summary = bounded_summary(&outcome.text);
                self.ask_confirmation(ctx, req, Some(summary)).await;
            }
            (_, GrantTarget::Folder(key)) => {
                self.reply_folder_summary(ctx, lang, key, &outcome.text)
                    .await;
            }
            _ => self.reply(ctx, &outcome.text).await,
        }
    }

    /// Entrega a frase ao orquestrador e fala a resposta final.
    async fn ask_agent(self: &Arc<Self>, runner: &Runner, ctx: &Ctx, text: &str) {
        // O orchestrator é anunciado antes de enviar o texto; os sub-agentes, assim que se
        // sabe quais rodaram. Todos antes de falar.
        if let Some(info) = runner.describe(ORCHESTRATOR) {
            self.emit(Event::Provider {
                agent: ORCHESTRATOR.to_string(),
                provider: info.provider,
                model: info.model,
                remote: info.remote,
            });
        }
        let dry = self.autonomy() != Autonomy::Confirm;
        let result = if dry {
            runner.run_dry(ORCHESTRATOR, text, &ctx.token).await
        } else {
            runner.run(ORCHESTRATOR, text, &ctx.token).await
        };
        let lang = self.cfg.general.language;
        match result {
            Ok(outcome) => {
                for a in outcome
                    .agents
                    .into_iter()
                    .filter(|a| a.agent != ORCHESTRATOR)
                {
                    self.emit(Event::Provider {
                        agent: a.agent,
                        provider: a.provider,
                        model: a.model,
                        remote: a.remote,
                    });
                }
                let mut announced = Vec::new();
                let mut write_failed = false;
                let mut search_failed_action = false;
                let mut open_url_failed_action = false;
                let mut planned_spoken = Vec::new();
                for p in outcome.planned {
                    let risk = match p.effect {
                        ToolEffect::Read => "read",
                        ToolEffect::Write => "write",
                        ToolEffect::Dangerous => "dangerous",
                    };
                    let spoken = self.emit_plan(tool_step(&p.tool), &p.agent, &p.tool, risk);
                    planned_spoken.push(spoken);
                }
                for t in outcome.tools {
                    if t.effect == ToolEffect::Write {
                        let status = if t.ok { "executed" } else { "failed" };
                        self.action_event(&t.agent, &t.tool, "write", status);
                        if t.ok {
                            announced.push(announce(&t.tool, lang));
                        } else if t.tool == WEB_SEARCH {
                            search_failed_action = true;
                        } else if t.tool == OPEN_URL {
                            open_url_failed_action = true;
                        } else {
                            write_failed = true;
                        }
                    }
                    self.emit_step(tool_step(&t.tool));
                    if !dry {
                        self.emit(Event::Tool {
                            agent: t.agent,
                            name: t.tool,
                            ok: t.ok,
                        });
                    }
                }
                // O texto do modelo só é falado se não houve ação nem pedido no turno.
                let announced = (!announced.is_empty()).then(|| announced.join(" "));
                if let Some(c) = outcome.confirmations.into_iter().next() {
                    if c.tool == RUN_TASK {
                        self.task_from_agent(ctx, c.agent, &c.args, announced).await;
                        return;
                    }
                    if c.tool == TMUX_SEND {
                        match tmux_send_args(&c.args) {
                            Ok((target, text)) => {
                                let req = PendingSpec {
                                    kind: PendingKind::TmuxSend { target, text },
                                    name: TMUX_SEND.to_string(),
                                    source: c.agent,
                                    lang,
                                };
                                self.ask_confirmation(ctx, req, announced).await;
                            }
                            Err(_) => self.fail(ctx, "pedido de confirmação inválido".into()),
                        }
                        return;
                    }
                    if matches!(
                        c.tool.as_str(),
                        TYPE_TEXT | SEND_SHORTCUT | CLICK_TEXT | FILL_FIELD
                    ) {
                        let parsed = match c.tool.as_str() {
                            TYPE_TEXT => type_text_args(&c.args)
                                .map(|(text, alias)| ActCall::TypeText { text, alias }),
                            SEND_SHORTCUT => shortcut_args(&c.args).map(ActCall::Shortcut),
                            CLICK_TEXT => click_text_args(&c.args).map(ActCall::ClickText),
                            _ => fill_field_args(&c.args)
                                .map(|(field, value)| ActCall::FillField { field, value }),
                        };
                        match parsed {
                            Ok(call) => {
                                let name = act_audit_name(call.tool(), call.alias());
                                let req = PendingSpec {
                                    kind: PendingKind::Act(call),
                                    name,
                                    source: c.agent,
                                    lang,
                                };
                                self.ask_confirmation(ctx, req, announced).await;
                            }
                            Err(_) => self.fail(ctx, "pedido de confirmação inválido".into()),
                        }
                        return;
                    }
                    match cmd_from_tool(&c.tool, &c.args) {
                        Ok(cmd) if needs_confirmation(&cmd) => {
                            let req = PendingSpec {
                                kind: PendingKind::Hypr(cmd),
                                name: c.tool,
                                source: c.agent,
                                lang,
                            };
                            self.ask_confirmation(ctx, req, announced).await;
                        }
                        Ok(_) => self.fail(ctx, "pedido de confirmação inválido".into()),
                        Err(e) => self.fail(ctx, e),
                    }
                    return;
                }
                // Ação que falhou sem nenhum anúncio: frase fixa, nunca o texto livre do modelo.
                let spoken = if !planned_spoken.is_empty() {
                    planned_spoken.join(" ")
                } else {
                    match announced {
                        Some(a) => a,
                        None if search_failed_action => search_failed(lang).to_string(),
                        None if open_url_failed_action => open_url_failed(lang).to_string(),
                        None if write_failed => action_failed(lang).to_string(),
                        None => outcome.text,
                    }
                };
                self.reply(ctx, &spoken).await;
            }
            Err(RunError::Cancelled) => {}
            Err(RunError::ToolLimit { .. }) => {
                info!("turno encerrado pelo limite de ferramentas do agente");
                self.reply(ctx, agent_limit_text(lang, false)).await;
            }
            Err(RunError::Timeout(_)) => {
                info!("turno encerrado pelo tempo limite do agente");
                self.reply(ctx, agent_limit_text(lang, true)).await;
            }
            Err(e) => self.fail(ctx, e.to_string()),
        }
    }

    async fn reply(&self, ctx: &Ctx, text: &str) {
        if self.advance(ctx, State::Speaking) {
            self.speak_and_finish(ctx, text).await;
        }
    }

    async fn speak_and_finish(&self, ctx: &Ctx, text: &str) {
        if self.speak(ctx, text).await {
            tokio::task::yield_now().await;
            self.finish(ctx);
        }
    }

    /// Emite e fala o texto. `false`: cancelado ou falhou (o erro já foi tratado).
    async fn speak(&self, ctx: &Ctx, text: &str) -> bool {
        // Em reunião nada sai: nem evento `reply` nem TTS.
        // Modo e cancelamento são conferidos sob o mesmo lock, antes de emitir.
        {
            let g = self.lock();
            if ctx.token.is_cancelled() {
                return false;
            }
            if g.mode == Mode::Meeting {
                return true;
            }
            self.emit(Event::Reply {
                text: text.to_string(),
            });
        }
        if self.cfg.mouth.enabled {
            match self.tts.speak(text, &ctx.token).await {
                Ok(()) => {}
                Err(MouthError::Cancelled) => return false,
                Err(e) => {
                    self.fail(ctx, e.to_string());
                    return false;
                }
            }
        }
        true
    }

    // --- socket -----------------------------------------------------------------------

    pub async fn serve(self: Arc<Self>, listener: UnixListener, uid: u32) {
        let listener = std::sync::Arc::new(listener);
        self.clone().serve_shared(listener, uid).await;
    }

    /// Como `serve`, mas o socket continua aberto para o daemon reconstruído no reload.
    pub async fn serve_shared(
        self: Arc<Self>,
        listener: std::sync::Arc<UnixListener>,
        uid: u32,
    ) {
        let watcher = self.clone();
        tokio::spawn(async move { watcher.watch_overlay().await });
        loop {
            tokio::select! {
                _ = self.shutdown.cancelled() => break,
                _ = self.reload.notified(), if self.reloading.load(std::sync::atomic::Ordering::SeqCst) => break,
                r = listener.accept() => match r {
                    Ok((stream, _)) => {
                        if stream.peer_cred().map(|c| c.uid()).ok() != Some(uid) {
                            warn!("conexão de outro usuário recusada");
                            continue;
                        }
                        let this = self.clone();
                        tokio::spawn(async move { this.connection(stream).await });
                    }
                    Err(e) => warn!("accept: {e}"),
                }
            }
        }
    }

    async fn connection(self: Arc<Self>, stream: UnixStream) {
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        loop {
            let mut line = String::new();
            match (&mut reader)
                .take(MAX_LINE as u64 + 1)
                .read_line(&mut line)
                .await
            {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            if line.len() > MAX_LINE {
                let _ = send(
                    &mut write,
                    &Response::Error {
                        message: "pedido grande demais".into(),
                    },
                )
                .await;
                return;
            }
            let req: Request = match serde_json::from_str(line.trim()) {
                Ok(r) => r,
                Err(e) => {
                    if send(
                        &mut write,
                        &Response::Error {
                            message: format!("pedido inválido: {e}"),
                        },
                    )
                    .await
                    .is_err()
                    {
                        return;
                    }
                    continue;
                }
            };
            if req == Request::Events {
                self.stream_events(&mut write).await;
                return;
            }
            let resp = self.handle(req).await;
            if send(&mut write, &resp).await.is_err() {
                return;
            }
        }
    }

    async fn stream_events(&self, write: &mut tokio::net::unix::OwnedWriteHalf) {
        let mut rx = self.events.subscribe();
        if send(
            write,
            &Event::State {
                state: self.state(),
            },
        )
        .await
        .is_err()
        {
            return;
        }
        if self.cfg.modes.enabled
            && send(write, &Event::Mode { mode: self.mode() })
                .await
                .is_err()
        {
            return;
        }
        let autonomy = self.autonomy();
        if autonomy != Autonomy::Confirm
            && send(write, &Event::Autonomy { mode: autonomy })
                .await
                .is_err()
        {
            return;
        }
        if self.cfg.overlay.enabled
            && send(
                write,
                &Event::Overlay {
                    on: self.overlay_on(),
                },
            )
            .await
            .is_err()
        {
            return;
        }
        if self.bar_visible()
            && send(
                write,
                &Event::Bar {
                    open: true,
                    hidden: false,
                },
            )
            .await
            .is_err()
        {
            return;
        }
        loop {
            tokio::select! {
                _ = self.shutdown.cancelled() => return,
                r = rx.recv() => match r {
                    Ok(e) => if send(write, &e).await.is_err() { return },
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        }
    }
}

async fn send<T: serde::Serialize>(
    write: &mut tokio::net::unix::OwnedWriteHalf,
    value: &T,
) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    write.write_all(&bytes).await
}

/// Uid do processo atual (dono de `/proc/self`).
fn current_uid() -> std::io::Result<u32> {
    Ok(std::fs::metadata("/proc/self")?.uid())
}

fn refuse(msg: String) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::PermissionDenied, msg)
}

/// Cria o socket com permissão só do usuário. Recusa se já houver um daemon respondendo.
/// Devolve também o uid dono do diretório, usado para conferir quem conecta.
/// O diretório fica 0700 e do uid atual antes do bind, então ninguém mais chega ao socket
/// mesmo na janela entre o bind e o chmod 0600.
pub fn bind_socket(path: &Path) -> std::io::Result<(UnixListener, u32)> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("caminho de socket sem diretório"))?;
    let me = current_uid()?;
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if !meta.is_dir() || meta.uid() != me {
                return Err(refuse(format!(
                    "{} não é um diretório do usuário atual",
                    dir.display()
                )));
            }
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        Err(e) => return Err(e),
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() || meta.uid() != me {
                return Err(refuse(format!(
                    "{} existe e não é um socket do usuário atual; não será removido",
                    path.display()
                )));
            }
            if std::os::unix::net::UnixStream::connect(path).is_ok() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AddrInUse,
                    "já existe um omasky em execução",
                ));
            }
            std::fs::remove_file(path)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok((listener, std::fs::metadata(dir)?.uid()))
}

#[cfg(test)]
mod bind_socket_tests {
    use super::*;

    #[tokio::test]
    async fn arquivo_comum_nao_e_removido() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("omasky.sock");
        std::fs::write(&path, b"dados").unwrap();
        let err = bind_socket(&path).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read(&path).unwrap(), b"dados");
    }

    #[tokio::test]
    async fn diretorio_que_nao_e_diretorio_ou_de_outro_dono_e_recusado() {
        let tmp = tempfile::tempdir().unwrap();
        // pai que é arquivo comum: recusado
        let file = tmp.path().join("arq");
        std::fs::write(&file, b"x").unwrap();
        assert!(bind_socket(&file.join("s.sock")).is_err());
        // /proc pertence ao root: recusado e sem chmod
        if current_uid().unwrap() != 0 {
            let err = bind_socket(Path::new("/proc/omasky.sock")).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        }
    }

    #[tokio::test]
    async fn socket_orfao_e_substituido_e_dir_fica_0700() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sub/omasky.sock");
        drop(bind_socket(&path).unwrap().0);
        let (_l, _) = bind_socket(&path).unwrap();
        let mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::autonomy::Autonomy;
    use crate::host::DesktopHost;
    use async_trait::async_trait;
    use omasky_brain::agents::AgentsFile;
    use omasky_brain::providers::{
        ChatRequest, ChatResponse, LlmProvider, ProviderError, ProvidersFile, ToolCall,
    };
    use omasky_brain::runner::ToolHost;
    use omasky_ears::Stt;
    use omasky_hands::Executor;
    use omasky_hands::HandsError;
    use omasky_hands::discovery::Discovery;
    use omasky_hands::tools::ReadTools;
    use omasky_mouth::MouthError;
    use omasky_mouth::Tts;
    use omasky_policy::registry::Registry;
    use serde_json::{Value, json};

    struct FakeStt;

    #[async_trait]
    impl Stt for FakeStt {
        async fn start(&self) -> Result<u64, EarsError> {
            Ok(1)
        }

        async fn finish(
            &self,
            _session: u64,
            _token: &CancellationToken,
        ) -> Result<String, EarsError> {
            Ok(String::new())
        }

        async fn cancel(&self) -> Result<(), EarsError> {
            Ok(())
        }
    }

    struct FakeTts;

    #[async_trait]
    impl Tts for FakeTts {
        async fn speak(&self, _text: &str, _token: &CancellationToken) -> Result<(), MouthError> {
            Ok(())
        }
    }

    struct FakeExec;

    #[async_trait]
    impl Executor for FakeExec {
        async fn run(
            &self,
            _argv: &[String],
            _detach: bool,
            _token: &CancellationToken,
        ) -> Result<(), HandsError> {
            Ok(())
        }
    }

    impl Daemon {
        fn set_autonomy_for_test(&self, autonomy: Autonomy) {
            let _ = self.set_autonomy(autonomy, None);
        }
    }

    fn daemon_with(autonomy: Autonomy) -> Arc<Daemon> {
        let dir = std::env::temp_dir();
        let ctx = omasky_hands::sandbox::SandboxCtx {
            config_dir: dir.join("omasky-core-test-config"),
            state_dir: dir.join("omasky-core-test-state"),
            home: dir.clone(),
            runtime_dir: dir.join("omasky-core-test-run"),
            daemon_pid: 1,
        };
        let set = Arc::new(TaskSet::default());
        let service = Arc::new(TaskService::new(
            set.clone(),
            None,
            ctx,
            CancellationToken::new(),
        ));
        let daemon = Arc::new(
            Daemon::new(
                Config::default(),
                Arc::new(FakeStt),
                Arc::new(FakeTts),
                Arc::new(FakeExec),
            )
            .with_tasks(service, set),
        );
        daemon.set_autonomy_for_test(autonomy);
        daemon
    }

    // T14 / CA18
    async fn ask_confirmation_nao_cria_pending(autonomy: Autonomy) {
        let daemon = daemon_with(autonomy);
        let ctx = daemon.begin(State::Thinking).unwrap();
        let req = PendingSpec {
            kind: PendingKind::Hypr(HyprCmd::CloseActiveWindow),
            name: "close_window".into(),
            source: INTENT_SOURCE.into(),
            lang: Lang::PtBr,
        };
        daemon.ask_confirmation(&ctx, req, None).await;
        assert!(
            daemon.inner.lock().unwrap().pending.is_none(),
            "{autonomy:?}: ask_confirmation criou pedido pendente"
        );
    }

    #[tokio::test]
    async fn ask_confirmation_em_dry_run_nao_cria_pending() {
        ask_confirmation_nao_cria_pending(Autonomy::DryRun).await;
    }

    #[tokio::test]
    async fn ask_confirmation_em_guide_nao_cria_pending() {
        ask_confirmation_nao_cria_pending(Autonomy::Guide).await;
    }

    // T14 / CA18
    async fn start_task_nao_inicia(autonomy: Autonomy) {
        let daemon = daemon_with(autonomy);
        let ctx = daemon.begin(State::Thinking).unwrap();
        let started = daemon.start_task(
            "limpar_cache",
            BTreeMap::new(),
            INTENT_SOURCE,
            Lang::PtBr,
            Some(&ctx),
        );
        assert_eq!(
            started,
            Ok(false),
            "{autonomy:?}: start_task aceitou iniciar tarefa"
        );
        assert!(
            daemon.inner.lock().unwrap().pending.is_none(),
            "{autonomy:?}: start_task criou pedido pendente"
        );
    }

    #[tokio::test]
    async fn start_task_em_dry_run_nao_inicia() {
        start_task_nao_inicia(Autonomy::DryRun).await;
    }

    #[tokio::test]
    async fn start_task_em_guide_nao_inicia() {
        start_task_nao_inicia(Autonomy::Guide).await;
    }

    #[test]
    fn campos_de_pending_tmux_send() {
        let com_alvo = PendingKind::TmuxSend {
            target: Some("%1".into()),
            text: "olá painel".into(),
        };
        let fields: Vec<(String, String)> = com_alvo
            .fields()
            .into_iter()
            .map(|f| (f.key, f.value))
            .collect();
        assert_eq!(
            fields,
            [
                ("target".to_string(), "%1".to_string()),
                ("text".to_string(), "olá painel".to_string())
            ]
        );
        let sem_alvo = PendingKind::TmuxSend {
            target: None,
            text: "sem alvo".into(),
        };
        let fields: Vec<(String, String)> = sem_alvo
            .fields()
            .into_iter()
            .map(|f| (f.key, f.value))
            .collect();
        assert_eq!(fields, [("text".to_string(), "sem alvo".to_string())]);
    }

    #[test]
    fn campos_de_pending_tarefa() {
        let kind = PendingKind::Task {
            id: "buscar".into(),
            params: BTreeMap::from([
                ("limite".to_string(), "5".to_string()),
                ("termo".to_string(), "abc".to_string()),
            ]),
        };
        let fields: Vec<(String, String)> = kind
            .fields()
            .into_iter()
            .map(|f| (f.key, f.value))
            .collect();
        assert_eq!(
            fields,
            [
                ("task".to_string(), "buscar".to_string()),
                ("limite".to_string(), "5".to_string()),
                ("termo".to_string(), "abc".to_string())
            ]
        );
    }

    struct RecordExec {
        calls: Mutex<Vec<(Vec<String>, bool)>>,
        fail: Option<String>,
    }

    impl RecordExec {
        fn ok() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(vec![]),
                fail: None,
            })
        }

        fn failing(message: &str) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(vec![]),
                fail: Some(message.to_string()),
            })
        }

        fn calls(&self) -> Vec<(Vec<String>, bool)> {
            self.calls.lock().map(|c| c.clone()).unwrap_or_default()
        }
    }

    #[async_trait]
    impl Executor for RecordExec {
        async fn run(
            &self,
            argv: &[String],
            detach: bool,
            _token: &CancellationToken,
        ) -> Result<(), HandsError> {
            if let Ok(mut c) = self.calls.lock() {
                c.push((argv.to_vec(), detach));
            }
            match &self.fail {
                Some(message) => Err(HandsError::Failed(message.clone())),
                None => Ok(()),
            }
        }
    }

    struct CountingLlm {
        responses: Mutex<VecDeque<ChatResponse>>,
        calls: AtomicUsize,
    }

    impl CountingLlm {
        fn new(responses: Vec<ChatResponse>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses.into()),
                calls: AtomicUsize::new(0),
            })
        }

        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl LlmProvider for CountingLlm {
        async fn chat(
            &self,
            _req: &ChatRequest,
            _token: &CancellationToken,
        ) -> Result<ChatResponse, ProviderError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.responses
                .lock()
                .map_err(|_| ProviderError::BadResponse("lock envenenado".into()))?
                .pop_front()
                .ok_or_else(|| ProviderError::BadResponse("roteiro acabou".into()))
        }

        async fn models(&self, _token: &CancellationToken) -> Result<Vec<String>, ProviderError> {
            Ok(vec![])
        }
    }

    fn llm_text(text: &str) -> ChatResponse {
        ChatResponse {
            text: text.to_string(),
            tool_calls: vec![],
            model: "m".into(),
            input_tokens: None,
            output_tokens: None,
        }
    }

    fn llm_tool_calls(items: &[(&str, &str, Value)]) -> ChatResponse {
        ChatResponse {
            text: String::new(),
            tool_calls: items
                .iter()
                .map(|(id, name, args)| ToolCall {
                    id: (*id).into(),
                    name: (*name).into(),
                    arguments: args.clone(),
                })
                .collect(),
            model: "m".into(),
            input_tokens: None,
            output_tokens: None,
        }
    }

    const TEST_PROVIDERS: &str = r#"
[providers.p]
name = "P"
protocol = "openai-chat"
base_url = "http://localhost:1/v1"
default_model = "m"
tools = true
"#;

    fn runner_with(llm: Arc<CountingLlm>, agents: &str, host: Arc<dyn ToolHost>) -> Arc<Runner> {
        let agents: AgentsFile = toml::from_str(agents).unwrap();
        let providers: ProvidersFile = toml::from_str(TEST_PROVIDERS).unwrap();
        let mut clients: BTreeMap<String, Arc<dyn LlmProvider>> = BTreeMap::new();
        clients.insert("p".into(), llm);
        Arc::new(Runner::new(agents, providers, clients, host))
    }

    fn searching_host(exec: Arc<RecordExec>) -> Arc<dyn ToolHost> {
        let host: Arc<dyn ToolHost> = Arc::new(
            DesktopHost::new(Registry::builtin(), ReadTools::new(Discovery::default()))
                .with_launcher(exec),
        );
        host
    }

    fn daemon_with_exec(
        autonomy: Autonomy,
        exec: Arc<dyn Executor>,
        runner: Option<Arc<Runner>>,
    ) -> Arc<Daemon> {
        let mut daemon = Daemon::new(
            Config::default(),
            Arc::new(FakeStt),
            Arc::new(FakeTts),
            exec,
        );
        if let Some(runner) = runner {
            daemon = daemon.with_runner(runner);
        }
        let daemon = Arc::new(daemon);
        daemon.set_autonomy_for_test(autonomy);
        daemon
    }

    fn drain_events(rx: &mut broadcast::Receiver<Event>) -> Vec<Event> {
        let mut events = Vec::new();
        while let Ok(e) = rx.try_recv() {
            events.push(e);
        }
        events
    }

    fn assert_no_marker(events: &[Event], marker: &str) {
        for e in events {
            let text = serde_json::to_string(e).unwrap_or_default();
            assert!(!text.contains(marker), "evento vazou {marker:?}: {text}");
        }
    }

    #[tokio::test]
    async fn limite_de_ferramentas_vira_fala_fixa_sem_evento_de_erro() {
        let llm = CountingLlm::new(vec![
            llm_tool_calls(&[("c1", "desconhecida", json!({}))]),
            llm_tool_calls(&[("c2", "desconhecida", json!({}))]),
        ]);
        let runner = runner_with(
            llm.clone(),
            r#"[agents.orchestrator]
provider = "p"
max_tool_calls = 1
timeout_secs = 5
allowed_tools = []
"#,
            searching_host(RecordExec::ok()),
        );
        let daemon = daemon_with_exec(Autonomy::Confirm, RecordExec::ok(), Some(runner));
        let mut rx = daemon.events.subscribe();
        let ctx = daemon.begin(State::Thinking).unwrap();
        daemon.process(ctx, "faça alguma coisa".into()).await;
        let events = drain_events(&mut rx);
        assert!(
            !events.iter().any(|e| matches!(e, Event::Error { .. })),
            "erro no turno: {events:?}"
        );
        let reply = events.iter().find_map(|e| match e {
            Event::Reply { text } => Some(text.clone()),
            _ => None,
        });
        assert_eq!(reply.as_deref(), Some(agent_limit_text(Lang::PtBr, false)));
        assert_eq!(llm.calls(), 2);
        assert_eq!(daemon.state(), State::Idle);
    }

    // T10 (CA5)
    #[tokio::test]
    async fn pesquisa_em_dry_run_e_guide_so_planeja_sem_vazar_termo() {
        for (autonomy, prefix) in [(Autonomy::DryRun, "simulacao"), (Autonomy::Guide, "guia")] {
            let exec = RecordExec::ok();
            let daemon = daemon_with_exec(autonomy, exec.clone(), None);
            let mut rx = daemon.events.subscribe();
            let ctx = daemon.begin(State::Thinking).unwrap();
            daemon.process(ctx, "pesquisar SEGREDO_XYZ".into()).await;
            let events = drain_events(&mut rx);
            assert!(exec.calls().is_empty(), "{autonomy:?}: executor chamado");
            let expected = format!("{prefix}: pesquisando na web");
            let step = events.iter().find_map(|e| match e {
                Event::Step {
                    label,
                    target,
                    sensitive,
                } => Some((label, target, sensitive)),
                _ => None,
            });
            let (label, target, sensitive) =
                step.unwrap_or_else(|| panic!("{autonomy:?}: sem Step em {events:?}"));
            assert_eq!(label, &expected, "{autonomy:?}");
            assert_eq!(*target, None, "{autonomy:?}");
            assert!(!*sensitive, "{autonomy:?}");
            assert!(
                events.iter().any(|e| matches!(
                    e,
                    Event::Action { source, name, risk, status }
                    if source == INTENT_SOURCE
                        && name == "web_search"
                        && risk == "write"
                        && status == "planned"
                )),
                "{autonomy:?}: sem Action planned em {events:?}"
            );
            assert_no_marker(&events, "SEGREDO_XYZ");
            assert_eq!(daemon.state(), State::Idle, "{autonomy:?}");
        }
    }

    // T11 (CA1)
    #[tokio::test]
    async fn pesquisa_em_confirm_executa_argv_da_tabela_sem_chamar_runner() {
        let exec = RecordExec::ok();
        let llm = CountingLlm::new(vec![llm_text("nao deveria")]);
        let host = searching_host(exec.clone());
        let runner = runner_with(
            llm.clone(),
            r#"[agents.orchestrator]
provider = "p"
max_tool_calls = 3
timeout_secs = 5
allowed_tools = []
"#,
            host,
        );
        let daemon = daemon_with_exec(Autonomy::Confirm, exec.clone(), Some(runner));
        let mut rx = daemon.events.subscribe();
        let ctx = daemon.begin(State::Thinking).unwrap();
        daemon.process(ctx, "pesquisar Kubernetes".into()).await;
        let events = drain_events(&mut rx);
        assert_eq!(
            exec.calls(),
            vec![(
                vec![
                    "omarchy".to_string(),
                    "launch".to_string(),
                    "browser".to_string(),
                    "https://www.google.com/search?q=Kubernetes".to_string(),
                ],
                true,
            )]
        );
        assert_eq!(llm.calls(), 0, "runner não pode ser chamado");
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::Action { source, name, risk, status }
                if source == INTENT_SOURCE
                    && name == "web_search"
                    && risk == "write"
                    && status == "executed"
            )),
            "sem Action executed em {events:?}"
        );
        let reply = events
            .iter()
            .find_map(|e| match e {
                Event::Reply { text } => Some(text),
                _ => None,
            })
            .unwrap_or_else(|| panic!("sem Reply em {events:?}"));
        assert!(!reply.is_empty());
        assert!(!reply.contains("Kubernetes"), "fala vazou termo: {reply}");
        assert_no_marker(&events, "Kubernetes");
        assert_eq!(daemon.state(), State::Idle);
    }

    // T12 (CA5)
    #[tokio::test]
    async fn agente_desktop_em_dry_run_planeja_web_search_sem_executar_nem_vazar() {
        let exec = RecordExec::ok();
        let host = searching_host(exec.clone());
        let llm = CountingLlm::new(vec![
            llm_tool_calls(&[(
                "c1",
                "delegate_agent",
                json!({"agent": "desktop", "task": "pesquisar"}),
            )]),
            llm_tool_calls(&[(
                "c2",
                "web_search",
                json!({"query": "SEGREDO_XYZ", "scope": "news"}),
            )]),
            llm_text("feito"),
            llm_text("pronto"),
        ]);
        let runner = runner_with(
            llm.clone(),
            r#"[agents.orchestrator]
provider = "p"
max_tool_calls = 3
timeout_secs = 5
allowed_tools = ["delegate_agent"]
[agents.desktop]
provider = "p"
max_tool_calls = 3
timeout_secs = 5
allowed_tools = ["web_search"]
"#,
            host,
        );
        let daemon = daemon_with_exec(Autonomy::DryRun, exec.clone(), Some(runner));
        let mut rx = daemon.events.subscribe();
        let ctx = daemon.begin(State::Thinking).unwrap();
        daemon.process(ctx, "conte uma piada".into()).await;
        let events = drain_events(&mut rx);
        assert!(
            exec.calls().is_empty(),
            "web_search não pode executar em dry-run"
        );
        assert_eq!(llm.calls(), 4);
        let step = events.iter().find_map(|e| match e {
            Event::Step {
                label,
                target,
                sensitive,
            } => Some((label, target, sensitive)),
            _ => None,
        });
        let (label, target, sensitive) = step.unwrap_or_else(|| panic!("sem Step em {events:?}"));
        assert_eq!(label, "simulacao: pesquisando na web");
        assert_eq!(*target, None);
        assert!(!*sensitive);
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::Action { source, name, risk, status }
                if source == "desktop"
                    && name == "web_search"
                    && risk == "write"
                    && status == "planned"
            )),
            "sem Action planned em {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, Event::Tool { .. })),
            "dry-run não pode registrar execução: {events:?}"
        );
        assert_no_marker(&events, "SEGREDO_XYZ");
        assert_eq!(daemon.state(), State::Idle);
    }

    // Browser (open_url): executa argv fixo, anuncia frase fixa e nunca ecoa o endereço.
    #[tokio::test]
    async fn agente_browser_executa_open_url_sem_vazar_endereco() {
        let exec = RecordExec::ok();
        let host = searching_host(exec.clone());
        let llm = CountingLlm::new(vec![
            llm_tool_calls(&[(
                "c1",
                "delegate_agent",
                json!({"agent": "browser", "task": "abrir o site"}),
            )]),
            llm_tool_calls(&[(
                "c2",
                "open_url",
                json!({"url": "https://example.com/SEGREDO_XYZ"}),
            )]),
            llm_text("abri"),
            llm_text("pronto"),
        ]);
        let runner = runner_with(
            llm.clone(),
            r#"[agents.orchestrator]
provider = "p"
max_tool_calls = 4
timeout_secs = 5
allowed_tools = ["delegate_agent"]
[agents.browser]
provider = "p"
max_tool_calls = 4
timeout_secs = 5
allowed_tools = ["open_url"]
"#,
            host,
        );
        let daemon = daemon_with_exec(Autonomy::Confirm, exec.clone(), Some(runner));
        let mut rx = daemon.events.subscribe();
        let ctx = daemon.begin(State::Thinking).unwrap();
        daemon.process(ctx, "abrir o site".into()).await;
        let events = drain_events(&mut rx);
        assert_eq!(
            exec.calls(),
            vec![(
                vec![
                    "omarchy".to_string(),
                    "launch".to_string(),
                    "browser".to_string(),
                    "https://example.com/SEGREDO_XYZ".to_string(),
                ],
                true,
            )]
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::Action { source, name, risk, status }
                if source == "browser"
                    && name == "open_url"
                    && risk == "write"
                    && status == "executed"
            )),
            "sem Action executed em {events:?}"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::Step { label, .. } if label == "abrindo o site"
            )),
            "sem Step abrindo o site em {events:?}"
        );
        let reply = events
            .iter()
            .find_map(|e| match e {
                Event::Reply { text } => Some(text),
                _ => None,
            })
            .unwrap_or_else(|| panic!("sem Reply em {events:?}"));
        assert_eq!(reply, "Abrindo o site.");
        assert_no_marker(&events, "SEGREDO_XYZ");
        assert_no_marker(&events, "example.com");
        assert_eq!(daemon.state(), State::Idle);
    }

    #[tokio::test]
    async fn agente_browser_em_dry_run_planeja_open_url_sem_executar_nem_vazar() {
        let exec = RecordExec::ok();
        let host = searching_host(exec.clone());
        let llm = CountingLlm::new(vec![
            llm_tool_calls(&[(
                "c1",
                "delegate_agent",
                json!({"agent": "browser", "task": "abrir o site"}),
            )]),
            llm_tool_calls(&[(
                "c2",
                "open_url",
                json!({"url": "https://example.com/SEGREDO_XYZ"}),
            )]),
            llm_text("feito"),
            llm_text("pronto"),
        ]);
        let runner = runner_with(
            llm.clone(),
            r#"[agents.orchestrator]
provider = "p"
max_tool_calls = 4
timeout_secs = 5
allowed_tools = ["delegate_agent"]
[agents.browser]
provider = "p"
max_tool_calls = 4
timeout_secs = 5
allowed_tools = ["open_url"]
"#,
            host,
        );
        let daemon = daemon_with_exec(Autonomy::DryRun, exec.clone(), Some(runner));
        let mut rx = daemon.events.subscribe();
        let ctx = daemon.begin(State::Thinking).unwrap();
        daemon.process(ctx, "abrir o site".into()).await;
        let events = drain_events(&mut rx);
        assert!(exec.calls().is_empty(), "open_url não pode executar em dry-run");
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::Action { source, name, risk, status }
                if source == "browser"
                    && name == "open_url"
                    && risk == "write"
                    && status == "planned"
            )),
            "sem Action planned em {events:?}"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::Step { label, .. } if label == "simulacao: abrindo o site"
            )),
            "sem Step de plano em {events:?}"
        );
        assert!(!events.iter().any(|e| matches!(e, Event::Tool { .. })));
        assert_no_marker(&events, "SEGREDO_XYZ");
        assert_no_marker(&events, "example.com");
        assert_eq!(daemon.state(), State::Idle);
    }

    #[tokio::test]
    async fn falha_de_open_url_do_agente_fala_frase_fixa_sem_vazar() {
        let exec = RecordExec::failing("SEGREDO_XYZ https://example.com/SEGREDO_XYZ");
        let host = searching_host(exec.clone());
        let llm = CountingLlm::new(vec![
            llm_tool_calls(&[(
                "c1",
                "delegate_agent",
                json!({"agent": "browser", "task": "abrir o site"}),
            )]),
            llm_tool_calls(&[(
                "c2",
                "open_url",
                json!({"url": "https://example.com/SEGREDO_XYZ"}),
            )]),
            llm_text("falhou"),
            llm_text("pronto"),
        ]);
        let runner = runner_with(
            llm.clone(),
            r#"[agents.orchestrator]
provider = "p"
max_tool_calls = 4
timeout_secs = 5
allowed_tools = ["delegate_agent"]
[agents.browser]
provider = "p"
max_tool_calls = 4
timeout_secs = 5
allowed_tools = ["open_url"]
"#,
            host,
        );
        let daemon = daemon_with_exec(Autonomy::Confirm, exec.clone(), Some(runner));
        let mut rx = daemon.events.subscribe();
        let ctx = daemon.begin(State::Thinking).unwrap();
        daemon.process(ctx, "abrir o site".into()).await;
        let events = drain_events(&mut rx);
        let reply = events
            .iter()
            .find_map(|e| match e {
                Event::Reply { text } => Some(text),
                _ => None,
            })
            .unwrap_or_else(|| panic!("sem Reply em {events:?}"));
        assert_eq!(reply, "Não consegui abrir o site.");
        assert_no_marker(&events, "SEGREDO_XYZ");
        assert_no_marker(&events, "example.com");
        assert_eq!(daemon.state(), State::Idle);
    }

    // T13 (CA6)
    #[tokio::test]
    async fn falha_da_pesquisa_fala_frase_fixa_sem_vazar_termo() {
        let exec = RecordExec::failing("SEGREDO_XYZ https://www.google.com/search?q=SEGREDO_XYZ");
        let daemon = daemon_with_exec(Autonomy::Confirm, exec.clone(), None);
        let mut rx = daemon.events.subscribe();
        let ctx = daemon.begin(State::Thinking).unwrap();
        daemon.process(ctx, "pesquisar SEGREDO_XYZ".into()).await;
        let events = drain_events(&mut rx);
        assert_eq!(exec.calls().len(), 1);
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::Action { source, name, risk, status }
                if source == INTENT_SOURCE
                    && name == "web_search"
                    && risk == "write"
                    && status == "failed"
            )),
            "sem Action failed em {events:?}"
        );
        let reply = events
            .iter()
            .find_map(|e| match e {
                Event::Reply { text } => Some(text),
                _ => None,
            })
            .unwrap_or_else(|| panic!("sem Reply em {events:?}"));
        assert_eq!(reply, "Não consegui abrir a pesquisa.");
        assert_no_marker(&events, "SEGREDO_XYZ");
        assert_eq!(daemon.state(), State::Idle);
    }

    // Correção 2 (CA3)
    #[tokio::test]
    async fn termo_invalido_de_pesquisa_segue_o_fluxo_normal_sem_executar() {
        let exec = RecordExec::ok();
        let llm = CountingLlm::new(vec![llm_text("resposta do modelo")]);
        let host = searching_host(exec.clone());
        let runner = runner_with(
            llm.clone(),
            r#"[agents.orchestrator]
provider = "p"
max_tool_calls = 3
timeout_secs = 5
allowed_tools = []
"#,
            host,
        );
        let daemon = daemon_with_exec(Autonomy::Confirm, exec.clone(), Some(runner));
        let ctx = daemon.begin(State::Thinking).unwrap();
        let frase = format!("pesquisar {}", "a".repeat(120));
        daemon.process(ctx, frase).await;
        assert!(exec.calls().is_empty(), "termo longo não pode executar");
        assert_eq!(llm.calls(), 1, "frase deve seguir para o runner");
    }

    // Correção 5: intent exato do usuário vence a extração no daemon.
    #[tokio::test]
    async fn intent_exato_do_usuario_vence_a_extracao_de_pesquisa() {
        let exec = RecordExec::ok();
        let (intents, problemas) = Intents::with_user(vec![Intent::user(
            "meu_atalho",
            Action::Exec {
                argv: vec![
                    "omarchy".to_string(),
                    "launch".to_string(),
                    "browser".to_string(),
                ],
                detach: true,
            },
            Lang::PtBr,
            &["pesquisar kubernetes"],
            Some("Abrindo."),
        )]);
        assert!(problemas.is_empty(), "{problemas:?}");
        let daemon = Arc::new(
            Daemon::new(
                Config::default(),
                Arc::new(FakeStt),
                Arc::new(FakeTts),
                exec.clone(),
            )
            .with_intents(intents),
        );
        daemon.set_autonomy_for_test(Autonomy::Confirm);
        let ctx = daemon.begin(State::Thinking).unwrap();
        daemon.process(ctx, "Pesquisar Kubernetes".into()).await;
        assert_eq!(
            exec.calls(),
            vec![(
                vec![
                    "omarchy".to_string(),
                    "launch".to_string(),
                    "browser".to_string(),
                ],
                true,
            )]
        );
    }

    /// Frente A: ler janela por nome (T5, T6 e a parte de janela de T13).
    mod janela {
        use super::*;
        use omasky_hands::screen::{
            ScreenTarget, WindowProbe, WorkspaceMode, WorkspaceProbe, WorkspaceRead,
        };
        use omasky_intents::WindowAlias;

        /// Leitor falso: responde a busca de janela e conta cada leitura.
        struct WindowScreen {
            probe: WindowProbe,
            locates: AtomicUsize,
            window_reads: AtomicUsize,
            ws_reads: Mutex<Vec<(u8, WorkspaceMode)>>,
        }

        impl WindowScreen {
            fn new(probe: WindowProbe) -> Arc<Self> {
                Arc::new(Self {
                    probe,
                    locates: AtomicUsize::new(0),
                    window_reads: AtomicUsize::new(0),
                    ws_reads: Mutex::new(vec![]),
                })
            }

            fn locates(&self) -> usize {
                self.locates.load(std::sync::atomic::Ordering::SeqCst)
            }

            fn window_reads(&self) -> usize {
                self.window_reads.load(std::sync::atomic::Ordering::SeqCst)
            }

            fn reveals(&self) -> usize {
                let reads = self.ws_reads.lock().unwrap();
                reads
                    .iter()
                    .filter(|(_, m)| *m == WorkspaceMode::Reveal)
                    .count()
            }

            fn total_reads(&self) -> usize {
                self.window_reads() + self.ws_reads.lock().unwrap().len()
            }
        }

        #[async_trait]
        impl Screen for WindowScreen {
            async fn read(
                &self,
                _target: ScreenTarget,
                _token: &CancellationToken,
            ) -> Result<String, HandsError> {
                Err(HandsError::Unavailable("não usado".into()))
            }

            async fn locate_window(
                &self,
                _alias: WindowAlias,
                _token: &CancellationToken,
            ) -> Result<WindowProbe, HandsError> {
                self.locates
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(self.probe)
            }

            async fn read_window(
                &self,
                _alias: WindowAlias,
                _token: &CancellationToken,
            ) -> Result<String, HandsError> {
                self.window_reads
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("workspace 1: janelas: 1".into())
            }

            async fn probe_workspace(
                &self,
                _ws: u8,
                _token: &CancellationToken,
            ) -> Result<WorkspaceProbe, HandsError> {
                Ok(WorkspaceProbe {
                    windows: 1,
                    readable: 0,
                    visible: false,
                })
            }

            async fn read_workspace(
                &self,
                ws: u8,
                mode: WorkspaceMode,
                _route: CaptureRoute,
                _token: &CancellationToken,
            ) -> Result<WorkspaceRead, HandsError> {
                self.ws_reads.lock().unwrap().push((ws, mode));
                Ok(WorkspaceRead {
                    text: format!("workspace {ws}: janelas: 1"),
                    images: vec![],
                })
            }
        }

        /// Fala gravada, para provar o que o daemon perguntou.
        #[derive(Default)]
        struct SpokenTts {
            spoken: Mutex<Vec<String>>,
        }

        #[async_trait]
        impl Tts for SpokenTts {
            async fn speak(
                &self,
                text: &str,
                _token: &CancellationToken,
            ) -> Result<(), MouthError> {
                self.spoken.lock().unwrap().push(text.to_string());
                Ok(())
            }
        }

        const PROVIDERS_LOCAL: &str = r#"
[providers.p]
name = "P"
protocol = "openai-chat"
base_url = "http://127.0.0.1:9/v1"
default_model = "m"
tools = true
"#;

        const PROVIDERS_REMOTE: &str = r#"
[providers.p]
name = "P"
protocol = "openai-chat"
base_url = "http://remote.example/v1"
default_model = "m"
tools = true
"#;

        const AGENTS: &str = r#"
[agents.orchestrator]
provider = "p"
allowed_tools = ["delegate_agent"]

[agents.vision]
provider = "p"
allowed_tools = ["read_workspace"]
allow_remote_sensitive = true
"#;

        struct Rig {
            daemon: Arc<Daemon>,
            screen: Arc<WindowScreen>,
            llm: Arc<CountingLlm>,
            tts: Arc<SpokenTts>,
            exec: Arc<RecordExec>,
        }

        fn rig(
            probe: WindowProbe,
            providers: &str,
            script: Vec<ChatResponse>,
            autonomy: Autonomy,
            ttl: Option<Duration>,
        ) -> Rig {
            let screen = WindowScreen::new(probe);
            let llm = CountingLlm::new(script);
            let grant = ScreenGrant::new();
            let host = DesktopHost::new(Registry::builtin(), ReadTools::new(Discovery::default()))
                .with_screen(screen.clone(), grant.clone());
            let mut clients: BTreeMap<String, Arc<dyn LlmProvider>> = BTreeMap::new();
            clients.insert("p".into(), llm.clone());
            let runner = Arc::new(Runner::new(
                toml::from_str::<AgentsFile>(AGENTS).unwrap(),
                toml::from_str::<ProvidersFile>(providers).unwrap(),
                clients,
                Arc::new(host),
            ));
            let (tts, exec) = (Arc::new(SpokenTts::default()), RecordExec::ok());
            let mut daemon = Daemon::new(
                Config::default(),
                Arc::new(FakeStt),
                tts.clone(),
                exec.clone(),
            )
            .with_runner(runner)
            .with_vision(grant)
            .with_workspace(screen.clone(), false);
            if let Some(ttl) = ttl {
                daemon = daemon.with_confirm_ttl(ttl);
            }
            let daemon = Arc::new(daemon);
            daemon.set_autonomy_for_test(autonomy);
            Rig {
                daemon,
                screen,
                llm,
                tts,
                exec,
            }
        }

        async fn dizer(rig: &Rig, frase: &str) {
            let ctx = rig.daemon.begin(State::Thinking).unwrap();
            rig.daemon.process(ctx, frase.into()).await;
        }

        async fn espera_estado(daemon: &Arc<Daemon>, want: State) {
            for _ in 0..200 {
                if daemon.state() == want {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("estado esperado {want:?}, atual {:?}", daemon.state());
        }

        fn leitura_de_workspace(ws: u8) -> ChatResponse {
            llm_tool_calls(&[("w1", "read_workspace", json!({ "workspace": ws }))])
        }

        // T5 (CA3)
        #[tokio::test]
        async fn janela_so_em_outro_workspace_pergunta_reveal_e_nao_troca_sem_sim() {
            let r = rig(
                WindowProbe::OtherWorkspace(4),
                PROVIDERS_LOCAL,
                vec![
                    leitura_de_workspace(4),
                    llm_text("Há uma janela no workspace 4."),
                    leitura_de_workspace(4),
                    llm_text("Conteúdo da janela."),
                ],
                Autonomy::Confirm,
                None,
            );
            dizer(&r, "analisa o navegador").await;
            assert_eq!(r.daemon.state(), State::Confirming);
            assert_eq!(r.screen.locates(), 1);
            assert_eq!(r.screen.window_reads(), 0);
            assert_eq!(r.screen.reveals(), 0, "reveal sem o sim");
            assert!(
                r.screen
                    .ws_reads
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|(ws, _)| *ws == 4),
                "só o workspace da janela entra no fluxo"
            );
            let falas = r.tts.spoken.lock().unwrap().clone();
            assert!(
                falas.iter().any(|f| f.contains("Há uma janela")),
                "{falas:?}"
            );
            assert!(r.exec.calls().is_empty());

            assert!(matches!(r.daemon.confirm(true, None), Response::Ok { .. }));
            espera_estado(&r.daemon, State::Idle).await;
            assert_eq!(r.screen.reveals(), 1);
            assert_eq!(r.screen.window_reads(), 0);
        }

        // T6 (CA4)
        #[tokio::test]
        async fn provider_remoto_pergunta_antes_e_so_le_apos_o_sim() {
            let r = rig(
                WindowProbe::Visible,
                PROVIDERS_REMOTE,
                vec![llm_text("Resumo da janela.")],
                Autonomy::Confirm,
                None,
            );
            let mut rx = r.daemon.events.subscribe();
            dizer(&r, "analisa o terminal").await;
            assert_eq!(r.daemon.state(), State::Confirming);
            assert_eq!(r.screen.total_reads(), 0, "captura antes do sim");
            assert_eq!(r.llm.calls(), 0, "modelo antes do sim");
            let falas = r.tts.spoken.lock().unwrap().clone();
            assert_eq!(falas.len(), 1, "{falas:?}");
            let pergunta = falas[0].to_lowercase();
            for proibido in ["terminal", "foot", "kitty", "alacritty"] {
                assert!(!pergunta.contains(proibido), "{pergunta}");
            }
            let eventos = drain_events(&mut rx);
            assert!(
                eventos
                    .iter()
                    .any(|e| matches!(e, Event::ConfirmRequest { .. })),
                "{eventos:?}"
            );
            assert_no_marker(&eventos, "foot");

            assert!(matches!(r.daemon.confirm(true, None), Response::Ok { .. }));
            espera_estado(&r.daemon, State::Idle).await;
            assert!(r.llm.calls() >= 1, "o agente vision devia rodar após o sim");
            let eventos = drain_events(&mut rx);
            assert!(
                eventos.iter().any(|e| matches!(
                    e,
                    Event::Step {
                        sensitive: true,
                        ..
                    }
                )),
                "{eventos:?}"
            );
        }

        // T6 (CA4)
        #[tokio::test]
        async fn provider_remoto_com_nao_ou_ttl_nao_le() {
            let r = rig(
                WindowProbe::Visible,
                PROVIDERS_REMOTE,
                vec![llm_text("nao deveria")],
                Autonomy::Confirm,
                None,
            );
            dizer(&r, "analisa o terminal").await;
            assert_eq!(r.daemon.state(), State::Confirming);
            assert!(matches!(r.daemon.confirm(false, None), Response::Ok { .. }));
            espera_estado(&r.daemon, State::Idle).await;
            assert_eq!((r.screen.total_reads(), r.llm.calls()), (0, 0));

            let r = rig(
                WindowProbe::Visible,
                PROVIDERS_REMOTE,
                vec![llm_text("nao deveria")],
                Autonomy::Confirm,
                Some(Duration::from_millis(60)),
            );
            dizer(&r, "analyze the editor").await;
            assert_eq!(r.daemon.state(), State::Confirming);
            espera_estado(&r.daemon, State::Idle).await;
            assert_eq!((r.screen.total_reads(), r.llm.calls()), (0, 0));
        }

        // T13 (CA8), parte de janela
        #[tokio::test]
        async fn janela_em_dry_run_e_guide_so_planeja_sem_ler_nem_vazar_nome() {
            for (autonomy, prefix) in [(Autonomy::DryRun, "simulacao"), (Autonomy::Guide, "guia")] {
                let r = rig(
                    WindowProbe::Visible,
                    PROVIDERS_LOCAL,
                    vec![llm_text("nao deveria")],
                    autonomy,
                    None,
                );
                let mut rx = r.daemon.events.subscribe();
                dizer(&r, "analisa o navegador").await;
                let eventos = drain_events(&mut rx);
                assert_eq!(r.screen.locates(), 0, "{autonomy:?}: buscou janela");
                assert_eq!(r.screen.total_reads(), 0, "{autonomy:?}: leu a tela");
                assert_eq!(r.llm.calls(), 0, "{autonomy:?}: runner chamado");
                assert!(r.exec.calls().is_empty(), "{autonomy:?}: executor chamado");
                assert!(
                    eventos.iter().any(|e| matches!(
                        e,
                        Event::Step { label, sensitive: true, .. } if label.starts_with(prefix)
                    )),
                    "{autonomy:?}: sem Step sensível em {eventos:?}"
                );
                assert!(
                    eventos.iter().any(|e| matches!(
                        e,
                        Event::Action { risk, status, .. } if risk == "read" && status == "planned"
                    )),
                    "{autonomy:?}: sem Action planned em {eventos:?}"
                );
                assert_no_marker(&eventos, "firefox");
                assert_eq!(r.daemon.state(), State::Idle, "{autonomy:?}");
            }
        }
    }

    mod pasta {
        use super::*;
        use std::fs;
        use std::path::PathBuf;

        /// Fala gravada, para provar o que o daemon disse.
        #[derive(Default)]
        struct SpokenTts {
            spoken: Mutex<Vec<String>>,
        }

        #[async_trait]
        impl Tts for SpokenTts {
            async fn speak(
                &self,
                text: &str,
                _token: &CancellationToken,
            ) -> Result<(), MouthError> {
                self.spoken.lock().unwrap().push(text.to_string());
                Ok(())
            }
        }

        const PROVIDERS_LOCAL: &str = r#"
[providers.p]
name = "P"
protocol = "openai-chat"
base_url = "http://127.0.0.1:9/v1"
default_model = "m"
tools = true
"#;

        const PROVIDERS_REMOTE: &str = r#"
[providers.p]
name = "P"
protocol = "openai-chat"
base_url = "http://remote.example/v1"
default_model = "m"
tools = true
"#;

        const AGENTS: &str = r#"
[agents.orchestrator]
provider = "p"
allowed_tools = ["delegate_agent"]

[agents.vision]
provider = "p"
allowed_tools = ["list_directory"]
allow_remote_sensitive = true
"#;

        struct Rig {
            daemon: Arc<Daemon>,
            llm: Arc<CountingLlm>,
            tts: Arc<SpokenTts>,
            exec: Arc<RecordExec>,
            #[allow(dead_code)]
            root: PathBuf,
            _tmp: tempfile::TempDir,
        }

        fn rig(
            script: impl FnOnce(&std::path::Path) -> Vec<ChatResponse>,
            autonomy: Autonomy,
        ) -> Rig {
            rig_with(PROVIDERS_LOCAL, script, autonomy)
        }

        fn rig_with(
            providers: &str,
            script: impl FnOnce(&std::path::Path) -> Vec<ChatResponse>,
            autonomy: Autonomy,
        ) -> Rig {
            let tmp = tempfile::TempDir::new().unwrap();
            let root = tmp.path().join("Downloads");
            fs::create_dir(&root).unwrap();
            let root = fs::canonicalize(&root).unwrap();
            fs::write(root.join("SEGREDO_XYZ.pdf"), b"x").unwrap();
            let llm = CountingLlm::new(script(&root));
            let grant = ScreenGrant::new();
            let host = DesktopHost::new(Registry::builtin(), ReadTools::new(Discovery::default()))
                .with_folders(vec![root.clone()], grant.clone());
            let mut clients: BTreeMap<String, Arc<dyn LlmProvider>> = BTreeMap::new();
            clients.insert("p".into(), llm.clone());
            let runner = Arc::new(Runner::new(
                toml::from_str::<AgentsFile>(AGENTS).unwrap(),
                toml::from_str::<ProvidersFile>(providers).unwrap(),
                clients,
                Arc::new(host),
            ));
            let mut cfg = Config::default();
            cfg.folders.allow = vec![root.display().to_string()];
            let (tts, exec) = (Arc::new(SpokenTts::default()), RecordExec::ok());
            let daemon = Arc::new(
                Daemon::new(cfg, Arc::new(FakeStt), tts.clone(), exec.clone())
                    .with_runner(runner)
                    .with_vision(grant),
            );
            daemon.set_autonomy_for_test(autonomy);
            Rig {
                daemon,
                llm,
                tts,
                exec,
                root,
                _tmp: tmp,
            }
        }

        async fn dizer(rig: &Rig, frase: &str) {
            let ctx = rig.daemon.begin(State::Thinking).unwrap();
            rig.daemon.process(ctx, frase.into()).await;
        }

        async fn espera_estado(daemon: &Arc<Daemon>, want: State) {
            for _ in 0..200 {
                if daemon.state() == want {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("estado esperado {want:?}, atual {:?}", daemon.state());
        }

        fn listar(root: &std::path::Path) -> ChatResponse {
            llm_tool_calls(&[(
                "d1",
                "list_directory",
                json!({"path": root.to_str().unwrap()}),
            )])
        }

        // T13 (CA8), parte de pasta
        #[tokio::test]
        async fn pasta_em_dry_run_e_guide_so_planeja_sem_listar_nem_vazar_nome() {
            for (autonomy, prefix) in [(Autonomy::DryRun, "simulacao"), (Autonomy::Guide, "guia")] {
                for frase in ["o que tem em Downloads", "what is in downloads"] {
                    let r = rig(|_| vec![llm_text("nao deveria")], autonomy);
                    let mut rx = r.daemon.events.subscribe();
                    dizer(&r, frase).await;
                    let eventos = drain_events(&mut rx);
                    assert_eq!(r.llm.calls(), 0, "{autonomy:?}: runner chamado");
                    assert!(r.exec.calls().is_empty(), "{autonomy:?}: executor chamado");
                    assert!(
                        eventos.iter().any(|e| matches!(
                            e,
                            Event::Step { label, sensitive: true, .. } if label.starts_with(prefix)
                        )),
                        "{autonomy:?}: sem Step sensível em {eventos:?}"
                    );
                    assert!(
                        eventos.iter().any(|e| matches!(
                            e,
                            Event::Action { risk, status, .. } if risk == "read" && status == "planned"
                        )),
                        "{autonomy:?}: sem Action planned em {eventos:?}"
                    );
                    assert_no_marker(&eventos, "Downloads");
                    assert_no_marker(&eventos, "SEGREDO_XYZ");
                    assert_eq!(r.daemon.state(), State::Idle, "{autonomy:?}");
                }
            }
        }

        // T14 (CA9)
        #[tokio::test]
        async fn resumo_com_nome_de_arquivo_vira_frase_fixa() {
            let r = rig(
                |root| vec![listar(root), llm_text("Achei SEGREDO_XYZ.pdf na pasta.")],
                Autonomy::Confirm,
            );
            let mut rx = r.daemon.events.subscribe();
            dizer(&r, "o que tem em Downloads").await;
            let falas = r.tts.spoken.lock().unwrap().clone();
            assert!(!falas.is_empty(), "sem fala");
            for f in &falas {
                assert!(!f.contains("SEGREDO_XYZ"), "nome vazou na fala: {f}");
            }
            let eventos = drain_events(&mut rx);
            assert_no_marker(&eventos, "SEGREDO_XYZ");
            assert_eq!(r.daemon.state(), State::Idle);
        }

        // T14 (CA9)
        #[tokio::test]
        async fn resumo_sem_nome_passa() {
            let r = rig(
                |root| vec![listar(root), llm_text("Há um arquivo na pasta.")],
                Autonomy::Confirm,
            );
            dizer(&r, "o que tem em Downloads").await;
            let falas = r.tts.spoken.lock().unwrap().clone();
            assert!(
                falas.iter().any(|f| f.contains("Há um arquivo")),
                "{falas:?}"
            );
        }
        // T6 (CA4), parte de pasta: provider remoto pergunta antes de listar.
        #[tokio::test]
        async fn pasta_com_provider_remoto_pergunta_antes_e_so_lista_apos_o_sim() {
            let r = rig_with(
                PROVIDERS_REMOTE,
                |root| vec![listar(root), llm_text("Há um arquivo na pasta.")],
                Autonomy::Confirm,
            );
            let mut rx = r.daemon.events.subscribe();
            dizer(&r, "o que tem em Downloads").await;
            assert_eq!(r.daemon.state(), State::Confirming);
            assert_eq!(r.llm.calls(), 0, "modelo antes do sim");
            let falas = r.tts.spoken.lock().unwrap().clone();
            assert_eq!(falas.len(), 1, "{falas:?}");
            for proibido in ["downloads", "segredo"] {
                assert!(!falas[0].to_lowercase().contains(proibido), "{falas:?}");
            }
            let eventos = drain_events(&mut rx);
            assert!(
                eventos
                    .iter()
                    .any(|e| matches!(e, Event::ConfirmRequest { .. })),
                "{eventos:?}"
            );
            assert_no_marker(&eventos, "SEGREDO_XYZ");

            assert!(matches!(r.daemon.confirm(true, None), Response::Ok { .. }));
            espera_estado(&r.daemon, State::Idle).await;
            assert!(r.llm.calls() >= 1, "o vision devia rodar após o sim");
        }

        // T6 (CA4), parte de pasta: "não" não lista.
        #[tokio::test]
        async fn pasta_com_provider_remoto_e_nao_nao_lista() {
            let r = rig_with(
                PROVIDERS_REMOTE,
                |root| vec![listar(root), llm_text("nao deveria")],
                Autonomy::Confirm,
            );
            dizer(&r, "o que tem em Downloads").await;
            assert_eq!(r.daemon.state(), State::Confirming);
            assert!(matches!(r.daemon.confirm(false, None), Response::Ok { .. }));
            espera_estado(&r.daemon, State::Idle).await;
            assert_eq!(r.llm.calls(), 0, "modelo após o não");
        }

        // T14 (CA9): o filtro usa a listagem que o modelo viu, não uma releitura.
        #[tokio::test]
        async fn filtro_de_nomes_usa_a_listagem_do_modelo_e_ignora_arquivo_novo() {
            let r = rig(
                |root| {
                    // Arquivo criado depois da listagem do modelo: o filtro não o conhece.
                    vec![listar(root), llm_text("Há um arquivo na pasta.")]
                },
                Autonomy::Confirm,
            );
            dizer(&r, "o que tem em Downloads").await;
            fs::write(r.root.join("NOVO_ARQUIVO.pdf"), b"x").unwrap();
            let falas = r.tts.spoken.lock().unwrap().clone();
            assert!(
                falas.iter().any(|f| f.contains("Há um arquivo")),
                "{falas:?}"
            );
        }
    }

    /// Frente barra: esconder a barra antes de agir ou capturar (CA15, CA16, CA17).
    mod barra {
        use super::*;
        use omasky_hands::act::Verify;
        use omasky_hands::bar::BarSurface;
        use omasky_hands::guard::{ScreenBlocked, ScreenGuard};
        use omasky_hands::screen::{ScreenTarget as HandsScreenTarget};
        use omasky_hands::tmux::Tmux;
        use std::sync::atomic::AtomicUsize;

        enum ProbeMode {
            UnmappedAfterTrue,
            Stuck,
            Error,
        }

        struct ProbeBar {
            mode: ProbeMode,
            calls: AtomicUsize,
            log: Arc<Mutex<Vec<String>>>,
        }

        impl ProbeBar {
            fn new(mode: ProbeMode, log: Arc<Mutex<Vec<String>>>) -> Arc<Self> {
                Arc::new(Self {
                    mode,
                    calls: AtomicUsize::new(0),
                    log,
                })
            }

            fn calls(&self) -> usize {
                self.calls.load(Ordering::SeqCst)
            }
        }

        #[async_trait]
        impl BarSurface for ProbeBar {
            async fn mapped(&self, _token: &CancellationToken) -> Result<bool, HandsError> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                match self.mode {
                    ProbeMode::UnmappedAfterTrue if n == 1 => {
                        self.log.lock().unwrap().push("probe:true".into());
                        Ok(true)
                    }
                    ProbeMode::UnmappedAfterTrue => {
                        self.log.lock().unwrap().push("probe:false".into());
                        Ok(false)
                    }
                    ProbeMode::Stuck => {
                        self.log.lock().unwrap().push("probe:true".into());
                        Ok(true)
                    }
                    ProbeMode::Error => Err(HandsError::Failed("sonda da barra falhou".into())),
                }
            }
        }

        struct ProbeAct {
            calls: AtomicUsize,
            log: Arc<Mutex<Vec<String>>>,
            rx: Mutex<Option<broadcast::Receiver<Event>>>,
            seen: Mutex<Vec<Event>>,
        }

        impl ProbeAct {
            fn new(log: Arc<Mutex<Vec<String>>>) -> Arc<Self> {
                Arc::new(Self {
                    calls: AtomicUsize::new(0),
                    log,
                    rx: Mutex::new(None),
                    seen: Mutex::new(Vec::new()),
                })
            }

            fn watch(&self, rx: broadcast::Receiver<Event>) {
                *self.rx.lock().unwrap() = Some(rx);
            }

            fn calls(&self) -> usize {
                self.calls.load(Ordering::SeqCst)
            }

            fn seen(&self) -> Vec<Event> {
                self.seen.lock().unwrap().clone()
            }

            fn record(&self) {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.log.lock().unwrap().push("act".into());
                let mut guard = self.rx.lock().unwrap();
                if let Some(rx) = guard.as_mut() {
                    while let Ok(e) = rx.try_recv() {
                        self.seen.lock().unwrap().push(e);
                    }
                }
            }
        }

        #[async_trait]
        impl Act for ProbeAct {
            async fn type_text(
                &self,
                _text: &str,
                _alias: Option<WindowAlias>,
                _token: &CancellationToken,
            ) -> Result<ActOutcome, HandsError> {
                self.record();
                Ok(ActOutcome::Done(Verify::Confirmed))
            }

            async fn send_shortcut(
                &self,
                _shortcut: Shortcut,
                _token: &CancellationToken,
            ) -> Result<ActOutcome, HandsError> {
                self.record();
                Ok(ActOutcome::Done(Verify::Confirmed))
            }

            async fn click_text(
                &self,
                _text: &str,
                _token: &CancellationToken,
            ) -> Result<ActOutcome, HandsError> {
                self.record();
                Ok(ActOutcome::Done(Verify::Confirmed))
            }

            async fn fill_field(
                &self,
                _field: &str,
                _value: &str,
                _token: &CancellationToken,
            ) -> Result<ActOutcome, HandsError> {
                self.record();
                Ok(ActOutcome::Done(Verify::Confirmed))
            }
        }

        struct ProbeScreen {
            captures: AtomicUsize,
        }

        impl ProbeScreen {
            fn new() -> Arc<Self> {
                Arc::new(Self {
                    captures: AtomicUsize::new(0),
                })
            }

            fn captures(&self) -> usize {
                self.captures.load(Ordering::SeqCst)
            }
        }

        #[async_trait]
        impl Screen for ProbeScreen {
            async fn read(
                &self,
                _target: HandsScreenTarget,
                _token: &CancellationToken,
            ) -> Result<String, HandsError> {
                self.captures.fetch_add(1, Ordering::SeqCst);
                Ok("texto da tela".into())
            }
        }

        struct AllowGuard;

        #[async_trait]
        impl ScreenGuard for AllowGuard {
            async fn check(&self, _token: &CancellationToken) -> Result<(), ScreenBlocked> {
                Ok(())
            }
        }

        const PROVIDERS_REMOTE: &str = r#"
[providers.p]
name = "P"
protocol = "openai-chat"
base_url = "http://remote.example/v1"
default_model = "m"
tools = true
"#;

        const AGENTS_VISION: &str = r#"
[agents.orchestrator]
provider = "p"
allowed_tools = []

[agents.vision]
provider = "p"
allowed_tools = ["read_screen"]
allow_remote_sensitive = true
"#;

        fn daemon_with_bar(probe: Arc<dyn BarSurface>, act: Arc<dyn Act>) -> Arc<Daemon> {
            let daemon = Arc::new(
                Daemon::new(
                    Config::default(),
                    Arc::new(FakeStt),
                    Arc::new(FakeTts),
                    Arc::new(FakeExec),
                )
                .with_act(act)
                .with_bar_surface(probe),
            );
            daemon.set_autonomy_for_test(Autonomy::Confirm);
            daemon
        }

        fn daemon_with_vision(probe: Arc<dyn BarSurface>, screen: Arc<ProbeScreen>) -> Arc<Daemon> {
            let llm = CountingLlm::new(vec![
                llm_tool_calls(&[("s1", "read_screen", json!({"target": "screen"}))]),
                llm_text("Resumo da tela."),
            ]);
            let grant = ScreenGrant::new();
            let host = DesktopHost::new(Registry::builtin(), ReadTools::new(Discovery::default()))
                .with_guard(Arc::new(AllowGuard))
                .with_screen(screen.clone(), grant.clone());
            let agents: AgentsFile = toml::from_str(AGENTS_VISION).unwrap();
            let providers: ProvidersFile = toml::from_str(PROVIDERS_REMOTE).unwrap();
            let mut clients: BTreeMap<String, Arc<dyn LlmProvider>> = BTreeMap::new();
            clients.insert("p".into(), llm);
            let runner = Arc::new(Runner::new(agents, providers, clients, Arc::new(host)));
            let daemon = Arc::new(
                Daemon::new(
                    Config::default(),
                    Arc::new(FakeStt),
                    Arc::new(FakeTts),
                    Arc::new(FakeExec),
                )
                .with_runner(runner)
                .with_vision(grant)
                .with_workspace(screen, false)
                .with_bar_surface(probe),
            );
            daemon.set_autonomy_for_test(Autonomy::Confirm);
            daemon
        }

        async fn espera_idle(daemon: &Arc<Daemon>) {
            for _ in 0..600 {
                if daemon.state() == State::Idle {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("estado esperado Idle, atual {:?}", daemon.state());
        }

        async fn pedir_confirmacao(daemon: &Arc<Daemon>, frase: &str) {
            let ctx = daemon.begin(State::Thinking).unwrap();
            daemon.process(ctx, frase.into()).await;
            assert_eq!(daemon.state(), State::Confirming);
            assert!(
                matches!(daemon.confirm(true, None), Response::Ok { .. }),
                "confirm deveria ser aceito"
            );
        }

        fn bar_events(eventos: &[Event]) -> Vec<bool> {
            eventos
                .iter()
                .filter_map(|e| match e {
                    Event::Bar { open, .. } => Some(*open),
                    _ => None,
                })
                .collect()
        }

        // T15 (CA15)
        #[tokio::test]
        async fn t15_barra_aberta_so_age_depois_de_esconder_e_restaura() {
            let log = Arc::new(Mutex::new(Vec::new()));
            let probe = ProbeBar::new(ProbeMode::UnmappedAfterTrue, log.clone());
            let act = ProbeAct::new(log.clone());
            let daemon = daemon_with_bar(probe.clone(), act.clone());
            daemon.bar(Some(true));
            let mut rx = daemon.events.subscribe();
            act.watch(daemon.events.subscribe());

            pedir_confirmacao(&daemon, "digite ola").await;
            espera_idle(&daemon).await;

            assert_eq!(act.calls(), 1, "Act deveria rodar uma vez");
            {
                let l = log.lock().unwrap();
                let sonda_false = l
                    .iter()
                    .position(|s| s == "probe:false")
                    .unwrap_or_else(|| panic!("sonda não devolveu false: {l:?}"));
                let act_pos = l
                    .iter()
                    .position(|s| s == "act")
                    .unwrap_or_else(|| panic!("Act não foi chamado: {l:?}"));
                assert!(
                    sonda_false < act_pos,
                    "Act rodou antes da sonda devolver false: {l:?}"
                );
            }

            let vistos = act.seen();
            assert!(
                vistos.iter().any(|e| matches!(
                    e,
                    Event::Bar {
                        open: false,
                        hidden: true
                    }
                )),
                "Act não viu Event::Bar{{open:false,hidden:true}} antes de rodar: {vistos:?}"
            );
            assert!(
                !vistos
                    .iter()
                    .any(|e| matches!(e, Event::Bar { open: true, .. })),
                "barra restaurada antes do Act: {vistos:?}"
            );

            let eventos = drain_events(&mut rx);
            assert_eq!(
                bar_events(&eventos),
                vec![false, true],
                "eventos da barra: {eventos:?}"
            );
            assert!(daemon.bar_visible(), "a barra deveria voltar visível");
        }

        // T16 (CA16)
        #[tokio::test]
        async fn t16_sonda_travada_ou_com_erro_nao_chama_act_e_restaura_barra() {
            for (nome, modo, exige_espera) in [
                ("sempre true", ProbeMode::Stuck, true),
                ("erro", ProbeMode::Error, false),
            ] {
                let log = Arc::new(Mutex::new(Vec::new()));
                let probe = ProbeBar::new(modo, log.clone());
                let act = ProbeAct::new(log.clone());
                let daemon = daemon_with_bar(probe.clone(), act.clone());
                daemon.bar(Some(true));
                let mut rx = daemon.events.subscribe();
                let inicio = Instant::now();
                pedir_confirmacao(&daemon, "digite ola").await;
                espera_idle(&daemon).await;
                let decorrido = inicio.elapsed();

                assert_eq!(act.calls(), 0, "{nome}: Act foi chamado");
                assert!(probe.calls() > 0, "{nome}: a sonda não foi consultada");
                if exige_espera {
                    assert!(
                        decorrido >= Duration::from_millis(900),
                        "{nome}: desistiu cedo demais ({decorrido:?})"
                    );
                }

                let eventos = drain_events(&mut rx);
                assert!(
                    eventos.iter().any(|e| matches!(
                        e,
                        Event::Action { name, status, .. }
                            if name == "type_text" && status == "failed"
                    )),
                    "{nome}: sem Action failed em {eventos:?}"
                );
                assert_eq!(
                    bar_events(&eventos),
                    vec![false, true],
                    "{nome}: eventos da barra: {eventos:?}"
                );
            }
        }

        struct SlowAct {
            started: tokio::sync::Notify,
            release: tokio::sync::Notify,
        }

        impl SlowAct {
            fn new() -> Arc<Self> {
                Arc::new(Self {
                    started: tokio::sync::Notify::new(),
                    release: tokio::sync::Notify::new(),
                })
            }
        }

        #[async_trait]
        impl Act for SlowAct {
            async fn type_text(
                &self,
                _text: &str,
                _alias: Option<WindowAlias>,
                _token: &CancellationToken,
            ) -> Result<ActOutcome, HandsError> {
                self.started.notify_one();
                self.release.notified().await;
                Ok(ActOutcome::Done(Verify::Confirmed))
            }

            async fn send_shortcut(
                &self,
                _shortcut: Shortcut,
                _token: &CancellationToken,
            ) -> Result<ActOutcome, HandsError> {
                Ok(ActOutcome::Done(Verify::Confirmed))
            }

            async fn click_text(
                &self,
                _text: &str,
                _token: &CancellationToken,
            ) -> Result<ActOutcome, HandsError> {
                Ok(ActOutcome::Done(Verify::Confirmed))
            }

            async fn fill_field(
                &self,
                _field: &str,
                _value: &str,
                _token: &CancellationToken,
            ) -> Result<ActOutcome, HandsError> {
                Ok(ActOutcome::Done(Verify::Confirmed))
            }
        }

        struct SlowScreen {
            started: tokio::sync::Notify,
            release: tokio::sync::Notify,
        }

        impl SlowScreen {
            fn new() -> Arc<Self> {
                Arc::new(Self {
                    started: tokio::sync::Notify::new(),
                    release: tokio::sync::Notify::new(),
                })
            }
        }

        #[async_trait]
        impl Screen for SlowScreen {
            async fn read(
                &self,
                _target: HandsScreenTarget,
                _token: &CancellationToken,
            ) -> Result<String, HandsError> {
                self.started.notify_one();
                self.release.notified().await;
                Ok("texto da tela".into())
            }
        }

        fn daemon_with_vision_slow(
            probe: Arc<dyn BarSurface>,
            screen: Arc<SlowScreen>,
        ) -> Arc<Daemon> {
            let llm = CountingLlm::new(vec![
                llm_tool_calls(&[("s1", "read_screen", json!({"target": "screen"}))]),
                llm_text("Resumo da tela."),
            ]);
            let grant = ScreenGrant::new();
            let screen: Arc<dyn Screen> = screen;
            let host = DesktopHost::new(Registry::builtin(), ReadTools::new(Discovery::default()))
                .with_guard(Arc::new(AllowGuard))
                .with_screen(screen.clone(), grant.clone());
            let agents: AgentsFile = toml::from_str(AGENTS_VISION).unwrap();
            let providers: ProvidersFile = toml::from_str(PROVIDERS_REMOTE).unwrap();
            let mut clients: BTreeMap<String, Arc<dyn LlmProvider>> = BTreeMap::new();
            clients.insert("p".into(), llm);
            let runner = Arc::new(Runner::new(agents, providers, clients, Arc::new(host)));
            let daemon = Arc::new(
                Daemon::new(
                    Config::default(),
                    Arc::new(FakeStt),
                    Arc::new(FakeTts),
                    Arc::new(FakeExec),
                )
                .with_runner(runner)
                .with_vision(grant)
                .with_workspace(screen, false)
                .with_bar_surface(probe),
            );
            daemon.set_autonomy_for_test(Autonomy::Confirm);
            daemon
        }

        #[tokio::test]
        async fn barra_aberta_durante_act_lento_so_aparece_depois() {
            let log = Arc::new(Mutex::new(Vec::new()));
            let probe = ProbeBar::new(ProbeMode::UnmappedAfterTrue, log.clone());
            let act = SlowAct::new();
            let daemon = daemon_with_bar(probe, act.clone());
            let mut rx = daemon.events.subscribe();

            pedir_confirmacao(&daemon, "digite ola").await;
            tokio::time::timeout(Duration::from_secs(1), act.started.notified())
                .await
                .expect("Act lento não começou");
            assert!(matches!(daemon.bar(Some(true)), Response::Ok { .. }));

            let durante = drain_events(&mut rx);
            assert!(
                !bar_events(&durante).contains(&true),
                "a barra abriu durante o Act: {durante:?}"
            );

            act.release.notify_one();
            espera_idle(&daemon).await;
            let depois = drain_events(&mut rx);
            assert_eq!(
                bar_events(&depois),
                vec![true],
                "a barra deveria abrir ao soltar o guard: {depois:?}"
            );
            assert!(daemon.bar_visible(), "a barra deveria ficar visível");
        }

        #[tokio::test]
        async fn barra_aberta_durante_captura_lenta_so_aparece_depois() {
            let log = Arc::new(Mutex::new(Vec::new()));
            let probe = ProbeBar::new(ProbeMode::UnmappedAfterTrue, log.clone());
            let screen = SlowScreen::new();
            let daemon = daemon_with_vision_slow(probe, screen.clone());
            let mut rx = daemon.events.subscribe();

            pedir_confirmacao(&daemon, "leia a tela").await;
            tokio::time::timeout(Duration::from_secs(1), screen.started.notified())
                .await
                .expect("captura lenta não começou");
            assert!(matches!(daemon.bar(Some(true)), Response::Ok { .. }));

            let durante = drain_events(&mut rx);
            assert!(
                !bar_events(&durante).contains(&true),
                "a barra abriu durante a captura: {durante:?}"
            );

            screen.release.notify_one();
            espera_idle(&daemon).await;
            let depois = drain_events(&mut rx);
            assert_eq!(
                bar_events(&depois),
                vec![true],
                "a barra deveria abrir ao soltar o guard: {depois:?}"
            );
            assert!(daemon.bar_visible(), "a barra deveria ficar visível");
        }

        // T17 (CA17)
        #[tokio::test]
        async fn t17_sonda_travada_ou_com_erro_nao_captura_tela() {
            for (nome, modo) in [
                ("sempre true", ProbeMode::Stuck),
                ("erro", ProbeMode::Error),
            ] {
                let log = Arc::new(Mutex::new(Vec::new()));
                let probe = ProbeBar::new(modo, log.clone());
                let screen = ProbeScreen::new();
                let daemon = daemon_with_vision(probe.clone(), screen.clone());
                daemon.bar(Some(true));
                let mut rx = daemon.events.subscribe();

                pedir_confirmacao(&daemon, "leia a tela").await;
                espera_idle(&daemon).await;

                assert_eq!(screen.captures(), 0, "{nome}: Screen foi chamada");
                let eventos = drain_events(&mut rx);
                assert_eq!(
                    bar_events(&eventos),
                    vec![false, true],
                    "{nome}: eventos da barra: {eventos:?}"
                );
            }
        }

        struct FakeTmux {
            sends: AtomicUsize,
            log: Arc<Mutex<Vec<String>>>,
            rx: Mutex<Option<broadcast::Receiver<Event>>>,
            seen: Mutex<Vec<Event>>,
        }

        impl FakeTmux {
            fn new(log: Arc<Mutex<Vec<String>>>) -> Arc<Self> {
                Arc::new(Self {
                    sends: AtomicUsize::new(0),
                    log,
                    rx: Mutex::new(None),
                    seen: Mutex::new(Vec::new()),
                })
            }

            fn watch(&self, rx: broadcast::Receiver<Event>) {
                *self.rx.lock().unwrap() = Some(rx);
            }

            fn record(&self, what: &str) {
                self.log.lock().unwrap().push(what.into());
                let mut guard = self.rx.lock().unwrap();
                if let Some(rx) = guard.as_mut() {
                    while let Ok(e) = rx.try_recv() {
                        self.seen.lock().unwrap().push(e);
                    }
                }
            }

            fn sends(&self) -> usize {
                self.sends.load(Ordering::SeqCst)
            }

            fn seen(&self) -> Vec<Event> {
                self.seen.lock().unwrap().clone()
            }
        }

        #[async_trait]
        impl Tmux for FakeTmux {
            async fn capture(
                &self,
                _target: Option<&str>,
                _lines: u16,
                _token: &CancellationToken,
            ) -> Result<String, HandsError> {
                self.record("tmux:capture");
                Ok("painel".into())
            }

            async fn send(
                &self,
                _target: Option<&str>,
                _text: &str,
                _token: &CancellationToken,
            ) -> Result<(), HandsError> {
                self.record("tmux:send");
                self.sends.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }

        const AGENTS_TMUX: &str = r#"
[agents.orchestrator]
provider = "p"
max_tool_calls = 3
timeout_secs = 5
allowed_tools = ["delegate_agent"]

[agents.desktop]
provider = "p"
max_tool_calls = 3
timeout_secs = 5
allowed_tools = ["tmux_send"]
"#;

        fn daemon_with_tmux(
            probe: Arc<dyn BarSurface>,
            log: Arc<Mutex<Vec<String>>>,
        ) -> (Arc<Daemon>, Arc<FakeTmux>) {
            let llm = CountingLlm::new(vec![
                llm_tool_calls(&[(
                    "c1",
                    "delegate_agent",
                    json!({"agent": "desktop", "task": "envie ola ao tmux"}),
                )]),
                llm_tool_calls(&[(
                    "c2",
                    "tmux_send",
                    json!({"target": "%1", "text": "ola"}),
                )]),
                llm_text("pedido"),
                llm_text("pronto"),
            ]);
            let host: Arc<dyn ToolHost> = Arc::new(DesktopHost::new(
                Registry::builtin(),
                ReadTools::new(Discovery::default()),
            ));
            let runner = runner_with(llm, AGENTS_TMUX, host);
            let tmux = FakeTmux::new(log);
            let daemon = Daemon::new(
                Config::default(),
                Arc::new(FakeStt),
                Arc::new(FakeTts),
                Arc::new(FakeExec),
            )
            .with_runner(runner)
            .with_tmux(tmux.clone())
            .with_bar_surface(probe);
            daemon.set_autonomy_for_test(Autonomy::Confirm);
            (Arc::new(daemon), tmux)
        }

        #[tokio::test]
        async fn tmux_send_esconde_barra_antes_e_restaura() {
            let log = Arc::new(Mutex::new(Vec::new()));
            let probe = ProbeBar::new(ProbeMode::UnmappedAfterTrue, log.clone());
            let (daemon, tmux) = daemon_with_tmux(probe.clone(), log.clone());
            daemon.bar(Some(true));
            tmux.watch(daemon.events.subscribe());
            let mut rx = daemon.events.subscribe();

            pedir_confirmacao(&daemon, "envie ola ao tmux").await;
            espera_idle(&daemon).await;

            assert_eq!(tmux.sends(), 1, "tmux deveria ter enviado uma vez");
            {
                let l = log.lock().unwrap();
                let sonda_false = l
                    .iter()
                    .position(|s| s == "probe:false")
                    .unwrap_or_else(|| panic!("sonda não devolveu false: {l:?}"));
                let tmux_pos = l
                    .iter()
                    .position(|s| s == "tmux:capture")
                    .unwrap_or_else(|| panic!("tmux não foi chamado: {l:?}"));
                assert!(
                    sonda_false < tmux_pos,
                    "tmux rodou antes da sonda devolver false: {l:?}"
                );
            }
            let vistos = tmux.seen();
            assert!(
                vistos.iter().any(|e| matches!(
                    e,
                    Event::Bar {
                        open: false,
                        hidden: true
                    }
                )),
                "tmux não viu Event::Bar{{open:false,hidden:true}} antes de rodar: {vistos:?}"
            );
            assert!(
                !vistos
                    .iter()
                    .any(|e| matches!(e, Event::Bar { open: true, .. })),
                "barra restaurada antes do tmux: {vistos:?}"
            );

            let eventos = drain_events(&mut rx);
            assert_eq!(
                bar_events(&eventos),
                vec![false, true],
                "eventos da barra: {eventos:?}"
            );
            assert!(daemon.bar_visible(), "a barra deveria voltar visível");
        }

        #[tokio::test]
        async fn tmux_send_nao_envia_se_sonda_travar_ou_der_erro() {
            for (nome, modo) in [
                ("sempre true", ProbeMode::Stuck),
                ("erro", ProbeMode::Error),
            ] {
                let log = Arc::new(Mutex::new(Vec::new()));
                let probe = ProbeBar::new(modo, log.clone());
                let (daemon, tmux) = daemon_with_tmux(probe.clone(), log.clone());
                daemon.bar(Some(true));
                let mut rx = daemon.events.subscribe();

                pedir_confirmacao(&daemon, "envie ola ao tmux").await;
                espera_idle(&daemon).await;

                assert_eq!(tmux.sends(), 0, "{nome}: tmux recebeu envio");
                assert!(probe.calls() > 0, "{nome}: a sonda não foi consultada");
                let eventos = drain_events(&mut rx);
                assert_eq!(
                    bar_events(&eventos),
                    vec![false, true],
                    "{nome}: eventos da barra: {eventos:?}"
                );
                assert!(
                    daemon.bar_visible(),
                    "{nome}: a barra deveria voltar visível"
                );
            }
        }
    }
}
