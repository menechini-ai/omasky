//! Fase 5b no daemon: modo notas (T37 a T44). Voz, fala, desktop e modelo são falsos, o
//! relógio é fixo e as notas vão só para um tempdir; nenhum teste chama o binário externo do Claude nem a rede.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use omasky_brain::agents::AgentsFile;
use omasky_brain::providers::{
    ChatRequest, ChatResponse, LlmProvider, ProviderError, ProvidersFile, ToolDef,
};
use omasky_brain::runner::{Runner, ToolEffect, ToolHost};
use omasky_core::client;
use omasky_core::config::Config;
use omasky_core::daemon::{Daemon, bind_socket};
use omasky_core::modes;
use omasky_core::notes::{MAX_DAY, NoteClock, Notes, NotesError};
use omasky_core::protocol::{Request, Response};
use omasky_core::state::{Mode, State};
use omasky_ears::{EarsError, Stt};
use omasky_hands::hypr::{Desktop, HyprCmd};
use omasky_hands::{Executor, HandsError};
use omasky_intents::Lang;
use omasky_mouth::{MouthError, Tts};
use tokio_util::sync::CancellationToken;

const ASK_CLOSE: &str = "Fechar a janela ativa? Diga sim ou não.";
const DAY: &str = "2026-01-02";

// --- falsos ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeStt {
    text: Mutex<String>,
    cancelled: Mutex<u32>,
}

#[async_trait]
impl Stt for FakeStt {
    async fn start(&self) -> Result<u64, EarsError> {
        Ok(1)
    }
    async fn finish(&self, _s: u64, _t: &CancellationToken) -> Result<String, EarsError> {
        Ok(self.text.lock().unwrap().clone())
    }
    async fn cancel(&self) -> Result<(), EarsError> {
        *self.cancelled.lock().unwrap() += 1;
        Ok(())
    }
}

#[derive(Default)]
struct FakeTts {
    spoken: Mutex<Vec<String>>,
    /// Se verdadeiro, fica falando até ser cancelado.
    hold: Mutex<bool>,
    interrupted: Mutex<u32>,
}

#[async_trait]
impl Tts for FakeTts {
    async fn speak(&self, text: &str, token: &CancellationToken) -> Result<(), MouthError> {
        self.spoken.lock().unwrap().push(text.to_string());
        if *self.hold.lock().unwrap() {
            token.cancelled().await;
            *self.interrupted.lock().unwrap() += 1;
            return Err(MouthError::Cancelled);
        }
        Ok(())
    }
}

#[derive(Default)]
struct FakeExec {
    ran: Mutex<Vec<Vec<String>>>,
}

#[async_trait]
impl Executor for FakeExec {
    async fn run(
        &self,
        argv: &[String],
        _d: bool,
        _t: &CancellationToken,
    ) -> Result<(), HandsError> {
        self.ran.lock().unwrap().push(argv.to_vec());
        Ok(())
    }
}

/// Desktop que só conta os despachos.
#[derive(Default)]
struct FakeDesktop {
    dispatched: Mutex<u32>,
}

#[async_trait]
impl Desktop for FakeDesktop {
    async fn dispatch(&self, _cmd: &HyprCmd, _token: &CancellationToken) -> Result<(), HandsError> {
        *self.dispatched.lock().unwrap() += 1;
        Ok(())
    }
}

/// Modelo falso que só conta as chamadas.
#[derive(Default)]
struct FakeLlm {
    entered: Mutex<u32>,
}

#[async_trait]
impl LlmProvider for FakeLlm {
    async fn chat(
        &self,
        _req: &ChatRequest,
        _token: &CancellationToken,
    ) -> Result<ChatResponse, ProviderError> {
        *self.entered.lock().unwrap() += 1;
        Ok(ChatResponse {
            text: "RESPOSTA-DO-MODELO".into(),
            tool_calls: vec![],
            model: "m".into(),
            input_tokens: None,
            output_tokens: None,
        })
    }
    async fn models(&self, _t: &CancellationToken) -> Result<Vec<String>, ProviderError> {
        Ok(vec![])
    }
}

struct NoTools;

#[async_trait]
impl ToolHost for NoTools {
    fn tool_defs(&self, _allowed: &[String]) -> Vec<ToolDef> {
        vec![]
    }
    fn authorize(
        &self,
        _agent: &str,
        _allowed: &[String],
        _tool: &str,
        _args: &serde_json::Value,
    ) -> Result<ToolEffect, String> {
        Err("sem ferramentas".into())
    }
    async fn execute(
        &self,
        _tool: &str,
        _args: &serde_json::Value,
        _token: &CancellationToken,
    ) -> Result<String, String> {
        Err("sem ferramentas".into())
    }
}

const PROVIDERS: &str = r#"
[providers.fake]
name = "Fake"
protocol = "openai-chat"
base_url = "http://127.0.0.1:9/v1"
default_model = "test-model"
tools = true
"#;

const AGENTS: &str = r#"
[agents.orchestrator]
provider = "fake"
allowed_tools = []
"#;

// --- Rig ------------------------------------------------------------------------------

struct Rig {
    sock: PathBuf,
    notes_dir: PathBuf,
    tts: Arc<FakeTts>,
    exec: Arc<FakeExec>,
    desk: Arc<FakeDesktop>,
    llm: Arc<FakeLlm>,
    daemon: Arc<Daemon>,
    _dir: tempfile::TempDir,
}

/// Relógio fixo: o arquivo do dia e a hora das notas não dependem do `date` real.
struct FixedClock;

impl NoteClock for FixedClock {
    fn now(&self) -> Result<(String, String), NotesError> {
        Ok((DAY.to_string(), "10:20:30".to_string()))
    }
}

fn rig(notes: bool) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("run/omasky.sock");
    let notes_dir = dir.path().join("notes");
    let mut cfg = Config::default();
    cfg.modes.enabled = true;
    cfg.modes.notes.enabled = notes;
    let (stt, tts, exec) = (
        Arc::new(FakeStt::default()),
        Arc::new(FakeTts::default()),
        Arc::new(FakeExec::default()),
    );
    let (desk, llm) = (
        Arc::new(FakeDesktop::default()),
        Arc::new(FakeLlm::default()),
    );
    let mut daemon = Daemon::new(cfg, stt, tts.clone(), exec.clone()).with_desktop(desk.clone());
    if notes {
        let notes = Notes::with_clock(notes_dir.clone(), Arc::new(FixedClock));
        daemon = daemon.with_notes(Arc::new(notes));
    }
    let clients: BTreeMap<String, Arc<dyn LlmProvider>> =
        [("fake".to_string(), llm.clone() as Arc<dyn LlmProvider>)].into();
    daemon = daemon.with_runner(Arc::new(Runner::new(
        toml::from_str::<AgentsFile>(AGENTS).unwrap(),
        toml::from_str::<ProvidersFile>(PROVIDERS).unwrap(),
        clients,
        Arc::new(NoTools),
    )));
    let daemon = Arc::new(daemon);
    let (listener, uid) = bind_socket(&sock).unwrap();
    tokio::spawn(daemon.clone().serve(listener, uid));
    Rig {
        sock,
        notes_dir,
        tts,
        exec,
        desk,
        llm,
        daemon,
        _dir: dir,
    }
}

async fn call(r: &Rig, req: Request) -> Response {
    client::request(&r.sock, &req).await.unwrap()
}

async fn send_text(r: &Rig, text: &str) -> Response {
    call(r, Request::Send { text: text.into() }).await
}

async fn set_mode(r: &Rig, mode: Mode) -> Response {
    call(r, Request::SetMode { mode }).await
}

/// `Ok { message }` do pedido; qualquer outra resposta derruba o teste.
fn message_of(resp: Response) -> Option<String> {
    match resp {
        Response::Ok { message, .. } => message,
        other => panic!("esperava Ok, veio {other:?}"),
    }
}

async fn until(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..300 {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    cond()
}

async fn wait_state(r: &Rig, want: State) {
    let ok = until(|| r.daemon.state() == want).await;
    assert!(ok, "estado esperado {want:?}, atual {:?}", r.daemon.state());
}

fn spoken(r: &Rig) -> Vec<String> {
    r.tts.spoken.lock().unwrap().clone()
}

fn ran(r: &Rig) -> usize {
    r.exec.ran.lock().unwrap().len()
}

fn dispatched(r: &Rig) -> u32 {
    *r.desk.dispatched.lock().unwrap()
}

fn model_calls(r: &Rig) -> u32 {
    *r.llm.entered.lock().unwrap()
}

/// Assina o fluxo de eventos do socket e guarda as linhas recebidas.
struct Tap {
    lines: Arc<Mutex<Vec<String>>>,
}

impl Tap {
    async fn new(r: &Rig) -> Self {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let s = tokio::net::UnixStream::connect(&r.sock).await.unwrap();
        let (rd, mut wr) = s.into_split();
        wr.write_all(b"{\"cmd\":\"events\"}\n").await.unwrap();
        let mut lines = BufReader::new(rd).lines();
        assert!(lines.next_line().await.unwrap().unwrap().contains("idle"));
        let store = Arc::new(Mutex::new(Vec::new()));
        let sink = store.clone();
        tokio::spawn(async move {
            let _keep_open = wr;
            while let Ok(Some(l)) = lines.next_line().await {
                sink.lock().unwrap().push(l);
            }
        });
        Self { lines: store }
    }

    fn of_type(&self, kind: &str) -> Vec<serde_json::Value> {
        self.lines
            .lock()
            .unwrap()
            .iter()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v["type"] == kind)
            .collect()
    }

    fn statuses(&self, name: &str) -> Vec<String> {
        self.of_type("action")
            .iter()
            .filter(|v| v["name"] == name)
            .map(|v| v["status"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    fn all(&self) -> String {
        self.lines.lock().unwrap().join("\n")
    }
}

/// Pede "fechar janela" e espera o `confirm_request`.
async fn pedir_fechar(r: &Rig, tap: &Tap) {
    send_text(r, "fechar janela").await;
    wait_state(r, State::Confirming).await;
    assert!(until(|| !tap.of_type("confirm_request").is_empty()).await);
}

fn note_file(r: &Rig) -> PathBuf {
    r.notes_dir.join(format!("{DAY}.md"))
}

/// Conteúdo do arquivo do dia (vazio se não existir).
fn note_text(r: &Rig) -> String {
    std::fs::read_to_string(note_file(r)).unwrap_or_default()
}

/// Linhas de nota (`- HH:MM:SS ...`) do arquivo do dia.
fn note_lines(r: &Rig) -> Vec<String> {
    note_text(r)
        .lines()
        .filter(|l| l.starts_with("- "))
        .map(String::from)
        .collect()
}

async fn enter_notes(r: &Rig) {
    message_of(set_mode(r, Mode::Notes).await);
    assert_eq!(r.daemon.mode(), Mode::Notes);
}

fn expect_error(resp: Response) -> String {
    match resp {
        Response::Error { message } => message,
        other => panic!("esperava Error, veio {other:?}"),
    }
}

// --- T37 ------------------------------------------------------------------------------

#[tokio::test]
async fn notes_grava_linha_com_horario_sem_fala_nem_modelo() {
    let r = rig(true);
    enter_notes(&r).await;
    send_text(&r, "comprar leite e pão").await;
    assert!(
        until(|| note_lines(&r).len() == 1).await,
        "{:?}",
        note_text(&r)
    );
    wait_state(&r, State::Idle).await;
    assert_eq!(note_lines(&r), ["- 10:20:30 comprar leite e pão"]);
    assert_eq!(
        note_text(&r),
        format!("# Notas {DAY}\n\n- 10:20:30 comprar leite e pão\n")
    );
    assert!(
        spoken(&r).is_empty(),
        "sucesso é silencioso: {:?}",
        spoken(&r)
    );
    assert_eq!(model_calls(&r), 0);
    assert_eq!(ran(&r), 0);
}

// --- T38 ------------------------------------------------------------------------------

#[tokio::test]
async fn notes_nao_emite_heard_nem_reply_com_a_nota() {
    let r = rig(true);
    let tap = Tap::new(&r).await;
    enter_notes(&r).await;
    send_text(&r, "SEGREDO-DA-NOTA").await;
    assert!(
        until(|| tap.statuses("note") == ["saved"]).await,
        "{}",
        tap.all()
    );
    wait_state(&r, State::Idle).await;
    assert!(!tap.all().contains("SEGREDO-DA-NOTA"), "{}", tap.all());
    assert!(tap.of_type("heard").is_empty());
    assert!(tap.of_type("reply").is_empty());
    let action = &tap.of_type("action")[0];
    assert_eq!(action["source"], "notes");
    assert_eq!(action["risk"], "write");
    assert!(spoken(&r).is_empty());
}

// --- T39 ------------------------------------------------------------------------------

#[tokio::test]
async fn notes_controle_e_parada_nao_viram_nota() {
    let r = rig(true);
    let tap = Tap::new(&r).await;
    enter_notes(&r).await;
    send_text(&r, "parar de ouvir").await;
    wait_state(&r, State::Idle).await;
    assert!(until(|| !tap.of_type("intent").is_empty()).await);
    assert_eq!(r.daemon.mode(), Mode::Notes);

    send_text(&r, "modo normal").await;
    wait_state(&r, State::Idle).await;
    assert!(until(|| r.daemon.mode() == Mode::Normal).await);
    assert!(until(|| spoken(&r).last().is_some_and(|f| f == "Modo normal.")).await);
    assert!(tap.statuses("note").is_empty(), "{}", tap.all());
    assert!(note_lines(&r).is_empty());
    assert!(!note_file(&r).exists(), "nenhuma nota, nenhum arquivo");
}

// --- T40 ------------------------------------------------------------------------------

#[tokio::test]
async fn notes_desligado_recusa_entrar_com_frase_fixa() {
    let r = rig(false);
    let message = expect_error(set_mode(&r, Mode::Notes).await);
    assert_eq!(message, modes::notes_off(Lang::PtBr));
    assert_eq!(r.daemon.mode(), Mode::Normal);
    assert!(!r.notes_dir.exists(), "nenhuma pasta nasce");
    send_text(&r, "modo notas").await;
    wait_state(&r, State::Idle).await;
    assert_eq!(r.daemon.mode(), Mode::Normal);
    assert!(!r.notes_dir.exists());
}

// --- T41 ------------------------------------------------------------------------------

#[tokio::test]
async fn notes_pasta_insegura_falha_fechado() {
    let r = rig(true);
    std::fs::create_dir(&r.notes_dir).unwrap();
    std::fs::set_permissions(&r.notes_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let message = expect_error(set_mode(&r, Mode::Notes).await);
    assert!(message.contains("pasta de notas"), "{message}");
    assert_eq!(r.daemon.mode(), Mode::Normal, "o modo anterior permanece");
    assert_eq!(
        std::fs::metadata(&r.notes_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755,
        "a pasta não é alterada"
    );
    // Também por voz: o modo continua normal e nada vira nota.
    send_text(&r, "modo notas").await;
    wait_state(&r, State::Idle).await;
    assert_eq!(r.daemon.mode(), Mode::Normal);
    assert!(!note_file(&r).exists());
}

// --- T42 ------------------------------------------------------------------------------

#[tokio::test]
async fn notes_linha_gigante_e_dia_cheio_falam_a_frase_fixa() {
    let r = rig(true);
    let tap = Tap::new(&r).await;
    enter_notes(&r).await;
    send_text(&r, "primeira nota").await;
    assert!(until(|| note_lines(&r).len() == 1).await);
    wait_state(&r, State::Idle).await;
    let antes = note_text(&r);

    // Linha acima de 4 KiB.
    send_text(&r, &"€".repeat(1500)).await;
    let longa = modes::line_too_long(Lang::PtBr);
    assert!(until(|| spoken(&r) == [longa]).await, "{:?}", spoken(&r));
    wait_state(&r, State::Idle).await;
    assert_eq!(note_text(&r), antes, "o arquivo não muda");
    assert!(
        until(|| tap.statuses("note") == ["saved", "refused_line"]).await,
        "{:?}",
        tap.statuses("note")
    );

    // Dia cheio: o arquivo já tem o teto.
    let cheio = format!("{antes}{}", "x".repeat(MAX_DAY as usize - antes.len()));
    std::fs::write(note_file(&r), &cheio).unwrap();
    send_text(&r, "mais uma").await;
    let dia = modes::day_full(Lang::PtBr);
    assert!(
        until(|| spoken(&r) == [longa, dia]).await,
        "{:?}",
        spoken(&r)
    );
    wait_state(&r, State::Idle).await;
    assert_eq!(note_text(&r), cheio, "nada é truncado nem acrescentado");
    assert!(
        until(|| tap.statuses("note") == ["saved", "refused_line", "refused_day"]).await,
        "{:?}",
        tap.statuses("note")
    );
    assert!(!tap.all().contains("mais uma"));
    assert_eq!(model_calls(&r), 0);
}

// --- T43 ------------------------------------------------------------------------------

#[tokio::test]
async fn notes_nao_executa_intents_nem_tarefas() {
    let r = rig(true);
    enter_notes(&r).await;
    for phrase in [
        "abrir terminal",
        "fechar janela",
        "sim",
        "bloquear tela",
        "leia a tela",
    ] {
        send_text(&r, phrase).await;
        wait_state(&r, State::Idle).await;
    }
    assert!(
        until(|| note_lines(&r).len() == 5).await,
        "{:?}",
        note_text(&r)
    );
    assert_eq!(
        note_lines(&r),
        [
            "- 10:20:30 abrir terminal",
            "- 10:20:30 fechar janela",
            "- 10:20:30 sim",
            "- 10:20:30 bloquear tela",
            "- 10:20:30 leia a tela",
        ]
    );
    assert_eq!(ran(&r), 0);
    assert_eq!(dispatched(&r), 0);
    assert_eq!(model_calls(&r), 0);
    assert!(spoken(&r).is_empty());
}

// --- T44 ------------------------------------------------------------------------------

#[tokio::test]
async fn entrar_em_notes_cancela_pendente() {
    let r = rig(true);
    let tap = Tap::new(&r).await;
    pedir_fechar(&r, &tap).await;
    assert_eq!(spoken(&r), [ASK_CLOSE]);
    send_text(&r, "modo notas").await;
    wait_state(&r, State::Idle).await;
    assert_eq!(r.daemon.mode(), Mode::Notes);
    assert!(until(|| tap.statuses("close_window") == ["cancelled"]).await);
    assert!(until(|| spoken(&r) == [ASK_CLOSE, "Modo notas ativado."]).await);

    send_text(&r, "sim").await;
    assert!(
        until(|| note_lines(&r) == ["- 10:20:30 sim"]).await,
        "{:?}",
        note_text(&r)
    );
    wait_state(&r, State::Idle).await;
    assert_eq!(dispatched(&r), 0, "o sim depois da troca não executa");
    assert_eq!(tap.statuses("close_window"), ["cancelled"]);
}

/// Um FIFO no lugar do arquivo do dia é recusado sem prender a thread.
#[test]
fn fifo_no_lugar_do_arquivo_do_dia_e_recusado_sem_travar() {
    let dir = tempfile::tempdir().unwrap();
    let notes_dir = dir.path().join("notes");
    let notes = Arc::new(Notes::with_clock(notes_dir.clone(), Arc::new(FixedClock)));
    notes.prepare().unwrap();
    let fifo = notes_dir.join(format!("{DAY}.md"));
    let made = std::process::Command::new("/usr/bin/mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = notes.clone();
    std::thread::spawn(move || {
        let _ = tx.send(worker.append("olá"));
    });
    let res = rx
        .recv_timeout(Duration::from_secs(3))
        .expect("append travou no FIFO");
    assert!(res.is_err(), "FIFO deveria ser recusado: {res:?}");
}
