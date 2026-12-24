//! `omasky settings get|set|set-key`: visão sem segredo e editor TOML por linhas.
//!
//! `set` edita só as linhas da chave/seção, preserva comentários e o resto, valida o texto
//! resultante com `Config::parse`/`ProvidersFile::parse`/`AgentsFile::parse` e grava com backup
//! `.bak-AAAAMMDDHHMMSS` (0600) + `rename` atômico. Symlink e arquivo não regular são recusados.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use omasky_brain::ORCHESTRATOR;
use omasky_brain::agents::AgentsFile;
use omasky_brain::providers::{
    KeySource, Protocol, ProviderError, ProvidersFile, key_source, redact_toml_secrets,
};
use omasky_brain::usage::{ProviderUsage, UsageMeter, local_date, local_stamp};
use omasky_mouth::{default_rate, default_voice, rate_ok, voice_ok};
use omasky_policy::registry::Registry;
use serde::Serialize;

use crate::config::{Config, ConfigError, config_dir, state_dir};

const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;
static SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
const O_NOFOLLOW: i32 = 0o400000;
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
const O_NOFOLLOW: i32 = 0o100000;

/// Aviso de privacidade ao ativar/definir um provider remoto (`--yes`).
pub const REMOTE_SET_NOTICE: &str = "o provider remoto recebe o texto das frases e do contexto: os dados saem da máquina; ative ou defina um provider remoto só com --yes";

/// Caminhos usados por `settings`.
#[derive(Debug, Clone)]
pub struct SettingsPaths {
    pub config: PathBuf,
    pub providers: PathBuf,
    pub agents: PathBuf,
    pub usage: PathBuf,
}

impl SettingsPaths {
    pub fn from_env() -> Self {
        Self {
            config: config_dir().join("config.toml"),
            providers: config_dir().join("providers.toml"),
            agents: config_dir().join("agents.toml"),
            usage: state_dir().join("usage.json"),
        }
    }
}

// --- visão (`settings get`) --------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct ActiveProvider {
    pub active: String,
    pub model: String,
}

#[derive(Debug, Serialize)]
pub struct ProviderView {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub enabled: bool,
    pub default_model: String,
    pub local: bool,
    pub key_source: String,
}

#[derive(Debug, Serialize)]
pub struct MouthView {
    pub provider: String,
    pub voice: String,
    pub rate: String,
    pub volume: String,
    pub local: bool,
}

#[derive(Debug, Serialize)]
pub struct AutonomyView {
    pub mode: String,
}

#[derive(Debug, Serialize)]
pub struct OverlayView {
    pub enabled: bool,
}

#[derive(Debug, Serialize)]
pub struct FoldersView {
    pub allow: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct UsageView {
    pub today: String,
    pub providers: BTreeMap<String, ProviderUsage>,
}

#[derive(Debug, Serialize)]
pub struct SettingsView {
    pub provider: ActiveProvider,
    pub providers: Vec<ProviderView>,
    pub mouth: MouthView,
    pub autonomy: AutonomyView,
    pub overlay: OverlayView,
    pub folders: FoldersView,
    pub usage: UsageView,
}

fn protocol_name(p: Protocol) -> &'static str {
    match p {
        Protocol::OpenaiChat => "openai-chat",
        Protocol::Anthropic => "anthropic",
        Protocol::ClaudeCli => "claude-cli",
    }
}

fn source_name(s: KeySource) -> String {
    match s {
        KeySource::Env(v) => format!("env:{v}"),
        KeySource::File => "file".into(),
        KeySource::Keyring => "keyring".into(),
        KeySource::Login => "login".into(),
        KeySource::None => "none".into(),
    }
}

fn config_error_fixed(_e: ConfigError) -> String {
    "configuração inválida em config.toml".into()
}

fn provider_error_fixed(e: ProviderError) -> String {
    redact_toml_secrets(&e.to_string())
}

/// Monta a visão efetiva sem nunca expor valores de chave ou `base_url`.
pub async fn view(paths: &SettingsPaths) -> Result<SettingsView, String> {
    let (cfg, _) = Config::load(Some(&paths.config)).map_err(config_error_fixed)?;
    let providers = ProvidersFile::load(&paths.providers).map_err(provider_error_fixed)?;
    let agents = AgentsFile::load(&paths.agents)?;
    let mut list = Vec::new();
    for (id, c) in &providers.providers {
        let source = key_source(id, c).await;
        list.push(ProviderView {
            id: id.clone(),
            name: c.name.clone(),
            protocol: protocol_name(c.protocol).to_string(),
            enabled: c.enabled,
            default_model: c.default_model.clone(),
            local: c.is_local(),
            key_source: source_name(source),
        });
    }
    let orchestrator = agents.agents.get(ORCHESTRATOR);
    let today = local_date();
    let usage = UsageMeter::read(&paths.usage);
    Ok(SettingsView {
        provider: ActiveProvider {
            active: orchestrator.map(|a| a.provider.clone()).unwrap_or_default(),
            model: orchestrator.map(|a| a.model.clone()).unwrap_or_default(),
        },
        providers: list,
        mouth: MouthView {
            provider: cfg.mouth.provider.clone(),
            voice: cfg.mouth.voice.clone(),
            rate: cfg.mouth.rate.clone(),
            volume: cfg.mouth.volume.clone(),
            local: cfg.mouth.is_local(),
        },
        autonomy: AutonomyView {
            mode: cfg.autonomy.mode.clone(),
        },
        overlay: OverlayView {
            enabled: cfg.overlay.enabled,
        },
        folders: FoldersView {
            allow: cfg.folders.allow.clone(),
        },
        usage: UsageView {
            today: today.clone(),
            providers: usage.providers_on(&today),
        },
    })
}

/// Texto estável para o terminal (sem segredo).
pub fn render_text(v: &SettingsView) -> String {
    let mut out = String::new();
    out.push_str(&format!("provider.active = {}\n", v.provider.active));
    out.push_str(&format!("provider.model = {}\n", v.provider.model));
    for p in &v.providers {
        out.push_str(&format!(
            "provider.{}: {} [{}] enabled={} default_model={} {} chave={}\n",
            p.id,
            p.name,
            p.protocol,
            p.enabled,
            p.default_model,
            if p.local { "local" } else { "remoto" },
            p.key_source
        ));
    }
    out.push_str(&format!(
        "mouth.provider = {} ({})\n",
        v.mouth.provider,
        if v.mouth.local { "local" } else { "remoto" }
    ));
    out.push_str(&format!("mouth.voice = {}\n", v.mouth.voice));
    out.push_str(&format!("mouth.rate = {}\n", v.mouth.rate));
    out.push_str(&format!("mouth.volume = {}\n", v.mouth.volume));
    out.push_str(&format!("autonomy.mode = {}\n", v.autonomy.mode));
    out.push_str(&format!("overlay.enabled = {}\n", v.overlay.enabled));
    out.push_str(&format!("folders.allow = [{}]\n", v.folders.allow.join(", ")));
    out.push_str(&format!("usage.today = {}\n", v.usage.today));
    for (id, u) in &v.usage.providers {
        out.push_str(&format!(
            "usage.{} = calls={} input_tokens={} output_tokens={}\n",
            id, u.calls, u.input_tokens, u.output_tokens
        ));
    }
    out
}

// --- `settings set` ----------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub enum SetOutcome {
    Written {
        path: PathBuf,
        notice: Option<&'static str>,
    },
    ConfirmationNeeded {
        notice: &'static str,
    },
}

const MSG_INVALID: &str = "valor inválido para a chave";
const MSG_UNKNOWN_KEY: &str = "chave desconhecida";
const MSG_PROVIDER_MISSING: &str = "provider não existe em providers.toml";
const MSG_PROVIDER_DISABLED: &str = "provider está desativado em providers.toml";
const MSG_STRUCTURE: &str = "estrutura inesperada no arquivo de configuração";
const MSG_SYMLINK: &str = "arquivo de configuração é um symlink; recusado";
const MSG_NOT_REGULAR: &str = "arquivo de configuração não é regular; recusado";
const MSG_READ: &str = "não consegui ler o arquivo de configuração";
const MSG_WRITE: &str = "não consegui gravar a configuração";

fn bool_literal(v: &str) -> Result<&'static str, &'static str> {
    match v {
        "true" => Ok("true"),
        "false" => Ok("false"),
        _ => Err(MSG_INVALID),
    }
}

fn string_literal(v: &str) -> Result<String, &'static str> {
    if v.chars().any(char::is_control) {
        return Err(MSG_INVALID);
    }
    if v.len() > 1024 {
        return Err(MSG_INVALID);
    }
    let mut s = String::with_capacity(v.len() + 2);
    s.push('"');
    for c in v.chars() {
        match c {
            '\\' => s.push_str("\\\\"),
            '"' => s.push_str("\\\""),
            _ => s.push(c),
        }
    }
    s.push('"');
    Ok(s)
}

fn valid_model(v: &str) -> bool {
    v.len() <= 200 && !v.chars().any(char::is_control)
}

fn read_for_edit(path: &Path) -> Result<Option<String>, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(MSG_READ.into()),
    };
    if meta.file_type().is_symlink() {
        return Err(MSG_SYMLINK.into());
    }
    if !meta.is_file() {
        return Err(MSG_NOT_REGULAR.into());
    }
    if meta.len() > MAX_SETTINGS_BYTES {
        return Err(MSG_READ.into());
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | 0o4000)
        .open(path)
        .map_err(|_| MSG_READ.to_string())?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(MSG_NOT_REGULAR.into());
    }
    let mut text = String::new();
    file.take(MAX_SETTINGS_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|_| MSG_READ.to_string())?;
    if text.len() as u64 > MAX_SETTINGS_BYTES {
        return Err(MSG_READ.into());
    }
    Ok(Some(text))
}

fn write_for_edit(path: &Path, old: Option<&str>, new: &str) -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let created_dir = !parent.exists();
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|_| MSG_WRITE.to_string())?;
    if created_dir {
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| MSG_WRITE.to_string())?;
    if let Some(old) = old {
        let stamp = local_stamp();
        let mut backup = path.with_file_name(format!("{name}.bak-{stamp}"));
        let mut n = 1u32;
        while backup.symlink_metadata().is_ok() {
            backup = path.with_file_name(format!("{name}.bak-{stamp}-{n}"));
            n += 1;
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&backup)
            .map_err(|_| MSG_WRITE.to_string())?;
        f.write_all(old.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|_| {
                let _ = std::fs::remove_file(&backup);
                MSG_WRITE.to_string()
            })?;
    }
    let tmp = parent.join(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_file(&tmp);
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|_| MSG_WRITE.to_string())?;
        f.write_all(new.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|_| MSG_WRITE.to_string())?;
        drop(f);
        std::fs::rename(&tmp, path).map_err(|_| MSG_WRITE.to_string())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(path.to_path_buf())
}

/// Escapa a chave de linha e edita só a linha da chave na tabela, preservando comentários.
fn edit_toml(text: &str, table: &str, key: &str, literal: &str) -> Result<String, String> {
    if text.contains('\r') {
        return Err(MSG_STRUCTURE.into());
    }
    let mut lines: Vec<String> = if text.is_empty() {
        Vec::new()
    } else {
        text.split('\n').map(str::to_string).collect()
    };
    if text.ends_with('\n') {
        lines.pop();
    }
    let mut current: Option<String> = None;
    let mut matches: Vec<(usize, usize, usize)> = Vec::new(); // line idx, value start, value end
    let mut header_line: Option<usize> = None;
    let mut table_count = 0usize;
    for (i, line) in lines.iter().enumerate() {
        let trim = line.trim_start();
        if trim.starts_with('#') || trim.is_empty() {
            continue;
        }
        if trim.starts_with('[')
            && let Some(end) = trim.find(']')
        {
            let array = trim.starts_with("[[");
            let start = if array { 2 } else { 1 };
            let name = trim[start..end].trim().to_string();
            if !array && name == table {
                table_count += 1;
                header_line = Some(i);
                current = Some(name);
            } else {
                current = Some(format!("[{}]", if array { format!("[{name}]]") } else { name }));
            }
            continue;
        }
        if current.as_deref() != Some(table) {
            continue;
        }
        if let Some(after) = trim.strip_prefix(key) {
            let next = after.chars().next();
            if !matches!(next, Some('=' ) | Some(' ') | Some('\t')) {
                continue;
            }
            let rest = after.trim_start();
            if !rest.starts_with('=') {
                continue;
            }
            // Posição absoluta do '=' e do início do valor.
            let eq_in_line = line.len() - rest.len();
            let mut vstart = eq_in_line + 1;
            let b = line.as_bytes();
            while vstart < b.len() && (b[vstart] == b' ' || b[vstart] == b'\t') {
                vstart += 1;
            }
            let vend = value_end(line, vstart);
            matches.push((i, vstart, vend));
        }
    }
    if table_count > 1 || matches.len() > 1 {
        return Err(MSG_STRUCTURE.into());
    }
    if let Some((idx, vstart, vend)) = matches.pop() {
        let line = &lines[idx];
        let new_line = format!("{}{}{}", &line[..vstart], literal, &line[vend..]);
        lines[idx] = new_line;
    } else if let Some(h) = header_line {
        lines.insert(h + 1, format!("{key} = {literal}"));
    } else {
        if !lines.is_empty() && lines.last().is_some_and(|l| !l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push(format!("[{table}]"));
        lines.push(format!("{key} = {literal}"));
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    Ok(out)
}

/// Fim do valor escalar/string/container numa linha, sem engolir comentário `#`.
fn value_end(line: &str, start: usize) -> usize {
    let b = line.as_bytes();
    if start >= b.len() {
        return start;
    }
    match b[start] {
        b'"' => {
            let mut i = start + 1;
            while i < b.len() {
                if b[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if b[i] == b'"' {
                    return i + 1;
                }
                i += 1;
            }
            b.len()
        }
        b'\'' => {
            let mut i = start + 1;
            while i < b.len() {
                if b[i] == b'\'' {
                    return i + 1;
                }
                i += 1;
            }
            b.len()
        }
        b'[' | b'{' => {
            let open = b[start];
            let close = if open == b'[' { b']' } else { b'}' };
            let mut depth = 0usize;
            let mut quote: Option<u8> = None;
            let mut i = start;
            while i < b.len() {
                let c = b[i];
                if let Some(q) = quote {
                    if q == b'"' && c == b'\\' {
                        i += 2;
                        continue;
                    }
                    if c == q {
                        quote = None;
                    }
                } else if c == b'"' || c == b'\'' {
                    quote = Some(c);
                } else if c == b'#' {
                    break;
                } else if c == open {
                    depth += 1;
                } else if c == close {
                    depth -= 1;
                    if depth == 0 {
                        return i + 1;
                    }
                }
                i += 1;
            }
            b.len()
        }
        _ => {
            let mut i = start;
            while i < b.len() && b[i] != b'#' {
                i += 1;
            }
            while i > start && matches!(b[i - 1], b' ' | b'\t') {
                i -= 1;
            }
            i
        }
    }
}

fn parse_providers_text(path: &Path, text: Option<&str>) -> Result<ProvidersFile, String> {
    match text {
        Some(t) => ProvidersFile::parse(path, t).map_err(|_| MSG_INVALID.to_string()),
        None => Ok(ProvidersFile::default()),
    }
}

fn load_agents_existing(path: &Path) -> Option<AgentsFile> {
    let text = read_for_edit(path).ok()??;
    AgentsFile::parse(path, &text).ok()
}

fn validate_agents_text(path: &Path, text: &str, providers: &ProvidersFile) -> Result<(), String> {
    let agents = AgentsFile::parse(path, text).map_err(|_| MSG_INVALID.to_string())?;
    let registry = Registry::builtin();
    agents
        .validate(
            providers,
            &registry.tool_agents(),
            &registry.sensitive_tools(),
        )
        .map_err(|_| MSG_INVALID.to_string())
}

fn validate_config_text(path: &Path, text: &str) -> Result<(), String> {
    Config::parse(text, path)
        .map(|_| ())
        .map_err(|_| MSG_INVALID.to_string())
}

fn validate_providers_text(path: &Path, text: &str) -> Result<(), String> {
    ProvidersFile::parse(path, text)
        .map(|_| ())
        .map_err(|_| MSG_INVALID.to_string())
}

fn edit_and_write(
    path: &Path,
    old: Option<String>,
    new: String,
) -> Result<PathBuf, String> {
    write_for_edit(path, old.as_deref(), &new)
}

fn parse_key(key: &str) -> Result<KeyTarget, String> {
    match key {
        "provider.active" => return Ok(KeyTarget::Active),
        "provider.model" => return Ok(KeyTarget::Model),
        "mouth.provider" => return Ok(KeyTarget::Mouth("provider")),
        "mouth.voice" => return Ok(KeyTarget::Mouth("voice")),
        "mouth.rate" => return Ok(KeyTarget::Mouth("rate")),
        "mouth.volume" => return Ok(KeyTarget::Mouth("volume")),
        "autonomy.mode" => return Ok(KeyTarget::Autonomy),
        "overlay.enabled" => return Ok(KeyTarget::Overlay),
        _ => {}
    }
    let rest = key.strip_prefix("provider.").ok_or(MSG_UNKNOWN_KEY)?;
    let (id, field) = rest.rsplit_once('.').ok_or(MSG_UNKNOWN_KEY)?;
    if id.is_empty() || id.len() > 64 {
        return Err(MSG_UNKNOWN_KEY.into());
    }
    match field {
        "enabled" => Ok(KeyTarget::ProviderEnabled(id.to_string())),
        "default_model" => Ok(KeyTarget::ProviderModel(id.to_string())),
        _ => Err(MSG_UNKNOWN_KEY.into()),
    }
}

enum KeyTarget {
    Active,
    Model,
    ProviderEnabled(String),
    ProviderModel(String),
    Mouth(&'static str),
    Autonomy,
    Overlay,
}

/// Grava uma chave permitida. Valor inválido, symlink ou arquivo não regular são recusados
/// sem tocar no disco. Ativar/definir provider remoto sem `--yes` devolve
/// `ConfirmationNeeded` (nada é gravado).
pub fn set_value(
    paths: &SettingsPaths,
    key: &str,
    value: &str,
    yes: bool,
) -> Result<SetOutcome, String> {
    let target = parse_key(key)?;
    match target {
        KeyTarget::Active => {
            if value.is_empty() || value.len() > 64 || value.chars().any(char::is_control) {
                return Err(MSG_INVALID.into());
            }
            let prov_text = read_for_edit(&paths.providers)?;
            let providers = parse_providers_text(&paths.providers, prov_text.as_deref())?;
            let cfg = providers
                .providers
                .get(value)
                .ok_or_else(|| MSG_PROVIDER_MISSING.to_string())?;
            if !cfg.enabled {
                return Err(MSG_PROVIDER_DISABLED.into());
            }
            let remote = !cfg.is_local();
            if remote && !yes {
                return Ok(SetOutcome::ConfirmationNeeded {
                    notice: REMOTE_SET_NOTICE,
                });
            }
            let agents_path = paths.agents.clone();
            let old = read_for_edit(&agents_path)?;
            let literal = string_literal(value)?;
            let new = edit_toml(
                old.as_deref().unwrap_or(""),
                "agents.orchestrator",
                "provider",
                &literal,
            )?;
            validate_agents_text(&agents_path, &new, &providers)?;
            let path = edit_and_write(&agents_path, old, new)?;
            Ok(SetOutcome::Written {
                path,
                notice: remote.then_some(REMOTE_SET_NOTICE),
            })
        }
        KeyTarget::Model => {
            if !valid_model(value) {
                return Err(MSG_INVALID.into());
            }
            let agents_path = paths.agents.clone();
            let old = read_for_edit(&agents_path)?;
            let prov_text = read_for_edit(&paths.providers)?;
            let providers = parse_providers_text(&paths.providers, prov_text.as_deref())?;
            let remote = load_agents_existing(&agents_path)
                .and_then(|a| a.agents.get(ORCHESTRATOR).map(|o| o.provider.clone()))
                .and_then(|p| providers.providers.get(&p).map(|c| !c.is_local()))
                .unwrap_or(false);
            if remote && !value.is_empty() && !yes {
                return Ok(SetOutcome::ConfirmationNeeded {
                    notice: REMOTE_SET_NOTICE,
                });
            }
            let literal = string_literal(value)?;
            let new = edit_toml(
                old.as_deref().unwrap_or(""),
                "agents.orchestrator",
                "model",
                &literal,
            )?;
            validate_agents_text(&agents_path, &new, &providers)?;
            let path = edit_and_write(&agents_path, old, new)?;
            Ok(SetOutcome::Written {
                path,
                notice: (remote && !value.is_empty()).then_some(REMOTE_SET_NOTICE),
            })
        }
        KeyTarget::ProviderEnabled(id) => {
            let flag = bool_literal(value)?;
            let prov_path = paths.providers.clone();
            let old = read_for_edit(&prov_path)?;
            let providers = parse_providers_text(&prov_path, old.as_deref())?;
            let cfg = providers
                .providers
                .get(&id)
                .ok_or_else(|| MSG_PROVIDER_MISSING.to_string())?;
            let remote = !cfg.is_local();
            let activates_remote = remote && flag == "true";
            if activates_remote && !yes {
                return Ok(SetOutcome::ConfirmationNeeded {
                    notice: REMOTE_SET_NOTICE,
                });
            }
            let new = edit_toml(
                old.as_deref().unwrap_or(""),
                &format!("providers.{id}"),
                "enabled",
                flag,
            )?;
            validate_providers_text(&prov_path, &new)?;
            let path = edit_and_write(&prov_path, old, new)?;
            Ok(SetOutcome::Written {
                path,
                notice: activates_remote.then_some(REMOTE_SET_NOTICE),
            })
        }
        KeyTarget::ProviderModel(id) => {
            if !valid_model(value) {
                return Err(MSG_INVALID.into());
            }
            let prov_path = paths.providers.clone();
            let old = read_for_edit(&prov_path)?;
            let providers = parse_providers_text(&prov_path, old.as_deref())?;
            let cfg = providers
                .providers
                .get(&id)
                .ok_or_else(|| MSG_PROVIDER_MISSING.to_string())?;
            let remote = !cfg.is_local();
            let define_remote = remote && !value.is_empty();
            if define_remote && !yes {
                return Ok(SetOutcome::ConfirmationNeeded {
                    notice: REMOTE_SET_NOTICE,
                });
            }
            let literal = string_literal(value)?;
            let new = edit_toml(
                old.as_deref().unwrap_or(""),
                &format!("providers.{id}"),
                "default_model",
                &literal,
            )?;
            validate_providers_text(&prov_path, &new)?;
            let path = edit_and_write(&prov_path, old, new)?;
            Ok(SetOutcome::Written {
                path,
                notice: define_remote.then_some(REMOTE_SET_NOTICE),
            })
        }
        KeyTarget::Mouth(field) => {
            let cfg_path = paths.config.clone();
            let old = read_for_edit(&cfg_path)?;
            let mut text = old.clone().unwrap_or_default();
            match field {
                "provider" => {
                    if !matches!(value, "edge-tts" | "kokoro") {
                        return Err(MSG_INVALID.into());
                    }
                    let existing = Config::parse(&text, &cfg_path).ok();
                    let (voice, rate) = existing
                        .map(|c| (c.mouth.voice, c.mouth.rate))
                        .unwrap_or_else(|| (Config::default().mouth.voice, Config::default().mouth.rate));
                    let lit = string_literal(value)?;
                    text = edit_toml(&text, "mouth", "provider", &lit)?;
                    if !voice_ok(value, &voice) {
                        let lit = string_literal(default_voice(value))?;
                        text = edit_toml(&text, "mouth", "voice", &lit)?;
                    }
                    if !rate_ok(value, &rate) {
                        let lit = string_literal(default_rate(value))?;
                        text = edit_toml(&text, "mouth", "rate", &lit)?;
                    } else if value == "kokoro" && rate.ends_with('%') {
                        let speed = omasky_mouth::kokoro_speed(&rate)
                            .map(|s| {
                                if s.fract() == 0.0 {
                                    format!("{s:.1}")
                                } else {
                                    format!("{s}")
                                }
                            })
                            .unwrap_or_else(|| default_rate(value).to_string());
                        let lit = string_literal(&speed)?;
                        text = edit_toml(&text, "mouth", "rate", &lit)?;
                    }
                }
                "voice" => {
                    let lit = string_literal(value)?;
                    text = edit_toml(&text, "mouth", "voice", &lit)?;
                }
                "rate" => {
                    let lit = string_literal(value)?;
                    text = edit_toml(&text, "mouth", "rate", &lit)?;
                }
                _ => {
                    let lit = string_literal(value)?;
                    text = edit_toml(&text, "mouth", "volume", &lit)?;
                }
            }
            validate_config_text(&cfg_path, &text)?;
            let path = edit_and_write(&cfg_path, old, text)?;
            Ok(SetOutcome::Written { path, notice: None })
        }
        KeyTarget::Autonomy => {
            if !matches!(value, "confirm" | "dry-run" | "guide") {
                return Err(MSG_INVALID.into());
            }
            let cfg_path = paths.config.clone();
            let old = read_for_edit(&cfg_path)?;
            let lit = string_literal(value)?;
            let text = edit_toml(old.as_deref().unwrap_or(""), "autonomy", "mode", &lit)?;
            validate_config_text(&cfg_path, &text)?;
            let path = edit_and_write(&cfg_path, old, text)?;
            Ok(SetOutcome::Written { path, notice: None })
        }
        KeyTarget::Overlay => {
            let flag = bool_literal(value)?;
            let cfg_path = paths.config.clone();
            let old = read_for_edit(&cfg_path)?;
            let text = edit_toml(old.as_deref().unwrap_or(""), "overlay", "enabled", flag)?;
            validate_config_text(&cfg_path, &text)?;
            let path = edit_and_write(&cfg_path, old, text)?;
            Ok(SetOutcome::Written { path, notice: None })
        }
    }
}

// --- catálogo e `providers add` ---------------------------------------------------------

/// Template fixo do catálogo (sem segredo).
#[derive(Debug, Clone, Serialize)]
pub struct CatalogTemplate {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub api_key_env: String,
    pub local: bool,
}

const TEMPLATES: [(&str, &str, &str, &str, &str); 7] = [
    (
        "openai",
        "OpenAI",
        "openai-chat",
        "https://api.openai.com/v1",
        "OPENAI_API_KEY",
    ),
    (
        "anthropic",
        "Anthropic",
        "anthropic",
        "https://api.anthropic.com",
        "ANTHROPIC_API_KEY",
    ),
    (
        "openrouter",
        "OpenRouter",
        "openai-chat",
        "https://openrouter.ai/api/v1",
        "OPENROUTER_API_KEY",
    ),
    (
        "google",
        "Google Gemini",
        "openai-chat",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "GEMINI_API_KEY",
    ),
    (
        "ollama",
        "Ollama (local)",
        "openai-chat",
        "http://localhost:11434/v1",
        "",
    ),
    (
        "lmstudio",
        "LM Studio (local)",
        "openai-chat",
        "http://localhost:1234/v1",
        "",
    ),
    ("custom", "Personalizado", "openai-chat", "", ""),
];

fn template_local(base_url: &str) -> bool {
    reqwest_url_host(base_url).is_some_and(|h| {
        matches!(h.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]")
            || h.ends_with(".localhost")
    })
}

fn reqwest_url_host(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?;
    let host_port = authority.rsplit('@').next()?;
    let host = if let Some(stripped) = host_port.strip_prefix('[') {
        stripped.split(']').next().map(|h| format!("[{h}]"))?
    } else {
        host_port.split(':').next()?.to_string()
    };
    (!host.is_empty()).then_some(host)
}

/// Os 7 templates fixos do catálogo.
pub fn catalog() -> Vec<CatalogTemplate> {
    TEMPLATES
        .iter()
        .map(|(id, name, protocol, base_url, api_key_env)| CatalogTemplate {
            id: (*id).to_string(),
            name: (*name).to_string(),
            protocol: (*protocol).to_string(),
            base_url: (*base_url).to_string(),
            api_key_env: (*api_key_env).to_string(),
            local: template_local(base_url),
        })
        .collect()
}

/// Opções de `providers add`.
#[derive(Debug, Default)]
pub struct AddOptions {
    pub id: Option<String>,
    pub base_url: Option<String>,
    pub protocol: Option<String>,
    pub name: Option<String>,
    pub api_key_env: Option<String>,
    pub yes: bool,
}

/// Cria `[providers.<id>]` a partir de um template, desligado e sem chave. Recusa id
/// inválido/existente, `custom` sem `base_url`/protocolo válido e template remoto sem `--yes`.
pub fn add_provider(
    paths: &SettingsPaths,
    template: &str,
    opts: &AddOptions,
) -> Result<SetOutcome, String> {
    const MSG_TEMPLATE: &str = "template desconhecido; use `omasky providers catalog`";
    const MSG_ID: &str = "id inválido: use letras, números, '_' e '-' (até 64)";
    const MSG_EXISTS: &str = "já existe um provider com esse id em providers.toml";
    const MSG_BASE: &str = "custom exige --base-url http(s)://... e protocolo openai-chat ou anthropic";
    let Some((tid, tname, tproto, tbase, tenv)) = TEMPLATES.iter().find(|t| t.0 == template) else {
        return Err(MSG_TEMPLATE.into());
    };
    let custom = *tid == "custom";
    let id = opts.id.as_deref().unwrap_or(tid);
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(MSG_ID.into());
    }
    let name = opts.name.as_deref().unwrap_or(tname);
    let protocol = opts
        .protocol
        .as_deref()
        .unwrap_or(if custom { "openai-chat" } else { tproto });
    if !matches!(protocol, "openai-chat" | "anthropic") {
        return Err(MSG_BASE.into());
    }
    let base_url = opts.base_url.as_deref().unwrap_or(tbase);
    if base_url.is_empty() || base_url.chars().any(char::is_control) {
        return Err(MSG_BASE.into());
    }
    let api_key_env = opts.api_key_env.as_deref().unwrap_or(tenv);
    let remote = !template_local(base_url);
    if remote && !opts.yes {
        return Ok(SetOutcome::ConfirmationNeeded {
            notice: REMOTE_SET_NOTICE,
        });
    }
    let prov_path = paths.providers.clone();
    let old = read_for_edit(&prov_path)?;
    let existing = parse_providers_text(&prov_path, old.as_deref())?;
    if existing.providers.contains_key(id) {
        return Err(MSG_EXISTS.into());
    }
    let mut section = String::new();
    section.push_str(&format!("\n[providers.{id}]\n"));
    section.push_str(&format!("name = {}\n", string_literal(name)?));
    section.push_str(&format!("protocol = {}\n", string_literal(protocol)?));
    section.push_str(&format!("base_url = {}\n", string_literal(base_url)?));
    if !api_key_env.is_empty() {
        section.push_str(&format!(
            "api_key_env = {}\n",
            string_literal(api_key_env)?
        ));
    }
    section.push_str("default_model = \"\"\n");
    section.push_str("enabled = false\n");
    let mut text = old.clone().unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&section);
    validate_providers_text(&prov_path, &text).map_err(|_| MSG_BASE.to_string())?;
    let path = edit_and_write(&prov_path, old, text)?;
    Ok(SetOutcome::Written {
        path,
        notice: remote.then_some(REMOTE_SET_NOTICE),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edita_linha_preservando_comentarios_e_o_resto() {
        let src = "# topo\n[mouth]\nprovider = \"edge-tts\"  # voz padrao\nvoice = \"pt-BR-FranciscaNeural\"\n\n[autonomy]\nmode = \"confirm\"\n";
        let out = edit_toml(src, "mouth", "provider", "\"kokoro\"").unwrap();
        assert!(out.contains("# topo\n"), "{out}");
        assert!(
            out.contains("provider = \"kokoro\"  # voz padrao\n"),
            "{out}"
        );
        assert!(out.contains("voice = \"pt-BR-FranciscaNeural\"\n"), "{out}");
        let out = edit_toml(src, "overlay", "enabled", "true").unwrap();
        assert!(out.contains("\n[overlay]\nenabled = true\n"), "{out}");
        let out = edit_toml("", "mouth", "rate", "\"1.0\"").unwrap();
        assert_eq!(out, "[mouth]\nrate = \"1.0\"\n");
    }

    #[test]
    fn recusa_chave_duplicada_e_estrutura_estranha() {
        let dup = "[mouth]\nrate = \"+0%\"\nrate = \"-5%\"\n";
        assert!(edit_toml(dup, "mouth", "rate", "\"1.0\"").is_err());
        let crlf = "[mouth]\r\nrate = \"+0%\"\r\n";
        assert!(edit_toml(crlf, "mouth", "rate", "\"1.0\"").is_err());
    }

    #[test]
    fn chaves_desconhecidas_sao_recusadas() {
        for k in ["foo", "provider.", "provider.x.foo", "mouth.enabled", "folders.allow"] {
            assert!(parse_key(k).is_err(), "{k}");
        }
        for k in [
            "provider.active",
            "provider.model",
            "provider.openai.enabled",
            "provider.openai.default_model",
            "mouth.provider",
            "mouth.voice",
            "mouth.rate",
            "mouth.volume",
            "autonomy.mode",
            "overlay.enabled",
        ] {
            assert!(parse_key(k).is_ok(), "{k}");
        }
    }

    #[test]
    fn literais_recusam_controle_e_escapam() {
        assert!(string_literal("a\nb").is_err());
        assert_eq!(string_literal("a\"b\\c").unwrap(), "\"a\\\"b\\\\c\"");
        assert!(bool_literal("sim").is_err());
        assert_eq!(bool_literal("true").unwrap(), "true");
    }
}
