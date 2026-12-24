//! Fase 7: níveis de autonomia (dry-run e guide) pelo socket.
//! Voz, fala, desktop, tela, tarefas e modelo são falsos; nada executa de verdade.

use std::collections::{BTreeMap, VecDeque};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use omasky_brain::agents::AgentsFile;
use omasky_brain::providers::{
    ChatRequest, ChatResponse, LlmProvider, ProviderError, ProvidersFile, ToolCall, ToolDef,
};
use omasky_brain::runner::{Runner, ToolEffect, ToolHost};
use omasky_core::client;
use omasky_core::config::Config;
use omasky_core::daemon::{Daemon, bind_socket};
use omasky_core::protocol::{Request, Response};
use omasky_core::state::{Mode, State};
use omasky_core::task_service::TaskService;
use omasky_core::tasks::TaskSet;
use omasky_core::vision::ScreenGrant;
use omasky_ears::{EarsError, Stt};
use omasky_hands::hypr::{Desktop, HyprCmd};
use omasky_hands::sandbox::{Bins, SandboxCtx};
use omasky_hands::screen::{
    CaptureRoute, Screen, ScreenTarget as HandsScreenTarget, WorkspaceMode, WorkspaceProbe,
    WorkspaceRead,
};
use omasky_hands::taskrun::TaskRunner;
use omasky_hands::{Executor, HandsError};
use omasky_intents::{Action, Intent, Intents, Lang};
use omasky_mouth::{MouthError, Tts};
use tokio_util::sync::CancellationToken;

const ASK_CLOSE: &str = "Fechar a janela ativa? Diga sim ou não.";
const SEGREDO: &str = "SEGREDO_XYZ";
const TASKS_TOML: &str = r#"
[[tasks]]
id = "limpar_cache"
description = "limpa o cache de teste"
argv = ["/usr/bin/true"]
say = ["limpar o cache de testes"]
"#;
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
allowed_tools = ["focus_workspace", "close_active_window", "read_screen", "read_workspace", "run_task"]

[agents.vision]
provider = "fake"
allowed_tools = ["read_screen", "read_workspace"]
"#;

// --- falsos ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeStt {
    text: Mutex<String>,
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
        Ok(())
    }
}

#[derive(Default)]
struct FakeTts {
    spoken: Mutex<Vec<String>>,
    hold: Mutex<bool>,
}

#[async_trait]
impl Tts for FakeTts {
    async fn speak(&self, text: &str, token: &CancellationToken) -> Result<(), MouthError> {
        self.spoken.lock().unwrap().push(text.to_string());
        if *self.hold.lock().unwrap() {
            token.cancelled().await;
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
        _detach: bool,
        _token: &CancellationToken,
    ) -> Result<(), HandsError> {
        self.ran.lock().unwrap().push(argv.to_vec());
        Ok(())
    }
}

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

#[derive(Default)]
struct FakeScreen {
    reads: AtomicUsize,
    workspace_reads: AtomicUsize,
    probes: AtomicUsize,
}

impl FakeScreen {
    fn captures(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
            + self.workspace_reads.load(Ordering::SeqCst)
            + self.probes.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Screen for FakeScreen {
    async fn read(
        &self,
        _target: HandsScreenTarget,
        _token: &CancellationToken,
    ) -> Result<String, HandsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok("texto da tela".into())
    }

    async fn read_workspace(
        &self,
        _ws: u8,
        _mode: WorkspaceMode,
        _route: CaptureRoute,
        _token: &CancellationToken,
    ) -> Result<WorkspaceRead, HandsError> {
        self.workspace_reads.fetch_add(1, Ordering::SeqCst);
        Ok(WorkspaceRead {
            text: "workspace 2: janelas: 1".into(),
            images: vec![],
        })
    }

    async fn probe_workspace(
        &self,
        _ws: u8,
        _token: &CancellationToken,
    ) -> Result<WorkspaceProbe, HandsError> {
        self.probes.fetch_add(1, Ordering::SeqCst);
        Ok(WorkspaceProbe {
            windows: 1,
            readable: 1,
            visible: true,
        })
    }
}

#[derive(Default)]
struct FakeLlm {
    entered: Mutex<u32>,
    replies: Mutex<VecDeque<Result<ChatResponse, String>>>,
}

impl FakeLlm {
    fn with(replies: Vec<ChatResponse>) -> Arc<Self> {
        Arc::new(Self {
            entered: Mutex::new(0),
            replies: Mutex::new(replies.into_iter().map(Ok).collect()),
        })
    }
}

fn response(text: &str, calls: Vec<ToolCall>) -> ChatResponse {
    ChatResponse {
        text: text.into(),
        tool_calls: calls,
        model: "m".into(),
        input_tokens: None,
        output_tokens: None,
    }
}

fn call_of(id: &str, name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        arguments,
    }
}

#[async_trait]
impl LlmProvider for FakeLlm {
    async fn chat(
        &self,
        _req: &ChatRequest,
        _token: &CancellationToken,
    ) -> Result<ChatResponse, ProviderError> {
        *self.entered.lock().unwrap() += 1;
        let next = self.replies.lock().unwrap().pop_front();
        match next {
            Some(Ok(r)) => Ok(r),
            Some(Err(m)) => Err(ProviderError::BadResponse(m)),
            None => Ok(response("OK", vec![])),
        }
    }
    async fn models(&self, _token: &CancellationToken) -> Result<Vec<String>, ProviderError> {
        Ok(vec![])
    }
}

#[derive(Default)]
struct FakeHost {
    executed: Mutex<Vec<String>>,
}

#[async_trait]
impl ToolHost for FakeHost {
    fn tool_defs(&self, allowed: &[String]) -> Vec<ToolDef> {
        allowed
            .iter()
            .map(|n| ToolDef {
                name: n.clone(),
                description: "d".into(),
                schema: serde_json::json!({"type": "object"}),
            })
            .collect()
    }

    fn authorize(
        &self,
        _agent: &str,
        allowed: &[String],
        tool: &str,
        _args: &serde_json::Value,
    ) -> Result<ToolEffect, String> {
        if !allowed.iter().any(|a| a == tool) {
            return Err("fora da lista".into());
        }
        Ok(match tool {
            "focus_workspace" => ToolEffect::Write,
            "close_active_window" => ToolEffect::Dangerous,
            _ => ToolEffect::Read,
        })
    }

    async fn execute(
        &self,
        tool: &str,
        _args: &serde_json::Value,
        _token: &CancellationToken,
    ) -> Result<String, String> {
        self.executed.lock().unwrap().push(tool.to_string());
        Ok("ok".into())
    }
}

// --- rig ------------------------------------------------------------------------------

struct Opts {
    autonomy: &'static str,
    replies: Vec<ChatResponse>,
    extra_intents: Vec<Intent>,
    ttl: Option<Duration>,
    runner: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            autonomy: "confirm",
            replies: vec![],
            extra_intents: vec![],
            ttl: None,
            runner: true,
        }
    }
}

fn fake_bin(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path
}

struct Rig {
    sock: PathBuf,
    dir: PathBuf,
    tts: Arc<FakeTts>,
    exec: Arc<FakeExec>,
    desk: Arc<FakeDesktop>,
    screen: Arc<FakeScreen>,
    svc: Arc<TaskService>,
    llm: Arc<FakeLlm>,
    host: Arc<FakeHost>,
    daemon: Arc<Daemon>,
    _tmp: tempfile::TempDir,
}

fn rig(o: Opts) -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let sock = dir.join("run/omasky.sock");
    let ctx = SandboxCtx {
        config_dir: home.join(".config/omasky"),
        state_dir: home.join(".local/state/omasky"),
        home: home.clone(),
        runtime_dir: home.join("run"),
        daemon_pid: 4242,
    };

    let tasks_toml = dir.join("tasks.toml");
    std::fs::write(&tasks_toml, TASKS_TOML).unwrap();
    std::fs::set_permissions(&tasks_toml, std::fs::Permissions::from_mode(0o600)).unwrap();
    let load = TaskSet::load(&tasks_toml, &ctx);
    assert!(load.problems.is_empty(), "{:?}", load.problems);
    let set = Arc::new(load.set);

    let prlimit = fake_bin(
        &dir,
        "prlimit",
        "while [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec \"$@\"",
    );
    let bwrap = fake_bin(
        &dir,
        "bwrap",
        &format!("printf '%s\\n' \"$*\" >> {}/launches", dir.display()),
    );
    let task_runner = Arc::new(TaskRunner {
        bins: Bins { bwrap, prlimit },
        log_dir: dir.join("logs/tasks"),
    });

    let mut user = set.intents();
    user.extend(o.extra_intents);
    let (intents, problems) = Intents::with_user(user);
    assert!(problems.is_empty(), "{problems:?}");

    let stt = Arc::new(FakeStt::default());
    let tts = Arc::new(FakeTts::default());
    let exec = Arc::new(FakeExec::default());
    let desk = Arc::new(FakeDesktop::default());
    let screen = Arc::new(FakeScreen::default());
    let llm = FakeLlm::with(o.replies);
    let host = Arc::new(FakeHost::default());
    let grant = ScreenGrant::new();

    let mut cfg = Config::default();
    cfg.autonomy.mode = o.autonomy.to_string();
    let mut daemon = Daemon::new(cfg, stt, tts.clone(), exec.clone())
        .with_intents(intents)
        .with_desktop(desk.clone())
        .with_vision(grant)
        .with_workspace(screen.clone(), false);
    if let Some(ttl) = o.ttl {
        daemon = daemon.with_confirm_ttl(ttl);
    }
    let svc = Arc::new(TaskService::new(
        set.clone(),
        Some(task_runner),
        ctx,
        daemon.shutdown_token(),
    ));
    daemon = daemon.with_tasks(svc.clone(), set);
    let clients: BTreeMap<String, Arc<dyn LlmProvider>> =
        [("fake".to_string(), llm.clone() as Arc<dyn LlmProvider>)].into();
    if o.runner {
        daemon = daemon.with_runner(Arc::new(Runner::new(
            toml::from_str::<AgentsFile>(AGENTS).unwrap(),
            toml::from_str::<ProvidersFile>(PROVIDERS).unwrap(),
            clients,
            host.clone(),
        )));
    }
    let daemon = Arc::new(daemon);
    let (listener, uid) = bind_socket(&sock).unwrap();
    tokio::spawn(daemon.clone().serve(listener, uid));
    Rig {
        sock,
        dir,
        tts,
        exec,
        desk,
        screen,
        svc,
        llm,
        host,
        daemon,
        _tmp: tmp,
    }
}

async fn call(r: &Rig, req: Request) -> Response {
    client::request(&r.sock, &req).await.unwrap()
}

async fn send_text(r: &Rig, text: &str) -> Response {
    call(r, Request::Send { text: text.into() }).await
}

fn message_of(resp: Response) -> Option<String> {
    match resp {
        Response::Ok { message, .. } => message,
        other => panic!("esperava Ok, veio {other:?}"),
    }
}

async fn get_autonomy(r: &Rig) -> String {
    message_of(call(r, Request::GetAutonomy).await).expect("GetAutonomy sem mensagem")
}

async fn until(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..250 {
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

fn host_executed(r: &Rig) -> usize {
    r.host.executed.lock().unwrap().len()
}

fn launches(r: &Rig) -> Vec<String> {
    std::fs::read_to_string(r.dir.join("launches"))
        .map(|s| s.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

struct Tap {
    lines: Arc<Mutex<Vec<String>>>,
}

impl Tap {
    async fn new(r: &Rig) -> Self {
        let (mut lines, wr) = open_stream(r).await;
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

    fn labels(&self) -> Vec<String> {
        self.of_type("step")
            .iter()
            .map(|v| v["label"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    fn replies(&self) -> Vec<String> {
        self.of_type("reply")
            .iter()
            .map(|v| v["text"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    fn autonomies(&self) -> Vec<String> {
        self.of_type("autonomy")
            .iter()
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

async fn send_wait(r: &Rig, tap: &Tap, text: &str) {
    let before = tap.of_type("state").len();
    match send_text(r, text).await {
        Response::Ok { .. } => {}
        other => panic!("send({text:?}) falhou: {other:?}"),
    }
    let ok = until(|| {
        r.daemon.state() == State::Idle
            && tap.of_type("state").len() > before
            && tap
                .of_type("state")
                .last()
                .is_some_and(|v| v["state"] == "idle")
    })
    .await;
    assert!(
        ok,
        "turno não terminou em idle para {text:?}: estado {:?}, eventos:\n{}",
        r.daemon.state(),
        tap.all()
    );
}

async fn pedir_fechar(r: &Rig, tap: &Tap) {
    let before = tap.of_type("confirm_request").len();
    send_text(r, "fechar janela").await;
    wait_state(r, State::Confirming).await;
    assert!(until(|| tap.of_type("confirm_request").len() > before).await);
}

async fn open_stream(
    r: &Rig,
) -> (
    tokio::io::Lines<tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>>,
    tokio::net::unix::OwnedWriteHalf,
) {
    use tokio::io::{AsyncWriteExt, BufReader};
    let s = connect_std_nonblocking(r);
    let (rd, mut wr) = s.into_split();
    wr.write_all(b"{\"cmd\":\"events\"}\n").await.unwrap();
    (tokio::io::AsyncBufReadExt::lines(BufReader::new(rd)), wr)
}

fn connect_std_nonblocking(r: &Rig) -> tokio::net::UnixStream {
    let std = std::os::unix::net::UnixStream::connect(&r.sock).unwrap();
    std.set_nonblocking(true).unwrap();
    tokio::net::UnixStream::from_std(std).unwrap()
}

// --- T8 / CA7 -------------------------------------------------------------------------

#[tokio::test]
async fn dry_run_abrir_terminal_planeja_sem_executar() {
    let r = rig(Opts {
        autonomy: "dry-run",
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    send_wait(&r, &tap, "abrir terminal").await;

    assert_eq!(ran(&r), 0, "exec não pode rodar em dry-run");
    assert_eq!(dispatched(&r), 0);
    assert!(tap.of_type("confirm_request").is_empty(), "{}", tap.all());
    assert_eq!(spoken(&r), ["Simulacao: executando um comando."]);
    let labels = tap.labels();
    assert_eq!(labels.len(), 1, "{labels:?}");
    assert!(labels[0].starts_with("simulacao:"), "{labels:?}");
    assert_eq!(labels[0], "simulacao: executando um comando");
    assert_eq!(
        tap.replies(),
        ["Simulacao: executando um comando."],
        "{}",
        tap.all()
    );
    assert_eq!(r.daemon.state(), State::Idle);
}

#[tokio::test]
async fn dry_run_intent_negada_pela_politica_da_erro_como_sempre() {
    let extra = vec![Intent::user(
        "apagar_tudo",
        Action::Exec {
            argv: vec!["/bin/rm".into(), "-rf".into()],
            detach: false,
        },
        Lang::PtBr,
        &["apagar tudo"],
        Some("Apagado."),
    )];
    let r = rig(Opts {
        autonomy: "dry-run",
        extra_intents: extra,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    send_wait(&r, &tap, "apagar tudo").await;

    assert_eq!(ran(&r), 0, "exec não pode rodar");
    assert!(
        tap.labels().is_empty(),
        "não pode virar plano: {}",
        tap.all()
    );
    assert!(spoken(&r).is_empty(), "fala inesperada: {:?}", spoken(&r));
    assert!(
        tap.of_type("action")
            .iter()
            .all(|v| v["status"] != "planned"),
        "deny não pode virar action planned: {}",
        tap.all()
    );
    let errors = tap.of_type("error");
    assert_eq!(errors.len(), 1, "{}", tap.all());
    assert!(
        errors[0]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("comando fora da lista permitida"),
        "{errors:?}"
    );
}

// --- T8 / CA8 / CA10 ------------------------------------------------------------------

async fn caminhos_locais_bloqueados(
    autonomy: &'static str,
    step_prefix: &str,
    spoken_prefix: &str,
) {
    let r = rig(Opts {
        autonomy,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;

    for phrase in [
        "ir para workspace 3",
        "fechar janela",
        "leia a tela",
        "analisa workspace 2",
        "limpar o cache de testes",
    ] {
        let steps_before = tap.labels().len();
        let spoken_before = spoken(&r).len();
        send_wait(&r, &tap, phrase).await;
        assert_eq!(ran(&r), 0, "{phrase}: exec rodou");
        assert_eq!(dispatched(&r), 0, "{phrase}: desktop despachou");
        assert_eq!(
            r.screen.captures(),
            0,
            "{phrase}: houve captura ou sondagem"
        );
        assert_eq!(model_calls(&r), 0, "{phrase}: modelo foi chamado");
        assert!(launches(&r).is_empty(), "{phrase}: tarefa iniciou");
        assert_eq!(r.svc.running(), 0, "{phrase}: tarefa rodando");
        assert!(
            tap.of_type("confirm_request").is_empty(),
            "{phrase}: pediu confirmação\n{}",
            tap.all()
        );
        assert_eq!(r.daemon.state(), State::Idle, "{phrase}");
        let new_steps: Vec<String> = tap.labels().into_iter().skip(steps_before).collect();
        assert!(!new_steps.is_empty(), "{phrase}: sem passo: {}", tap.all());
        for label in &new_steps {
            assert!(
                label.starts_with(step_prefix),
                "{phrase}: rótulo sem prefixo {step_prefix:?}: {label:?}"
            );
        }
        let new_spoken: Vec<String> = spoken(&r).into_iter().skip(spoken_before).collect();
        assert!(!new_spoken.is_empty(), "{phrase}: sem fala");
        for line in &new_spoken {
            assert!(
                line.starts_with(spoken_prefix),
                "{phrase}: fala sem prefixo {spoken_prefix:?}: {line:?}"
            );
        }
    }
    assert!(
        tap.of_type("action")
            .iter()
            .all(|v| v["status"] == "planned"),
        "ação local fora de confirm deve ser apenas planejada:\n{}",
        tap.all()
    );
    assert_eq!(
        spoken(&r).len(),
        5,
        "uma fala fixa por passo: {:?}",
        spoken(&r)
    );
}

#[tokio::test]
async fn dry_run_caminhos_locais_nao_executam() {
    caminhos_locais_bloqueados("dry-run", "simulacao:", "Simulacao: ").await;
}

#[tokio::test]
async fn guide_caminhos_locais_nao_executam() {
    caminhos_locais_bloqueados("guide", "guia:", "Faca voce mesmo: ").await;
}

// --- T8 / CA9 -------------------------------------------------------------------------

async fn agente_planeja(autonomy: &'static str, step_prefix: &str) {
    let r = rig(Opts {
        autonomy,
        replies: vec![
            response(
                "",
                vec![
                    call_of("a", "focus_workspace", serde_json::json!({"workspace": 3})),
                    call_of("b", "close_active_window", serde_json::json!({})),
                ],
            ),
            response("Pronto.", vec![]),
        ],
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    send_wait(&r, &tap, "organize as janelas").await;

    assert_eq!(host_executed(&r), 0, "host executou ferramenta no seco");
    assert_eq!(dispatched(&r), 0);
    assert_eq!(ran(&r), 0);
    assert!(tap.of_type("confirm_request").is_empty(), "{}", tap.all());
    assert_eq!(r.daemon.state(), State::Idle);

    let labels = tap.labels();
    let planejados: Vec<&String> = labels
        .iter()
        .filter(|l| l.starts_with(step_prefix))
        .collect();
    assert_eq!(planejados.len(), 2, "{labels:?}\n{}", tap.all());

    let actions = tap.of_type("action");
    let planned: Vec<&serde_json::Value> = actions
        .iter()
        .filter(|v| v["status"] == "planned")
        .collect();
    assert_eq!(planned.len(), 2, "{actions:?}");
    let names: Vec<&str> = planned
        .iter()
        .map(|v| v["name"].as_str().unwrap_or_default())
        .collect();
    assert!(names.contains(&"focus_workspace"), "{names:?}");
    assert!(names.contains(&"close_active_window"), "{names:?}");
    let risk_of = |name: &str| {
        planned
            .iter()
            .find(|v| v["name"] == name)
            .and_then(|v| v["risk"].as_str())
    };
    assert_eq!(risk_of("focus_workspace"), Some("write"), "{planned:?}");
    assert_eq!(
        risk_of("close_active_window"),
        Some("dangerous"),
        "{planned:?}"
    );
    assert!(
        actions.iter().all(|v| v["status"] != "executed"),
        "{actions:?}"
    );
}

#[tokio::test]
async fn dry_run_agente_planeja_write_e_dangerous_sem_executar() {
    agente_planeja("dry-run", "simulacao:").await;
}

#[tokio::test]
async fn guide_agente_planeja_write_e_dangerous_sem_executar() {
    agente_planeja("guide", "guia:").await;
}

// --- T9 / CA11 / CA12 / CA15 ----------------------------------------------------------

#[tokio::test]
async fn voz_troca_autonomia_e_get_autonomy() {
    let r = rig(Opts::default());
    let tap = Tap::new(&r).await;
    assert_eq!(get_autonomy(&r).await, "autonomia: confirm");

    send_wait(&r, &tap, "modo simulacao").await;
    assert_eq!(get_autonomy(&r).await, "autonomia: dry-run");
    assert!(
        until(|| tap.autonomies() == ["dry-run"]).await,
        "{:?}",
        tap.autonomies()
    );
    assert_eq!(
        spoken(&r).last().map(String::as_str),
        Some("Modo simulacao ativado.")
    );
    assert_eq!(model_calls(&r), 0, "frase de autonomia não vai ao agente");

    send_wait(&r, &tap, "modo guia").await;
    assert_eq!(get_autonomy(&r).await, "autonomia: guide");
    assert!(
        until(|| tap.autonomies() == ["dry-run", "guide"]).await,
        "{:?}",
        tap.autonomies()
    );
    assert_eq!(
        spoken(&r).last().map(String::as_str),
        Some("Modo guia ativado.")
    );

    send_wait(&r, &tap, "modo confirmar").await;
    assert_eq!(get_autonomy(&r).await, "autonomia: confirm");
    assert_eq!(
        spoken(&r).last().map(String::as_str),
        Some("Modo confirmar ativado.")
    );
    assert_eq!(model_calls(&r), 0);
    assert_eq!(r.daemon.mode(), Mode::Normal);
}

#[tokio::test]
async fn troca_de_autonomia_descarta_pendente_e_sim_tardio_nao_executa() {
    let r = rig(Opts {
        ttl: Some(Duration::from_millis(300)),
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    pedir_fechar(&r, &tap).await;
    assert_eq!(spoken(&r), [ASK_CLOSE]);

    send_wait(&r, &tap, "modo guia").await;
    assert_eq!(get_autonomy(&r).await, "autonomia: guide");
    assert!(
        until(|| tap.statuses("close_window") == ["cancelled"]).await,
        "{}",
        tap.all()
    );
    assert!(
        until(|| tap.autonomies().iter().any(|m| m == "guide")).await,
        "{}",
        tap.all()
    );
    assert_eq!(dispatched(&r), 0, "troca não executa o pendente");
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

    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(tap.statuses("close_window"), ["cancelled"]);

    send_wait(&r, &tap, "sim").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(dispatched(&r), 0, "o sim tardio não executa");
    assert_eq!(model_calls(&r), 1, "só o modelo é chamado; nada executa");
    assert_eq!(tap.statuses("close_window"), ["cancelled"]);
    assert_eq!(tap.of_type("confirm_request").len(), 1, "{}", tap.all());
    assert_eq!(r.daemon.state(), State::Idle);
}

#[tokio::test]
async fn stream_dry_run_comeca_com_autonomy() {
    let r = rig(Opts {
        autonomy: "dry-run",
        ..Opts::default()
    });
    let (mut lines, _keep) = open_stream(&r).await;
    let first = lines.next_line().await.unwrap().unwrap();
    assert!(first.contains("\"type\":\"state\""), "{first}");
    let second = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
        .await
        .expect("faltou evento inicial de autonomia")
        .unwrap()
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&second).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"type": "autonomy", "mode": "dry-run"}),
        "{second}"
    );
}

#[tokio::test]
async fn stream_confirm_nao_emite_autonomy_inicial() {
    let r = rig(Opts::default());
    let (mut lines, _keep) = open_stream(&r).await;
    let first = lines.next_line().await.unwrap().unwrap();
    assert!(first.contains("\"type\":\"state\""), "{first}");
    let extra = tokio::time::timeout(Duration::from_millis(250), lines.next_line()).await;
    assert!(
        extra.is_err(),
        "confirm não deveria emitir autonomia inicial: {extra:?}"
    );

    send_text(&r, "modo simulacao").await;
    let mut found = None;
    for _ in 0..20 {
        match tokio::time::timeout(Duration::from_secs(2), lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                if v["type"] == "autonomy" {
                    found = Some(v);
                    break;
                }
            }
            _ => break,
        }
    }
    assert_eq!(
        found,
        Some(serde_json::json!({"type": "autonomy", "mode": "dry-run"}))
    );
}

// --- T10 / CA13 -----------------------------------------------------------------------

async fn task_run_recusado(autonomy: &'static str) {
    let r = rig(Opts {
        autonomy,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    let resp = call(
        &r,
        Request::TaskRun {
            id: "limpar_cache".into(),
            params: BTreeMap::new(),
            confirmed_network: false,
            expect_network: false,
        },
    )
    .await;
    match resp {
        Response::Error { message } => assert!(
            message.contains("tarefas indisponiveis neste modo"),
            "{message}"
        ),
        other => panic!("esperava erro, veio {other:?}"),
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(launches(&r).is_empty(), "tarefa iniciou");
    assert_eq!(r.svc.running(), 0);
    assert!(
        tap.of_type("action").iter().all(|v| !v["name"]
            .as_str()
            .unwrap_or_default()
            .starts_with("run_task:")),
        "{}",
        tap.all()
    );
    assert_eq!(get_autonomy(&r).await, format!("autonomia: {}", autonomy));
}

#[tokio::test]
async fn task_run_recusado_em_dry_run() {
    task_run_recusado("dry-run").await;
}

#[tokio::test]
async fn task_run_recusado_em_guide() {
    task_run_recusado("guide").await;
}

// --- T13 / CA17 -----------------------------------------------------------------------

async fn eco_sem_runner_nao_vaza_segredo(autonomy: &'static str, with_runner: bool) {
    let phrase = format!("conversa qualquer {SEGREDO}");
    let r = rig(Opts {
        autonomy,
        runner: with_runner,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    send_wait(&r, &tap, &phrase).await;

    assert_eq!(ran(&r), 0, "{autonomy}/{with_runner}: exec rodou");
    assert_eq!(
        dispatched(&r),
        0,
        "{autonomy}/{with_runner}: desktop despachou"
    );
    assert!(
        !tap.all().contains(SEGREDO),
        "{autonomy}/{with_runner}: segredo vazou nos eventos:\n{}",
        tap.all()
    );
    for kind in ["reply", "step", "action"] {
        for v in tap.of_type(kind) {
            assert!(
                !v.to_string().contains(SEGREDO),
                "{autonomy}/{with_runner}: segredo no {kind}: {v}"
            );
        }
    }
    assert!(
        !spoken(&r).iter().any(|s| s.contains(SEGREDO)),
        "{autonomy}/{with_runner}: segredo na fala: {:?}",
        spoken(&r)
    );
}

#[tokio::test]
async fn dry_run_sem_runner_eco_nao_vaza_segredo() {
    eco_sem_runner_nao_vaza_segredo("dry-run", false).await;
}

#[tokio::test]
async fn guide_sem_runner_eco_nao_vaza_segredo() {
    eco_sem_runner_nao_vaza_segredo("guide", false).await;
}

#[tokio::test]
async fn dry_run_com_runner_eco_nao_vaza_segredo() {
    eco_sem_runner_nao_vaza_segredo("dry-run", true).await;
}

#[tokio::test]
async fn guide_com_runner_eco_nao_vaza_segredo() {
    eco_sem_runner_nao_vaza_segredo("guide", true).await;
}

#[tokio::test]
async fn dry_run_nao_vaza_segredo_em_eventos_nem_fala() {
    let phrase = format!("abrir terminal {SEGREDO}");
    let extra = vec![Intent::user(
        "meu_segredo",
        Action::Exec {
            argv: vec!["omarchy".into(), "launch".into(), "terminal".into()],
            detach: false,
        },
        Lang::PtBr,
        &[phrase.as_str()],
        Some(SEGREDO),
    )];
    let r = rig(Opts {
        autonomy: "dry-run",
        extra_intents: extra,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    send_wait(&r, &tap, &phrase).await;

    assert_eq!(ran(&r), 0, "exec não pode rodar");
    let labels = tap.labels();
    assert_eq!(labels.len(), 1, "{labels:?}");
    assert!(labels[0].starts_with("simulacao:"), "{labels:?}");
    assert_eq!(spoken(&r), ["Simulacao: executando um comando."]);
    assert!(
        !tap.all().contains(SEGREDO),
        "segredo vazou nos eventos:\n{}",
        tap.all()
    );
    assert!(
        !spoken(&r).iter().any(|s| s.contains(SEGREDO)),
        "segredo vazou na fala: {:?}",
        spoken(&r)
    );
}
