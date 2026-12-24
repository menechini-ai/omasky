use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use omasky_core::client;
use omasky_core::config::Config;
use omasky_core::daemon::{Daemon, bind_socket};
use omasky_core::notes::{NoteClock, Notes, NotesError};
use omasky_core::protocol::{Request, Response};
use omasky_core::state::{Mode, State};
use omasky_ears::{EarsError, Stt};
use omasky_hands::act::{Act, ActOutcome, Verify};
use omasky_hands::hypr::{Desktop, HyprCmd};
use omasky_hands::{Executor, HandsError};
use omasky_intents::{Shortcut, WindowAlias};
use omasky_mouth::{MouthError, Tts};
use tokio_util::sync::CancellationToken;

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
        _detach: bool,
        _token: &CancellationToken,
    ) -> Result<(), HandsError> {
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
struct FakeAct {
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl Act for FakeAct {
    async fn type_text(
        &self,
        text: &str,
        _alias: Option<WindowAlias>,
        _token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError> {
        self.calls.lock().unwrap().push(format!("type_text:{text}"));
        Ok(ActOutcome::Done(Verify::Confirmed))
    }
    async fn send_shortcut(
        &self,
        shortcut: Shortcut,
        _token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("send_shortcut:{}", shortcut.as_str()));
        Ok(ActOutcome::Done(Verify::Confirmed))
    }
    async fn click_text(
        &self,
        text: &str,
        _token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError> {
        self.calls.lock().unwrap().push(format!("click_text:{text}"));
        Ok(ActOutcome::Done(Verify::Confirmed))
    }
    async fn fill_field(
        &self,
        field: &str,
        value: &str,
        _token: &CancellationToken,
    ) -> Result<ActOutcome, HandsError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("fill_field:{field}:{value}"));
        Ok(ActOutcome::Done(Verify::Confirmed))
    }
}

struct FixedClock;

impl NoteClock for FixedClock {
    fn now(&self) -> Result<(String, String), NotesError> {
        Ok(("2026-01-02".to_string(), "10:20:30".to_string()))
    }
}

#[derive(Clone, Copy, Default)]
struct Opts {
    modes: bool,
    notes: bool,
}

struct Rig {
    sock: PathBuf,
    notes_dir: PathBuf,
    desk: Arc<FakeDesktop>,
    daemon: Arc<Daemon>,
    _dir: tempfile::TempDir,
}

fn rig(o: Opts) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("run/omasky.sock");
    let notes_dir = dir.path().join("notes");
    let mut cfg = Config::default();
    cfg.modes.enabled = o.modes;
    cfg.modes.notes.enabled = o.notes;
    let desk = Arc::new(FakeDesktop::default());
    let mut daemon = Daemon::new(
        cfg,
        Arc::new(FakeStt),
        Arc::new(FakeTts),
        Arc::new(FakeExec),
    )
    .with_desktop(desk.clone())
    .with_act(Arc::new(FakeAct::default()));
    if o.notes {
        let notes = Notes::with_clock(notes_dir.clone(), Arc::new(FixedClock));
        daemon = daemon.with_notes(Arc::new(notes));
    }
    let daemon = Arc::new(daemon);
    let (listener, uid) = bind_socket(&sock).unwrap();
    tokio::spawn(daemon.clone().serve(listener, uid));
    Rig {
        sock,
        notes_dir,
        desk,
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

async fn raw(r: &Rig, body: &str) -> Response {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut s = tokio::net::UnixStream::connect(&r.sock).await.unwrap();
    s.write_all(format!("{body}\n").as_bytes()).await.unwrap();
    let mut out = String::new();
    BufReader::new(s).read_line(&mut out).await.unwrap();
    serde_json::from_str(out.trim()).unwrap()
}

async fn bar_toggle(r: &Rig) -> Response {
    raw(r, r#"{"cmd":"bar"}"#).await
}

async fn bar_open(r: &Rig, open: bool) -> Response {
    raw(r, &format!(r#"{{"cmd":"bar","open":{open}}}"#)).await
}

async fn bar_send(r: &Rig, text: &str) -> Response {
    let body = serde_json::json!({"cmd": "bar_send", "text": text});
    raw(r, &body.to_string()).await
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

    async fn first(&self, kind: &str) -> Option<serde_json::Value> {
        until(|| !self.of_type(kind).is_empty()).await;
        self.of_type(kind).into_iter().next()
    }

    fn all(&self) -> String {
        self.lines.lock().unwrap().join("\n")
    }
}

fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            let rel = path.strip_prefix(base).unwrap().to_path_buf();
            if path.is_dir() {
                out.push((rel, b"<dir>".to_vec()));
                walk(base, &path, out);
            } else {
                out.push((rel, std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    if dir.exists() {
        walk(dir, dir, &mut out);
        out.sort();
    }
    out
}

async fn confirm_request_with(r: &Rig, tap: &Tap, via_bar: bool, text: &str) -> serde_json::Value {
    let resp = if via_bar {
        bar_send(r, text).await
    } else {
        send_text(r, text).await
    };
    assert!(
        matches!(resp, Response::Ok { .. }),
        "pedido deveria ser aceito: {resp:?}"
    );
    let ok = until(|| {
        r.daemon.state() == State::Confirming && !tap.of_type("confirm_request").is_empty()
    })
    .await;
    assert!(ok, "sem confirm_request; eventos: {}", tap.all());
    tap.first("confirm_request").await.unwrap()
}

#[tokio::test]
async fn t1_bar_sem_open_alterna_e_emite_true_depois_false() {
    let r = rig(Opts::default());
    let tap = Tap::new(&r).await;
    assert!(
        matches!(bar_toggle(&r).await, Response::Ok { .. }),
        "primeiro bar deveria ser aceito"
    );
    assert!(
        matches!(bar_toggle(&r).await, Response::Ok { .. }),
        "segundo bar deveria ser aceito"
    );
    assert!(
        until(|| tap.of_type("bar").len() == 2).await,
        "eventos bar: {}",
        tap.all()
    );
    let events = tap.of_type("bar");
    assert_eq!(events[0], serde_json::json!({"type": "bar", "open": true}));
    assert_eq!(events[1], serde_json::json!({"type": "bar", "open": false}));
}

#[tokio::test]
async fn t4_bar_send_digite_x_gera_mesmo_confirm_request_que_send() {
    let a = rig(Opts::default());
    let tap_a = Tap::new(&a).await;
    let via_send = confirm_request_with(&a, &tap_a, false, "digite X").await;

    let b = rig(Opts::default());
    let tap_b = Tap::new(&b).await;
    let via_bar = confirm_request_with(&b, &tap_b, true, "digite X").await;

    assert_eq!(via_send["name"], "type_text");
    assert_eq!(via_bar, via_send);
}

#[tokio::test]
async fn t5_bar_send_recusado_em_notes_e_meeting_sem_mudar_notas() {
    let r = rig(Opts {
        modes: true,
        notes: true,
    });

    let resp = bar_send(&r, "olá mundo").await;
    assert!(
        matches!(resp, Response::Ok { .. }),
        "bar_send deveria ser aceito em modo normal: {resp:?}"
    );
    wait_state(&r, State::Idle).await;
    let resp = bar_send(&r, "modo reunião").await;
    assert!(
        matches!(resp, Response::Error { .. }),
        "frase de controle de modo por bar_send deveria falhar em normal: {resp:?}"
    );
    assert_eq!(r.daemon.mode(), Mode::Normal);

    assert!(matches!(
        call(&r, Request::SetMode { mode: Mode::Notes }).await,
        Response::Ok { .. }
    ));
    assert_eq!(r.daemon.mode(), Mode::Notes);
    let antes = snapshot(&r.notes_dir);
    for text in ["texto que não pode virar nota", "modo normal"] {
        let resp = bar_send(&r, text).await;
        assert!(
            matches!(resp, Response::Error { .. }),
            "bar_send em notes deveria falhar para {text:?}: {resp:?}"
        );
        assert_eq!(r.daemon.mode(), Mode::Notes);
        assert_eq!(snapshot(&r.notes_dir), antes, "notas mudaram em {text:?}");
    }

    assert!(matches!(
        call(&r, Request::SetMode { mode: Mode::Meeting }).await,
        Response::Ok { .. }
    ));
    assert_eq!(r.daemon.mode(), Mode::Meeting);
    for text in ["texto que não pode passar", "sair do modo reunião"] {
        let resp = bar_send(&r, text).await;
        assert!(
            matches!(resp, Response::Error { .. }),
            "bar_send em meeting deveria falhar para {text:?}: {resp:?}"
        );
        assert_eq!(r.daemon.mode(), Mode::Meeting);
    }
    assert_eq!(snapshot(&r.notes_dir), antes, "notas mudaram em meeting");
}

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuf {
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
async fn t7_bar_send_aceito_nao_vaza_segredo_no_log_debug() {
    let logs = LogBuf::default();
    let _ = tracing::subscriber::set_global_default(tracing::subscriber::NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_env_filter(tracing_subscriber::EnvFilter::new("debug"))
            .finish(),
    );

    for resposta in ["sim", "não"] {
        let r = rig(Opts::default());
        let resp = bar_send(&r, "digite SEGREDO_XYZ").await;
        assert!(
            matches!(resp, Response::Ok { .. }),
            "bar_send deveria ser aceito antes de checar vazamento: {resp:?}"
        );
        assert!(
            until(|| r.daemon.state() == State::Confirming).await,
            "bar_send aceito deveria gerar pedido pendente"
        );
        send_text(&r, resposta).await;
        wait_state(&r, State::Idle).await;
    }

    let text = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert!(
        !text.is_empty(),
        "o capturador de log debug deveria ter recebido eventos"
    );
    assert!(
        !text.contains("SEGREDO_XYZ"),
        "SEGREDO_XYZ vazou no log debug do daemon:\n{text}"
    );
}

#[tokio::test]
async fn t12_bar_aberta_send_sim_executa_pendente_uma_vez() {
    let r = rig(Opts::default());
    let tap = Tap::new(&r).await;
    let resp = bar_open(&r, true).await;
    assert!(
        matches!(resp, Response::Ok { .. }),
        "abrir a barra deveria ser aceito: {resp:?}"
    );
    assert!(
        until(|| tap
            .of_type("bar")
            .iter()
            .any(|v| v["open"] == serde_json::json!(true)))
        .await,
        "faltou evento bar aberta: {}",
        tap.all()
    );

    send_text(&r, "fechar janela").await;
    wait_state(&r, State::Confirming).await;
    assert!(tap.first("confirm_request").await.is_some());

    send_text(&r, "sim").await;
    wait_state(&r, State::Idle).await;

    assert_eq!(
        *r.desk.dispatched.lock().unwrap(),
        1,
        "o sim não pode executar mais de uma vez"
    );
    let executed = tap
        .of_type("action")
        .into_iter()
        .filter(|a| a["name"] == "close_window" && a["status"] == "executed")
        .count();
    assert_eq!(executed, 1, "eventos: {}", tap.all());
}

async fn request_json(r: &Rig, body: &str) -> serde_json::Value {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut s = tokio::net::UnixStream::connect(&r.sock).await.unwrap();
    s.write_all(format!("{body}\n").as_bytes()).await.unwrap();
    let mut out = String::new();
    BufReader::new(s).read_line(&mut out).await.unwrap();
    serde_json::from_str(out.trim()).unwrap()
}

async fn pending_json(r: &Rig) -> serde_json::Value {
    request_json(r, r#"{"cmd":"pending"}"#).await
}

fn pending_field(resp: &serde_json::Value, key: &str) -> Option<String> {
    resp["fields"].as_array()?.iter().find_map(|f| {
        if f["key"].as_str() == Some(key) {
            Some(
                f["value"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| f["value"].to_string()),
            )
        } else {
            None
        }
    })
}

async fn open_pending(r: &Rig, phrase: &str) -> serde_json::Value {
    let resp = send_text(r, phrase).await;
    assert!(
        matches!(resp, Response::Ok { .. }),
        "pedido {phrase:?} deveria ser aceito: {resp:?}"
    );
    let ok = until(|| r.daemon.state() == State::Confirming).await;
    assert!(ok, "estado esperado Confirming para {phrase:?}");
    let p = pending_json(r).await;
    assert_eq!(
        p["type"], "pending",
        "pending deveria devolver o detalhe de {phrase:?}: {p}"
    );
    p
}

async fn deny_pending(r: &Rig) {
    let resp = send_text(r, "não").await;
    assert!(
        matches!(resp, Response::Ok { .. }),
        "resposta 'não' deveria ser aceita: {resp:?}"
    );
    wait_state(r, State::Idle).await;
}

#[tokio::test]
async fn t8_pending_devolve_id_nome_e_campos_do_pedido() {
    let r = rig(Opts::default());

    let sem = pending_json(&r).await;
    assert_eq!(
        sem["type"], "error",
        "pending sem pedido aberto deveria dar error: {sem}"
    );

    let p = open_pending(&r, "digite Olá mundo no navegador").await;
    assert_eq!(p["name"], "type_text");
    assert!(p["id"].as_u64().is_some(), "pending sem id: {p}");
    assert!(
        p["ttl_secs"].as_u64().is_some_and(|v| v > 0),
        "pending sem ttl_secs: {p}"
    );
    assert_eq!(
        pending_field(&p, "text").as_deref(),
        Some("Olá mundo"),
        "campos de type_text: {p}"
    );
    let alias = pending_field(&p, "alias")
        .unwrap_or_else(|| panic!("type_text sem campo alias: {p}"));
    assert!(
        alias.to_lowercase().contains("browser") || alias.to_lowercase().contains("navegador"),
        "alias inesperado em type_text: {alias:?} ({p})"
    );
    deny_pending(&r).await;

    let p = open_pending(&r, "digite Sem janela").await;
    assert_eq!(
        pending_field(&p, "text").as_deref(),
        Some("Sem janela"),
        "campos de type_text sem alias: {p}"
    );
    let janela_ativa = ["alias", "active_window", "janela_ativa", "window"]
        .iter()
        .any(|k| pending_field(&p, k).is_some());
    assert!(
        janela_ativa,
        "type_text sem campo de alias/janela ativa: {p}"
    );
    deny_pending(&r).await;

    let p = open_pending(&r, "preencha Nome com Ana").await;
    assert_eq!(p["name"], "fill_field");
    assert_eq!(pending_field(&p, "field").as_deref(), Some("Nome"), "{p}");
    assert_eq!(pending_field(&p, "value").as_deref(), Some("Ana"), "{p}");
    deny_pending(&r).await;

    let p = open_pending(&r, "clique em Enviar").await;
    assert_eq!(p["name"], "click_text");
    assert_eq!(pending_field(&p, "text").as_deref(), Some("Enviar"), "{p}");
    deny_pending(&r).await;

    let p = open_pending(&r, "salvar").await;
    assert_eq!(p["name"], "send_shortcut");
    assert_eq!(
        pending_field(&p, "shortcut").as_deref(),
        Some(Shortcut::Save.as_str()),
        "{p}"
    );
    deny_pending(&r).await;
}

#[tokio::test]
async fn t9_pending_nao_vaza_marcador_nos_eventos() {
    const MARCADOR: &str = "SEGREDO_XYZ";
    let r = rig(Opts::default());
    let tap = Tap::new(&r).await;

    for phrase in [
        "digite SEGREDO_XYZ",
        "clique em SEGREDO_XYZ",
        "preencha SEGREDO_XYZ com SEGREDO_XYZ",
        "digite SEGREDO_XYZ no navegador",
    ] {
        let resp = send_text(&r, phrase).await;
        assert!(
            matches!(resp, Response::Ok { .. }),
            "pedido {phrase:?} deveria ser aceito: {resp:?}"
        );
        let ok = until(|| {
            r.daemon.state() == State::Confirming && !tap.of_type("confirm_request").is_empty()
        })
        .await;
        assert!(ok, "sem confirm_request para {phrase:?}: {}", tap.all());

        let antes = tap.all();
        assert!(
            !antes.contains(MARCADOR),
            "evento vazou o marcador antes de pending em {phrase:?}:\n{antes}"
        );

        let p = pending_json(&r).await;
        assert_eq!(
            p["type"], "pending",
            "pending deveria responder o pedido de {phrase:?}: {p}"
        );
        assert!(
            p.to_string().contains(MARCADOR),
            "pending deveria devolver o marcador em {phrase:?}: {p}"
        );

        let depois = tap.all();
        assert!(
            !depois.contains(MARCADOR),
            "evento vazou o marcador depois de pending em {phrase:?}:\n{depois}"
        );

        let resp = send_text(&r, "não").await;
        assert!(
            matches!(resp, Response::Ok { .. }),
            "resposta 'não' deveria ser aceita em {phrase:?}: {resp:?}"
        );
        wait_state(&r, State::Idle).await;
        let fim = tap.all();
        assert!(
            !fim.contains(MARCADOR),
            "evento vazou o marcador após resolver {phrase:?}:\n{fim}"
        );
    }
}

#[tokio::test]
async fn t11_confirm_usa_id_exibido_e_recusa_id_anterior() {
    let r = rig(Opts::default());
    let tap = Tap::new(&r).await;

    let resp = send_text(&r, "digite Primeiro").await;
    assert!(
        matches!(resp, Response::Ok { .. }),
        "pedido deveria ser aceito: {resp:?}"
    );
    assert!(
        until(|| r.daemon.state() == State::Confirming).await,
        "estado esperado Confirming"
    );
    let p1 = pending_json(&r).await;
    assert_eq!(p1["type"], "pending", "pending indisponível: {p1}");
    let id1 = p1["id"]
        .as_u64()
        .unwrap_or_else(|| panic!("pending sem id: {p1}"));

    let ok = call(
        &r,
        Request::Confirm {
            accept: true,
            id: Some(id1),
        },
    )
    .await;
    assert!(
        matches!(ok, Response::Ok { .. }),
        "confirm com o id exibido deveria funcionar: {ok:?}"
    );
    wait_state(&r, State::Idle).await;
    assert!(
        until(|| tap
            .of_type("action")
            .iter()
            .any(|a| a["name"] == "type_text" && a["status"] == "executed"))
        .await,
        "ação confirmada não executou: {}",
        tap.all()
    );

    let resp = send_text(&r, "digite Segundo").await;
    assert!(
        matches!(resp, Response::Ok { .. }),
        "segundo pedido deveria ser aceito: {resp:?}"
    );
    assert!(
        until(|| r.daemon.state() == State::Confirming).await,
        "estado esperado Confirming"
    );
    let p2 = pending_json(&r).await;
    assert_eq!(p2["type"], "pending", "pending indisponível: {p2}");
    let id2 = p2["id"]
        .as_u64()
        .unwrap_or_else(|| panic!("pending sem id: {p2}"));
    assert_ne!(id2, id1, "o segundo pedido deveria ter outro id");

    let antigo = call(
        &r,
        Request::Confirm {
            accept: true,
            id: Some(id1),
        },
    )
    .await;
    assert!(
        matches!(antigo, Response::Error { .. }),
        "confirm com o id anterior deveria dar error: {antigo:?}"
    );

    let ok2 = call(
        &r,
        Request::Confirm {
            accept: true,
            id: Some(id2),
        },
    )
    .await;
    assert!(
        matches!(ok2, Response::Ok { .. }),
        "confirm com o id atual deveria funcionar: {ok2:?}"
    );
    wait_state(&r, State::Idle).await;
    assert!(
        until(|| tap
            .of_type("action")
            .iter()
            .filter(|a| a["name"] == "type_text" && a["status"] == "executed")
            .count()
            >= 2)
        .await,
        "segunda ação confirmada não executou: {}",
        tap.all()
    );
}

#[tokio::test]
async fn t13_ocultacao_temporaria_marca_hidden_so_no_evento_de_ocultar() {
    let r = rig(Opts::default());
    let tap = Tap::new(&r).await;
    assert!(matches!(bar_open(&r, true).await, Response::Ok { .. }));
    assert!(
        until(|| tap
            .of_type("bar")
            .iter()
            .any(|b| b["open"] == serde_json::json!(true)))
        .await,
        "abertura sem evento bar: {}",
        tap.all()
    );
    let aberto = tap
        .of_type("bar")
        .into_iter()
        .find(|b| b["open"] == serde_json::json!(true))
        .unwrap();
    assert!(
        !aberto.as_object().unwrap().contains_key("hidden"),
        "abertura não pode trazer hidden: {aberto}"
    );

    let resp = send_text(&r, "digite Olá").await;
    assert!(matches!(resp, Response::Ok { .. }), "{resp:?}");
    wait_state(&r, State::Confirming).await;
    send_text(&r, "sim").await;
    wait_state(&r, State::Idle).await;

    assert!(
        until(|| tap.of_type("bar").iter().any(
            |b| b["open"] == serde_json::json!(false) && b["hidden"] == serde_json::json!(true)
        ))
        .await,
        "ocultação temporária sem hidden=true: {}",
        tap.all()
    );
    assert!(
        until(|| tap
            .of_type("bar")
            .iter()
            .any(|b| b["open"] == serde_json::json!(true)
                && !b.as_object().unwrap().contains_key("hidden")))
        .await,
        "restauração sem bar aberto: {}",
        tap.all()
    );

    let antes_fechar = tap.of_type("bar").len();
    assert!(matches!(bar_open(&r, false).await, Response::Ok { .. }));
    assert!(
        until(|| tap.of_type("bar").len() > antes_fechar).await,
        "fechamento normal sem evento bar: {}",
        tap.all()
    );
    let fechado = tap.of_type("bar").pop().unwrap();
    assert_eq!(fechado["open"], serde_json::json!(false), "{fechado}");
    assert!(
        !fechado.as_object().unwrap().contains_key("hidden"),
        "fechamento normal não pode trazer hidden: {fechado}"
    );
}

#[tokio::test]
async fn t14_bar_send_recusa_frases_de_autonomia() {
    let r = rig(Opts::default());
    let antes = r.daemon.autonomy();
    for frase in [
        "modo simulação",
        "modo guia",
        "modo confirmar",
        "dry run mode",
        "guide mode",
        "confirm mode",
    ] {
        let resp = bar_send(&r, frase).await;
        assert!(
            matches!(resp, Response::Error { .. }),
            "bar_send deveria recusar autonomia {frase:?}: {resp:?}"
        );
        assert_eq!(r.daemon.autonomy(), antes, "autonomia mudou em {frase:?}");
        assert_eq!(r.daemon.state(), State::Idle, "estado mudou em {frase:?}");
    }
}
