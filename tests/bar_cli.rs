//! `omasky bar ...` como processo (T2 e T6): daemon real com HOME/XDG/PATH isolados
//! em tempdir e um `bar request` que fala pelo stdin, nunca pelo argv.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use omasky_core::protocol::MAX_LINE;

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

    fn run_stdin(&self, args: &[&str], input: &[u8]) -> Output {
        let mut child = self
            .cmd(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let mut stdin = child.stdin.take().unwrap();
            let _ = stdin.write_all(input);
        }
        child.wait_with_output().unwrap()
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
    let config_path = root.join("omasky/config.toml");
    std::fs::write(&config_path, config).unwrap();
    std::fs::set_permissions(&config_path, std::fs::Permissions::from_mode(0o600)).unwrap();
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
        assert!(until(|| env.run(&["status"]).status.success()), "o daemon não subiu");
        d
    }

    fn quit(mut self) -> String {
        let _ = self.env.run(&["quit"]);
        let _ = self.child.wait();
        let mut out = String::new();
        if let Some(mut s) = self.child.stdout.take() {
            let _ = std::io::Read::read_to_string(&mut s, &mut out);
        }
        if let Some(mut s) = self.child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut s, &mut out);
        }
        out
    }
}

impl Drop for Daemon<'_> {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Exige recusa com motivo próprio (não o erro de subcomando desconhecido nem falha de conexão).
fn assert_refused(out: &Output, label: &str, terms: &[&str]) {
    let so = text(&out.stdout);
    let se = text(&out.stderr);
    let low = se.to_lowercase();
    assert!(
        !out.status.success(),
        "{label}: deveria falhar; stdout={so:?} stderr={se:?}"
    );
    assert!(
        !low.contains("unrecognized subcommand"),
        "{label}: o subcomando `bar request` precisa existir: {se}"
    );
    assert!(
        !low.contains("não está rodando")
            && !low.contains("conectar em")
            && !low.contains("socket"),
        "{label}: a recusa não pode tentar falar com o daemon: {se}"
    );
    assert!(
        terms.iter().any(|t| low.contains(&t.to_lowercase())),
        "{label}: mensagem sem a indicação esperada ({terms:?}): {se}"
    );
}

// T2 (CA2)
#[test]
fn t2_bar_toggle_com_overlay_desligado_falha_citando_overlay() {
    let e = env("[overlay]\nenabled = false\n");
    let d = Daemon::start(&e);
    let out = e.run(&["bar", "toggle"]);
    let se = text(&out.stderr);
    assert_ne!(out.status.code(), Some(0), "bar toggle deveria falhar: {se}");
    assert!(
        se.contains("[overlay]"),
        "a recusa deveria citar [overlay]: {se}"
    );
    let _ = d.quit();
}

// T6 (CA6)
#[test]
fn t6_bar_request_le_stdin_e_recusa_pedidos_invalidos_sem_chegar_ao_daemon() {
    let e = env("[overlay]\nenabled = true\n");

    // Recusas antes de qualquer conexão (sem daemon rodando ainda).
    let out = e.run_stdin(&["bar", "request"], b"{\"cmd\":\"quit\"}\n");
    assert_refused(
        &out,
        "quit fora da lista",
        &["recus", "aceit", "permit", "lista", "inválid", "invalid", "quit"],
    );

    let out = e.run_stdin(&["bar", "request"], b"\n");
    assert_refused(
        &out,
        "linha vazia",
        &["vazi", "linha", "pedido", "json", "inválid", "invalid"],
    );

    let out = e.run_stdin(&["bar", "request"], b"{isto nao e json}\n");
    assert_refused(
        &out,
        "JSON inválido",
        &["json", "inválid", "invalid", "parse", "pedido", "linha"],
    );

    let big = format!(
        "{{\"cmd\":\"bar\",\"padding\":\"{}\"}}\n",
        "a".repeat(MAX_LINE + 1024)
    );
    let out = e.run_stdin(&["bar", "request"], big.as_bytes());
    assert_refused(
        &out,
        "linha acima de MAX_LINE",
        &["teto", "limite", "tamanho", "grande", "long", "max_line", "linha"],
    );

    // Com o daemon real: o pedido vem do stdin e o texto não vai no argv.
    let mut d = Daemon::start(&e);
    let marker = "modo reunião";
    let body = serde_json::json!({"cmd": "bar_send", "text": marker}).to_string();
    let out = e.run_stdin(&["bar", "request"], format!("{body}\n").as_bytes());
    let so = text(&out.stdout);
    let se = text(&out.stderr);
    let resp: serde_json::Value = serde_json::from_str(so.trim())
        .unwrap_or_else(|_| panic!("bar request deveria imprimir JSON: stdout={so:?} stderr={se:?}"));
    assert_eq!(resp["type"], "error", "resposta inesperada: {resp}");
    assert!(
        resp["message"]
            .as_str()
            .is_some_and(|m| m.contains("frase de controle") || m.contains("barra")),
        "o daemon deveria ter processado o texto do stdin: {resp}"
    );

    // `quit` recusado também com o daemon rodando: ele continua vivo.
    let out = e.run_stdin(&["bar", "request"], b"{\"cmd\":\"quit\"}\n");
    assert_refused(
        &out,
        "quit com daemon rodando",
        &["recus", "aceit", "permit", "lista", "inválid", "invalid", "quit"],
    );
    assert!(
        e.run(&["status"]).status.success(),
        "o pedido recusado não pode encerrar o daemon"
    );
    assert!(d.child.try_wait().unwrap().is_none(), "o processo do daemon saiu");
    let _ = d.quit();
}
