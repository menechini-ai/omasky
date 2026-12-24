//! `omasky reload` como processo (T19, CA12/D4): o daemon real reconstrói em processo,
//! mantém PID e socket, recusa fora de Idle/normal e preserva o anterior quando o TOML quebra.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

const MODES: &str = "[modes]\nenabled = true\n";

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
        self.cmd(args).output().unwrap()
    }

    fn config(&self, text: &str) {
        std::fs::write(self.root().join("omasky/config.toml"), text).unwrap();
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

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
    std::fs::set_permissions(
        root.join("omasky/config.toml"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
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
        let mut err = String::new();
        if let Some(mut s) = self.child.stdout.take() {
            let _ = std::io::Read::read_to_string(&mut s, &mut err);
        }
        if let Some(mut s) = self.child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut s, &mut err);
        }
        err
    }
}

impl Drop for Daemon<'_> {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn reload_reconstroi_em_processo_mantem_pid_socket_e_preserva_anterior_em_erro() {
    let e = env("");
    let mut d = Daemon::start(&e);
    let pid = d.child.id();
    let sock = e.root().join("run/omasky/omasky.sock");
    let ino = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&sock).unwrap().ino()
    };

    // config nova com modos ligados: antes do reload, `mode meeting` é recusado
    assert_eq!(e.run(&["mode", "meeting"]).status.code(), Some(1));
    e.config(MODES);
    let out = e.run(&["reload"]);
    let so = text(&out.stdout);
    let se = text(&out.stderr);
    assert!(out.status.success(), "{so}\n{se}");
    assert!(so.contains("recarregando"), "{so}");
    assert!(
        until(|| e.run(&["mode", "meeting"]).status.success()),
        "o daemon reconstruído deveria aceitar o modo reunião"
    );
    let so = text(&e.run(&["status"]).stdout);
    assert!(so.contains("modo: meeting"), "{so}");
    // mesmo processo e mesmo socket: nada foi reexecutado nem religado
    assert_eq!(d.child.id(), pid);
    assert!(d.child.try_wait().unwrap().is_none(), "o processo não pode sair");
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(&sock).unwrap().ino(), ino, "socket mudou");
    }
    assert!(e.run(&["mode", "normal"]).status.success());

    // TOML inválido: o reload é aceito, a reconstrução falha e o daemon anterior fica
    e.config("isto = [\n");
    let out = e.run(&["reload"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(until(|| e.run(&["status"]).status.success()));
    assert_eq!(d.child.id(), pid);
    assert!(d.child.try_wait().unwrap().is_none(), "o processo não pode sair");
    assert!(
        e.run(&["mode", "meeting"]).status.success(),
        "o daemon anterior deveria continuar válido"
    );
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(&sock).unwrap().ino(), ino, "socket mudou");
    }
    assert!(e.run(&["mode", "normal"]).status.success());

    // corrigindo o TOML, um novo reload volta a reconstruir
    e.config(MODES);
    assert!(e.run(&["reload"]).status.success());
    assert!(
        until(|| e.run(&["mode", "meeting"]).status.success()),
        "novo reload depois do erro deveria reconstruir"
    );
    let err = d.quit();
    assert!(
        err.contains("recarregamento falhou") && err.contains("mantendo o daemon anterior"),
        "log esperado: {err}"
    );
    assert!(
        std::fs::metadata(&sock).is_err(),
        "o socket deve ser removido no encerramento"
    );
}

#[test]
fn reload_recusa_fora_de_idle_ou_normal_com_frase_fixa() {
    let e = env(&format!("{MODES}[modes.notes]\nenabled = true\n"));
    let d = Daemon::start(&e);
    // em reunião o daemon está idle, mas o modo não é normal
    assert!(e.run(&["mode", "meeting"]).status.success());
    let out = e.run(&["reload"]);
    let se = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{se}");
    assert!(
        se.contains("não dá para recarregar em modo reunião ou notas"),
        "{se}"
    );
    assert!(e.run(&["mode", "normal"]).status.success());
    let out = e.run(&["reload"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("recarregando"));
    let _ = d.quit();
}
