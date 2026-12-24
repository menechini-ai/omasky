//! Configuração em `~/.config/omasky/config.toml`. Campos desconhecidos são recusados.
//!
//! Cada seção pertence ao crate do módulo (`omasky-ears`, `omasky-mouth`); aqui só se compõem.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

pub use omasky_ears::Ears;
pub use omasky_intents::Lang;
pub use omasky_mouth::Mouth;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("não consegui ler {0}: {1}")]
    Read(PathBuf, std::io::Error),
    #[error("configuração inválida em {0}: {1}")]
    Parse(PathBuf, toml::de::Error),
    #[error("configuração inválida: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub general: General,
    pub ears: Ears,
    pub mouth: Mouth,
    pub tasks: Tasks,
    pub modes: Modes,
    pub vision: Vision,
    pub overlay: Overlay,
    pub autonomy: Autonomy,
    pub folders: Folders,
}

/// `[folders]`: pastas que `list_directory` pode listar. `allow = []` não permite nenhuma.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Folders {
    pub allow: Vec<String>,
}

impl Default for Folders {
    fn default() -> Self {
        let allow = [
            "Downloads",
            "Documentos",
            "Documents",
            "Desktop",
            "Imagens",
            "Pictures",
        ];
        Self {
            allow: allow.iter().map(|d| format!("~/{d}")).collect(),
        }
    }
}

impl Folders {
    /// Raízes absolutas configuradas (`~/` expandido, relativas descartadas), existam ou não.
    pub fn configured_roots(&self, home: &Path) -> Vec<PathBuf> {
        self.allow
            .iter()
            .filter_map(|entry| {
                let path = match entry.strip_prefix("~/") {
                    Some(rest) => home.join(rest),
                    None => PathBuf::from(entry),
                };
                path.is_absolute().then_some(path)
            })
            .collect()
    }

    /// Raízes configuradas que existem como diretório.
    pub fn allow_roots(&self, home: &Path) -> Vec<PathBuf> {
        self.configured_roots(home)
            .into_iter()
            .filter(|p| p.is_dir())
            .collect()
    }
}

/// `[autonomy]`: nível de autonomia (confirm, dry-run, guide). Texto tolerante: o daemon
/// interpreta e o desconhecido vale `confirm`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Autonomy {
    pub mode: String,
}

impl Default for Autonomy {
    fn default() -> Self {
        Self {
            mode: "confirm".into(),
        }
    }
}

/// `[overlay]`: companion na tela (gota e legendas). Permissão e autostart; desligado por padrão.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Overlay {
    pub enabled: bool,
}

/// `[vision]`: o que a leitura de workspace pode incluir. Títulos desligados por padrão.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Vision {
    /// Inclui o título das janelas na listagem (e o envia ao provider, se remoto).
    pub window_titles: bool,
}

/// `[modes]`: modos reunião e notas. Desligado por padrão.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Modes {
    pub enabled: bool,
    pub notes: ModesNotes,
}

/// `[modes.notes]`: gravação de notas por voz. Exige `[modes] enabled = true`.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct ModesNotes {
    pub enabled: bool,
}

/// `[tasks]`: tarefas de fundo com sandbox. Desligado por padrão.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Tasks {
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct General {
    pub language: Lang,
}

impl Config {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.modes.notes.enabled && !self.modes.enabled {
            return Err(ConfigError::Invalid(
                "[modes.notes] enabled = true exige [modes] enabled = true".into(),
            ));
        }
        self.ears.validate().map_err(ConfigError::Invalid)?;
        self.mouth.validate().map_err(ConfigError::Invalid)
    }

    /// Interpreta e valida o texto já lido (o doctor lê uma vez com teto e chama isto).
    pub fn parse(text: &str, path: &Path) -> Result<Self, ConfigError> {
        let cfg: Config =
            toml::from_str(text).map_err(|e| ConfigError::Parse(path.to_path_buf(), e))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load(path: Option<&Path>) -> Result<(Config, PathBuf), ConfigError> {
        let path = path
            .map(Path::to_path_buf)
            .unwrap_or_else(|| config_dir().join("config.toml"));
        let cfg = match std::fs::read_to_string(&path) {
            Ok(text) => Config::parse(&text, &path)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(ConfigError::Read(path, e)),
        };
        Ok((cfg, path))
    }

    /// Executável do `edge-tts`: o configurado ou o do venv do uv.
    pub fn edge_command(&self) -> PathBuf {
        if self.mouth.edge_command.is_empty() {
            data_dir().join("edge-venv/bin/edge-tts")
        } else {
            PathBuf::from(&self.mouth.edge_command)
        }
    }

    /// Comando do `kokoro`: o configurado ou o do venv em `~/.local/share/omasky`.
    pub fn kokoro_command(&self) -> PathBuf {
        if self.mouth.kokoro_command.is_empty() {
            data_dir().join("kokoro-venv/bin/kokoro-tts")
        } else {
            PathBuf::from(&self.mouth.kokoro_command)
        }
    }
}

/// Lê um arquivo regular de até `max` bytes sem seguir FIFO (O_NONBLOCK) e sem reler o caminho.
/// `Ok(None)` se não existe. Usado pelo doctor antes de interpretar TOMLs.
pub fn read_regular(path: &Path, max: u64) -> Result<Option<String>, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    const O_NONBLOCK: i32 = 0o4000;

    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("não foi possível ler".into()),
    };
    if !meta.is_file() {
        return Err("não é um arquivo regular".into());
    }
    if meta.len() > max {
        return Err("maior que 1 MiB".into());
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(path)
        .map_err(|_| "não foi possível ler".to_string())?;
    if !file
        .metadata()
        .map_err(|_| "não foi possível ler".to_string())?
        .is_file()
    {
        return Err("não é um arquivo regular".into());
    }
    let mut text = String::new();
    file.take(max + 1)
        .read_to_string(&mut text)
        .map_err(|_| "não foi possível ler".to_string())?;
    if text.len() as u64 > max {
        return Err("maior que 1 MiB".into());
    }
    Ok(Some(text))
}

/// Diretório pessoal (`HOME`, ou `/` se ausente).
pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
        .join("omasky")
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share"))
        .join("omasky")
}

pub fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/state"))
        .join("omasky")
}

/// Diretório de execução do usuário (`$XDG_RUNTIME_DIR/omasky`). Sem ele não há socket seguro.
pub fn runtime_dir() -> Result<PathBuf, ConfigError> {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) if !d.is_empty() => Ok(PathBuf::from(d).join("omasky")),
        _ => Err(ConfigError::Invalid(
            "XDG_RUNTIME_DIR não está definido".into(),
        )),
    }
}

pub fn socket_path() -> Result<PathBuf, ConfigError> {
    Ok(runtime_dir()?.join("omasky.sock"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padrao_e_valido() {
        Config::default().validate().unwrap();
    }

    #[test]
    fn campo_desconhecido_e_recusado() {
        assert!(toml::from_str::<Config>("[ears]\nfoo = 1").is_err());
    }

    #[test]
    fn voz_com_hifen_inicial_e_recusada() {
        let mut c = Config::default();
        c.mouth.voice = "--help".into();
        assert!(c.validate().is_err());
    }

    #[test]
    fn taxa_invalida_e_recusada() {
        let mut c = Config::default();
        c.mouth.rate = "rapido".into();
        assert!(c.validate().is_err());
        c.mouth.rate = "-10%".into();
        c.validate().unwrap();
    }

    #[test]
    fn arquivo_inexistente_usa_padrao() {
        let (c, _) = Config::load(Some(Path::new("/nao/existe/config.toml"))).unwrap();
        assert_eq!(c.general.language, Lang::PtBr);
    }

    #[test]
    fn tasks_desligado_por_padrao_e_state_dir_fica_em_omasky() {
        assert!(!Config::default().tasks.enabled);
        let c: Config = toml::from_str("[tasks]\nenabled = true").unwrap();
        assert!(c.tasks.enabled);
        assert!(toml::from_str::<Config>("[tasks]\nfoo = 1").is_err());
        assert!(state_dir().ends_with("omasky"));
    }

    #[test]
    fn idioma_en_us() {
        let c: Config = toml::from_str("[general]\nlanguage = \"en-US\"").unwrap();
        assert_eq!(c.general.language, Lang::EnUs);
    }

    #[test]
    fn edge_command_padrao_fica_no_venv() {
        let c = Config::default();
        assert!(c.edge_command().ends_with("omasky/edge-venv/bin/edge-tts"));
    }

    #[test]
    fn modes_desligado_por_padrao_e_valida() {
        let c = Config::default();
        assert!(!c.modes.enabled && !c.modes.notes.enabled);
        c.validate().unwrap();
        let c: Config =
            toml::from_str("[modes]\nenabled = true\n[modes.notes]\nenabled = true").unwrap();
        assert!(c.modes.enabled && c.modes.notes.enabled);
        c.validate().unwrap();
        assert!(toml::from_str::<Config>("[modes]\nfoo = 1").is_err());
        assert!(toml::from_str::<Config>("[modes.notes]\nfoo = 1").is_err());
        let sem_modes: Config = toml::from_str("[modes.notes]\nenabled = true").unwrap();
        assert!(sem_modes.validate().is_err());
    }

    // T54
    #[test]
    fn config_vision_window_titles_padrao_false() {
        assert!(!Config::default().vision.window_titles);
        let ausente: Config = toml::from_str("[general]\nlanguage = \"pt-BR\"").unwrap();
        assert!(!ausente.vision.window_titles);
        let vazio: Config = toml::from_str("[vision]").unwrap();
        assert!(!vazio.vision.window_titles);
        let ligado: Config = toml::from_str("[vision]\nwindow_titles = true").unwrap();
        assert!(ligado.vision.window_titles);
        assert!(toml::from_str::<Config>("[vision]\nfoo = 1").is_err());
    }

    // T1
    #[test]
    fn config_overlay_desligado_por_padrao_e_valida() {
        assert!(!Config::default().overlay.enabled);
        let sem: Config = toml::from_str("[general]\nlanguage = \"pt-BR\"").unwrap();
        assert!(!sem.overlay.enabled);
        let vazio: Config = toml::from_str("[overlay]").unwrap();
        assert!(!vazio.overlay.enabled);
        let ligado: Config = toml::from_str("[overlay]\nenabled = true").unwrap();
        assert!(ligado.overlay.enabled);
        ligado.validate().unwrap();
        assert!(toml::from_str::<Config>("[overlay]\nfoo = 1").is_err());
    }

    // T1
    #[test]
    fn config_autonomy_padrao_dry_run_e_campo_desconhecido() {
        assert_eq!(Config::default().autonomy.mode, "confirm");
        let c: Config = toml::from_str("[autonomy]\nmode = \"dry-run\"").unwrap();
        assert_eq!(c.autonomy.mode, "dry-run");
        assert!(toml::from_str::<Config>("[autonomy]\nfoo = 1").is_err());
    }

    mod pastas {
        use super::*;
        use std::fs;
        use std::path::PathBuf;

        fn home(dirs: &[&str]) -> tempfile::TempDir {
            let tmp = tempfile::TempDir::new().unwrap();
            for d in dirs {
                fs::create_dir_all(tmp.path().join(d)).unwrap();
            }
            tmp
        }

        fn ordenado(mut v: Vec<PathBuf>) -> Vec<PathBuf> {
            v.sort();
            v
        }

        // T16 (CA6)
        #[test]
        fn padrao_resolve_os_quatro_diretorios_do_home() {
            let h = home(&["Downloads", "Documentos", "Desktop", "Imagens"]);
            let roots = Config::default().folders.allow_roots(h.path());
            let want = ordenado(
                ["Downloads", "Documentos", "Desktop", "Imagens"]
                    .iter()
                    .map(|d| h.path().join(d))
                    .collect(),
            );
            assert_eq!(ordenado(roots), want);
        }

        // T16 (CA6): pastas pt-BR e en; só as que existem
        #[test]
        fn padrao_usa_so_as_pastas_que_existem_em_pt_e_en() {
            let h = home(&["Downloads", "Documents", "Pictures"]);
            let roots = Config::default().folders.allow_roots(h.path());
            let want = ordenado(
                ["Downloads", "Documents", "Pictures"]
                    .iter()
                    .map(|d| h.path().join(d))
                    .collect(),
            );
            assert_eq!(ordenado(roots), want);
        }

        // T16 (CA6)
        #[test]
        fn allow_expande_til_descarta_relativo_e_vazio_recusa_tudo() {
            let h = home(&["Projetos", "Downloads"]);
            let c: Config = toml::from_str("[folders]\nallow = [\"~/Projetos\"]").unwrap();
            assert_eq!(
                c.folders.allow_roots(h.path()),
                vec![h.path().join("Projetos")]
            );

            let c: Config =
                toml::from_str("[folders]\nallow = [\"relativo/x\", \"~/Projetos\"]").unwrap();
            assert_eq!(
                c.folders.allow_roots(h.path()),
                vec![h.path().join("Projetos")]
            );

            let c: Config = toml::from_str("[folders]\nallow = []").unwrap();
            assert!(c.folders.allow_roots(h.path()).is_empty(), "allow vazio");
            c.validate().unwrap();
        }

        // T16 (CA7)
        #[test]
        fn secao_folders_recusa_chave_extra() {
            assert!(toml::from_str::<Config>("[folders]\nfoo = 1").is_err());
            assert!(toml::from_str::<Config>("[folders]\nallow = [\"~/x\"]\nextra = 1").is_err());
        }
    }
}
