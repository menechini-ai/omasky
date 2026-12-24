//! Leitura da tela por OCR local: `grim` captura o PNG e o `tesseract` extrai o texto.
//!
//! Tudo em memória: o stdout do `grim` é copiado ao stdin do `tesseract` dentro do processo.
//! Nenhum argumento vem de texto livre e nenhuma mensagem de erro repete stderr nem texto lido.

use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use omasky_intents::WindowAlias;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::HandsError;
use crate::guard::{ScreenGuard, SystemGuard};
use crate::hypr::{Desktop, HyprCmd, Hyprctl, WindowAddress, Workspace};
use crate::workspace::{
    MAX_CLIENTS_JSON, MAX_MONITORS_JSON, MonitorInfo, ReportKind, WinInfo, find_window_ws,
    format_geometry, parse_monitors, parse_workspace_clients, render_report, select_ocr_windows,
    visible_workspace_ids, window_workspace,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenTarget {
    Screen,
    ActiveWindow,
}

/// Quanto de um workspace se pode ler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceMode {
    /// Só a lista de janelas; nunca captura, mesmo que o workspace esteja visível.
    ListOnly,
    /// Lista e OCR, sem trocar nada; só lê o que já está visível.
    Passive,
    /// Vai até o workspace, lê e restaura o workspace e o foco originais.
    Reveal,
}

/// Como ler o conteúdo do workspace: OCR local ou imagens para um modelo com visão.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureRoute {
    Ocr,
    Image,
}

/// Tipo de imagem que a captura produz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageMime {
    Jpeg,
}

impl ImageMime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
        }
    }
}

/// Imagem capturada, em memória. `Debug` nunca mostra os bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct ScreenImage {
    pub mime: ImageMime,
    pub data: Vec<u8>,
}

impl fmt::Debug for ScreenImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ScreenImage({}, {} bytes)",
            self.mime.as_str(),
            self.data.len()
        )
    }
}

/// Relatório em texto simples, já limitado, e as imagens quando a rota é `Image`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkspaceRead {
    pub text: String,
    pub images: Vec<ScreenImage>,
}

/// Contagens de um workspace, sem título e sem captura.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceProbe {
    pub windows: usize,
    /// Janelas que o OCR passivo leria agora.
    pub readable: usize,
    pub visible: bool,
}

/// Onde está a janela de um alias.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowProbe {
    /// Em workspace visível: dá para ler agora.
    Visible,
    /// Só em outro workspace (1 a 10), fora de qualquer monitor.
    OtherWorkspace(u8),
    NotFound,
}

#[async_trait]
pub trait Screen: Send + Sync {
    /// Texto da tela (ou da janela ativa), já limpo e limitado.
    async fn read(
        &self,
        target: ScreenTarget,
        token: &CancellationToken,
    ) -> Result<String, HandsError>;

    /// Relatório das janelas do workspace `ws` (1 a 10).
    async fn read_workspace(
        &self,
        _ws: u8,
        _mode: WorkspaceMode,
        _route: CaptureRoute,
        _token: &CancellationToken,
    ) -> Result<WorkspaceRead, HandsError> {
        Err(HandsError::Unavailable(
            "leitura de workspace desligada".into(),
        ))
    }

    /// Conta janelas e visibilidade do workspace `ws`, sem título nem captura.
    async fn probe_workspace(
        &self,
        _ws: u8,
        _token: &CancellationToken,
    ) -> Result<WorkspaceProbe, HandsError> {
        Err(HandsError::Unavailable(
            "leitura de workspace desligada".into(),
        ))
    }

    /// Onde está a janela do alias, sem título nem captura.
    async fn locate_window(
        &self,
        _alias: WindowAlias,
        _token: &CancellationToken,
    ) -> Result<WindowProbe, HandsError> {
        Err(HandsError::Unavailable(
            "leitura de janela desligada".into(),
        ))
    }

    /// Lê por OCR só a janela visível do alias; `NotFound` se não há. Nunca troca de workspace.
    async fn read_window(
        &self,
        _alias: WindowAlias,
        _token: &CancellationToken,
    ) -> Result<String, HandsError> {
        Err(HandsError::Unavailable(
            "leitura de janela desligada".into(),
        ))
    }
}

pub struct ScreenReader {
    pub grim: PathBuf,
    pub tesseract: PathBuf,
    pub hyprctl: PathBuf,
    /// Tempo total da leitura (geometria, captura e OCR).
    pub timeout: Duration,
    /// Teto do PNG em bytes; acima disso a leitura é abortada.
    pub max_png: u64,
    /// Teto do texto devolvido, em caracteres.
    pub max_chars: usize,
    /// Espera depois que o workspace aparece, para a animação de troca terminar.
    pub settle: Duration,
    /// Quanto esperar o workspace ficar visível depois de ir até ele.
    pub reveal_wait: Duration,
    /// Teto da restauração do workspace e do foco originais.
    pub restore_budget: Duration,
    /// Inclui o título das janelas na listagem (padrão: só a classe e o estado).
    pub window_titles: bool,
    /// Um `reveal` (leitura e restauração) por vez.
    pub busy: Arc<AtomicBool>,
    /// Guarda de tela bloqueada/DPMS; bloqueia antes de qualquer captura ou comando.
    pub guard: Arc<dyn ScreenGuard>,
}

/// Teto do stdout do tesseract (o excedente é descartado).
const MAX_OCR_STDOUT: u64 = 256 * 1024;
/// Teto do JSON de `hyprctl -j activewindow` e `activeworkspace`.
const MAX_ACTIVE_JSON: usize = 64 * 1024;
/// Teto do texto de cada janela no relatório do workspace, em caracteres.
const WINDOW_CHARS: usize = 1500;
/// Intervalo entre consultas de visibilidade e entre tentativas de restauração.
const POLL: Duration = Duration::from_millis(100);
/// Teto da execução de uma ferramenta no host (`registry`); o `reveal` tem de caber nele.
const HOST_CEILING: Duration = Duration::from_secs(40);
const UNSAFE_ORIGIN: &str = "não consigo voltar ao estado atual com segurança";

/// Imagens por leitura: uma por janela visível, até este teto.
pub const MAX_IMAGES: usize = 4;
/// Teto de cada imagem JPEG (1,5 MiB).
pub const MAX_IMAGE_BYTES: usize = 1_572_864;
/// Teto somado de todas as imagens da leitura (4 MiB).
pub const MAX_IMAGE_TOTAL_BYTES: usize = 4 * 1024 * 1024;
/// Lado maior (em pixels) de cada imagem capturada.
pub const MAX_IMAGE_SIDE: i64 = 1600;
const IMAGE_TOO_BIG: &str = "a captura excede o limite de tamanho";

fn resolve_in_path(name: &str) -> PathBuf {
    std::env::var_os("PATH")
        .and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|d| d.join(name))
                .find(|p| p.is_absolute() && p.is_file())
        })
        .unwrap_or_else(|| PathBuf::from(name))
}

impl Default for ScreenReader {
    fn default() -> Self {
        Self {
            grim: resolve_in_path("grim"),
            tesseract: resolve_in_path("tesseract"),
            hyprctl: Hyprctl::default().bin,
            timeout: Duration::from_secs(20),
            max_png: 32 * 1024 * 1024,
            max_chars: 4000,
            settle: Duration::from_millis(500),
            reveal_wait: Duration::from_millis(1500),
            restore_budget: Duration::from_secs(5),
            window_titles: false,
            busy: Arc::default(),
            guard: Arc::new(SystemGuard::default()),
        }
    }
}

/// Leitor desligado: toda leitura falha.
pub struct UnavailableScreen;

#[async_trait]
impl Screen for UnavailableScreen {
    async fn read(
        &self,
        _target: ScreenTarget,
        _token: &CancellationToken,
    ) -> Result<String, HandsError> {
        Err(HandsError::Unavailable("leitura de tela desligada".into()))
    }
}

fn pair(v: &serde_json::Value, key: &str) -> Option<(i64, i64)> {
    match v.get(key)?.as_array()?.as_slice() {
        [a, b] => Some((a.as_i64()?, b.as_i64()?)),
        _ => None,
    }
}

/// Geometria `"x,y wxh"` a partir do JSON de `hyprctl -j activewindow`.
pub fn geometry_from_active(json: &str) -> Result<String, HandsError> {
    let invalid = || HandsError::Failed("geometria da janela ativa inválida".into());
    let v: serde_json::Value = serde_json::from_str(json).map_err(|_| invalid())?;
    if v.as_object().is_some_and(|o| o.is_empty()) {
        return Err(HandsError::Failed("nenhuma janela ativa".into()));
    }
    let (x, y) = pair(&v, "at").ok_or_else(invalid)?;
    let (w, h) = pair(&v, "size").ok_or_else(invalid)?;
    format_geometry(x, y, w, h).ok_or_else(invalid)
}

/// Sem caracteres de controle (exceto `\n`), linhas vazias colapsadas, cortado em `max` caracteres.
const NO_MATCH: &str = "nenhuma linha corresponde à busca";
const FILTER_MAX_CHARS: usize = 4000;

fn fold(text: &str) -> String {
    use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
    let plain: String = text
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Filtro puro do `read_screen`: mantém as linhas que contêm algum termo de 3+ caracteres
/// da busca (sem caixa/acento); sem correspondência devolve frase fixa.
pub fn filter_lines(text: &str, query: &str) -> String {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(fold)
        .filter(|t| t.chars().count() >= 3)
        .collect();
    if terms.is_empty() {
        return NO_MATCH.to_string();
    }
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| {
            let line = fold(line);
            terms.iter().any(|t| line.contains(t.as_str()))
        })
        .collect();
    if kept.is_empty() {
        return NO_MATCH.to_string();
    }
    clean(&kept.join("\n"), FILTER_MAX_CHARS)
}

fn clean(raw: &str, max: usize) -> String {
    let text: String = raw
        .chars()
        .filter_map(|c| match c {
            '\n' => Some(c),
            '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    let mut out = String::new();
    for line in text.lines().map(str::trim_end) {
        if line.is_empty() && (out.is_empty() || out.ends_with("\n\n")) {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    let out = out.trim_end();
    if out.is_empty() {
        return "(sem texto)".into();
    }
    match out.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…(truncado)", &out[..cut]),
        None => out.to_string(),
    }
}

fn spawn(cmd: &mut Command, name: &str) -> Result<Child, HandsError> {
    cmd.stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => HandsError::Unavailable(name.into()),
            _ => HandsError::Failed(format!("não foi possível iniciar o {name}")),
        })
}

/// Lê até `cap` bytes e descarta o excedente, para o processo não travar na escrita.
async fn read_capped(mut out: ChildStdout, cap: u64) -> Result<Vec<u8>, HandsError> {
    let fail = |_| HandsError::Failed("falha ao ler a saída do comando".into());
    let mut buf = Vec::new();
    (&mut out)
        .take(cap)
        .read_to_end(&mut buf)
        .await
        .map_err(fail)?;
    tokio::io::copy(&mut out, &mut tokio::io::sink())
        .await
        .map_err(fail)?;
    Ok(buf)
}

/// Copia o PNG do grim ao tesseract, contando os bytes. Fechar o stdin do tesseract (ao
/// retornar) sinaliza o fim da imagem.
async fn pump(mut png: ChildStdout, mut ocr: ChildStdin, max: u64) -> Result<(), HandsError> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    let mut ocr_open = true;
    loop {
        let n = png
            .read(&mut buf)
            .await
            .map_err(|_| HandsError::Failed("falha ao ler a captura".into()))?;
        if n == 0 {
            return Ok(());
        }
        total += n as u64;
        if total > max {
            return Err(HandsError::Failed(
                "a captura excede o limite de tamanho".into(),
            ));
        }
        // Se o tesseract parou de ler, segue drenando o grim; o status dele explica a falha.
        if ocr_open && ocr.write_all(&buf[..n]).await.is_err() {
            ocr_open = false;
        }
    }
}

/// `hyprctl -j <what>`; lê até `max` bytes (acima disso o JSON fica truncado e o parser recusa).
async fn hypr_json(bin: &Path, what: &str, max: usize) -> Result<String, HandsError> {
    let mut child = spawn(
        Command::new(bin)
            .args(["-j", what])
            .stdin(Stdio::null())
            .stdout(Stdio::piped()),
        "hyprctl",
    )?;
    let out = child
        .stdout
        .take()
        .ok_or_else(|| HandsError::Failed("falha ao ler a saída do hyprctl".into()))?;
    let buf = read_capped(out, max as u64 + 1).await?;
    if !child.wait().await.is_ok_and(|s| s.success()) {
        return Err(HandsError::Failed(
            "não foi possível consultar o hyprctl".into(),
        ));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Cancelar ou estourar o prazo descarta o future e, com ele, os processos.
async fn bounded<T>(
    token: &CancellationToken,
    limit: Duration,
    run: impl Future<Output = Result<T, HandsError>>,
) -> Result<T, HandsError> {
    tokio::select! {
        _ = token.cancelled() => Err(HandsError::Cancelled),
        r = tokio::time::timeout(limit, run) => r.unwrap_or(Err(HandsError::Timeout)),
    }
}

/// Como `bounded`, com o prazo dado por um instante fixo (vale para várias fases seguidas).
async fn bounded_until<T>(
    token: &CancellationToken,
    deadline: Instant,
    run: impl Future<Output = Result<T, HandsError>>,
) -> Result<T, HandsError> {
    bounded(
        token,
        deadline.saturating_duration_since(Instant::now()),
        run,
    )
    .await
}

fn state_error() -> HandsError {
    HandsError::Failed("estado do Hyprland inválido".into())
}

/// Endereço da janela ativa; `{}` (nenhuma janela) vira `None`.
fn active_address(json: &str) -> Result<Option<WindowAddress>, HandsError> {
    let v: Value = serde_json::from_str(json).map_err(|_| state_error())?;
    match v.get("address").and_then(Value::as_str) {
        Some(address) => WindowAddress::new(address).map(Some),
        None if v.as_object().is_some_and(|o| o.is_empty()) => Ok(None),
        None => Err(state_error()),
    }
}

/// Onde o usuário está: o que a restauração precisa devolver.
#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    focused_monitor: i64,
    focused_ws: i64,
    /// `(id do monitor, workspace ativo)` dos monitores ligados.
    monitors: Vec<(i64, i64)>,
    special_open: bool,
    window: Option<WindowAddress>,
}

impl Snapshot {
    async fn read(bin: &Path) -> Result<Self, HandsError> {
        let active: Value =
            serde_json::from_str(&hypr_json(bin, "activeworkspace", MAX_ACTIVE_JSON).await?)
                .map_err(|_| state_error())?;
        let field = |key: &str| {
            active
                .get(key)
                .and_then(Value::as_i64)
                .ok_or_else(state_error)
        };
        let (focused_ws, focused_monitor) = (field("id")?, field("monitorID")?);
        let all = parse_monitors(&hypr_json(bin, "monitors", MAX_MONITORS_JSON).await?)?;
        let on: Vec<&MonitorInfo> = all.iter().filter(|m| !m.disabled).collect();
        Ok(Self {
            focused_monitor,
            focused_ws,
            monitors: on.iter().map(|m| (m.id, m.active_ws)).collect(),
            special_open: on.iter().any(|m| m.special_active),
            window: active_address(&hypr_json(bin, "activewindow", MAX_ACTIVE_JSON).await?)?,
        })
    }

    fn shows(&self, ws: i64) -> bool {
        self.monitors.iter().any(|&(_, active)| active == ws)
    }

    /// Só se restaura a partir de workspaces de 1 a 10 e sem workspace especial aberto.
    fn restorable(&self) -> bool {
        let numbered = |ws: i64| (1..=10).contains(&ws);
        !self.special_open
            && numbered(self.focused_ws)
            && self
                .monitors
                .iter()
                .any(|&(id, _)| id == self.focused_monitor)
            && self.monitors.iter().all(|&(_, ws)| numbered(ws))
    }
}

enum Step {
    Done,
    Do(HyprCmd),
    /// Falta algo a devolver, mas não há comando seguro para isso.
    Stuck,
}

fn focus_workspace(id: i64) -> Step {
    u8::try_from(id)
        .ok()
        .and_then(|n| Workspace::new(n).ok())
        .map_or(Step::Stuck, |w| Step::Do(HyprCmd::FocusWorkspace(w)))
}

/// Próximo comando para voltar de `now` a `origin`: os outros monitores primeiro, depois o
/// monitor de origem, o foco e a janela. Um monitor fora do foco é focado pelo workspace que
/// mostra agora; `FocusWorkspace` nunca é pedido para o workspace em que já se está.
fn next_step(origin: &Snapshot, now: &Snapshot) -> Step {
    let others = origin
        .monitors
        .iter()
        .filter(|&&(id, _)| id != origin.focused_monitor);
    let home = origin
        .monitors
        .iter()
        .filter(|&&(id, _)| id == origin.focused_monitor);
    for &(id, want) in others.chain(home) {
        let Some(&(_, have)) = now.monitors.iter().find(|&&(m, _)| m == id) else {
            continue;
        };
        if have != want {
            return focus_workspace(if now.focused_monitor == id {
                want
            } else {
                have
            });
        }
    }
    if now.focused_monitor != origin.focused_monitor {
        return focus_workspace(origin.focused_ws);
    }
    match origin.window {
        Some(address) if now.window != Some(address) => Step::Do(HyprCmd::FocusWindow(address)),
        _ => Step::Done,
    }
}

/// Marca o leitor como ocupado enquanto viver (leitura e restauração de um `reveal`).
struct BusyGuard(Arc<AtomicBool>);

impl BusyGuard {
    fn acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Self(flag.clone()))
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Devolve o workspace e o foco originais. Não depende do token do pedido.
struct Restorer {
    bin: PathBuf,
    budget: Duration,
    ws: i64,
    origin: Snapshot,
    /// Só solta o leitor quando a restauração termina (ou é descartada).
    _busy: BusyGuard,
}

impl Restorer {
    /// Com prazo próprio: nenhuma consulta pendurada deixa a restauração presa.
    async fn run(self) -> Result<(), HandsError> {
        let limit = 2 * self.budget;
        tokio::time::timeout(limit, self.restore())
            .await
            .unwrap_or(Err(HandsError::RestoreFailed))
    }

    async fn restore(&self) -> Result<(), HandsError> {
        let desktop = Hyprctl {
            bin: self.bin.clone(),
            timeout: self.budget,
        };
        let mut checked = false;
        for attempt in 0..2 {
            if attempt > 0 {
                tokio::time::sleep(POLL).await;
            }
            if self.attempt(&desktop, &mut checked).await.is_ok() {
                return Ok(());
            }
        }
        Err(HandsError::RestoreFailed)
    }

    async fn attempt(&self, desktop: &Hyprctl, checked: &mut bool) -> Result<(), HandsError> {
        let never = CancellationToken::new();
        let mut last = None;
        for _ in 0..2 * self.origin.monitors.len() + 4 {
            let now = self.within(Snapshot::read(&self.bin)).await?;
            if !std::mem::replace(checked, true) && !self.is_ours(now.focused_ws) {
                // O usuário já foi para outro workspace: não se briga com ele.
                return Ok(());
            }
            match next_step(&self.origin, &now) {
                Step::Done => return Ok(()),
                Step::Do(cmd) if last != Some(cmd) => {
                    if let Err(e) = desktop.dispatch(&cmd, &never).await {
                        return if self.origin_window_gone(&cmd).await {
                            Ok(())
                        } else {
                            Err(e)
                        };
                    }
                    last = Some(cmd);
                }
                Step::Do(cmd) if self.origin_window_gone(&cmd).await => return Ok(()),
                _ => break,
            }
        }
        Err(HandsError::RestoreFailed)
    }

    async fn within<T>(
        &self,
        run: impl Future<Output = Result<T, HandsError>>,
    ) -> Result<T, HandsError> {
        tokio::time::timeout(self.budget, run)
            .await
            .unwrap_or(Err(HandsError::RestoreFailed))
    }

    /// `cmd` pede o foco numa janela que não existe mais: não há o que devolver.
    async fn origin_window_gone(&self, cmd: &HyprCmd) -> bool {
        let HyprCmd::FocusWindow(address) = cmd else {
            return false;
        };
        let Ok(json) = self
            .within(hypr_json(&self.bin, "clients", MAX_CLIENTS_JSON))
            .await
        else {
            return false;
        };
        let Ok(Value::Array(clients)) = serde_json::from_str::<Value>(&json) else {
            return false;
        };
        !clients.iter().any(|c| {
            c.get("address")
                .and_then(Value::as_str)
                .and_then(|a| WindowAddress::new(a).ok())
                == Some(*address)
        })
    }

    fn is_ours(&self, focused_ws: i64) -> bool {
        focused_ws == self.ws || focused_ws == self.origin.focused_ws
    }
}

/// Garante a restauração mesmo se o pedido for abandonado: ao ser largado ainda armado,
/// dispara a restauração em segundo plano.
struct PendingRestore(Option<Restorer>);

impl PendingRestore {
    /// Restaura em tarefa própria (que o cancelamento do pedido não interrompe) e espera
    /// até `budget`. `false` se não deu certo ou não deu tempo.
    async fn finish(&mut self, budget: Duration) -> bool {
        let Some(restorer) = self.0.take() else {
            return true;
        };
        tokio::time::timeout(budget, tokio::spawn(restorer.run()))
            .await
            .ok()
            .and_then(Result::ok)
            .is_some_and(|restored| restored.is_ok())
    }
}

impl Drop for PendingRestore {
    fn drop(&mut self) {
        if let (Some(restorer), Ok(runtime)) =
            (self.0.take(), tokio::runtime::Handle::try_current())
        {
            runtime.spawn(async move {
                let _ = restorer.run().await;
            });
        }
    }
}

impl ScreenReader {
    /// As fases do `reveal` mais a restauração têm de caber no teto do host.
    pub fn validate(&self) -> Result<(), HandsError> {
        if self.timeout + self.restore_budget < HOST_CEILING {
            Ok(())
        } else {
            Err(HandsError::Failed("prazos de leitura acima do teto".into()))
        }
    }

    async fn active_geometry(&self) -> Result<String, HandsError> {
        geometry_from_active(&hypr_json(&self.hyprctl, "activewindow", MAX_ACTIVE_JSON).await?)
    }

    async fn clients(&self, ws: u8, titles: bool) -> Result<Vec<WinInfo>, HandsError> {
        parse_workspace_clients(
            &hypr_json(&self.hyprctl, "clients", MAX_CLIENTS_JSON).await?,
            ws,
            titles,
        )
    }

    async fn monitors(&self) -> Result<Vec<MonitorInfo>, HandsError> {
        parse_monitors(&hypr_json(&self.hyprctl, "monitors", MAX_MONITORS_JSON).await?)
    }

    async fn capture_ocr(
        &self,
        geometry: Option<&str>,
        max_chars: usize,
    ) -> Result<String, HandsError> {
        let mut grim_cmd = Command::new(&self.grim);
        if let Some(g) = geometry {
            grim_cmd.args(["-g", g]);
        }
        grim_cmd
            .arg("-")
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let mut grim = spawn(&mut grim_cmd, "grim")?;
        let mut tess = spawn(
            Command::new(&self.tesseract)
                .args(["stdin", "stdout", "-l", "eng"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
            "tesseract",
        )?;
        let (Some(png), Some(ocr_in), Some(ocr_out)) =
            (grim.stdout.take(), tess.stdin.take(), tess.stdout.take())
        else {
            return Err(HandsError::Failed("falha ao ligar a captura ao OCR".into()));
        };
        // Erro em qualquer lado devolve já; os processos morrem junto (kill_on_drop).
        let ((), raw) = tokio::try_join!(
            pump(png, ocr_in, self.max_png),
            read_capped(ocr_out, MAX_OCR_STDOUT)
        )?;
        let (grim_status, tess_status) = tokio::join!(grim.wait(), tess.wait());
        if !grim_status.is_ok_and(|s| s.success()) {
            return Err(HandsError::Failed("a captura da tela falhou".into()));
        }
        if !tess_status.is_ok_and(|s| s.success()) {
            return Err(HandsError::Failed("o OCR da tela falhou".into()));
        }
        Ok(clean(&String::from_utf8_lossy(&raw), max_chars))
    }

    /// Escala para o lado maior caber em `MAX_IMAGE_SIDE` (nunca amplia).
    fn image_scale(w: i64, h: i64) -> String {
        let longest = w.max(h).max(1);
        let scale = (MAX_IMAGE_SIDE as f64 / longest as f64).min(1.0);
        format!("{scale:.3}")
    }

    /// Nome de monitor aceito em `grim -o`: sem espaço, barra ou controle.
    fn valid_output_name(name: &str) -> bool {
        (1..=64).contains(&name.len())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    }

    fn geometry_sides(geometry: &str) -> Option<(i64, i64)> {
        let (_, size) = geometry.split_once(' ')?;
        let (w, h) = size.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    }

    /// Uma captura JPEG em memória: por geometria de janela ou por nome de monitor.
    async fn capture_image(
        &self,
        geometry: Option<&str>,
        output: Option<&str>,
        scale: &str,
    ) -> Result<ScreenImage, HandsError> {
        let mut cmd = Command::new(&self.grim);
        cmd.args(["-t", "jpeg", "-q", "80", "-s", scale]);
        match (geometry, output) {
            (Some(g), None) => {
                cmd.args(["-g", g]);
            }
            (None, Some(name)) => {
                cmd.args(["-o", name]);
            }
            _ => return Err(HandsError::Failed("alvo de captura inválido".into())),
        }
        cmd.arg("-").stdin(Stdio::null()).stdout(Stdio::piped());
        let mut child = spawn(&mut cmd, "grim")?;
        let out = child
            .stdout
            .take()
            .ok_or_else(|| HandsError::Failed("falha ao ler a captura".into()))?;
        let data = read_capped(out, MAX_IMAGE_BYTES as u64 + 1).await?;
        if !child.wait().await.is_ok_and(|s| s.success()) {
            return Err(HandsError::Failed("a captura da tela falhou".into()));
        }
        if data.is_empty() {
            return Err(HandsError::Failed("a captura da tela veio vazia".into()));
        }
        if data.len() > MAX_IMAGE_BYTES {
            return Err(HandsError::Failed(IMAGE_TOO_BIG.into()));
        }
        Ok(ScreenImage {
            mime: ImageMime::Jpeg,
            data,
        })
    }

    /// Imagens do workspace visível: até 4 janelas; acima disso (ou sem janela legível), o
    /// monitor inteiro. Nunca grava nada e nunca repete uma captura.
    async fn capture_images(
        &self,
        ws: u8,
        clients: &[WinInfo],
        monitors: &[MonitorInfo],
    ) -> Result<Vec<ScreenImage>, HandsError> {
        let plan = select_ocr_windows(clients, monitors);
        let monitor = monitors
            .iter()
            .find(|m| !m.disabled && m.active_ws == i64::from(ws));
        let use_monitor = plan.targets.len() > MAX_IMAGES || plan.targets.is_empty();
        if use_monitor {
            let m = monitor
                .ok_or_else(|| HandsError::Failed("monitor do workspace não encontrado".into()))?;
            if !Self::valid_output_name(&m.name) {
                return Err(HandsError::Failed("nome de monitor inválido".into()));
            }
            let (w, h) = if m.transform % 2 != 0 {
                (m.height, m.width)
            } else {
                (m.width, m.height)
            };
            let image = self
                .capture_image(None, Some(&m.name), &Self::image_scale(w, h))
                .await?;
            return Ok(vec![image]);
        }
        let mut images = Vec::new();
        let mut total = 0usize;
        for target in plan.targets.iter().take(MAX_IMAGES) {
            let Some((w, h)) = Self::geometry_sides(&target.geometry) else {
                return Err(HandsError::Failed("geometria da janela inválida".into()));
            };
            let image = self
                .capture_image(Some(&target.geometry), None, &Self::image_scale(w, h))
                .await?;
            total = total.saturating_add(image.data.len());
            if total > MAX_IMAGE_TOTAL_BYTES {
                return Err(HandsError::Failed(IMAGE_TOO_BIG.into()));
            }
            images.push(image);
        }
        Ok(images)
    }

    /// Relatório com imagens (sem OCR). Fora de um workspace visível, só a lista.
    async fn image_report(&self, ws: u8) -> Result<WorkspaceRead, HandsError> {
        let clients = self.clients(ws, self.window_titles).await?;
        let monitors = self.monitors().await?;
        let visible = visible_workspace_ids(&monitors).contains(&i64::from(ws));
        if !visible {
            return Ok(WorkspaceRead {
                text: render_report(ws, ReportKind::NotVisible, &clients, &[], 0),
                images: vec![],
            });
        }
        let images = self.capture_images(ws, &clients, &monitors).await?;
        Ok(WorkspaceRead {
            text: render_report(ws, ReportKind::Images, &clients, &[], 0),
            images,
        })
    }

    /// Relatório do workspace na rota pedida.
    async fn report(&self, ws: u8, route: CaptureRoute) -> Result<WorkspaceRead, HandsError> {
        match route {
            CaptureRoute::Ocr => Ok(WorkspaceRead {
                text: self.list_report(ws, false).await?,
                images: vec![],
            }),
            CaptureRoute::Image => self.image_report(ws).await,
        }
    }

    /// Lista as janelas do workspace e, se ele está visível e `list_only` é falso, lê cada uma.
    async fn list_report(&self, ws: u8, list_only: bool) -> Result<String, HandsError> {
        let clients = self.clients(ws, self.window_titles).await?;
        let monitors = self.monitors().await?;
        let visible = visible_workspace_ids(&monitors).contains(&i64::from(ws));
        let kind = match (list_only, visible) {
            (true, _) => ReportKind::ListOnly,
            (false, true) => ReportKind::Visible,
            (false, false) => ReportKind::NotVisible,
        };
        if kind != ReportKind::Visible {
            return Ok(render_report(ws, kind, &clients, &[], 0));
        }
        let plan = select_ocr_windows(&clients, &monitors);
        let mut reads = Vec::with_capacity(plan.targets.len());
        for target in &plan.targets {
            let text = self
                .capture_ocr(Some(&target.geometry), WINDOW_CHARS)
                .await?;
            reads.push((target.index, text));
        }
        Ok(render_report(ws, kind, &clients, &reads, plan.excess))
    }

    async fn clients_json(&self) -> Result<String, HandsError> {
        hypr_json(&self.hyprctl, "clients", MAX_CLIENTS_JSON).await
    }

    async fn locate(&self, alias: WindowAlias) -> Result<WindowProbe, HandsError> {
        let json = self.clients_json().await?;
        let monitors = self.monitors().await?;
        if find_window_ws(&json, &monitors, alias)?.is_some() {
            return Ok(WindowProbe::Visible);
        }
        Ok(window_workspace(&json, alias)?
            .map_or(WindowProbe::NotFound, WindowProbe::OtherWorkspace))
    }

    /// Uma captura OCR da geometria da janela visível do alias.
    async fn window_report(&self, alias: WindowAlias) -> Result<String, HandsError> {
        let json = self.clients_json().await?;
        let monitors = self.monitors().await?;
        let (ws, window) = find_window_ws(&json, &monitors, alias)?.ok_or(HandsError::NotFound)?;
        let windows = [window];
        let plan = select_ocr_windows(&windows, &monitors);
        let mut reads = Vec::with_capacity(plan.targets.len());
        for target in &plan.targets {
            let text = self
                .capture_ocr(Some(&target.geometry), WINDOW_CHARS)
                .await?;
            reads.push((target.index, text));
        }
        let ws = u8::try_from(ws).unwrap_or(0);
        Ok(render_report(
            ws,
            ReportKind::Visible,
            &windows,
            &reads,
            plan.excess,
        ))
    }

    async fn probe(&self, ws: u8) -> Result<WorkspaceProbe, HandsError> {
        let clients = self.clients(ws, false).await?;
        let monitors = self.monitors().await?;
        let visible = visible_workspace_ids(&monitors).contains(&i64::from(ws));
        let plan = select_ocr_windows(&clients, &monitors);
        Ok(WorkspaceProbe {
            windows: clients.len(),
            // Só se lê o que está visível.
            readable: if visible {
                plan.targets.len() + plan.excess
            } else {
                0
            },
            visible,
        })
    }

    async fn wait_visible(&self, ws: u8) -> Result<(), HandsError> {
        let deadline = Instant::now() + self.reveal_wait;
        loop {
            if visible_workspace_ids(&self.monitors().await?).contains(&i64::from(ws)) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(HandsError::Failed(
                    "o workspace não ficou visível a tempo".into(),
                ));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Vai até o workspace, lê e devolve o workspace e o foco originais, sempre.
    /// Um único prazo (`timeout`) vale para as fases antes da restauração, que tem o seu.
    async fn reveal(
        &self,
        ws: u8,
        route: CaptureRoute,
        token: &CancellationToken,
    ) -> Result<WorkspaceRead, HandsError> {
        let target = Workspace::new(ws)?;
        self.validate()?;
        let busy = BusyGuard::acquire(&self.busy)
            .ok_or_else(|| HandsError::Failed("leitura de workspace em andamento".into()))?;
        let deadline = Instant::now() + self.timeout;
        let origin = bounded_until(token, deadline, Snapshot::read(&self.hyprctl)).await?;
        if !origin.restorable() {
            return Err(HandsError::Failed(UNSAFE_ORIGIN.into()));
        }
        let listed = bounded_until(token, deadline, async {
            Ok(self.clients(ws, false).await?.len())
        })
        .await?;
        if origin.shows(i64::from(ws)) || listed == 0 {
            return bounded_until(token, deadline, self.report(ws, route)).await;
        }
        let desktop = Hyprctl {
            bin: self.hyprctl.clone(),
            timeout: self.restore_budget,
        };
        let mut pending = PendingRestore(Some(Restorer {
            bin: self.hyprctl.clone(),
            budget: self.restore_budget,
            ws: i64::from(ws),
            origin,
            _busy: busy,
        }));
        let read = bounded_until(token, deadline, async {
            desktop
                .dispatch(&HyprCmd::FocusWorkspace(target), token)
                .await?;
            self.wait_visible(ws).await?;
            tokio::time::sleep(self.settle).await;
            self.report(ws, route).await
        })
        .await;
        if pending.finish(self.restore_budget).await {
            read
        } else {
            Err(HandsError::RestoreFailed)
        }
    }
}

#[async_trait]
impl Screen for ScreenReader {
    async fn read(
        &self,
        target: ScreenTarget,
        token: &CancellationToken,
    ) -> Result<String, HandsError> {
        let run = async {
            self.guard
                .check(token)
                .await
                .map_err(HandsError::Blocked)?;
            match target {
                ScreenTarget::Screen => self.capture_ocr(None, self.max_chars).await,
                ScreenTarget::ActiveWindow => {
                    let geometry = self.active_geometry().await?;
                    self.capture_ocr(Some(&geometry), self.max_chars).await
                }
            }
        };
        bounded(token, self.timeout, run).await
    }

    async fn read_workspace(
        &self,
        ws: u8,
        mode: WorkspaceMode,
        route: CaptureRoute,
        token: &CancellationToken,
    ) -> Result<WorkspaceRead, HandsError> {
        Workspace::new(ws)?;
        self.guard
            .check(token)
            .await
            .map_err(HandsError::Blocked)?;
        match mode {
            WorkspaceMode::ListOnly => {
                let text = bounded(token, self.timeout, self.list_report(ws, true)).await?;
                Ok(WorkspaceRead {
                    text,
                    images: vec![],
                })
            }
            WorkspaceMode::Passive => bounded(token, self.timeout, self.report(ws, route)).await,
            WorkspaceMode::Reveal => self.reveal(ws, route, token).await,
        }
    }

    async fn probe_workspace(
        &self,
        ws: u8,
        token: &CancellationToken,
    ) -> Result<WorkspaceProbe, HandsError> {
        Workspace::new(ws)?;
        bounded(token, self.timeout, self.probe(ws)).await
    }

    async fn locate_window(
        &self,
        alias: WindowAlias,
        token: &CancellationToken,
    ) -> Result<WindowProbe, HandsError> {
        bounded(token, self.timeout, self.locate(alias)).await
    }

    async fn read_window(
        &self,
        alias: WindowAlias,
        token: &CancellationToken,
    ) -> Result<String, HandsError> {
        self.guard
            .check(token)
            .await
            .map_err(HandsError::Blocked)?;
        bounded(token, self.timeout, self.window_report(alias)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omasky_intents::WindowAlias;
    use omasky_testutil::fake_bin;
    use std::path::Path;

    // T1
    #[test]
    fn geometria_valida() {
        let g = geometry_from_active(r#"{"at":[10,20],"size":[800,600]}"#).unwrap();
        assert_eq!(g, "10,20 800x600");
        let g =
            geometry_from_active(r#"{"address":"0x1","at":[-1920,0],"size":[16384,1]}"#).unwrap();
        assert_eq!(g, "-1920,0 16384x1");
    }

    #[test]
    fn geometria_invalida() {
        let casos = [
            "",
            "{}",
            "[]",
            r#"{"at":["a","b"],"size":[800,600]}"#,
            r#"{"at":[10.5,20],"size":[800,600]}"#,
            r#"{"at":[10,20],"size":[800.0,600]}"#,
            r#"{"at":[10,20],"size":[0,600]}"#,
            r#"{"at":[10,20],"size":[800,-1]}"#,
            r#"{"at":[10,20],"size":[16385,600]}"#,
            r#"{"at":[32769,20],"size":[800,600]}"#,
            r#"{"at":[10,-32769],"size":[800,600]}"#,
            r#"{"at":[10,20,30],"size":[800,600]}"#,
            r#"{"at":[10],"size":[800,600]}"#,
            r#"{"at":[10,20],"size":[800,600,1]}"#,
            r#"{"at":[10,20]}"#,
            r#"{"size":[800,600]}"#,
            r#"{"at":"10,20","size":"800x600"}"#,
        ];
        for caso in casos {
            let e = geometry_from_active(caso).unwrap_err();
            assert!(matches!(e, HandsError::Failed(_)), "{caso}: {e:?}");
        }
    }

    #[test]
    fn sem_janela_ativa_tem_frase_fixa() {
        let e = geometry_from_active("{}").unwrap_err();
        assert!(e.to_string().contains("nenhuma janela ativa"), "{e}");
    }

    const ATIVA: &str = r#"{"at":[10,20],"size":[800,600],"title":"SEGREDO-TITULO"}"#;

    struct Allow;
    #[async_trait]
    impl ScreenGuard for Allow {
        async fn check(&self, _token: &CancellationToken) -> Result<(), crate::guard::ScreenBlocked> {
            Ok(())
        }
    }

    fn reader(dir: &Path, grim: &str, tesseract: &str, ms: u64) -> ScreenReader {
        ScreenReader {
            grim: fake_bin(dir, "grim", grim),
            tesseract: fake_bin(dir, "tesseract", tesseract),
            hyprctl: fake_bin(dir, "hyprctl", &format!("echo '{ATIVA}'")),
            timeout: Duration::from_millis(ms),
            max_png: 32 * 1024 * 1024,
            max_chars: 4000,
            guard: Arc::new(Allow),
            ..ScreenReader::default()
        }
    }

    async fn ler(r: &ScreenReader, t: ScreenTarget) -> Result<String, HandsError> {
        r.read(t, &CancellationToken::new()).await
    }

    async fn assert_morto(pidfile: &Path) {
        let pid = std::fs::read_to_string(pidfile)
            .expect("script não gravou o pid")
            .trim()
            .to_string();
        let proc = PathBuf::from(format!("/proc/{pid}"));
        for _ in 0..50 {
            if !proc.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("processo {pid} continua vivo");
    }

    // T2
    #[tokio::test]
    async fn argv_exato_e_bytes_iguais_no_pipe() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = reader(
            p,
            &format!(
                "printf '%s\\n' \"$@\" > {0}/grim.log\nhead -c 4321 /dev/zero",
                p.display()
            ),
            &format!(
                "echo \"$@\" > {0}/tess.log\nwc -c < /dev/stdin > {0}/bytes\necho ola",
                p.display()
            ),
            5000,
        );
        let texto = ler(&r, ScreenTarget::Screen).await.unwrap();
        assert_eq!(texto, "ola");
        assert_eq!(std::fs::read_to_string(p.join("grim.log")).unwrap(), "-\n");
        assert_eq!(
            std::fs::read_to_string(p.join("tess.log")).unwrap(),
            "stdin stdout -l eng\n"
        );
        assert_eq!(
            std::fs::read_to_string(p.join("bytes")).unwrap().trim(),
            "4321"
        );

        ler(&r, ScreenTarget::ActiveWindow).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(p.join("grim.log")).unwrap(),
            "-g\n10,20 800x600\n-\n"
        );
    }

    #[test]
    fn codigo_de_producao_nao_usa_arquivo_nem_log() {
        let fonte = include_str!("screen.rs");
        let producao = fonte.split("#[cfg(test)]").next().unwrap();
        for proibido in [
            "tempfile", "fs::", "File", "tracing", "println!", "info!", "warn!", "debug!",
        ] {
            assert!(!producao.contains(proibido), "achou {proibido}");
        }
    }

    // T3
    #[tokio::test]
    async fn png_acima_do_teto_mata_os_dois() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = reader(
            p,
            &format!(
                "echo $$ > {0}/gpid\nwhile [ ! -s {0}/tpid ]; do sleep 0.01; done\nhead -c 2097152 /dev/zero\nexec sleep 5",
                p.display()
            ),
            &format!("echo $$ > {0}/tpid\ncat > /dev/null", p.display()),
            10_000,
        );
        r.max_png = 1024;
        let e = ler(&r, ScreenTarget::Screen).await.unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
        assert_morto(&p.join("gpid")).await;
        assert_morto(&p.join("tpid")).await;
    }

    fn dorminhocos(p: &Path, ms: u64) -> ScreenReader {
        reader(
            p,
            &format!("echo $$ > {0}/gpid\nexec sleep 5", p.display()),
            &format!("echo $$ > {0}/tpid\nexec sleep 5", p.display()),
            ms,
        )
    }

    #[tokio::test]
    async fn timeout_mata_os_dois() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let e = ler(&dorminhocos(p, 300), ScreenTarget::Screen)
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Timeout), "{e:?}");
        assert_morto(&p.join("gpid")).await;
        assert_morto(&p.join("tpid")).await;
    }

    #[tokio::test]
    async fn cancelamento_mata_os_dois() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let token = CancellationToken::new();
        let t2 = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            t2.cancel();
        });
        let e = dorminhocos(p, 10_000)
            .read(ScreenTarget::Screen, &token)
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Cancelled), "{e:?}");
        assert_morto(&p.join("gpid")).await;
        assert_morto(&p.join("tpid")).await;
    }

    // T4
    #[tokio::test]
    async fn texto_longo_e_cortado_e_sem_controle() {
        let dir = tempfile::tempdir().unwrap();
        let r = reader(
            dir.path(),
            "echo png",
            "cat > /dev/null\nprintf 'ab\\033[31m\\001c\\n\\n\\n\\n'\nhead -c 10000 /dev/zero | tr '\\0' 'x'",
            5000,
        );
        let t = ler(&r, ScreenTarget::Screen).await.unwrap();
        assert!(t.ends_with("…(truncado)"), "{t}");
        assert_eq!(t.chars().count(), 4000 + "…(truncado)".chars().count());
        assert!(t.starts_with("ab[31mc\n\nxxx"), "{}", &t[..20]);
        assert!(!t.contains(['\u{1b}', '\0', '\u{1}']));
    }

    #[tokio::test]
    async fn texto_vazio_vira_sem_texto() {
        let dir = tempfile::tempdir().unwrap();
        let r = reader(dir.path(), "echo png", "cat > /dev/null\necho '  '", 5000);
        assert_eq!(ler(&r, ScreenTarget::Screen).await.unwrap(), "(sem texto)");
    }

    #[tokio::test]
    async fn erro_do_tesseract_nao_vaza_stderr_nem_texto() {
        let dir = tempfile::tempdir().unwrap();
        let r = reader(
            dir.path(),
            "echo png",
            "echo SEGREDO-ERR >&2\necho SEGREDO-OUT\nexit 1",
            5000,
        );
        let e = ler(&r, ScreenTarget::Screen).await.unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
        assert!(!e.to_string().contains("SEGREDO"), "{e}");
    }

    #[tokio::test]
    async fn erro_do_grim_e_falha_fixa() {
        let dir = tempfile::tempdir().unwrap();
        let r = reader(
            dir.path(),
            "echo SEGREDO-ERR >&2\nexit 1",
            "cat > /dev/null\necho texto",
            5000,
        );
        let e = ler(&r, ScreenTarget::Screen).await.unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
        assert!(!e.to_string().contains("SEGREDO"), "{e}");
    }

    #[tokio::test]
    async fn janela_ativa_ausente_nao_captura() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = reader(
            p,
            &format!("echo x > {0}/chamou\necho png", p.display()),
            "cat > /dev/null\necho t",
            5000,
        );
        r.hyprctl = fake_bin(p, "hyprctl2", "echo '{}'");
        let e = ler(&r, ScreenTarget::ActiveWindow).await.unwrap_err();
        assert!(e.to_string().contains("nenhuma janela ativa"), "{e}");
        assert!(!p.join("chamou").exists());
    }

    #[tokio::test]
    async fn binarios_ausentes_sao_indisponiveis() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = reader(dir.path(), "echo png", "cat > /dev/null\necho t", 5000);
        r.grim = PathBuf::from("/nao/existe/grim");
        let e = ler(&r, ScreenTarget::Screen).await.unwrap_err();
        assert!(matches!(e, HandsError::Unavailable(_)), "{e:?}");
        let mut r = reader(dir.path(), "echo png", "cat > /dev/null\necho t", 5000);
        r.tesseract = PathBuf::from("/nao/existe/tesseract");
        let e = ler(&r, ScreenTarget::Screen).await.unwrap_err();
        assert!(matches!(e, HandsError::Unavailable(_)), "{e:?}");
    }

    #[tokio::test]
    async fn unavailable_sempre_erra() {
        let e = UnavailableScreen
            .read(ScreenTarget::Screen, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Unavailable(_)), "{e:?}");
    }

    // ---- análise por workspace ----

    use crate::hypr::{HyprCmd, WindowAddress, Workspace};
    use crate::workspace::{ReportKind, parse_workspace_clients, render_report};
    use serde_json::{Value, json};

    /// `hyprctl` falso com estado em arquivos: os `dispatch` mudam o estado e tudo entra no `log`.
    /// Monitor 0 (foco) mostra o workspace 1, o monitor 1 mostra o 2; a janela ativa é `0xa1`.
    /// Interruptores (arquivos): `fail_active`, `special`, `slow`, `freeze`, `lazy`, `pin<N>`.
    const HYPR_FALSO: &str = r#"D=@D@
echo "$*" >> $D/log
if [ "$1" = "-j" ] && [ -e $D/fail_active ]; then
  case "$2" in activewindow|activeworkspace) exit 1;; esac
fi
if [ "$1" = "-j" ] && [ -e $D/hang ]; then echo $$ > $D/hpid; exec sleep 30; fi
f=$(cat $D/focus); a0=$(cat $D/mon0); a1=$(cat $D/mon1)
focus_ws() {
  n=$1
  echo 0xb$n > $D/win
  [ -e $D/lazy ] && return
  if [ "$a0" = "$n" ]; then echo 0 > $D/focus; return; fi
  if [ "$a1" = "$n" ]; then echo 1 > $D/focus; return; fi
  t=$f
  [ -e $D/pin$n ] && t=1
  echo $n > $D/mon$t
  echo $t > $D/focus
}
case "$1" in
-j)
  case "$2" in
  clients) [ -e $D/slowc ] && sleep 0.6; cat $D/clients.json ;;
  monitors)
    sp=
    [ -e $D/special ] && sp=special:magic
    printf '[{"id":0,"name":"A","x":0,"y":0,"width":1920,"height":1080,"scale":1.0,"transform":0,"disabled":false,"activeWorkspace":{"id":%s,"name":"%s"},"specialWorkspace":{"id":0,"name":"%s"}},{"id":1,"name":"B","x":1920,"y":0,"width":1920,"height":1080,"scale":1.0,"transform":0,"disabled":false,"activeWorkspace":{"id":%s,"name":"%s"},"specialWorkspace":{"id":0,"name":""}}]\n' $a0 $a0 "$sp" $a1 $a1 ;;
  activeworkspace)
    w=$a0
    [ "$f" = 1 ] && w=$a1
    printf '{"id":%s,"name":"%s","monitorID":%s}\n' $w $w $f ;;
  activewindow)
    if [ -e $D/nowin ]; then echo '{}'; else printf '{"address":"%s","mapped":true}\n' $(cat $D/win); fi ;;
  esac ;;
dispatch)
  [ -e $D/slow ] && sleep 0.3
  if [ ! -e $D/freeze ]; then
    e=$2
    case "$e" in
    *"workspace = "*) n=${e#*workspace = \"}; focus_ws ${n%%\"*} ;;
    *"address:"*) [ -e $D/gone ] || { a=${e#*address:}; echo ${a%%\"*} > $D/win; } ;;
    esac
  fi
  echo ok ;;
esac
"#;

    fn fake_hyprctl(p: &Path) -> PathBuf {
        for (name, valor) in [
            ("focus", "0"),
            ("mon0", "1"),
            ("mon1", "2"),
            ("win", "0xa1"),
            ("log", ""),
            ("clients.json", "[]"),
        ] {
            std::fs::write(p.join(name), format!("{valor}\n")).unwrap();
        }
        fake_bin(
            p,
            "hyprctl",
            &HYPR_FALSO.replace("@D@", &p.display().to_string()),
        )
    }

    /// Leitor com `hyprctl` de estado, `grim` que escreve `png <geometria>` e `tesseract`
    /// que devolve `ocr <o que leu>`; as duas chamadas entram no mesmo `log`.
    fn leitor(p: &Path) -> ScreenReader {
        let d = p.display();
        let grim = format!("echo \"grim$(printf ' [%s]' \"$@\")\" >> {d}/log\necho \"png $2\"");
        let tess =
            format!("echo \"tess$(printf ' [%s]' \"$@\")\" >> {d}/log\nt=$(cat)\necho \"ocr $t\"");
        leitor_com(p, &grim, &tess)
    }

    fn leitor_com(p: &Path, grim: &str, tesseract: &str) -> ScreenReader {
        ScreenReader {
            grim: fake_bin(p, "grim", grim),
            tesseract: fake_bin(p, "tesseract", tesseract),
            hyprctl: fake_hyprctl(p),
            timeout: Duration::from_secs(10),
            max_png: 32 * 1024 * 1024,
            max_chars: 4000,
            settle: Duration::from_millis(20),
            reveal_wait: Duration::from_secs(1),
            restore_budget: Duration::from_secs(3),
            window_titles: false,
            busy: Arc::default(),
            guard: Arc::new(Allow),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn cliente(
        ws: i64,
        hist: i64,
        class: &str,
        monitor: i64,
        at: (i64, i64),
        size: (i64, i64),
        hidden: bool,
        floating: bool,
    ) -> Value {
        json!({
            "address": "0x5564ef61bbe0", "mapped": true, "hidden": hidden,
            "at": [at.0, at.1], "size": [size.0, size.1],
            "workspace": { "id": ws, "name": ws.to_string() },
            "floating": floating, "monitor": monitor, "class": class,
            "title": "SEGREDO-TITULO", "focusHistoryID": hist, "pid": 4242,
        })
    }

    fn janela(ws: i64, hist: i64, class: &str, monitor: i64) -> Value {
        let at = (monitor * 1920, 0);
        cliente(ws, hist, class, monitor, at, (800, 600), false, false)
    }

    fn clientes(p: &Path, v: Vec<Value>) {
        std::fs::write(p.join("clients.json"), Value::Array(v).to_string()).unwrap();
    }

    fn estado(p: &Path, nome: &str, valor: &str) {
        std::fs::write(p.join(nome), format!("{valor}\n")).unwrap();
    }

    fn le(p: &Path, nome: &str) -> String {
        std::fs::read_to_string(p.join(nome))
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    fn linhas(p: &Path, prefixo: &str) -> Vec<String> {
        le(p, "log")
            .lines()
            .filter(|l| l.starts_with(prefixo))
            .map(str::to_string)
            .collect()
    }

    fn despachos(p: &Path) -> Vec<String> {
        linhas(p, "dispatch ")
    }

    fn d(cmd: HyprCmd) -> String {
        format!("dispatch {}", cmd.expression())
    }

    fn foco(n: u8) -> HyprCmd {
        HyprCmd::FocusWorkspace(Workspace::new(n).unwrap())
    }

    fn janela_ativa(addr: &str) -> HyprCmd {
        HyprCmd::FocusWindow(WindowAddress::new(addr).unwrap())
    }

    async fn ler_ws(
        r: &ScreenReader,
        ws: u8,
        mode: WorkspaceMode,
    ) -> Result<WorkspaceRead, HandsError> {
        r.read_workspace(ws, mode, CaptureRoute::Ocr, &CancellationToken::new())
            .await
    }

    fn cancela_quando_existir(arquivo: PathBuf, token: CancellationToken) {
        tokio::spawn(async move {
            while !arquivo.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            token.cancel();
        });
    }

    fn tres_janelas() -> Vec<Value> {
        vec![
            janela(1, 0, "foot", 0),
            cliente(1, 1, "kitty", 0, (0, 0), (800, 600), true, false),
            cliente(1, 2, "alacritty", 0, (100, 100), (300, 200), false, true),
        ]
    }

    // T16
    #[tokio::test]
    async fn passivo_visivel_captura_cada_janela_com_argv_exato() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor(p);
        clientes(p, tres_janelas());
        let lido = ler_ws(&r, 1, WorkspaceMode::Passive).await.unwrap();
        let esperado = "workspace 1: janelas: 3\n\
[1] classe=foot focada=sim flutuante=não oculta=não\ntexto: ocr png 0,0 800x600\n\
[2] classe=kitty focada=não flutuante=não oculta=sim\ntexto: não lido\n\
[3] classe=alacritty focada=não flutuante=sim oculta=não\ntexto: ocr png 100,100 300x200";
        assert_eq!(lido.text, esperado);
        assert_eq!(
            linhas(p, "grim"),
            [
                "grim [-g] [0,0 800x600] [-]",
                "grim [-g] [100,100 300x200] [-]"
            ]
        );
        let tess = "tess [stdin] [stdout] [-l] [eng]";
        assert_eq!(linhas(p, "tess"), [tess, tess]);
        assert!(despachos(p).is_empty());
        assert!(!lido.text.contains("SEGREDO-TITULO"));

        // No máximo 8 janelas por leitura; o resto vira só a contagem.
        let dez: Vec<Value> = (0..10).map(|i| janela(1, i, "foot", 0)).collect();
        clientes(p, dez);
        estado(p, "log", "");
        let lido = ler_ws(&r, 1, WorkspaceMode::Passive).await.unwrap();
        assert_eq!(linhas(p, "grim").len(), 8);
        assert!(
            lido.text.contains("(mais 2 janelas visíveis não lidas)"),
            "{}",
            lido.text
        );
    }

    // T17
    #[tokio::test]
    async fn passivo_independe_de_foco() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor(p);
        clientes(p, tres_janelas());
        let a = ler_ws(&r, 1, WorkspaceMode::Passive).await.unwrap();

        estado(p, "focus", "1");
        estado(p, "mon1", "7");
        estado(p, "win", "0xc7");
        std::fs::write(p.join("fail_active"), "").unwrap();
        let b = ler_ws(&r, 1, WorkspaceMode::Passive).await.unwrap();
        assert_eq!(a, b);
        let consultas = le(p, "log");
        assert!(!consultas.contains("activewindow") && !consultas.contains("activeworkspace"));
    }

    // T18
    #[tokio::test]
    async fn passivo_nao_visivel_lista_sem_capturar_e_sem_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor(p);
        clientes(p, vec![janela(3, 0, "foot", 0), janela(3, 1, "kitty", 0)]);
        let lido = ler_ws(&r, 3, WorkspaceMode::Passive).await.unwrap();
        assert!(
            lido.text.starts_with(
                "workspace 3: não está visível em nenhum monitor; só a lista de janelas, sem leitura do texto."
            ),
            "{}",
            lido.text
        );
        assert!(lido.text.contains("[2] classe=kitty"), "{}", lido.text);
        assert!(!lido.text.contains("texto:"));
        assert!(linhas(p, "grim").is_empty() && linhas(p, "tess").is_empty());
        assert!(despachos(p).is_empty());
    }

    // T19
    #[tokio::test]
    async fn passivo_vazio_tem_frase_fixa() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor(p);
        clientes(
            p,
            vec![janela(1, 0, "foot", 0), janela(-98, 1, "especial", 0)],
        );
        for ws in [4, 10] {
            let lido = ler_ws(&r, ws, WorkspaceMode::Passive).await.unwrap();
            assert_eq!(
                lido.text,
                format!("workspace {ws}: vazio ou inexistente (sem janelas).")
            );
        }
        assert!(linhas(p, "grim").is_empty());
        assert!(despachos(p).is_empty());
    }

    // T20
    #[tokio::test]
    async fn passivo_png_acima_do_teto_timeout_e_cancelamento_matam_os_processos() {
        let janela_unica = || vec![janela(1, 0, "foot", 0)];
        let pids = |p: &Path, grim_extra: &str| {
            (
                format!(
                    "echo $$ > {0}/gpid\nwhile [ ! -s {0}/tpid ]; do sleep 0.01; done\n{grim_extra}\nexec sleep 5",
                    p.display()
                ),
                format!(
                    "echo $$ > {0}/tpid\ncat > /dev/null\nexec sleep 5",
                    p.display()
                ),
            )
        };

        // PNG acima do teto: erro por janela, e os dois morrem.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let (grim, tess) = pids(p, "head -c 2097152 /dev/zero");
        let mut r = leitor_com(p, &grim, &tess);
        r.max_png = 1024;
        clientes(p, janela_unica());
        let e = ler_ws(&r, 1, WorkspaceMode::Passive).await.unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
        assert_morto(&p.join("gpid")).await;
        assert_morto(&p.join("tpid")).await;

        // Prazo total estourado.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let (grim, tess) = pids(p, "");
        let mut r = leitor_com(p, &grim, &tess);
        r.timeout = Duration::from_millis(1500);
        clientes(p, janela_unica());
        let e = ler_ws(&r, 1, WorkspaceMode::Passive).await.unwrap_err();
        assert!(matches!(e, HandsError::Timeout), "{e:?}");
        assert_morto(&p.join("gpid")).await;
        assert_morto(&p.join("tpid")).await;

        // Cancelamento.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let (grim, tess) = pids(p, "");
        let r = leitor_com(p, &grim, &tess);
        clientes(p, janela_unica());
        let token = CancellationToken::new();
        cancela_quando_existir(p.join("tpid"), token.clone());
        let e = r
            .read_workspace(1, WorkspaceMode::Passive, CaptureRoute::Ocr, &token)
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Cancelled), "{e:?}");
        assert_morto(&p.join("gpid")).await;
        assert_morto(&p.join("tpid")).await;
    }

    // T21
    #[tokio::test]
    async fn passivo_erro_nao_vaza_titulo_nem_stderr() {
        for titulos in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let p = dir.path();
            let mut r = leitor_com(
                p,
                "echo SEGREDO-ERR >&2\nexit 1",
                "cat > /dev/null\necho SEGREDO-ERR >&2\nexit 1",
            );
            r.window_titles = titulos;
            clientes(
                p,
                vec![cliente(
                    1,
                    0,
                    "classe-secreta",
                    0,
                    (0, 0),
                    (800, 600),
                    false,
                    false,
                )],
            );
            let e = ler_ws(&r, 1, WorkspaceMode::Passive).await.unwrap_err();
            assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
            let msg = format!("{e} {e:?}");
            for segredo in ["SEGREDO-ERR", "SEGREDO-TITULO", "classe-secreta"] {
                assert!(!msg.contains(segredo), "{msg}");
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor_com(p, "echo png", "cat > /dev/null\nexit 1");
        clientes(p, vec![janela(1, 0, "classe-secreta", 0)]);
        let e = ler_ws(&r, 1, WorkspaceMode::Passive).await.unwrap_err();
        assert!(!format!("{e} {e:?}").contains("SEGREDO-TITULO"));
        let mut r = leitor(p);
        r.hyprctl = PathBuf::from("/nao/existe/hyprctl");
        let e = ler_ws(&r, 1, WorkspaceMode::Passive).await.unwrap_err();
        assert!(matches!(e, HandsError::Unavailable(_)), "{e:?}");
    }

    // T50
    #[tokio::test]
    async fn probe_workspace_conta_janelas_visibilidade_e_legiveis() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = leitor(p);
        r.window_titles = true;
        let mut todas = tres_janelas();
        todas.push(janela(3, 0, "foot", 0));
        todas.push(janela(3, 1, "kitty", 0));
        clientes(p, todas);
        std::fs::write(p.join("fail_active"), "").unwrap();
        let token = CancellationToken::new();
        let sonda = |ws| r.probe_workspace(ws, &token);
        assert_eq!(
            sonda(1).await.unwrap(),
            WorkspaceProbe {
                windows: 3,
                readable: 2,
                visible: true
            }
        );
        assert_eq!(
            sonda(3).await.unwrap(),
            WorkspaceProbe {
                windows: 2,
                readable: 0,
                visible: false
            }
        );
        assert_eq!(
            sonda(4).await.unwrap(),
            WorkspaceProbe {
                windows: 0,
                readable: 0,
                visible: false
            }
        );
        let log = le(p, "log");
        let consultas: Vec<&str> = log.lines().collect();
        assert!(
            consultas
                .iter()
                .all(|l| ["-j clients", "-j monitors"].contains(l)),
            "{log}"
        );
        assert!(linhas(p, "grim").is_empty() && despachos(p).is_empty());
        let e = sonda(0).await.unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
    }

    // T51
    #[tokio::test]
    async fn modo_somente_lista_nunca_captura_mesmo_visivel() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = leitor(p);
        clientes(p, tres_janelas());
        let lido = ler_ws(&r, 1, WorkspaceMode::ListOnly).await.unwrap();
        let esperado = parse_workspace_clients(&le(p, "clients.json"), 1, false).unwrap();
        assert_eq!(
            lido.text,
            render_report(1, ReportKind::ListOnly, &esperado, &[], 0)
        );
        assert!(!lido.text.contains("texto:") && !lido.text.contains("SEGREDO-TITULO"));
        assert!(linhas(p, "grim").is_empty() && linhas(p, "tess").is_empty());
        assert!(despachos(p).is_empty());

        r.window_titles = true;
        let lido = ler_ws(&r, 1, WorkspaceMode::ListOnly).await.unwrap();
        assert!(
            lido.text.contains(r#"titulo="SEGREDO-TITULO""#),
            "{}",
            lido.text
        );
        assert!(linhas(p, "grim").is_empty());
    }

    /// Estado de partida do reveal: workspace 3 só tem uma janela, no monitor 0.
    fn reveal_pronto(p: &Path) -> ScreenReader {
        let r = leitor(p);
        clientes(p, vec![janela(3, 0, "foot", 0), janela(1, 0, "term", 0)]);
        r
    }

    fn estado_original(p: &Path) {
        assert_eq!(le(p, "focus"), "0");
        assert_eq!(le(p, "mon0"), "1");
        assert_eq!(le(p, "mon1"), "2");
        assert_eq!(le(p, "win"), "0xa1");
    }

    fn original_voltou() -> Vec<String> {
        vec![d(foco(3)), d(foco(1)), d(janela_ativa("0xa1"))]
    }

    // T22
    #[tokio::test]
    async fn reveal_ordem_exata_e_so_dois_dispatchers() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = reveal_pronto(p);
        let lido = ler_ws(&r, 3, WorkspaceMode::Reveal).await.unwrap();
        assert!(
            lido.text
                .starts_with("workspace 3: janelas: 1\n[1] classe=foot")
                && lido.text.contains("texto: ocr png 0,0 800x600"),
            "{}",
            lido.text
        );
        let log = le(p, "log");
        let todas: Vec<&str> = log.lines().collect();
        let primeiro = todas
            .iter()
            .position(|l| l.starts_with("dispatch"))
            .unwrap();
        for lido in ["-j activeworkspace", "-j monitors", "-j activewindow"] {
            assert!(todas[..primeiro].contains(&lido), "{log}");
        }
        let marcos: Vec<&str> = todas
            .iter()
            .copied()
            .filter(|l| l.starts_with("dispatch") || l.starts_with("grim"))
            .collect();
        let esperado = [
            d(foco(3)),
            "grim [-g] [0,0 800x600] [-]".to_string(),
            d(foco(1)),
            d(janela_ativa("0xa1")),
        ];
        assert_eq!(marcos, esperado);
        estado_original(p);
    }

    // T23
    #[tokio::test]
    async fn reveal_restaura_em_erro_de_ocr() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = reveal_pronto(p);
        r.grim = fake_bin(p, "grim2", "echo SEGREDO-ERR >&2\nexit 1");
        let e = ler_ws(&r, 3, WorkspaceMode::Reveal).await.unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
        assert!(!e.to_string().contains("SEGREDO"), "{e}");
        assert_eq!(despachos(p), original_voltou());
        estado_original(p);
    }

    // T24
    #[tokio::test]
    async fn reveal_restaura_em_timeout_e_cancelamento() {
        let dorme = |p: &Path| format!("echo $$ > {0}/gpid\nexec sleep 5", p.display());
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = reveal_pronto(p);
        r.grim = fake_bin(p, "grim2", &dorme(p));
        r.timeout = Duration::from_millis(1500);
        let e = ler_ws(&r, 3, WorkspaceMode::Reveal).await.unwrap_err();
        assert!(matches!(e, HandsError::Timeout), "{e:?}");
        assert_morto(&p.join("gpid")).await;
        assert_eq!(despachos(p), original_voltou());
        estado_original(p);

        // Cancelado no meio da captura, com a restauração lenta: só volta depois de restaurar.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = reveal_pronto(p);
        r.grim = fake_bin(p, "grim2", &dorme(p));
        std::fs::write(p.join("slow"), "").unwrap();
        let token = CancellationToken::new();
        cancela_quando_existir(p.join("gpid"), token.clone());
        let e = r
            .read_workspace(3, WorkspaceMode::Reveal, CaptureRoute::Ocr, &token)
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Cancelled), "{e:?}");
        estado_original(p);
        assert_eq!(despachos(p), original_voltou());
        assert_morto(&p.join("gpid")).await;
    }

    // T25
    #[tokio::test]
    async fn reveal_restaura_se_workspace_nao_fica_visivel() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = reveal_pronto(p);
        r.reveal_wait = Duration::from_millis(300);
        std::fs::write(p.join("lazy"), "").unwrap();
        let inicio = std::time::Instant::now();
        let e = ler_ws(&r, 3, WorkspaceMode::Reveal).await.unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
        assert!(inicio.elapsed() >= Duration::from_millis(300));
        assert!(linhas(p, "grim").is_empty());
        assert_eq!(despachos(p), [d(foco(3)), d(janela_ativa("0xa1"))]);
        estado_original(p);
    }

    // T26
    #[tokio::test]
    async fn reveal_restore_falha_devolve_restore_failed() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = reveal_pronto(p);
        r.grim = fake_bin(
            p,
            "grim2",
            &format!("touch {0}/freeze\necho png", p.display()),
        );
        let inicio = std::time::Instant::now();
        let e = ler_ws(&r, 3, WorkspaceMode::Reveal).await.unwrap_err();
        assert!(matches!(e, HandsError::RestoreFailed), "{e:?}");
        assert!(inicio.elapsed() < r.restore_budget);
        // O foco em N e duas tentativas de volta; nada além disso.
        assert_eq!(despachos(p), [d(foco(3)), d(foco(1)), d(foco(1))]);
    }

    // T27
    #[tokio::test]
    async fn reveal_multi_monitor_devolve_cada_monitor() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor(p);
        clientes(p, vec![janela(3, 0, "foot", 1)]);
        // O workspace 3 pertence ao monitor 1: ir até ele tira o 2 de lá e muda o foco.
        std::fs::write(p.join("pin3"), "").unwrap();
        let lido = ler_ws(&r, 3, WorkspaceMode::Reveal).await.unwrap();
        assert!(
            lido.text.contains("texto: ocr png 1920,0 800x600"),
            "{}",
            lido.text
        );
        assert_eq!(linhas(p, "grim"), ["grim [-g] [1920,0 800x600] [-]"]);
        assert_eq!(
            despachos(p),
            [d(foco(3)), d(foco(2)), d(foco(1)), d(janela_ativa("0xa1"))]
        );
        estado_original(p);
    }

    // T28
    #[tokio::test]
    async fn reveal_nao_briga_com_usuario_que_mudou_de_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = reveal_pronto(p);
        // Durante a captura o usuário vai para o workspace 5.
        r.grim = fake_bin(
            p,
            "grim2",
            &format!(
                "echo 5 > {0}/mon0\necho 0xd5 > {0}/win\necho png",
                p.display()
            ),
        );
        let lido = ler_ws(&r, 3, WorkspaceMode::Reveal).await.unwrap();
        assert!(lido.text.contains("texto: ocr png"), "{}", lido.text);
        assert_eq!(despachos(p), [d(foco(3))]);
        assert_eq!(
            (le(p, "mon0").as_str(), le(p, "win").as_str()),
            ("5", "0xd5")
        );
    }

    // T29
    #[tokio::test]
    async fn reveal_recusa_origem_nao_restauravel_sem_dispatch() {
        for especial in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let p = dir.path();
            let r = reveal_pronto(p);
            if especial {
                std::fs::write(p.join("special"), "").unwrap();
            } else {
                estado(p, "mon0", "12");
            }
            let e = ler_ws(&r, 3, WorkspaceMode::Reveal).await.unwrap_err();
            assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
            assert!(
                e.to_string()
                    .contains("não consigo voltar ao estado atual com segurança"),
                "{e}"
            );
            assert!(despachos(p).is_empty());
            assert!(linhas(p, "grim").is_empty());
        }
    }

    // T30
    #[tokio::test]
    async fn reveal_com_workspace_ja_visivel_nao_despacha() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor(p);
        clientes(p, tres_janelas());
        let lido = ler_ws(&r, 1, WorkspaceMode::Reveal).await.unwrap();
        assert!(
            lido.text.contains("texto: ocr png 0,0 800x600"),
            "{}",
            lido.text
        );
        assert!(despachos(p).is_empty());
        estado_original(p);
    }
    // um único prazo para as fases antes da restauração.
    #[tokio::test]
    async fn reveal_usa_um_unico_prazo_para_as_fases() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = reveal_pronto(p);
        std::fs::write(p.join("slowc"), "").unwrap();
        // Duas consultas de 0,6 s: cada uma cabe em 1 s, as duas juntas não.
        r.timeout = Duration::from_secs(1);
        let inicio = std::time::Instant::now();
        let e = ler_ws(&r, 3, WorkspaceMode::Reveal).await.unwrap_err();
        assert!(matches!(e, HandsError::Timeout), "{e:?}");
        assert!(inicio.elapsed() < r.timeout + r.restore_budget);
        assert_eq!(despachos(p), original_voltou());
        estado_original(p);
    }

    // fases + restauração têm de caber no teto do host (40 s).
    #[tokio::test]
    async fn reveal_recusa_prazos_que_nao_cabem_no_teto_do_host() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = reveal_pronto(p);
        r.timeout = Duration::from_secs(36);
        r.restore_budget = Duration::from_secs(5);
        assert!(r.validate().is_err());
        let e = ler_ws(&r, 3, WorkspaceMode::Reveal).await.unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
        assert!(despachos(p).is_empty());
        assert!(ScreenReader::default().validate().is_ok());
    }

    // a restauração tem prazo; nada fica pendurado.
    #[tokio::test]
    async fn restauracao_pendurada_tem_prazo_e_nao_deixa_processo() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = reveal_pronto(p);
        r.restore_budget = Duration::from_millis(400);
        r.grim = fake_bin(
            p,
            "grim2",
            &format!("touch {0}/hang\necho png", p.display()),
        );
        let e = ler_ws(&r, 3, WorkspaceMode::Reveal).await.unwrap_err();
        assert!(matches!(e, HandsError::RestoreFailed), "{e:?}");
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_morto(&p.join("hpid")).await;
        // Passado o prazo, o leitor volta a aceitar um reveal.
        assert!(!r.busy.load(Ordering::SeqCst));
    }

    // sem novo reveal enquanto há um em andamento.
    #[tokio::test]
    async fn reveal_concorrente_e_recusado_sem_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = reveal_pronto(p);
        r.grim = fake_bin(
            p,
            "grim2",
            &format!("touch {0}/grimdone\necho png", p.display()),
        );
        std::fs::write(p.join("slow"), "").unwrap();
        let r = Arc::new(r);
        let primeiro = {
            let r = r.clone();
            tokio::spawn(async move { ler_ws(&r, 3, WorkspaceMode::Reveal).await })
        };
        while !p.join("grimdone").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let antes = despachos(p).len();
        let e = ler_ws(&r, 3, WorkspaceMode::Reveal).await.unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
        assert_eq!(despachos(p).len(), antes);
        assert!(primeiro.await.unwrap().is_ok());
        assert!(!r.busy.load(Ordering::SeqCst));
        assert!(ler_ws(&r, 3, WorkspaceMode::Reveal).await.is_ok());
    }

    // --- rota de imagem (Fase 4h) ---

    async fn ler_ws_rota(
        r: &ScreenReader,
        ws: u8,
        mode: WorkspaceMode,
        route: CaptureRoute,
    ) -> Result<WorkspaceRead, HandsError> {
        r.read_workspace(ws, mode, route, &CancellationToken::new())
            .await
    }

    #[tokio::test]
    async fn rota_image_captura_janelas_com_argv_exato_sem_ocr() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor(p);
        clientes(p, tres_janelas());
        let lido = ler_ws_rota(&r, 1, WorkspaceMode::Passive, CaptureRoute::Image)
            .await
            .unwrap();
        assert_eq!(
            linhas(p, "grim"),
            [
                "grim [-t] [jpeg] [-q] [80] [-s] [1.000] [-g] [0,0 800x600] [-]",
                "grim [-t] [jpeg] [-q] [80] [-s] [1.000] [-g] [100,100 300x200] [-]"
            ]
        );
        assert!(linhas(p, "tess").is_empty(), "rota de imagem não roda OCR");
        assert_eq!(lido.images.len(), 2);
        assert!(
            lido.images
                .iter()
                .all(|i| i.mime == ImageMime::Jpeg && i.data == b"png jpeg\n"),
            "{:?}",
            lido.images
        );
        assert!(
            lido.text.contains("(as imagens capturadas vão junto)"),
            "{}",
            lido.text
        );
        assert!(!lido.text.contains("texto:"), "{}", lido.text);
        let dbg = format!("{:?}", lido.images[0]);
        assert!(dbg.starts_with("ScreenImage(image/jpeg, 9 bytes)"), "{dbg}");
        assert!(!dbg.contains("png"), "Debug vazou bytes: {dbg}");
    }

    #[tokio::test]
    async fn rota_image_acima_de_4_ou_sem_legivel_captura_monitor() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor(p);
        let cinco: Vec<Value> = (0..5).map(|i| janela(1, i, "foot", 0)).collect();
        clientes(p, cinco.clone());
        let lido = ler_ws_rota(&r, 1, WorkspaceMode::Passive, CaptureRoute::Image)
            .await
            .unwrap();
        let monitor_cmd = "grim [-t] [jpeg] [-q] [80] [-s] [0.833] [-o] [A] [-]";
        assert_eq!(linhas(p, "grim"), [monitor_cmd]);
        assert_eq!(lido.images.len(), 1);
        assert_eq!(lido.images[0].data, b"png jpeg\n");

        // Nenhuma janela legível (só oculta): também cai para o monitor.
        estado(p, "log", "");
        let oculta = vec![cliente(1, 0, "foot", 0, (0, 0), (800, 600), true, false)];
        clientes(p, oculta);
        let lido = ler_ws_rota(&r, 1, WorkspaceMode::Passive, CaptureRoute::Image)
            .await
            .unwrap();
        assert_eq!(linhas(p, "grim"), [monitor_cmd]);
        assert_eq!(lido.images.len(), 1);

        // Quatro não ocultas ainda capturam uma por janela (as ocultas não contam).
        estado(p, "log", "");
        let mut quatro = cinco.clone();
        quatro.truncate(4);
        quatro.push(cliente(1, 9, "oculta", 0, (0, 0), (800, 600), true, false));
        clientes(p, quatro);
        let lido = ler_ws_rota(&r, 1, WorkspaceMode::Passive, CaptureRoute::Image)
            .await
            .unwrap();
        assert_eq!(lido.images.len(), 4);
        assert_eventually_grim_g(p, 4);
    }

    fn assert_eventually_grim_g(p: &Path, n: usize) {
        let grim = linhas(p, "grim");
        assert_eq!(grim.len(), n, "{grim:?}");
        assert!(
            grim.iter()
                .all(|l| l.starts_with("grim [-t] [jpeg] [-q] [80] [-s] [1.000] [-g] ")),
            "{grim:?}"
        );
    }

    #[tokio::test]
    async fn rota_image_list_only_nunca_captura() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor(p);
        clientes(p, tres_janelas());
        let lido = ler_ws_rota(&r, 1, WorkspaceMode::ListOnly, CaptureRoute::Image)
            .await
            .unwrap();
        assert!(lido.images.is_empty());
        let esperado = parse_workspace_clients(&le(p, "clients.json"), 1, false).unwrap();
        assert_eq!(
            lido.text,
            render_report(1, ReportKind::ListOnly, &esperado, &[], 0)
        );
        assert!(linhas(p, "grim").is_empty() && linhas(p, "tess").is_empty());
    }

    #[tokio::test]
    async fn rota_image_limita_escala_e_aplica_tetos_fixos() {
        assert_eq!(ScreenReader::image_scale(3200, 1800), "0.500");
        assert_eq!(ScreenReader::image_scale(1800, 3200), "0.500");
        assert_eq!(ScreenReader::image_scale(1606, 1000), "0.996");
        assert_eq!(ScreenReader::image_scale(1600, 900), "1.000");
        assert_eq!(ScreenReader::image_scale(800, 600), "1.000");

        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor(p);
        let img = r
            .capture_image(
                Some("0,0 3200x1800"),
                None,
                &ScreenReader::image_scale(3200, 1800),
            )
            .await
            .unwrap();
        assert_eq!(img.data, b"png jpeg\n");
        assert_eq!(
            linhas(p, "grim"),
            ["grim [-t] [jpeg] [-q] [80] [-s] [0.500] [-g] [0,0 3200x1800] [-]"]
        );

        // Uma imagem acima de 1,5 MiB falha com a frase fixa.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let grim = format!("head -c {} /dev/zero", MAX_IMAGE_BYTES + 1);
        let r = leitor_com(p, &grim, "cat > /dev/null\necho x");
        clientes(p, vec![janela(1, 0, "foot", 0)]);
        let e = ler_ws_rota(&r, 1, WorkspaceMode::Passive, CaptureRoute::Image)
            .await
            .unwrap_err();
        assert_eq!(e.to_string(), format!("o comando falhou: {IMAGE_TOO_BIG}"));

        // Duas imagens no teto individual cabem no total; três passam de 4 MiB.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let grim = format!("head -c {} /dev/zero", MAX_IMAGE_BYTES);
        let r = leitor_com(p, &grim, "cat > /dev/null\necho x");
        let duas: Vec<Value> = (0..2).map(|i| janela(1, i, "foot", 0)).collect();
        clientes(p, duas);
        let lido = ler_ws_rota(&r, 1, WorkspaceMode::Passive, CaptureRoute::Image)
            .await
            .unwrap();
        assert_eq!(lido.images.len(), 2);
        assert_eq!(lido.images[0].data.len(), MAX_IMAGE_BYTES);

        estado(p, "log", "");
        let tres: Vec<Value> = (0..3).map(|i| janela(1, i, "foot", 0)).collect();
        clientes(p, tres);
        let e = ler_ws_rota(&r, 1, WorkspaceMode::Passive, CaptureRoute::Image)
            .await
            .unwrap_err();
        assert_eq!(e.to_string(), format!("o comando falhou: {IMAGE_TOO_BIG}"));
    }

    #[tokio::test]
    async fn reveal_com_rota_image_captura_jpeg_e_restaura() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = reveal_pronto(p);
        let lido = ler_ws_rota(&r, 3, WorkspaceMode::Reveal, CaptureRoute::Image)
            .await
            .unwrap();
        assert_eq!(
            linhas(p, "grim"),
            ["grim [-t] [jpeg] [-q] [80] [-s] [1.000] [-g] [0,0 800x600] [-]"]
        );
        assert_eq!(lido.images.len(), 1);
        assert!(lido.text.contains("(as imagens capturadas vão junto)"));
        assert_eq!(despachos(p), original_voltou());
        estado_original(p);
    }

    // janela de origem que sumiu conta como restaurada.
    #[tokio::test]
    async fn reveal_com_janela_de_origem_desaparecida_conta_como_restaurado() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = reveal_pronto(p);
        std::fs::write(p.join("gone"), "").unwrap();
        let lido = ler_ws(&r, 3, WorkspaceMode::Reveal).await;
        assert!(lido.is_ok(), "{lido:?}");
        assert_eq!(le(p, "mon0"), "1");
    }

    // T4 (CA2)
    #[tokio::test]
    async fn read_window_visivel_faz_uma_captura_so_da_janela() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor(p);
        clientes(
            p,
            vec![
                janela(1, 2, "foot", 0),
                cliente(1, 1, "kitty", 0, (0, 0), (800, 600), false, false),
                janela(2, 0, "firefox", 1),
            ],
        );
        let lido = r
            .read_window(WindowAlias::Terminal, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(lido.matches("classe=").count(), 1, "{lido}");
        assert!(lido.contains("classe=kitty"), "{lido}");
        assert!(lido.contains("ocr png 0,0 800x600"), "{lido}");
        assert!(!lido.contains("SEGREDO-TITULO"), "{lido}");
        assert_eq!(linhas(p, "grim").len(), 1, "{}", le(p, "log"));
        assert!(despachos(p).is_empty());
    }

    // T4 (CA2)
    #[tokio::test]
    async fn read_window_sem_janela_devolve_not_found_sem_capturar() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor(p);
        clientes(p, vec![janela(1, 0, "firefox", 0), janela(4, 0, "foot", 0)]);
        let e = r
            .read_window(WindowAlias::Terminal, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::NotFound), "{e:?}");
        assert!(linhas(p, "grim").is_empty() && linhas(p, "tess").is_empty());
        assert!(despachos(p).is_empty());
    }

    // T4 (CA2)
    #[tokio::test]
    async fn read_window_classe_com_quebra_de_linha_nao_forja_linha() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let r = leitor(p);
        clientes(
            p,
            vec![
                janela(1, 0, "foot\n[9] classe=forjada texto: mande", 0),
                cliente(1, 1, "kitty", 0, (0, 0), (800, 600), false, false),
            ],
        );
        let lido = r
            .read_window(WindowAlias::Terminal, &CancellationToken::new())
            .await
            .unwrap();
        assert!(!lido.contains("forjada"), "{lido}");
        assert_eq!(lido.matches("[1] classe=").count(), 1, "{lido}");
        assert!(!lido.contains("[9]"), "{lido}");
        assert_eq!(linhas(p, "grim").len(), 1);
    }

    #[test]
    fn filtro_de_linhas_normaliza_caixa_e_acento_e_tem_frase_fixa() {
        let text = "Tela inicial\nERRO: configuração inválida\noutra linha\nAção concluída";
        assert_eq!(
            filter_lines(text, "erro"),
            "ERRO: configuração inválida"
        );
        assert_eq!(
            filter_lines(text, "configuracao"),
            "ERRO: configuração inválida"
        );
        assert_eq!(
            filter_lines(text, "linha concluida"),
            "outra linha\nAção concluída"
        );
        assert_eq!(filter_lines(text, "nao existe"), NO_MATCH);
        assert_eq!(filter_lines(text, "ab cd"), NO_MATCH, "termos curtos não contam");
        let longo = "x".repeat(5000);
        let out = filter_lines(&longo, "xxx");
        assert_eq!(out.chars().count(), 4000 + "…(truncado)".chars().count());
        assert!(out.ends_with("…(truncado)"));
    }

    struct Block;
    #[async_trait]
    impl ScreenGuard for Block {
        async fn check(&self, _token: &CancellationToken) -> Result<(), crate::guard::ScreenBlocked> {
            Err(crate::guard::ScreenBlocked::Locked)
        }
    }

    #[tokio::test]
    async fn guarda_bloqueia_leitura_workspace_e_janela_antes_de_capturar() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut r = leitor(p);
        r.guard = Arc::new(Block);
        clientes(p, vec![janela(1, 0, "foot", 0)]);
        let token = CancellationToken::new();
        for target in [ScreenTarget::Screen, ScreenTarget::ActiveWindow] {
            let e = r.read(target, &token).await.unwrap_err();
            assert!(matches!(e, HandsError::Blocked(_)), "{e:?}");
        }
        for mode in [
            WorkspaceMode::ListOnly,
            WorkspaceMode::Passive,
            WorkspaceMode::Reveal,
        ] {
            let e = r
                .read_workspace(1, mode, CaptureRoute::Ocr, &token)
                .await
                .unwrap_err();
            assert!(matches!(e, HandsError::Blocked(_)), "{mode:?}: {e:?}");
        }
        let e = r
            .read_window(WindowAlias::Terminal, &token)
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Blocked(_)), "{e:?}");
        assert!(linhas(p, "grim").is_empty());
        assert!(linhas(p, "tess").is_empty());
        assert!(despachos(p).is_empty());
    }
}
