//! Provedores de modelos: configuração em `providers.toml` e clientes HTTP.
//!
//! Protocolos: `openai-chat` (Chat Completions) e `anthropic` (Messages). A compatibilidade
//! vem do protocolo e das capacidades declaradas, não do nome do serviço. Chat sem streaming
//! (com chamadas de ferramenta), lista de modelos e teste de conexão. Streaming ainda não existe.
//!
//! O protocolo `claude-cli` (opcional) não usa chave nem HTTP: ver `claude_cli`.
//!
//! Chaves: variável de ambiente (`api_key_env`), `api_key` literal no TOML (texto puro; o
//! arquivo precisa de modo 0600) ou Secret Service (`secret-tool`). Precedência: a fonte
//! configurada (env ou arquivo) vem primeiro e o Secret Service é o último recurso.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde::de::Error as _;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

const ANTHROPIC_VERSION: &str = "2023-06-01";
/// Teto do corpo de uma resposta HTTP.
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Chamadas de ferramenta aceitas por resposta; o excedente é descartado.
const MAX_TOOL_CALLS: usize = 16;
/// Tamanho máximo (em caracteres) de `name` e `id` de uma chamada.
const MAX_CALL_FIELD: usize = 64;

// --- segredo ---------------------------------------------------------------------------

/// Chave de API. Nunca aparece em `Debug` nem em mensagens de erro.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    fn validate(raw: &str) -> Result<&str, &'static str> {
        if raw.chars().any(char::is_control) {
            return Err("api_key inválida: caractere de controle não é aceito");
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("api_key inválida: não pode ser vazia");
        }
        if trimmed.len() > 512 {
            return Err("api_key inválida: mais de 512 bytes");
        }
        Ok(trimmed)
    }
    pub fn new(value: impl Into<String>) -> Result<Self, &'static str> {
        let raw = value.into();
        let trimmed = Self::validate(&raw)?;
        Ok(Self(trimmed.to_string()))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
    /// Troca qualquer ocorrência da chave no texto.
    pub fn redact(&self, text: &str) -> String {
        if self.0.len() < 4 {
            return text.to_string();
        }
        text.replace(&self.0, "***")
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Secret::new(raw).map_err(D::Error::custom)
    }
}

fn find_api_key_value(text: &str, from: usize) -> Option<(usize, usize, usize)> {
    let bytes = text.as_bytes();
    let mut pos = from;
    while let Some(rel) = text.get(pos..)?.find("api_key") {
        let start = pos + rel;
        let end = start + "api_key".len();
        let prev = start.checked_sub(1).and_then(|i| bytes.get(i).copied());
        let next = bytes.get(end).copied();
        let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'-';
        let ident_before = prev.is_some_and(ident);
        let ident_after = next.is_some_and(ident);
        let (key_start, key_end) =
            if !ident_before && matches!(prev, Some(b'"') | Some(b'\'')) && next == prev {
                (start - 1, end + 1)
            } else {
                (start, end)
            };
        let mut i = key_end;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if bytes.get(i) == Some(&b'=') && !ident_after {
            i += 1;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            let value_end = api_key_value_end(text, i);
            return Some((key_start, key_end, value_end));
        }
        pos = start + 1;
    }
    None
}

fn skip_quoted(bytes: &[u8], start: usize, quote: u8, escapes: bool) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        let c = bytes[i];
        if escapes && c == b'\\' {
            i += 2;
            continue;
        }
        if c == quote {
            return i + 1;
        }
        if c == b'\n' {
            return bytes.len();
        }
        i += 1;
    }
    bytes.len()
}

fn skip_container(bytes: &[u8], start: usize) -> usize {
    let open = bytes[start];
    let close = if open == b'[' { b']' } else { b'}' };
    let mut depth = 0usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i = skip_quoted(bytes, i, b'"', true);
                continue;
            }
            b'\'' => {
                i = skip_quoted(bytes, i, b'\'', false);
                continue;
            }
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            b'\n' if open == b'{' => return bytes.len(),
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

fn api_key_value_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    if start >= bytes.len() {
        return start;
    }
    if text[start..].starts_with("\"\"\"") || text[start..].starts_with("'''") {
        let delim = &text[start..start + 3];
        let after = start + 3;
        return text[after..]
            .find(delim)
            .map_or(text.len(), |i| after + i + 3);
    }
    match bytes[start] {
        b'"' => skip_quoted(bytes, start, b'"', true),
        b'\'' => skip_quoted(bytes, start, b'\'', false),
        b'[' | b'{' => skip_container(bytes, start),
        _ => {
            let mut i = start;
            while i < bytes.len() && !matches!(bytes[i], b',' | b'}' | b']' | b'\n') {
                i += 1;
            }
            while i > start && matches!(bytes[i - 1], b' ' | b'\t' | b'\r') {
                i -= 1;
            }
            i
        }
    }
}

/// Troca qualquer `api_key = <valor>` (inclusive chave com aspas, tabela inline e
/// multilinha) por `<chave> = "***"`.
pub fn redact_toml_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((key_start, key_end, value_end)) = find_api_key_value(rest, 0) {
        out.push_str(&rest[..key_start]);
        out.push_str(&rest[key_start..key_end]);
        out.push_str(" = \"***\"");
        rest = &rest[value_end..];
    }
    out.push_str(rest);
    out
}

fn has_literal_api_key(text: &str) -> bool {
    text.lines().any(|line| {
        find_api_key_value(line, 0)
            .is_some_and(|(key_start, _, _)| !line[..key_start].contains('#'))
    })
}

const KEYRING_SERVICE: &str = "omasky";

/// Lê a chave do Secret Service. `None` se não houver (ou se `secret-tool` não existir).
pub async fn keyring_get(id: &str) -> Option<Secret> {
    let out = Command::new("secret-tool")
        .args(["lookup", "service", KEYRING_SERVICE, "provider", id])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim();
    if out.status.success() && !text.is_empty() {
        Secret::new(text).ok()
    } else {
        None
    }
}

/// Só confere se há entrada no Secret Service, sem capturar o valor na saída padrão.
async fn keyring_has(id: &str) -> bool {
    Command::new("secret-tool")
        .args(["lookup", "service", KEYRING_SERVICE, "provider", id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .is_ok_and(|s| s.success())
}

/// Grava a chave no Secret Service. A chave vai pela entrada padrão, nunca pelos argumentos.
pub async fn keyring_set(id: &str, key: &Secret) -> Result<(), ProviderError> {
    let label = format!("omasky: {id}");
    let mut child = Command::new("secret-tool")
        .args([
            "store",
            &format!("--label={label}"),
            "service",
            KEYRING_SERVICE,
            "provider",
            id,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| ProviderError::Keyring(format!("secret-tool indisponível: {e}")))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| ProviderError::Keyring("sem stdin".into()))?;
    stdin
        .write_all(key.expose().as_bytes())
        .await
        .map_err(|e| ProviderError::Keyring(e.to_string()))?;
    drop(stdin);
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| ProviderError::Keyring(e.to_string()))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(ProviderError::Keyring(
            key.redact(String::from_utf8_lossy(&out.stderr).trim()),
        ))
    }
}

// --- configuração ----------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    OpenaiChat,
    Anthropic,
    /// `claude -p` já logado no plano do usuário: só texto, sem chave, sem `base_url`.
    ClaudeCli,
}

impl Protocol {
    /// Protocolos com serializador de imagem. Sem isso, `images = true` é recusado.
    pub fn supports_images(self) -> bool {
        matches!(self, Self::OpenaiChat | Self::Anthropic)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCfg {
    pub name: String,
    pub protocol: Protocol,
    /// Obrigatória nos protocolos HTTP; proibida em `claude-cli`.
    #[serde(default)]
    pub base_url: String,
    /// Variável de ambiente com a chave. Vazio: sem chave, ou a do Secret Service.
    #[serde(default)]
    pub api_key_env: String,
    /// Chave literal em texto puro no TOML. Exclusiva com `api_key_env`.
    #[serde(default)]
    pub api_key: Option<Secret>,
    #[serde(default)]
    pub default_model: String,
    /// Modelos alternativos conhecidos (informativo).
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    pub temperature: Option<f32>,
    pub context_tokens: Option<u32>,
    /// Capacidades declaradas pelo usuário (ainda não verificadas pelo teste de conexão).
    #[serde(default)]
    pub streaming: bool,
    #[serde(default)]
    pub tools: bool,
    #[serde(default)]
    pub images: bool,
}

fn yes() -> bool {
    true
}
fn default_timeout() -> u64 {
    60
}
fn default_max_tokens() -> u32 {
    1024
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvidersFile {
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderCfg>,
}

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("não consegui ler {0}: {1}")]
    Read(PathBuf, std::io::Error),
    #[error("providers.toml inválido ({0}): {1}")]
    Parse(PathBuf, String),
    #[error("providers.toml tem api_key e modo {0:03o} (grupo/outros podem ler); rode chmod 600")]
    InsecureMode(u32),
    #[error("provider '{id}': {reason}")]
    Invalid { id: String, reason: String },
    #[error("provider '{0}' não existe")]
    Unknown(String),
    #[error("provider '{0}' está desativado (enabled = false)")]
    Disabled(String),
    #[error("falta a chave: defina a variável {0} ou use `omasky providers set-key`")]
    MissingKey(String),
    #[error("nenhum modelo: defina default_model ou passe --model")]
    NoModel,
    #[error("falha de rede: {0}")]
    Network(String),
    #[error("o serviço respondeu {status}: {message}")]
    Http { status: u16, message: String },
    #[error("resposta inesperada: {0}")]
    BadResponse(String),
    #[error("chaveiro: {0}")]
    Keyring(String),
    #[error("cancelado")]
    Cancelled,
    /// Falha do `claude -p`: frase fixa, nunca stdout, stderr nem argumentos.
    #[error("claude-cli: {0}")]
    Cli(&'static str),
}

/// Nome de modelo aceito como argumento do `claude`: 1 a 64 caracteres, sem `-` inicial.
pub fn valid_cli_model(model: &str) -> bool {
    (1..=64).contains(&model.len())
        && !model.starts_with('-')
        && model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '[' | ']' | '-'))
}

pub fn is_local_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]") || host.ends_with(".localhost")
}

impl ProviderCfg {
    fn host(&self) -> Option<String> {
        reqwest::Url::parse(&self.base_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
    }

    /// `true` se o endereço é da própria máquina. O `claude-cli` é sempre remoto: o texto
    /// vai à Anthropic.
    pub fn is_local(&self) -> bool {
        self.protocol != Protocol::ClaudeCli && self.host().is_some_and(|h| is_local_host(&h))
    }

    /// Regras do `claude-cli`: só texto, sem endereço, chave nem parâmetros de modelo.
    fn validate_claude_cli(&self, id: &str) -> Result<(), ProviderError> {
        let bad = |reason: &str| {
            Err(ProviderError::Invalid {
                id: id.to_string(),
                reason: format!("claude-cli: {reason}"),
            })
        };
        if !self.base_url.is_empty() {
            return bad("não aceita base_url; remova");
        }
        if !self.api_key_env.is_empty() {
            return bad("nunca usa chave de API; remova api_key_env");
        }
        if self.api_key.is_some() {
            return bad("nunca usa chave de API; remova api_key");
        }
        if self.tools || self.images || self.streaming {
            return bad("só gera texto; remova tools, images e streaming");
        }
        if self.temperature.is_some() || self.context_tokens.is_some() {
            return bad("não aceita temperature nem context_tokens; remova");
        }
        if !(1..=300).contains(&self.timeout_secs) {
            return bad("timeout_secs deve ficar entre 1 e 300");
        }
        if !self.default_model.is_empty() && !valid_cli_model(&self.default_model) {
            return bad("default_model inválido (use letras, números e . _ : [ ] -)");
        }
        Ok(())
    }

    pub fn validate(&self, id: &str) -> Result<(), ProviderError> {
        let bad = |reason: &str| {
            Err(ProviderError::Invalid {
                id: id.to_string(),
                reason: reason.to_string(),
            })
        };
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return bad("o identificador usa só letras, números, '_' e '-'");
        }
        if self.protocol == Protocol::ClaudeCli {
            return self.validate_claude_cli(id);
        }
        if self.api_key.is_some() && !self.api_key_env.is_empty() {
            return bad("use api_key OU api_key_env; não defina os dois");
        }
        let Ok(url) = reqwest::Url::parse(&self.base_url) else {
            return bad("base_url inválida");
        };
        if url.host_str().is_none() || !matches!(url.scheme(), "http" | "https") {
            return bad("base_url deve ser http(s)://host[:porta]/caminho");
        }
        if !url.username().is_empty() || url.password().is_some() || url.query().is_some() {
            return bad("base_url não pode ter usuário, senha nem query; use api_key_env");
        }
        if url.scheme() == "http" && !self.is_local() {
            return bad("http sem TLS só vale para endereços locais; use https");
        }
        if self.timeout_secs == 0 || self.max_tokens == 0 {
            return bad("timeout_secs e max_tokens devem ser maiores que zero");
        }
        if self.images && !self.protocol.supports_images() {
            return bad("este protocolo não envia imagens; remova images = true");
        }
        if !self.api_key_env.is_empty()
            && !self
                .api_key_env
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return bad("api_key_env deve ser o NOME de uma variável de ambiente, não a chave");
        }
        Ok(())
    }
}

const MAX_PROVIDERS_BYTES: usize = 64 * 1024;
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
const O_NOFOLLOW: i32 = 0o100000;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
const O_NOFOLLOW: i32 = 0o400000;
#[cfg(not(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "arm",
    target_arch = "aarch64"
)))]
compile_error!(
    "arquitetura não suportada: O_NOFOLLOW só foi definido para x86, x86_64, arm e aarch64"
);
const O_NONBLOCK: i32 = 0o4000;

pub struct ConfigText {
    pub meta: std::fs::Metadata,
    pub text: String,
}

/// Lê `providers.toml` seguindo symlink (dotfiles) até o alvo, que precisa ser um arquivo
/// regular do mesmo dono se veio de symlink. Abre o alvo com `O_NOFOLLOW | O_NONBLOCK`, confere
/// tipo no mesmo descritor e limita a 64 KiB. `Ok(None)` só quando o caminho não existe.
pub fn read_config_text(path: &Path) -> std::io::Result<Option<ConfigText>> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let link = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let was_symlink = link.file_type().is_symlink();
    let not_regular =
        || std::io::Error::new(std::io::ErrorKind::InvalidInput, "não é um arquivo regular");
    let target = std::fs::canonicalize(path).map_err(|_| not_regular())?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(&target)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(not_regular());
    }
    if was_symlink {
        let me = std::fs::metadata("/proc/self")?;
        if meta.uid() != me.uid() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "arquivo pertence a outro usuário",
            ));
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_PROVIDERS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_PROVIDERS_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "providers.toml maior que 64 KiB",
        ));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "não é UTF-8"))?;
    Ok(Some(ConfigText { meta, text }))
}

impl ProvidersFile {
    /// Interpreta e valida o texto já lido (o doctor lê uma vez com teto e chama isto).
    pub fn parse(path: &Path, text: &str) -> Result<Self, ProviderError> {
        let file: ProvidersFile = toml::from_str(text).map_err(|e| {
            let mut detail = "erro de sintaxe ou campo desconhecido".to_string();
            if let Some(span) = e.span() {
                let mut off = span.start.min(text.len());
                while off > 0 && !text.is_char_boundary(off) {
                    off -= 1;
                }
                let before = &text[..off];
                let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
                let col = before
                    .rsplit('\n')
                    .next()
                    .map_or(1, |l| l.chars().count() + 1);
                detail = format!("{detail} (linha {line}, coluna {col})");
            }
            ProviderError::Parse(path.to_path_buf(), redact_toml_secrets(&detail))
        })?;
        for (id, cfg) in &file.providers {
            cfg.validate(id).map_err(|e| match e {
                ProviderError::Invalid { id, reason } => ProviderError::Invalid {
                    id,
                    reason: redact_toml_secrets(&reason),
                },
                other => other,
            })?;
        }
        Ok(file)
    }

    /// Arquivo ausente: nenhum provider (sem valores embutidos). Resolve symlink para arquivo
    /// regular do mesmo dono, abre o alvo com `O_NOFOLLOW | O_NONBLOCK`, confere tipo no mesmo
    /// descritor, limita a leitura e recusa `api_key` literal de outro dono ou com bits de
    /// grupo/outros.
    pub fn load(path: &Path) -> Result<Self, ProviderError> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let Some(ConfigText { meta, text }) =
            read_config_text(path).map_err(|e| ProviderError::Read(path.to_path_buf(), e))?
        else {
            return Ok(Self::default());
        };
        let file = ProvidersFile::parse(path, &text)?;
        if file.providers.values().any(|c| c.api_key.is_some()) {
            let me_uid = std::fs::metadata("/proc/self")
                .map_err(|e| ProviderError::Read(path.to_path_buf(), e))?
                .uid();
            if meta.uid() != me_uid {
                return Err(ProviderError::Read(
                    path.to_path_buf(),
                    std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "arquivo pertence a outro usuário",
                    ),
                ));
            }
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                return Err(ProviderError::InsecureMode(mode));
            }
        }
        Ok(file)
    }

    /// Como `load`, mas em erro devolve o padrão e a mensagem já redigida (para `set-key`).
    pub fn load_lenient(path: &Path) -> (ProvidersFile, Option<String>) {
        match ProvidersFile::load(path) {
            Ok(file) => (file, None),
            Err(e) => (
                ProvidersFile::default(),
                Some(redact_toml_secrets(&e.to_string())),
            ),
        }
    }

    pub fn get(&self, id: &str) -> Result<&ProviderCfg, ProviderError> {
        let cfg = self
            .providers
            .get(id)
            .ok_or_else(|| ProviderError::Unknown(id.to_string()))?;
        if cfg.enabled {
            Ok(cfg)
        } else {
            Err(ProviderError::Disabled(id.to_string()))
        }
    }
}

/// `Some(modo)` se `providers.toml` tem `api_key` literal e está legível por grupo/outros.
pub fn literal_key_mode_issue(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    let ConfigText { meta, text } = read_config_text(path).ok()??;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 == 0 {
        return None;
    }
    let parsed = toml::from_str::<ProvidersFile>(&text)
        .ok()
        .is_some_and(|f| f.providers.values().any(|c| c.api_key.is_some()));
    (parsed || has_literal_api_key(&text)).then_some(mode)
}

// --- chamadas --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    /// Resultado de uma ferramenta, devolvido ao modelo.
    Tool,
}

/// Tipo de imagem aceito pelo protocolo. Só o que a captura produz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageMime {
    Jpeg,
    Png,
}

impl ImageMime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
        }
    }
}

/// Imagem em memória. `Debug` nunca mostra os bytes: só o tipo e o tamanho.
#[derive(Clone, PartialEq, Eq)]
pub struct ImagePart {
    pub mime: ImageMime,
    pub data: Vec<u8>,
}

impl ImagePart {
    pub fn new(mime: ImageMime, data: Vec<u8>) -> Self {
        Self { mime, data }
    }
}

impl fmt::Debug for ImagePart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ImagePart({}, {} bytes)",
            self.mime.as_str(),
            self.data.len()
        )
    }
}

#[derive(Debug, Clone)]
pub struct Message {
    pub role: Role,
    pub content: String,
    /// Imagens que acompanham a mensagem (só em mensagens `User`).
    pub images: Vec<ImagePart>,
    /// Chamadas de ferramenta feitas pelo modelo (só em mensagens `Assistant`).
    pub tool_calls: Vec<ToolCall>,
    /// A chamada a que este resultado responde (só em mensagens `Tool`).
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            images: vec![],
            tool_calls: vec![],
            tool_call_id: None,
        }
    }
    /// Mensagem de usuário com imagens (dado não confiável da tela).
    pub fn user_images(content: impl Into<String>, images: Vec<ImagePart>) -> Self {
        Self {
            images,
            ..Self::user(content)
        }
    }
    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            images: vec![],
            tool_calls,
            tool_call_id: None,
        }
    }
    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            images: vec![],
            tool_calls: vec![],
            tool_call_id: Some(call_id.into()),
        }
    }
}

/// Base64 padrão (com `=`), implementado aqui para não acrescentar dependência.
pub fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Ferramenta oferecida ao modelo. `schema` é um JSON Schema dos argumentos.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

/// Chamada de ferramenta proposta pelo modelo. O Omasky valida e executa; o modelo só propõe.
/// Argumentos que não são JSON válido chegam como `Value::String` e a validação os recusa.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Default)]
pub struct ChatRequest {
    pub model: Option<String>,
    pub system: Option<String>,
    pub messages: Vec<Message>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub tools: Vec<ToolDef>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatResponse {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub model: String,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    async fn chat(
        &self,
        req: &ChatRequest,
        token: &CancellationToken,
    ) -> Result<ChatResponse, ProviderError>;
    async fn models(&self, token: &CancellationToken) -> Result<Vec<String>, ProviderError>;
}

pub struct HttpProvider {
    id: String,
    cfg: ProviderCfg,
    key: Option<Secret>,
    http: reqwest::Client,
}

/// De onde vem a chave, sem revelá-la.
#[derive(Debug, PartialEq, Eq)]
pub enum KeySource {
    Env(String),
    File,
    Keyring,
    /// Login do plano no `claude`: nenhuma chave passa pelo Omasky.
    Login,
    None,
}

/// Só a origem da chave, sem carregar o segredo na memória do processo (`omasky providers list`
/// e `omasky doctor`).
pub async fn key_source(id: &str, cfg: &ProviderCfg) -> KeySource {
    if cfg.protocol == Protocol::ClaudeCli {
        return KeySource::Login;
    }
    if !cfg.api_key_env.is_empty()
        && std::env::var(&cfg.api_key_env)
            .ok()
            .is_some_and(|v| Secret::validate(&v).is_ok())
    {
        return KeySource::Env(cfg.api_key_env.clone());
    }
    if cfg.api_key.is_some() {
        return KeySource::File;
    }
    if keyring_has(id).await {
        KeySource::Keyring
    } else {
        KeySource::None
    }
}

pub async fn resolve_key(id: &str, cfg: &ProviderCfg) -> (Option<Secret>, KeySource) {
    if cfg.protocol == Protocol::ClaudeCli {
        return (None, KeySource::Login);
    }
    if !cfg.api_key_env.is_empty()
        && let Ok(v) = std::env::var(&cfg.api_key_env)
        && let Ok(secret) = Secret::new(v)
    {
        return (Some(secret), KeySource::Env(cfg.api_key_env.clone()));
    }
    if let Some(key) = &cfg.api_key {
        return (Some(key.clone()), KeySource::File);
    }
    match keyring_get(id).await {
        Some(k) => (Some(k), KeySource::Keyring),
        None => (None, KeySource::None),
    }
}

impl HttpProvider {
    pub async fn new(id: &str, cfg: &ProviderCfg) -> Result<Self, ProviderError> {
        let (key, _) = resolve_key(id, cfg).await;
        Self::with_key(id, cfg, key)
    }

    pub fn with_key(
        id: &str,
        cfg: &ProviderCfg,
        key: Option<Secret>,
    ) -> Result<Self, ProviderError> {
        cfg.validate(id)?;
        if cfg.protocol == Protocol::ClaudeCli {
            return Err(ProviderError::Invalid {
                id: id.to_string(),
                reason: "o claude-cli não usa HTTP nem chave".into(),
            });
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_secs))
            .user_agent(concat!("omasky/", env!("CARGO_PKG_VERSION")))
            // Sem redirecionamentos: a chave não segue para outro servidor.
            .redirect(reqwest::redirect::Policy::none());
        // Provider local não passa por proxy do ambiente (a chave iria junto).
        let http = if cfg.is_local() {
            http.no_proxy()
        } else {
            http
        };
        let http = http
            .build()
            .map_err(|e| ProviderError::Network(e.to_string()))?;
        Ok(Self {
            id: id.to_string(),
            cfg: cfg.clone(),
            key,
            http,
        })
    }

    fn url(&self, path: &str) -> String {
        let base = self.cfg.base_url.trim_end_matches('/');
        match self.cfg.protocol {
            // A base da Anthropic é só o host; se já termina em /v1, não repete.
            Protocol::Anthropic if !base.ends_with("/v1") => format!("{base}/v1/{path}"),
            _ => format!("{base}/{path}"),
        }
    }

    fn require_key(&self) -> Result<(), ProviderError> {
        if self.key.is_none() && !self.cfg.api_key_env.is_empty() {
            return Err(ProviderError::MissingKey(self.cfg.api_key_env.clone()));
        }
        Ok(())
    }

    fn authorize(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match (&self.key, self.cfg.protocol) {
            (Some(k), Protocol::Anthropic) => rb
                .header("x-api-key", k.expose())
                .header("anthropic-version", ANTHROPIC_VERSION),
            (None, Protocol::Anthropic) => rb.header("anthropic-version", ANTHROPIC_VERSION),
            (Some(k), _) => rb.bearer_auth(k.expose()),
            (None, _) => rb,
        }
    }

    fn scrub(&self, text: &str) -> String {
        let text = self
            .key
            .as_ref()
            .map(|k| k.redact(text))
            .unwrap_or_else(|| text.to_string());
        text.chars().take(300).collect()
    }

    async fn send(
        &self,
        rb: reqwest::RequestBuilder,
        token: &CancellationToken,
    ) -> Result<Value, ProviderError> {
        let work = async {
            let resp =
                self.authorize(rb).send().await.map_err(|e| {
                    ProviderError::Network(self.scrub(&e.without_url().to_string()))
                })?;
            let status = resp.status();
            let mut bytes = Vec::new();
            let mut resp = resp;
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| ProviderError::Network(self.scrub(&e.to_string())))?
            {
                if bytes.len() + chunk.len() > MAX_BODY_BYTES {
                    return Err(ProviderError::BadResponse(format!(
                        "resposta maior que {MAX_BODY_BYTES} bytes"
                    )));
                }
                bytes.extend_from_slice(&chunk);
            }
            let text = String::from_utf8_lossy(&bytes).into_owned();
            if !status.is_success() {
                let message = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| {
                        v["error"]["message"]
                            .as_str()
                            .or(v["error"].as_str())
                            .map(str::to_string)
                    })
                    .unwrap_or(text);
                return Err(ProviderError::Http {
                    status: status.as_u16(),
                    message: self.scrub(&message),
                });
            }
            serde_json::from_str(&text).map_err(|e| ProviderError::BadResponse(e.to_string()))
        };
        tokio::select! {
            _ = token.cancelled() => Err(ProviderError::Cancelled),
            r = work => r,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

#[async_trait]
impl LlmProvider for HttpProvider {
    async fn chat(
        &self,
        req: &ChatRequest,
        token: &CancellationToken,
    ) -> Result<ChatResponse, ProviderError> {
        self.require_key()?;
        let model = req
            .model
            .clone()
            .filter(|m| !m.is_empty())
            .or_else(|| Some(self.cfg.default_model.clone()).filter(|m| !m.is_empty()))
            .ok_or(ProviderError::NoModel)?;
        let max_tokens = req.max_tokens.unwrap_or(self.cfg.max_tokens);
        let temperature = req.temperature.or(self.cfg.temperature);
        let has_images = req.messages.iter().any(|m| !m.images.is_empty());
        if has_images && !self.cfg.images {
            return Err(ProviderError::BadResponse(
                "o provider não declara images = true".into(),
            ));
        }
        if has_images && !self.cfg.protocol.supports_images() {
            return Err(ProviderError::BadResponse(
                "o protocolo não tem envio de imagens".into(),
            ));
        }
        let (path, mut body) = match self.cfg.protocol {
            Protocol::OpenaiChat => {
                let mut b = json!({
                    "model": model,
                    "messages": openai_messages(req),
                    "max_tokens": max_tokens
                });
                if !req.tools.is_empty() {
                    b["tools"] = req
                        .tools
                        .iter()
                        .map(|t| {
                            json!({"type": "function", "function": {
                                "name": t.name, "description": t.description, "parameters": t.schema}})
                        })
                        .collect();
                }
                ("chat/completions", b)
            }
            Protocol::Anthropic => {
                let mut b = json!({
                    "model": model,
                    "messages": anthropic_messages(&req.messages),
                    "max_tokens": max_tokens
                });
                if let Some(s) = &req.system {
                    b["system"] = json!(s);
                }
                if !req.tools.is_empty() {
                    b["tools"] = req
                        .tools
                        .iter()
                        .map(|t| {
                            json!({"name": t.name, "description": t.description, "input_schema": t.schema})
                        })
                        .collect();
                }
                ("messages", b)
            }
            Protocol::ClaudeCli => {
                return Err(ProviderError::BadResponse(
                    "protocolo claude-cli não é HTTP".into(),
                ));
            }
        };
        if let Some(t) = temperature {
            body["temperature"] = json!(t);
        }
        let v = self
            .send(self.http.post(self.url(path)).json(&body), token)
            .await?;
        parse_chat(self.cfg.protocol, &v, &model)
    }

    async fn models(&self, token: &CancellationToken) -> Result<Vec<String>, ProviderError> {
        self.require_key()?;
        let v = self.send(self.http.get(self.url("models")), token).await?;
        let mut ids: Vec<String> = v["data"]
            .as_array()
            .ok_or_else(|| ProviderError::BadResponse("sem lista 'data'".into()))?
            .iter()
            .filter_map(|m| m["id"].as_str().map(str::to_string))
            .collect();
        ids.sort();
        Ok(ids)
    }
}

/// Argumentos como texto JSON, para devolver ao modelo uma chamada anterior dele.
fn arguments_text(args: &Value) -> String {
    match args {
        Value::String(raw) => raw.clone(),
        other => other.to_string(),
    }
}

/// Conteúdo de uma mensagem de usuário no formato OpenAI: texto simples ou blocos com imagens.
fn openai_content(m: &Message) -> Value {
    if m.images.is_empty() {
        return json!(m.content);
    }
    let mut parts = Vec::new();
    if !m.content.is_empty() {
        parts.push(json!({"type": "text", "text": m.content}));
    }
    for img in &m.images {
        let url = format!("data:{};base64,{}", img.mime.as_str(), base64(&img.data));
        parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
    }
    Value::Array(parts)
}

/// Conteúdo de uma mensagem de usuário no formato Anthropic: texto simples ou blocos.
fn anthropic_user_content(m: &Message) -> Value {
    if m.images.is_empty() {
        return json!(m.content);
    }
    let mut blocks = Vec::new();
    if !m.content.is_empty() {
        blocks.push(json!({"type": "text", "text": m.content}));
    }
    for img in &m.images {
        blocks.push(json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": img.mime.as_str(),
                "data": base64(&img.data)
            }
        }));
    }
    Value::Array(blocks)
}

fn openai_messages(req: &ChatRequest) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(s) = &req.system {
        out.push(json!({"role": "system", "content": s}));
    }
    for m in &req.messages {
        out.push(match m.role {
            Role::User => json!({"role": "user", "content": openai_content(m)}),
            Role::Assistant => {
                let content = if m.content.is_empty() && !m.tool_calls.is_empty() {
                    Value::Null
                } else {
                    json!(m.content)
                };
                let mut v = json!({"role": "assistant", "content": content});
                if !m.tool_calls.is_empty() {
                    v["tool_calls"] = m
                        .tool_calls
                        .iter()
                        .map(|c| {
                            json!({"id": c.id, "type": "function", "function": {
                                "name": c.name, "arguments": arguments_text(&c.arguments)}})
                        })
                        .collect();
                }
                v
            }
            Role::Tool => json!({
                "role": "tool",
                "tool_call_id": m.tool_call_id.clone().unwrap_or_default(),
                "content": m.content
            }),
        });
    }
    out
}

/// Mensagens da Anthropic. Resultados de ferramenta seguidos viram uma só mensagem de usuário.
fn anthropic_messages(messages: &[Message]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut results: Vec<Value> = Vec::new();
    let flush = |out: &mut Vec<Value>, results: &mut Vec<Value>| {
        if !results.is_empty() {
            out.push(json!({"role": "user", "content": std::mem::take(results)}));
        }
    };
    for m in messages {
        if m.role == Role::Tool {
            results.push(json!({
                "type": "tool_result",
                "tool_use_id": m.tool_call_id.clone().unwrap_or_default(),
                "content": m.content
            }));
            continue;
        }
        flush(&mut out, &mut results);
        out.push(match m.role {
            Role::Assistant if !m.tool_calls.is_empty() => {
                let mut blocks = Vec::new();
                if !m.content.is_empty() {
                    blocks.push(json!({"type": "text", "text": m.content}));
                }
                for c in &m.tool_calls {
                    let input = if c.arguments.is_object() {
                        c.arguments.clone()
                    } else {
                        json!({})
                    };
                    blocks.push(
                        json!({"type": "tool_use", "id": c.id, "name": c.name, "input": input}),
                    );
                }
                json!({"role": "assistant", "content": blocks})
            }
            Role::Assistant => json!({"role": "assistant", "content": m.content}),
            _ => json!({"role": "user", "content": anthropic_user_content(m)}),
        });
    }
    flush(&mut out, &mut results);
    out
}

fn clip(s: &str) -> String {
    s.chars().take(MAX_CALL_FIELD).collect()
}

fn parse_chat(protocol: Protocol, v: &Value, asked: &str) -> Result<ChatResponse, ProviderError> {
    let model = v["model"].as_str().unwrap_or(asked).to_string();
    match protocol {
        Protocol::OpenaiChat => {
            let message = &v["choices"][0]["message"];
            let tool_calls: Vec<ToolCall> = message["tool_calls"]
                .as_array()
                .map(|calls| {
                    calls
                        .iter()
                        .take(MAX_TOOL_CALLS)
                        .filter_map(|c| {
                            let name = clip(c["function"]["name"].as_str()?);
                            let raw = c["function"]["arguments"].as_str().unwrap_or("");
                            let arguments = if raw.trim().is_empty() {
                                json!({})
                            } else {
                                serde_json::from_str(raw).unwrap_or_else(|_| json!(raw))
                            };
                            Some(ToolCall {
                                id: clip(c["id"].as_str().unwrap_or_default()),
                                name,
                                arguments,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let text = match message["content"].as_str() {
                Some(t) => t,
                None if !tool_calls.is_empty() => "",
                None => {
                    return Err(ProviderError::BadResponse(
                        "sem choices[0].message.content".into(),
                    ));
                }
            };
            Ok(ChatResponse {
                text: text.to_string(),
                tool_calls,
                model,
                input_tokens: v["usage"]["prompt_tokens"].as_u64(),
                output_tokens: v["usage"]["completion_tokens"].as_u64(),
            })
        }
        _ => {
            let parts = v["content"]
                .as_array()
                .ok_or_else(|| ProviderError::BadResponse("sem 'content'".into()))?;
            let text: String = parts
                .iter()
                .filter(|p| p["type"] == "text")
                .filter_map(|p| p["text"].as_str())
                .collect();
            let tool_calls = parts
                .iter()
                .filter(|p| p["type"] == "tool_use")
                .take(MAX_TOOL_CALLS)
                .filter_map(|p| {
                    Some(ToolCall {
                        id: clip(p["id"].as_str().unwrap_or_default()),
                        name: clip(p["name"].as_str()?),
                        arguments: p["input"].clone(),
                    })
                })
                .collect();
            Ok(ChatResponse {
                text,
                tool_calls,
                model,
                input_tokens: v["usage"]["input_tokens"].as_u64(),
                output_tokens: v["usage"]["output_tokens"].as_u64(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const SENTINELA: &str = "SEGREDO-XYZ";

    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct EnvRestore {
        key: &'static str,
        old: Option<std::ffi::OsString>,
    }

    impl EnvRestore {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let old = std::env::var_os(key);
            unsafe { std::env::set_var(key, value) };
            Self { key, old }
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            unsafe {
                match &self.old {
                    Some(v) => std::env::set_var(self.key, v),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    async fn env_lock() -> tokio::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().await
    }

    fn fake_secret_tool(dir: &Path, key: &str) -> PathBuf {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let tool = bin.join("secret-tool");
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = lookup ]; then printf '%s\\n' '{key}'; exit 0; fi\nexit 1\n"
        );
        std::fs::write(&tool, script).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        bin
    }

    fn prepend_path(bin: &Path) -> EnvRestore {
        let mut value = bin.as_os_str().to_os_string();
        if let Some(old) = std::env::var_os("PATH") {
            value.push(":");
            value.push(old);
        }
        EnvRestore::set("PATH", value)
    }

    fn escrever_providers(dir: &Path, texto: &str, modo: u32) -> PathBuf {
        let path = dir.join("providers.toml");
        std::fs::write(&path, texto).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(modo)).unwrap();
        path
    }

    /// Servidor HTTP mínimo: guarda cada pedido recebido e responde sempre o mesmo corpo.
    async fn mock(status: u16, body: &str) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (seen2, body) = (seen.clone(), body.to_string());
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    return;
                };
                let (seen, body) = (seen2.clone(), body.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        let n = s.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).to_string();
                        if let Some(i) = text.find("\r\n\r\n") {
                            let len = text[..i]
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                                })
                                .unwrap_or(0);
                            if buf.len() >= i + 4 + len {
                                break;
                            }
                        }
                    }
                    seen.lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&buf).to_string());
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });
        (url, seen)
    }

    fn cfg(protocol: Protocol, base: &str, env: &str) -> ProviderCfg {
        ProviderCfg {
            name: "t".into(),
            protocol,
            base_url: base.into(),
            api_key_env: env.into(),
            api_key: None,
            default_model: "m1".into(),
            models: vec![],
            enabled: true,
            timeout_secs: 5,
            max_tokens: 64,
            temperature: None,
            context_tokens: None,
            streaming: false,
            tools: false,
            images: false,
        }
    }

    fn ask(text: &str) -> ChatRequest {
        ChatRequest {
            system: Some("seja breve".into()),
            messages: vec![Message::user(text)],
            ..Default::default()
        }
    }

    fn themes_tool() -> ToolDef {
        ToolDef {
            name: "get_themes".into(),
            description: "Lista os temas".into(),
            schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        }
    }

    fn body_of(request: &str) -> Value {
        serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn openai_tool_call() {
        let reply = r#"{"model":"m1","choices":[{"message":{"content":null,"tool_calls":[
            {"id":"call_1","type":"function","function":{"name":"get_themes","arguments":"{\"query\":\"nord\"}"}},
            {"id":"call_2","type":"function","function":{"name":"get_plugins","arguments":"{ruim"}}]}}]}"#;
        let (url, seen) = mock(200, reply).await;
        let p = HttpProvider::with_key("x", &cfg(Protocol::OpenaiChat, &url, ""), None).unwrap();
        let mut req = ask("quais temas?");
        req.tools = vec![themes_tool()];
        let r = p.chat(&req, &CancellationToken::new()).await.unwrap();
        assert_eq!(r.text, "");
        assert_eq!(r.tool_calls.len(), 2);
        assert_eq!(
            r.tool_calls[0],
            ToolCall {
                id: "call_1".into(),
                name: "get_themes".into(),
                arguments: json!({"query": "nord"})
            }
        );
        assert_eq!(
            r.tool_calls[1].arguments,
            json!("{ruim"),
            "JSON inválido chega como texto"
        );
        let sent = body_of(&seen.lock().unwrap()[0]);
        assert_eq!(sent["tools"][0]["type"], "function");
        assert_eq!(sent["tools"][0]["function"]["name"], "get_themes");
        assert_eq!(sent["tools"][0]["function"]["parameters"]["type"], "object");
    }

    #[tokio::test]
    async fn openai_devolve_resultado_da_ferramenta() {
        let (url, seen) = mock(
            200,
            r#"{"choices":[{"message":{"content":"Nord e Tokyo Night"}}]}"#,
        )
        .await;
        let p = HttpProvider::with_key("x", &cfg(Protocol::OpenaiChat, &url, ""), None).unwrap();
        let mut req = ask("quais temas?");
        req.messages.push(Message::assistant(
            "",
            vec![ToolCall {
                id: "call_1".into(),
                name: "get_themes".into(),
                arguments: json!({}),
            }],
        ));
        req.messages
            .push(Message::tool_result("call_1", "Nord\nTokyo Night"));
        let r = p.chat(&req, &CancellationToken::new()).await.unwrap();
        assert_eq!(r.text, "Nord e Tokyo Night");
        assert!(r.tool_calls.is_empty());
        let sent = body_of(&seen.lock().unwrap()[0]);
        let msgs = sent["messages"].as_array().unwrap();
        let assistant = &msgs[2];
        assert_eq!(assistant["tool_calls"][0]["id"], "call_1");
        assert_eq!(
            assistant["tool_calls"][0]["function"]["arguments"], "{}",
            "argumentos vão como texto JSON"
        );
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["tool_call_id"], "call_1");
    }

    #[tokio::test]
    async fn anthropic_tool_use() {
        let reply = r#"{"model":"m1","content":[{"type":"text","text":"Vou ver."},
            {"type":"tool_use","id":"toolu_1","name":"get_themes","input":{"query":"nord"}}]}"#;
        let (url, seen) = mock(200, reply).await;
        let p = HttpProvider::with_key("a", &cfg(Protocol::Anthropic, &url, ""), None).unwrap();
        let mut req = ask("quais temas?");
        req.tools = vec![themes_tool()];
        let r = p.chat(&req, &CancellationToken::new()).await.unwrap();
        assert_eq!(r.text, "Vou ver.");
        assert_eq!(
            r.tool_calls,
            vec![ToolCall {
                id: "toolu_1".into(),
                name: "get_themes".into(),
                arguments: json!({"query": "nord"})
            }]
        );
        let sent = body_of(&seen.lock().unwrap()[0]);
        assert_eq!(sent["tools"][0]["name"], "get_themes");
        assert_eq!(sent["tools"][0]["input_schema"]["type"], "object");
        // O resultado volta como bloco tool_result numa mensagem de usuário.
        req.messages
            .push(Message::assistant(r.text, r.tool_calls.clone()));
        req.messages.push(Message::tool_result("toolu_1", "Nord"));
        p.chat(&req, &CancellationToken::new()).await.unwrap();
        let sent = body_of(&seen.lock().unwrap()[1]);
        let last = sent["messages"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(last["role"], "user");
        assert_eq!(last["content"][0]["type"], "tool_result");
        assert_eq!(last["content"][0]["tool_use_id"], "toolu_1");
    }

    #[tokio::test]
    async fn anthropic_tool_result_volta_em_uma_mensagem_de_usuario() {
        let (url, seen) = mock(200, r#"{"content":[{"type":"text","text":"ok"}]}"#).await;
        let p = HttpProvider::with_key("a", &cfg(Protocol::Anthropic, &url, ""), None).unwrap();
        let mut req = ask("x");
        req.messages.push(Message::assistant(
            "Vou ver.",
            vec![
                ToolCall {
                    id: "t1".into(),
                    name: "get_themes".into(),
                    arguments: json!({}),
                },
                ToolCall {
                    id: "t2".into(),
                    name: "get_plugins".into(),
                    arguments: json!({}),
                },
            ],
        ));
        req.messages.push(Message::tool_result("t1", "Nord"));
        req.messages.push(Message::tool_result("t2", "Argus"));
        p.chat(&req, &CancellationToken::new()).await.unwrap();
        let sent = body_of(&seen.lock().unwrap()[0]);
        let msgs = sent["messages"].as_array().unwrap();
        assert_eq!(
            msgs.len(),
            3,
            "os dois resultados formam uma só mensagem: {sent}"
        );
        assert_eq!(msgs[1]["content"][0]["type"], "text");
        assert_eq!(msgs[1]["content"][1]["type"], "tool_use");
        assert_eq!(msgs[1]["content"][1]["input"], json!({}));
        assert_eq!(msgs[2]["role"], "user");
        assert_eq!(msgs[2]["content"][0]["type"], "tool_result");
        assert_eq!(msgs[2]["content"][0]["tool_use_id"], "t1");
        assert_eq!(msgs[2]["content"][1]["tool_use_id"], "t2");
    }

    #[test]
    fn clip_corta_em_64_caracteres_sem_panico_em_multibyte() {
        let long = "ção🙂".repeat(40);
        let c = clip(&long);
        assert_eq!(c.chars().count(), 64);
        assert!(long.starts_with(&c));
        assert_eq!(clip("curto"), "curto");
    }

    #[tokio::test]
    async fn resposta_acima_do_teto_e_recusada() {
        // Tamanhos fixos (2 MiB): o teste não acompanha a constante.
        const MIB2: usize = 2 * 1024 * 1024;
        let wrap = |n: usize| {
            format!(
                r#"{{"choices":[{{"message":{{"content":"{}"}}}}]}}"#,
                "x".repeat(n)
            )
        };
        let overhead = wrap(0).len();
        let big = wrap(MIB2 + 10 - overhead);
        assert_eq!(big.len(), MIB2 + 10);
        let ok = wrap(MIB2 - 1024 - overhead);
        for (body, accepted) in [(big, false), (ok, true)] {
            let (url, _) = mock(200, &body).await;
            let p =
                HttpProvider::with_key("x", &cfg(Protocol::OpenaiChat, &url, ""), None).unwrap();
            let r = p.chat(&ask("x"), &CancellationToken::new()).await;
            if accepted {
                r.unwrap();
            } else {
                assert!(matches!(r, Err(ProviderError::BadResponse(_))), "{r:?}");
            }
        }
    }

    #[tokio::test]
    async fn tool_calls_limitados_e_nomes_truncados() {
        let long = "n".repeat(200);
        let calls: Vec<Value> = (0..20)
            .map(|i| {
                json!({"id": format!("{i}{long}"), "type": "function",
                    "function": {"name": format!("{long}{i}"), "arguments": "{}"}})
            })
            .collect();
        let reply = json!({"choices":[{"message":{"content":null,"tool_calls":calls}}]});
        let (url, _) = mock(200, &reply.to_string()).await;
        let p = HttpProvider::with_key("x", &cfg(Protocol::OpenaiChat, &url, ""), None).unwrap();
        let r = p.chat(&ask("x"), &CancellationToken::new()).await.unwrap();
        assert_eq!(r.tool_calls.len(), MAX_TOOL_CALLS);
        assert!(
            r.tool_calls
                .iter()
                .all(|c| c.name.chars().count() == 64 && c.id.chars().count() == 64)
        );
    }

    #[tokio::test]
    async fn sem_ferramentas_o_corpo_nao_tem_tools() {
        let (url, seen) = mock(200, r#"{"choices":[{"message":{"content":"ok"}}]}"#).await;
        let p = HttpProvider::with_key("x", &cfg(Protocol::OpenaiChat, &url, ""), None).unwrap();
        p.chat(&ask("x"), &CancellationToken::new()).await.unwrap();
        assert!(body_of(&seen.lock().unwrap()[0]).get("tools").is_none());
    }

    #[tokio::test]
    async fn openai_chat_envia_e_le() {
        let (url, seen) = mock(200, r#"{"model":"m1","choices":[{"message":{"content":"pong"}}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#).await;
        let p = HttpProvider::with_key(
            "x",
            &cfg(Protocol::OpenaiChat, &format!("{url}/v1"), "K"),
            Some(Secret::new("segredo-123").unwrap()),
        )
        .unwrap();
        let r = p
            .chat(&ask("ping"), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            (r.text.as_str(), r.input_tokens, r.output_tokens),
            ("pong", Some(3), Some(1))
        );
        let req = seen.lock().unwrap()[0].clone();
        assert!(req.starts_with("POST /v1/chat/completions"), "{req}");
        assert!(
            req.to_lowercase()
                .contains("authorization: bearer segredo-123")
        );
        assert!(
            req.contains(r#""role":"system""#) && req.contains(r#""max_tokens":64"#),
            "{req}"
        );
    }

    #[tokio::test]
    async fn anthropic_usa_x_api_key_e_system_separado() {
        let (url, seen) = mock(200, r#"{"model":"m1","content":[{"type":"text","text":"po"},{"type":"text","text":"ng"}],"usage":{"input_tokens":5,"output_tokens":2}}"#).await;
        let p = HttpProvider::with_key(
            "a",
            &cfg(Protocol::Anthropic, &url, "K"),
            Some(Secret::new("chave-abc").unwrap()),
        )
        .unwrap();
        let r = p
            .chat(&ask("ping"), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(r.text, "pong");
        let req = seen.lock().unwrap()[0].clone();
        assert!(req.starts_with("POST /v1/messages"), "{req}");
        let low = req.to_lowercase();
        assert!(
            low.contains("x-api-key: chave-abc") && low.contains("anthropic-version: 2023-06-01"),
            "{req}"
        );
        assert!(
            req.contains(r#""system":"seja breve""#) && !req.contains(r#""role":"system""#),
            "{req}"
        );
    }

    #[tokio::test]
    async fn base_anthropic_com_v1_nao_duplica() {
        let (url, seen) = mock(200, r#"{"content":[{"type":"text","text":"ok"}]}"#).await;
        let p = HttpProvider::with_key(
            "a",
            &cfg(Protocol::Anthropic, &format!("{url}/v1/"), ""),
            None,
        )
        .unwrap();
        p.chat(&ask("x"), &CancellationToken::new()).await.unwrap();
        assert!(seen.lock().unwrap()[0].starts_with("POST /v1/messages"));
    }

    #[tokio::test]
    async fn local_sem_chave_nao_envia_autorizacao() {
        let (url, seen) = mock(200, r#"{"choices":[{"message":{"content":"ok"}}]}"#).await;
        let p = HttpProvider::with_key("l", &cfg(Protocol::OpenaiChat, &url, ""), None).unwrap();
        p.chat(&ask("x"), &CancellationToken::new()).await.unwrap();
        assert!(
            !seen.lock().unwrap()[0]
                .to_lowercase()
                .contains("authorization")
        );
    }

    #[tokio::test]
    async fn chave_ausente_e_erro_claro_sem_chamar_a_rede() {
        let (url, seen) = mock(200, "{}").await;
        let p = HttpProvider::with_key(
            "x",
            &cfg(Protocol::OpenaiChat, &url, "OMASKY_TESTE_KEY"),
            None,
        )
        .unwrap();
        let e = p
            .chat(&ask("x"), &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, ProviderError::MissingKey(ref v) if v == "OMASKY_TESTE_KEY"));
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn erro_http_traz_mensagem_sem_vazar_a_chave() {
        let (url, _) = mock(
            401,
            r#"{"error":{"message":"chave invalida: segredo-123"}}"#,
        )
        .await;
        let p = HttpProvider::with_key(
            "x",
            &cfg(Protocol::OpenaiChat, &url, "K"),
            Some(Secret::new("segredo-123").unwrap()),
        )
        .unwrap();
        match p.chat(&ask("x"), &CancellationToken::new()).await {
            Err(ProviderError::Http {
                status: 401,
                message,
            }) => assert_eq!(message, "chave invalida: ***"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn resposta_malformada() {
        let (url, _) = mock(200, r#"{"foo":1}"#).await;
        let p = HttpProvider::with_key("x", &cfg(Protocol::OpenaiChat, &url, ""), None).unwrap();
        assert!(matches!(
            p.chat(&ask("x"), &CancellationToken::new()).await,
            Err(ProviderError::BadResponse(_))
        ));
    }

    #[tokio::test]
    async fn lista_de_modelos_ordenada() {
        let (url, seen) = mock(200, r#"{"data":[{"id":"b"},{"id":"a"}]}"#).await;
        let p = HttpProvider::with_key("x", &cfg(Protocol::OpenaiChat, &url, ""), None).unwrap();
        assert_eq!(
            p.models(&CancellationToken::new()).await.unwrap(),
            vec!["a", "b"]
        );
        assert!(seen.lock().unwrap()[0].starts_with("GET /models"));
    }

    #[tokio::test]
    async fn modelo_do_pedido_vence_o_padrao_e_sem_modelo_falha() {
        let (url, seen) = mock(200, r#"{"choices":[{"message":{"content":"ok"}}]}"#).await;
        let p = HttpProvider::with_key("x", &cfg(Protocol::OpenaiChat, &url, ""), None).unwrap();
        let mut r = ask("x");
        r.model = Some("outro".into());
        p.chat(&r, &CancellationToken::new()).await.unwrap();
        assert!(seen.lock().unwrap()[0].contains(r#""model":"outro""#));
        let mut c = cfg(Protocol::OpenaiChat, &url, "");
        c.default_model.clear();
        let p = HttpProvider::with_key("x", &c, None).unwrap();
        assert!(matches!(
            p.chat(&ask("x"), &CancellationToken::new()).await,
            Err(ProviderError::NoModel)
        ));
    }

    #[tokio::test]
    async fn redirecionamento_nao_e_seguido() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut b = [0u8; 2048];
            let _ = s.read(&mut b).await;
            let _ = s.write_all(b"HTTP/1.1 302 Found\r\nlocation: http://example.invalid/\r\ncontent-length: 0\r\n\r\n").await;
        });
        let p = HttpProvider::with_key(
            "x",
            &cfg(Protocol::OpenaiChat, &url, "K"),
            Some(Secret::new("segredo-123").unwrap()),
        )
        .unwrap();
        assert!(matches!(
            p.chat(&ask("x"), &CancellationToken::new()).await,
            Err(ProviderError::Http { status: 302, .. })
        ));
    }

    #[tokio::test]
    async fn cancelamento() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (_s, _) = listener.accept().await.unwrap(); // aceita e nunca responde
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let p = HttpProvider::with_key("x", &cfg(Protocol::OpenaiChat, &url, ""), None).unwrap();
        let token = CancellationToken::new();
        let t = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            t.cancel();
        });
        assert!(matches!(
            p.chat(&ask("x"), &token).await,
            Err(ProviderError::Cancelled)
        ));
    }

    #[test]
    fn validacao_da_configuracao() {
        let ok = cfg(
            Protocol::OpenaiChat,
            "https://api.openai.com/v1",
            "OPENAI_API_KEY",
        );
        ok.validate("openai").unwrap();
        assert!(
            cfg(Protocol::OpenaiChat, "http://api.exemplo.com/v1", "")
                .validate("x")
                .is_err(),
            "http remoto"
        );
        cfg(Protocol::OpenaiChat, "http://localhost:11434/v1", "")
            .validate("ollama")
            .unwrap();
        cfg(Protocol::OpenaiChat, "http://127.0.0.1:1234/v1", "")
            .validate("lm")
            .unwrap();
        assert!(
            cfg(Protocol::OpenaiChat, "https://u:p@api.x.com", "")
                .validate("x")
                .is_err(),
            "senha na url"
        );
        assert!(
            cfg(Protocol::OpenaiChat, "https://api.x.com?key=1", "")
                .validate("x")
                .is_err(),
            "query na url"
        );
        assert!(
            cfg(Protocol::OpenaiChat, "ftp://x", "")
                .validate("x")
                .is_err()
        );
        assert!(
            cfg(Protocol::OpenaiChat, "https://x.com", "sk-abc123=")
                .validate("x")
                .is_err(),
            "chave no lugar do nome"
        );
        assert!(
            cfg(Protocol::ClaudeCli, "https://x.com", "")
                .validate("x")
                .is_err(),
            "claude-cli proíbe base_url"
        );
        assert!(ok.validate("com espaço").is_err());
    }

    fn claude_cfg(extra: &str) -> Result<ProviderCfg, String> {
        let text = format!("name=\"C\"\nprotocol=\"claude-cli\"\n{extra}");
        let cfg: ProviderCfg = toml::from_str(&text).map_err(|e| e.to_string())?;
        cfg.validate("claude").map_err(|e| e.to_string())?;
        Ok(cfg)
    }

    #[test]
    fn claude_cli_config_valida_e_proibe_campos() {
        claude_cfg("").unwrap();
        claude_cfg("default_model=\"sonnet\"\ntimeout_secs=300\nmax_tokens=10\n").unwrap();
        for bad in [
            "base_url=\"https://api.anthropic.com\"\n",
            "api_key_env=\"ANTHROPIC_API_KEY\"\n",
            "tools=true\n",
            "images=true\n",
            "streaming=true\n",
            "temperature=0.5\n",
            "context_tokens=1000\n",
            "timeout_secs=0\n",
            "timeout_secs=301\n",
        ] {
            assert!(claude_cfg(bad).is_err(), "deveria recusar: {bad}");
        }
        let e = claude_cfg("tools=true\n").unwrap_err();
        assert!(e.contains("claude-cli"), "{e}");
    }

    #[tokio::test]
    async fn claude_cli_e_remoto_e_ignora_chave() {
        // `api_key_env` é proibido na validação, mas resolve_key nunca lê o ambiente.
        let mut c = cfg(Protocol::ClaudeCli, "", "PATH");
        c.base_url.clear();
        assert!(!c.is_local());
        let (key, src) = resolve_key("claude", &c).await;
        assert!(key.is_none());
        assert_eq!(src, KeySource::Login);
        assert_eq!(key_source("claude", &c).await, KeySource::Login);
        let env_cfg = cfg(
            Protocol::OpenaiChat,
            "http://localhost:1/v1",
            "CARGO_MANIFEST_DIR",
        );
        assert_eq!(
            key_source("x", &env_cfg).await,
            KeySource::Env("CARGO_MANIFEST_DIR".into())
        );
        assert_eq!(
            ProviderError::Cli("o claude não respondeu a tempo").to_string(),
            "claude-cli: o claude não respondeu a tempo"
        );
    }

    #[test]
    fn arquivo_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("providers.toml");
        std::fs::write(&path, "[providers.local]\nname=\"Ollama\"\nprotocol=\"openai-chat\"\nbase_url=\"http://localhost:11434/v1\"\ndefault_model=\"m\"\n[providers.off]\nname=\"x\"\nprotocol=\"anthropic\"\nbase_url=\"https://api.anthropic.com\"\nenabled=false\n").unwrap();
        let f = ProvidersFile::load(&path).unwrap();
        assert!(f.get("local").is_ok());
        assert!(matches!(f.get("off"), Err(ProviderError::Disabled(_))));
        assert!(matches!(f.get("nada"), Err(ProviderError::Unknown(_))));
        assert!(
            ProvidersFile::load(&dir.path().join("nao-existe.toml"))
                .unwrap()
                .providers
                .is_empty()
        );
    }

    #[tokio::test]
    async fn api_key_do_arquivo() {
        let dir = tempfile::tempdir().unwrap();
        let path = escrever_providers(
            dir.path(),
            &format!(
                "[providers.remoto]\nname = \"R\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\n\
                 api_key = \"{SENTINELA}\"\ndefault_model = \"m\"\n"
            ),
            0o600,
        );
        let file = ProvidersFile::load(&path).unwrap();
        let cfg = file.get("remoto").unwrap();
        let (key, source) = resolve_key("remoto", cfg).await;
        assert_eq!(source, KeySource::File);
        assert_eq!(key.expect("chave do arquivo").expose(), SENTINELA);
        assert_eq!(key_source("remoto", cfg).await, KeySource::File);
    }

    #[tokio::test]
    async fn api_key_vai_no_cabecalho() {
        let (url, seen) = mock(200, r#"{"choices":[{"message":{"content":"ok"}}]}"#).await;
        let dir = tempfile::tempdir().unwrap();
        let path = escrever_providers(
            dir.path(),
            &format!(
                "[providers.remoto]\nname = \"R\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"{url}/v1\"\n\
                 api_key = \"{SENTINELA}\"\ndefault_model = \"m1\"\n"
            ),
            0o600,
        );
        let file = ProvidersFile::load(&path).unwrap();
        let cfg = file.get("remoto").unwrap();
        let p = HttpProvider::new("remoto", cfg).await.unwrap();
        p.chat(&ask("oi"), &CancellationToken::new()).await.unwrap();
        let req = seen.lock().unwrap()[0].to_lowercase();
        assert!(
            req.contains(&format!(
                "authorization: bearer {}",
                SENTINELA.to_lowercase()
            )),
            "{req}"
        );
    }

    #[tokio::test]
    async fn api_key_do_arquivo_vence_o_secret_service() {
        let _lock = env_lock().await;
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_secret_tool(dir.path(), "CHAVE-DO-KEYRING");
        let _path = prepend_path(&bin);
        assert_eq!(
            keyring_get("remoto").await.expect("keyring falso").expose(),
            "CHAVE-DO-KEYRING"
        );
        let path = escrever_providers(
            dir.path(),
            &format!(
                "[providers.remoto]\nname = \"R\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\n\
                 api_key = \"{SENTINELA}\"\ndefault_model = \"m\"\n"
            ),
            0o600,
        );
        let file = ProvidersFile::load(&path).unwrap();
        let cfg = file.get("remoto").unwrap();
        let (key, source) = resolve_key("remoto", cfg).await;
        assert_eq!(source, KeySource::File);
        assert_eq!(key.expect("chave do arquivo").expose(), SENTINELA);
        assert_eq!(key_source("remoto", cfg).await, KeySource::File);
    }

    #[tokio::test]
    async fn env_vazio_cai_para_arquivo_e_secret_service() {
        let _lock = env_lock().await;
        let dir = tempfile::tempdir().unwrap();
        let var = "OMASKY_TESTE_ENV_VAZIA";
        let _env = EnvRestore::set(var, "   ");
        let bin = fake_secret_tool(dir.path(), "CHAVE-DO-KEYRING");
        let _path = prepend_path(&bin);

        let mut com_arquivo = cfg(Protocol::OpenaiChat, "https://api.exemplo.test/v1", var);
        com_arquivo.api_key = Some(Secret::new(SENTINELA).unwrap());
        let (key, source) = resolve_key("remoto", &com_arquivo).await;
        assert_eq!(source, KeySource::File);
        assert_eq!(key.expect("chave do arquivo").expose(), SENTINELA);
        assert_eq!(key_source("remoto", &com_arquivo).await, KeySource::File);

        let sem_arquivo = cfg(Protocol::OpenaiChat, "https://api.exemplo.test/v1", var);
        let (key, source) = resolve_key("remoto", &sem_arquivo).await;
        assert_eq!(source, KeySource::Keyring);
        assert_eq!(key.expect("chave do keyring").expose(), "CHAVE-DO-KEYRING");
        assert_eq!(key_source("remoto", &sem_arquivo).await, KeySource::Keyring);
    }

    #[test]
    fn load_symlink_valido_carrega_e_invalido_recusa() {
        use std::os::unix::fs::{MetadataExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.toml");
        std::fs::write(
            &real,
            format!(
                "[providers.remoto]\nname = \"R\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\n\
                 api_key = \"{SENTINELA}\"\ndefault_model = \"m\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.path().join("providers.toml");
        symlink(&real, &link).unwrap();

        let file =
            ProvidersFile::load(&link).expect("symlink válido do mesmo dono deveria carregar");
        assert_eq!(
            file.get("remoto")
                .unwrap()
                .api_key
                .as_ref()
                .map(Secret::expose),
            Some(SENTINELA)
        );

        // symlink para diretório: recusado
        let dir_target = dir.path().join("pasta");
        std::fs::create_dir(&dir_target).unwrap();
        let link_dir = dir.path().join("para-dir.toml");
        symlink(&dir_target, &link_dir).unwrap();
        assert!(ProvidersFile::load(&link_dir).is_err());

        // symlink quebrado: recusado
        let link_broken = dir.path().join("quebrado.toml");
        symlink(dir.path().join("nao-existe.toml"), &link_broken).unwrap();
        assert!(ProvidersFile::load(&link_broken).is_err());

        // symlink para FIFO: recusado sem travar
        let fifo = dir.path().join("fifo.toml");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .expect("mkfifo")
                .success()
        );
        let link_fifo = dir.path().join("para-fifo.toml");
        symlink(&fifo, &link_fifo).unwrap();
        assert!(ProvidersFile::load(&link_fifo).is_err());

        // symlink para arquivo de outro dono: recusado (não testável como root sem chown)
        if std::fs::metadata("/proc/self").unwrap().uid() != 0 {
            let outro = std::path::Path::new("/etc/passwd");
            let me_uid = std::fs::metadata("/proc/self").unwrap().uid();
            if let Ok(meta) = std::fs::metadata(outro)
                && meta.uid() != me_uid
            {
                let link_outro = dir.path().join("outro-dono.toml");
                symlink(outro, &link_outro).unwrap();
                let e = match ProvidersFile::load(&link_outro) {
                    Ok(_) => panic!("symlink de outro dono deveria ser recusado"),
                    Err(e) => e.to_string(),
                };
                assert!(e.contains("pertence a outro usuário"), "{e}");
            }
        }
    }

    #[test]
    fn fifo_nao_trava_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("providers.toml");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("mkfifo");
        assert!(status.success());
        let p = path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(ProvidersFile::load(&p).is_err());
        });
        let recusado = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("load travou num FIFO");
        assert!(recusado, "FIFO deveria ser recusado");
    }

    #[test]
    fn arquivo_maior_que_64k_e_recusado() {
        let dir = tempfile::tempdir().unwrap();
        let path = escrever_providers(
            dir.path(),
            &format!(
                "[providers.x]\nname = \"{}\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\n",
                "a".repeat(70 * 1024)
            ),
            0o600,
        );
        let e = match ProvidersFile::load(&path) {
            Ok(_) => panic!("arquivo grande deveria ser recusado"),
            Err(e) => e.to_string(),
        };
        assert!(e.contains("64 KiB"), "{e}");
    }

    #[test]
    fn api_key_invalida() {
        let dir = tempfile::tempdir().unwrap();
        let erro = |texto: &str| -> String {
            let path = escrever_providers(dir.path(), texto, 0o600);
            match ProvidersFile::load(&path) {
                Ok(_) => panic!("deveria recusar: {texto}"),
                Err(e) => e.to_string(),
            }
        };

        let e = erro(&format!(
            "[providers.x]\nname = \"x\"\nprotocol = \"openai-chat\"\n\
             base_url = \"https://api.exemplo.test/v1\"\n\
             api_key = \"{SENTINELA}\"\napi_key_env = \"OMASKY_TESTE_KEY\"\n"
        ));
        assert!(e.contains("use api_key OU api_key_env"), "{e}");
        assert!(!e.contains(SENTINELA), "vazou a chave: {e}");

        let e = erro(
            "[providers.x]\nname = \"x\"\nprotocol = \"openai-chat\"\n\
             base_url = \"https://api.exemplo.test/v1\"\napi_key = \"\"\n",
        );
        assert!(e.contains("erro de sintaxe ou campo desconhecido"), "{e}");
        assert!(e.contains("linha 5"), "{e}");
        assert!(!e.contains("unknown field"), "{e}");

        let e = erro(&format!(
            "[providers.x]\nname = \"x\"\nprotocol = \"openai-chat\"\n\
             base_url = \"https://api.exemplo.test/v1\"\napi_key = \"{SENTINELA}\\n\"\n"
        ));
        assert!(e.contains("erro de sintaxe ou campo desconhecido"), "{e}");
        assert!(e.contains("linha 5"), "{e}");
        assert!(!e.contains(SENTINELA), "vazou a chave: {e}");
        assert!(!e.contains("unknown field"), "{e}");

        let e = erro(&format!(
            "[providers.cli]\nname = \"C\"\nprotocol = \"claude-cli\"\n\
             api_key = \"{SENTINELA}\"\n"
        ));
        assert!(e.contains("claude-cli"), "{e}");
        assert!(e.contains("nunca usa chave de API; remova api_key"), "{e}");
        assert!(!e.contains(SENTINELA), "vazou a chave: {e}");
    }

    #[test]
    fn modo_inseguro_recusa_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = escrever_providers(
            dir.path(),
            &format!(
                "[providers.x]\nname = \"x\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\n\
                 api_key = \"{SENTINELA}\"\n"
            ),
            0o644,
        );
        let e = match ProvidersFile::load(&path) {
            Ok(_) => panic!("load deveria recusar arquivo legível por grupo/outros"),
            Err(e) => e.to_string(),
        };
        assert!(e.contains("chmod 600"), "{e}");
        assert!(!e.contains(SENTINELA), "vazou a chave: {e}");
    }

    #[test]
    fn sem_api_key_modo_livre() {
        let dir = tempfile::tempdir().unwrap();
        let path = escrever_providers(
            dir.path(),
            "[providers.x]\nname = \"x\"\nprotocol = \"openai-chat\"\n\
             base_url = \"https://api.exemplo.test/v1\"\n",
            0o644,
        );
        let file = ProvidersFile::load(&path).unwrap();
        assert!(file.get("x").is_ok());
    }

    #[test]
    fn debug_e_parse_nao_vazam_a_chave() {
        let dir = tempfile::tempdir().unwrap();
        let path = escrever_providers(
            dir.path(),
            &format!(
                "[providers.x]\nname = \"x\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\n\
                 api_key = \"{SENTINELA}\"\ndefault_model = \"m\"\n"
            ),
            0o600,
        );
        let file = ProvidersFile::load(&path).unwrap();
        let dbg = format!("{file:?}");
        assert!(!dbg.contains(SENTINELA), "Debug vazou a chave: {dbg}");
        let dbg = format!("{:?}", file.get("x").unwrap());
        assert!(!dbg.contains(SENTINELA), "Debug vazou a chave: {dbg}");

        let path = escrever_providers(
            dir.path(),
            &format!(
                "[providers.x]\nname = \"x\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\n\
                 api_key = \"{SENTINELA}\"\nisto = \n"
            ),
            0o600,
        );
        let e = match ProvidersFile::load(&path) {
            Ok(_) => panic!("TOML inválido deveria falhar"),
            Err(e) => e.to_string(),
        };
        assert!(!e.contains(SENTINELA), "erro de parse vazou a chave: {e}");

        let path = escrever_providers(
            dir.path(),
            &format!(
                "[providers.x]\nname = \"x\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\n\
                 api_key = \"{SENTINELA}\" extra\n"
            ),
            0o600,
        );
        let e = match ProvidersFile::load(&path) {
            Ok(_) => panic!("TOML inválido deveria falhar"),
            Err(e) => e.to_string(),
        };
        assert!(!e.contains(SENTINELA), "erro de parse vazou a chave: {e}");
    }

    #[test]
    fn parse_nao_vaza_a_chave() {
        let dir = tempfile::tempdir().unwrap();
        let path = escrever_providers(
            dir.path(),
            &format!(
                "[providers.x]\nname = \"x\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\n\
                 api_key = \"{SENTINELA}\" extra\n"
            ),
            0o600,
        );
        let e = match ProvidersFile::load(&path) {
            Ok(_) => panic!("TOML inválido deveria falhar"),
            Err(e) => e.to_string(),
        };
        assert!(!e.contains(SENTINELA), "Parse vazou a chave: {e}");

        let path = escrever_providers(
            dir.path(),
            &format!(
                "[providers.x]\nname = \"x\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\n\
                 timeout_secs = \"{SENTINELA}\"\n"
            ),
            0o600,
        );
        let e = match ProvidersFile::load(&path) {
            Ok(_) => panic!("tipo errado deveria falhar"),
            Err(e) => e.to_string(),
        };
        assert!(!e.contains(SENTINELA), "Parse vazou valor de tipo: {e}");
        assert!(!e.contains("invalid type"), "Parse expôs message(): {e}");
        assert!(e.contains("linha"), "Parse deveria mostrar a linha: {e}");

        let path = escrever_providers(
            dir.path(),
            "[providers.x]\nname = \"x\"\nprotocol = \"openai-chat\"\n\
             base_url = \"https://api.exemplo.test/v1\"\n\
             api_key = 12345678\n",
            0o600,
        );
        let e = match ProvidersFile::load(&path) {
            Ok(_) => panic!("tipo errado deveria falhar"),
            Err(e) => e.to_string(),
        };
        assert!(!e.contains("12345678"), "Parse vazou o número: {e}");

        let redigido = redact_toml_secrets(&format!("[providers.x]\napi_key = \"{SENTINELA}\"\n"));
        assert!(
            !redigido.contains(SENTINELA),
            "redact_toml_secrets vazou a chave: {redigido}"
        );
        assert!(
            redigido.contains("api_key = \"***\""),
            "redact_toml_secrets não redigiu: {redigido}"
        );
        for original in [
            format!("\"api_key\" = \"{SENTINELA}\"\n"),
            format!("'api_key' = '{SENTINELA}'\n"),
            format!("remoto = {{ name = \"R\", api_key = \"{SENTINELA}\", timeout_secs = 5 }}\n"),
            format!("api_key = \"\"\"\n{SENTINELA}\n\"\"\"\nfoo = 1\n"),
            format!("api_key = '''\n{SENTINELA}\n'''\nfoo = 1\n"),
        ] {
            let redigido = redact_toml_secrets(&original);
            assert!(
                !redigido.contains(SENTINELA),
                "redact_toml_secrets vazou: {redigido}"
            );
        }
        let inline = redact_toml_secrets(&format!(
            "remoto = {{ name = \"R\", api_key = \"{SENTINELA}\", timeout_secs = 5 }}\n"
        ));
        assert!(inline.contains("timeout_secs = 5"), "{inline}");
        let multi =
            redact_toml_secrets(&format!("api_key = \"\"\"\n{SENTINELA}\n\"\"\"\nfoo = 1\n"));
        assert!(multi.contains("foo = 1"), "{multi}");
    }

    #[test]
    fn secret_new_valida_controle_e_tamanho() {
        assert_eq!(Secret::new("  k-123456  ").unwrap().expose(), "k-123456");
        let e = Secret::new("   ").unwrap_err();
        assert!(e.contains("vazia"), "{e}");
        let e = Secret::new(format!("{SENTINELA}\n")).unwrap_err();
        assert!(e.contains("controle"), "{e}");
        assert!(!e.contains(SENTINELA), "vazou o valor: {e}");
        let e = Secret::new("x".repeat(513)).unwrap_err();
        assert!(e.contains("512"), "{e}");
    }

    #[test]
    fn segredo_nao_aparece_no_debug() {
        assert_eq!(
            format!("{:?}", Secret::new("abc123456").unwrap()),
            "Secret(***)"
        );
    }

    #[test]
    fn base64_vetores_conhecidos() {
        for (raw, enc) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(raw.as_bytes()), enc, "{raw:?}");
        }
        assert_eq!(base64(&[0, 255, 1]), "AP8B");
    }

    #[test]
    fn imagem_redige_os_bytes_no_debug() {
        let img = ImagePart::new(ImageMime::Jpeg, b"SEGREDO".to_vec());
        assert_eq!(format!("{img:?}"), "ImagePart(image/jpeg, 7 bytes)");
        assert!(!format!("{img:?}").contains("SEGREDO"));
        let msg = Message::user_images("aviso", vec![img]);
        let dbg = format!("{msg:?}");
        assert!(dbg.contains("ImagePart(image/jpeg, 7 bytes)"), "{dbg}");
        assert!(!dbg.contains("83, 69, 71"), "{dbg}");
        assert_eq!(msg.role, Role::User);
        assert_eq!(msg.content, "aviso");
    }

    #[test]
    fn imagem_serializa_em_openai_e_anthropic() {
        let img = ImagePart::new(ImageMime::Jpeg, b"abc".to_vec());
        let req = ChatRequest {
            messages: vec![Message::user_images("olhe", vec![img])],
            ..Default::default()
        };
        let o = json!(openai_messages(&req));
        let content = &o[0]["content"];
        assert_eq!(content[0], json!({"type": "text", "text": "olhe"}));
        assert_eq!(
            content[1],
            json!({"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,YWJj"}})
        );
        let a = json!(anthropic_messages(&req.messages));
        let content = &a[0]["content"];
        assert_eq!(content[0], json!({"type": "text", "text": "olhe"}));
        assert_eq!(
            content[1],
            json!({"type": "image", "source": {
                "type": "base64", "media_type": "image/jpeg", "data": "YWJj"
            }})
        );
        // Mensagens sem imagem continuam texto simples.
        let plain = vec![
            Message::user("oi"),
            Message::assistant("ok", vec![]),
            Message::tool_result("1", "r"),
        ];
        assert_eq!(
            openai_messages(&ChatRequest {
                messages: plain.clone(),
                ..Default::default()
            })[0]["content"],
            json!("oi")
        );
        assert_eq!(anthropic_messages(&plain)[0]["content"], json!("oi"));
    }

    #[tokio::test]
    async fn imagem_exige_images_true_e_serializador() {
        let base = cfg(Protocol::OpenaiChat, "http://127.0.0.1:9/v1", "");
        let p = HttpProvider::with_key("x", &base, None).unwrap();
        let req = ChatRequest {
            messages: vec![Message::user_images(
                "aviso",
                vec![ImagePart::new(ImageMime::Jpeg, b"abc".to_vec())],
            )],
            ..Default::default()
        };
        let e = p.chat(&req, &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(e, ProviderError::BadResponse(_)), "{e:?}");
        assert!(!e.to_string().contains("YWJj"));

        let mut with_images = base.clone();
        with_images.images = true;
        assert!(Protocol::OpenaiChat.supports_images());
        assert!(Protocol::Anthropic.supports_images());
        assert!(!Protocol::ClaudeCli.supports_images());
        assert!(with_images.validate("x").is_ok());
        let mut claude = cfg(Protocol::ClaudeCli, "", "");
        claude.images = true;
        assert!(claude.validate("c").is_err());
    }

    #[tokio::test]
    async fn openai_envia_imagem_como_data_url() {
        let body = r#"{"model":"m1","choices":[{"message":{"content":"vi"}}]}"#;
        let (url, seen) = mock(200, body).await;
        let mut c = cfg(Protocol::OpenaiChat, &format!("{url}/v1"), "");
        c.images = true;
        let p = HttpProvider::with_key("x", &c, None).unwrap();
        let req = ChatRequest {
            messages: vec![Message::user_images(
                "aviso",
                vec![ImagePart::new(ImageMime::Jpeg, b"abc".to_vec())],
            )],
            ..Default::default()
        };
        let r = p.chat(&req, &CancellationToken::new()).await.unwrap();
        assert_eq!(r.text, "vi");
        let seen = seen.lock().unwrap();
        let sent = body_of(&seen[0]);
        assert_eq!(
            sent["messages"][0]["content"][1]["image_url"]["url"],
            "data:image/jpeg;base64,YWJj"
        );
    }
}
