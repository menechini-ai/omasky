//! Fase 5a no daemon: tarefas em segundo plano com confirmação, `bwrap` e `prlimit` falsos.
//! Nenhum teste roda comando danoso nem chama o `claude`.

use std::collections::{BTreeMap, VecDeque};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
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
use omasky_core::protocol::{Request, Response};
use omasky_core::state::{Mode, State};
use omasky_core::task_service::TaskService;
use omasky_core::tasks::TaskSet;
use omasky_ears::{EarsError, Stt};
use omasky_hands::discovery::Discovery;
use omasky_hands::sandbox::{Bins, SandboxCtx};
use omasky_hands::taskrun::TaskRunner;
use omasky_hands::tools::ReadTools;
use omasky_hands::{Executor, HandsError};
use omasky_intents::Intents;
use omasky_mouth::{MouthError, Tts};
use omasky_policy::registry::Registry;
use omasky_testutil::fake_bin;
use tokio_util::sync::CancellationToken;

const SECRET: &str = "SEGREDO-SAIDA";
const ASK_LIMPAR: &str = "Rodar a tarefa limpar_cache? Diga sim ou não.";

const TASKS_TOML: &str = r#"
[[tasks]]
id = "limpar_cache"
description = "limpa o cache de teste"
argv = ["/usr/bin/true"]
say = ["limpar o cache de testes"]

[[tasks]]
id = "longa"
description = "tarefa longa"
argv = ["/usr/bin/sleep", "30"]
say = ["rodar a tarefa longa"]

[[tasks]]
id = "com_rede"
description = "tarefa com rede"
argv = ["/usr/bin/true"]
network = true

[[tasks]]
id = "buscar"
description = "busca um termo"
argv = ["/usr/bin/echo", "{termo}"]
[tasks.params.termo]
regex = "[A-Za-z0-9 ]{1,40}"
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
allowed_tools = ["delegate_agent"]

[agents.tasks]
provider = "fake"
allowed_tools = ["run_task"]
"#;

// --- falsos ---------------------------------------------------------------------------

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
struct FakeExec;

#[async_trait]
impl Executor for FakeExec {
    async fn run(&self, _a: &[String], _d: bool, _t: &CancellationToken) -> Result<(), HandsError> {
        Ok(())
    }
}

struct FakeLlm {
    replies: Mutex<VecDeque<ChatResponse>>,
}

#[async_trait]
impl LlmProvider for FakeLlm {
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

fn reply(text: &str, calls: Vec<ToolCall>) -> ChatResponse {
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

/// Orquestrador delega ao agente `tasks`, que chama `run_task` e termina com texto livre.
fn task_script(args: serde_json::Value) -> Vec<ChatResponse> {
    vec![
        reply(
            "",
            vec![call_of(
                "d1",
                "delegate_agent",
                serde_json::json!({"agent": "tasks", "task": "faça"}),
            )],
        ),
        reply("", vec![call_of("t1", "run_task", args)]),
        reply("TEXTO-DO-MODELO-TASKS", vec![]),
        reply("TEXTO-DO-MODELO-FINAL", vec![]),
    ]
}

// --- Rig ------------------------------------------------------------------------------

struct Rig {
    sock: PathBuf,
    dir: PathBuf,
    tts: Arc<FakeTts>,
    daemon: Arc<Daemon>,
    svc: Arc<TaskService>,
    _tmp: tempfile::TempDir,
}

struct Opts {
    /// Corpo do `bwrap` falso (depois de anotar o lançamento).
    body: &'static str,
    /// `false`: o serviço não tem runner (sem `bwrap`).
    runner: bool,
    ttl: Option<Duration>,
    agent: Option<Vec<ChatResponse>>,
    /// `false`: o daemon sobe sem `with_tasks`.
    tasks: bool,
    /// `[modes] enabled` e `[modes.notes] enabled` (com a pasta de notas ligada).
    modes: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            body: "true",
            runner: true,
            ttl: None,
            agent: None,
            tasks: true,
            modes: false,
        }
    }
}

fn rig(o: Opts) -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let ctx = SandboxCtx {
        config_dir: home.join(".config/omasky"),
        state_dir: home.join(".local/state/omasky"),
        home: home.clone(),
        runtime_dir: home.join("run"),
        daemon_pid: 4242,
    };
    let toml = dir.join("tasks.toml");
    std::fs::write(&toml, TASKS_TOML).unwrap();
    std::fs::set_permissions(&toml, std::fs::Permissions::from_mode(0o600)).unwrap();
    let load = TaskSet::load(&toml, &ctx);
    assert!(load.problems.is_empty(), "{:?}", load.problems);
    let set = Arc::new(load.set);
    let user = set.intents();
    let (intents, _) = Intents::with_user(user);

    let prlimit = fake_bin(
        &dir,
        "prlimit",
        "while [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec \"$@\"",
    );
    let bwrap = fake_bin(
        &dir,
        "bwrap",
        &format!(
            "printf '%s\\n' \"$*\" >> {}/launches\n{}",
            dir.display(),
            o.body
        ),
    );
    let runner = o.runner.then(|| {
        Arc::new(TaskRunner {
            bins: Bins { bwrap, prlimit },
            log_dir: dir.join("logs/tasks"),
        })
    });

    let (tts, sock) = (Arc::new(FakeTts::default()), dir.join("run/omasky.sock"));
    let mut cfg = Config::default();
    cfg.modes.enabled = o.modes;
    cfg.modes.notes.enabled = o.modes;
    let mut daemon =
        Daemon::new(cfg, Arc::new(FakeStt), tts.clone(), Arc::new(FakeExec)).with_intents(intents);
    if o.modes {
        daemon = daemon.with_notes(Arc::new(Notes::new(dir.join("notes"))));
    }
    if let Some(ttl) = o.ttl {
        daemon = daemon.with_confirm_ttl(ttl);
    }
    let svc = Arc::new(TaskService::new(
        set.clone(),
        runner,
        ctx,
        daemon.shutdown_token(),
    ));
    if let Some(replies) = o.agent {
        let llm = Arc::new(FakeLlm {
            replies: Mutex::new(replies.into()),
        });
        let clients: BTreeMap<String, Arc<dyn LlmProvider>> =
            [("fake".to_string(), llm as Arc<dyn LlmProvider>)].into();
        let host = DesktopHost::new(Registry::builtin(), ReadTools::new(Discovery::default()))
            .with_tasks(set.clone());
        daemon = daemon.with_runner(Arc::new(Runner::new(
            toml::from_str::<AgentsFile>(AGENTS).unwrap(),
            toml::from_str::<ProvidersFile>(PROVIDERS).unwrap(),
            clients,
            Arc::new(host),
        )));
    }
    if o.tasks {
        daemon = daemon.with_tasks(svc.clone(), set);
    }
    let daemon = Arc::new(daemon);
    let (listener, uid) = bind_socket(&sock).unwrap();
    tokio::spawn(daemon.clone().serve(listener, uid));
    Rig {
        sock,
        dir,
        tts,
        daemon,
        svc,
        _tmp: tmp,
    }
}

async fn call(r: &Rig, req: Request) -> Response {
    client::request(&r.sock, &req).await.unwrap()
}

async fn send_text(r: &Rig, text: &str) -> Response {
    call(r, Request::Send { text: text.into() }).await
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

/// Uma linha por lançamento do `bwrap` falso (os argumentos).
fn launches(r: &Rig) -> Vec<String> {
    std::fs::read_to_string(r.dir.join("launches"))
        .map(|s| s.lines().map(str::to_string).collect())
        .unwrap_or_default()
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

    /// `(source, status)` dos eventos `action` da tarefa `id`, na ordem.
    fn task_actions(&self, id: &str) -> Vec<(String, String)> {
        let name = format!("run_task:{id}");
        self.of_type("action")
            .into_iter()
            .filter(|v| v["name"] == name.as_str())
            .map(|v| {
                assert_eq!(v["risk"], "write");
                (
                    v["source"].as_str().unwrap_or_default().to_string(),
                    v["status"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }

    async fn wait_status(&self, id: &str, status: &str) {
        let ok = until(|| self.task_actions(id).iter().any(|(_, s)| s == status)).await;
        assert!(ok, "faltou o status {status}: {:?}", self.task_actions(id));
    }

    fn all(&self) -> String {
        self.lines.lock().unwrap().join("\n")
    }
}

/// Pede a tarefa por voz e espera o pedido de confirmação.
async fn pedir(r: &Rig, phrase: &str) {
    send_text(r, phrase).await;
    wait_state(r, State::Confirming).await;
}

// --- T33 ------------------------------------------------------------------------------

#[tokio::test]
async fn intent_de_tarefa_pede_sim_e_nao_roda_sem_ele() {
    let r = rig(Opts::default());
    let tap = Tap::new(&r).await;
    pedir(&r, "limpar o cache de testes").await;
    assert_eq!(spoken(&r), [ASK_LIMPAR]);
    assert!(until(|| !tap.of_type("confirm_request").is_empty()).await);
    let req = tap.of_type("confirm_request");
    assert_eq!(req.len(), 1);
    assert_eq!(req[0]["name"], "run_task:limpar_cache");
    assert_eq!(req[0]["ttl_secs"], 10);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(launches(&r).is_empty(), "nada roda antes do sim");
    assert_eq!(r.svc.running(), 0);
    assert!(tap.task_actions("limpar_cache").is_empty());
}

// --- T34 ------------------------------------------------------------------------------

#[tokio::test]
async fn sim_roda_uma_vez_e_segundo_sim_nao() {
    let r = rig(Opts::default());
    let tap = Tap::new(&r).await;
    pedir(&r, "limpar o cache de testes").await;
    send_text(&r, "sim").await;
    tap.wait_status("limpar_cache", "finished").await;
    wait_state(&r, State::Idle).await;
    let runs = launches(&r);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(runs[0].ends_with("-- /usr/bin/true"), "{runs:?}");
    assert!(spoken(&r).contains(&"Tarefa limpar_cache iniciada.".to_string()));

    // O pedido é de uso único: o segundo "sim" não confirma nada.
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
    send_text(&r, "sim").await;
    wait_state(&r, State::Idle).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(launches(&r).len(), 1);
    assert_eq!(
        tap.task_actions("limpar_cache")
            .iter()
            .filter(|(_, s)| s == "started")
            .count(),
        1
    );
}

// --- T35 ------------------------------------------------------------------------------

#[tokio::test]
async fn ttl_expira_e_nao_nega_executam_nada() {
    let r = rig(Opts {
        ttl: Some(Duration::from_millis(700)),
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    pedir(&r, "limpar o cache de testes").await;
    tap.wait_status("limpar_cache", "expired").await;
    wait_state(&r, State::Idle).await;
    // Depois de expirar, o "sim" não confirma nada (vira frase comum).
    send_text(&r, "sim").await;
    wait_state(&r, State::Idle).await;

    for (answer, status) in [("não", "denied"), ("hum, sei lá", "cancelled")] {
        pedir(&r, "limpar o cache de testes").await;
        send_text(&r, answer).await;
        tap.wait_status("limpar_cache", status).await;
        wait_state(&r, State::Idle).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(launches(&r).is_empty(), "nada roda sem um sim válido");
    let statuses: Vec<String> = tap
        .task_actions("limpar_cache")
        .into_iter()
        .inspect(|(src, _)| assert_eq!(src, "intent"))
        .map(|(_, s)| s)
        .collect();
    assert_eq!(statuses, ["expired", "denied", "cancelled"]);
}

// --- T36 ------------------------------------------------------------------------------

#[tokio::test]
async fn agente_tasks_gera_pedido_e_texto_do_modelo_nao_e_falado() {
    let r = rig(Opts {
        agent: Some(task_script(serde_json::json!({"id": "limpar_cache"}))),
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    pedir(&r, "Por favor, limpe o que sobrou do cache").await;
    assert_eq!(spoken(&r), [ASK_LIMPAR]);
    assert!(!tap.all().contains("TEXTO-DO-MODELO"), "{}", tap.all());
    assert!(launches(&r).is_empty());
    send_text(&r, "sim").await;
    tap.wait_status("limpar_cache", "finished").await;
    assert_eq!(launches(&r).len(), 1);
    let actions = tap.task_actions("limpar_cache");
    assert_eq!(actions[0], ("tasks".to_string(), "started".to_string()));
    assert!(actions.iter().all(|(src, _)| src == "tasks"));
    assert!(!spoken(&r).iter().any(|s| s.contains("TEXTO-DO-MODELO")));
}

#[tokio::test]
async fn agente_tasks_so_fala_valores_seguros() {
    for (value, want) in [
        (
            "abc",
            "Rodar a tarefa buscar com termo abc? Diga sim ou não.",
        ),
        (
            "a b",
            "Rodar a tarefa buscar com valores personalizados? Diga sim ou não.",
        ),
    ] {
        let r = rig(Opts {
            agent: Some(task_script(
                serde_json::json!({"id": "buscar", "params": {"termo": value}}),
            )),
            ..Opts::default()
        });
        pedir(&r, "Por favor, busque aquilo para mim").await;
        assert_eq!(spoken(&r), [want]);
        send_text(&r, "sim").await;
        assert!(until(|| launches(&r).len() == 1).await);
        assert!(launches(&r)[0].ends_with(&format!("-- /usr/bin/echo {value}")));
    }
}

#[tokio::test]
async fn agente_com_parametro_invalido_nao_gera_pedido() {
    let r = rig(Opts {
        agent: Some(task_script(
            serde_json::json!({"id": "buscar", "params": {"termo": "ruim;rm"}}),
        )),
        ..Opts::default()
    });
    send_text(&r, "Por favor, busque aquilo para mim").await;
    wait_state(&r, State::Idle).await;
    assert!(launches(&r).is_empty());
    assert!(!spoken(&r).iter().any(|s| s.contains("ruim")));
}

// --- T37 ------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> LogBuf {
        self.clone()
    }
}

#[tokio::test]
async fn saida_da_tarefa_nao_vaza() {
    let logs = LogBuf::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_max_level(tracing::Level::TRACE)
            .finish(),
    );
    let r = rig(Opts {
        body: "echo SEGREDO-SAIDA\necho SEGREDO-SAIDA >&2",
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    let mut responses = Vec::new();
    pedir(&r, "limpar o cache de testes").await;
    responses.push(send_text(&r, "sim").await);
    tap.wait_status("limpar_cache", "finished").await;
    wait_state(&r, State::Idle).await;
    responses.push(
        call(
            &r,
            Request::TaskRun {
                id: "limpar_cache".into(),
                params: BTreeMap::new(),
                confirmed_network: false,
                expect_network: false,
            },
        )
        .await,
    );
    assert!(until(|| tap.task_actions("limpar_cache").len() >= 4).await);
    wait_state(&r, State::Idle).await;
    responses.push(call(&r, Request::TaskStatus).await);

    // A saída existe, mas só no log 0600.
    let log_dir = r.dir.join("logs/tasks");
    let logged: String = std::fs::read_dir(&log_dir)
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
        .collect();
    assert!(
        logged.contains(SECRET),
        "o falso deveria ter escrito no log"
    );

    let responses = serde_json::to_string(
        &responses
            .iter()
            .map(|x| format!("{x:?}"))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let seen = [
        ("eventos", tap.all()),
        ("fala", spoken(&r).join("\n")),
        ("respostas", responses),
        (
            "tracing",
            String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned(),
        ),
    ];
    for (where_, text) in seen {
        assert!(!text.contains(SECRET), "vazou em {where_}: {text}");
    }
}

// --- T38 ------------------------------------------------------------------------------

#[tokio::test]
async fn barge_in_nao_mata_e_tasks_cancel_mata() {
    let r = rig(Opts {
        body: "exec sleep 30",
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    pedir(&r, "rodar a tarefa longa").await;
    *r.tts.hold.lock().unwrap() = true;
    send_text(&r, "sim").await;
    wait_state(&r, State::Speaking).await;
    assert!(until(|| launches(&r).len() == 1).await);

    // Barge-in e cancelamento do turno: a tarefa segue.
    call(&r, Request::Listen).await;
    call(&r, Request::Cancel).await;
    *r.tts.hold.lock().unwrap() = false;
    wait_state(&r, State::Idle).await;
    assert_eq!(r.svc.running(), 1);
    assert!(
        !tap.task_actions("longa")
            .iter()
            .any(|(_, s)| s == "cancelled")
    );
    match call(&r, Request::TaskStatus).await {
        Response::Ok { message, .. } => assert_eq!(message.as_deref(), Some("longa: rodando")),
        other => panic!("{other:?}"),
    }

    // Só `TaskCancel` mata.
    assert!(matches!(
        call(
            &r,
            Request::TaskCancel {
                id: Some("longa".into())
            }
        )
        .await,
        Response::Ok { .. }
    ));
    tap.wait_status("longa", "cancelled").await;
    assert!(until(|| r.svc.running() == 0).await);
    assert!(
        until(|| spoken(&r).last().map(String::as_str) == Some("Tarefa longa cancelada.")).await
    );
    // Nada mais rodando: cancelar de novo é inofensivo.
    assert!(matches!(
        call(&r, Request::TaskCancel { id: None }).await,
        Response::Ok { .. }
    ));
}

// --- T39 ------------------------------------------------------------------------------

#[tokio::test]
async fn daemon_sem_bwrap_responde_frase_fixa() {
    let r = rig(Opts {
        runner: false,
        ..Opts::default()
    });
    // As intents seguem de pé.
    send_text(&r, "bloquear tela").await;
    wait_state(&r, State::Idle).await;

    // `run` pelo socket.
    match call(
        &r,
        Request::TaskRun {
            id: "limpar_cache".into(),
            params: BTreeMap::new(),
            confirmed_network: false,
            expect_network: false,
        },
    )
    .await
    {
        Response::Error { message }
        | Response::Ok {
            message: Some(message),
            ..
        } => {
            assert_eq!(message, "tarefas indisponíveis: falta o bwrap");
        }
        other => panic!("{other:?}"),
    }

    // Por voz: pergunta, "sim" e a frase fixa.
    pedir(&r, "limpar o cache de testes").await;
    send_text(&r, "sim").await;
    assert!(
        until(|| spoken(&r).last().map(String::as_str)
            == Some("tarefas indisponíveis: falta o bwrap"))
        .await
    );
    wait_state(&r, State::Idle).await;
    assert!(launches(&r).is_empty());
}

#[tokio::test]
async fn daemon_sem_tarefas_responde_desligadas() {
    let r = rig(Opts {
        tasks: false,
        ..Opts::default()
    });
    for req in [
        Request::TaskRun {
            id: "limpar_cache".into(),
            params: BTreeMap::new(),
            confirmed_network: false,
            expect_network: false,
        },
        Request::TaskStatus,
        Request::TaskCancel { id: None },
    ] {
        match call(&r, req).await {
            Response::Error { message }
            | Response::Ok {
                message: Some(message),
                ..
            } => {
                assert!(message.contains("desligadas"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }
    // O intent existe nesta montagem de teste, mas nada roda.
    pedir_ou_frase(&r).await;
    assert!(launches(&r).is_empty());
}

/// Sem `with_tasks`, a intent de tarefa responde a frase de "desligadas" e não pergunta.
async fn pedir_ou_frase(r: &Rig) {
    send_text(r, "limpar o cache de testes").await;
    wait_state(r, State::Idle).await;
    assert!(
        spoken(r)
            .iter()
            .any(|s| s == "As tarefas estão desligadas na configuração.")
    );
}

// --- T40 ------------------------------------------------------------------------------

#[tokio::test]
async fn eventos_run_task_started_e_finished() {
    let r = rig(Opts::default());
    let tap = Tap::new(&r).await;
    pedir(&r, "limpar o cache de testes").await;
    send_text(&r, "sim").await;
    tap.wait_status("limpar_cache", "finished").await;
    wait_state(&r, State::Idle).await;
    assert_eq!(
        tap.task_actions("limpar_cache"),
        [
            ("intent".to_string(), "started".to_string()),
            ("intent".to_string(), "finished".to_string()),
        ]
    );
    // O texto final só é falado com o estado em Idle.
    assert!(
        until(|| spoken(&r).last().map(String::as_str) == Some("Tarefa limpar_cache concluída."))
            .await
    );

    // CLI: ação explícita, sem pergunta; `source` = cli.
    let before = spoken(&r).len();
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
    assert!(matches!(resp, Response::Ok { .. }), "{resp:?}");
    assert!(
        until(|| tap
            .task_actions("limpar_cache")
            .iter()
            .filter(|(s, st)| s == "cli" && st == "finished")
            .count()
            == 1)
        .await
    );
    assert_eq!(
        tap.task_actions("limpar_cache")[2..],
        [
            ("cli".to_string(), "started".to_string()),
            ("cli".to_string(), "finished".to_string())
        ]
    );
    assert_eq!(spoken(&r).len(), before, "o CLI não fala");
    assert_eq!(launches(&r).len(), 2);
}

#[tokio::test]
async fn task_run_repetido_e_cheio_voltam_frase_fixa_sem_lancar() {
    let r = rig(Opts {
        body: "exec sleep 30",
        ..Opts::default()
    });
    let run = |id: &str| Request::TaskRun {
        id: id.into(),
        params: BTreeMap::new(),
        confirmed_network: false,
        expect_network: false,
    };
    assert!(matches!(call(&r, run("longa")).await, Response::Ok { .. }));
    assert!(until(|| launches(&r).len() == 1).await);
    match call(&r, run("longa")).await {
        Response::Error { message } => assert_eq!(message, "A tarefa já está rodando."),
        other => panic!("{other:?}"),
    }
    match call(&r, run("nao_existe")).await {
        Response::Error { message } => assert_eq!(message, "Tarefa desconhecida."),
        other => panic!("{other:?}"),
    }
    assert_eq!(launches(&r).len(), 1);
    call(&r, Request::TaskCancel { id: None }).await;
    assert!(until(|| r.svc.running() == 0).await);
}

// --- Volta 1: recusa antes de iniciar ---------------------------------------------------

/// Enche o diretório de logs do rig com `n` logs do id.
fn fill_logs(r: &Rig, id: &str, n: usize) -> PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    let dir = r.dir.join("logs/tasks");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    for i in 0..n {
        std::fs::write(dir.join(format!("{id}-1-{i}.log")), "x\n").unwrap();
    }
    dir
}

#[tokio::test]
async fn log_cheio_recusa_antes_de_iniciar_sem_lancar_nem_apagar() {
    let r = rig(Opts::default());
    let dir = fill_logs(&r, "limpar_cache", 50);
    let tap = Tap::new(&r).await;
    let frase = "O diretório de logs está cheio; apague logs antigos.";

    // Por voz: a pessoa NÃO ouve "iniciada", só a recusa.
    pedir(&r, "limpar o cache de testes").await;
    send_text(&r, "sim").await;
    assert!(until(|| spoken(&r).last().map(String::as_str) == Some(frase)).await);
    wait_state(&r, State::Idle).await;
    assert!(
        !spoken(&r).iter().any(|s| s.contains("iniciada")),
        "{:?}",
        spoken(&r)
    );

    // Pelo socket: erro com a pasta citada.
    match call(
        &r,
        Request::TaskRun {
            id: "limpar_cache".into(),
            params: BTreeMap::new(),
            confirmed_network: false,
            expect_network: false,
        },
    )
    .await
    {
        Response::Error { message } => {
            assert!(
                message.contains("diretório de logs está cheio; apague logs antigos em "),
                "{message}"
            );
            assert!(message.contains(dir.to_str().unwrap()), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(launches(&r).is_empty(), "nenhum processo pode lançar");
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        50,
        "nenhum log some"
    );
    assert_eq!(r.svc.running(), 0);
    assert!(r.svc.last("limpar_cache").is_none());
    assert!(
        tap.task_actions("limpar_cache")
            .iter()
            .all(|(_, s)| s != "started"),
        "{:?}",
        tap.task_actions("limpar_cache")
    );
}

#[tokio::test]
async fn task_run_com_rede_exige_confirmed_network() {
    let r = rig(Opts::default());
    let req = |confirmed_network| Request::TaskRun {
        id: "com_rede".into(),
        params: BTreeMap::new(),
        confirmed_network,
        expect_network: true,
    };
    match call(&r, req(false)).await {
        Response::Error { message } => assert_eq!(
            message,
            "esta tarefa tem rede aberta; confirme no terminal com `omasky tasks run <id> --yes`"
        ),
        other => panic!("{other:?}"),
    }
    // Sem o campo no JSON (cliente antigo) também falha fechado.
    let antigo: Request = serde_json::from_str(r#"{"cmd":"task_run","id":"com_rede"}"#).unwrap();
    assert!(matches!(call(&r, antigo).await, Response::Error { .. }));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(launches(&r).is_empty(), "{:?}", launches(&r));

    let ok = call(&r, req(true)).await;
    assert!(matches!(ok, Response::Ok { .. }), "{ok:?}");
    assert!(until(|| launches(&r).len() == 1).await);

    // Sem rede o campo é ignorado.
    let sem_rede = call(
        &r,
        Request::TaskRun {
            id: "limpar_cache".into(),
            params: BTreeMap::new(),
            confirmed_network: false,
            expect_network: false,
        },
    )
    .await;
    assert!(matches!(sem_rede, Response::Ok { .. }), "{sem_rede:?}");
}

#[tokio::test]
async fn task_run_recusa_quando_a_rede_mudou() {
    let r = rig(Opts::default());
    // O daemon carregou `network = true`; a CLI viu `false` (arquivo mudou).
    let resp = call(
        &r,
        Request::TaskRun {
            id: "com_rede".into(),
            params: BTreeMap::new(),
            confirmed_network: true,
            expect_network: false,
        },
    )
    .await;
    match resp {
        Response::Error { message } => assert_eq!(
            message,
            "a tarefa mudou desde que você a viu; reinicie o daemon e tente de novo"
        ),
        other => panic!("{other:?}"),
    }
    // Cliente antigo (sem o campo) também falha fechado.
    let antigo: Request =
        serde_json::from_str(r#"{"cmd":"task_run","id":"com_rede","confirmed_network":true}"#)
            .unwrap();
    assert!(matches!(call(&r, antigo).await, Response::Error { .. }));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(launches(&r).is_empty(), "{:?}", launches(&r));
}

#[tokio::test]
async fn task_run_com_rede_e_expect_network_roda() {
    let r = rig(Opts::default());
    let resp = call(
        &r,
        Request::TaskRun {
            id: "com_rede".into(),
            params: BTreeMap::new(),
            confirmed_network: true,
            expect_network: true,
        },
    )
    .await;
    assert!(matches!(resp, Response::Ok { .. }), "{resp:?}");
    assert!(until(|| launches(&r).len() == 1).await);
}

// --- Fase 5b: modos e tarefas ---------------------------------------------------------

/// Corpo do `bwrap` falso que só termina quando o teste cria o arquivo `go`.
const WAIT_GO: &str = r#"while [ ! -e "$(dirname "$0")/go" ]; do sleep 0.05; done"#;

const BLOCKED: &str = "tarefas indisponíveis neste modo; use `omasky mode normal`";

fn run_req(id: &str) -> Request {
    Request::TaskRun {
        id: id.into(),
        params: BTreeMap::new(),
        confirmed_network: false,
        expect_network: false,
    }
}

async fn set_mode(r: &Rig, mode: Mode) {
    let resp = call(r, Request::SetMode { mode }).await;
    assert!(matches!(resp, Response::Ok { .. }), "{resp:?}");
}

fn release(r: &Rig) {
    std::fs::write(r.dir.join("go"), "").unwrap();
}

// --- T28 ------------------------------------------------------------------------------

#[tokio::test]
async fn meeting_recusa_say_e_silencia_fim_de_tarefa() {
    let r = rig(Opts {
        body: WAIT_GO,
        modes: true,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    pedir(&r, "limpar o cache de testes").await;
    send_text(&r, "sim").await;
    tap.wait_status("limpar_cache", "started").await;
    wait_state(&r, State::Idle).await;
    let falas = spoken(&r);
    assert_eq!(
        falas.last().map(String::as_str),
        Some("Tarefa limpar_cache iniciada.")
    );

    set_mode(&r, Mode::Meeting).await;
    match call(
        &r,
        Request::Say {
            text: "olá".into()
        },
    )
    .await
    {
        Response::Error { message } => {
            assert_eq!(message, "a fala está indisponível no modo reunião");
        }
        other => panic!("{other:?}"),
    }

    // O fim da tarefa é auditado e não é falado.
    release(&r);
    tap.wait_status("limpar_cache", "finished").await;
    assert!(until(|| r.svc.running() == 0).await);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(r.daemon.state(), State::Idle);
    assert_eq!(spoken(&r), falas, "nada é falado em meeting");
    assert!(
        tap.of_type("reply")
            .iter()
            .all(|v| v["text"] != "Tarefa limpar_cache concluída.")
    );
}

// --- T29 ------------------------------------------------------------------------------

#[tokio::test]
async fn meeting_e_notes_recusam_task_run_e_aceitam_cancel_e_status() {
    let r = rig(Opts {
        body: "exec sleep 30",
        modes: true,
        ..Opts::default()
    });
    for (i, mode) in [Mode::Meeting, Mode::Notes].into_iter().enumerate() {
        let resp = call(&r, run_req("longa")).await;
        assert!(matches!(resp, Response::Ok { .. }), "{resp:?}");
        assert!(until(|| launches(&r).len() == i + 1).await);
        set_mode(&r, mode).await;

        match call(&r, run_req("limpar_cache")).await {
            Response::Error { message } => assert_eq!(message, BLOCKED, "{mode:?}"),
            other => panic!("{mode:?}: {other:?}"),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            launches(&r).len(),
            i + 1,
            "{mode:?}: a tarefa recusada não lança"
        );

        match call(&r, Request::TaskStatus).await {
            Response::Ok { message, .. } => {
                assert_eq!(message.as_deref(), Some("longa: rodando"), "{mode:?}");
            }
            other => panic!("{other:?}"),
        }
        match call(&r, Request::TaskCancel { id: None }).await {
            Response::Ok { message, .. } => {
                assert_eq!(
                    message.as_deref(),
                    Some("1 tarefa(s) cancelada(s)"),
                    "{mode:?}"
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(until(|| r.svc.running() == 0).await);
        set_mode(&r, Mode::Normal).await;
    }
}

// --- T30 ------------------------------------------------------------------------------

#[tokio::test]
async fn tarefa_em_andamento_continua_ao_entrar_em_meeting() {
    let r = rig(Opts {
        body: WAIT_GO,
        modes: true,
        ..Opts::default()
    });
    let tap = Tap::new(&r).await;
    let resp = call(&r, run_req("limpar_cache")).await;
    assert!(matches!(resp, Response::Ok { .. }), "{resp:?}");
    tap.wait_status("limpar_cache", "started").await;

    set_mode(&r, Mode::Meeting).await;
    assert_eq!(r.svc.running(), 1, "a tarefa segue rodando");
    assert!(
        tap.task_actions("limpar_cache")
            .iter()
            .all(|(_, s)| s != "cancelled")
    );

    release(&r);
    tap.wait_status("limpar_cache", "finished").await;
    assert!(until(|| r.svc.running() == 0).await);
    let statuses: Vec<String> = tap
        .task_actions("limpar_cache")
        .into_iter()
        .map(|(_, s)| s)
        .collect();
    assert_eq!(statuses, ["started", "finished"]);
}
