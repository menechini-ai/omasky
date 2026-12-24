//! Agentes: cada um com provider, modelo, instruções, ferramentas e limites próprios.
//! Configuração em `agents.toml`, validada contra os providers e o registro de ferramentas.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;

use crate::ORCHESTRATOR;
use crate::providers::{Protocol, ProvidersFile};

/// Rota de leitura do agente `vision`: imagem quando o provider aceita, ou OCR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum VisionRoute {
    /// Usa imagem se o provider declara `images = true`; senão OCR.
    #[default]
    Auto,
    /// Força OCR, mesmo com provider que aceita imagens.
    Ocr,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentCfg {
    #[serde(default = "yes")]
    pub enabled: bool,
    pub provider: String,
    /// Vazio: usa o `default_model` do provider.
    #[serde(default)]
    pub model: String,
    pub temperature: Option<f32>,
    #[serde(default = "default_max_tool_calls")]
    pub max_tool_calls: u32,
    /// Tempo máximo de um turno do agente, em segundos.
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// Instruções do agente (prompt de sistema). Vazio: as padrão do papel.
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    /// O modelo precisa aceitar imagens (agente de visão).
    #[serde(default)]
    pub requires_images: bool,
    /// Rota de leitura do agente `vision`; os outros agentes não podem declarar.
    #[serde(default)]
    pub vision_route: Option<VisionRoute>,
    /// Permite que as ferramentas sensíveis deste agente sirvam a um provider remoto
    /// (o dele ou o do orchestrator, que recebe o resultado da delegação).
    #[serde(default)]
    pub allow_remote_sensitive: bool,
}

fn yes() -> bool {
    true
}
fn default_max_tool_calls() -> u32 {
    8
}
fn default_timeout() -> u64 {
    60
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentsFile {
    #[serde(default)]
    pub agents: BTreeMap<String, AgentCfg>,
}

impl AgentsFile {
    /// Interpreta o texto já lido (o doctor lê uma vez com teto e chama isto).
    pub fn parse(path: &Path, text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| format!("agents.toml inválido ({}): {e}", path.display()))
    }

    /// Arquivo ausente: nenhum agente (o daemon continua fazendo eco).
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(path, &text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("não consegui ler {}: {e}", path.display())),
        }
    }

    /// Confere cada agente contra os providers e o registro de ferramentas.
    /// `tool_agents`: ferramenta -> agentes que o registro autoriza. `sensitive`: ferramentas
    /// que expõem dados pessoais. Agentes desativados só têm o nome conferido.
    pub fn validate(
        &self,
        providers: &ProvidersFile,
        tool_agents: &BTreeMap<String, Vec<String>>,
        sensitive: &BTreeSet<String>,
    ) -> Result<(), String> {
        let remote = |provider: &str| {
            providers
                .providers
                .get(provider)
                .is_some_and(|p| !p.is_local())
        };
        let orchestrator_remote = self
            .agents
            .get(ORCHESTRATOR)
            .is_some_and(|o| o.enabled && remote(&o.provider));
        for (id, a) in &self.agents {
            if id.is_empty()
                || !id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            {
                return Err(format!(
                    "agente '{id}': use só letras minúsculas, números e '_'"
                ));
            }
            if !a.enabled {
                continue;
            }
            if a.vision_route.is_some() && id != crate::VISION {
                return Err(format!(
                    "agente '{id}': vision_route só vale para o agente '{}'",
                    crate::VISION
                ));
            }
            if a.vision_route == Some(VisionRoute::Ocr) && a.requires_images {
                return Err(format!(
                    "agente '{id}': vision_route = \"ocr\" não combina com requires_images = true"
                ));
            }
            if a.max_tool_calls == 0 || a.max_tool_calls > 32 {
                return Err(format!(
                    "agente '{id}': max_tool_calls deve ficar entre 1 e 32"
                ));
            }
            if a.timeout_secs == 0 || a.timeout_secs > 600 {
                return Err(format!(
                    "agente '{id}': timeout_secs deve ficar entre 1 e 600"
                ));
            }
            for tool in &a.allowed_tools {
                let Some(authorized) = tool_agents.get(tool) else {
                    return Err(format!(
                        "agente '{id}': a ferramenta '{tool}' não existe no registro"
                    ));
                };
                if !authorized.contains(id) {
                    return Err(format!(
                        "agente '{id}': o registro não autoriza o agente '{id}' a usar a ferramenta '{tool}'"
                    ));
                }
            }
            let provider = providers
                .providers
                .get(&a.provider)
                .ok_or_else(|| format!("agente '{id}': o provider '{}' não existe", a.provider))?;
            if !provider.enabled {
                return Err(format!(
                    "agente '{id}': o provider '{}' está desativado",
                    a.provider
                ));
            }
            if provider.protocol == Protocol::ClaudeCli
                && (!a.allowed_tools.is_empty() || a.requires_images)
            {
                let what = if a.allowed_tools.is_empty() {
                    "requires_images"
                } else {
                    "allowed_tools"
                };
                return Err(format!(
                    "agente '{id}': o provider '{}' (claude-cli) só gera texto e não executa ferramentas; remova {what}",
                    a.provider
                ));
            }
            if provider.protocol != Protocol::ClaudeCli
                && a.model.is_empty()
                && provider.default_model.is_empty()
            {
                return Err(format!(
                    "agente '{id}': sem modelo (defina model no agente ou default_model no provider '{}')",
                    a.provider
                ));
            }
            if !a.allowed_tools.is_empty() && !provider.tools {
                return Err(format!(
                    "agente '{id}': tem ferramentas, mas o provider '{}' não declara tools = true",
                    a.provider
                ));
            }
            if !a.allow_remote_sensitive
                && let Some(tool) = a.allowed_tools.iter().find(|t| sensitive.contains(*t))
            {
                if !provider.is_local() {
                    return Err(format!(
                        "agente '{id}': a ferramenta sensível '{tool}' enviaria dados ao provider remoto '{}' (use allow_remote_sensitive = true para aceitar)",
                        a.provider
                    ));
                }
                if orchestrator_remote {
                    return Err(format!(
                        "agente '{id}': a ferramenta sensível '{tool}' devolveria dados ao orchestrator, que usa um provider remoto (use allow_remote_sensitive = true para aceitar)"
                    ));
                }
                if a.allowed_tools.iter().any(|t| t == "delegate_agent")
                    && let Some((other, o)) = self
                        .agents
                        .iter()
                        .find(|(oid, o)| *oid != id && o.enabled && remote(&o.provider))
                {
                    return Err(format!(
                        "agente '{id}': a ferramenta sensível '{tool}' pode chegar, por delegate_agent, ao agente '{other}' com provider remoto '{}' (use allow_remote_sensitive = true para aceitar)",
                        o.provider
                    ));
                }
            }
            if a.requires_images && !provider.images {
                return Err(format!(
                    "agente '{id}': precisa de imagens, mas o provider '{}' não declara images = true",
                    a.provider
                ));
            }
        }
        Ok(())
    }

    /// Rota efetiva do agente `vision`: imagem só com provider ativo que declara
    /// `images = true` e sem `vision_route = "ocr"`. Nunca depende do modelo.
    pub fn vision_uses_images(&self, providers: &ProvidersFile) -> bool {
        let Some(a) = self.agents.get(crate::VISION) else {
            return false;
        };
        if !a.enabled || a.vision_route == Some(VisionRoute::Ocr) {
            return false;
        }
        providers
            .providers
            .get(&a.provider)
            .is_some_and(|p| p.enabled && p.images && p.protocol.supports_images())
    }

    /// Modelo efetivo de um agente: o dele ou o padrão do provider.
    pub fn model_of(&self, id: &str, providers: &ProvidersFile) -> Option<String> {
        let a = self.agents.get(id)?;
        if !a.model.is_empty() {
            return Some(a.model.clone());
        }
        let p = providers.providers.get(&a.provider)?;
        match (p.default_model.as_str(), p.protocol) {
            ("", Protocol::ClaudeCli) => Some("(padrão do plano)".to_string()),
            ("", _) => None,
            (m, _) => Some(m.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn providers(images: bool, tools: bool) -> ProvidersFile {
        toml::from_str(&format!(
            "[providers.p]\nname=\"P\"\nprotocol=\"openai-chat\"\nbase_url=\"http://localhost:1/v1\"\ndefault_model=\"m\"\ntools={tools}\nimages={images}\n[providers.sem_modelo]\nname=\"S\"\nprotocol=\"openai-chat\"\nbase_url=\"http://localhost:1/v1\"\ntools=true\n"
        ))
        .unwrap()
    }

    fn agents(toml_text: &str) -> AgentsFile {
        toml::from_str(toml_text).unwrap()
    }

    fn tools() -> BTreeMap<String, Vec<String>> {
        [
            ("get_themes", vec!["system"]),
            ("get_windows", vec!["desktop"]),
            ("delegate_agent", vec!["orchestrator"]),
        ]
        .into_iter()
        .map(|(t, a)| (t.to_string(), a.into_iter().map(String::from).collect()))
        .collect()
    }

    fn sensitive() -> BTreeSet<String> {
        BTreeSet::from(["get_windows".to_string()])
    }

    fn with_remote() -> ProvidersFile {
        let mut p = providers(false, true);
        let extra: ProvidersFile = toml::from_str(
            "[providers.r]\nname=\"R\"\nprotocol=\"openai-chat\"\nbase_url=\"https://api.example.com/v1\"\ndefault_model=\"m\"\ntools=true\n",
        )
        .unwrap();
        p.providers.extend(extra.providers);
        p
    }

    fn with_claude() -> ProvidersFile {
        let mut p = providers(false, true);
        let extra: ProvidersFile =
            toml::from_str("[providers.c]\nname=\"C\"\nprotocol=\"claude-cli\"\n").unwrap();
        p.providers.extend(extra.providers);
        p
    }

    #[test]
    fn agente_com_ferramentas_em_claude_cli_e_recusado() {
        let p = with_claude();
        for body in ["allowed_tools=[\"get_themes\"]\n", "requires_images=true\n"] {
            let t = format!("[agents.system]\nprovider=\"c\"\n{body}");
            let e = agents(&t).validate(&p, &tools(), &sensitive()).unwrap_err();
            assert!(e.contains("só gera texto") && e.contains("'c'"), "{e}");
        }
    }

    #[test]
    fn claude_cli_sem_modelo_usa_o_padrao_do_plano() {
        let p = with_claude();
        let a = agents("[agents.orchestrator]\nprovider=\"c\"\n");
        a.validate(&p, &tools(), &sensitive()).unwrap();
        assert_eq!(
            a.model_of("orchestrator", &p).as_deref(),
            Some("(padrão do plano)")
        );
        let b = agents("[agents.orchestrator]\nprovider=\"c\"\nmodel=\"sonnet\"\n");
        assert_eq!(b.model_of("orchestrator", &p).as_deref(), Some("sonnet"));
    }

    #[test]
    fn claude_cli_conta_como_remoto_para_ferramenta_sensivel() {
        let p = with_claude();
        let base = "[agents.orchestrator]\nprovider=\"c\"\n[agents.desktop]\nprovider=\"p\"\nallowed_tools=[\"get_windows\"]\n";
        let e = agents(base)
            .validate(&p, &tools(), &sensitive())
            .unwrap_err();
        assert!(e.contains("desktop") && e.contains("orchestrator"), "{e}");
        let ok = format!("{base}allow_remote_sensitive=true\n");
        agents(&ok).validate(&p, &tools(), &sensitive()).unwrap();
    }

    #[test]
    fn registro_precisa_autorizar_o_agente() {
        let a = agents("[agents.vision]\nprovider=\"p\"\nallowed_tools=[\"get_themes\"]\n");
        let e = a
            .validate(&providers(false, true), &tools(), &sensitive())
            .unwrap_err();
        assert!(
            e.contains("vision") && e.contains("get_themes") && e.contains("autoriza"),
            "{e}"
        );
    }

    #[test]
    fn ferramenta_sensivel_com_provider_remoto_exige_permissao() {
        let p = with_remote();
        // sub-agente remoto
        let base = "[agents.orchestrator]\nprovider=\"p\"\n[agents.desktop]\nprovider=\"r\"\nallowed_tools=[\"get_windows\"]\n";
        let e = agents(base)
            .validate(&p, &tools(), &sensitive())
            .unwrap_err();
        assert!(
            e.contains("desktop") && e.contains("get_windows") && e.contains("'r'"),
            "{e}"
        );
        let ok = format!("{base}allow_remote_sensitive=true\n");
        agents(&ok).validate(&p, &tools(), &sensitive()).unwrap();
        // sub-agente local, mas orchestrator remoto
        let base = "[agents.orchestrator]\nprovider=\"r\"\n[agents.desktop]\nprovider=\"p\"\nallowed_tools=[\"get_windows\"]\n";
        let e = agents(base)
            .validate(&p, &tools(), &sensitive())
            .unwrap_err();
        assert!(e.contains("desktop") && e.contains("orchestrator"), "{e}");
        // tudo local: passa
        let base = "[agents.orchestrator]\nprovider=\"p\"\n[agents.desktop]\nprovider=\"p\"\nallowed_tools=[\"get_windows\"]\n";
        agents(base).validate(&p, &tools(), &sensitive()).unwrap();
    }

    #[test]
    fn agente_sensivel_que_delega_a_provider_remoto_exige_permissao() {
        let p = with_remote();
        let mut t = tools();
        t.get_mut("get_windows")
            .unwrap()
            .push("orchestrator".into());
        let base = "[agents.orchestrator]\nprovider=\"p\"\nallowed_tools=[\"get_windows\",\"delegate_agent\"]\n[agents.system]\nprovider=\"r\"\n";
        let e = agents(base).validate(&p, &t, &sensitive()).unwrap_err();
        assert!(
            e.contains("orchestrator")
                && e.contains("get_windows")
                && e.contains("system")
                && e.contains("'r'"),
            "{e}"
        );
        let ok = base.replace(
            "allowed_tools",
            "allow_remote_sensitive=true\nallowed_tools",
        );
        agents(&ok).validate(&p, &t, &sensitive()).unwrap();
        // sem sub-agente remoto ativo: passa
        let local = base.replace("provider=\"r\"", "provider=\"p\"");
        agents(&local).validate(&p, &t, &sensitive()).unwrap();
        let off = format!("{base}enabled=false\n");
        agents(&off).validate(&p, &t, &sensitive()).unwrap();
    }

    #[test]
    fn agente_valido_e_padroes() {
        let a = agents("[agents.system]\nprovider=\"p\"\nallowed_tools=[\"get_themes\"]\n");
        a.validate(&providers(false, true), &tools(), &sensitive())
            .unwrap();
        let cfg = &a.agents["system"];
        assert_eq!(
            (cfg.max_tool_calls, cfg.timeout_secs, cfg.enabled),
            (8, 60, true)
        );
    }

    #[test]
    fn agents_ferramenta_inexistente() {
        let a = agents(
            "[agents.system]\nprovider=\"p\"\nallowed_tools=[\"get_themes\",\"apaga_tudo\"]\n",
        );
        let e = a
            .validate(&providers(false, true), &tools(), &sensitive())
            .unwrap_err();
        assert!(e.contains("apaga_tudo") && e.contains("system"), "{e}");
    }

    #[test]
    fn agents_visao_exige_imagens() {
        let a = agents("[agents.vision]\nprovider=\"p\"\nrequires_images=true\n");
        let e = a
            .validate(&providers(false, true), &tools(), &sensitive())
            .unwrap_err();
        assert!(e.contains("vision") && e.contains("imagens"), "{e}");
        a.validate(&providers(true, true), &tools(), &sensitive())
            .unwrap();
    }

    #[test]
    fn vision_route_escolhe_pela_capacidade_nunca_pelo_modelo() {
        let sem_imgs = providers(false, true);
        let com_imgs = providers(true, true);
        let base = "[agents.vision]\nprovider=\"p\"\n";
        let auto = agents(base);
        auto.validate(&sem_imgs, &tools(), &sensitive()).unwrap();
        auto.validate(&com_imgs, &tools(), &sensitive()).unwrap();
        assert!(!auto.vision_uses_images(&sem_imgs));
        assert!(auto.vision_uses_images(&com_imgs));

        let ocr = agents("[agents.vision]\nprovider=\"p\"\nvision_route=\"ocr\"\n");
        ocr.validate(&com_imgs, &tools(), &sensitive()).unwrap();
        assert!(!ocr.vision_uses_images(&com_imgs));

        let mut off = com_imgs.clone();
        off.providers.get_mut("p").unwrap().enabled = false;
        assert!(!auto.vision_uses_images(&off));

        let desligado = agents("[agents.vision]\nprovider=\"p\"\nenabled=false\n");
        assert!(!desligado.vision_uses_images(&com_imgs));

        let sem_vision = agents("[agents.system]\nprovider=\"p\"\n");
        assert!(!sem_vision.vision_uses_images(&com_imgs));

        let exige = agents("[agents.vision]\nprovider=\"p\"\nrequires_images=true\n");
        exige.validate(&com_imgs, &tools(), &sensitive()).unwrap();
        assert!(exige.vision_uses_images(&com_imgs));
    }

    #[test]
    fn vision_route_so_vale_para_vision_e_nao_contradiz_requires_images() {
        let p = providers(true, true);
        for agente in [
            "[agents.system]\nprovider=\"p\"\nvision_route=\"auto\"\n",
            "[agents.system]\nprovider=\"p\"\nvision_route=\"ocr\"\n",
        ] {
            let e = agents(agente)
                .validate(&p, &tools(), &sensitive())
                .unwrap_err();
            assert!(e.contains("vision_route") && e.contains("vision"), "{e}");
        }
        agents("[agents.vision]\nprovider=\"p\"\nvision_route=\"auto\"\n")
            .validate(&p, &tools(), &sensitive())
            .unwrap();
        let e =
            agents("[agents.vision]\nprovider=\"p\"\nrequires_images=true\nvision_route=\"ocr\"\n")
                .validate(&p, &tools(), &sensitive())
                .unwrap_err();
        assert!(
            e.contains("vision_route") && e.contains("requires_images"),
            "{e}"
        );
        assert!(
            toml::from_str::<AgentsFile>(
                "[agents.vision]\nprovider=\"p\"\nvision_route=\"modelo\"\n"
            )
            .is_err()
        );
    }

    #[test]
    fn ferramentas_exigem_provider_com_tools() {
        let a = agents("[agents.system]\nprovider=\"p\"\nallowed_tools=[\"get_themes\"]\n");
        let e = a
            .validate(&providers(false, false), &tools(), &sensitive())
            .unwrap_err();
        assert!(e.contains("tools"), "{e}");
        // Agente sem ferramentas não exige.
        let b = agents("[agents.productivity]\nprovider=\"p\"\n");
        b.validate(&providers(false, false), &tools(), &sensitive())
            .unwrap();
    }

    #[test]
    fn provider_desconhecido_ou_desativado_e_sem_modelo() {
        let e = agents("[agents.a]\nprovider=\"nao_existe\"\n")
            .validate(&providers(false, true), &tools(), &sensitive())
            .unwrap_err();
        assert!(e.contains("nao_existe"), "{e}");
        let e = agents("[agents.a]\nprovider=\"sem_modelo\"\n")
            .validate(&providers(false, true), &tools(), &sensitive())
            .unwrap_err();
        assert!(e.contains("modelo"), "{e}");
        agents("[agents.a]\nprovider=\"sem_modelo\"\nmodel=\"x\"\n")
            .validate(&providers(false, true), &tools(), &sensitive())
            .unwrap();
        let mut p = providers(false, true);
        p.providers.get_mut("p").unwrap().enabled = false;
        let e = agents("[agents.a]\nprovider=\"p\"\n")
            .validate(&p, &tools(), &sensitive())
            .unwrap_err();
        assert!(e.contains("desativado"), "{e}");
    }

    #[test]
    fn agente_desativado_nao_e_validado_a_fundo() {
        agents("[agents.a]\nenabled=false\nprovider=\"nao_existe\"\nallowed_tools=[\"x\"]\n")
            .validate(&providers(false, true), &tools(), &sensitive())
            .unwrap();
    }

    #[test]
    fn limites_invalidos_e_campo_desconhecido() {
        let p = providers(false, true);
        assert!(
            agents("[agents.a]\nprovider=\"p\"\nmax_tool_calls=0\n")
                .validate(&p, &tools(), &sensitive())
                .is_err()
        );
        assert!(
            agents("[agents.a]\nprovider=\"p\"\nmax_tool_calls=100\n")
                .validate(&p, &tools(), &sensitive())
                .is_err()
        );
        assert!(
            agents("[agents.a]\nprovider=\"p\"\ntimeout_secs=0\n")
                .validate(&p, &tools(), &sensitive())
                .is_err()
        );
        assert!(
            toml::from_str::<AgentsFile>("[agents.a]\nprovider=\"p\"\napi_key=\"x\"\n").is_err()
        );
        assert!(
            agents("[agents.\"nome ruim\"]\nprovider=\"p\"\n")
                .validate(&p, &tools(), &sensitive())
                .is_err()
        );
    }

    #[test]
    fn arquivo_ausente_e_vazio_e_arquivo_invalido_falha() {
        let d = tempfile::tempdir().unwrap();
        assert!(
            AgentsFile::load(&d.path().join("nao-existe.toml"))
                .unwrap()
                .agents
                .is_empty()
        );
        let path = d.path().join("agents.toml");
        std::fs::write(&path, "[agents.a\n").unwrap();
        assert!(AgentsFile::load(&path).unwrap_err().contains("agents.toml"));
    }

    // T10 (A7): ferramenta sensível do Grupo A também exige allow_remote_sensitive.
    #[test]
    fn acao_do_grupo_a_remota_sem_allow_remote_sensitive_falha_na_validacao() {
        let p = with_remote();
        let mut tools = tools();
        tools.insert("type_text".into(), vec!["desktop".into()]);
        let mut sens = sensitive();
        sens.insert("type_text".into());
        let base = "[agents.orchestrator]\nprovider=\"p\"\n[agents.desktop]\nprovider=\"r\"\nallowed_tools=[\"type_text\"]\n";
        let e = agents(base).validate(&p, &tools, &sens).unwrap_err();
        assert!(
            e.contains("desktop") && e.contains("type_text") && e.contains("'r'"),
            "{e}"
        );
        let ok = format!("{base}allow_remote_sensitive=true\n");
        agents(&ok).validate(&p, &tools, &sens).unwrap();
        let local = "[agents.orchestrator]\nprovider=\"p\"\n[agents.desktop]\nprovider=\"p\"\nallowed_tools=[\"type_text\"]\n";
        agents(local).validate(&p, &tools, &sens).unwrap();
    }

    // T12 (CA7)
    #[test]
    fn list_directory_remoto_sem_allow_remote_sensitive_falha_na_validacao() {
        let p = with_remote();
        let mut tools = tools();
        tools.insert("list_directory".into(), vec!["vision".into()]);
        let mut sens = sensitive();
        sens.insert("list_directory".into());
        let base = "[agents.orchestrator]\nprovider=\"p\"\n[agents.vision]\nprovider=\"r\"\nallowed_tools=[\"list_directory\"]\n";
        let e = agents(base).validate(&p, &tools, &sens).unwrap_err();
        assert!(
            e.contains("vision") && e.contains("list_directory") && e.contains("'r'"),
            "{e}"
        );
        let ok = format!("{base}allow_remote_sensitive=true\n");
        agents(&ok).validate(&p, &tools, &sens).unwrap();
        let local = "[agents.orchestrator]\nprovider=\"p\"\n[agents.vision]\nprovider=\"p\"\nallowed_tools=[\"list_directory\"]\n";
        agents(local).validate(&p, &tools, &sens).unwrap();
    }
}
