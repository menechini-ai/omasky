//! Os exemplos de config/ precisam ser coerentes entre si e com o registro de ferramentas.

use omasky_brain::agents::AgentsFile;
use omasky_brain::providers::ProvidersFile;
use omasky_policy::registry::Registry;

#[test]
fn exemplos_de_agents_e_providers_validam_com_provider_ativado() {
    // Ativa os agentes browser e desktop (opt-in) para validar também as ferramentas de ação.
    let text = include_str!("../config/agents.example.toml");
    let (head, rest) = text
        .split_once("[agents.browser]")
        .expect("agente browser");
    let (browser, desktop) = rest
        .split_once("[agents.desktop]")
        .expect("agente desktop");
    let browser = browser.replacen("enabled = false", "enabled = true", 1);
    let desktop = desktop.replacen("enabled = false", "enabled = true", 1);
    let agents: AgentsFile =
        toml::from_str(&format!("{head}[agents.browser]{browser}[agents.desktop]{desktop}"))
            .unwrap();
    let do_browser = &agents.agents["browser"].allowed_tools;
    for t in [
        "web_search",
        "open_url",
        "read_screen",
        "type_text",
        "send_shortcut",
        "click_text",
        "fill_field",
    ] {
        assert!(
            do_browser.iter().any(|x| x == t),
            "falta {t} no exemplo do browser"
        );
    }
    let permitidas = &agents.agents["desktop"].allowed_tools;
    for t in [
        "focus_workspace",
        "move_window_to_workspace",
        "switch_workspace",
        "focus_direction",
        "toggle_fullscreen",
        "toggle_floating",
        "close_active_window",
    ] {
        assert!(permitidas.iter().any(|x| x == t), "falta {t} no exemplo");
    }
    let provider = agents.agents["orchestrator"].provider.clone();
    let header = format!("[providers.{provider}]");
    let text = include_str!("../config/providers.example.toml");
    let (head, tail) = text.split_once(&header).expect("provider no exemplo");
    // Como o usuário real: ativa, preenche o modelo e declara tools = true.
    let tail = tail
        .replacen("enabled = false", "enabled = true\ntools = true", 1)
        .replacen("default_model = \"\"", "default_model = \"m\"", 1);
    let providers: ProvidersFile = toml::from_str(&format!("{head}{header}{tail}")).unwrap();
    assert!(providers.providers[&provider].enabled);

    let reg = Registry::builtin();
    agents
        .validate(&providers, &reg.tool_agents(), &reg.sensitive_tools())
        .unwrap();
}

#[test]
fn exemplo_do_claude_cli_valida() {
    let cru = include_str!("../config/providers.example.toml");
    let header = "[providers.claude]";
    let (head, tail) = cru.split_once(header).expect("provider claude no exemplo");
    // No arquivo cru o provider vem desativado.
    assert!(
        tail.lines()
            .take_while(|l| !l.starts_with("[providers."))
            .any(|l| l.trim_start().starts_with("enabled = false")),
        "o provider claude do exemplo deve ter enabled = false"
    );
    let tail = tail.replacen("enabled = false", "enabled = true", 1);
    let providers: ProvidersFile = toml::from_str(&format!("{head}{header}{tail}")).unwrap();
    assert!(providers.providers["claude"].enabled);

    let agents: AgentsFile = toml::from_str(
        r#"
[agents.orchestrator]
provider = "claude"
instructions = "Responda em português, de forma curta."
"#,
    )
    .unwrap();
    let reg = Registry::builtin();
    agents
        .validate(&providers, &reg.tool_agents(), &reg.sensitive_tools())
        .unwrap();
}

#[test]
fn exemplo_de_intents_valida() {
    use omasky_core::user_intents::{Catalog, load};
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("intents.toml");
    std::fs::write(&path, include_str!("../config/intents.example.toml")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let catalog = Catalog {
        apps: ["firefox".to_string()].into(),
        commands: ["system lock".to_string()].into(),
        commands_ok: true,
    };
    let res = load(&path, &catalog);
    assert!(res.problems.is_empty(), "{:?}", res.problems);
    assert_eq!(res.intents.len(), 4);
}

#[test]
fn exemplo_de_tasks_valida() {
    use omasky_core::tasks::TaskSet;
    use omasky_hands::sandbox::SandboxCtx;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let ctx = SandboxCtx {
        home: home.clone(),
        runtime_dir: dir.path().join("run"),
        config_dir: home.join(".config/omasky"),
        state_dir: home.join(".local/state/omasky"),
        daemon_pid: std::process::id(),
    };
    let path = dir.path().join("tasks.toml");
    std::fs::write(&path, include_str!("../config/tasks.example.toml")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let load = TaskSet::load(&path, &ctx);
    assert!(load.problems.is_empty(), "{:?}", load.problems);
    assert_eq!(load.set.len(), 3);
    assert!(load.set.iter().all(|t| !t.spec.network));
}

#[test]
fn exemplo_de_config_valida_com_modos_desligados() {
    let c: omasky_core::config::Config =
        toml::from_str(include_str!("../config/config.example.toml")).unwrap();
    c.validate().unwrap();
    assert!(!c.modes.enabled && !c.modes.notes.enabled);
}

#[test]
fn exemplo_de_config_valida_com_overlay_desligado() {
    let texto = include_str!("../config/config.example.toml");
    assert!(
        texto
            .lines()
            .any(|l| l.trim() == "[overlay]" || l.starts_with("[overlay]")),
        "seção [overlay] ausente"
    );
    assert!(
        texto
            .lines()
            .filter(|l| l.contains("enabled") && l.contains("gota"))
            .all(|l| l.trim_start().starts_with('#')),
        "enabled do overlay deve estar comentado"
    );
    let c: omasky_core::config::Config = toml::from_str(texto).unwrap();
    c.validate().unwrap();
    assert!(!c.overlay.enabled);
}
