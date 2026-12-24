//! `omasky release` (soltar a tecla): `client::release` contra o daemon em processo, com voz falsa.
//! T30, T31 e T32. Socket em tempdir; nada de Hyprland, rede nem `claude`.

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use omasky_core::client;
use omasky_core::config::Config;
use omasky_core::daemon::{Daemon, bind_socket};
use omasky_core::protocol::{Request, Response};
use omasky_core::state::State;
use omasky_ears::{EarsError, Stt};
use omasky_hands::{Executor, HandsError};
use omasky_mouth::{MouthError, Tts};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Voz falsa; com `gated`, o `finish` só volta depois de `gate.notify_one()`.
#[derive(Default)]
struct FakeStt {
    gated: bool,
    gate: Notify,
}

#[async_trait]
impl Stt for FakeStt {
    async fn start(&self) -> Result<u64, EarsError> {
        Ok(1)
    }
    async fn finish(&self, _s: u64, _t: &CancellationToken) -> Result<String, EarsError> {
        if self.gated {
            self.gate.notified().await;
        }
        Ok("olá mundo".into())
    }
    async fn cancel(&self) -> Result<(), EarsError> {
        Ok(())
    }
}

#[derive(Default)]
struct FakeTts {
    spoken: Mutex<Vec<String>>,
}

#[async_trait]
impl Tts for FakeTts {
    async fn speak(&self, text: &str, _t: &CancellationToken) -> Result<(), MouthError> {
        self.spoken.lock().unwrap().push(text.to_string());
        Ok(())
    }
}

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

struct Rig {
    sock: PathBuf,
    stt: Arc<FakeStt>,
    tts: Arc<FakeTts>,
    daemon: Arc<Daemon>,
    dir: tempfile::TempDir,
}

fn rig(gated: bool) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("omasky/omasky.sock");
    let stt = Arc::new(FakeStt {
        gated,
        ..FakeStt::default()
    });
    let tts = Arc::new(FakeTts::default());
    let daemon = Arc::new(Daemon::new(
        Config::default(),
        stt.clone(),
        tts.clone(),
        Arc::new(FakeExec),
    ));
    let (listener, uid) = bind_socket(&sock).unwrap();
    tokio::spawn(daemon.clone().serve(listener, uid));
    Rig {
        sock,
        stt,
        tts,
        daemon,
        dir,
    }
}

async fn wait_state(r: &Rig, want: State) {
    for _ in 0..200 {
        if r.daemon.state() == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("estado esperado {want:?}, atual {:?}", r.daemon.state());
}

const ATTEMPTS: u32 = 8;
const DELAY: Duration = Duration::from_millis(150);

#[tokio::test]
async fn release_para_a_gravacao_e_processa() {
    let r = rig(true);
    client::request(&r.sock, &Request::Listen).await.unwrap();
    assert_eq!(r.daemon.state(), State::Listening);

    let resp = client::release(&r.sock, ATTEMPTS, DELAY).await.unwrap();
    assert!(matches!(resp, Some(Response::Ok { .. })), "{resp:?}");
    assert_eq!(r.daemon.state(), State::Transcribing);

    r.stt.gate.notify_one();
    wait_state(&r, State::Idle).await;
    assert_eq!(*r.tts.spoken.lock().unwrap(), vec!["Você disse: olá mundo"]);
}

#[tokio::test]
async fn release_antes_do_listen_espera_e_para() {
    let r = rig(true);
    let started = Instant::now();
    let sock = r.sock.clone();
    let release = tokio::spawn(async move { client::release(&sock, ATTEMPTS, DELAY).await });

    tokio::time::sleep(Duration::from_millis(300)).await;
    client::request(&r.sock, &Request::Listen).await.unwrap();

    let resp = release.await.unwrap().unwrap();
    assert!(matches!(resp, Some(Response::Ok { .. })), "{resp:?}");
    assert!(
        started.elapsed() <= Duration::from_millis(1500),
        "demorou {:?}",
        started.elapsed()
    );
    assert_eq!(r.daemon.state(), State::Transcribing);
    r.stt.gate.notify_one();
    wait_state(&r, State::Idle).await;
}

#[tokio::test]
async fn release_sem_gravacao_sai_sem_erro() {
    let r = rig(false);
    // A biblioteca devolve None depois das tentativas.
    let resp = client::release(&r.sock, 2, Duration::from_millis(10))
        .await
        .unwrap();
    assert!(resp.is_none(), "{resp:?}");

    // E o processo `omasky release` sai 0, sem stdout nem stderr, em até 2 s.
    let run = r.dir.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let sock = r.dir.path().join("run/omasky/omasky.sock");
    let (listener, uid) = bind_socket(&sock).unwrap();
    tokio::spawn(r.daemon.clone().serve(listener, uid));
    let root = r.dir.path().to_path_buf();
    let started = Instant::now();
    let out = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_omasky"))
            .arg("release")
            .env_clear()
            .env("HOME", &root)
            .env("XDG_CONFIG_HOME", &root)
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("PATH", root.join("bin"))
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        started.elapsed() <= Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
}

#[tokio::test]
async fn release_desiste_se_o_daemon_nao_responde() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("omasky.sock");
    let listener = tokio::net::UnixListener::bind(&sock).unwrap();
    let server = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop(stream);
        }
    });
    let started = Instant::now();
    let err = client::release(&sock, 1, Duration::from_millis(10))
        .await
        .unwrap_err();
    server.abort();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "demorou {:?}",
        started.elapsed()
    );
    assert!(err.to_string().contains("não respondeu"), "{err}");
}
