//! Fase 4g, tarefa 4: passos (`step`) e host do overlay no daemon (T29 a T36, T40 a T42).
//! Voz, fala, desktop, leitor, modelo e o `qs` são falsos; nenhum teste usa o binário externo
//! do Claude, a rede nem o desktop do usuário.

use std::collections::{BTreeMap, VecDeque};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use omasky_brain::agents::AgentsFile;
use omasky_brain::providers::{
    ChatRequest, ChatResponse, LlmProvider, ProviderError, ProvidersFile, ToolCall,
};
use omasky_brain::runner::Runner;
use omasky_core::client;
use omasky_core::config::Config;
use omasky_core::daemon::{Daemon, bind_socket};
use omasky_core::host::DesktopHost;
use omasky_core::notes::Notes;
use omasky_core::overlay::{
    OverlayError, OverlayHost, OverlayLauncher, OverlayProcess, QsLauncher, Running,
};
use omasky_core::protocol::{Request, Response};
use omasky_core::state::{Mode, State};
use omasky_core::task_service::TaskService;
use omasky_core::tasks::TaskSet;
use omasky_core::vision::ScreenGrant;
use omasky_ears::{EarsError, Stt};
use omasky_hands::discovery::Discovery;
use omasky_hands::hypr::{Desktop, HyprCmd};
use omasky_hands::sandbox::SandboxCtx;
use omasky_hands::screen::{Screen, ScreenTarget, WorkspaceMode, WorkspaceProbe, WorkspaceRead};
use omasky_hands::tools::ReadTools;
use omasky_hands::{Executor, HandsError};
use omasky_intents::{Action, Intent, Intents, Lang};
use omasky_mouth::{MouthError, Tts};
use omasky_policy::registry::Registry;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

struct AllowGuard;

#[async_trait]
impl omasky_hands::guard::ScreenGuard for AllowGuard {
    async fn check(
        &self,
        _token: &CancellationToken,
    ) -> Result<(), omasky_hands::guard::ScreenBlocked> {
        Ok(())
    }
}

const OFF_TEXT: &str = "overlay desligado; ative [overlay] enabled = true no config.toml";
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
const AGENTS_VISION: &str = r#"
[agents.orchestrator]
provider = "fake"
allowed_tools = ["delegate_agent"]

[agents.vision]
provider = "fake"
allowed_tools = ["read_workspace"]
"#;
/// O orchestrator usa direto uma leitura (sensível) e uma ação de desktop.
const AGENTS_DOIS_PASSOS: &str = r#"
[agents.orchestrator]
provider = "fake"
allowed_tools = ["read_workspace", "focus_workspace"]
"#;
const ENV_ALLOWED: [&str; 11] = [
    "HOME",
    "PATH",
    "XDG_RUNTIME_DIR",
    "WAYLAND_DISPLAY",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "LANG",
    "OMASKY_OVERLAY_BIN",
    "OMASKY_OVERLAY_LANG",
];

// --- falsos de voz e execução -----------------------------------------------------------

#[derive(Default)]
struct FakeStt;

#[async_trait]
impl Stt for FakeStt {
    async fn start(&self) -> Result<u64, EarsError> {
        Ok(1)
    }
    async fn finish(&self, _s: u64, _t: &CancellationToken) -> Result<String, EarsError> {
        Ok(String::new())
    }
    async fn cancel(&self) -> Result<(), EarsError> {
        Ok(())
    }
}

#[derive(Default)]
struct FakeTts;

#[async_trait]
impl Tts for FakeTts {
    async fn speak(&self, _text: &str, _token: &CancellationToken) -> Result<(), MouthError> {
        Ok(())
    }
}

#[derive(Default)]
struct FakeExec;

#[async_trait]
impl Executor for FakeExec {
    async fn run(
        &self,
        _argv: &[String],
        _d: bool,
        _t: &CancellationToken,
    ) -> Result<(), HandsError> {
        Ok(())
    }
}

#[derive(Default)]
struct FakeDesktop;

#[async_trait]
impl Desktop for FakeDesktop {
    async fn dispatch(&self, _cmd: &HyprCmd, _token: &CancellationToken) -> Result<(), HandsError> {
        Ok(())
    }
}

/// Leitor de workspace falso: um workspace visível e legível, com um texto "lido" fixo.
struct FakeScreen;

#[async_trait]
impl Screen for FakeScreen {
    async fn read(
        &self,
        _target: ScreenTarget,
        _token: &CancellationToken,
    ) -> Result<String, HandsError> {
        Err(HandsError::Unavailable("não usado".into()))
    }

    async fn read_workspace(
        &self,
        _ws: u8,
        _mode: WorkspaceMode,
        _route: omasky_hands::screen::CaptureRoute,
        _token: &CancellationToken,
    ) -> Result<WorkspaceRead, HandsError> {
        Ok(WorkspaceRead {
            text: "OCR-SECRETO".into(),
            images: vec![],
        })
    }

    async fn probe_workspace(
        &self,
        _ws: u8,
        _token: &CancellationToken,
    ) -> Result<WorkspaceProbe, HandsError> {
        Ok(WorkspaceProbe {
            windows: 1,
            readable: 1,
            visible: true,
        })
    }
}

/// Modelo roteirizado: devolve as respostas em ordem.
struct ScriptLlm {
    replies: Mutex<VecDeque<ChatResponse>>,
}

#[async_trait]
impl LlmProvider for ScriptLlm {
    async fn chat(
        &self,
        _req: &ChatRequest,
        _token: &CancellationToken,
    ) -> Result<ChatResponse, ProviderError> {
        let next = self.replies.lock().unwrap().pop_front();
        match next {
            Some(r) => Ok(r),
            None => std::future::pending().await,
        }
    }
    async fn models(&self, _t: &CancellationToken) -> Result<Vec<String>, ProviderError> {
        Ok(vec![])
    }
}

fn llm_reply(text: &str, calls: Vec<ToolCall>) -> ChatResponse {
    ChatResponse {
        text: text.into(),
        tool_calls: calls,
        model: "m".into(),
        input_tokens: None,
        output_tokens: None,
    }
}

/// Uma rodada do agente `vision`: chama `read_workspace` e resume.
fn vision_script() -> Vec<ChatResponse> {
    vec![
        llm_reply(
            "",
            vec![ToolCall {
                id: "w1".into(),
                name: "read_workspace".into(),
                arguments: serde_json::json!({"workspace": 2}),
            }],
        ),
        llm_reply("Resumo do workspace.", vec![]),
    ]
}

/// Uma rodada com duas ferramentas na ordem: leitura do workspace e depois foco de workspace.
fn dois_passos_script() -> Vec<ChatResponse> {
    let call = |id: &str, name: &str, ws: u8| ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: serde_json::json!({"workspace": ws}),
    };
    vec![
        llm_reply(
            "",
            vec![
                call("w1", "read_workspace", 2),
                call("w2", "focus_workspace", 3),
            ],
        ),
        llm_reply("Feito.", vec![]),
    ]
}

// --- launcher falso do overlay ----------------------------------------------------------

#[derive(Default)]
struct FakeLauncher {
    starts: AtomicUsize,
    stops: Arc<AtomicUsize>,
    die: Arc<Notify>,
}

impl FakeLauncher {
    fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }
    fn stops(&self) -> usize {
        self.stops.load(Ordering::SeqCst)
    }
}

struct FakeProc {
    stops: Arc<AtomicUsize>,
    die: Arc<Notify>,
}

#[async_trait]
impl OverlayProcess for FakeProc {
    async fn wait(&mut self) {
        self.die.notified().await;
    }
    async fn stop(&mut self) {
        self.stops.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl OverlayLauncher for FakeLauncher {
    async fn start(&self) -> Result<Running, OverlayError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Ok(Running::new(FakeProc {
            stops: self.stops.clone(),
            die: self.die.clone(),
        }))
    }
}

// --- Rig ----------------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Opts {
    /// `[overlay] enabled`.
    enabled: bool,
    /// Liga o host (com o `FakeLauncher`) ao daemon.
    host: bool,
    /// `[modes] enabled` e `[modes.notes] enabled`.
    modes: bool,
    /// Serviço de tarefas (sem `bwrap`, iniciar falha).
    tasks: bool,
    /// Agente `vision` com leitor falso.
    vision: bool,
    /// Com `vision`: o orchestrator lê o workspace e depois muda de workspace (sem delegar).
    dois_passos: bool,
}

struct Rig {
    sock: PathBuf,
    daemon: Arc<Daemon>,
    launcher: Arc<FakeLauncher>,
    host: Arc<OverlayHost>,
    _dir: tempfile::TempDir,
}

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
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("run/omasky.sock");
    let mut cfg = Config::default();
    cfg.overlay.enabled = o.enabled;
    cfg.modes.enabled = o.modes;
    cfg.modes.notes.enabled = o.modes;
    let mut user = user_intent();
    let task_parts = o.tasks.then(|| {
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
    let launcher = Arc::new(FakeLauncher::default());
    let host = Arc::new(OverlayHost::new(launcher.clone()));
    let mut daemon = Daemon::new(
        cfg,
        Arc::new(FakeStt),
        Arc::new(FakeTts),
        Arc::new(FakeExec),
    )
    .with_intents(intents)
    .with_desktop(Arc::new(FakeDesktop));
    if o.host {
        daemon = daemon.with_overlay(host.clone());
    }
    if let Some((set, ctx)) = task_parts {
        let svc = Arc::new(TaskService::new(
            set.clone(),
            None,
            ctx,
            daemon.shutdown_token(),
        ));
        daemon = daemon.with_tasks(svc, set);
    }
    if o.modes {
        daemon = daemon.with_notes(Arc::new(Notes::new(dir.path().join("notes"))));
    }
    if o.vision {
        let screen: Arc<dyn Screen> = Arc::new(FakeScreen);
        let grant = ScreenGrant::new();
        let llm = Arc::new(ScriptLlm {
            replies: Mutex::new(
                if o.dois_passos {
                    dois_passos_script()
                } else {
                    vision_script()
                }
                .into(),
            ),
        });
        let clients: BTreeMap<String, Arc<dyn LlmProvider>> =
            [("fake".to_string(), llm as Arc<dyn LlmProvider>)].into();
        let tools = DesktopHost::new(Registry::builtin(), ReadTools::new(Discovery::default()))
            .with_guard(Arc::new(AllowGuard))
            .with_screen(screen.clone(), grant.clone());
        let runner = Runner::new(
            toml::from_str::<AgentsFile>(if o.dois_passos {
                AGENTS_DOIS_PASSOS
            } else {
                AGENTS_VISION
            })
            .unwrap(),
            toml::from_str::<ProvidersFile>(PROVIDERS).unwrap(),
            clients,
            Arc::new(tools),
        );
        daemon = daemon
            .with_runner(Arc::new(runner))
            .with_vision(grant)
            .with_workspace(screen, false);
    }
    let daemon = Arc::new(daemon);
    let (listener, uid) = bind_socket(&sock).unwrap();
    tokio::spawn(daemon.clone().serve(listener, uid));
    Rig {
        sock,
        daemon,
        launcher,
        host,
        _dir: dir,
    }
}

async fn call(r: &Rig, req: Request) -> Response {
    client::request(&r.sock, &req).await.unwrap()
}

async fn send_text(r: &Rig, text: &str) -> Response {
    call(r, Request::Send { text: text.into() }).await
}

async fn set_overlay(r: &Rig, on: bool) -> Response {
    call(r, Request::SetOverlay { on }).await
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

/// Assina o fluxo de eventos do socket e guarda TODAS as linhas recebidas.
struct Tap {
    lines: Arc<Mutex<Vec<String>>>,
}

impl Tap {
    async fn new(r: &Rig) -> Self {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let s = tokio::net::UnixStream::connect(&r.sock).await.unwrap();
        let (rd, mut wr) = s.into_split();
        wr.write_all(b"{\"cmd\":\"events\"}\n").await.unwrap();
        let store = Arc::new(Mutex::new(Vec::new()));
        let sink = store.clone();
        tokio::spawn(async move {
            let _keep_open = wr;
            let mut lines = BufReader::new(rd).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                sink.lock().unwrap().push(l);
            }
        });
        let tap = Self { lines: store };
        assert!(until(|| !tap.lines.lock().unwrap().is_empty()).await);
        tap
    }

    fn values(&self) -> Vec<serde_json::Value> {
        self.lines
            .lock()
            .unwrap()
            .iter()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn of_type(&self, kind: &str) -> Vec<serde_json::Value> {
        self.values()
            .into_iter()
            .filter(|v| v["type"] == kind)
            .collect()
    }

    /// Posição da primeira linha do tipo dado.
    fn pos(&self, kind: &str) -> Option<usize> {
        self.values().iter().position(|v| v["type"] == kind)
    }

    /// Valores de `on` dos eventos `overlay`, em ordem.
    fn overlays(&self) -> Vec<bool> {
        self.of_type("overlay")
            .iter()
            .map(|v| v["on"].as_bool().unwrap())
            .collect()
    }

    fn all(&self) -> String {
        self.lines.lock().unwrap().join("\n")
    }
}

// --- T29 ----------------------------------------------------------------------------------

#[tokio::test]
async fn foco_de_workspace_emite_passo_antes_da_resposta() {
    let r = rig(Opts::default());
    let tap = Tap::new(&r).await;
    send_text(&r, "ir para o workspace 2").await;
    assert!(until(|| tap.pos("reply").is_some()).await, "{}", tap.all());
    let steps = tap.of_type("step");
    assert_eq!(steps.len(), 1, "{}", tap.all());
    assert_eq!(steps[0]["label"], "mudando para o workspace 2");
    assert_eq!(
        steps[0]["target"],
        serde_json::json!({"kind": "workspace", "id": 2})
    );
    assert_eq!(steps[0]["sensitive"], false);
    assert!(tap.pos("step") < tap.pos("reply"), "{}", tap.all());
}

// --- T30 ----------------------------------------------------------------------------------

#[tokio::test]
async fn intent_do_usuario_emite_passo_generico() {
    let r = rig(Opts::default());
    let tap = Tap::new(&r).await;
    send_text(&r, "abrir meu navegador").await;
    assert!(until(|| tap.pos("reply").is_some()).await, "{}", tap.all());
    wait_state(&r, State::Idle).await;
    let steps = tap.of_type("step");
    assert_eq!(steps.len(), 1, "{}", tap.all());
    assert_eq!(steps[0]["label"], "executando um comando");
    assert_eq!(steps[0]["sensitive"], false);
    assert!(steps[0].get("target").is_none(), "{}", steps[0]);
    for s in &steps {
        let text = s.to_string();
        for proibido in ["navegador", "meu-nav", "gtk-launch", "meu_truque"] {
            assert!(!text.contains(proibido), "{proibido} em {text}");
        }
    }
    assert!(tap.pos("step") < tap.pos("reply"), "{}", tap.all());
}

// --- T31 ----------------------------------------------------------------------------------

#[tokio::test]
async fn leitura_de_tela_e_tarefa_emitem_passo_sensivel_antes_da_resposta() {
    // Leitura do workspace: o resumo vem do OCR.
    let r = rig(Opts {
        vision: true,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    send_text(&r, "analisa workspace 2").await;
    assert!(until(|| tap.pos("reply").is_some()).await, "{}", tap.all());
    let steps = tap.of_type("step");
    assert_eq!(steps.len(), 1, "{}", tap.all());
    assert_eq!(steps[0]["label"], "lendo o workspace 2");
    assert_eq!(steps[0]["sensitive"], true);
    assert_eq!(
        steps[0]["target"],
        serde_json::json!({"kind": "workspace", "id": 2})
    );
    assert!(tap.pos("step") < tap.pos("reply"), "{}", tap.all());
    assert!(
        !tap.all().contains("OCR-SECRETO"),
        "o texto lido não vai a evento"
    );

    // Tarefa: depois do "sim" sai o passo, antes da resposta fixa.
    let r = rig(Opts {
        tasks: true,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    send_text(&r, "limpar o cache de testes").await;
    wait_state(&r, State::Confirming).await;
    assert!(until(|| !tap.of_type("confirm_request").is_empty()).await);
    assert!(
        tap.of_type("step").is_empty(),
        "nada antes do sim: {}",
        tap.all()
    );
    let replies_antes = tap.of_type("reply").len();
    send_text(&r, "sim").await;
    assert!(
        until(|| tap.of_type("reply").len() > replies_antes).await,
        "{}",
        tap.all()
    );
    let steps = tap.of_type("step");
    assert_eq!(steps.len(), 1, "{}", tap.all());
    assert_eq!(steps[0]["label"], "rodando uma tarefa");
    assert_eq!(steps[0]["sensitive"], true);
    assert!(steps[0].get("target").is_none());
    let values = tap.values();
    let step_at = values.iter().position(|v| v["type"] == "step").unwrap();
    let reply_after = values
        .iter()
        .enumerate()
        .filter(|(_, v)| v["type"] == "reply")
        .map(|(i, _)| i)
        .nth(replies_antes)
        .unwrap();
    assert!(step_at < reply_after, "{}", tap.all());
}

/// A flag sensível é do turno: um passo sensível seguido de um não sensível chega nessa ordem,
/// para o overlay manter a resposta escondida.
#[tokio::test]
async fn agente_com_leitura_e_acao_emite_os_dois_passos_com_o_primeiro_sensivel() {
    let r = rig(Opts {
        vision: true,
        dois_passos: true,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    send_text(&r, "organiza meu workspace").await;
    assert!(until(|| tap.pos("reply").is_some()).await, "{}", tap.all());
    let steps = tap.of_type("step");
    assert_eq!(steps.len(), 2, "{}", tap.all());
    assert_eq!(steps[0]["label"], "lendo a tela", "{}", tap.all());
    assert_eq!(steps[0]["sensitive"], true);
    assert_eq!(steps[1]["label"], "executando uma ação", "{}", tap.all());
    assert_eq!(steps[1]["sensitive"], false);
    let values = tap.values();
    let at = |label: &str| values.iter().position(|v| v["label"] == label).unwrap();
    assert!(at("lendo a tela") < at("executando uma ação"));
    assert!(tap.pos("step") < tap.pos("reply"), "{}", tap.all());
    assert!(!tap.all().contains("OCR-SECRETO"), "{}", tap.all());
}

// --- T32 ----------------------------------------------------------------------------------

/// A guarda de modo em `emit_step` é defesa em profundidade: `set_mode` descarta o pendente e
/// cancela o turno em voo (só o turno da própria frase de controle sobrevive, e ele não emite
/// passo depois), e `task_run` recusa fora do modo normal; nenhuma entrada pública chega a
/// `emit_step` em meeting/notes. Este teste cobre o que é alcançável: frases, pendente e CLI.
#[tokio::test]
async fn meeting_e_notes_nao_emitem_passo() {
    let r = rig(Opts {
        modes: true,
        tasks: true,
        vision: true,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    // Sanidade: em modo normal a execução emite o passo.
    send_text(&r, "ir para o workspace 2").await;
    wait_state(&r, State::Idle).await;
    assert!(
        until(|| tap.of_type("step").len() == 1).await,
        "{}",
        tap.all()
    );

    for mode in [Mode::Meeting, Mode::Notes] {
        message_of(call(&r, Request::SetMode { mode }).await);
        for phrase in [
            "ir para o workspace 3",
            "abrir terminal",
            "abrir meu navegador",
            "analisa workspace 2",
            "limpar o cache de testes",
            "leia a tela",
        ] {
            send_text(&r, phrase).await;
            wait_state(&r, State::Idle).await;
        }
        let _ = call(
            &r,
            Request::TaskRun {
                id: "limpar_cache".into(),
                params: Default::default(),
                confirmed_network: false,
                expect_network: false,
            },
        )
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(tap.of_type("step").len(), 1, "{mode:?}: {}", tap.all());
        message_of(call(&r, Request::SetMode { mode: Mode::Normal }).await);
    }
}

// --- T33 ----------------------------------------------------------------------------------

#[tokio::test]
async fn overlay_desligado_recusa_on_com_frase_fixa() {
    let r = rig(Opts {
        host: true,
        ..Opts::default()
    });
    match set_overlay(&r, true).await {
        Response::Error { message } => assert_eq!(message, OFF_TEXT),
        other => panic!("esperava erro, veio {other:?}"),
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(r.launcher.starts(), 0);
    assert!(!r.host.is_on());
}

// --- T34 ----------------------------------------------------------------------------------

#[tokio::test]
async fn overlay_on_duas_vezes_inicia_um_e_off_para() {
    let r = rig(Opts {
        enabled: true,
        host: true,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    assert_eq!(
        message_of(set_overlay(&r, true).await).unwrap(),
        "overlay: on"
    );
    assert!(
        until(|| tap.overlays() == [false, true]).await,
        "{}",
        tap.all()
    );
    assert_eq!(
        message_of(set_overlay(&r, true).await).unwrap(),
        "overlay: on"
    );
    assert_eq!(r.launcher.starts(), 1, "um só processo");
    assert!(r.host.is_on());

    assert_eq!(
        message_of(set_overlay(&r, false).await).unwrap(),
        "overlay: off"
    );
    assert!(
        until(|| tap.overlays() == [false, true, false]).await,
        "{}",
        tap.all()
    );
    assert_eq!(r.launcher.stops(), 1);
    assert!(!r.host.is_on());
    // Desligar de novo é no-op: sem novo evento nem nova parada.
    assert_eq!(
        message_of(set_overlay(&r, false).await).unwrap(),
        "overlay: off"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(tap.overlays(), [false, true, false]);
    assert_eq!(r.launcher.stops(), 1);
}

// --- T35 ----------------------------------------------------------------------------------

#[tokio::test]
async fn overlay_que_morre_emite_desligado() {
    let r = rig(Opts {
        enabled: true,
        host: true,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    message_of(set_overlay(&r, true).await);
    assert!(
        until(|| tap.overlays() == [false, true]).await,
        "{}",
        tap.all()
    );
    r.launcher.die.notify_one();
    assert!(until(|| !r.host.is_on()).await);
    assert!(
        until(|| tap.overlays() == [false, true, false]).await,
        "{}",
        tap.all()
    );
    // O processo já morreu: não há parada a fazer e um novo `on` inicia outro.
    assert_eq!(r.launcher.stops(), 0);
    message_of(set_overlay(&r, true).await);
    assert_eq!(r.launcher.starts(), 2);
    assert!(r.host.is_on());
}

// --- T36 ----------------------------------------------------------------------------------

#[tokio::test]
async fn shutdown_para_o_overlay() {
    let r = rig(Opts {
        enabled: true,
        host: true,
        ..Opts::default()
    });
    message_of(set_overlay(&r, true).await);
    assert!(r.host.is_on());
    r.daemon.overlay_shutdown().await;
    assert_eq!(r.launcher.stops(), 1);
    assert!(!r.host.is_on());
}

// --- T40 ----------------------------------------------------------------------------------

/// `/proc/<pid>` some quando o processo termina (e é colhido pelo init).
fn gone(pid: u32) -> bool {
    !std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[tokio::test]
async fn launcher_real_inicia_e_para_um_qs_falso() {
    let dir = tempfile::tempdir().unwrap();
    let shell_dir = dir.path().join("overlay");
    std::fs::create_dir(&shell_dir).unwrap();
    std::fs::write(shell_dir.join("shell.qml"), "// falso\n").unwrap();
    let (argv_log, env_log, pid_log) = (
        dir.path().join("argv.log"),
        dir.path().join("env.log"),
        dir.path().join("pid"),
    );
    // Sai sozinho só com TERM: o `sleep` fica no mesmo grupo e também deve morrer.
    let body = format!(
        "echo \"$@\" > {}\nenv > {}\nsleep 30 &\necho $! > {}\nwait",
        argv_log.display(),
        env_log.display(),
        pid_log.display()
    );
    let qs = omasky_testutil::fake_bin(dir.path(), "qs", &body);
    let launcher = QsLauncher::with_bin(
        qs,
        shell_dir.clone(),
        PathBuf::from("/x/omasky"),
        Lang::EnUs,
    );
    let host = OverlayHost::new(Arc::new(launcher));

    assert!(host.on().await.unwrap());
    assert!(host.is_on());
    assert!(
        until(|| pid_log.exists() && !std::fs::read_to_string(&pid_log).unwrap().is_empty()).await
    );
    let pid: u32 = std::fs::read_to_string(&pid_log)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!gone(pid), "o sleep deve estar rodando");
    assert_eq!(
        std::fs::read_to_string(&argv_log).unwrap().trim(),
        format!("-p {}", shell_dir.display())
    );
    let env = std::fs::read_to_string(&env_log).unwrap();
    assert!(env.contains("OMASKY_OVERLAY_LANG=en-US"), "{env}");
    assert!(env.contains("OMASKY_OVERLAY_BIN=/x/omasky"), "{env}");
    for line in env.lines() {
        let key = line.split('=').next().unwrap();
        assert!(
            ENV_ALLOWED.contains(&key) || ["PWD", "SHLVL", "_", "OLDPWD"].contains(&key),
            "variável fora da lista: {key}"
        );
    }

    let started = std::time::Instant::now();
    assert!(host.off().await);
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(!host.is_on());
    assert!(until(|| gone(pid)).await, "sobrou o processo {pid}");
}

// --- T41 ----------------------------------------------------------------------------------

#[tokio::test]
async fn stream_traz_overlay_so_com_overlay_ligado() {
    let r = rig(Opts {
        enabled: true,
        host: true,
        modes: true,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    assert!(
        until(|| tap.lines.lock().unwrap().len() >= 3).await,
        "{}",
        tap.all()
    );
    let kinds: Vec<String> = tap
        .values()
        .iter()
        .take(3)
        .map(|v| v["type"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(kinds, ["state", "mode", "overlay"]);
    assert_eq!(tap.of_type("overlay")[0]["on"], false);

    // Desligado: nenhum evento `overlay`, nem depois de pedidos.
    let r = rig(Opts {
        host: true,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    set_overlay(&r, true).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(tap.of_type("overlay").is_empty(), "{}", tap.all());
}

// --- T42 ----------------------------------------------------------------------------------

#[tokio::test]
async fn get_overlay_mostra_on_ou_off() {
    let r = rig(Opts {
        enabled: true,
        host: true,
        ..Opts::default()
    });
    assert_eq!(
        message_of(call(&r, Request::GetOverlay).await).unwrap(),
        "overlay: off"
    );
    message_of(set_overlay(&r, true).await);
    assert_eq!(
        message_of(call(&r, Request::GetOverlay).await).unwrap(),
        "overlay: on"
    );
    message_of(set_overlay(&r, false).await);
    assert_eq!(
        message_of(call(&r, Request::GetOverlay).await).unwrap(),
        "overlay: off"
    );
    // Sem permissão no config, também responde `off`.
    let r = rig(Opts::default());
    assert_eq!(
        message_of(call(&r, Request::GetOverlay).await).unwrap(),
        "overlay: off"
    );
}
