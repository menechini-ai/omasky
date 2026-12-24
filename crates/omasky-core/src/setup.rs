//! Monta o orquestrador a partir de `providers.toml` e `agents.toml`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use omasky_brain::ORCHESTRATOR;
use omasky_brain::agents::AgentsFile;
use omasky_brain::build_client;
use omasky_brain::providers::{
    ChatRequest, ChatResponse, LlmProvider, ProviderError, ProvidersFile,
};
use omasky_brain::usage::UsageMeter;
use omasky_brain::runner::Runner;
use omasky_hands::discovery::Discovery;
use omasky_hands::hypr::{Desktop, Unavailable};
use omasky_hands::screen::{Screen, UnavailableScreen};
use omasky_hands::tools::ReadTools;
use omasky_policy::registry::Registry;
use tokio_util::sync::CancellationToken;

use crate::host::DesktopHost;
use crate::tasks::TaskSet;
use crate::vision::ScreenGrant;

/// `Ok(None)`: não há agente `orchestrator` ativo (o daemon continua fazendo eco).
pub async fn build_runner(
    providers_path: &Path,
    agents_path: &Path,
) -> Result<Option<Arc<Runner>>, String> {
    build(
        providers_path,
        agents_path,
        true,
        Arc::new(Unavailable),
        no_screen(),
        None,
    )
    .await
}

/// Como `build_runner`, com o desktop injetado (usado pelo `main` com `Hyprctl`).
pub async fn build_runner_with_desktop(
    providers_path: &Path,
    agents_path: &Path,
    desktop: Arc<dyn Desktop>,
) -> Result<Option<Arc<Runner>>, String> {
    build(
        providers_path,
        agents_path,
        true,
        desktop,
        no_screen(),
        None,
    )
    .await
}

/// Como `build_runner_with_desktop`, com leitor de tela e `grant` compartilhado com o daemon
/// (usado pelo `main`).
pub async fn build_runner_with_vision(
    providers_path: &Path,
    agents_path: &Path,
    desktop: Arc<dyn Desktop>,
    screen: Arc<dyn Screen>,
    grant: ScreenGrant,
    tasks: Option<Arc<TaskSet>>,
) -> Result<Option<Arc<Runner>>, String> {
    build(
        providers_path,
        agents_path,
        true,
        desktop,
        (screen, grant),
        tasks,
    )
    .await
}

/// Como `build_runner_with_vision`, mas basta haver algum agente ativo (`omasky agents ask vision`).
pub async fn build_any_runner_with_vision(
    providers_path: &Path,
    agents_path: &Path,
    screen: Arc<dyn Screen>,
    grant: ScreenGrant,
    tasks: Option<Arc<TaskSet>>,
) -> Result<Option<Arc<Runner>>, String> {
    build(
        providers_path,
        agents_path,
        false,
        Arc::new(Unavailable),
        (screen, grant),
        tasks,
    )
    .await
}

fn no_screen() -> (Arc<dyn Screen>, ScreenGrant) {
    (Arc::new(UnavailableScreen), ScreenGrant::new())
}

/// Como `build_runner`, mas basta haver algum agente ativo (usado por `omasky agents`).
/// `Ok(None)`: nenhum agente ativo.
pub async fn build_any_runner(
    providers_path: &Path,
    agents_path: &Path,
) -> Result<Option<Arc<Runner>>, String> {
    build(
        providers_path,
        agents_path,
        false,
        Arc::new(Unavailable),
        no_screen(),
        None,
    )
    .await
}

/// Envolve um provider e registra cada chamada no medidor diário (sem texto nem modelo).
/// Falha de escrita nunca falha o chat.
struct MeteredProvider {
    inner: Arc<dyn LlmProvider>,
    provider: String,
    meter: UsageMeter,
}

#[async_trait::async_trait]
impl LlmProvider for MeteredProvider {
    async fn chat(
        &self,
        req: &ChatRequest,
        token: &CancellationToken,
    ) -> Result<ChatResponse, ProviderError> {
        let result = self.inner.chat(req, token).await;
        let (input, output) = match &result {
            Ok(r) => (r.input_tokens, r.output_tokens),
            Err(_) => (None, None),
        };
        if let Err(e) = self.meter.record(&self.provider, input, output) {
            tracing::warn!("medidor de uso: {e}");
        }
        result
    }

    async fn models(&self, token: &CancellationToken) -> Result<Vec<String>, ProviderError> {
        self.inner.models(token).await
    }
}

/// Provider que falhou ao subir: toda chamada devolve a mesma frase fixa.
struct FailedProvider(&'static str);

#[async_trait::async_trait]
impl LlmProvider for FailedProvider {
    async fn chat(
        &self,
        _req: &ChatRequest,
        _token: &CancellationToken,
    ) -> Result<ChatResponse, ProviderError> {
        Err(ProviderError::Cli(self.0))
    }

    async fn models(&self, _token: &CancellationToken) -> Result<Vec<String>, ProviderError> {
        Err(ProviderError::Cli(self.0))
    }
}

async fn build(
    providers_path: &Path,
    agents_path: &Path,
    need_orchestrator: bool,
    desktop: Arc<dyn Desktop>,
    (screen, grant): (Arc<dyn Screen>, ScreenGrant),
    tasks: Option<Arc<TaskSet>>,
) -> Result<Option<Arc<Runner>>, String> {
    let agents = AgentsFile::load(agents_path)?;
    let providers = ProvidersFile::load(providers_path).map_err(|e| e.to_string())?;
    let registry = Registry::builtin();
    agents.validate(
        &providers,
        &registry.tool_agents(),
        &registry.sensitive_tools(),
    )?;
    let active = |id: &str| agents.agents.get(id).is_some_and(|a| a.enabled);
    let wanted = if need_orchestrator {
        active(ORCHESTRATOR)
    } else {
        agents.agents.values().any(|a| a.enabled)
    };
    if !wanted {
        return Ok(None);
    }
    let mut clients: BTreeMap<String, Arc<dyn LlmProvider>> = BTreeMap::new();
    for cfg in agents.agents.values().filter(|a| a.enabled) {
        if clients.contains_key(&cfg.provider) {
            continue;
        }
        let pcfg = providers.get(&cfg.provider).map_err(|e| e.to_string())?;
        let client = match build_client(&cfg.provider, pcfg).await {
            Ok(c) => c,
            // Daemon: o `claude` ausente não derruba as intents locais; cada chat devolve a frase.
            Err(ProviderError::Cli(msg)) if need_orchestrator => {
                tracing::warn!("provider '{}' indisponível: {msg}", cfg.provider);
                Arc::new(FailedProvider(msg))
            }
            Err(e) => return Err(e.to_string()),
        };
        let client: Arc<dyn LlmProvider> = Arc::new(MeteredProvider {
            inner: client,
            provider: cfg.provider.clone(),
            meter: UsageMeter::new(crate::config::state_dir().join("usage.json")),
        });
        clients.insert(cfg.provider.clone(), client);
    }
    let mut host = DesktopHost::new(registry, ReadTools::new(Discovery::default()))
        .with_desktop(desktop)
        .with_screen(screen, grant.clone())
        .with_tmux(Arc::new(omasky_hands::tmux::SystemTmux::default()))
        .with_clipboard(Arc::new(omasky_hands::clipboard::SystemClipboard::default()))
        .with_act(Arc::new(omasky_hands::act::SystemAct::default()));
    // Pastas permitidas de `[folders]` (mesmo config.toml do daemon). Config ilegível: sem
    // raízes, e `list_directory` recusa tudo (falha segura).
    let roots = crate::config::Config::load(None)
        .map(|(cfg, _)| cfg.folders.allow_roots(&crate::config::home()))
        .unwrap_or_default();
    host = host.with_folders(roots, grant);
    if let Some(tasks) = tasks {
        host = host.with_tasks(tasks);
    }
    Ok(Some(Arc::new(Runner::new(
        agents,
        providers,
        clients,
        Arc::new(host),
    ))))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROVIDERS: &str = r#"
[providers.local]
name = "Local"
protocol = "openai-chat"
base_url = "http://127.0.0.1:9/v1"
default_model = "m"
tools = true
"#;

    fn write(
        dir: &Path,
        providers: &str,
        agents: Option<&str>,
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        let (p, a) = (dir.join("providers.toml"), dir.join("agents.toml"));
        std::fs::write(&p, providers).unwrap();
        if let Some(agents) = agents {
            std::fs::write(&a, agents).unwrap();
        }
        (p, a)
    }

    #[tokio::test]
    async fn sem_orchestrator_devolve_none() {
        let dir = tempfile::tempdir().unwrap();
        let (p, a) = write(dir.path(), PROVIDERS, None);
        assert!(build_runner(&p, &a).await.unwrap().is_none());
        std::fs::write(
            &a,
            "[agents.system]\nprovider = \"local\"\nallowed_tools = [\"get_themes\"]\n",
        )
        .unwrap();
        assert!(build_runner(&p, &a).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn registro_nao_autoriza_agente_vira_erro_com_o_par() {
        let dir = tempfile::tempdir().unwrap();
        let (p, a) = write(
            dir.path(),
            PROVIDERS,
            Some("[agents.orchestrator]\nprovider = \"local\"\nallowed_tools = [\"get_themes\"]\n"),
        );
        let err = build_runner(&p, &a).await.err().expect("deveria falhar");
        assert!(
            err.contains("orchestrator") && err.contains("get_themes"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn ferramenta_inexistente_vira_erro_com_o_nome() {
        let dir = tempfile::tempdir().unwrap();
        let (p, a) = write(
            dir.path(),
            PROVIDERS,
            Some("[agents.orchestrator]\nprovider = \"local\"\nallowed_tools = [\"voar\"]\n"),
        );
        let err = build_runner(&p, &a).await.err().expect("deveria falhar");
        assert!(err.contains("voar"), "{err}");
    }

    #[tokio::test]
    async fn claude_cli_monta_o_runner_sem_ferramentas() {
        let dir = tempfile::tempdir().unwrap();
        let (p, a) = write(
            dir.path(),
            "[providers.claude]\nname = \"Claude\"\nprotocol = \"claude-cli\"\n",
            Some("[agents.orchestrator]\nprovider = \"claude\"\n"),
        );
        let runner = build_runner(&p, &a).await.unwrap().expect("runner");
        let info = runner.describe(omasky_brain::ORCHESTRATOR).unwrap();
        assert_eq!(info.provider, "claude");
        assert!(info.remote);
    }

    #[test]
    fn registro_autoriza_o_orchestrator_da_brain_a_delegar() {
        assert_eq!(omasky_brain::ORCHESTRATOR, "orchestrator");
        let reg = omasky_policy::registry::Registry::builtin();
        let allowed = vec!["delegate_agent".to_string()];
        let args = serde_json::json!({"agent": "system", "task": "x"});
        reg.authorize(
            omasky_brain::ORCHESTRATOR,
            &allowed,
            "delegate_agent",
            &args,
        )
        .unwrap();
        assert_eq!(
            reg.tool_agents()["delegate_agent"],
            vec![omasky_brain::ORCHESTRATOR.to_string()]
        );
    }
}
