//! `omasky overlay ...` como processo: daemon real com HOME e XDG isolados em tempdir e um
//! `qs` falso no PATH. Nunca toca a config real nem inicia o Quickshell de verdade.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

const ENABLED: &str = "[overlay]\nenabled = true\n";

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_omasky"));
        c.args(args)
            .env_clear()
            .env("HOME", self.root())
            .env("XDG_CONFIG_HOME", self.root())
            .env("XDG_DATA_HOME", self.root().join("data"))
            .env("XDG_STATE_HOME", self.root().join("state"))
            .env("XDG_RUNTIME_DIR", self.root().join("run"))
            .env("PATH", self.root().join("bin"));
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).stdin(Stdio::null()).output().unwrap()
    }

    /// Pasta onde o `install` padrão põe o overlay.
    fn installed(&self) -> PathBuf {
        self.root().join("data/omasky/overlay")
    }

    fn pid_file(&self) -> PathBuf {
        self.root().join("qs.pid")
    }

    fn qs_pid(&self) -> Option<String> {
        std::fs::read_to_string(self.pid_file())
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// `overlay install --yes` com a fonte real do repositório.
    fn install(&self) {
        let out = self.run(&["overlay", "install", "--yes"]);
        assert!(out.status.success(), "install: {}", text(&out.stderr));
        assert!(self.installed().join("shell.qml").is_file());
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `config` é o config.toml; HOME, XDG e PATH ficam no tempdir, com um `qs` falso.
/// O falso grava o próprio pid e dorme (o `exec` mantém o pid e o grupo).
fn env(config: &str) -> Env {
    let e = Env {
        dir: tempfile::tempdir().unwrap(),
    };
    let root = e.root();
    for d in ["omasky", "bin", "run"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("omasky/config.toml"), config).unwrap();
    let qs = root.join("bin/qs");
    std::fs::write(
        &qs,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nexec /usr/bin/sleep 60\n",
            e.pid_file().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&qs, std::fs::Permissions::from_mode(0o755)).unwrap();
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

fn alive(pid: &str) -> bool {
    Path::new("/proc").join(pid).exists()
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
        if let Some(pid) = self.env.qs_pid().filter(|p| alive(p)) {
            let _ = Command::new("/usr/bin/kill")
                .args(["-TERM", &pid])
                .stderr(Stdio::null())
                .status();
        }
    }
}

#[test]
fn overlay_on_status_off_pelo_daemon() {
    let e = env(ENABLED);
    // Sem o overlay instalado o autostart só avisa; `on` vem depois do install.
    let d = Daemon::start(&e);
    e.install();
    for (arg, esperado) in [
        ("status", "overlay: off"),
        ("on", "overlay: on"),
        ("status", "overlay: on"),
        ("on", "overlay: on"),
        ("off", "overlay: off"),
        ("status", "overlay: off"),
    ] {
        let out = e.run(&["overlay", arg]);
        let (so, se) = (text(&out.stdout), text(&out.stderr));
        assert_eq!(out.status.code(), Some(0), "{arg}: {so}\n{se}");
        assert!(so.contains(esperado), "{arg}: {so}");
        if arg == "on" {
            assert!(until(|| e.qs_pid().is_some()), "o qs falso não iniciou");
        }
    }
    d.quit();
}

#[test]
fn overlay_com_config_desligada_falha() {
    let e = env("");
    let d = Daemon::start(&e);
    let out = e.run(&["overlay", "on"]);
    let se = text(&out.stderr);
    assert!(!out.status.success(), "{se}");
    assert!(se.contains("[overlay] enabled"), "{se}");
    assert!(e.qs_pid().is_none(), "nenhum processo deveria iniciar");
    d.quit();
}

#[test]
fn overlay_argumento_invalido_falha_sem_daemon() {
    // Sem daemon: se o CLI tentasse conectar, o erro seria de conexão e não de uso.
    let e = env(ENABLED);
    let out = e.run(&["overlay", "talvez"]);
    let se = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{se}");
    assert!(!e.root().join("run/omasky").exists());
    assert!(!se.contains("socket"), "{se}");
}

#[test]
fn overlay_install_copia_pula_tests_e_nao_sobrescreve() {
    let e = env("");
    let from = e.root().join("fonte");
    std::fs::create_dir_all(from.join("tests")).unwrap();
    std::fs::write(from.join("shell.qml"), "Item {}\n").unwrap();
    std::fs::write(from.join("Model.js"), "var a = 1;\n").unwrap();
    std::fs::write(from.join("tests/events.jsonl"), "{}\n").unwrap();
    let dest = e.root().join("destino/overlay");
    let args = |extra: &str| {
        e.run(&[
            "overlay",
            "install",
            extra,
            "--from",
            from.to_str().unwrap(),
            "--dest",
            dest.to_str().unwrap(),
        ])
    };

    let out = args("--yes");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        std::fs::read_to_string(dest.join("shell.qml")).unwrap(),
        "Item {}\n"
    );
    assert!(dest.join("Model.js").is_file());
    assert!(!dest.join("tests").exists(), "tests/ não deve ser copiado");

    std::fs::write(dest.join("shell.qml"), "editado pelo usuário\n").unwrap();
    let out = args("--yes");
    let se = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{se}");
    assert!(se.contains("não será sobrescrito"), "{se}");
    assert_eq!(
        std::fs::read_to_string(dest.join("shell.qml")).unwrap(),
        "editado pelo usuário\n"
    );

    // A fonte sem `shell.qml` não é um overlay.
    std::fs::remove_file(from.join("shell.qml")).unwrap();
    let outro = e.root().join("outro/overlay");
    let out = e.run(&[
        "overlay",
        "install",
        "--yes",
        "--from",
        from.to_str().unwrap(),
        "--dest",
        outro.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("shell.qml"));
    assert!(!outro.exists());
}

#[test]
fn overlay_install_ignora_dotfiles_e_extensoes_desconhecidas_na_raiz() {
    let e = env("");
    let from = e.root().join("fonte");
    std::fs::create_dir_all(from.join(".git")).unwrap();
    std::fs::create_dir_all(from.join("sub")).unwrap();
    std::fs::write(from.join("shell.qml"), "Item {}\n").unwrap();
    std::fs::write(from.join("Model.js"), "var a = 1;\n").unwrap();
    std::fs::write(from.join("README.md"), "ok\n").unwrap();
    std::fs::write(from.join(".env"), "SEGREDO=1\n").unwrap();
    std::fs::write(from.join(".swp.qml"), "x\n").unwrap();
    std::fs::write(from.join(".git/config"), "x\n").unwrap();
    std::fs::write(from.join("notas.bak"), "x\n").unwrap();
    std::fs::write(from.join("run.sh"), "x\n").unwrap();
    std::fs::write(from.join("sub/.oculto"), "x\n").unwrap();
    std::fs::write(from.join("sub/Extra.qml"), "x\n").unwrap();
    let dest = e.root().join("destino/overlay");
    let out = e.run(&[
        "overlay",
        "install",
        "--yes",
        "--from",
        from.to_str().unwrap(),
        "--dest",
        dest.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    for ok in ["shell.qml", "Model.js", "README.md", "sub/Extra.qml"] {
        assert!(dest.join(ok).is_file(), "{ok} deveria ser copiado");
    }
    for no in [
        ".env",
        ".swp.qml",
        ".git",
        "notas.bak",
        "run.sh",
        "sub/.oculto",
    ] {
        assert!(!dest.join(no).exists(), "{no} não deveria ser copiado");
    }
}

#[test]
fn start_liga_o_overlay_e_o_encerra_ao_sair() {
    let e = env(ENABLED);
    e.install();
    let d = Daemon::start(&e);
    assert!(until(|| e.qs_pid().is_some()), "o qs falso não iniciou");
    let pid = e.qs_pid().unwrap();
    assert!(alive(&pid));
    let out = e.run(&["overlay", "status"]);
    assert!(text(&out.stdout).contains("overlay: on"));
    d.quit();
    assert!(until(|| !alive(&pid)), "o qs falso sobrou após o quit");
}

#[test]
fn start_registra_aviso_do_overlay() {
    let e = env(ENABLED);
    let log = Daemon::start(&e).quit();
    assert!(log.contains("o overlay mostra na tela"), "{log}");
    assert!(log.contains("só em memória"), "{log}");

    let e = env("");
    let log = Daemon::start(&e).quit();
    assert!(!log.contains("o overlay mostra na tela"), "{log}");
}
