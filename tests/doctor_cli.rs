//! `omasky doctor` como processo (T46 a T51): HOME, XDG e PATH isolados em tempdir, binários
//! falsos. Nunca toca o HOME real.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

const SENTINELA_CHAVE: &str = "sk-sentinela-do-teste-doctor";
const SENTINELA_SENHA: &str = "senha-sentinela-na-url";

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
            .env("OMASKY_BINDINGS", self.root().join("bindings.lua"))
            .env("OMASKY_OMARCHY_HELPERS", self.root().join("helpers.lua"))
            .env("PATH", self.root().join("bin"));
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn fake_bin(dir: &Path, name: &str) {
    let path = dir.join(name);
    std::fs::write(&path, "#!/bin/sh\necho 1.0\n").unwrap();
    chmod(&path, 0o700);
}

/// Ambiente saudável: pastas 0700, `superwhisper` e `edge-tts` falsos, `config` em config.toml.
fn env(config: &str) -> Env {
    let e = Env {
        dir: tempfile::tempdir().unwrap(),
    };
    let root = e.root();
    for d in ["omasky", "bin", "run"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
        chmod(&root.join(d), 0o700);
    }
    chmod(root, 0o700);
    // O padrão do edge-tts é o venv do usuário; aqui ele aponta para o binário falso.
    let mouth = format!(
        "[mouth]\nedge_command = \"{}\"\n",
        root.join("bin/edge-tts").display()
    );
    std::fs::write(root.join("omasky/config.toml"), format!("{mouth}{config}")).unwrap();
    chmod(&root.join("omasky/config.toml"), 0o600);
    for b in ["superwhisper", "edge-tts"] {
        fake_bin(&root.join("bin"), b);
    }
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
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let d = Daemon { env, child };
        assert!(
            until(|| env.run(&["status"]).status.success()),
            "o daemon não subiu"
        );
        d
    }
}

impl Drop for Daemon<'_> {
    fn drop(&mut self) {
        let _ = self.env.run(&["quit"]);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Árvore inteira (caminho, modo, conteúdo ou destino do link), em ordem.
fn snapshot(root: &Path) -> Vec<(PathBuf, u32, Vec<u8>)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, u32, Vec<u8>)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for p in entries {
            let m = std::fs::symlink_metadata(&p).unwrap();
            let body = if m.is_file() {
                std::fs::read(&p).unwrap()
            } else {
                Vec::new()
            };
            out.push((p.clone(), m.permissions().mode(), body));
            if m.is_dir() {
                walk(&p, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

#[test]
fn doctor_saudavel_sai_0_com_avisos() {
    let e = env("");
    let out = e.run(&["doctor"]);
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{so}\n{se}");
    assert!(!so.contains("[FALHA]"), "{so}");
    assert!(so.contains("[aviso]"), "{so}");
    assert!(so.contains("daemon fora do ar"), "{so}");
}

#[test]
fn doctor_com_critico_sai_1() {
    let e = env("[modes.notes]\nenabled = true\n");
    let out = e.run(&["doctor"]);
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{so}\n{se}");
    assert!(so.contains("[FALHA]"), "{so}");
}

#[test]
fn doctor_saida_em_portugues_sem_segredo() {
    let e = env("");
    std::fs::write(
        e.root().join("omasky/providers.toml"),
        format!(
            "[providers.remoto]\nprotocol = \"openai\"\nbase_url = \"http://usuario:{SENTINELA_SENHA}@exemplo.invalid/v1\"\napi_key_env = \"OMASKY_TESTE_CHAVE\"\nmodel = \"m\"\n"
        ),
    )
    .unwrap();
    chmod(&e.root().join("omasky/providers.toml"), 0o600);
    let out = e
        .cmd(&["doctor"])
        .env("OMASKY_TESTE_CHAVE", SENTINELA_CHAVE)
        .output()
        .unwrap();
    let all = format!("{}\n{}", text(&out.stdout), text(&out.stderr));
    assert!(!all.contains(SENTINELA_CHAVE), "{all}");
    assert!(!all.contains(SENTINELA_SENHA), "{all}");
    assert!(!all.contains("exemplo.invalid"), "{all}");
    for rotulo in ["[ok]", "[aviso]", "daemon", "Permissões", "Providers"] {
        assert!(all.contains(rotulo), "falta {rotulo}: {all}");
    }
    assert!(all.contains("remoto"), "o provider deve aparecer: {all}");
}

#[test]
fn doctor_com_daemon_mostra_estado_modo_overlay() {
    let e = env("[modes]\nenabled = true\n");
    let d = Daemon::start(&e);
    let out = e.run(&["doctor"]);
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    drop(d);
    assert_eq!(out.status.code(), Some(0), "{so}\n{se}");
    assert!(so.contains("daemon no ar"), "{so}");
    for campo in ["estado", "modo: normal", "overlay"] {
        assert!(so.contains(campo), "falta {campo}: {so}");
    }
    assert!(!so.contains("modo: modo:"), "rótulo duplicado: {so}");
    assert!(!so.contains("overlay: overlay:"), "rótulo duplicado: {so}");
}

#[test]
fn doctor_nao_altera_o_ambiente() {
    let e = env("");
    let antes = snapshot(e.root());
    let out = e.run(&["doctor"]);
    assert!(out.status.code().is_some(), "{out:?}");
    assert!(text(&out.stdout).contains("=="), "{out:?}");
    assert_eq!(antes, snapshot(e.root()));
    for criado in ["data", "state", "run/omasky", "run/omasky.sock"] {
        assert!(!e.root().join(criado).exists(), "criou {criado}");
    }
}

#[test]
fn doctor_argumento_invalido_sai_2() {
    // Sem daemon e sem runtime: se o CLI tentasse conectar, nada indicaria uso errado.
    let e = env("");
    let out = e.run(&["doctor", "--foo"]);
    let se = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{se}");
    assert!(text(&out.stdout).is_empty(), "{out:?}");
    assert!(!e.root().join("run/omasky").exists());
    assert!(!se.contains("socket"), "{se}");
}

// T12 / CA16
#[test]
fn doctor_autonomia_dry_run() {
    let e = env("[autonomy]\nmode = \"dry-run\"\n");
    let out = e.run(&["doctor"]);
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{so}\n{se}");
    assert!(so.contains("autonomia: dry-run"), "{so}");
}

// T12 / CA16
#[test]
fn doctor_autonomia_desconhecida_avisa_e_mostra_confirm() {
    let e = env("[autonomy]\nmode = \"turbo\"\n");
    let out = e.run(&["doctor"]);
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{so}\n{se}");
    let linha = so
        .lines()
        .find(|l| l.contains("autonomia"))
        .unwrap_or_else(|| panic!("sem linha de autonomia: {so}"));
    assert!(linha.contains("[aviso]"), "{linha}\n{so}");
    assert!(linha.contains("confirm"), "{linha}\n{so}");
}
