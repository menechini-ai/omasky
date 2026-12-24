//! Avisos de privacidade compartilhados por `start` e `doctor` (decisão 6-6).
//!
//! Só o texto; quem chama escolhe o prefixo e o canal (log ou saída do doctor).

use omasky_brain::agents::AgentsFile;
use omasky_brain::providers::{Protocol, ProvidersFile};
use omasky_core::config::{Config, data_dir, home};

/// Aviso de privacidade do overlay, registrado no `start` quando ele está permitido.
pub const OVERLAY_NOTICE: &str = "o overlay mostra na tela o que você diz, o passo atual e o que o assistente responde por poucos segundos; fica só em memória, nada é gravado em disco nem enviado";

/// Privacidade e consumo do provider `claude-cli`.
pub const CLAUDE_NOTICE: &str =
    "o texto vai à Anthropic pelo `claude` e consome o limite do seu plano a cada frase";

const TTS_NOTICE: &str = "o texto das respostas faladas é enviado ao serviço Microsoft Edge TTS";
const TTS_NOTICE_KOKORO: &str = "a voz é o Kokoro local (kokoro-tts): o texto das respostas faladas é sintetizado na própria máquina e não sai por causa da fala";
const STT_NOTICE: &str = "o modo do Superwhisper (cloud ou offline) define se o áudio sai da máquina; confira com `superwhisper status`";
const SCREEN_NOTICE: &str = "a leitura de tela (só a pedido) extrai o texto com OCR local; com provider remoto o texto lido sai da máquina e o daemon pede o seu sim antes; o resumo é FALADO pelo Edge TTS (serviço externo da Microsoft), então trechos da tela podem sair da máquina mesmo com provider local";
const SCREEN_NOTICE_KOKORO: &str = "a leitura de tela (só a pedido) extrai o texto com OCR local; com provider remoto o texto lido sai da máquina e o daemon pede o seu sim antes; a fala usa o Kokoro local e não envia o texto a serviço externo";
const REMOTE_ACTIVATION_NOTICE: &str = "ativar ou definir um provider remoto envia o texto das frases e do contexto para fora da máquina; `settings set`/`providers add` exigem --yes com este aviso";
const MODES_NOTICE: &str = "o modo reunião não é gravação e não impede o microfone de transcrever; o Superwhisper pode guardar áudio e histórico por conta própria";
const TITLES_NOTICE: &str = "títulos de janela serão lidos e enviados ao agente vision";
const IMAGES_NOTICE: &str = "a rota de imagem do agente vision está configurada: as janelas podem ser capturadas como imagens (com rostos e dados visíveis) e, com provider remoto, saem da máquina após o seu sim; nada é gravado em disco";
const REMOTE_NOTICE: &str = "há provider remoto ativo: o texto das frases e do contexto enviado ao agente sai da máquina; confira com `omasky providers list`";

/// Avisos que valem para a configuração atual, na ordem em que o `start` os registra.
pub fn notices(cfg: &Config, providers: &ProvidersFile, agents: &AgentsFile) -> Vec<String> {
    let kokoro = cfg.mouth.provider == "kokoro";
    let mut list = vec![
        if kokoro {
            TTS_NOTICE_KOKORO.to_string()
        } else {
            TTS_NOTICE.to_string()
        },
        STT_NOTICE.to_string(),
        if kokoro {
            SCREEN_NOTICE_KOKORO.to_string()
        } else {
            SCREEN_NOTICE.to_string()
        },
    ];
    if cfg.modes.enabled {
        list.push(MODES_NOTICE.to_string());
    }
    if cfg.overlay.enabled {
        list.push(OVERLAY_NOTICE.to_string());
    }
    if cfg.modes.notes.enabled {
        list.push(format!(
            "no modo notas o que você dita vira linhas em {}/AAAA-MM-DD.md (0600); nada vai a modelo, ferramenta nem fala; o Omasky nunca apaga notas",
            data_dir().join("notes").display()
        ));
    }
    list.push(format!(
        "pastas permitidas: {}; nomes de pasta e de janela lidos a pedido vão ao provider remoto, se houver, só depois do seu sim",
        cfg.folders.allow_roots(&home()).len()
    ));
    if cfg.vision.window_titles {
        list.push(TITLES_NOTICE.to_string());
    }
    if agents.vision_uses_images(providers) {
        list.push(IMAGES_NOTICE.to_string());
    }
    let active = || providers.providers.values().filter(|p| p.enabled);
    if active().any(|p| p.protocol == Protocol::ClaudeCli) {
        list.push(CLAUDE_NOTICE.to_string());
    }
    if active().any(|p| p.protocol != Protocol::ClaudeCli && !p.is_local()) {
        list.push(REMOTE_NOTICE.to_string());
        list.push(REMOTE_ACTIVATION_NOTICE.to_string());
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(toml: &str) -> Config {
        let cfg: Config = toml::from_str(toml).unwrap();
        cfg.validate().unwrap();
        cfg
    }

    fn providers(toml: &str) -> ProvidersFile {
        toml::from_str(toml).unwrap()
    }

    fn any(list: &[String], needle: &str) -> bool {
        list.iter().any(|n| n.contains(needle))
    }

    #[test]
    fn avisos_de_privacidade_refletem_a_config() {
        let base = notices(
            &Config::default(),
            &ProvidersFile::default(),
            &AgentsFile::default(),
        );
        assert!(any(&base, "Edge TTS"), "{base:?}");
        assert!(any(&base, "Superwhisper"), "{base:?}");
        assert!(any(&base, "leitura de tela"), "{base:?}");
        for extra in ["overlay", "reunião", "notas", "títulos", "REMOTO", "plano"] {
            assert!(!any(&base, extra), "padrão não deveria citar `{extra}`");
        }

        let overlay = notices(
            &cfg("[overlay]\nenabled = true\n"),
            &ProvidersFile::default(),
            &AgentsFile::default(),
        );
        assert!(any(&overlay, "overlay"), "{overlay:?}");

        let modes = notices(
            &cfg("[modes]\nenabled = true\n"),
            &ProvidersFile::default(),
            &AgentsFile::default(),
        );
        assert!(any(&modes, "reunião"), "{modes:?}");
        assert!(!any(&modes, "notas"), "{modes:?}");

        let notes = notices(
            &cfg("[modes]\nenabled = true\n[modes.notes]\nenabled = true\n"),
            &ProvidersFile::default(),
            &AgentsFile::default(),
        );
        assert!(any(&notes, "notas"), "{notes:?}");

        let titles = notices(
            &cfg("[vision]\nwindow_titles = true\n"),
            &ProvidersFile::default(),
            &AgentsFile::default(),
        );
        assert!(any(&titles, "títulos de janela"), "{titles:?}");

        let remote = notices(
            &Config::default(),
            &providers(
                "[providers.r]\nname = \"R\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\n\
                 [providers.l]\nname = \"L\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"http://localhost:9/v1\"\n",
            ),
            &AgentsFile::default(),
        );
        assert!(any(&remote, "provider remoto ativo"), "{remote:?}");
        assert!(!any(&remote, "exemplo.test"), "vazou a URL: {remote:?}");

        let local = notices(
            &Config::default(),
            &providers(
                "[providers.l]\nname = \"L\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"http://localhost:9/v1\"\n",
            ),
            &AgentsFile::default(),
        );
        assert!(!any(&local, "provider remoto ativo"), "{local:?}");

        let desativado = notices(
            &Config::default(),
            &providers(
                "[providers.r]\nname = \"R\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\nenabled = false\n",
            ),
            &AgentsFile::default(),
        );
        assert!(!any(&desativado, "provider remoto ativo"), "{desativado:?}");

        let claude = notices(
            &Config::default(),
            &providers("[providers.c]\nname = \"C\"\nprotocol = \"claude-cli\"\n"),
            &AgentsFile::default(),
        );
        assert!(any(&claude, "Anthropic"), "{claude:?}");
    }

    #[test]
    fn aviso_da_rota_de_imagem_so_quando_configurada() {
        let com_imagens = providers(
            "[providers.p]\nname = \"P\"\nprotocol = \"openai-chat\"\n\
             base_url = \"https://api.exemplo.test/v1\"\nimages = true\n",
        );
        let sem_imagens = providers(
            "[providers.p]\nname = \"P\"\nprotocol = \"openai-chat\"\n\
             base_url = \"https://api.exemplo.test/v1\"\n",
        );
        let agente = |extra: &str| {
            toml::from_str::<AgentsFile>(&format!("[agents.vision]\nprovider = \"p\"\n{extra}"))
                .unwrap()
        };
        let cfg = Config::default();
        let ativo = notices(&cfg, &com_imagens, &agente(""));
        assert!(any(&ativo, "rota de imagem"), "{ativo:?}");
        assert!(!any(&ativo, "exemplo.test"), "vazou URL: {ativo:?}");

        for (prov, extra) in [
            (&sem_imagens, ""),
            (&com_imagens, "vision_route = \"ocr\"\n"),
            (&com_imagens, "enabled = false\n"),
        ] {
            let lista = notices(&cfg, prov, &agente(extra));
            assert!(!any(&lista, "rota de imagem"), "{extra}: {lista:?}");
        }
    }

    // T15 (CA10)
    #[test]
    fn aviso_de_pastas_permitidas_com_contagem_e_nomes_ao_remoto() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let c = cfg(&format!(
            "[folders]\nallow = [\"{}\", \"{}\"]\n",
            a.display(),
            b.display()
        ));
        let lista = notices(&c, &ProvidersFile::default(), &AgentsFile::default());
        let aviso = lista
            .iter()
            .find(|n| n.contains("pastas permitidas"))
            .unwrap_or_else(|| panic!("sem aviso de pastas: {lista:?}"));
        assert!(aviso.contains('2'), "contagem: {aviso}");
        assert!(
            aviso.contains("remoto"),
            "aviso de nomes ao remoto: {aviso}"
        );
        assert!(aviso.contains("nomes"), "{aviso}");
    }
}
