//! Cérebro: provedores de modelos, agentes e o laço do orquestrador.

pub mod agents;
pub mod claude_cli;
pub mod providers;
pub mod runner;
pub mod usage;

/// Nome do agente que recebe as frases do usuário e delega aos demais.
pub const ORCHESTRATOR: &str = "orchestrator";

/// Agente que lê a tela e o workspace.
pub const VISION: &str = "vision";

/// Escolhe o cliente pelo protocolo: `claude -p` (plano) ou HTTP.
pub async fn build_client(
    id: &str,
    cfg: &providers::ProviderCfg,
) -> Result<std::sync::Arc<dyn providers::LlmProvider>, providers::ProviderError> {
    match cfg.protocol {
        providers::Protocol::ClaudeCli => {
            Ok(std::sync::Arc::new(claude_cli::ClaudeCli::new(id, cfg)?))
        }
        _ => Ok(std::sync::Arc::new(
            providers::HttpProvider::new(id, cfg).await?,
        )),
    }
}
