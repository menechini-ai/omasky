//! Fase 5b no daemon: modo reunião (T22 a T27) e protocolo de modos (T31 a T36).
//! Voz, fala, desktop e modelo são falsos; nenhum teste chama o binário externo do Claude nem a rede.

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
use omasky_core::notes::Notes;
use omasky_core::protocol::{Request, Response};
use omasky_core::state::{Mode, State};
use omasky_core::task_service::TaskService;
use omasky_core::tasks::TaskSet;
use omasky_ears::{EarsError, Stt};
use omasky_hands::hypr::{Desktop, HyprCmd};
use omasky_hands::sandbox::SandboxCtx;
use omasky_hands::{Executor, HandsError};
use omasky_intents::{Action, Intent, Intents, Lang};
use omasky_mouth::{MouthError, Tts};
use tokio_util::sync::CancellationToken;

const ASK_CLOSE: &str = "Fechar a janela ativa? Diga sim ou não.";
const TASKS_TOML: &str = r#"
[[tasks]]
id = "limpar_cache"
description = "limpa o cache de teste"
argv = ["/usr/bin/true"]
say = ["limpar o cache de testes"]
"#;
const SEGREDO: &str = "SEGREDO-DITO-NA-REUNIAO";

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
    stt: Arc<FakeStt>,
    tts: Arc<FakeTts>,
    exec: Arc<FakeExec>,
    desk: Arc<FakeDesktop>,
    llm: Arc<FakeLlm>,
    daemon: Arc<Daemon>,
    _dir: tempfile::TempDir,
}

#[derive(Clone, Copy)]
struct Opts {
    /// `[modes] enabled`.
    modes: bool,
    /// `[modes.notes] enabled` (e a pasta de notas ligada ao daemon).
    notes: bool,
    /// Liga um orquestrador com modelo falso.
    agent: bool,
}

const MODES: Opts = Opts {
    modes: true,
    notes: false,
    agent: false,
};

fn user_intent() -> Vec<Intent> {
    vec![Intent::user(
        "meu_truque",
        Action::Exec {
            argv: vec!["gtk-launch".into(), "meu-nav".into()],
            detach: true,
        },
        Lang::PtBr,
        &["abrir meu navegador"],
        None,
    )]
}

fn rig(o: Opts) -> Rig {
    rig_with(o, false)
}

/// `with_tasks`: liga o serviço de tarefas sem `bwrap` (iniciar falha com `failed`).
fn rig_with(o: Opts, with_tasks: bool) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("run/omasky.sock");
    let notes_dir = dir.path().join("notes");
    let mut cfg = Config::default();
    cfg.modes.enabled = o.modes;
    cfg.modes.notes.enabled = o.notes;
    let (stt, tts, exec) = (
        Arc::new(FakeStt::default()),
        Arc::new(FakeTts::default()),
        Arc::new(FakeExec::default()),
    );
    let (desk, llm) = (
        Arc::new(FakeDesktop::default()),
        Arc::new(FakeLlm::default()),
    );
    let mut user = user_intent();
    let task_parts = with_tasks.then(|| {
        let ctx = SandboxCtx {
            config_dir: dir.path().join("cfg"),
            state_dir: dir.path().join("state"),
            home: dir.path().join("home"),
            runtime_dir: dir.path().join("run"),
            daemon_pid: 4242,
        };
        let toml = dir.path().join("tasks.toml");
        std::fs::write(&toml, TASKS_TOML).unwrap();
        std::fs::set_permissions(&toml, std::fs::Permissions::from_mode(0o600)).unwrap();
        let load = TaskSet::load(&toml, &ctx);
        assert!(load.problems.is_empty(), "{:?}", load.problems);
        let set = Arc::new(load.set);
        user.extend(set.intents());
        (set, ctx)
    });
    let (intents, problems) = Intents::with_user(user);
    assert!(problems.is_empty(), "{problems:?}");
    let mut daemon = Daemon::new(cfg, stt.clone(), tts.clone(), exec.clone())
        .with_intents(intents)
        .with_desktop(desk.clone());
    if let Some((set, ctx)) = task_parts {
        let svc = Arc::new(TaskService::new(
            set.clone(),
            None,
            ctx,
            daemon.shutdown_token(),
        ));
        daemon = daemon.with_tasks(svc, set);
    }
    if o.notes {
        daemon = daemon.with_notes(Arc::new(Notes::new(notes_dir.clone())));
    }
    if o.agent {
        let clients: BTreeMap<String, Arc<dyn LlmProvider>> =
            [("fake".to_string(), llm.clone() as Arc<dyn LlmProvider>)].into();
        daemon = daemon.with_runner(Arc::new(Runner::new(
            toml::from_str::<AgentsFile>(AGENTS).unwrap(),
            toml::from_str::<ProvidersFile>(PROVIDERS).unwrap(),
            clients,
            Arc::new(NoTools),
        )));
    }
    let daemon = Arc::new(daemon);
    let (listener, uid) = bind_socket(&sock).unwrap();
    tokio::spawn(daemon.clone().serve(listener, uid));
    Rig {
        sock,
        notes_dir,
        stt,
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

    /// Valores de `mode` dos eventos `mode` posteriores ao inicial (o do `Tap::new`).
    fn modes(&self) -> Vec<String> {
        self.of_type("mode")
            .iter()
            .skip(1)
            .map(|v| v["mode"].as_str().unwrap_or_default().to_string())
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

// --- T22 ------------------------------------------------------------------------------

#[tokio::test]
async fn entrar_em_meeting_cancela_pendente_e_fala_atual() {
    let r = rig(MODES);
    let tap = Tap::new(&r).await;

    // 1) Pendente: "modo reunião" tem prioridade e o descarta como `cancelled`.
    pedir_fechar(&r, &tap).await;
    assert_eq!(spoken(&r), [ASK_CLOSE]);
    send_text(&r, "modo reunião").await;
    wait_state(&r, State::Idle).await;
    assert_eq!(r.daemon.mode(), Mode::Meeting);
    assert!(until(|| tap.statuses("close_window") == ["cancelled"]).await);
    send_text(&r, "sim").await;
    wait_state(&r, State::Idle).await;
    assert_eq!(dispatched(&r), 0, "o sim depois da troca não executa");
    assert_eq!(tap.statuses("close_window"), ["cancelled"]);
    assert_eq!(spoken(&r), [ASK_CLOSE], "entrar em meeting é silencioso");

    // 2) Fala em andamento: a troca por CLI corta o TTS.
    message_of(set_mode(&r, Mode::Normal).await);
    *r.tts.hold.lock().unwrap() = true;
    send_text(&r, "olá mundo").await;
    wait_state(&r, State::Speaking).await;
    assert!(until(|| spoken(&r).len() == 2).await);
    message_of(set_mode(&r, Mode::Meeting).await);
    assert!(until(|| *r.tts.interrupted.lock().unwrap() == 1).await);
    wait_state(&r, State::Idle).await;
    *r.tts.hold.lock().unwrap() = false;

    // 3) Gravação em andamento: a troca cancela o STT.
    message_of(set_mode(&r, Mode::Normal).await);
    call(&r, Request::Listen).await;
    assert_eq!(r.daemon.state(), State::Listening);
    message_of(set_mode(&r, Mode::Meeting).await);
    assert_eq!(*r.stt.cancelled.lock().unwrap(), 1);
    wait_state(&r, State::Idle).await;
    let esperado = ["meeting", "normal", "meeting", "normal", "meeting"];
    assert!(until(|| tap.modes() == esperado).await, "{:?}", tap.modes());
}

// --- T23 ------------------------------------------------------------------------------

#[tokio::test]
async fn meeting_bloqueia_tudo_menos_controle_e_parada() {
    let r = rig(Opts {
        agent: true,
        ..MODES
    });
    // Sanidade: fora da reunião a intent embutida e a do usuário executam.
    send_text(&r, "abrir terminal").await;
    wait_state(&r, State::Idle).await;
    send_text(&r, "abrir meu navegador").await;
    wait_state(&r, State::Idle).await;
    assert_eq!(ran(&r), 2);
    let falas = spoken(&r).len();
    assert!(falas >= 2);

    message_of(set_mode(&r, Mode::Meeting).await);
    for phrase in [
        "abrir terminal",
        "abrir meu navegador",
        "fechar janela",
        "ir para o workspace 3",
        "bloquear tela",
        "leia a tela",
        "Me explique como abrir o terminal e a diferença entre os shells",
    ] {
        send_text(&r, phrase).await;
        wait_state(&r, State::Idle).await;
    }
    assert_eq!(ran(&r), 2, "nenhuma execução em meeting");
    assert_eq!(dispatched(&r), 0);
    assert_eq!(model_calls(&r), 0, "o modelo não é chamado");
    assert_eq!(spoken(&r).len(), falas, "nada é falado");
    assert_eq!(r.daemon.mode(), Mode::Meeting);
}

// --- Correção 5: atalho de pesquisa não é alcançado fora do modo normal ----------------

#[tokio::test]
async fn meeting_e_notes_nao_alcancam_o_atalho_de_pesquisa() {
    let r = rig(Opts {
        modes: true,
        notes: true,
        agent: true,
    });
    message_of(set_mode(&r, Mode::Meeting).await);
    send_text(&r, "pesquisar kubernetes").await;
    wait_state(&r, State::Idle).await;
    assert_eq!(ran(&r), 0, "meeting não executa a pesquisa");
    assert_eq!(model_calls(&r), 0, "meeting não chama o modelo");

    message_of(set_mode(&r, Mode::Notes).await);
    send_text(&r, "pesquisar kubernetes").await;
    wait_state(&r, State::Idle).await;
    assert_eq!(ran(&r), 0, "notes não executa a pesquisa");
    assert_eq!(model_calls(&r), 0, "notes não chama o modelo");
}

// --- T24 ------------------------------------------------------------------------------

#[tokio::test]
async fn meeting_parar_de_ouvir_e_silencioso() {
    let r = rig(MODES);
    let tap = Tap::new(&r).await;
    message_of(set_mode(&r, Mode::Meeting).await);
    send_text(&r, "parar de ouvir").await;
    wait_state(&r, State::Idle).await;
    assert!(until(|| !tap.of_type("intent").is_empty()).await);
    assert_eq!(tap.of_type("intent")[0]["name"], "parar_de_ouvir");
    assert!(spoken(&r).is_empty(), "{:?}", spoken(&r));
    assert!(tap.of_type("reply").is_empty(), "{}", tap.all());
    assert_eq!(r.daemon.mode(), Mode::Meeting);
}

// --- T25 ------------------------------------------------------------------------------

#[tokio::test]
async fn sair_do_modo_reuniao_por_voz_volta_a_normal() {
    let r = rig(MODES);
    let tap = Tap::new(&r).await;
    message_of(set_mode(&r, Mode::Meeting).await);
    *r.stt.text.lock().unwrap() = "sair do modo reunião".into();
    call(&r, Request::Listen).await;
    call(&r, Request::Stop).await;
    assert!(until(|| r.daemon.mode() == Mode::Normal).await);
    assert!(
        until(|| spoken(&r) == ["Modo normal."]).await,
        "{:?}",
        spoken(&r)
    );
    wait_state(&r, State::Idle).await;
    assert_eq!(spoken(&r), ["Modo normal."]);
    assert!(
        until(|| tap.modes() == ["meeting", "normal"]).await,
        "{:?}",
        tap.modes()
    );
}

// --- T26 ------------------------------------------------------------------------------

#[tokio::test]
async fn user_intents_allowed_acompanha_o_modo() {
    let r = rig(Opts {
        notes: true,
        ..MODES
    });
    assert!(r.daemon.user_intents_allowed());
    for mode in [Mode::Meeting, Mode::Notes] {
        message_of(set_mode(&r, mode).await);
        assert_eq!(r.daemon.mode(), mode);
        assert!(!r.daemon.user_intents_allowed(), "{mode:?}");
        message_of(set_mode(&r, Mode::Normal).await);
        assert!(r.daemon.user_intents_allowed());
    }
}

// --- T27 ------------------------------------------------------------------------------

#[tokio::test]
async fn meeting_nao_emite_heard_nem_reply_com_o_texto_dito() {
    let r = rig(MODES);
    let tap = Tap::new(&r).await;
    // A frase de controle é visível; o resto da reunião não.
    send_text(&r, "modo reunião").await;
    wait_state(&r, State::Idle).await;
    assert!(until(|| r.daemon.mode() == Mode::Meeting).await);
    assert!(until(|| tap.all().contains("modo reunião")).await);

    send_text(&r, &format!("{SEGREDO} por texto")).await;
    wait_state(&r, State::Idle).await;
    *r.stt.text.lock().unwrap() = format!("{SEGREDO} por voz");
    call(&r, Request::Listen).await;
    call(&r, Request::Stop).await;
    wait_state(&r, State::Idle).await;
    send_text(&r, "parar de ouvir").await;
    wait_state(&r, State::Idle).await;
    assert!(until(|| tap.of_type("intent").len() == 2).await);

    assert!(!tap.all().contains(SEGREDO), "{}", tap.all());
    assert!(tap.of_type("reply").is_empty(), "{}", tap.all());
    assert!(spoken(&r).is_empty());
    let heard: Vec<String> = tap
        .of_type("heard")
        .iter()
        .map(|v| v["text"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(heard, ["modo reunião", "parar de ouvir"]);
}

// --- T31 ------------------------------------------------------------------------------

#[tokio::test]
async fn troca_de_modo_durante_a_pergunta_nao_cria_pedido() {
    let r = rig(MODES);
    let tap = Tap::new(&r).await;
    *r.tts.hold.lock().unwrap() = true;
    send_text(&r, "fechar janela").await;
    wait_state(&r, State::Speaking).await;
    assert!(until(|| spoken(&r) == [ASK_CLOSE]).await);

    // A pergunta ainda está sendo falada: o pedido não existe e não pode nascer.
    message_of(set_mode(&r, Mode::Meeting).await);
    assert!(until(|| *r.tts.interrupted.lock().unwrap() == 1).await);
    *r.tts.hold.lock().unwrap() = false;
    wait_state(&r, State::Idle).await;
    assert!(tap.of_type("confirm_request").is_empty(), "{}", tap.all());

    send_text(&r, "sim").await;
    wait_state(&r, State::Idle).await;
    assert_eq!(dispatched(&r), 0);
    assert!(tap.of_type("confirm_request").is_empty());
    assert!(matches!(
        call(
            &r,
            Request::Confirm {
                accept: true,
                id: None
            }
        )
        .await,
        Response::Error { .. }
    ));
}

// --- T32 ------------------------------------------------------------------------------

#[tokio::test]
async fn modos_desligados_preservam_o_comportamento_atual() {
    let r = rig(Opts {
        modes: false,
        ..MODES
    });
    let tap = Tap::new(&r).await;
    send_text(&r, "modo reunião").await;
    wait_state(&r, State::Idle).await;
    assert!(
        until(|| spoken(&r) == ["Você disse: modo reunião"]).await,
        "{:?}",
        spoken(&r)
    );
    assert_eq!(r.daemon.mode(), Mode::Normal);

    match set_mode(&r, Mode::Meeting).await {
        Response::Error { message } => {
            assert_eq!(
                message,
                "modos desligados; ative [modes] enabled = true no config.toml"
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(r.daemon.mode(), Mode::Normal);
    // Barreira: um evento posterior prova que o stream já entregou o que havia.
    send_text(&r, "olá").await;
    wait_state(&r, State::Idle).await;
    assert!(until(|| tap.of_type("reply").len() == 2).await);
    assert!(tap.of_type("mode").is_empty(), "{}", tap.all());
    assert!(tap.of_type("intent").is_empty(), "{}", tap.all());
}

// --- T33 ------------------------------------------------------------------------------

#[tokio::test]
async fn modo_repetido_nao_emite_segundo_evento() {
    let r = rig(MODES);
    let tap = Tap::new(&r).await;
    message_of(set_mode(&r, Mode::Meeting).await);
    message_of(set_mode(&r, Mode::Meeting).await);
    // Barreira: o evento seguinte vem depois de qualquer duplicata do primeiro.
    message_of(set_mode(&r, Mode::Normal).await);
    assert!(until(|| tap.modes().len() >= 2).await);
    assert_eq!(tap.modes(), ["meeting", "normal"]);
}

// --- T34 ------------------------------------------------------------------------------

#[tokio::test]
async fn get_mode_e_status_mostram_o_modo() {
    let r = rig(MODES);
    assert_eq!(message_of(call(&r, Request::Status).await), None);
    assert_eq!(
        message_of(call(&r, Request::GetMode).await).as_deref(),
        Some("modo: normal")
    );
    assert_eq!(
        message_of(set_mode(&r, Mode::Meeting).await).as_deref(),
        Some("modo: meeting")
    );
    assert_eq!(
        message_of(call(&r, Request::GetMode).await).as_deref(),
        Some("modo: meeting")
    );
    assert_eq!(
        message_of(call(&r, Request::Status).await).as_deref(),
        Some("modo: meeting")
    );
    message_of(set_mode(&r, Mode::Normal).await);
    assert_eq!(message_of(call(&r, Request::Status).await), None);
}

// --- T35 ------------------------------------------------------------------------------

/// Abre o stream de eventos e devolve o leitor de linhas.
async fn open_stream(
    r: &Rig,
) -> (
    tokio::io::Lines<tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>>,
    tokio::net::unix::OwnedWriteHalf,
) {
    use tokio::io::{AsyncWriteExt, BufReader};
    let s = tokio::net::UnixStream::connect(&r.sock).await.unwrap();
    let (rd, mut wr) = s.into_split();
    wr.write_all(b"{\"cmd\":\"events\"}\n").await.unwrap();
    (tokio::io::AsyncBufReadExt::lines(BufReader::new(rd)), wr)
}

#[tokio::test]
async fn evento_inicial_de_modo_so_com_modos_ligados() {
    let on = rig(MODES);
    let (mut lines, _keep) = open_stream(&on).await;
    let first = lines.next_line().await.unwrap().unwrap();
    assert!(first.contains("\"type\":\"state\""), "{first}");
    let second = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
        .await
        .expect("faltou o evento inicial de modo")
        .unwrap()
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&second).unwrap();
    assert_eq!(v, serde_json::json!({"type": "mode", "mode": "normal"}));

    let off = rig(Opts {
        modes: false,
        ..MODES
    });
    let (mut lines, _keep) = open_stream(&off).await;
    let first = lines.next_line().await.unwrap().unwrap();
    assert!(first.contains("\"type\":\"state\""), "{first}");
    let extra = tokio::time::timeout(Duration::from_millis(300), lines.next_line()).await;
    assert!(extra.is_err(), "não deveria vir mais nada: {extra:?}");
}

// --- T36 ------------------------------------------------------------------------------

#[tokio::test]
async fn reinicio_volta_a_normal() {
    let r = rig(Opts {
        notes: true,
        ..MODES
    });
    assert_eq!(r.daemon.mode(), Mode::Normal);
    message_of(set_mode(&r, Mode::Meeting).await);
    assert_eq!(r.daemon.mode(), Mode::Meeting);

    // Notas de uma sessão anterior não mudam o modo de um daemon novo.
    std::fs::create_dir_all(&r.notes_dir).unwrap();
    std::fs::write(r.notes_dir.join("2026-12-22.md"), "# Notas 2026-12-22\n").unwrap();
    let mut cfg = Config::default();
    cfg.modes.enabled = true;
    cfg.modes.notes.enabled = true;
    let novo = Daemon::new(
        cfg,
        Arc::new(FakeStt::default()),
        Arc::new(FakeTts::default()),
        Arc::new(FakeExec::default()),
    )
    .with_notes(Arc::new(Notes::new(r.notes_dir.clone())));
    assert_eq!(novo.mode(), Mode::Normal);
    assert!(novo.user_intents_allowed());
}

// --- Fase 5b: revisão ------------------------------------------------------------------

#[tokio::test]
async fn frase_de_controle_no_mesmo_modo_descarta_o_pendente() {
    let r = rig(MODES);
    let tap = Tap::new(&r).await;
    pedir_fechar(&r, &tap).await;
    send_text(&r, "modo normal").await;
    assert!(until(|| tap.statuses("close_window") == ["cancelled"]).await);
    wait_state(&r, State::Idle).await;
    send_text(&r, "sim").await;
    wait_state(&r, State::Idle).await;
    assert_eq!(dispatched(&r), 0, "o sim depois da frase não executa");
    assert!(tap.modes().is_empty(), "sem evento de modo repetido");
}

#[tokio::test]
async fn fala_em_andamento_nao_vaza_reply_depois_de_entrar_em_meeting() {
    let r = rig(MODES);
    let tap = Tap::new(&r).await;
    *r.tts.hold.lock().unwrap() = true;
    send_text(&r, "olá mundo").await;
    wait_state(&r, State::Speaking).await;
    assert!(until(|| spoken(&r).len() == 1).await);
    assert!(until(|| tap.of_type("reply").len() == 1).await);
    let replies = tap.of_type("reply").len();
    message_of(set_mode(&r, Mode::Meeting).await);
    *r.tts.hold.lock().unwrap() = false;
    wait_state(&r, State::Idle).await;
    // Novo pedido de fala em meeting: `say` é recusado e nada novo é dito ou emitido.
    assert!(matches!(
        call(&r, Request::Say { text: "oi".into() }).await,
        Response::Error { .. }
    ));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(spoken(&r).len(), 1);
    assert_eq!(tap.of_type("reply").len(), replies, "{}", tap.all());
}

/// O "sim" em voo não inicia tarefa se o modo mudar antes de `start_task`. Sem `bwrap`, uma
/// tentativa de iniciar termina em `failed`; recusada pelo modo/turno, em `cancelled`.
#[tokio::test]
async fn sim_em_voo_nao_inicia_tarefa_depois_de_trocar_para_meeting() {
    let r = rig_with(MODES, true);
    let tap = Tap::new(&r).await;
    for i in 0..60 {
        send_text(&r, "limpar o cache de testes").await;
        wait_state(&r, State::Confirming).await;
        let (_, sw) = tokio::join!(send_text(&r, "sim"), set_mode(&r, Mode::Meeting));
        message_of(sw);
        wait_state(&r, State::Idle).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Tudo que foi tentado antes do evento de modo é legítimo; depois dele, nada.
        let lines = tap.lines.lock().unwrap().clone();
        let mut in_meeting = false;
        for l in &lines {
            let v: serde_json::Value = serde_json::from_str(l).unwrap_or_default();
            if v["type"] == "mode" && v["mode"] == "meeting" {
                in_meeting = true;
            }
            let attempt = v["type"] == "action"
                && v["name"] == "run_task:limpar_cache"
                && (v["status"] == "failed" || v["status"] == "started");
            assert!(
                !(in_meeting && attempt),
                "rodada {i}: tarefa tentada em meeting\n{l}"
            );
        }
        message_of(set_mode(&r, Mode::Normal).await);
        tap.lines.lock().unwrap().clear();
        wait_state(&r, State::Idle).await;
    }
}

// T19 (CA12, D4): `Reload` é recusado em reunião e em notas, e volta a valer em normal.
#[tokio::test]
async fn t19_reload_recusado_em_reuniao_e_notas() {
    let r = rig(Opts {
        notes: true,
        ..MODES
    });
    for mode in [Mode::Meeting, Mode::Notes] {
        message_of(set_mode(&r, mode).await);
        assert_eq!(r.daemon.mode(), mode);
        match call(&r, Request::Reload).await {
            Response::Error { message } => assert_eq!(
                message,
                "não dá para recarregar em modo reunião ou notas"
            ),
            other => panic!("Reload em {mode:?} deveria falhar: {other:?}"),
        }
        assert!(!r.daemon.reload_requested(), "{mode:?}");
        message_of(set_mode(&r, Mode::Normal).await);
        match call(&r, Request::Reload).await {
            Response::Ok { message, .. } => assert_eq!(message.as_deref(), Some("recarregando")),
            other => panic!("Reload em normal deveria ser aceito: {other:?}"),
        }
        assert!(r.daemon.reload_requested());
        r.daemon.clear_reload();
    }
}
