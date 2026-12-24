//! `omasky mode ...` como processo: daemon real com HOME e XDG isolados em tempdir.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

const MODES: &str = "[modes]\nenabled = true\n";
const MODES_NOTES: &str = "[modes]\nenabled = true\n[modes.notes]\nenabled = true\n";

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn cmd(&self, args: &[&str]) -> Command {
        self.cmd_with_path(args, &self.root().join("bin"))
    }

    fn cmd_with_path(&self, args: &[&str], path: &Path) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_omasky"));
        c.args(args)
            .env_clear()
            .env("HOME", self.root())
            .env("XDG_CONFIG_HOME", self.root())
            .env("XDG_DATA_HOME", self.root().join("data"))
            .env("XDG_STATE_HOME", self.root().join("state"))
            .env("XDG_RUNTIME_DIR", self.root().join("run"))
            .env("PATH", path);
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `config` é o conteúdo do config.toml; HOME, XDG e PATH ficam isolados no tempdir.
fn env(config: &str) -> Env {
    let e = Env {
        dir: tempfile::tempdir().unwrap(),
    };
    let root = e.root();
    std::fs::create_dir_all(root.join("omasky")).unwrap();
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::create_dir_all(root.join("run")).unwrap();
    std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("omasky/config.toml"), config).unwrap();
    e
}

fn until(mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..100 {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Daemon real; encerra no fim (ou se o teste falhar).
struct Daemon<'a> {
    env: &'a Env,
    child: Child,
}

impl<'a> Daemon<'a> {
    fn start(env: &'a Env) -> Self {
        let child = env
            .cmd(&["start"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let d = Daemon { env, child };
        assert!(
            until(|| env.run(&["status"]).status.success()),
            "o daemon não subiu"
        );
        d
    }

    fn quit(mut self) -> String {
        let _ = self.env.run(&["quit"]);
        let _ = self.child.wait();
        let (mut out, mut err) = (String::new(), String::new());
        if let Some(mut s) = self.child.stdout.take() {
            let _ = std::io::Read::read_to_string(&mut s, &mut out);
        }
        if let Some(mut s) = self.child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut s, &mut err);
        }
        format!("{out}\n{err}")
    }
}

impl Drop for Daemon<'_> {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mode_troca_e_mostra_pelo_daemon() {
    let e = env(MODES);
    let d = Daemon::start(&e);
    for (arg, esperado) in [
        ("status", "modo: normal"),
        ("meeting", "modo: meeting"),
        ("status", "modo: meeting"),
        ("normal", "modo: normal"),
    ] {
        let out = e.run(&["mode", arg]);
        let (so, se) = (text(&out.stdout), text(&out.stderr));
        assert_eq!(out.status.code(), Some(0), "{arg}: {so}\n{se}");
        assert!(so.contains(esperado), "{arg}: {so}");
    }
    d.quit();
}

#[test]
fn mode_com_modos_desligados_falha() {
    let e = env("");
    let d = Daemon::start(&e);
    let out = e.run(&["mode", "meeting"]);
    let se = text(&out.stderr);
    assert!(!out.status.success(), "{se}");
    assert!(se.contains("[modes] enabled"), "{se}");
    d.quit();
}

#[test]
fn mode_argumento_invalido_falha_sem_daemon() {
    // Sem daemon: se o CLI tentasse conectar, o erro seria de conexão e não de uso.
    let e = env(MODES);
    let out = e.run(&["mode", "reuniao"]);
    let se = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{se}");
    assert!(!e.root().join("run/omasky").exists());
    assert!(!se.contains("socket"), "{se}");
}

#[test]
fn start_registra_avisos_de_privacidade_dos_modos() {
    let e = env(MODES);
    let log = Daemon::start(&e).quit();
    assert!(log.contains("não é gravação"), "{log}");
    assert!(!log.contains("nunca apaga"), "{log}");

    let e = env(MODES_NOTES);
    let log = Daemon::start(&e).quit();
    assert!(log.contains("não é gravação"), "{log}");
    assert!(log.contains("nunca apaga"), "{log}");
    assert!(log.contains("AAAA-MM-DD.md"), "{log}");

    let e = env("");
    let log = Daemon::start(&e).quit();
    assert!(!log.contains("não é gravação"), "{log}");
    assert!(!log.contains("nunca apaga"), "{log}");
}

#[test]
fn intents_list_mostra_as_frases_de_modo() {
    let e = env("");
    let out = e.run(&["intents", "list"]);
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{so}");
    for nome in ["modo_reuniao", "modo_notas", "modo_normal"] {
        let l = so.lines().find(|l| l.starts_with(nome)).unwrap_or("");
        assert!(l.contains("(modo)"), "{nome}: {so}");
    }
    assert!(so.contains("modo reuniao"), "{so}");
}
