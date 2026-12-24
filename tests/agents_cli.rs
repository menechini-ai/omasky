//! `omasky agents ...` como processo, com um servidor HTTP simulado no lugar do modelo.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output};

const TOOL_CALL: &str = r#"{"model":"test-model","choices":[{"message":{"content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"get_themes","arguments":"{}"}}]}}]}"#;
const FINAL: &str = r#"{"model":"test-model","choices":[{"message":{"content":"Os temas são nord e tokyo-night."}}]}"#;

const AGENTS: &str = r#"
[agents.orchestrator]
provider = "fake"
allowed_tools = ["delegate_agent"]

[agents.system]
provider = "fake"
allowed_tools = ["get_themes"]
"#;

/// Responde, em ordem, uma resposta por conexão. Um item com `Some(trecho)` só
/// devolve o corpo se o pedido recebido contiver o trecho; senão responde HTTP 400.
fn serve(responses: Vec<(Option<&'static str>, &'static str)>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for (must_contain, body) in responses {
            let Ok((mut s, _)) = listener.accept() else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let (head_end, len) = loop {
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break (buf.len(), 0);
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    break (pos + 4, len);
                }
            };
            while buf.len() < head_end + len {
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let received = String::from_utf8_lossy(&buf[head_end..]);
            if must_contain.is_some_and(|needle| !received.contains(needle)) {
                let _ = write!(
                    s,
                    "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                continue;
            }
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

struct Env {
    dir: tempfile::TempDir,
}

fn env(port: u16, agents: Option<&str>) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("omasky");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join("providers.toml"),
        format!(
            "[providers.fake]\nname = \"Fake\"\nprotocol = \"openai-chat\"\nbase_url = \"http://127.0.0.1:{port}/v1\"\ndefault_model = \"test-model\"\ntools = true\n"
        ),
    )
    .unwrap();
    if let Some(agents) = agents {
        std::fs::write(cfg.join("agents.toml"), agents).unwrap();
    }
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let omarchy = bin.join("omarchy");
    std::fs::write(
        &omarchy,
        "#!/bin/sh\nif [ \"$1 $2\" = \"theme list\" ]; then printf 'nord\\ntokyo-night\\n'; fi\n",
    )
    .unwrap();
    std::fs::set_permissions(&omarchy, std::fs::Permissions::from_mode(0o755)).unwrap();
    omasky_testutil::wait_executable(&omarchy);
    Env { dir }
}

fn run(env: &Env, args: &[&str]) -> Output {
    let path = format!(
        "{}:{}",
        env.dir.path().join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    Command::new(env!("CARGO_BIN_EXE_omasky"))
        .args(args)
        .env("XDG_CONFIG_HOME", env.dir.path())
        .env("HOME", env.dir.path())
        .env("PATH", path)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn agents_ask_imprime_resposta_e_ferramentas() {
    let port = serve(vec![(None, TOOL_CALL), (Some("tokyo-night"), FINAL)]);
    let e = env(port, Some(AGENTS));
    let out = run(&e, &["agents", "ask", "system", "quais temas existem?"]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Os temas são nord e tokyo-night."),
        "{stdout}"
    );
    assert!(
        stderr.contains("ferramenta: get_themes (system) ok"),
        "{stderr}"
    );
}

#[test]
fn agents_list_mostra_agente_provider_e_modelo() {
    let e = env(9, Some(AGENTS));
    let out = run(&e, &["agents", "list"]);
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}\n{}", text(&out.stderr));
    for prefix in [
        "orchestrator: provider=fake modelo=test-model local",
        "system: provider=fake modelo=test-model local",
    ] {
        assert!(
            stdout.lines().any(|l| l.starts_with(prefix)),
            "faltou '{prefix}' em:\n{stdout}"
        );
    }
}

#[test]
fn agents_ask_sem_agents_toml_falha_com_mensagem_clara() {
    let e = env(9, None);
    let out = run(&e, &["agents", "ask", "system", "oi"]);
    let stderr = text(&out.stderr);
    assert!(!out.status.success());
    assert!(
        stderr.contains("nenhum agente ativo; crie ")
            && stderr.contains("agents.toml (modelo em config/agents.example.toml)"),
        "{stderr}"
    );
}

const DELEGATE: &str = r#"{"model":"test-model","choices":[{"message":{"content":null,"tool_calls":[{"id":"d1","type":"function","function":{"name":"delegate_agent","arguments":"{\"agent\":\"system\",\"task\":\"listar temas\"}"}}]}}]}"#;

#[test]
fn agents_list_com_todos_desativados_nao_manda_criar() {
    let off = "[agents.system]\nenabled = false\nprovider = \"fake\"\n";
    let e = env(9, Some(off));
    let out = run(&e, &["agents", "list"]);
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(
        stdout.contains("nenhum agente ativo em ")
            && stdout.contains("agents.toml (todos com enabled = false)")
            && !stdout.contains("crie"),
        "{stdout}"
    );
}

#[test]
fn agents_ask_mostra_provider_de_cada_subagente() {
    let port = serve(vec![
        (None, DELEGATE),
        (None, TOOL_CALL),
        (Some("tokyo-night"), FINAL),
        (None, FINAL),
    ]);
    let e = env(port, Some(AGENTS));
    let out = run(&e, &["agents", "ask", "orchestrator", "quais temas?"]);
    let stderr = text(&out.stderr);
    assert!(out.status.success(), "{}\n{stderr}", text(&out.stdout));
    assert!(
        stderr
            .lines()
            .any(|l| l.contains("system") && l.contains("fake")),
        "{stderr}"
    );
}

// --- Fase 4b: `agents ask vision` com grim e tesseract falsos no PATH do filho -------------

const READ_SCREEN_CALL: &str = r#"{"model":"test-model","choices":[{"message":{"content":null,"tool_calls":[{"id":"r1","type":"function","function":{"name":"read_screen","arguments":"{\"target\":\"screen\"}"}}]}}]}"#;
const VISION_FINAL: &str =
    r#"{"model":"test-model","choices":[{"message":{"content":"A tela mostra uma fatura."}}]}"#;

const AGENTS_VISION: &str = r#"
[agents.orchestrator]
provider = "fake"
allowed_tools = ["delegate_agent"]

[agents.vision]
provider = "fake"
allow_remote_sensitive = true
allowed_tools = ["read_screen"]
"#;

/// Ambiente com `grim` (anota uma linha por captura) e `tesseract` falsos no `bin` do filho.
/// `base_url`: endereço do provider (local ou remoto).
fn vision_env(base_url: &str) -> (Env, std::path::PathBuf) {
    let e = env(9, Some(AGENTS_VISION));
    let cfg = e.dir.path().join("omasky");
    std::fs::write(
        cfg.join("providers.toml"),
        format!(
            "[providers.fake]\nname = \"Fake\"\nprotocol = \"openai-chat\"\nbase_url = \"{base_url}\"\ndefault_model = \"test-model\"\ntools = true\n"
        ),
    )
    .unwrap();
    let bin = e.dir.path().join("bin");
    let log = e.dir.path().join("grim.log");
    omasky_testutil::fake_bin(
        &bin,
        "grim",
        &format!("printf '%s\\n' \"$*\" >> {}\nprintf PNG", log.display()),
    );
    omasky_testutil::fake_bin(&bin, "tesseract", "cat > /dev/null\nprintf 'texto-da-tela'");
    (e, log)
}

fn captures(log: &std::path::Path) -> usize {
    std::fs::read_to_string(log).map_or(0, |s| s.lines().count())
}

#[test]
fn agents_ask_vision_local_captura_uma_vez() {
    let port = serve(vec![
        (None, READ_SCREEN_CALL),
        (Some("texto-da-tela"), VISION_FINAL),
    ]);
    let (e, log) = vision_env(&format!("http://127.0.0.1:{port}/v1"));
    let out = run(&e, &["agents", "ask", "vision", "x"]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("A tela mostra uma fatura."), "{stdout}");
    assert_eq!(captures(&log), 1);
    assert!(stderr.contains("leitura de tela"), "{stderr}");
    assert!(
        stderr.contains("ferramenta: read_screen (vision) ok"),
        "{stderr}"
    );
}

#[test]
fn agents_ask_vision_remoto_sem_confirm_screen_falha_sem_capturar() {
    let (e, log) = vision_env("https://remote.example/v1");
    let out = run(&e, &["agents", "ask", "vision", "x"]);
    let stderr = text(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("--confirm-screen"), "{stderr}");
    assert_eq!(captures(&log), 0);
}

#[test]
fn agents_ask_vision_funciona_com_so_o_vision_ativo() {
    let port = serve(vec![
        (None, READ_SCREEN_CALL),
        (Some("texto-da-tela"), VISION_FINAL),
    ]);
    let (e, log) = vision_env(&format!("http://127.0.0.1:{port}/v1"));
    std::fs::write(
        e.dir.path().join("omasky/agents.toml"),
        "[agents.vision]\nprovider = \"fake\"\nallow_remote_sensitive = true\nallowed_tools = [\"read_screen\"]\n",
    )
    .unwrap();
    let out = run(&e, &["agents", "ask", "vision", "x"]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("A tela mostra uma fatura."), "{stdout}");
    assert_eq!(captures(&log), 1);
}

// --- Agente browser: open_url e read_screen com grant ---------------------------------------

const OPEN_URL_CALL: &str = r#"{"model":"test-model","choices":[{"message":{"content":null,"tool_calls":[{"id":"o1","type":"function","function":{"name":"open_url","arguments":"{\"url\":\"https://example.com/SEGREDO_XYZ\"}"}}]}}]}"#;
const BROWSER_FINAL: &str =
    r#"{"model":"test-model","choices":[{"message":{"content":"Site aberto."}}]}"#;
const AGENTS_BROWSER: &str = r#"
[agents.orchestrator]
provider = "fake"
allowed_tools = ["delegate_agent"]

[agents.browser]
provider = "fake"
allow_remote_sensitive = true
allowed_tools = ["open_url", "read_screen"]
"#;

/// Ambiente do agente browser: o comando omarchy registra o argv em log; grim/tesseract falsos.
fn browser_env(base_url: &str) -> (Env, std::path::PathBuf, std::path::PathBuf) {
    let e = env(9, Some(AGENTS_BROWSER));
    let cfg = e.dir.path().join("omasky");
    std::fs::write(
        cfg.join("providers.toml"),
        format!(
            "[providers.fake]\nname = \"Fake\"\nprotocol = \"openai-chat\"\nbase_url = \"{base_url}\"\ndefault_model = \"test-model\"\ntools = true\n"
        ),
    )
    .unwrap();
    let bin = e.dir.path().join("bin");
    let omarchy_log = e.dir.path().join("omarchy.log");
    omasky_testutil::fake_bin(
        &bin,
        "omarchy",
        &format!("printf '%s\\n' \"$*\" >> {}", omarchy_log.display()),
    );
    let grim_log = e.dir.path().join("grim.log");
    omasky_testutil::fake_bin(
        &bin,
        "grim",
        &format!(
            "printf '%s\\n' \"$*\" >> {}\nprintf PNG",
            grim_log.display()
        ),
    );
    omasky_testutil::fake_bin(&bin, "tesseract", "cat > /dev/null\nprintf 'texto-da-tela'");
    (e, omarchy_log, grim_log)
}

#[test]
fn agents_ask_browser_open_url_executa_argv_e_nao_ecoa_endereco() {
    let port = serve(vec![
        (None, OPEN_URL_CALL),
        (Some("Abrindo o site."), BROWSER_FINAL),
    ]);
    let (e, omarchy_log, grim_log) = browser_env(&format!("http://127.0.0.1:{port}/v1"));
    let out = run(&e, &["agents", "ask", "browser", "abra o site"]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Site aberto."), "{stdout}");
    assert!(
        stderr.contains("ferramenta: open_url (browser) ok"),
        "{stderr}"
    );
    assert!(!stdout.contains("SEGREDO_XYZ"), "{stdout}");
    assert!(!stderr.contains("SEGREDO_XYZ"), "{stderr}");
    assert!(!stdout.contains("example.com"), "{stdout}");
    assert!(!stderr.contains("example.com"), "{stderr}");
    let calls = std::fs::read_to_string(&omarchy_log).unwrap_or_default();
    assert_eq!(calls.trim(), "launch browser https://example.com/SEGREDO_XYZ");
    assert_eq!(captures(&grim_log), 0);
}

#[test]
fn agents_ask_browser_le_a_tela_com_grant() {
    let port = serve(vec![
        (None, READ_SCREEN_CALL),
        (Some("texto-da-tela"), VISION_FINAL),
    ]);
    let (e, _omarchy_log, grim_log) = browser_env(&format!("http://127.0.0.1:{port}/v1"));
    let out = run(&e, &["agents", "ask", "browser", "x"]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("A tela mostra uma fatura."), "{stdout}");
    assert_eq!(captures(&grim_log), 1);
    assert!(stderr.contains("leitura de tela"), "{stderr}");
    assert!(
        stderr.contains("ferramenta: read_screen (browser) ok"),
        "{stderr}"
    );
}

#[test]
fn agents_ask_browser_remoto_sem_confirm_screen_falha_sem_capturar() {
    let (e, _omarchy_log, grim_log) = browser_env("https://remote.example/v1");
    let out = run(&e, &["agents", "ask", "browser", "x"]);
    let stderr = text(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("--confirm-screen"), "{stderr}");
    assert_eq!(captures(&grim_log), 0);
}

const READ_WORKSPACE_CALL: &str = r#"{"model":"test-model","choices":[{"message":{"content":null,"tool_calls":[{"id":"w1","type":"function","function":{"name":"read_workspace","arguments":"{\"workspace\":2}"}}]}}]}"#;

// T48 (CA48)
#[test]
fn agents_ask_vision_nao_le_workspace() {
    let port = serve(vec![
        (None, READ_WORKSPACE_CALL),
        (Some("pedido explícito"), VISION_FINAL),
    ]);
    let (e, log) = vision_env(&format!("http://127.0.0.1:{port}/v1"));
    std::fs::write(
        e.dir.path().join("omasky/agents.toml"),
        "[agents.vision]\nprovider = \"fake\"\nallowed_tools = [\"read_screen\", \"read_workspace\"]\n",
    )
    .unwrap();
    let out = run(&e, &["agents", "ask", "vision", "x"]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(
        stderr.contains("ferramenta: read_workspace (vision) falhou"),
        "{stderr}"
    );
    assert_eq!(captures(&log), 0, "grim não pode ser chamado");
}

// --- Fase 4d: provider `claude-cli` com `claude` FALSO; o real nunca é alcançado -------------

const CLAUDE_PROVIDERS: &str =
    "[providers.claude]\nname = \"Claude\"\nprotocol = \"claude-cli\"\nenabled = true\n";
const CLAUDE_AGENTS: &str = "[agents.orchestrator]\nprovider = \"claude\"\n";
const AUTH_IN: &str = r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty","subscriptionType":"pro"}"#;

/// `claude` falso em `bin`: registra cada chamada em `claude.log`, e no `-p` grava o dump do
/// ambiente em `claude.env` e responde uma frase fixa.
fn claude_env(logged_in: bool) -> Env {
    let e = env(9, Some(CLAUDE_AGENTS));
    std::fs::write(e.dir.path().join("omasky/providers.toml"), CLAUDE_PROVIDERS).unwrap();
    let d = e.dir.path();
    let (auth, code) = if logged_in {
        (AUTH_IN, 0)
    } else {
        (r#"{"loggedIn":false}"#, 1)
    };
    omasky_testutil::fake_bin(
        &d.join("bin"),
        "claude",
        &format!(
            "case \"$1\" in\n--version) echo '--version' >> {log}; echo '2.1.0 (Claude Code)'; exit 0;;\nauth) echo 'auth status' >> {log}; echo '{auth}'; exit {code};;\nesac\necho \"$*\" >> {log}\n/usr/bin/env > {envf}\n/usr/bin/cat > /dev/null\necho 'resposta falsa do plano'",
            log = d.join("claude.log").display(),
            envf = d.join("claude.env").display(),
        ),
    );
    e
}

/// Executa com PATH contendo SÓ o diretório de falsos: nenhum diretório de sistema.
fn run_isolated(env: &Env, args: &[&str], extra: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_omasky"));
    cmd.args(args)
        .env_clear()
        .env("XDG_CONFIG_HOME", env.dir.path())
        .env("HOME", env.dir.path())
        .env("PATH", env.dir.path().join("bin"));
    for (k, v) in extra {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn read(env: &Env, name: &str) -> String {
    std::fs::read_to_string(env.dir.path().join(name)).unwrap_or_default()
}

#[test]
fn agents_ask_claude_cli_usa_claude_falso_sem_chave_no_ambiente() {
    let e = claude_env(true);
    let out = run_isolated(
        &e,
        &["agents", "ask", "orchestrator", "oi"],
        &[("ANTHROPIC_API_KEY", "sk-ant-FALSA")],
    );
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("resposta falsa do plano"), "{stdout}");
    assert!(
        stderr.contains(
            "o texto vai à Anthropic pelo `claude` e consome o limite do seu plano a cada frase"
        ),
        "{stderr}"
    );
    assert!(
        read(&e, "claude.log").lines().any(|l| l.starts_with("-p ")),
        "{}",
        read(&e, "claude.log")
    );
    let dump = read(&e, "claude.env");
    assert!(
        !dump.is_empty() && !dump.contains("sk-ant-FALSA") && !dump.contains("ANTHROPIC_API_KEY")
    );
}

#[test]
fn agents_ask_claude_cli_ausente_falha_com_frase_fixa() {
    let e = claude_env(true);
    std::fs::remove_file(e.dir.path().join("bin/claude")).unwrap();
    let out = run_isolated(&e, &["agents", "ask", "orchestrator", "oi"], &[]);
    let stderr = text(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("o claude não está instalado ou não está no PATH"),
        "{stderr}"
    );
}

const NO_SPEND: &str =
    "teste de conexão sem consultar o modelo: nenhuma frase foi enviada e nada foi gasto do plano";

#[test]
fn providers_test_claude_nao_consulta_o_modelo() {
    let e = claude_env(true);
    let out = run_isolated(&e, &["providers", "test", "claude"], &[]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains(NO_SPEND), "{stdout}");
    assert!(stdout.contains("login: plano"), "{stdout}");
    assert!(stdout.contains("2.1.0"), "{stdout}");
    assert!(
        stderr.contains("consome o limite do seu plano a cada frase"),
        "{stderr}"
    );
    assert_eq!(read(&e, "claude.log"), "--version\nauth status\n");

    let e = claude_env(false);
    let out = run_isolated(&e, &["providers", "test", "claude"], &[]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(stdout.contains("login: deslogado"), "{stdout}");
    assert!(stderr.contains("não está logado no plano"), "{stderr}");
    assert!(!read(&e, "claude.log").lines().any(|l| l.starts_with("-p")));
}

#[test]
fn providers_list_set_key_e_models_do_claude_cli() {
    let e = claude_env(true);
    let log = e.dir.path().join("secret.log");
    omasky_testutil::fake_bin(
        &e.dir.path().join("bin"),
        "secret-tool",
        &format!("echo \"$*\" >> {}", log.display()),
    );
    let out = run_isolated(&e, &["providers", "list"], &[]);
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(
        stdout.contains("login do plano") && stdout.contains("REMOTO") && stdout.contains("ativo"),
        "{stdout}"
    );
    let out = run_isolated(&e, &["providers", "set-key", "claude"], &[]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("o claude-cli usa o login do plano e não aceita chave"),
        "{}",
        text(&out.stderr)
    );
    let out = run_isolated(&e, &["providers", "models", "claude"], &[]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("o claude-cli não lista modelos"),
        "{}",
        text(&out.stderr)
    );
    assert!(
        !log.exists(),
        "secret-tool foi chamado: {}",
        read(&e, "secret.log")
    );
    assert!(read(&e, "claude.log").is_empty());
}

const CLAUDE_NOTICE: &str = "consome o limite do seu plano a cada frase";

#[test]
fn agents_ask_so_avisa_custo_do_claude_se_o_agente_consultado_usa_claude() {
    let port = serve(vec![(None, FINAL)]);
    let e = claude_env(true);
    let cfg = e.dir.path().join("omasky");
    std::fs::write(
        cfg.join("providers.toml"),
        format!(
            "{CLAUDE_PROVIDERS}[providers.fake]\nname = \"Fake\"\nprotocol = \"openai-chat\"\nbase_url = \"http://127.0.0.1:{port}/v1\"\ndefault_model = \"test-model\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        cfg.join("agents.toml"),
        "[agents.orchestrator]\nprovider = \"fake\"\n[agents.outro]\nprovider = \"claude\"\n",
    )
    .unwrap();
    let out = run_isolated(&e, &["agents", "ask", "orchestrator", "oi"], &[]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(!stderr.contains(CLAUDE_NOTICE), "{stderr}");
    assert!(!read(&e, "claude.log").lines().any(|l| l.starts_with("-p")));

    let out = run_isolated(&e, &["agents", "ask", "outro", "oi"], &[]);
    let stderr = text(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains(CLAUDE_NOTICE), "{stderr}");
}

#[test]
fn providers_test_claude_com_login_desconhecido_tem_mensagem_propria() {
    let e = claude_env(true);
    omasky_testutil::fake_bin(
        &e.dir.path().join("bin"),
        "claude",
        &format!(
            "case \"$1\" in\n--version) echo '--version' >> {log}; echo '2.1.0 (Claude Code)'; exit 0;;\nauth) echo 'auth status' >> {log}; echo 'algo que não é json'; exit 0;;\nesac\necho \"$*\" >> {log}",
            log = e.dir.path().join("claude.log").display(),
        ),
    );
    let out = run_isolated(&e, &["providers", "test", "claude"], &[]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(stdout.contains("login: desconhecido"), "{stdout}");
    assert!(
        stderr.contains("não consegui confirmar o login do plano"),
        "{stderr}"
    );
    assert!(!stderr.contains("não está logado"), "{stderr}");
    assert!(!read(&e, "claude.log").lines().any(|l| l.starts_with("-p")));
}

#[test]
fn providers_set_key_funciona_com_provider_desativado() {
    let e = env(9, None);
    std::fs::write(
        e.dir.path().join("omasky/providers.toml"),
        "[providers.off]\nname = \"x\"\nprotocol = \"anthropic\"\nbase_url = \"https://api.anthropic.com\"\nenabled = false\n",
    )
    .unwrap();
    let log = e.dir.path().join("secret.log");
    omasky_testutil::fake_bin(
        &e.dir.path().join("bin"),
        "secret-tool",
        &format!("cat > /dev/null\necho \"$*\" >> {}", log.display()),
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_omasky"))
        .args(["providers", "set-key", "off"])
        .env_clear()
        .env("XDG_CONFIG_HOME", e.dir.path())
        .env("HOME", e.dir.path())
        .env("PATH", e.dir.path().join("bin"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"chave-falsa\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(log.exists());
}

/// Daemon real com agente `claude-cli` ativo e PATH sem `claude`: sobe mesmo assim; a frase
/// livre responde com o erro fixo e o daemon segue de pé.
#[test]
fn daemon_sobe_sem_claude_e_a_frase_livre_mostra_a_causa() {
    use std::process::Stdio;
    let e = claude_env(true);
    std::fs::remove_file(e.dir.path().join("bin/claude")).unwrap();
    let run_dir = e.dir.path().join("run");
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::set_permissions(&run_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let cmd = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_omasky"));
        c.args(args)
            .env_clear()
            .env("XDG_CONFIG_HOME", e.dir.path())
            .env("HOME", e.dir.path())
            .env("XDG_RUNTIME_DIR", &run_dir)
            .env("PATH", e.dir.path().join("bin"));
        c
    };
    let mut daemon = cmd(&["start"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let up = (0..100).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(100));
        cmd(&["status"]).output().unwrap().status.success()
    });
    let mut events = cmd(&["events"]).stdout(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(500));
    let send = cmd(&["send", "Me explique como funciona o tiling de janelas"])
        .output()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let _ = events.kill();
    let ev = text(&events.wait_with_output().unwrap().stdout);
    let still_up = cmd(&["status"]).output().unwrap().status.success();
    let _ = cmd(&["quit"]).output();
    let _ = daemon.wait();
    let mut logs = String::new();
    let _ = std::io::Read::read_to_string(&mut daemon.stdout.take().unwrap(), &mut logs);
    assert!(up, "o daemon não subiu: {logs}");
    assert!(send.status.success(), "{}", text(&send.stderr));
    assert!(
        ev.contains("o claude não está instalado ou não está no PATH"),
        "{ev}"
    );
    assert!(still_up);
    assert!(
        logs.contains("o claude não está instalado ou não está no PATH"),
        "{logs}"
    );
}
