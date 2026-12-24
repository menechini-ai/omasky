//! `settings get|set|set-key`, `usage`, `providers catalog|add` e `plugin install --id`
//! (T13, T14, T17, T18) com HOME/XDG/PATH isolados em tempdir.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const SENTINELA: &str = "SEGREDO-CHAVE-XYZ";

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
    fn run_stdin(&self, args: &[&str], input: &str) -> Output {
        let mut child = self
            .cmd(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
    fn write(&self, rel: &str, text: &str, mode: u32) {
        let path = self.root().join(rel);
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn base_env() -> Env {
    let e = Env {
        dir: tempfile::tempdir().unwrap(),
    };
    for d in ["omasky", "bin", "run", "state"] {
        std::fs::create_dir_all(e.root().join(d)).unwrap();
        std::fs::set_permissions(e.root().join(d), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    e.write(
        "omasky/config.toml",
        "# config comentada\n[mouth]\nprovider = \"edge-tts\" # voz\nvoice = \"pt-BR-FranciscaNeural\"\nrate = \"+0%\"\nvolume = \"+0%\"\n\n[autonomy]\nmode = \"confirm\"\n\n[overlay]\nenabled = false\n",
        0o600,
    );
    e.write(
        "omasky/providers.toml",
        &format!(
            "[providers.openai]\nname = \"OpenAI\"\nprotocol = \"openai-chat\"\nbase_url = \"https://api.openai.com/v1\"\napi_key = \"{SENTINELA}\"\ndefault_model = \"gpt-4o-mini\"\nenabled = true\n\n[providers.ollama]\nname = \"Ollama\"\nprotocol = \"openai-chat\"\nbase_url = \"http://localhost:11434/v1\"\ndefault_model = \"llama3\"\nenabled = true\n\n[providers.claude]\nname = \"Claude\"\nprotocol = \"claude-cli\"\nenabled = false\n"
        ),
        0o600,
    );
    e.write(
        "omasky/agents.toml",
        "[agents.orchestrator]\nprovider = \"ollama\"\nmodel = \"\"\n",
        0o600,
    );
    e
}

#[test]
fn settings_get_json_sem_segredo() {
    let e = base_env();
    let out = e.run(&["settings", "get", "--json"]);
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{so}\n{se}");
    assert!(!so.contains(SENTINELA), "vazou a chave: {so}");
    let v: serde_json::Value = serde_json::from_str(&so).unwrap();
    assert_eq!(v["provider"]["active"], "ollama");
    assert_eq!(v["mouth"]["provider"], "edge-tts");
    assert_eq!(v["mouth"]["local"], false);
    assert_eq!(v["autonomy"]["mode"], "confirm");
    assert_eq!(v["overlay"]["enabled"], false);
    let provs = v["providers"].as_array().unwrap();
    assert_eq!(provs.len(), 3);
    let openai = provs.iter().find(|p| p["id"] == "openai").unwrap();
    assert_eq!(openai["key_source"], "file");
    assert_eq!(openai["local"], false);
    assert!(v["usage"]["today"].as_str().is_some());
    let textout = text(&e.run(&["settings", "get"]).stdout);
    assert!(!textout.contains(SENTINELA));
    assert!(textout.contains("provider.active = ollama"));
}

#[test]
fn settings_set_valida_preserva_comentarios_e_faz_backup() {
    let e = base_env();
    let cfg = e.root().join("omasky/config.toml");
    let before = std::fs::read_to_string(&cfg).unwrap();
    let out = e.run(&["settings", "set", "mouth.provider", "kokoro"]);
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{so}\n{se}");
    let after = std::fs::read_to_string(&cfg).unwrap();
    assert!(after.contains("# config comentada"), "{after}");
    assert!(after.contains("# voz"), "{after}");
    assert!(after.contains("provider = \"kokoro\""), "{after}");
    assert!(after.contains("voice = \"pf_dora\""), "{after}");
    assert!(after.contains("rate = \"1.0\""), "{after}");
    assert!(after.contains("mode = \"confirm\""), "{after}");
    let backups: Vec<_> = std::fs::read_dir(e.root().join("omasky"))
        .unwrap()
        .map(|x| x.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().contains(".bak-"))
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), before);
    assert_eq!(
        std::fs::metadata(&backups[0]).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // valor inválido: recusa fixa, nada gravado
    let out = e.run(&["settings", "set", "autonomy.mode", "turbo"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("valor inválido"));
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), after);
    // chave desconhecida
    let out = e.run(&["settings", "set", "folders.allow", "/"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("desconhecida"));
    // volume e overlay
    assert!(e.run(&["settings", "set", "mouth.volume", "-10%"]).status.success());
    assert!(e.run(&["settings", "set", "overlay.enabled", "true"]).status.success());
    let after2 = std::fs::read_to_string(&cfg).unwrap();
    assert!(after2.contains("volume = \"-10%\""), "{after2}");
    assert!(after2.contains("enabled = true"), "{after2}");
}

#[test]
fn settings_set_remoto_exige_yes_e_provider_active_valida() {
    let e = base_env();
    let prov = e.root().join("omasky/providers.toml");
    let agents = e.root().join("omasky/agents.toml");
    let prov_before = std::fs::read_to_string(&prov).unwrap();
    let out = e.run(&["settings", "set", "provider.openai.enabled", "true"]);
    assert_eq!(out.status.code(), Some(1));
    let se = text(&out.stderr);
    assert!(se.contains("remoto") && se.contains("--yes"), "{se}");
    assert_eq!(std::fs::read_to_string(&prov).unwrap(), prov_before);
    let out = e.run(&["settings", "set", "provider.openai.enabled", "true", "--yes"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(std::fs::read_to_string(&prov).unwrap().contains("enabled = true"));

    // provider.active local funciona; remoto sem --yes não grava
    let out = e.run(&["settings", "set", "provider.active", "openai"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("remoto"));
    let agents_before = std::fs::read_to_string(&agents).unwrap();
    assert_eq!(std::fs::read_to_string(&agents).unwrap(), agents_before);
    let out = e.run(&["settings", "set", "provider.active", "openai", "--yes"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(std::fs::read_to_string(&agents).unwrap().contains("provider = \"openai\""));
    let out = e.run(&["settings", "set", "provider.active", "naoexiste"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("provider não existe"));
    // provider desativado não pode virar ativo
    let out = e.run(&["settings", "set", "provider.active", "claude"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("desativado"));
}

#[test]
fn settings_recusa_symlink_e_arquivo_nao_regular() {
    let e = base_env();
    let real = e.root().join("real.toml");
    std::fs::write(&real, "[mouth]\nprovider = \"edge-tts\"\n").unwrap();
    let link = e.root().join("omasky/config.toml");
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let out = e.run(&["settings", "set", "mouth.provider", "kokoro"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("symlink"), "{}", text(&out.stderr));
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "[mouth]\nprovider = \"edge-tts\"\n");
    // arquivo não regular (diretório)
    let providers = e.root().join("omasky/providers.toml");
    std::fs::remove_file(&providers).unwrap();
    std::fs::create_dir(&providers).unwrap();
    let out = e.run(&["settings", "set", "provider.openai.enabled", "false"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("regular") || text(&out.stderr).contains("não é"));
}

#[test]
fn settings_set_key_le_so_stdin_e_recusa_claude_cli() {
    let e = base_env();
    let captured: PathBuf = e.root().join("captured");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"store\" ]; then /usr/bin/cat > \"{}\"; exit 0; fi\nexit 1\n",
        captured.display()
    );
    e.write("bin/secret-tool", &script, 0o700);
    let out = e.run_stdin(&["settings", "set-key", "openai"], &format!("{SENTINELA}\n"));
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{so}\n{se}");
    assert_eq!(std::fs::read_to_string(&captured).unwrap(), SENTINELA);
    assert!(!so.contains(SENTINELA) && !se.contains(SENTINELA));
    let out = e.run_stdin(&["settings", "set-key", "claude"], "x\n");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("claude-cli"));
}

#[test]
fn usage_json_e_texto_estaveis() {
    let e = base_env();
    e.write(
        "state/omasky/usage.json",
        r#"{"days":{"2026-12-22":{"openai":{"calls":2,"input_tokens":5,"output_tokens":2}}}}"#,
        0o600,
    );
    let out = e.run(&["usage", "--json"]);
    let so = text(&out.stdout);
    assert!(out.status.success(), "{so}");
    let v: serde_json::Value = serde_json::from_str(&so).unwrap();
    assert_eq!(v["days"]["2026-12-22"]["openai"]["calls"], 2);
    let out = e.run(&["usage"]);
    let so = text(&out.stdout);
    assert!(so.contains("2026-12-22 openai: calls=2 input_tokens=5 output_tokens=2"), "{so}");
}

#[test]
fn providers_catalog_e_add_respeitam_template_id_e_remoto() {
    let e = base_env();
    let out = e.run(&["providers", "catalog", "--json"]);
    assert!(out.status.success());
    let list: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let arr = list.as_array().unwrap();
    assert_eq!(arr.len(), 7);
    for id in ["openai", "anthropic", "openrouter", "google", "ollama", "lmstudio", "custom"] {
        assert!(arr.iter().any(|t| t["id"] == id), "falta {id}");
    }
    let openai = arr.iter().find(|t| t["id"] == "openai").unwrap();
    assert_eq!(openai["protocol"], "openai-chat");
    assert_eq!(openai["base_url"], "https://api.openai.com/v1");
    assert_eq!(openai["local"], false);
    let ollama = arr.iter().find(|t| t["id"] == "ollama").unwrap();
    assert_eq!(ollama["local"], true);

    let prov = e.root().join("omasky/providers.toml");
    let before = std::fs::read_to_string(&prov).unwrap();
    // template já existente falha
    let out = e.run(&["providers", "add", "openai", "--yes"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("já existe"));
    // remoto sem --yes não grava
    let out = e.run(&["providers", "add", "anthropic"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("remoto"));
    assert_eq!(std::fs::read_to_string(&prov).unwrap(), before);
    // com --yes avisa e grava desligado, sem chave
    let out = e.run(&["providers", "add", "anthropic", "--yes"]);
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{so}\n{se}");
    assert!(se.contains("aviso") && se.contains("remoto"), "{se}");
    let after = std::fs::read_to_string(&prov).unwrap();
    let added = &after[after.find("[providers.anthropic]").unwrap()..];
    assert!(added.contains("enabled = false"));
    assert!(!added.contains("api_key ="));
    // local com --yes não avisa de privacidade
    let out = e.run(&["providers", "add", "lmstudio", "--yes"]);
    assert!(out.status.success());
    let se = text(&out.stderr);
    assert!(!se.contains("remoto"), "{se}");
    // custom sem base_url falha
    let out = e.run(&["providers", "add", "custom", "--id", "meu", "--yes"]);
    assert_eq!(out.status.code(), Some(1));
    let out = e.run(&[
        "providers", "add", "custom", "--id", "meu",
        "--base-url", "https://exemplo.invalid/v1", "--protocol", "openai-chat", "--yes",
    ]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    // id inválido
    let out = e.run(&[
        "providers", "add", "lmstudio", "--id", "id mal!", "--yes",
    ]);
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn plugin_install_por_id_copia_sem_sobrescrever() {
    let e = base_env();
    let real = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("quickshell/omasky.settings");
    let dest = e.root().join("plugins/omasky.settings");
    let out = e
        .cmd(&["plugin", "install", "--id", "omasky.settings", "--yes", "--from"])
        .arg(&real)
        .arg("--dest")
        .arg(&dest)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(dest.join("manifest.json").is_file());
    assert!(dest.join("BarWidget.qml").is_file());
    assert!(dest.join("Model.js").is_file());
    assert!(!dest.join("tests").exists());
    let so = text(&out.stdout);
    assert!(so.contains("omarchy plugin enable omasky.settings"), "{so}");
    let out = e
        .cmd(&["plugin", "install", "--id", "omasky.settings", "--yes", "--from"])
        .arg(&real)
        .arg("--dest")
        .arg(&dest)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let out = e.run(&["plugin", "install", "--id", "outro", "--yes"]);
    assert_eq!(out.status.code(), Some(1));
}
