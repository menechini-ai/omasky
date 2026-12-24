//! `omasky intents list|test` como processo, com `intents.toml` e binários falsos no PATH.

use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output};

const CATALOGUE: &str =
    r#"{"commands":[{"route":"omarchy launch browser","summary":"Abre o navegador"}]}"#;

/// Primeira entrada válida, segunda inválida (`launch` de app inexistente).
const INTENTS: &str = r#"
[[intents]]
name = "meu_navegador"
say = ["abrir meu navegador"]
launch = "meu-nav"
reply = "Abrindo."

[[intents]]
name = "quebrada"
say = ["abrir app fantasma"]
launch = "nao-existe"
"#;

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("calls.log")).unwrap_or_default()
    }
}

fn fake(env: &Env, name: &str, body: &str) {
    let bin = env.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join(name);
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    omasky_testutil::wait_executable(&path);
}

fn env() -> Env {
    let env = Env {
        dir: tempfile::tempdir().unwrap(),
    };
    let root = env.dir.path();
    let cfg = root.join("omasky");
    std::fs::create_dir_all(&cfg).unwrap();
    let file = cfg.join("intents.toml");
    std::fs::write(&file, INTENTS).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let apps = root.join("data/applications");
    std::fs::create_dir_all(&apps).unwrap();
    std::fs::write(
        apps.join("meu-nav.desktop"),
        "[Desktop Entry]\nName=Meu Nav\n",
    )
    .unwrap();
    let log = root.join("calls.log");
    // A guarda sai na sonda de `wait_executable`; só registra chamadas com argumentos.
    let record = format!(
        "[ \"$OMASKY_TEST_PROBE\" = 1 ] && exit 0\n[ $# -gt 0 ] && echo \"$0 $*\" >> {}\n",
        log.display()
    );
    fake(&env, "gtk-launch", &format!("#!/bin/sh\n{record}exit 0\n"));
    fake(
        &env,
        "omarchy",
        &format!(
            "#!/bin/sh\nif [ \"$1 $2\" = \"commands --json\" ]; then cat <<'EOF'\n{CATALOGUE}\nEOF\nexit 0; fi\n{record}exit 0\n"
        ),
    );
    env
}

fn run(env: &Env, args: &[&str]) -> Output {
    let root = env.dir.path();
    let path = format!(
        "{}:{}",
        root.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    Command::new(env!("CARGO_BIN_EXE_omasky"))
        .args(args)
        .env("XDG_CONFIG_HOME", root)
        .env("XDG_DATA_HOME", root.join("data"))
        .env("HOME", root)
        .env("PATH", path)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn list_marca_origem_e_problemas() {
    let e = env();
    let out = run(&e, &["intents", "list"]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(stdout.contains("[usuário]"), "{stdout}");
    assert!(stdout.contains("[embutido]"), "{stdout}");
    assert!(
        stderr
            .lines()
            .any(|l| l.starts_with("problema:") && l.contains("#2")),
        "{stderr}"
    );
}

#[test]
fn test_mostra_acao_e_confirmacao_sem_executar() {
    let e = env();
    let out = run(&e, &["intents", "test", "abrir meu navegador"]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(stdout.contains("usuário"), "{stdout}");
    assert!(stdout.contains("gtk-launch meu-nav"), "{stdout}");
    assert!(stdout.contains("confirmação: não"), "{stdout}");
    assert_eq!(e.calls(), "", "os binários falsos não podem ser chamados");
}
