//! Ponte entre o laço do agente (brain) e o Tool Registry (policy) mais as ferramentas (hands).

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use omasky_brain::providers::{ImageMime, ImagePart, ToolDef};
use omasky_brain::runner::{ToolEffect, ToolHost, ToolOutput};
use omasky_hands::act::{
    Act, ActOutcome, UnavailableAct, valid_click_text, valid_label, valid_text as valid_act_text,
};
use omasky_hands::clipboard::{Clipboard, UnavailableClipboard};
use omasky_hands::folders::FolderLister;
use omasky_hands::guard::{ScreenBlocked, ScreenGuard, SystemGuard};
use omasky_hands::hypr::{Desktop, Unavailable};
use omasky_hands::screen::{
    CaptureRoute, ImageMime as HandsImageMime, Screen, ScreenImage,
    ScreenTarget as HandsScreenTarget, UnavailableScreen, WorkspaceMode, WorkspaceRead,
    filter_lines,
};
use omasky_hands::tmux::{
    DEFAULT_LINES, MAX_LINES, Tmux, UnavailableTmux, valid_target, valid_text,
};
use omasky_hands::tools::ReadTools;
use omasky_hands::{Executor, HandsError, SystemExecutor};
use omasky_intents::{Lang, ScreenTarget, SearchScope, Shortcut, WindowAlias};
use omasky_policy::registry::{Registry, Risk};
use serde_json::Value;
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

use crate::desktop::{announce, cmd_from_tool, open_url_failed, risk_of, search_failed};
use crate::tasks::{TaskError, TaskSet};
use crate::vision::{self, GrantTarget, ScreenGrant};

pub struct DesktopHost {
    registry: Registry,
    tools: ReadTools,
    desktop: Arc<dyn Desktop>,
    screen: Arc<dyn Screen>,
    tmux: Arc<dyn Tmux>,
    clipboard: Arc<dyn Clipboard>,
    act: Arc<dyn Act>,
    guard: Arc<dyn ScreenGuard>,
    grant: ScreenGrant,
    /// Raízes permitidas de `list_directory` (vazio: nada é listado).
    folders: Vec<PathBuf>,
    tasks: Option<Arc<TaskSet>>,
    launcher: Arc<dyn Executor>,
    /// Quanto esperar a restauração do workspace depois de um cancelamento.
    restore_budget: Duration,
}

const RUN_TASK: &str = "run_task";
const WEB_SEARCH: &str = "web_search";
const OPEN_URL: &str = "open_url";
const TASKS_OFF: &str = "tarefas desligadas";
const MAX_DESC_CHARS: usize = 80;
/// Leituras que só rodam com um grant armado pelo daemon (o modelo nunca arma).
const GRANT_READ_TOOLS: &[&str] = &[
    "read_screen",
    "read_workspace",
    "list_directory",
    "read_tmux",
    "read_page_text",
];

impl DesktopHost {
    pub fn new(registry: Registry, tools: ReadTools) -> Self {
        Self {
            registry,
            tools,
            desktop: Arc::new(Unavailable),
            screen: Arc::new(UnavailableScreen),
            tmux: Arc::new(UnavailableTmux),
            clipboard: Arc::new(UnavailableClipboard),
            act: Arc::new(UnavailableAct),
            guard: Arc::new(SystemGuard::default()),
            grant: ScreenGrant::new(),
            folders: Vec::new(),
            tasks: None,
            launcher: Arc::new(SystemExecutor::default()),
            restore_budget: Duration::from_secs(5),
        }
    }

    /// Troca o desktop (padrão `Unavailable`).
    pub fn with_desktop(mut self, desktop: Arc<dyn Desktop>) -> Self {
        self.desktop = desktop;
        self
    }

    /// Troca o executor usado por `web_search` e `open_url` (padrão `SystemExecutor`).
    pub fn with_launcher(mut self, launcher: Arc<dyn Executor>) -> Self {
        self.launcher = launcher;
        self
    }

    /// Liga o leitor de tela; `read_screen` só roda com o `grant` armado para o mesmo alvo.
    pub fn with_screen(mut self, screen: Arc<dyn Screen>, grant: ScreenGrant) -> Self {
        self.screen = screen;
        self.grant = grant;
        self
    }

    /// Liga a leitura/envio ao tmux e a seleção primária.
    pub fn with_tmux(mut self, tmux: Arc<dyn Tmux>) -> Self {
        self.tmux = tmux;
        self
    }

    pub fn with_clipboard(mut self, clipboard: Arc<dyn Clipboard>) -> Self {
        self.clipboard = clipboard;
        self
    }

    /// Liga as ações do Grupo A (`wtype`/`ydotool`) usadas depois da confirmação.
    pub fn with_act(mut self, act: Arc<dyn Act>) -> Self {
        self.act = act;
        self
    }

    /// Troca a guarda de tela bloqueada/DPMS (padrão `SystemGuard`).
    pub fn with_guard(mut self, guard: Arc<dyn ScreenGuard>) -> Self {
        self.guard = guard;
        self
    }

    /// Liga `list_directory`: só lista dentro de `roots` e com o `grant` de pasta armado.
    pub fn with_folders(mut self, roots: Vec<PathBuf>, grant: ScreenGrant) -> Self {
        self.folders = roots;
        self.grant = grant;
        self
    }

    /// `list_directory`: só roda com grant de pasta e dentro da raiz da chave do grant.
    async fn run_list_directory(
        &self,
        args: &Value,
        timeout: Duration,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let path = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| "caminho inválido".to_string())?
            .to_string();
        let Some(key) = self.grant.take_folder() else {
            return Err("listar pasta exige pedido explícito do usuário".to_string());
        };
        let roots: Vec<PathBuf> = self
            .folders
            .iter()
            .filter(|r| {
                r.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| key.dir_names().contains(&n.to_lowercase().as_str()))
            })
            .cloned()
            .collect();
        let job = tokio::task::spawn_blocking(move || FolderLister::list(&path, &roots));
        tokio::select! {
            _ = token.cancelled() => Err("cancelado".to_string()),
            r = tokio::time::timeout(timeout, job) => match r {
                Ok(Ok(Ok(text))) => {
                    self.grant.store_listing(&text);
                    Ok(text)
                }
                Ok(Ok(Err(e))) => Err(e.to_string()),
                _ => Err("não foi possível listar a pasta".to_string()),
            },
        }
    }

    /// Teto da espera pela restauração do `reveal` depois de um cancelamento (padrão 5 s).
    pub fn with_restore_budget(mut self, budget: Duration) -> Self {
        self.restore_budget = budget;
        self
    }

    /// Liga o catálogo de tarefas; sem ele (ou vazio) `run_task` some e recusa.
    pub fn with_tasks(mut self, tasks: Arc<TaskSet>) -> Self {
        self.tasks = Some(tasks);
        self
    }

    fn task_set(&self) -> Option<&TaskSet> {
        self.tasks.as_deref().filter(|t| !t.is_empty())
    }

    /// Descrição de `run_task` com o catálogo; o texto do TOML é dado: sem controle e truncado.
    fn run_task_description(base: &str, tasks: &TaskSet) -> String {
        let list: Vec<String> = tasks
            .iter()
            .map(|t| {
                let desc: String = t
                    .description
                    .chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .take(MAX_DESC_CHARS)
                    .collect();
                let names: Vec<&str> = t.params.keys().map(String::as_str).collect();
                format!("{}: {desc} (parâmetros: {})", t.id, names.join(", "))
            })
            .collect();
        format!("{base} Tarefas: {}", list.join("; "))
    }

    /// Revalida id e parâmetros sem iniciar nada; a recusa é frase fixa, sem valor.
    fn check_run_task(&self, args: &Value) -> Result<(), String> {
        let tasks = self.task_set().ok_or_else(|| TASKS_OFF.to_string())?;
        let id = args.get("id").and_then(Value::as_str).unwrap_or_default();
        let mut given = BTreeMap::new();
        if let Some(params) = args.get("params").and_then(Value::as_object) {
            for (name, value) in params {
                let value = value
                    .as_str()
                    .ok_or_else(|| TaskError::BadParam("?".into()).to_string())?;
                given.insert(name.clone(), value.to_string());
            }
        }
        tasks
            .prepare(id, &given)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn blocked_phrase(b: ScreenBlocked) -> String {
        b.phrase(Lang::PtBr).to_string()
    }

    async fn check_guard(&self, token: &CancellationToken) -> Result<(), String> {
        self.guard
            .check(token)
            .await
            .map_err(Self::blocked_phrase)
    }

    fn read_error(e: HandsError) -> String {
        match e {
            HandsError::Blocked(b) => Self::blocked_phrase(b),
            _ => vision::read_failed(Lang::PtBr).to_string(),
        }
    }

    fn type_text_args(args: &Value) -> Result<(String, Option<WindowAlias>), String> {
        let obj = args
            .as_object()
            .ok_or_else(|| "argumentos de digitação inválidos".to_string())?;
        if obj.keys().any(|k| k != "text" && k != "alias") {
            return Err("argumento inesperado".to_string());
        }
        let text = obj
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| "texto digitado inválido".to_string())?;
        if !valid_act_text(text) {
            return Err("texto digitado inválido".to_string());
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

    fn shortcut_args(args: &Value) -> Result<Shortcut, String> {
        let obj = args
            .as_object()
            .ok_or_else(|| "argumentos de atalho inválidos".to_string())?;
        if obj.keys().any(|k| k != "shortcut") {
            return Err("argumento inesperado".to_string());
        }
        obj.get("shortcut")
            .and_then(Value::as_str)
            .and_then(Shortcut::parse)
            .ok_or_else(|| "atalho inválido".to_string())
    }

    fn click_text_args(args: &Value) -> Result<String, String> {
        let obj = args
            .as_object()
            .ok_or_else(|| "argumentos de clique inválidos".to_string())?;
        if obj.keys().any(|k| k != "text") {
            return Err("argumento inesperado".to_string());
        }
        let text = obj
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| "texto de clique inválido".to_string())?;
        if !valid_click_text(text) {
            return Err("texto de clique inválido".to_string());
        }
        Ok(text.to_string())
    }

    fn fill_field_args(args: &Value) -> Result<(String, String), String> {
        let obj = args
            .as_object()
            .ok_or_else(|| "argumentos de preenchimento inválidos".to_string())?;
        if obj.keys().any(|k| k != "field" && k != "value") {
            return Err("argumento inesperado".to_string());
        }
        let field = obj
            .get("field")
            .and_then(Value::as_str)
            .ok_or_else(|| "campo inválido".to_string())?;
        let value = obj
            .get("value")
            .and_then(Value::as_str)
            .ok_or_else(|| "valor inválido".to_string())?;
        if !valid_label(field) || !valid_act_text(value) {
            return Err("campo ou valor inválido".to_string());
        }
        Ok((field.to_string(), value.to_string()))
    }

    fn act_outcome(tool: &str, r: Result<ActOutcome, HandsError>) -> Result<String, String> {
        match r {
            Ok(ActOutcome::Done(v)) => {
                Ok(vision::act_result(Lang::PtBr, tool, v).to_string())
            }
            Ok(ActOutcome::Refused(refusal)) => {
                Err(vision::act_refused(Lang::PtBr, refusal).to_string())
            }
            Err(HandsError::Blocked(b)) => Err(Self::blocked_phrase(b)),
            Err(HandsError::Cancelled) => Err("cancelado".to_string()),
            Err(_) => Err(vision::act_failed(Lang::PtBr).to_string()),
        }
    }

    async fn run_type_text(
        &self,
        args: &Value,
        timeout: Duration,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let (text, alias) = Self::type_text_args(args)?;
        if !self.grant.take(GrantTarget::TypeText) {
            return Err("'type_text' depende da confirmação do usuário".to_string());
        }
        self.check_guard(token).await?;
        let act: &dyn Act = &*self.act;
        let r = tokio::select! {
            _ = token.cancelled() => Err(HandsError::Cancelled),
            r = tokio::time::timeout(timeout, act.type_text(&text, alias, token)) => match r {
                Ok(r) => r,
                Err(_) => Err(HandsError::Timeout),
            },
        };
        Self::act_outcome("type_text", r)
    }

    async fn run_send_shortcut(
        &self,
        args: &Value,
        timeout: Duration,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let shortcut = Self::shortcut_args(args)?;
        if !self.grant.take(GrantTarget::Shortcut) {
            return Err("'send_shortcut' depende da confirmação do usuário".to_string());
        }
        self.check_guard(token).await?;
        let act: &dyn Act = &*self.act;
        let r = tokio::select! {
            _ = token.cancelled() => Err(HandsError::Cancelled),
            r = tokio::time::timeout(timeout, act.send_shortcut(shortcut, token)) => match r {
                Ok(r) => r,
                Err(_) => Err(HandsError::Timeout),
            },
        };
        Self::act_outcome("send_shortcut", r)
    }

    async fn run_click_text(
        &self,
        args: &Value,
        timeout: Duration,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let text = Self::click_text_args(args)?;
        if !self.grant.take(GrantTarget::ClickText) {
            return Err("'click_text' depende da confirmação do usuário".to_string());
        }
        self.check_guard(token).await?;
        let act: &dyn Act = &*self.act;
        let r = tokio::select! {
            _ = token.cancelled() => Err(HandsError::Cancelled),
            r = tokio::time::timeout(timeout, act.click_text(&text, token)) => match r {
                Ok(r) => r,
                Err(_) => Err(HandsError::Timeout),
            },
        };
        Self::act_outcome("click_text", r)
    }

    async fn run_fill_field(
        &self,
        args: &Value,
        timeout: Duration,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let (field, value) = Self::fill_field_args(args)?;
        if !self.grant.take(GrantTarget::FillField) {
            return Err("'fill_field' depende da confirmação do usuário".to_string());
        }
        self.check_guard(token).await?;
        let act: &dyn Act = &*self.act;
        let r = tokio::select! {
            _ = token.cancelled() => Err(HandsError::Cancelled),
            r = tokio::time::timeout(timeout, act.fill_field(&field, &value, token)) => match r {
                Ok(r) => r,
                Err(_) => Err(HandsError::Timeout),
            },
        };
        Self::act_outcome("fill_field", r)
    }

    async fn run_read_screen(
        &self,
        args: &Value,
        timeout: Duration,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let obj = args
            .as_object()
            .ok_or_else(|| "alvo de leitura inválido".to_string())?;
        if obj.keys().any(|k| k != "target" && k != "query") {
            return Err("argumento inesperado".to_string());
        }
        let target = match obj.get("target").and_then(Value::as_str) {
            Some("screen") => ScreenTarget::Screen,
            Some("active_window") => ScreenTarget::ActiveWindow,
            _ => return Err("alvo de leitura inválido".to_string()),
        };
        let query = match obj.get("query") {
            None => None,
            Some(v) => {
                let q = v
                    .as_str()
                    .ok_or_else(|| "busca inválida".to_string())?;
                let n = q.chars().count();
                if !(1..=100).contains(&n) || q.chars().any(char::is_control) {
                    return Err("busca inválida".to_string());
                }
                Some(q.to_string())
            }
        };
        let window = self.grant.take_window();
        if window.is_none() && !self.grant.take(target) {
            return Err("leitura de tela exige pedido explícito do usuário".to_string());
        }
        self.check_guard(token).await?;
        let hands_target = match target {
            ScreenTarget::Screen => HandsScreenTarget::Screen,
            ScreenTarget::ActiveWindow => HandsScreenTarget::ActiveWindow,
        };
        let failed = || vision::read_failed(Lang::PtBr).to_string();
        let read = tokio::select! {
            _ = token.cancelled() => Err("cancelado".to_string()),
            r = tokio::time::timeout(timeout, async {
                match window {
                    Some(alias) => self.screen.read_window(alias, token).await,
                    None => self.screen.read(hands_target, token).await,
                }
            }) => match r {
                Ok(Ok(text)) => Ok(text),
                Ok(Err(e)) => Err(Self::read_error(e)),
                Err(_) => Err(failed()),
            },
        }?;
        Ok(match query {
            Some(q) => filter_lines(&read, &q),
            None => read,
        })
    }

    /// `read_tmux`: exige grant de uso único e revalida alvo/linhas sem ecoar valores.
    async fn run_read_tmux(
        &self,
        args: &Value,
        timeout: Duration,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let obj = args
            .as_object()
            .ok_or_else(|| "alvo do tmux inválido".to_string())?;
        if obj.keys().any(|k| k != "target" && k != "lines") {
            return Err("argumento inesperado".to_string());
        }
        let target = match obj.get("target") {
            None => None,
            Some(v) => {
                let t = v
                    .as_str()
                    .ok_or_else(|| "alvo do tmux inválido".to_string())?;
                if !valid_target(t) {
                    return Err("alvo do tmux inválido".to_string());
                }
                Some(t.to_string())
            }
        };
        let lines = match obj.get("lines") {
            None => DEFAULT_LINES,
            Some(v) => v
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| (1..=MAX_LINES).contains(n))
                .ok_or_else(|| "linhas do tmux inválidas".to_string())?,
        };
        if !self.grant.take(GrantTarget::Tmux) {
            return Err("ler o tmux exige pedido explícito do usuário".to_string());
        }
        self.check_guard(token).await?;
        let failed = || vision::tmux_failed(Lang::PtBr).to_string();
        tokio::select! {
            _ = token.cancelled() => Err("cancelado".to_string()),
            r = tokio::time::timeout(timeout, self.tmux.capture(target.as_deref(), lines, token)) => match r {
                Ok(Ok(text)) => Ok(text),
                Ok(Err(HandsError::Blocked(b))) => Err(Self::blocked_phrase(b)),
                Ok(Err(_)) | Err(_) => Err(failed()),
            },
        }
    }

    /// `read_page_text`: exige grant de uso único e passa pela guarda de tela.
    async fn run_read_page_text(
        &self,
        args: &Value,
        timeout: Duration,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let obj = args
            .as_object()
            .ok_or_else(|| "argumento inesperado".to_string())?;
        if !obj.is_empty() {
            return Err("argumento inesperado".to_string());
        }
        if !self.grant.take(GrantTarget::Page) {
            return Err("ler a página exige pedido explícito do usuário".to_string());
        }
        self.check_guard(token).await?;
        let failed = || vision::page_failed(Lang::PtBr).to_string();
        tokio::select! {
            _ = token.cancelled() => Err("cancelado".to_string()),
            r = tokio::time::timeout(timeout, self.clipboard.read_primary(token)) => match r {
                Ok(Ok(text)) => Ok(text),
                Ok(Err(HandsError::Blocked(b))) => Err(Self::blocked_phrase(b)),
                Ok(Err(HandsError::Empty)) => Err("não há texto selecionado".to_string()),
                Ok(Err(_)) | Err(_) => Err(failed()),
            },
        }
    }

    /// Argumentos de `tmux_send`: alvo opcional válido e texto 1..500 sem controles proibidos.
    fn tmux_send_args(args: &Value) -> Result<(Option<String>, String), String> {
        let obj = args
            .as_object()
            .ok_or_else(|| "argumentos do tmux inválidos".to_string())?;
        if obj.keys().any(|k| k != "target" && k != "text") {
            return Err("argumento inesperado".to_string());
        }
        let target = match obj.get("target") {
            None => None,
            Some(v) => {
                let t = v
                    .as_str()
                    .ok_or_else(|| "alvo do tmux inválido".to_string())?;
                if !valid_target(t) {
                    return Err("alvo do tmux inválido".to_string());
                }
                Some(t.to_string())
            }
        };
        let text = obj
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| "texto do tmux inválido".to_string())?;
        if !valid_text(text) {
            return Err("texto do tmux inválido".to_string());
        }
        Ok((target, text.to_string()))
    }

    /// `tmux_send` só executa no host com a permissão de uso único armada (nunca pelo modelo).
    async fn run_tmux_send(
        &self,
        args: &Value,
        timeout: Duration,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let (target, text) = Self::tmux_send_args(args)?;
        if !self.grant.take(GrantTarget::TmuxSend) {
            return Err("'tmux_send' depende da confirmação do usuário".to_string());
        }
        self.check_guard(token).await?;
        let failed = || vision::tmux_send_failed(Lang::PtBr).to_string();
        let tmux: &dyn Tmux = &*self.tmux;
        tokio::select! {
            _ = token.cancelled() => Err("cancelado".to_string()),
            r = tokio::time::timeout(
                timeout,
                omasky_hands::tmux::send_verified(tmux, target.as_deref(), &text, token),
            ) => match r {
                Ok(Ok(omasky_hands::tmux::SendVerified::Sent(changed))) => {
                    Ok(vision::tmux_send_verified(Lang::PtBr, changed).to_string())
                }
                Ok(Ok(omasky_hands::tmux::SendVerified::SensitiveRefused)) => {
                    Err(vision::sensitive_refused(Lang::PtBr).to_string())
                }
                Ok(Err(HandsError::Blocked(b))) => Err(Self::blocked_phrase(b)),
                Ok(Err(_)) | Err(_) => Err(failed()),
            },
        }
    }

    /// Converte a imagem do leitor para o tipo do brain (só JPEG por enquanto).
    fn image_part(image: ScreenImage) -> ImagePart {
        let mime = match image.mime {
            HandsImageMime::Jpeg => ImageMime::Jpeg,
        };
        ImagePart::new(mime, image.data)
    }

    /// `read_workspace`: o modo e a rota vêm do grant armado pelo daemon, nunca do modelo.
    async fn run_read_workspace(
        &self,
        args: &Value,
        timeout: Duration,
        token: &CancellationToken,
    ) -> Result<ToolOutput, String> {
        let ws = args
            .get("workspace")
            .and_then(Value::as_u64)
            .and_then(|n| u8::try_from(n).ok())
            .filter(|n| (1..=10).contains(n))
            .ok_or_else(|| "workspace fora de 1 a 10".to_string())?;
        let (mode, route) = [
            (
                GrantTarget::WorkspaceList(ws),
                WorkspaceMode::ListOnly,
                CaptureRoute::Ocr,
            ),
            (
                GrantTarget::Workspace(ws, CaptureRoute::Ocr),
                WorkspaceMode::Passive,
                CaptureRoute::Ocr,
            ),
            (
                GrantTarget::Workspace(ws, CaptureRoute::Image),
                WorkspaceMode::Passive,
                CaptureRoute::Image,
            ),
            (
                GrantTarget::WorkspaceReveal(ws, CaptureRoute::Ocr),
                WorkspaceMode::Reveal,
                CaptureRoute::Ocr,
            ),
            (
                GrantTarget::WorkspaceReveal(ws, CaptureRoute::Image),
                WorkspaceMode::Reveal,
                CaptureRoute::Image,
            ),
        ]
        .into_iter()
        .find_map(|(target, mode, route)| self.grant.take(target).then_some((mode, route)))
        .ok_or_else(|| "leitura de workspace exige pedido explícito do usuário".to_string())?;
        self.check_guard(token).await?;
        let failed = || vision::read_failed(Lang::PtBr).to_string();
        // Estourar o teto age como cancelar: o leitor ganha um token filho e restaura o estado.
        let child = token.child_token();
        let read = self.screen.read_workspace(ws, mode, route, &child);
        tokio::pin!(read);
        let result = tokio::select! {
            r = &mut read => r,
            _ = tokio::time::sleep(timeout) => {
                child.cancel();
                tracing::warn!("leitura de workspace estourou o teto");
                self.await_restore(mode, &mut read).await;
                return Err(failed());
            }
            _ = token.cancelled() => {
                self.await_restore(mode, &mut read).await;
                return Err("cancelado".to_string());
            }
        };
        match result {
            Ok(r) => Ok(ToolOutput::new(
                r.text,
                r.images.into_iter().map(Self::image_part).collect(),
            )),
            Err(e) => {
                if matches!(e, HandsError::RestoreFailed) {
                    self.grant.note_restore_failed();
                    return Err(failed());
                }
                Err(Self::read_error(e))
            }
        }
    }

    /// Espera o leitor (já sinalizado) devolver o estado; falha ou demora marcam a flag.
    async fn await_restore(
        &self,
        mode: WorkspaceMode,
        read: &mut (impl Future<Output = Result<WorkspaceRead, HandsError>> + Unpin),
    ) {
        let restored = tokio::time::timeout(self.restore_budget, read).await;
        let failed = match restored {
            Ok(r) => matches!(r, Err(HandsError::RestoreFailed)),
            Err(_) => mode == WorkspaceMode::Reveal,
        };
        if failed {
            self.grant.note_restore_failed();
        }
    }

    /// Revalida os argumentos de `web_search` sem repetir o termo em erro algum.
    fn web_search_args(args: &Value) -> Result<(SearchScope, String), String> {
        let obj = args
            .as_object()
            .ok_or_else(|| "termo de pesquisa inválido".to_string())?;
        if obj.keys().any(|k| k != "query" && k != "scope") {
            return Err("argumento inesperado".to_string());
        }
        let query = obj
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(|| "termo de pesquisa inválido".to_string())?;
        let scope = match obj.get("scope") {
            None => SearchScope::Web,
            Some(value) => match value.as_str() {
                Some("web") => SearchScope::Web,
                Some("news") => SearchScope::News,
                Some("images") => SearchScope::Images,
                Some("videos") => SearchScope::Videos,
                Some("duckduckgo") => SearchScope::DuckDuckGo,
                _ => return Err("escopo de pesquisa inválido".to_string()),
            },
        };
        Ok((scope, query.to_string()))
    }

    async fn run_web_search(
        &self,
        args: &Value,
        timeout: Duration,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let (scope, query) = Self::web_search_args(args)?;
        let argv = omasky_policy::search_argv(scope, &query)?;
        tokio::select! {
            _ = token.cancelled() => Err("cancelado".to_string()),
            r = tokio::time::timeout(timeout, self.launcher.run(&argv, true, token)) => match r {
                Ok(Ok(())) => Ok(announce(WEB_SEARCH, Lang::PtBr)),
                Ok(Err(HandsError::Cancelled)) => Err("cancelado".to_string()),
                Ok(Err(_)) | Err(_) => Err(search_failed(Lang::PtBr).to_string()),
            },
        }
    }

    /// Revalida os argumentos de `open_url` sem repetir o endereço em erro algum.
    fn open_url_args(args: &Value) -> Result<String, String> {
        let obj = args
            .as_object()
            .ok_or_else(|| "endereço inválido".to_string())?;
        if obj.keys().any(|k| k != "url") {
            return Err("argumento inesperado".to_string());
        }
        let url = obj
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| "endereço inválido".to_string())?;
        omasky_policy::open_url_argv(url)?;
        Ok(url.to_string())
    }

    async fn run_open_url(
        &self,
        args: &Value,
        timeout: Duration,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let url = Self::open_url_args(args)?;
        let argv = omasky_policy::open_url_argv(&url)?;
        tokio::select! {
            _ = token.cancelled() => Err("cancelado".to_string()),
            r = tokio::time::timeout(timeout, self.launcher.run(&argv, true, token)) => match r {
                Ok(Ok(())) => Ok(announce(OPEN_URL, Lang::PtBr)),
                Ok(Err(HandsError::Cancelled)) => Err("cancelado".to_string()),
                Ok(Err(_)) | Err(_) => Err(open_url_failed(Lang::PtBr).to_string()),
            },
        }
    }

    async fn run_write(
        &self,
        tool: &str,
        args: &Value,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let cmd = cmd_from_tool(tool, args)?;
        if risk_of(&cmd) != Risk::Write {
            return Err(format!("'{tool}' depende da confirmação do usuário"));
        }
        let timeout = self
            .registry
            .get(tool)
            .map_or(Duration::from_secs(5), |s| s.timeout);
        tokio::select! {
            _ = token.cancelled() => Err("cancelado".to_string()),
            r = tokio::time::timeout(timeout, self.desktop.dispatch(&cmd, token)) => match r {
                Ok(Ok(())) => Ok(announce(tool, Lang::PtBr)),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Err(format!("a ferramenta '{tool}' passou do tempo limite")),
            },
        }
    }
}

#[async_trait]
impl ToolHost for DesktopHost {
    fn tool_defs(&self, allowed: &[String]) -> Vec<ToolDef> {
        self.registry
            .specs()
            .filter(|s| allowed.contains(&s.name))
            .filter_map(|s| {
                let description = if s.name == RUN_TASK {
                    Self::run_task_description(&s.description, self.task_set()?)
                } else {
                    s.description.clone()
                };
                Some(ToolDef {
                    name: s.name.clone(),
                    description,
                    schema: s.schema.clone(),
                })
            })
            .collect()
    }

    fn delegation_ready(&self, target: &str, allowed: &[String]) -> Result<(), String> {
        let only_grant_reads = !allowed.is_empty()
            && allowed
                .iter()
                .all(|t| GRANT_READ_TOOLS.contains(&t.as_str()));
        if only_grant_reads && !self.grant.is_armed() {
            return Err(format!(
                "as ferramentas do agente '{target}' exigem pedido explícito do usuário; oriente a dizer uma frase local como 'leia a tela', 'analisa o navegador', 'analisa workspace N', 'leia o tmux' ou 'leia a página', sem pedir confirmação"
            ));
        }
        Ok(())
    }

    fn authorize(
        &self,
        agent: &str,
        allowed: &[String],
        tool: &str,
        args: &Value,
    ) -> Result<ToolEffect, String> {
        let spec = self
            .registry
            .authorize(agent, allowed, tool, args)
            .map_err(|d| d.to_string())?;
        if tool == RUN_TASK {
            self.check_run_task(args)?;
        }
        if tool == WEB_SEARCH {
            let (scope, query) = Self::web_search_args(args)?;
            omasky_policy::search_argv(scope, &query)?;
        }
        if tool == OPEN_URL {
            Self::open_url_args(args)?;
        }
        Ok(match spec.risk {
            Risk::Read => ToolEffect::Read,
            Risk::Write => ToolEffect::Write,
            Risk::Dangerous => ToolEffect::Dangerous,
        })
    }

    async fn execute(
        &self,
        tool: &str,
        args: &Value,
        token: &CancellationToken,
    ) -> Result<String, String> {
        self.execute_rich(tool, args, token).await.map(|o| o.text)
    }

    async fn execute_rich(
        &self,
        tool: &str,
        args: &Value,
        token: &CancellationToken,
    ) -> Result<ToolOutput, String> {
        let spec = self
            .registry
            .get(tool)
            .ok_or_else(|| format!("ferramenta desconhecida: {tool}"))?;
        match spec.risk {
            Risk::Write => {
                if tool == WEB_SEARCH {
                    return self
                        .run_web_search(args, spec.timeout, token)
                        .await
                        .map(ToolOutput::text);
                }
                if tool == OPEN_URL {
                    return self
                        .run_open_url(args, spec.timeout, token)
                        .await
                        .map(ToolOutput::text);
                }
                return self
                    .run_write(tool, args, token)
                    .await
                    .map(ToolOutput::text);
            }
            Risk::Dangerous => {
                let result = match tool {
                    "tmux_send" => self.run_tmux_send(args, spec.timeout, token).await,
                    "type_text" => self.run_type_text(args, spec.timeout, token).await,
                    "send_shortcut" => self.run_send_shortcut(args, spec.timeout, token).await,
                    "click_text" => self.run_click_text(args, spec.timeout, token).await,
                    "fill_field" => self.run_fill_field(args, spec.timeout, token).await,
                    _ => {
                        return Err(format!("'{tool}' depende da confirmação do usuário"));
                    }
                };
                return result.map(ToolOutput::text);
            }
            Risk::Read => {}
        }
        if tool == "read_screen" {
            return self
                .run_read_screen(args, spec.timeout, token)
                .await
                .map(ToolOutput::text);
        }
        if tool == "read_tmux" {
            return self
                .run_read_tmux(args, spec.timeout, token)
                .await
                .map(ToolOutput::text);
        }
        if tool == "read_page_text" {
            return self
                .run_read_page_text(args, spec.timeout, token)
                .await
                .map(ToolOutput::text);
        }
        if tool == "list_directory" {
            return self
                .run_list_directory(args, spec.timeout, token)
                .await
                .map(ToolOutput::text);
        }
        if tool == "read_workspace" {
            return self.run_read_workspace(args, spec.timeout, token).await;
        }
        tokio::select! {
            _ = token.cancelled() => Err("cancelado".to_string()),
            r = tokio::time::timeout(spec.timeout, self.tools.call(tool, args)) => match r {
                Ok(result) => result.map(ToolOutput::text).map_err(|e| e.to_string()),
                Err(_) => Err(format!("a ferramenta '{tool}' passou do tempo limite")),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use omasky_hands::HandsError;
    use omasky_hands::discovery::Discovery;
    use omasky_hands::hypr::HyprCmd;
    use omasky_hands::screen::{
        ScreenTarget as HandsScreenTarget, WorkspaceMode, WorkspaceProbe, WorkspaceRead,
    };
    use serde_json::json;

    use omasky_hands::act::{ActRefusal, Verify};

    use crate::vision::GrantTarget;

    use super::*;

    struct AllowGuard;

    #[async_trait]
    impl ScreenGuard for AllowGuard {
        async fn check(&self, _token: &CancellationToken) -> Result<(), ScreenBlocked> {
            Ok(())
        }
    }

    struct BlockGuard;

    #[async_trait]
    impl ScreenGuard for BlockGuard {
        async fn check(&self, _token: &CancellationToken) -> Result<(), ScreenBlocked> {
            Err(ScreenBlocked::Locked)
        }
    }

    fn host() -> DesktopHost {
        DesktopHost::new(Registry::builtin(), ReadTools::new(Discovery::default()))
            .with_guard(Arc::new(AllowGuard))
    }

    fn list(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn authorize_nega_ferramenta_fora_da_lista() {
        let h = host();
        let allowed = list(&["get_themes"]);
        assert!(
            h.authorize("system", &allowed, "get_themes", &json!({}))
                .is_ok()
        );
        let err = h
            .authorize("system", &allowed, "get_plugins", &json!({}))
            .unwrap_err();
        assert!(err.contains("get_plugins"), "{err}");
    }

    #[test]
    fn delegacao_a_agente_so_com_leituras_que_exigem_grant_e_recusada_sem_grant() {
        let grant = ScreenGrant::new();
        let h = host().with_screen(Arc::new(UnavailableScreen), grant.clone());
        let reads = list(&["read_screen", "read_workspace"]);
        let err = h.delegation_ready("vision", &reads).unwrap_err();
        assert!(err.contains("pedido explícito"), "{err}");
        assert!(h.delegation_ready("vision", &list(&[])).is_ok());
        assert!(
            h.delegation_ready("vision", &list(&["read_screen", "get_themes"]))
                .is_ok()
        );
        let _guard = grant.arm(GrantTarget::Screen);
        assert!(h.delegation_ready("vision", &reads).is_ok());
    }

    #[test]
    fn tool_defs_so_devolve_as_permitidas() {
        let defs = host().tool_defs(&list(&["get_themes", "get_plugins"]));
        let mut names: Vec<_> = defs.iter().map(|d| d.name.as_str()).collect();
        names.sort();
        assert_eq!(names, vec!["get_plugins", "get_themes"]);
        assert!(host().tool_defs(&[]).is_empty());
    }

    #[derive(Default)]
    struct Fake(Mutex<Vec<String>>);

    #[async_trait]
    impl Desktop for Fake {
        async fn dispatch(
            &self,
            cmd: &HyprCmd,
            _token: &CancellationToken,
        ) -> Result<(), HandsError> {
            if let Ok(mut log) = self.0.lock() {
                log.push(cmd.expression());
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn execute_write_despacha_no_desktop() {
        let fake = Arc::new(Fake::default());
        let h = host().with_desktop(fake.clone());
        let token = CancellationToken::new();
        let r = h
            .execute("focus_workspace", &json!({"workspace": 3}), &token)
            .await;
        assert!(r.is_ok(), "{r:?}");
        let log = fake.0.lock().map(|l| l.clone()).unwrap_or_default();
        assert_eq!(log, [r#"hl.dsp.focus({ workspace = "3" })"#]);
    }

    #[tokio::test]
    async fn execute_dangerous_nunca_despacha() {
        let fake = Arc::new(Fake::default());
        let h = host().with_desktop(fake.clone());
        let r = h
            .execute("close_active_window", &json!({}), &CancellationToken::new())
            .await;
        assert!(r.is_err());
        assert!(fake.0.lock().map(|l| l.is_empty()).unwrap_or(false));
    }

    struct CountingScreen(std::sync::atomic::AtomicUsize, bool);

    impl CountingScreen {
        fn new(ok: bool) -> Arc<Self> {
            Arc::new(Self(Default::default(), ok))
        }
        fn count(&self) -> usize {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl Screen for CountingScreen {
        async fn read(
            &self,
            _t: HandsScreenTarget,
            _token: &CancellationToken,
        ) -> Result<String, HandsError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.1 {
                Ok("texto da tela".into())
            } else {
                Err(HandsError::Failed("SEGREDO-stderr".into()))
            }
        }
    }

    fn vision_host(ok: bool) -> (DesktopHost, Arc<CountingScreen>, ScreenGrant) {
        let screen = CountingScreen::new(ok);
        let grant = ScreenGrant::new();
        let h = host().with_screen(screen.clone(), grant.clone());
        (h, screen, grant)
    }

    async fn read_screen(h: &DesktopHost, target: &str) -> Result<String, String> {
        h.execute(
            "read_screen",
            &json!({"target": target}),
            &CancellationToken::new(),
        )
        .await
    }

    // T7
    #[tokio::test]
    async fn read_screen_sem_grant_recusa_sem_rodar_o_leitor() {
        let (h, screen, _grant) = vision_host(true);
        let err = read_screen(&h, "screen").await.unwrap_err();
        assert!(err.contains("pedido explícito"), "{err}");
        assert_eq!(screen.count(), 0);
    }

    #[tokio::test]
    async fn read_screen_alvo_diferente_do_grant_recusa() {
        let (h, screen, grant) = vision_host(true);
        let _guard = grant.arm(ScreenTarget::ActiveWindow);
        let err = read_screen(&h, "screen").await.unwrap_err();
        assert!(err.contains("pedido explícito"), "{err}");
        assert_eq!(screen.count(), 0);
    }

    #[tokio::test]
    async fn read_screen_com_grant_roda_uma_vez_e_a_segunda_recusa() {
        let (h, screen, grant) = vision_host(true);
        let _guard = grant.arm(ScreenTarget::Screen);
        assert_eq!(read_screen(&h, "screen").await.unwrap(), "texto da tela");
        assert_eq!(screen.count(), 1);
        let err = read_screen(&h, "screen").await.unwrap_err();
        assert!(err.contains("pedido explícito"), "{err}");
        assert_eq!(screen.count(), 1);
    }

    #[tokio::test]
    async fn read_screen_alvo_invalido_nao_gasta_o_grant() {
        let (h, screen, grant) = vision_host(true);
        let _guard = grant.arm(ScreenTarget::Screen);
        assert!(read_screen(&h, "tudo").await.is_err());
        assert!(grant.is_armed());
        assert_eq!(screen.count(), 0);
    }

    #[tokio::test]
    async fn read_screen_erro_do_leitor_e_frase_fixa_sem_eco() {
        let (h, screen, grant) = vision_host(false);
        let _guard = grant.arm(ScreenTarget::ActiveWindow);
        let err = read_screen(&h, "active_window").await.unwrap_err();
        assert!(!err.contains("SEGREDO"), "{err}");
        assert_eq!(err, vision::read_failed(Lang::PtBr));
        assert_eq!(screen.count(), 1);
    }

    #[tokio::test]
    async fn read_screen_sem_screen_configurado_falha_sem_eco() {
        let grant = ScreenGrant::new();
        let h = host().with_screen(Arc::new(UnavailableScreen), grant.clone());
        let _guard = grant.arm(ScreenTarget::Screen);
        let err = read_screen(&h, "screen").await.unwrap_err();
        assert_eq!(err, vision::read_failed(Lang::PtBr));
    }

    #[test]
    fn orchestrator_nao_autoriza_read_screen_e_o_host_nao_executa_sem_grant() {
        let (h, screen, _grant) = vision_host(true);
        let allowed = list(&["read_screen"]);
        let args = json!({"target": "screen"});
        assert!(
            h.authorize("orchestrator", &allowed, "read_screen", &args)
                .is_err()
        );
        assert!(
            h.authorize("vision", &allowed, "read_screen", &args)
                .is_ok()
        );
        assert_eq!(screen.count(), 0);
    }

    fn task_set(content: &str) -> Arc<TaskSet> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let ctx = omasky_hands::sandbox::SandboxCtx {
            home: home.clone(),
            runtime_dir: dir.path().join("run"),
            config_dir: home.join(".config/omasky"),
            state_dir: home.join(".local/state/omasky"),
            daemon_pid: std::process::id(),
        };
        let path = dir.path().join("tasks.toml");
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let load = TaskSet::load(&path, &ctx);
        assert!(load.problems.is_empty(), "{:?}", load.problems);
        Arc::new(load.set)
    }

    const TASKS: &str = r#"
[[tasks]]
id = "diga"
description = "Diz um nome"
argv = ["/usr/bin/echo", "{nome}"]
[tasks.params.nome]
regex = '[a-z]{1,10}'

[[tasks]]
id = "limpar"
description = "Limpa tudo"
argv = ["/usr/bin/true"]
"#;

    fn tasks_host() -> DesktopHost {
        host().with_tasks(task_set(TASKS))
    }

    // T31
    #[test]
    fn host_revalida_parametros_e_lista_tarefas() {
        let h = tasks_host();
        let allowed = list(&["run_task"]);
        let go = |a: Value| h.authorize("tasks", &allowed, "run_task", &a);
        assert!(matches!(
            go(json!({"id": "diga", "params": {"nome": "maria"}})),
            Ok(ToolEffect::Dangerous)
        ));
        assert!(go(json!({"id": "limpar"})).is_ok());
        assert_eq!(
            go(json!({"id": "nada"})).unwrap_err(),
            "tarefa desconhecida"
        );
        let err = go(json!({"id": "diga", "params": {"nome": "SEGREDO-9!"}})).unwrap_err();
        assert_eq!(err, "parâmetro 'nome' inválido");
        let err = go(json!({"id": "diga"})).unwrap_err();
        assert_eq!(err, "parâmetro 'nome' inválido");
        let err = go(json!({"id": "limpar", "params": {"x; rm": "SEGREDO"}})).unwrap_err();
        assert!(!err.contains("SEGREDO") && !err.contains("rm"), "{err}");

        let defs = h.tool_defs(&allowed);
        assert_eq!(defs.len(), 1);
        let d = &defs[0].description;
        assert!(d.contains("diga: Diz um nome (parâmetros: nome)"), "{d}");
        assert!(d.contains("limpar: Limpa tudo (parâmetros: )"), "{d}");
    }

    #[test]
    fn run_task_sem_tarefas_some_e_recusa() {
        let allowed = list(&["run_task"]);
        let args = json!({"id": "diga"});
        for h in [host(), host().with_tasks(Arc::new(TaskSet::default()))] {
            assert!(h.tool_defs(&allowed).is_empty());
            let err = h
                .authorize("tasks", &allowed, "run_task", &args)
                .unwrap_err();
            assert_eq!(err, "tarefas desligadas");
        }
    }

    // T32
    #[tokio::test]
    async fn host_nunca_executa_run_task() {
        let dir = tempfile::tempdir().unwrap();
        let marca = dir.path().join("marca");
        let toml = format!(
            "[[tasks]]\nid = \"toca\"\ndescription = \"d\"\nargv = [\"/usr/bin/touch\", \"{}\"]\n",
            marca.display()
        );
        let h = host().with_tasks(task_set(&toml));
        let r = h
            .execute(
                "run_task",
                &json!({"id": "toca"}),
                &CancellationToken::new(),
            )
            .await;
        assert_eq!(
            r.unwrap_err(),
            "'run_task' depende da confirmação do usuário"
        );
        assert!(!marca.exists());
        let r = host()
            .execute(
                "run_task",
                &json!({"id": "toca"}),
                &CancellationToken::new(),
            )
            .await;
        assert!(r.is_err());
    }

    /// Leitor de workspace falso: conta chamadas e guarda o modo recebido.
    struct WsScreen {
        reads: std::sync::atomic::AtomicUsize,
        probes: std::sync::atomic::AtomicUsize,
        modes: Mutex<Vec<(u8, WorkspaceMode)>>,
        routes: Mutex<Vec<CaptureRoute>>,
        images: Vec<ScreenImage>,
        result: Mutex<Option<Result<String, HandsError>>>,
        /// Ao ver o cancelamento, termina a "restauração" depois deste tempo.
        restore_delay: Option<Duration>,
        restored: std::sync::atomic::AtomicBool,
        /// A "restauração" depois do cancelamento falha.
        restore_fails: bool,
    }

    impl WsScreen {
        fn new(result: Result<String, HandsError>) -> Arc<Self> {
            Arc::new(Self {
                reads: Default::default(),
                probes: Default::default(),
                modes: Default::default(),
                routes: Default::default(),
                images: vec![],
                result: Mutex::new(Some(result)),
                restore_delay: None,
                restored: Default::default(),
                restore_fails: false,
            })
        }
        fn reads(&self) -> usize {
            self.reads.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn probes(&self) -> usize {
            self.probes.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn modes(&self) -> Vec<(u8, WorkspaceMode)> {
            self.modes.lock().map(|m| m.clone()).unwrap_or_default()
        }
        fn routes(&self) -> Vec<CaptureRoute> {
            self.routes.lock().map(|r| r.clone()).unwrap_or_default()
        }
        fn with_images(mut self, images: Vec<ScreenImage>) -> Self {
            self.images = images;
            self
        }
    }

    #[async_trait]
    impl Screen for WsScreen {
        async fn read(
            &self,
            _t: HandsScreenTarget,
            _token: &CancellationToken,
        ) -> Result<String, HandsError> {
            Err(HandsError::Failed("não usado".into()))
        }

        async fn read_workspace(
            &self,
            ws: u8,
            mode: WorkspaceMode,
            route: CaptureRoute,
            token: &CancellationToken,
        ) -> Result<WorkspaceRead, HandsError> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Ok(mut m) = self.modes.lock() {
                m.push((ws, mode));
            }
            if let Ok(mut r) = self.routes.lock() {
                r.push(route);
            }
            if let Some(delay) = self.restore_delay {
                token.cancelled().await;
                tokio::time::sleep(delay).await;
                self.restored
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                return Err(if self.restore_fails {
                    HandsError::RestoreFailed
                } else {
                    HandsError::Cancelled
                });
            }
            let r = self
                .result
                .lock()
                .ok()
                .and_then(|mut r| r.take())
                .unwrap_or(Err(HandsError::Failed("sem resultado".into())));
            r.map(|text| WorkspaceRead {
                text,
                images: self.images.clone(),
            })
        }

        async fn probe_workspace(
            &self,
            _ws: u8,
            _token: &CancellationToken,
        ) -> Result<WorkspaceProbe, HandsError> {
            self.probes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(HandsError::Failed("não usado".into()))
        }
    }

    fn ws_host(result: Result<String, HandsError>) -> (DesktopHost, Arc<WsScreen>, ScreenGrant) {
        let screen = WsScreen::new(result);
        let grant = ScreenGrant::new();
        let h = host().with_screen(screen.clone(), grant.clone());
        (h, screen, grant)
    }

    async fn read_workspace(h: &DesktopHost, args: Value) -> Result<String, String> {
        h.execute("read_workspace", &args, &CancellationToken::new())
            .await
    }

    // T32
    #[tokio::test]
    async fn read_workspace_sem_grant_ou_alvo_diferente_recusa_sem_ler() {
        let (h, screen, grant) = ws_host(Ok("relatório".into()));
        let err = read_workspace(&h, json!({"workspace": 3}))
            .await
            .unwrap_err();
        assert!(err.contains("pedido explícito"), "{err}");
        for outro in [
            GrantTarget::Workspace(4, CaptureRoute::Ocr),
            GrantTarget::WorkspaceList(4),
            GrantTarget::WorkspaceReveal(4, CaptureRoute::Ocr),
            GrantTarget::Screen,
            GrantTarget::ActiveWindow,
        ] {
            let _guard = grant.arm(outro);
            let err = read_workspace(&h, json!({"workspace": 3}))
                .await
                .unwrap_err();
            assert!(err.contains("pedido explícito"), "{err}");
            assert!(grant.is_armed(), "{outro:?} não é consumido");
        }
        assert_eq!(screen.reads(), 0);
        assert_eq!(screen.probes(), 0);
    }

    // T33
    #[tokio::test]
    async fn read_workspace_arg_invalido_nao_gasta_o_grant() {
        let (h, screen, grant) = ws_host(Ok("relatório".into()));
        let _guard = grant.arm(GrantTarget::Workspace(3, CaptureRoute::Ocr));
        for args in [
            json!({"workspace": 0}),
            json!({"workspace": 11}),
            json!({"workspace": "3"}),
            json!({"workspace": -1}),
            json!({}),
        ] {
            assert!(read_workspace(&h, args).await.is_err());
            assert!(grant.is_armed());
        }
        assert_eq!(screen.reads(), 0);
    }

    // T34
    #[tokio::test]
    async fn read_workspace_modos_por_grant() {
        let casos = [
            (
                GrantTarget::WorkspaceList(5),
                WorkspaceMode::ListOnly,
                CaptureRoute::Ocr,
            ),
            (
                GrantTarget::Workspace(5, CaptureRoute::Ocr),
                WorkspaceMode::Passive,
                CaptureRoute::Ocr,
            ),
            (
                GrantTarget::Workspace(5, CaptureRoute::Image),
                WorkspaceMode::Passive,
                CaptureRoute::Image,
            ),
            (
                GrantTarget::WorkspaceReveal(5, CaptureRoute::Ocr),
                WorkspaceMode::Reveal,
                CaptureRoute::Ocr,
            ),
            (
                GrantTarget::WorkspaceReveal(5, CaptureRoute::Image),
                WorkspaceMode::Reveal,
                CaptureRoute::Image,
            ),
        ];
        for (alvo, modo, rota) in casos {
            let (h, screen, grant) = ws_host(Ok("relatório".into()));
            let _guard = grant.arm(alvo);
            let r = read_workspace(&h, json!({"workspace": 5})).await;
            assert_eq!(r.unwrap(), "relatório");
            assert_eq!(screen.modes(), [(5, modo)]);
            assert_eq!(screen.routes(), [rota]);
            assert!(!grant.is_armed(), "uso único");
            assert!(read_workspace(&h, json!({"workspace": 5})).await.is_err());
            assert_eq!(screen.reads(), 1);
        }
    }

    // Fase 4h: `execute_rich` devolve as imagens do leitor convertidas em `ImagePart`;
    // `execute` continua só com o texto. `Debug` nunca mostra os bytes.
    #[tokio::test]
    async fn read_workspace_rich_devolve_imagens_e_texto_sem_bytes() {
        let img = ScreenImage {
            mime: HandsImageMime::Jpeg,
            data: b"SEGREDO-IMG".to_vec(),
        };
        let screen = Arc::new(
            Arc::try_unwrap(WsScreen::new(Ok("relatório".into())))
                .ok()
                .unwrap()
                .with_images(vec![img]),
        );
        let grant = ScreenGrant::new();
        let h = host().with_screen(screen.clone(), grant.clone());
        let _guard = grant.arm(GrantTarget::Workspace(2, CaptureRoute::Image));
        let out = h
            .execute_rich(
                "read_workspace",
                &json!({"workspace": 2}),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(out.text, "relatório");
        assert_eq!(out.images.len(), 1);
        assert_eq!(out.images[0].mime, ImageMime::Jpeg);
        assert_eq!(out.images[0].data, b"SEGREDO-IMG");
        assert_eq!(screen.routes(), [CaptureRoute::Image]);
        let dbg = format!("{out:?}");
        assert!(!dbg.contains("SEGREDO"), "Debug vazou bytes: {dbg}");
        assert!(dbg.contains("ImagePart(image/jpeg, 11 bytes)"), "{dbg}");

        // A rota textual (`execute`) descarta imagens.
        let screen = Arc::new(
            Arc::try_unwrap(WsScreen::new(Ok("relatório".into())))
                .ok()
                .unwrap()
                .with_images(vec![ScreenImage {
                    mime: HandsImageMime::Jpeg,
                    data: b"SEGREDO-IMG".to_vec(),
                }]),
        );
        let grant = ScreenGrant::new();
        let h = host().with_screen(screen.clone(), grant.clone());
        let _guard = grant.arm(GrantTarget::Workspace(2, CaptureRoute::Image));
        let text = read_workspace(&h, json!({"workspace": 2})).await.unwrap();
        assert_eq!(text, "relatório");
        assert!(!text.contains("SEGREDO"));
        assert_eq!(screen.routes(), [CaptureRoute::Image]);
    }

    // T35
    #[tokio::test]
    async fn read_workspace_erro_e_frase_fixa_e_restore_failed_marca_flag() {
        let (h, _screen, grant) = ws_host(Err(HandsError::Failed("SEGREDO-stderr".into())));
        let _guard = grant.arm(GrantTarget::Workspace(2, CaptureRoute::Ocr));
        let err = read_workspace(&h, json!({"workspace": 2}))
            .await
            .unwrap_err();
        assert_eq!(err, vision::read_failed(Lang::PtBr));
        assert!(!grant.restore_failed());

        let (h, _screen, grant) = ws_host(Err(HandsError::RestoreFailed));
        let _guard = grant.arm(GrantTarget::WorkspaceReveal(2, CaptureRoute::Ocr));
        let err = read_workspace(&h, json!({"workspace": 2}))
            .await
            .unwrap_err();
        assert_eq!(err, vision::read_failed(Lang::PtBr));
        assert!(grant.restore_failed());
    }

    // T36
    #[tokio::test]
    async fn host_aguarda_restauracao_apos_cancelamento() {
        let screen = Arc::new(WsScreen {
            restore_delay: Some(Duration::from_millis(300)),
            ..Arc::try_unwrap(WsScreen::new(Ok(String::new())))
                .ok()
                .unwrap()
        });
        let grant = ScreenGrant::new();
        let h = host()
            .with_screen(screen.clone(), grant.clone())
            .with_restore_budget(Duration::from_secs(5));
        let _guard = grant.arm(GrantTarget::WorkspaceReveal(2, CaptureRoute::Ocr));
        let token = CancellationToken::new();
        let t = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            t.cancel();
        });
        let r = h
            .execute("read_workspace", &json!({"workspace": 2}), &token)
            .await;
        assert!(r.is_err());
        assert!(
            screen.restored.load(std::sync::atomic::Ordering::SeqCst),
            "o host voltou antes da restauração"
        );
    }

    #[tokio::test]
    async fn host_nao_espera_alem_do_restore_budget() {
        let screen = Arc::new(WsScreen {
            restore_delay: Some(Duration::from_secs(30)),
            ..Arc::try_unwrap(WsScreen::new(Ok(String::new())))
                .ok()
                .unwrap()
        });
        let grant = ScreenGrant::new();
        let h = host()
            .with_screen(screen, grant.clone())
            .with_restore_budget(Duration::from_millis(200));
        let _guard = grant.arm(GrantTarget::WorkspaceReveal(2, CaptureRoute::Ocr));
        let token = CancellationToken::new();
        token.cancel();
        let inicio = std::time::Instant::now();
        let r = h
            .execute("read_workspace", &json!({"workspace": 2}), &token)
            .await;
        assert!(r.is_err());
        assert!(inicio.elapsed() < Duration::from_secs(5));
    }
    async fn host_com_restauracao(fails: bool) -> (DesktopHost, Arc<WsScreen>, ScreenGrant) {
        let screen = Arc::new(WsScreen {
            restore_delay: Some(Duration::from_millis(200)),
            restore_fails: fails,
            ..Arc::try_unwrap(WsScreen::new(Ok(String::new())))
                .ok()
                .unwrap()
        });
        let grant = ScreenGrant::new();
        let h = host()
            .with_screen(screen.clone(), grant.clone())
            .with_restore_budget(Duration::from_secs(5));
        (h, screen, grant)
    }

    // o teto estourado age como cancelamento: sinaliza e espera a restauração.
    #[tokio::test]
    async fn timeout_do_host_sinaliza_e_espera_a_restauracao() {
        let (h, screen, grant) = host_com_restauracao(false).await;
        let _guard = grant.arm(GrantTarget::WorkspaceReveal(2, CaptureRoute::Ocr));
        let r = h
            .run_read_workspace(
                &json!({"workspace": 2}),
                Duration::from_millis(50),
                &CancellationToken::new(),
            )
            .await;
        assert_eq!(r.unwrap_err(), vision::read_failed(Lang::PtBr));
        assert!(
            screen.restored.load(std::sync::atomic::Ordering::SeqCst),
            "o host voltou antes da restauração"
        );
        assert!(!grant.restore_failed());
    }

    #[tokio::test]
    async fn timeout_do_host_com_restauracao_falha_marca_flag() {
        let (h, _screen, grant) = host_com_restauracao(true).await;
        let _guard = grant.arm(GrantTarget::WorkspaceReveal(2, CaptureRoute::Ocr));
        let r = h
            .run_read_workspace(
                &json!({"workspace": 2}),
                Duration::from_millis(50),
                &CancellationToken::new(),
            )
            .await;
        assert!(r.is_err());
        assert!(grant.restore_failed());
    }

    // cancelamento com restauração falha também marca a flag.
    #[tokio::test]
    async fn cancelamento_com_restauracao_falha_marca_flag() {
        let (h, _screen, grant) = host_com_restauracao(true).await;
        let _guard = grant.arm(GrantTarget::WorkspaceReveal(2, CaptureRoute::Ocr));
        let token = CancellationToken::new();
        let t = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            t.cancel();
        });
        let r = h
            .execute("read_workspace", &json!({"workspace": 2}), &token)
            .await;
        assert!(r.is_err());
        assert!(grant.restore_failed());
    }

    #[derive(Default)]
    struct RecordingLauncher {
        calls: Mutex<Vec<(Vec<String>, bool)>>,
    }

    impl RecordingLauncher {
        fn calls(&self) -> Vec<(Vec<String>, bool)> {
            self.calls.lock().map(|c| c.clone()).unwrap_or_default()
        }
    }

    #[async_trait]
    impl omasky_hands::Executor for RecordingLauncher {
        async fn run(
            &self,
            argv: &[String],
            detach: bool,
            _token: &CancellationToken,
        ) -> Result<(), HandsError> {
            if let Ok(mut c) = self.calls.lock() {
                c.push((argv.to_vec(), detach));
            }
            Ok(())
        }
    }

    // T8 (CA4)
    #[tokio::test]
    async fn web_search_executa_argv_da_tabela_e_recusa_argumentos_invalidos() {
        let launcher = Arc::new(RecordingLauncher::default());
        let h = host().with_launcher(launcher.clone());
        let token = CancellationToken::new();
        let out = h
            .execute(
                "web_search",
                &json!({"query": "kubernetes", "scope": "news"}),
                &token,
            )
            .await
            .unwrap();
        assert!(!out.is_empty());
        assert!(!out.contains("kubernetes"), "{out}");
        assert!(!out.to_lowercase().contains("http"), "{out}");
        assert_eq!(
            launcher.calls(),
            vec![(
                vec![
                    "omarchy".to_string(),
                    "launch".to_string(),
                    "browser".to_string(),
                    "https://www.google.com/search?tbm=nws&q=kubernetes".to_string(),
                ],
                true,
            )]
        );
        let out_padrao = h
            .execute("web_search", &json!({"query": "café"}), &token)
            .await
            .unwrap();
        assert_eq!(out_padrao, out, "a frase de sucesso é fixa");
        assert!(!out_padrao.contains("café"), "{out_padrao}");
        let calls = launcher.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].0[3], "https://www.google.com/search?q=caf%C3%A9");
        assert!(calls[1].1);
        let longo = "a".repeat(101);
        let invalidos = vec![
            json!({}),
            json!({"query": ""}),
            json!({"query": "   "}),
            json!({"query": longo}),
            json!({"query": "SEGREDO_XYZ\u{7}"}),
            json!({"query": "x", "scope": "maps"}),
            json!({"query": "x", "extra": true}),
            json!({"query": 3}),
        ];
        for bad in invalidos {
            let err = h.execute("web_search", &bad, &token).await.unwrap_err();
            assert!(!err.contains("SEGREDO_XYZ"), "{bad}: {err}");
            assert!(!err.contains(&longo), "{bad}: {err}");
        }
        assert_eq!(
            launcher.calls().len(),
            2,
            "argumentos inválidos não podem executar"
        );
    }

    #[tokio::test]
    async fn open_url_executa_argv_fixo_e_recusa_url_invalida_sem_ecoar() {
        let launcher = Arc::new(RecordingLauncher::default());
        let h = host().with_launcher(launcher.clone());
        let token = CancellationToken::new();
        let url = "https://example.com/a?b=1#topo";
        let out = h
            .execute("open_url", &json!({"url": url}), &token)
            .await
            .unwrap();
        assert_eq!(out, "Abrindo o site.");
        assert!(!out.contains("example.com"), "{out}");
        assert_eq!(
            launcher.calls(),
            vec![(
                vec![
                    "omarchy".to_string(),
                    "launch".to_string(),
                    "browser".to_string(),
                    url.to_string(),
                ],
                true,
            )]
        );
        let longo = format!("https://example.com/{}", "a".repeat(600));
        let invalidos = vec![
            json!({}),
            json!({"url": ""}),
            json!({"url": "javascript:alert(1)"}),
            json!({"url": "file:///etc/passwd"}),
            json!({"url": "https://user:pass@example.com"}),
            json!({"url": "https://exa mple.com"}),
            json!({"url": "https://example.com/SEGREDO_XYZ\u{7}"}),
            json!({"url": longo.clone()}),
            json!({"url": "https://example.com", "extra": true}),
            json!({"url": 3}),
        ];
        let allowed = vec!["open_url".to_string()];
        for bad in invalidos {
            let err = h.execute("open_url", &bad, &token).await.unwrap_err();
            assert!(!err.contains("SEGREDO_XYZ"), "{bad}: {err}");
            assert!(!err.contains("example.com"), "{bad}: {err}");
            assert!(!err.contains(&longo), "{bad}: {err}");
            let auth = h.authorize("browser", &allowed, "open_url", &bad);
            assert!(auth.is_err(), "{bad}: authorize deveria negar");
        }
        assert_eq!(
            launcher.calls().len(),
            1,
            "argumentos inválidos não podem executar"
        );
    }

    #[tokio::test]
    async fn open_url_com_falha_do_launcher_nao_ecoa_url() {
        struct FailingLauncher;
        #[async_trait]
        impl omasky_hands::Executor for FailingLauncher {
            async fn run(
                &self,
                _argv: &[String],
                _detach: bool,
                _token: &CancellationToken,
            ) -> Result<(), HandsError> {
                Err(HandsError::Failed("x".into()))
            }
        }
        let h = host().with_launcher(Arc::new(FailingLauncher));
        let token = CancellationToken::new();
        let err = h
            .execute("open_url", &json!({"url": "https://example.com/segredo"}), &token)
            .await
            .unwrap_err();
        assert_eq!(err, "Não consegui abrir o site.");
        assert!(!err.contains("example.com"), "{err}");
        assert!(!err.contains("segredo"), "{err}");
    }

    mod pasta {
        use std::fs;
        use std::path::PathBuf;

        use omasky_intents::FolderKey;
        use tempfile::TempDir;

        use super::*;

        fn com_pasta() -> (TempDir, PathBuf, DesktopHost, ScreenGrant) {
            let tmp = TempDir::new().unwrap();
            let root = tmp.path().join("Downloads");
            fs::create_dir(&root).unwrap();
            let root = fs::canonicalize(&root).unwrap();
            fs::write(root.join("relatorio_final"), b"x").unwrap();
            let grant = ScreenGrant::new();
            let h = host().with_folders(vec![root.clone()], grant.clone());
            (tmp, root, h, grant)
        }

        async fn lista(h: &DesktopHost, path: &std::path::Path) -> Result<String, String> {
            h.execute(
                "list_directory",
                &json!({"path": path.to_str().unwrap()}),
                &CancellationToken::new(),
            )
            .await
        }

        // T12 (CA4, CA7)
        #[tokio::test]
        async fn list_directory_sem_grant_ou_com_outro_alvo_recusa() {
            let (_tmp, root, h, grant) = com_pasta();
            let err = lista(&h, &root).await.unwrap_err();
            assert!(err.contains("pedido explícito"), "{err}");
            assert!(!err.contains("relatorio_final"), "{err}");
            for outro in [
                GrantTarget::Screen,
                GrantTarget::ActiveWindow,
                GrantTarget::WorkspaceList(3),
            ] {
                let _guard = grant.arm(outro);
                let err = lista(&h, &root).await.unwrap_err();
                assert!(err.contains("pedido explícito"), "{err}");
                assert!(grant.is_armed(), "{outro:?} não é consumido");
            }
        }

        // T12 (CA4, CA7)
        #[tokio::test]
        async fn list_directory_com_grant_lista_e_consome_o_grant() {
            let (_tmp, root, h, grant) = com_pasta();
            {
                let _guard = grant.arm(GrantTarget::Folder(FolderKey::Downloads));
                let out = lista(&h, &root).await.unwrap();
                assert!(out.contains("relatorio_final"), "{out}");
                assert!(!grant.is_armed(), "uso único");
            }
            let err = lista(&h, &root).await.unwrap_err();
            assert!(err.contains("pedido explícito"), "{err}");
        }

        // T12 (CA6): o host também confere a allowlist
        #[tokio::test]
        async fn list_directory_fora_da_allowlist_recusa_sem_listar() {
            let (tmp, _root, h, grant) = com_pasta();
            let fora = tmp.path().join("fora");
            fs::create_dir(&fora).unwrap();
            fs::write(fora.join("proibido_x"), b"x").unwrap();
            let _guard = grant.arm(GrantTarget::Folder(FolderKey::Downloads));
            let err = lista(&h, &fora).await.unwrap_err();
            assert!(!err.contains("proibido_x"), "{err}");
        }
    }

    struct FakeTmux {
        captured: Mutex<Vec<(Option<String>, u16)>>,
        sent: Mutex<Vec<(Option<String>, String)>>,
        capture_result: Mutex<Option<Result<String, HandsError>>>,
        send_result: Mutex<Option<Result<(), HandsError>>>,
    }

    impl FakeTmux {
        fn new(capture: Result<String, HandsError>) -> Arc<Self> {
            Arc::new(Self {
                captured: Mutex::new(Vec::new()),
                sent: Mutex::new(Vec::new()),
                capture_result: Mutex::new(Some(capture)),
                send_result: Mutex::new(Some(Ok(()))),
            })
        }
        fn fail_send(self: Arc<Self>) -> Arc<Self> {
            *self.send_result.lock().unwrap() = Some(Err(HandsError::Failed("SEGREDO".into())));
            self
        }
    }

    #[async_trait]
    impl Tmux for FakeTmux {
        async fn capture(
            &self,
            target: Option<&str>,
            lines: u16,
            _token: &CancellationToken,
        ) -> Result<String, HandsError> {
            self.captured
                .lock()
                .unwrap()
                .push((target.map(str::to_string), lines));
            self.capture_result
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| Err(HandsError::Failed("sem resultado".into())))
        }
        async fn send(
            &self,
            target: Option<&str>,
            text: &str,
            _token: &CancellationToken,
        ) -> Result<(), HandsError> {
            self.sent
                .lock()
                .unwrap()
                .push((target.map(str::to_string), text.to_string()));
            self.send_result
                .lock()
                .unwrap()
                .take()
                .unwrap_or(Ok(()))
        }
    }

    struct FakeClipboard {
        calls: Mutex<usize>,
        result: Mutex<Option<Result<String, HandsError>>>,
    }

    impl FakeClipboard {
        fn new(result: Result<String, HandsError>) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(0),
                result: Mutex::new(Some(result)),
            })
        }
    }

    #[async_trait]
    impl Clipboard for FakeClipboard {
        async fn read_primary(&self, _token: &CancellationToken) -> Result<String, HandsError> {
            *self.calls.lock().unwrap() += 1;
            self.result
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| Err(HandsError::Failed("sem resultado".into())))
        }
    }

    // T9 (B5): query filtra linhas sem caixa/acento e não vaza em erro.
    #[tokio::test]
    async fn read_screen_com_query_filtra_linhas_e_sem_match_e_frase_fixa() {
        let (h, _screen, grant) = vision_host(true);
        let _guard = grant.arm(ScreenTarget::Screen);
        let h = h.with_screen(
            Arc::new(TextScreen("ok
Erro: café
linha comum
ERRO outro".into())),
            grant.clone(),
        );
        let out = h
            .execute(
                "read_screen",
                &json!({"target": "screen", "query": "ERRO"}),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(out.contains("Erro: café") && out.contains("ERRO outro"), "{out}");
        assert!(!out.contains("linha comum"), "{out}");

        let _guard = grant.arm(ScreenTarget::Screen);
        let out = h
            .execute(
                "read_screen",
                &json!({"target": "screen", "query": "cafe"}),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(out, "Erro: café");

        let _guard = grant.arm(ScreenTarget::Screen);
        let out = h
            .execute(
                "read_screen",
                &json!({"target": "screen", "query": "ausente"}),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(out, "nenhuma linha corresponde à busca");

        let _guard = grant.arm(ScreenTarget::Screen);
        for bad in [
            json!({"target": "screen", "query": "SEGREDO\u{7}"}),
            json!({"target": "screen", "query": "x".repeat(101)}),
        ] {
            let err = h
                .execute("read_screen", &bad, &CancellationToken::new())
                .await
                .unwrap_err();
            assert!(!err.contains("SEGREDO"), "{err}");
        }
        assert!(grant.is_armed(), "query inválida não gasta o grant");
    }

    struct TextScreen(String);

    #[async_trait]
    impl Screen for TextScreen {
        async fn read(
            &self,
            _t: HandsScreenTarget,
            _token: &CancellationToken,
        ) -> Result<String, HandsError> {
            Ok(self.0.clone())
        }
    }

    // T9 (B1/B4): grant de uso único para read_tmux; guarda bloqueia read_screen/workspace.
    #[tokio::test]
    async fn read_tmux_exige_grant_de_uso_unico_e_valida_args() {
        let tmux = FakeTmux::new(Ok("painel".into()));
        let grant = ScreenGrant::new();
        let h = host().with_tmux(tmux.clone()).with_screen(
            Arc::new(UnavailableScreen),
            grant.clone(),
        );
        let err = h
            .execute("read_tmux", &json!({}), &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(err.contains("pedido explícito"), "{err}");
        for bad in [
            json!({"target": "-x"}),
            json!({"target": "%x"}),
            json!({"target": "a b"}),
            json!({"lines": 0}),
            json!({"lines": 501}),
            json!({"target": "%1", "extra": 1}),
        ] {
            let _g = grant.arm(GrantTarget::Tmux);
            assert!(
                h.execute("read_tmux", &bad, &CancellationToken::new())
                    .await
                    .is_err(),
                "{bad}"
            );
            assert!(grant.is_armed(), "args inválidos não gastam o grant: {bad}");
        }
        assert!(tmux.captured.lock().unwrap().is_empty());
        let _guard = grant.arm(GrantTarget::Tmux);
        let out = h
            .execute(
                "read_tmux",
                &json!({"target": "%2", "lines": 50}),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(out, "painel");
        assert_eq!(
            tmux.captured.lock().unwrap().as_slice(),
            [(Some("%2".to_string()), 50)]
        );
        assert!(!grant.is_armed(), "uso único");
        let _guard = grant.arm(GrantTarget::Page);
        assert!(
            h.execute("read_tmux", &json!({}), &CancellationToken::new())
                .await
                .is_err(),
            "grant de página não serve para tmux"
        );
    }

    // T9 (B3): read_page_text exige grant de uso único e guarda de tela.
    #[tokio::test]
    async fn read_page_text_exige_grant_e_respeita_guarda() {
        let clip = FakeClipboard::new(Ok("texto da página".into()));
        let grant = ScreenGrant::new();
        let h = host()
            .with_clipboard(clip.clone())
            .with_screen(Arc::new(UnavailableScreen), grant.clone());
        let err = h
            .execute("read_page_text", &json!({}), &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(err.contains("pedido explícito"), "{err}");
        let _guard = grant.arm(GrantTarget::Page);
        assert!(
            h.execute("read_page_text", &json!({"x": 1}), &CancellationToken::new())
                .await
                .is_err()
        );
        assert!(grant.is_armed(), "campo extra não gasta o grant");
        let _guard = grant.arm(GrantTarget::Page);
        let out = h
            .execute("read_page_text", &json!({}), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, "texto da página");
        assert_eq!(*clip.calls.lock().unwrap(), 1);

        let clip = FakeClipboard::new(Ok("nao deveria ler".into()));
        let h = host()
            .with_clipboard(clip.clone())
            .with_guard(Arc::new(BlockGuard))
            .with_screen(Arc::new(UnavailableScreen), grant.clone());
        let _guard = grant.arm(GrantTarget::Page);
        let err = h
            .execute("read_page_text", &json!({}), &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(err, "A tela está bloqueada; não vou ler nem agir agora.");
        assert_eq!(*clip.calls.lock().unwrap(), 0);
    }

    // T10 (B2): tmux_send nunca executa sem grant/confirmação e não vaza texto no erro.
    #[tokio::test]
    async fn tmux_send_exige_grant_e_erro_e_fixo() {
        let tmux = FakeTmux::new(Ok("painel".into())).fail_send();
        let grant = ScreenGrant::new();
        let h = host().with_tmux(tmux.clone()).with_screen(
            Arc::new(UnavailableScreen),
            grant.clone(),
        );
        let args = json!({"target": "%1", "text": "SEGREDO_TXT"});
        let err = h
            .execute("tmux_send", &args, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(err.contains("confirmação"), "{err}");
        assert!(tmux.sent.lock().unwrap().is_empty());
        let _guard = grant.arm(GrantTarget::TmuxSend);
        let err = h
            .execute("tmux_send", &args, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(!err.contains("SEGREDO"), "{err}");
        assert_eq!(tmux.sent.lock().unwrap().len(), 1);
        // Argumento inválido não gasta o grant.
        let _guard = grant.arm(GrantTarget::TmuxSend);
        let err = h
            .execute(
                "tmux_send",
                &json!({"text": "SEGREDO\u{0}"}),
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(!err.contains("SEGREDO"), "{err}");
        assert!(grant.is_armed());
    }

    #[tokio::test]
    async fn read_screen_e_workspace_recusam_com_guarda_bloqueada() {
        let screen = Arc::new(TextScreen("texto".into()));
        let grant = ScreenGrant::new();
        let h = host()
            .with_guard(Arc::new(BlockGuard))
            .with_screen(screen, grant.clone());
        let _guard = grant.arm(ScreenTarget::Screen);
        let err = h
            .execute(
                "read_screen",
                &json!({"target": "screen"}),
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(err, "A tela está bloqueada; não vou ler nem agir agora.");
        let _guard = grant.arm(GrantTarget::Workspace(3, CaptureRoute::Ocr));
        let err = h
            .execute(
                "read_workspace",
                &json!({"workspace": 3}),
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(err, "A tela está bloqueada; não vou ler nem agir agora.");
    }

    struct FakeAct {
        calls: Mutex<Vec<String>>,
        result: Mutex<Option<Result<ActOutcome, HandsError>>>,
    }

    impl FakeAct {
        fn new(result: Result<ActOutcome, HandsError>) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                result: Mutex::new(Some(result)),
            })
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Act for FakeAct {
        async fn type_text(
            &self,
            _text: &str,
            _alias: Option<WindowAlias>,
            _token: &CancellationToken,
        ) -> Result<ActOutcome, HandsError> {
            self.calls.lock().unwrap().push("type_text".into());
            self.result
                .lock()
                .unwrap()
                .take()
                .unwrap_or(Ok(ActOutcome::Done(Verify::Confirmed)))
        }

        async fn send_shortcut(
            &self,
            _shortcut: Shortcut,
            _token: &CancellationToken,
        ) -> Result<ActOutcome, HandsError> {
            self.calls.lock().unwrap().push("send_shortcut".into());
            self.result
                .lock()
                .unwrap()
                .take()
                .unwrap_or(Ok(ActOutcome::Done(Verify::Confirmed)))
        }

        async fn click_text(
            &self,
            _text: &str,
            _token: &CancellationToken,
        ) -> Result<ActOutcome, HandsError> {
            self.calls.lock().unwrap().push("click_text".into());
            self.result
                .lock()
                .unwrap()
                .take()
                .unwrap_or(Ok(ActOutcome::Done(Verify::Confirmed)))
        }

        async fn fill_field(
            &self,
            _field: &str,
            _value: &str,
            _token: &CancellationToken,
        ) -> Result<ActOutcome, HandsError> {
            self.calls.lock().unwrap().push("fill_field".into());
            self.result
                .lock()
                .unwrap()
                .take()
                .unwrap_or(Ok(ActOutcome::Done(Verify::Confirmed)))
        }
    }

    // T10 (A7): ações do Grupo A exigem grant de uso único, validam antes e não vazam conteúdo.
    #[tokio::test]
    async fn acoes_do_grupo_a_exigem_grant_e_uso_unico() {
        let fake = FakeAct::new(Ok(ActOutcome::Done(Verify::Confirmed)));
        let grant = ScreenGrant::new();
        let h = host().with_act(fake.clone()).with_screen(
            Arc::new(UnavailableScreen),
            grant.clone(),
        );
        let token = CancellationToken::new();
        let cases = [
            ("type_text", json!({"text": "SEGREDO_XYZ"}), GrantTarget::TypeText),
            (
                "send_shortcut",
                json!({"shortcut": "save"}),
                GrantTarget::Shortcut,
            ),
            ("click_text", json!({"text": "SEGREDO_XYZ"}), GrantTarget::ClickText),
            (
                "fill_field",
                json!({"field": "Campo", "value": "SEGREDO_XYZ"}),
                GrantTarget::FillField,
            ),
        ];
        for (tool, args, target) in cases {
            let err = h.execute(tool, &args, &token).await.unwrap_err();
            assert!(err.contains("confirmação"), "{tool}: {err}");
            // Outro grant não serve e não é consumido.
            let outro = if target == GrantTarget::TypeText {
                GrantTarget::Shortcut
            } else {
                GrantTarget::TypeText
            };
            let _g = grant.arm(outro);
            assert!(h.execute(tool, &args, &token).await.is_err(), "{tool}");
            assert!(grant.is_armed(), "grant errado não consome: {tool}");
        }
        assert!(fake.calls().is_empty(), "nada executou sem confirmação");

        // Argumento inválido não gasta o grant nem chama o executor.
        for (tool, args, target) in [
            ("type_text", json!({"text": "SEGREDO\u{0}"}), GrantTarget::TypeText),
            ("send_shortcut", json!({"shortcut": "ctrl+q"}), GrantTarget::Shortcut),
            ("click_text", json!({"text": "   "}), GrantTarget::ClickText),
            (
                "fill_field",
                json!({"field": "   ", "value": "SEGREDO_XYZ"}),
                GrantTarget::FillField,
            ),
        ] {
            let _g = grant.arm(target);
            let err = h.execute(tool, &args, &token).await.unwrap_err();
            assert!(!err.contains("SEGREDO"), "{tool}: {err}");
            assert!(grant.is_armed(), "args inválidos não gastam o grant: {tool}");
        }
        assert!(fake.calls().is_empty());

        // Grant certo executa uma vez e é consumido.
        for (tool, args, target, phrase) in [
            (
                "type_text",
                json!({"text": "SEGREDO_XYZ"}),
                GrantTarget::TypeText,
                "Texto digitado; verifiquei na tela.",
            ),
            (
                "send_shortcut",
                json!({"shortcut": "redo"}),
                GrantTarget::Shortcut,
                "Atalho enviado; a tela mudou.",
            ),
            (
                "click_text",
                json!({"text": "SEGREDO_XYZ"}),
                GrantTarget::ClickText,
                "Cliquei; a tela mudou.",
            ),
            (
                "fill_field",
                json!({"field": "Campo", "value": "SEGREDO_XYZ"}),
                GrantTarget::FillField,
                "Campo preenchido; verifiquei na tela.",
            ),
        ] {
            let _g = grant.arm(target);
            let out = h.execute(tool, &args, &token).await.unwrap();
            assert_eq!(out, phrase);
            assert!(!grant.is_armed(), "uso único: {tool}");
            assert!(!out.contains("SEGREDO"), "{tool}: {out}");
        }
        assert_eq!(
            fake.calls(),
            ["type_text", "send_shortcut", "click_text", "fill_field"]
        );
    }

    // T10 (A5/A7): guarda bloqueia antes do executor; recusa e falha viram frase fixa.
    #[tokio::test]
    async fn acoes_do_grupo_a_mapeiam_recusa_erro_e_guarda_sem_vazar() {
        let token = CancellationToken::new();
        let grant = ScreenGrant::new();
        let fake = FakeAct::new(Ok(ActOutcome::Done(Verify::Confirmed)));
        let blocked = host()
            .with_guard(Arc::new(BlockGuard))
            .with_act(fake.clone())
            .with_screen(Arc::new(UnavailableScreen), grant.clone());
        let _g = grant.arm(GrantTarget::TypeText);
        let err = blocked
            .execute("type_text", &json!({"text": "SEGREDO_XYZ"}), &token)
            .await
            .unwrap_err();
        assert_eq!(err, "A tela está bloqueada; não vou ler nem agir agora.");
        assert!(fake.calls().is_empty(), "guarda bloqueia antes de executar");

        for (result, expected) in [
            (
                Ok(ActOutcome::Refused(ActRefusal::NoMatch)),
                "Não encontrei o texto indicado na janela.",
            ),
            (
                Ok(ActOutcome::Refused(ActRefusal::Sensitive)),
                "Não vou agir numa tela com senha ou pagamento.",
            ),
            (
                Err(HandsError::Failed("SEGREDO_XYZ no stderr".into())),
                "Não consegui executar a ação.",
            ),
        ] {
            let fake = FakeAct::new(result);
            let h = host().with_act(fake).with_screen(
                Arc::new(UnavailableScreen),
                grant.clone(),
            );
            let _g = grant.arm(GrantTarget::ClickText);
            let err = h
                .execute("click_text", &json!({"text": "SEGREDO_XYZ"}), &token)
                .await
                .unwrap_err();
            assert_eq!(err, expected);
            assert!(!err.contains("SEGREDO"), "{err}");
        }

        let fake = FakeAct::new(Ok(ActOutcome::Done(Verify::Unverified)));
        let h = host().with_act(fake).with_screen(
            Arc::new(UnavailableScreen),
            grant.clone(),
        );
        let _g = grant.arm(GrantTarget::FillField);
        let out = h
            .execute(
                "fill_field",
                &json!({"field": "Campo", "value": "SEGREDO_XYZ"}),
                &token,
            )
            .await
            .unwrap();
        assert_eq!(out, "Campo preenchido; não verifiquei a tela.");
    }

}
