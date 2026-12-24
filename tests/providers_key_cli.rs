//! `providers list` e `omasky doctor` com `api_key` literal (T6): HOME, XDG e PATH
//! isolados em tempdir. Nunca toca o HOME real nem opencode.json.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const SENTINELA: &str = "SEGREDO-XYZ";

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

    fn run_stdin(&self, args: &[&str], input: &str) -> Output {
        self.run_stdin_with_env(args, input, &[])
    }

    fn run_stdin_with_env(&self, args: &[&str], input: &str, envs: &[(&str, &str)]) -> Output {
        use std::io::Write;
        let mut c = self.cmd(args);
        for (k, v) in envs {
            c.env(k, v);
        }
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        child.wait_with_output().unwrap()
    }

    fn providers(&self, text: &str, mode: u32) {
        let path = self.root().join("omasky/providers.toml");
        std::fs::write(&path, text).unwrap();
        chmod(&path, mode);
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

/// `secret-tool` falso: em `store`, grava a chave recebida pela entrada padrão; nas demais
/// operações, responde "não encontrada".
fn fake_secret_tool(dir: &Path, captured: &Path) {
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"store\" ]; then\n  /usr/bin/cat > \"{}\"\n  exit 0\nfi\nexit 1\n",
        captured.display()
    );
    let path = dir.join("secret-tool");
    std::fs::write(&path, script).unwrap();
    chmod(&path, 0o700);
}

/// Três formas de `providers.toml` inválido, todas com a chave sentinela no texto.
fn arquivos_invalidos() -> Vec<(&'static str, String)> {
    let base = "[providers.remoto]\nname = \"R\"\nprotocol = \"openai-chat\"\n\
                base_url = \"https://api.exemplo.test/v1\"\n\
                default_model = \"m\"\n";
    vec![
        (
            "campo desconhecido",
            format!("{base}campo_desconhecido = \"{SENTINELA}\"\n"),
        ),
        (
            "erro de sintaxe",
            format!("{base}api_key = \"{SENTINELA}\" extra\n"),
        ),
        (
            "tipo errado",
            format!("{base}api_key = \"chave-valida\"\ntimeout_secs = \"{SENTINELA}\"\n"),
        ),
    ]
}

/// Ambiente saudável, como em `tests/doctor_cli.rs`, para o doctor sair 0 sem falhas.
fn env() -> Env {
    let e = Env {
        dir: tempfile::tempdir().unwrap(),
    };
    let root = e.root();
    for d in ["omasky", "bin", "run"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
        chmod(&root.join(d), 0o700);
    }
    chmod(root, 0o700);
    let mouth = format!(
        "[mouth]\nedge_command = \"{}\"\n",
        root.join("bin/edge-tts").display()
    );
    std::fs::write(root.join("omasky/config.toml"), mouth).unwrap();
    chmod(&root.join("omasky/config.toml"), 0o600);
    for b in ["superwhisper", "edge-tts"] {
        fake_bin(&root.join("bin"), b);
    }
    e
}

fn providers_com_chave() -> String {
    format!(
        "[providers.remoto]\nname = \"R\"\nprotocol = \"openai-chat\"\n\
         base_url = \"https://api.exemplo.test/v1\"\n\
         api_key = \"{SENTINELA}\"\ndefault_model = \"m\"\n"
    )
}

#[test]
fn providers_list_e_doctor_mostram_origem_do_arquivo_sem_vazar_a_chave() {
    let e = env();
    e.providers(&providers_com_chave(), 0o600);

    let out = e.run(&["providers", "list"]);
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{so}\n{se}");
    assert!(so.contains("chave: arquivo providers.toml"), "{so}");
    assert!(!so.contains(SENTINELA), "providers list vazou: {so}");
    assert!(!se.contains(SENTINELA), "providers list vazou: {se}");

    let out = e.run(&["doctor"]);
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{so}\n{se}");
    assert!(so.contains("arquivo providers.toml"), "{so}");
    assert!(!so.contains(SENTINELA), "doctor vazou: {so}");
    assert!(!se.contains(SENTINELA), "doctor vazou: {se}");
}

#[test]
fn providers_list_e_doctor_recusam_modo_inseguro_sem_vazar_a_chave() {
    let e = env();
    e.providers(&providers_com_chave(), 0o644);

    let out = e.run(&["providers", "list"]);
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    let all = format!("{so}\n{se}");
    assert!(!out.status.success(), "{all}");
    assert!(all.contains("chmod 600"), "{all}");
    assert!(!all.contains(SENTINELA), "providers list vazou: {all}");

    let out = e.run(&["doctor"]);
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    let all = format!("{so}\n{se}");
    assert_eq!(out.status.code(), Some(1), "{all}");
    assert!(
        so.lines()
            .any(|l| l.starts_with("[FALHA]") && l.contains("chmod 600")),
        "{all}"
    );
    assert!(!all.contains(SENTINELA), "doctor vazou: {all}");
}

#[test]
fn parse_nao_vaza() {
    let e = env();
    let captured = e.root().join("secret-tool.stdin");
    fake_secret_tool(&e.root().join("bin"), &captured);

    for (nome, texto) in arquivos_invalidos() {
        e.providers(&texto, 0o600);

        let out = e.run(&["providers", "list"]);
        let all = format!("{}\n{}", text(&out.stdout), text(&out.stderr));
        assert!(!out.status.success(), "{nome}: list deveria falhar: {all}");
        assert!(
            !all.contains(SENTINELA),
            "{nome}: providers list vazou: {all}"
        );

        let out = e.run_stdin(&["providers", "set-key", "remoto"], "CHAVE-NOVA\n");
        let all = format!("{}\n{}", text(&out.stdout), text(&out.stderr));
        assert_eq!(out.status.code(), Some(0), "{nome}: set-key: {all}");
        assert!(!all.contains(SENTINELA), "{nome}: set-key vazou: {all}");

        let out = e.run(&["doctor"]);
        let all = format!("{}\n{}", text(&out.stdout), text(&out.stderr));
        assert_eq!(out.status.code(), Some(1), "{nome}: doctor: {all}");
        assert!(!all.contains(SENTINELA), "{nome}: doctor vazou: {all}");
    }
}

#[test]
fn set_key_com_arquivo_invalido() {
    let e = env();
    let captured = e.root().join("secret-tool.stdin");
    fake_secret_tool(&e.root().join("bin"), &captured);
    let nova = "CHAVE-NOVA-DO-SET-KEY";

    for (nome, texto) in arquivos_invalidos() {
        e.providers(&texto, 0o600);
        let _ = std::fs::remove_file(&captured);

        let out = e.run_stdin(&["providers", "set-key", "remoto"], &format!("{nova}\n"));
        let (so, se) = (text(&out.stdout), text(&out.stderr));
        let all = format!("{so}\n{se}");
        assert_eq!(out.status.code(), Some(0), "{nome}: {all}");
        assert_eq!(
            std::fs::read_to_string(&captured).unwrap().trim(),
            nova,
            "{nome}: a chave não foi gravada pelo Secret Service"
        );
        assert!(
            se.lines().any(|l| {
                l.starts_with("aviso: providers.toml não carregou (")
                    && l.ends_with("); a chave será gravada no Secret Service mesmo assim")
            }),
            "{nome}: sem aviso redigido completo: {all}"
        );
        assert!(
            !all.contains(SENTINELA),
            "{nome}: vazou a chave do arquivo: {all}"
        );
    }

    e.providers(&providers_com_chave(), 0o600);
    let _ = std::fs::remove_file(&captured);
    let out = e.run_stdin(&["providers", "set-key", "remoto"], &format!("{nova}\n"));
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    let all = format!("{so}\n{se}");
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert_eq!(
        std::fs::read_to_string(&captured).unwrap().trim(),
        nova,
        "a chave não foi gravada pelo Secret Service"
    );
    assert!(!all.contains(SENTINELA), "set-key vazou: {all}");
    assert!(
        se.lines().any(|l| l
            == "aviso: o provider 'remoto' tem api_key em providers.toml, que vence o Secret Service; a chave gravada será ignorada"),
        "deve avisar que api_key vence o Secret Service: {all}"
    );

    let texto = "[providers.remoto]\nname = \"R\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\n\
                 api_key_env = \"OMASKY_TESTE_KEY\"\ndefault_model = \"m\"\n";
    e.providers(texto, 0o600);
    let _ = std::fs::remove_file(&captured);
    let out = e.run_stdin_with_env(
        &["providers", "set-key", "remoto"],
        &format!("{nova}\n"),
        &[("OMASKY_TESTE_KEY", "VALOR-NA-VARIAVEL")],
    );
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    let all = format!("{so}\n{se}");
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert_eq!(
        std::fs::read_to_string(&captured).unwrap().trim(),
        nova,
        "a chave não foi gravada pelo Secret Service"
    );
    assert!(!all.contains("VALOR-NA-VARIAVEL"), "set-key vazou: {all}");
    assert!(
        se.lines().any(|l| l
            == "aviso: a variável OMASKY_TESTE_KEY (api_key_env) vence o Secret Service; a chave gravada será ignorada"),
        "deve avisar que a variável vence o Secret Service: {all}"
    );
}
