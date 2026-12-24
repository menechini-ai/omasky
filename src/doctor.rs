//! `omasky doctor`: confere o ambiente sem alterar nada.
//!
//! Só leitura: `stat`, arquivos regulares com teto de tamanho, `Status`, `GetMode` e `GetOverlay`
//! no socket e subprocessos de leitura com argv fixo (ambiente limpo, 3 s, saída até 4 KiB).
//! Nunca imprime chave nem `base_url`. Níveis: decisão 6-4; `--online` e privacidade: 6-5 e 6-6.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};

use omasky_brain::agents::AgentsFile;
use omasky_brain::providers::{
    ChatRequest, ConfigText, HttpProvider, KeySource, LlmProvider, Message, Protocol, ProviderCfg,
    ProviderError, ProvidersFile, key_source, literal_key_mode_issue, read_config_text,
};
use omasky_core::autonomy::Autonomy;
use omasky_core::client;
use omasky_core::config::{Config, ConfigError, Folders, home};
use omasky_core::protocol::{Request, Response};
use omasky_hands::sandbox::{BinError, resolve_trusted_bin};
use omasky_policy::registry::Registry;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::{privacy, shortcut};

/// Teto de leitura dos arquivos de configuração.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const DAEMON_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_OUTPUT: usize = 4096;
/// `hyprctl binds -j` lista centenas de atalhos.
const MAX_BINDS_OUTPUT: usize = 1024 * 1024;
const ONLINE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_TEXT: usize = 300;
/// Limites da varredura de pastas de dados.
const MAX_TREE_ENTRIES: usize = 2000;
const MAX_TREE_DEPTH: usize = 4;

/// Binário e argv fixo que imprime a versão. Só flags confirmadas com execução real; quem não
/// está aqui (superwhisper, grim, slurp, wtype, secret-tool) só tem a presença conferida.
pub const VERSION_ARGS: &[(&str, &[&str])] = &[
    ("edge-tts", &["--version"]),
    ("qs", &["--version"]),
    ("tesseract", &["--version"]),
    ("bwrap", &["--version"]),
    ("prlimit", &["--version"]),
    ("hyprctl", &["version"]),
];
const LANGS_ARGS: &[&str] = &["--list-langs"];
const SECRETS_ARGS: &[&str] = &["--user", "status", "org.freedesktop.secrets"];
const BINDS_ARGS: &[&str] = &["binds", "-j"];
/// Idiomas do tesseract de que o Omasky precisa.
const OCR_LANGS: [&str; 2] = ["por", "eng"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Ok,
    Aviso,
    Falha,
    Info,
    NaoVerificado,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Level::Ok => "[ok]",
            Level::Aviso => "[aviso]",
            Level::Falha => "[FALHA]",
            Level::Info => "[info]",
            Level::NaoVerificado => "[não verificado]",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Check {
    pub section: &'static str,
    pub level: Level,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    pub online: bool,
}

/// Onde o doctor olha. `from_env` monta o do usuário; os testes montam o deles em tempdir.
pub struct Ctx {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    /// `$XDG_RUNTIME_DIR/omasky`; `None` sem `XDG_RUNTIME_DIR`.
    pub runtime_dir: Option<PathBuf>,
    pub bindings_path: PathBuf,
    pub path_var: OsString,
    /// `HYPRLAND_INSTANCE_SIGNATURE`: o `hyprctl` precisa dela mesmo para `version`.
    pub hypr_signature: Option<OsString>,
}

impl Ctx {
    pub fn from_env() -> Self {
        let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
        let home = env("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
        let bindings_path = env("OMASKY_BINDINGS")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                env("XDG_CONFIG_HOME")
                    .map_or_else(|| home.join(".config"), PathBuf::from)
                    .join("hypr/bindings.lua")
            });
        Self {
            config_dir: omasky_core::config::config_dir(),
            data_dir: omasky_core::config::data_dir(),
            state_dir: omasky_core::config::state_dir(),
            runtime_dir: omasky_core::config::runtime_dir().ok(),
            bindings_path,
            path_var: env("PATH").unwrap_or_default(),
            hypr_signature: env("HYPRLAND_INSTANCE_SIGNATURE"),
        }
    }
}

/// Ambiente mínimo para o `hyprctl` achar a sessão (o `probe` limpa o ambiente).
fn hypr_env(ctx: &Ctx) -> Vec<(&'static str, OsString)> {
    let mut env = Vec::new();
    if let Some(run) = ctx.runtime_dir.as_deref().and_then(Path::parent) {
        env.push(("XDG_RUNTIME_DIR", run.as_os_str().to_owned()));
    }
    if let Some(sig) = &ctx.hypr_signature {
        env.push(("HYPRLAND_INSTANCE_SIGNATURE", sig.clone()));
    }
    env
}

/// 1 se houver ao menos um `[FALHA]`; avisos e não verificados não contam.
pub fn exit_code(checks: &[Check]) -> ExitCode {
    if checks.iter().any(|c| c.level == Level::Falha) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

#[derive(Default)]
struct Report {
    checks: Vec<Check>,
    section: &'static str,
    printed: usize,
}

impl Report {
    fn section(&mut self, name: &'static str) {
        self.section = name;
    }

    /// Texto limpo: sem caracteres de controle (nomes de arquivo e saídas de programas vêm de fora).
    fn add(&mut self, level: Level, text: impl AsRef<str>) {
        let text = text
            .as_ref()
            .chars()
            .map(|c| if c.is_control() { '?' } else { c })
            .take(MAX_TEXT)
            .collect();
        self.checks.push(Check {
            section: self.section,
            level,
            text,
        });
    }

    /// Escreve no destino só as linhas ainda não escritas, já descarregando (`flush`).
    fn flush(&mut self, out: &mut impl Write, current: &mut &'static str) -> std::io::Result<()> {
        for c in &self.checks[self.printed..] {
            if c.section != *current {
                if !(*current).is_empty() {
                    writeln!(out)?;
                }
                writeln!(out, "== {} ==", c.section)?;
                *current = c.section;
            }
            writeln!(out, "{} {}", c.level.label(), c.text)?;
        }
        self.printed = self.checks.len();
        out.flush()
    }
}

pub async fn run(ctx: &Ctx, opts: Options, out: &mut impl Write) -> ExitCode {
    let mut r = Report::default();
    let mut current = "";
    let me = fs::metadata("/proc/self").ok().map(|m| m.uid());
    let loaded = check_config(ctx, &mut r);
    check_bins(ctx, &loaded.cfg, &mut r).await;
    check_permissions(ctx, me, &mut r);
    check_daemon(ctx, me, &mut r).await;
    check_secret_service(ctx, &mut r).await;
    check_providers(ctx, loaded.providers.as_ref(), &mut r).await;
    check_privacy(&loaded, &mut r);
    if opts.online {
        check_online(loaded.providers.as_ref(), &mut r, out, &mut current).await;
    }
    check_shortcut(ctx, &mut r).await;
    let _ = r.flush(out, &mut current);
    exit_code(&r.checks)
}

// --- configuração -----------------------------------------------------------------------

struct Loaded {
    cfg: Config,
    providers: Option<ProvidersFile>,
    agents: Option<AgentsFile>,
}

fn read_config_text_file(path: &Path) -> Result<Option<ConfigText>, String> {
    let Some(text) = omasky_core::config::read_regular(path, MAX_CONFIG_BYTES)? else {
        return Ok(None);
    };
    let meta = fs::metadata(path).map_err(|_| "não foi possível ler".to_string())?;
    Ok(Some(ConfigText { meta, text }))
}

/// Carrega um TOML do usuário com uma leitura só, delegando a abertura a `read`. Ausente vale
/// o padrão; inválido é `[FALHA]` e devolve `None`.
fn load_toml<T: Default>(
    r: &mut Report,
    name: &str,
    path: &Path,
    read: impl FnOnce(&Path) -> Result<Option<ConfigText>, String>,
    parse: impl FnOnce(&Path, &str) -> Result<T, String>,
) -> Option<T> {
    match read(path) {
        Err(e) => r.add(Level::Falha, format!("{name}: {e}")),
        Ok(None) => {
            r.add(Level::Info, format!("{name}: ausente (valores padrão)"));
            return Some(T::default());
        }
        Ok(Some(ConfigText { text, .. })) => match parse(path, &text) {
            Ok(v) => {
                r.add(Level::Ok, format!("{name}: válido"));
                return Some(v);
            }
            Err(e) => r.add(Level::Falha, format!("{name} inválido: {e}")),
        },
    }
    None
}

fn config_error(e: ConfigError) -> String {
    match e {
        ConfigError::Parse(_, e) => e.message().to_string(),
        ConfigError::Read(..) => "não foi possível ler".into(),
        ConfigError::Invalid(m) => m,
    }
}

/// A mensagem do TOML pode citar a linha com `base_url`: fica só a frase fixa.
fn provider_error(e: ProviderError) -> String {
    match e {
        ProviderError::Parse(..) => "erro de sintaxe ou campo desconhecido".into(),
        ProviderError::Read(..) => "não foi possível ler".into(),
        other => other.to_string(),
    }
}

fn check_config(ctx: &Ctx, r: &mut Report) -> Loaded {
    r.section("Configuração");
    let dir = &ctx.config_dir;
    let cfg = load_toml(
        r,
        "config.toml",
        &dir.join("config.toml"),
        read_config_text_file,
        |p, text| Config::parse(text, p).map_err(config_error),
    );
    let providers = load_toml(
        r,
        "providers.toml",
        &dir.join("providers.toml"),
        |p| read_config_text(p).map_err(|e| e.to_string()),
        |p, text| ProvidersFile::parse(p, text).map_err(provider_error),
    );
    let agents = check_agents(r, dir, providers.as_ref());
    let loaded = Loaded {
        cfg: cfg.unwrap_or_default(),
        providers,
        agents,
    };
    let raw = loaded.cfg.autonomy.mode.as_str();
    let autonomy = Autonomy::from_config(raw);
    if raw == autonomy.as_str() {
        r.add(
            Level::Info,
            format!("autonomia: {} (config)", autonomy.as_str()),
        );
    } else {
        r.add(
            Level::Aviso,
            format!(
                "autonomia: {} (config: {:?} desconhecido)",
                autonomy.as_str(),
                raw
            ),
        );
    }
    loaded
}

/// `agents.toml` não basta parsear: tem de passar pela mesma validação de `start`/`agents`
/// (provider existente e ativo, ferramentas autorizadas, regras de dado sensível).
fn check_agents(
    r: &mut Report,
    dir: &Path,
    providers: Option<&ProvidersFile>,
) -> Option<AgentsFile> {
    let path = dir.join("agents.toml");
    match omasky_core::config::read_regular(&path, MAX_CONFIG_BYTES) {
        Err(e) => {
            r.add(Level::Falha, format!("agents.toml: {e}"));
            None
        }
        Ok(None) => {
            r.add(Level::Info, "agents.toml: ausente (valores padrão)");
            None
        }
        Ok(Some(text)) => match AgentsFile::parse(&path, &text) {
            Err(e) => {
                r.add(Level::Falha, format!("agents.toml inválido: {e}"));
                None
            }
            Ok(agents) => {
                match providers {
                    None => r.add(
                        Level::NaoVerificado,
                        "agents.toml: providers.toml inválido; a validação contra providers não foi feita",
                    ),
                    Some(providers) => {
                        let registry = Registry::builtin();
                        match agents.validate(
                            providers,
                            &registry.tool_agents(),
                            &registry.sensitive_tools(),
                        ) {
                            Ok(()) => r.add(Level::Ok, "agents.toml: válido"),
                            Err(e) => {
                                r.add(Level::Falha, format!("agents.toml inválido: {e}"))
                            }
                        }
                    }
                }
                Some(agents)
            }
        },
    }
}

// --- binários e versões -------------------------------------------------------------------

enum Probe {
    Done { ok: bool, text: String },
    Timeout,
    Failed,
}

/// Roda `bin args` com ambiente limpo (PATH, LANG e `extra_env`), sem stdin, 3 s e até `max_output`
/// bytes de stdout. Passou do tempo: o processo é morto ao soltar o `Child`.
async fn probe(
    ctx: &Ctx,
    bin: &Path,
    args: &[&str],
    extra_env: &[(&str, OsString)],
    max_output: usize,
) -> Probe {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .env_clear()
        .env("PATH", &ctx.path_var)
        .env("LANG", "C")
        .envs(extra_env.iter().map(|(k, v)| (*k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let Ok(mut child) = cmd.spawn() else {
        return Probe::Failed;
    };
    let Some(stdout) = child.stdout.take() else {
        return Probe::Failed;
    };
    let work = async move {
        let mut buf = Vec::new();
        stdout
            .take(max_output as u64)
            .read_to_end(&mut buf)
            .await
            .ok()?;
        let truncated = buf.len() >= max_output;
        if truncated {
            let _ = child.start_kill();
        }
        let status = child.wait().await.ok()?;
        Some((status.success() || truncated, buf))
    };
    match tokio::time::timeout(PROBE_TIMEOUT, work).await {
        Ok(Some((ok, buf))) => Probe::Done {
            ok,
            text: String::from_utf8_lossy(&buf).into_owned(),
        },
        Ok(None) => Probe::Failed,
        Err(_) => Probe::Timeout,
    }
}

/// Nome no PATH, ou caminho absoluto (confere o arquivo e a pasta dele do mesmo jeito).
fn locate(name: &str, path_var: &OsStr) -> Result<PathBuf, BinError> {
    if !name.contains('/') {
        return resolve_trusted_bin(name, path_var);
    }
    let p = Path::new(name);
    match (p.is_absolute(), p.parent(), p.file_name()) {
        (true, Some(dir), Some(file)) => {
            resolve_trusted_bin(&file.to_string_lossy(), dir.as_os_str())
        }
        _ => Err(BinError::Missing),
    }
}

fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
}

struct Bin {
    /// Nome de exibição e chave de `VERSION_ARGS`.
    label: &'static str,
    /// O que procurar (nome no PATH ou caminho configurado).
    name: String,
    /// Nível se faltar.
    missing: Level,
    note: &'static str,
}

fn bin(label: &'static str, name: &str, missing: Level) -> Bin {
    Bin {
        label,
        name: name.to_string(),
        missing,
        note: "",
    }
}

fn required_if(on: bool) -> Level {
    if on { Level::Falha } else { Level::Aviso }
}

async fn check_bin(ctx: &Ctx, r: &mut Report, b: &Bin) -> Option<PathBuf> {
    let found = match locate(&b.name, &ctx.path_var) {
        Ok(p) => p,
        Err(e) => {
            r.add(b.missing, format!("{}: {e}{}", b.label, b.note));
            return None;
        }
    };
    let Some((_, args)) = VERSION_ARGS.iter().find(|(n, _)| *n == b.label) else {
        r.add(
            Level::Ok,
            format!("{}: encontrado (só presença conferida)", b.label),
        );
        return Some(found);
    };
    let extra = if b.label == "hyprctl" {
        hypr_env(ctx)
    } else {
        Vec::new()
    };
    match probe(ctx, &found, args, &extra, MAX_OUTPUT).await {
        Probe::Done { ok: true, text } => {
            r.add(Level::Ok, format!("{}: {}", b.label, first_line(&text)));
        }
        Probe::Timeout => r.add(
            Level::NaoVerificado,
            format!("{}: encontrado, mas a versão não respondeu em 3 s", b.label),
        ),
        _ => r.add(
            Level::NaoVerificado,
            format!("{}: encontrado, mas a versão não pôde ser lida", b.label),
        ),
    }
    Some(found)
}

async fn check_ocr_langs(ctx: &Ctx, r: &mut Report, tesseract: &Path) {
    match probe(ctx, tesseract, LANGS_ARGS, &[], MAX_OUTPUT).await {
        Probe::Done { ok: true, text } => {
            let missing: Vec<_> = OCR_LANGS
                .iter()
                .filter(|l| !text.lines().any(|line| line.trim() == **l))
                .collect();
            if missing.is_empty() {
                r.add(Level::Ok, "tesseract: idiomas por e eng instalados");
            }
            for lang in missing {
                r.add(
                    Level::Aviso,
                    format!("tesseract: falta o idioma {lang} (instale os dados do tesseract)"),
                );
            }
        }
        _ => r.add(
            Level::NaoVerificado,
            "tesseract: a lista de idiomas não pôde ser lida",
        ),
    }
}

async fn check_bins(ctx: &Ctx, cfg: &Config, r: &mut Report) {
    r.section("Binários e versões");
    let edge = if cfg.mouth.edge_command.is_empty() {
        ctx.data_dir
            .join("edge-venv/bin/edge-tts")
            .display()
            .to_string()
    } else {
        cfg.mouth.edge_command.clone()
    };
    let kokoro = if cfg.mouth.kokoro_command.is_empty() {
        ctx.data_dir
            .join("kokoro-venv/bin/kokoro-tts")
            .display()
            .to_string()
    } else {
        cfg.mouth.kokoro_command.clone()
    };
    let tasks = required_if(cfg.tasks.enabled);
    let mut wtype = bin("wtype", "wtype", Level::Aviso);
    wtype.note = " (ações de digitar/atalho; instale: sudo pacman -S wtype)";
    let mut ydotool = bin("ydotool", "ydotool", Level::Aviso);
    ydotool.note =
        " (clique/preencher; instale: sudo pacman -S ydotool e configure ydotoold/uinput)";
    let mut tmux = bin("tmux", "tmux", Level::Aviso);
    tmux.note = " (leitura/envio tmux; instale: sudo pacman -S tmux)";
    let mut wl_paste = bin("wl-paste", "wl-paste", Level::Aviso);
    wl_paste.note = " (leitura da seleção primária; instale: sudo pacman -S wl-clipboard)";
    let mut loginctl = bin("loginctl", "loginctl", Level::Aviso);
    loginctl.note = " (tela bloqueada/ociosa; instale: sudo pacman -S systemd)";
    let voice = if cfg.mouth.provider == "kokoro" {
        let mut b = bin("kokoro-tts", &kokoro, Level::Falha);
        b.note = " (voz local Kokoro; instale o adaptador e o kokoro-onnx em ~/.local/share/omasky/kokoro-venv)";
        Some(b)
    } else {
        None
    };
    let mut bins = vec![
        bin("superwhisper", &cfg.ears.binary, Level::Falha),
        bin("bwrap", "bwrap", tasks),
        bin("prlimit", "prlimit", tasks),
        bin("qs", "qs", required_if(cfg.overlay.enabled)),
        bin("grim", "grim", Level::Aviso),
        bin("slurp", "slurp", Level::Aviso),
        bin("tesseract", "tesseract", Level::Aviso),
        bin("hyprctl", "hyprctl", Level::Aviso),
        wtype,
        ydotool,
        tmux,
        wl_paste,
        loginctl,
    ];
    if let Some(b) = voice {
        bins.push(b);
    } else {
        bins.push(bin("edge-tts", &edge, Level::Falha));
    }
    let mut ydotool_found = false;
    for b in &bins {
        if let Some(path) = check_bin(ctx, r, b).await {
            if b.label == "tesseract" {
                check_ocr_langs(ctx, r, &path).await;
            }
            if b.label == "ydotool" {
                ydotool_found = true;
            }
        }
    }
    check_ydotool_env(ctx, r, ydotool_found);
}

fn read_small(path: &Path) -> Option<String> {
    omasky_core::config::read_regular(path, 64 * 1024).ok().flatten()
}

fn current_uid() -> Option<u32> {
    fs::metadata("/proc/self").ok().map(|m| m.uid())
}

fn user_groups() -> (Vec<u32>, Option<String>) {
    let mut gids = Vec::new();
    let mut name = std::env::var("USER").ok();
    if let Some(text) = read_small(Path::new("/proc/self/status")) {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("Gid:") {
                if let Some(g) = rest.split_whitespace().next().and_then(|s| s.parse().ok()) {
                    gids.push(g);
                }
            } else if let Some(rest) = line.strip_prefix("Groups:") {
                for g in rest.split_whitespace().filter_map(|s| s.parse().ok()) {
                    if !gids.contains(&g) {
                        gids.push(g);
                    }
                }
            }
        }
    }
    if name.is_none()
        && let Some(uid) = current_uid()
        && let Some(passwd) = read_small(Path::new("/etc/passwd"))
    {
        for line in passwd.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() > 2 && parts[2].parse::<u32>().ok() == Some(uid) {
                name = Some(parts[0].to_string());
                break;
            }
        }
    }
    (gids, name)
}

fn in_input_group() -> Option<bool> {
    let group = read_small(Path::new("/etc/group"))?;
    let mut input_gid = None;
    for line in group.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() >= 4 && parts[0] == "input" {
            input_gid = parts[2].parse::<u32>().ok();
            break;
        }
    }
    let gid = input_gid?;
    let (gids, name) = user_groups();
    if gids.contains(&gid) {
        return Some(true);
    }
    let Some(name) = name else {
        return Some(false);
    };
    let group = read_small(Path::new("/etc/group"))?;
    for line in group.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() >= 4 && parts[0] == "input" {
            return Some(parts[3].split(',').any(|u| u.trim() == name));
        }
    }
    Some(false)
}

fn uinput_accessible() -> (bool, String) {
    let path = Path::new("/dev/uinput");
    let Ok(meta) = fs::symlink_metadata(path) else {
        return (
            false,
            "ausente; carregue o módulo uinput e crie /etc/udev/rules.d/80-uinput.rules (grupo input)".into(),
        );
    };
    use std::os::unix::fs::MetadataExt;
    let mode = meta.mode() & 0o777;
    let me = current_uid();
    let mut readable = false;
    if me.is_some_and(|u| u == meta.uid()) && mode & 0o200 != 0 {
        readable = true;
    }
    if mode & 0o020 != 0 && in_input_group().unwrap_or(false) {
        readable = true;
    }
    if mode & 0o002 != 0 {
        readable = true;
    }
    if readable {
        (
            true,
            format!("/dev/uinput acessível (modo {mode:03o})"),
        )
    } else {
        (
            false,
            format!(
                "/dev/uinput sem acesso (modo {mode:03o}); adicione o usuário ao grupo input e crie /etc/udev/rules.d/80-uinput.rules"
            ),
        )
    }
}

fn ydotoold_running(ctx: &Ctx) -> Option<PathBuf> {
    let mut candidates = vec![
        PathBuf::from("/tmp/.ydotool_socket"),
        PathBuf::from("/run/ydotoold.sock"),
    ];
    if let Some(run) = &ctx.runtime_dir
        && let Some(parent) = run.parent()
    {
        candidates.push(parent.join("ydotool.sock"));
        candidates.push(parent.join(".ydotool_socket"));
    }
    if let Some(uid) = current_uid() {
        candidates.push(PathBuf::from(format!("/run/user/{uid}/ydotool.sock")));
        candidates.push(PathBuf::from(format!("/run/user/{uid}/.ydotool_socket")));
    }
    candidates.into_iter().find(|p| p.exists())
}

fn check_ydotool_env(ctx: &Ctx, r: &mut Report, ydotool_found: bool) {
    let level = if ydotool_found {
        Level::Aviso
    } else {
        Level::Info
    };
    let (ok, msg) = uinput_accessible();
    if ok {
        r.add(Level::Ok, msg);
    } else {
        r.add(level, format!("ydotool: {msg}"));
    }
    match in_input_group() {
        Some(true) => r.add(Level::Ok, "grupo input: usuário pertence ao grupo"),
        Some(false) => r.add(
            level,
            "grupo input: usuário fora do grupo; correção: sudo usermod -aG input $USER (relogue)",
        ),
        None => r.add(
            Level::NaoVerificado,
            "grupo input: /etc/group sem o grupo input; correção: crie o grupo input e adicione o usuário",
        ),
    }
    if let Some(sock) = ydotoold_running(ctx) {
        r.add(
            Level::Ok,
            format!("ydotoold: socket encontrado em {}", sock.display()),
        );
    } else {
        r.add(
            level,
            "ydotoold: socket não encontrado; correção: systemctl --user enable --now ydotool (ou ydotoold)",
        );
    }
}

// --- permissões -------------------------------------------------------------------------

/// Pastas de dados: dono é o usuário e modo 0700 (pasta) ou 0600 (arquivo). O overlay é código
/// instalado por `plugin install` (0755/0644): basta não ser gravável por outros.
#[derive(Clone, Copy)]
enum Policy {
    Private,
    NotWritable,
}

fn tree_problem(policy: Policy, me: u32, m: &fs::Metadata) -> Option<String> {
    if m.file_type().is_symlink() {
        return Some("é um symlink (não permitido em pasta de dados)".into());
    }
    if m.uid() != me {
        return Some("pertence a outro usuário".into());
    }
    let mode = m.mode() & 0o777;
    match policy {
        Policy::Private => {
            let want = if m.is_dir() { 0o700 } else { 0o600 };
            (mode != want).then(|| format!("modo {mode:03o}, esperado {want:03o}"))
        }
        Policy::NotWritable => {
            (mode & 0o022 != 0).then(|| format!("gravável por grupo ou outros (modo {mode:03o})"))
        }
    }
}

/// Entradas sob `root` sem seguir links, com teto de quantidade e de profundidade.
fn walk(root: &Path) -> (Vec<(PathBuf, fs::Metadata)>, bool) {
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if found.len() >= MAX_TREE_ENTRIES {
                return (found, true);
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() && depth < MAX_TREE_DEPTH {
                stack.push((path.clone(), depth + 1));
            }
            found.push((path, meta));
        }
    }
    (found, false)
}

/// Confere `root` (e, se `recursive`, tudo dentro). Pasta que não existe é ignorada.
fn check_tree(r: &mut Report, me: u32, root: &Path, policy: Policy, recursive: bool) {
    let Ok(root_meta) = fs::symlink_metadata(root) else {
        return;
    };
    let walkable = recursive && root_meta.is_dir();
    let mut items = vec![(root.to_path_buf(), root_meta)];
    let mut truncated = false;
    if walkable {
        let (more, cut) = walk(root);
        items.extend(more);
        truncated = cut;
    }
    let mut clean = true;
    for (path, meta) in &items {
        if let Some(problem) = tree_problem(policy, me, meta) {
            r.add(Level::Falha, format!("{}: {problem}", path.display()));
            clean = false;
        }
    }
    if truncated {
        r.add(
            Level::NaoVerificado,
            format!(
                "{}: mais de {MAX_TREE_ENTRIES} entradas; o resto não foi conferido",
                root.display()
            ),
        );
    }
    if clean {
        let what = match policy {
            Policy::Private => "acesso só do dono",
            Policy::NotWritable => "sem escrita por grupo ou outros",
        };
        r.add(Level::Ok, format!("{}: {what}", root.display()));
    }
}

/// Pasta de configuração: symlink é aviso (dotfiles); gravável por outros ou de outro dono é
/// falha; arquivo legível por outros é aviso.
fn check_config_perms(r: &mut Report, root: &Path, me: Option<u32>) {
    let Ok(root_meta) = fs::symlink_metadata(root) else {
        return;
    };
    let mut items = vec![(root.to_path_buf(), root_meta)];
    let (more, truncated) = walk(root);
    items.extend(more);
    let mut clean = true;
    for (path, meta) in &items {
        let shown = path.display();
        if meta.file_type().is_symlink() {
            r.add(
                Level::Aviso,
                format!("{shown}: é um symlink (comum em dotfiles)"),
            );
            clean = false;
        }
        let Ok(real) = fs::metadata(path) else {
            continue;
        };
        if me.is_some_and(|me| real.uid() != me) {
            r.add(Level::Falha, format!("{shown}: pertence a outro usuário"));
            clean = false;
        }
        let mode = real.mode() & 0o777;
        if mode & 0o022 != 0 {
            r.add(
                Level::Falha,
                format!("{shown}: gravável por grupo ou outros (modo {mode:03o})"),
            );
            clean = false;
        } else if real.is_file() && mode & 0o044 != 0 {
            r.add(
                Level::Aviso,
                format!("{shown}: legível por grupo ou outros (modo {mode:03o})"),
            );
            clean = false;
        }
    }
    if truncated {
        r.add(
            Level::NaoVerificado,
            format!(
                "{}: mais de {MAX_TREE_ENTRIES} entradas; o resto não foi conferido",
                root.display()
            ),
        );
        clean = false;
    }
    if clean {
        r.add(
            Level::Ok,
            format!("{}: configuração protegida", root.display()),
        );
    }
}

/// Raiz de dados ou estado: confere dono e que ninguém além dele escreve nela.
fn check_not_writable(r: &mut Report, dir: &Path, me: Option<u32>) {
    let Ok(m) = fs::metadata(dir) else {
        return;
    };
    if me.is_some_and(|me| m.uid() != me) {
        r.add(
            Level::Falha,
            format!("{}: pertence a outro usuário", dir.display()),
        );
    }
    if m.mode() & 0o022 != 0 {
        r.add(
            Level::Falha,
            format!(
                "{}: gravável por grupo ou outros (modo {:03o})",
                dir.display(),
                m.mode() & 0o777
            ),
        );
    }
}

fn check_permissions(ctx: &Ctx, me: Option<u32>, r: &mut Report) {
    r.section("Permissões");
    check_config_perms(r, &ctx.config_dir, me);
    check_not_writable(r, &ctx.data_dir, me);
    check_not_writable(r, &ctx.state_dir, me);
    let Some(me) = me else {
        r.add(
            Level::NaoVerificado,
            "dono dos arquivos: uid do processo desconhecido",
        );
        return;
    };
    match &ctx.runtime_dir {
        Some(dir) => check_tree(r, me, dir, Policy::Private, false),
        None => r.add(
            Level::Falha,
            "pasta de execução: XDG_RUNTIME_DIR não está definido",
        ),
    }
    check_tree(r, me, &ctx.data_dir.join("notes"), Policy::Private, true);
    check_tree(r, me, &ctx.state_dir.join("tasks"), Policy::Private, true);
    check_tree(
        r,
        me,
        &ctx.data_dir.join("overlay"),
        Policy::NotWritable,
        true,
    );
}

// --- socket e daemon ----------------------------------------------------------------------

/// Confere o socket e devolve o caminho só se for seguro e existir.
fn check_socket(ctx: &Ctx, me: Option<u32>, r: &mut Report) -> Option<PathBuf> {
    let Some(dir) = &ctx.runtime_dir else {
        r.add(
            Level::NaoVerificado,
            "daemon: sem pasta de execução, o socket não pôde ser procurado",
        );
        return None;
    };
    let sock = dir.join("omasky.sock");
    let meta = match fs::symlink_metadata(&sock) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            r.add(
                Level::Aviso,
                "daemon fora do ar: não há socket (inicie com `omasky start`)",
            );
            return None;
        }
        Err(_) => {
            r.add(Level::NaoVerificado, "socket: não foi possível ler");
            return None;
        }
    };
    let shown = sock.display();
    if !meta.file_type().is_socket() {
        r.add(Level::Falha, format!("socket {shown}: não é um socket"));
    } else if me.is_some_and(|me| meta.uid() != me) {
        r.add(
            Level::Falha,
            format!("socket {shown}: pertence a outro usuário"),
        );
    } else if meta.mode() & 0o077 != 0 {
        r.add(
            Level::Falha,
            format!(
                "socket {shown}: acesso de grupo ou outros (modo {:03o})",
                meta.mode() & 0o777
            ),
        );
    } else {
        r.add(Level::Ok, format!("socket {shown}: só do dono"));
        return Some(sock);
    }
    None
}

/// Mensagem do daemon (texto de um processo do mesmo usuário): curta e sem controle.
async fn ask(sock: &Path, req: Request) -> Option<(String, Option<String>)> {
    match tokio::time::timeout(DAEMON_TIMEOUT, client::request(sock, &req)).await {
        Ok(Ok(Response::Ok { state, message })) => Some((format!("{state:?}"), message)),
        _ => None,
    }
}

async fn check_daemon(ctx: &Ctx, me: Option<u32>, r: &mut Report) {
    r.section("Socket e daemon");
    let Some(sock) = check_socket(ctx, me, r) else {
        return;
    };
    let Some((state, _)) = ask(&sock, Request::Status).await else {
        r.add(Level::Aviso, "daemon fora do ar: o socket não responde");
        return;
    };
    r.add(Level::Ok, format!("daemon no ar; estado: {state}"));
    for (req, label) in [
        (Request::GetMode, "modo"),
        (Request::GetOverlay, "overlay"),
        (Request::GetAutonomy, "autonomia"),
    ] {
        match ask(&sock, req).await {
            Some((_, message)) => {
                let msg = message.unwrap_or_else(|| "sem informação".into());
                let prefix = format!("{label}: ");
                let text = if msg.starts_with(&prefix) {
                    msg
                } else {
                    format!("{prefix}{msg}")
                };
                r.add(Level::Info, text);
            }
            None => r.add(
                Level::NaoVerificado,
                format!("{label}: o daemon não respondeu"),
            ),
        }
    }
}

// --- Secret Service -----------------------------------------------------------------------

async fn check_secret_service(ctx: &Ctx, r: &mut Report) {
    r.section("Secret Service");
    match locate("secret-tool", &ctx.path_var) {
        Ok(_) => r.add(
            Level::Ok,
            "secret-tool: encontrado (o doctor não mostra chaves)",
        ),
        Err(e) => r.add(
            Level::Aviso,
            format!("secret-tool: {e} (chaves só por variável de ambiente)"),
        ),
    }
    let busctl = match locate("busctl", &ctx.path_var) {
        Ok(p) => p,
        Err(e) => {
            r.add(
                Level::NaoVerificado,
                format!("busctl: {e}; o Secret Service não pôde ser verificado"),
            );
            return;
        }
    };
    // `busctl --user` precisa achar o barramento da sessão, que o ambiente limpo não tem.
    let mut env = Vec::new();
    if let Some(run) = ctx.runtime_dir.as_deref().and_then(Path::parent) {
        env.push(("XDG_RUNTIME_DIR", run.as_os_str().to_owned()));
    }
    if let Some(addr) = std::env::var_os("DBUS_SESSION_BUS_ADDRESS") {
        env.push(("DBUS_SESSION_BUS_ADDRESS", addr));
    }
    match probe(ctx, &busctl, SECRETS_ARGS, &env, MAX_OUTPUT).await {
        Probe::Done { ok: true, .. } => {
            r.add(
                Level::Ok,
                "Secret Service (org.freedesktop.secrets) respondendo",
            );
        }
        Probe::Done { ok: false, .. } => r.add(
            Level::Aviso,
            "Secret Service não está ativo na sessão (chaves só por variável de ambiente)",
        ),
        _ => r.add(
            Level::NaoVerificado,
            "Secret Service: o busctl não respondeu em 3 s",
        ),
    }
}

// --- providers ----------------------------------------------------------------------------

/// Id, local ou REMOTO, ativo ou desativado e a origem da chave. Nunca o valor nem `base_url`.
async fn check_providers(ctx: &Ctx, providers: Option<&ProvidersFile>, r: &mut Report) {
    r.section("Providers");
    let path = ctx.config_dir.join("providers.toml");
    if let Some(mode) = literal_key_mode_issue(&path) {
        r.add(
            Level::Falha,
            format!(
                "providers.toml: api_key em texto puro e modo {mode:03o} (grupo/outros podem ler); rode chmod 600"
            ),
        );
    }
    let Some(file) = providers else {
        r.add(
            Level::NaoVerificado,
            "providers: providers.toml inválido; a lista não pôde ser montada",
        );
        return;
    };
    if file.providers.is_empty() {
        r.add(Level::Info, "nenhum provider configurado");
    }
    for (id, cfg) in &file.providers {
        let source = key_source(id, cfg).await;
        let key = match source {
            KeySource::Env(var) => format!("variável {var}"),
            KeySource::File => "arquivo providers.toml".to_string(),
            KeySource::Keyring => "Secret Service".to_string(),
            KeySource::Login => "login do plano (claude -p)".to_string(),
            KeySource::None if cfg.api_key_env.is_empty() => "sem chave".to_string(),
            KeySource::None => format!("AUSENTE (defina {})", cfg.api_key_env),
        };
        r.add(
            Level::Info,
            format!(
                "{id}: {}, {}, chave: {key}",
                if cfg.is_local() { "local" } else { "REMOTO" },
                if cfg.enabled { "ativo" } else { "desativado" },
            ),
        );
    }
}

// --- privacidade e teste online -----------------------------------------------------------

fn check_privacy(loaded: &Loaded, r: &mut Report) {
    r.section("Privacidade");
    let providers = loaded.providers.clone().unwrap_or_default();
    let agents = loaded.agents.clone().unwrap_or_default();
    let active = agents
        .agents
        .get(omasky_brain::ORCHESTRATOR)
        .filter(|a| a.enabled)
        .and_then(|a| {
            providers
                .providers
                .get(&a.provider)
                .map(|p| (a.provider.as_str(), !p.is_local()))
        });
    match active {
        Some((id, remote)) => r.add(
            Level::Info,
            format!(
                "provider ativo: {id} ({})",
                if remote { "REMOTO" } else { "local" }
            ),
        ),
        None => r.add(Level::Info, "provider ativo: nenhum agente orchestrator ativo"),
    }
    let kokoro = loaded.cfg.mouth.provider == "kokoro";
    r.add(
        Level::Info,
        format!(
            "voz: {} ({})",
            loaded.cfg.mouth.provider,
            if kokoro { "local" } else { "remota (Edge TTS)" }
        ),
    );
    for notice in privacy::notices(&loaded.cfg, &providers, &agents) {
        r.add(Level::Info, notice);
    }
    // O padrão tenta pt-BR e en; só a lista escolhida pelo usuário merece aviso de ausência.
    let custom = loaded.cfg.folders.allow != Folders::default().allow;
    for root in loaded.cfg.folders.configured_roots(&home()) {
        if custom && !root.is_dir() {
            r.add(
                Level::Aviso,
                format!("pasta permitida inexistente: {}", root.display()),
            );
        }
    }
}

/// Envia o mesmo "ping" de `providers test`. O erro é uma frase fixa: a mensagem de rede
/// pode trazer o endereço.
async fn ping(id: &str, cfg: &ProviderCfg) -> Result<u128, String> {
    let provider = HttpProvider::new(id, cfg)
        .await
        .map_err(|_| "configuração do provider inválida".to_string())?;
    let req = ChatRequest {
        messages: vec![Message::user("Responda apenas: pong")],
        max_tokens: Some(16),
        ..Default::default()
    };
    let started = Instant::now();
    let reply = tokio::time::timeout(
        ONLINE_TIMEOUT,
        provider.chat(&req, &CancellationToken::new()),
    )
    .await
    .map_err(|_| "sem resposta em 15 s".to_string())?;
    match reply {
        Ok(_) => Ok(started.elapsed().as_millis()),
        Err(ProviderError::MissingKey(var)) => Err(format!("falta a chave (defina {var})")),
        Err(ProviderError::NoModel) => Err("sem modelo (defina default_model)".into()),
        Err(ProviderError::Http { status, .. }) => Err(format!("o serviço respondeu {status}")),
        Err(ProviderError::Network(_)) => Err("falha de rede".into()),
        Err(ProviderError::BadResponse(_)) => Err("resposta inesperada".into()),
        Err(_) => Err("erro do provider".into()),
    }
}

/// Só com `--online`. O `claude-cli` nunca é tocado; falha de provider é só aviso.
/// O aviso de cada envio é escrito e descarregado ANTES do `ping`, não junto com o relatório.
async fn check_online(
    providers: Option<&ProvidersFile>,
    r: &mut Report,
    out: &mut impl Write,
    current: &mut &'static str,
) {
    r.section("Teste online");
    let Some(file) = providers else {
        r.add(
            Level::NaoVerificado,
            "providers.toml inválido; nenhum provider foi testado",
        );
        let _ = r.flush(out, current);
        return;
    };
    let active: Vec<_> = file
        .providers
        .iter()
        .filter(|(_, cfg)| cfg.enabled)
        .collect();
    if active.is_empty() {
        r.add(Level::Info, "nenhum provider ativo para testar");
        let _ = r.flush(out, current);
        return;
    }
    for (id, cfg) in active {
        if cfg.protocol == Protocol::ClaudeCli {
            r.add(
                Level::Info,
                format!("{id}: não testado aqui; use omasky providers test {id}"),
            );
            continue;
        }
        let scope = if cfg.is_local() { "local" } else { "REMOTO" };
        r.add(
            Level::Info,
            format!("vai enviar a mensagem \"ping\" a {id} ({scope})"),
        );
        let _ = r.flush(out, current);
        match ping(id, cfg).await {
            Ok(ms) => r.add(Level::Ok, format!("{id}: ok em {ms} ms")),
            Err(why) => r.add(
                Level::Aviso,
                format!("{id}: falhou ({why}); detalhes: omasky providers test {id}"),
            ),
        }
    }
    let _ = r.flush(out, current);
}

// --- atalho -------------------------------------------------------------------------------

/// Teclas em forma comparável: modificadores em ordem alfabética e a tecla em maiúsculas.
fn normalize_keys(keys: &str) -> (Vec<String>, String) {
    let mut parts: Vec<String> = keys
        .split('+')
        .map(|p| p.trim().to_ascii_uppercase())
        .collect();
    let key = parts.pop().unwrap_or_default();
    parts.sort();
    (parts, key)
}

/// Primeiro texto entre aspas de uma linha `o.bind(`, `o.rebind(`, `o.bind_hold(` ou `hl.bind(`.
fn bind_keys(line: &str) -> Option<&str> {
    let args = ["o.bind(", "o.rebind(", "o.bind_hold(", "hl.bind("]
        .iter()
        .find_map(|p| line.trim_start().strip_prefix(p))?
        .trim_start();
    let quote = args.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    args[1..].split_once(quote).map(|(keys, _)| keys)
}

/// Linhas (a partir de 1) de outros binds com as mesmas teclas do atalho do Omasky.
fn conflicting_lines(text: &str, info: &shortcut::Inspect) -> Vec<usize> {
    let wanted = normalize_keys(&info.keys);
    text.lines()
        .enumerate()
        .filter(|(i, line)| {
            *i + 1 != info.line && bind_keys(line).is_some_and(|k| normalize_keys(k) == wanted)
        })
        .map(|(i, _)| i + 1)
        .collect()
}

/// Máscara de modificadores do Hyprland. `Err` leva o nome que não conhecemos.
fn modmask(keys: &str) -> Result<(u64, String), String> {
    let (mods, key) = normalize_keys(keys);
    let mut mask = 0;
    for m in mods {
        mask |= match m.as_str() {
            "SUPER" => 64,
            "ALT" => 8,
            "CTRL" | "CONTROL" => 4,
            "SHIFT" => 1,
            _ => return Err(m),
        };
    }
    Ok((mask, key))
}

/// `hyprctl binds -j` como lista; `Err` com o motivo se não deu para obter.
async fn hyprctl_binds(ctx: &Ctx) -> Result<Vec<serde_json::Value>, String> {
    let hyprctl = locate("hyprctl", &ctx.path_var).map_err(|e| format!("hyprctl: {e}"))?;
    // O hyprctl acha a sessão por estas variáveis, que o ambiente limpo não tem.
    let env = hypr_env(ctx);
    match probe(ctx, &hyprctl, BINDS_ARGS, &env, MAX_BINDS_OUTPUT).await {
        Probe::Done { ok: true, text } => match serde_json::from_str(&text) {
            Ok(serde_json::Value::Array(list)) => Ok(list),
            _ => Err("hyprctl binds -j não devolveu uma lista (sem sessão do Hyprland?)".into()),
        },
        Probe::Timeout => Err("hyprctl binds -j não respondeu em 3 s".into()),
        _ => Err("hyprctl binds -j falhou (sem sessão do Hyprland?)".into()),
    }
}

/// Descrições exatas que o próprio Omasky registra (não esconde qualquer "Omasky: ...").
const OWN_DESCRIPTIONS: [&str; 4] = [
    "Omasky: ouvir/parar",
    "Omasky: ouvir (segurar)",
    "Omasky: parar (soltar)",
    "Omasky: parar (Esc duas vezes)",
];

/// Binds globais de outros programas (fora do submap e que não são os do Omasky).
fn foreign_binds(binds: &[serde_json::Value]) -> impl Iterator<Item = &serde_json::Value> {
    binds.iter().filter(|b| {
        let text = |k: &str| b[k].as_str().unwrap_or("");
        text("submap").is_empty() && !OWN_DESCRIPTIONS.contains(&text("description"))
    })
}

fn check_hyprctl_binds(
    binds: Result<Vec<serde_json::Value>, String>,
    keys: Option<&str>,
    r: &mut Report,
) {
    let binds = match binds {
        Ok(b) => b,
        Err(why) => {
            r.add(
                Level::NaoVerificado,
                format!("{why}; conflitos com o Hyprland não foram verificados"),
            );
            return;
        }
    };
    if let Some(keys) = keys {
        match modmask(keys) {
            Ok((mask, key)) => {
                let clash = foreign_binds(&binds)
                    .filter(|b| {
                        if b["release"].as_bool() == Some(true) {
                            return false;
                        }
                        let ignore_mods = b["ignore_mods"].as_bool() == Some(true);
                        let same_key = b["key"]
                            .as_str()
                            .is_some_and(|k| k.eq_ignore_ascii_case(&key));
                        same_key && (ignore_mods || b["modmask"].as_u64() == Some(mask))
                    })
                    .count();
                if clash > 0 {
                    r.add(
                        Level::Aviso,
                        format!("hyprctl binds -j: {clash} outro(s) bind(s) usam {keys}"),
                    );
                } else {
                    r.add(
                        Level::Ok,
                        format!("hyprctl binds -j: nenhum outro bind usa {keys}"),
                    );
                }
            }
            Err(name) => r.add(
                Level::NaoVerificado,
                format!("modificador {name} desconhecido; conflito com o Hyprland não verificado"),
            ),
        }
    }
    let escapes = foreign_binds(&binds).any(|b| {
        b["release"].as_bool() != Some(true)
            && b["modmask"].as_u64() == Some(0)
            && b["key"]
                .as_str()
                .is_some_and(|k| k.eq_ignore_ascii_case("escape"))
            && b["non_consuming"].as_bool() != Some(true)
    });
    if escapes {
        r.add(Level::Aviso, ESCAPE_STEALS);
    }
}

const ESCAPE_STEALS: &str = "Escape sem modificador consumido por outro bind (hyprctl binds -j): ele rouba o Esc dos aplicativos e impede o Esc duas vezes";

async fn check_shortcut(ctx: &Ctx, r: &mut Report) {
    r.section("Atalho");
    let mut keys: Option<String> = None;
    let text = match shortcut::read_bindings(Some(ctx.bindings_path.clone())) {
        Ok(text) => Some(text),
        Err(e) => {
            r.add(
                Level::Aviso,
                format!("atalho do Omasky não encontrado ({e}); configure com `omasky shortcut set <TECLAS>`"),
            );
            None
        }
    };
    if let Some(text) = text.as_deref() {
        let info = match shortcut::inspect_text(text) {
            Ok(info) => {
                keys = Some(info.keys.clone());
                let mode = match info.mode {
                    shortcut::ShortcutMode::Toggle => "toggle",
                    shortcut::ShortcutMode::Hold => "segurar",
                };
                r.add(Level::Ok, format!("atalho: {} ({mode})", info.keys));
                if info.esc_block {
                    r.add(Level::Ok, "Esc duas vezes: ligado");
                } else {
                    r.add(
                        Level::Info,
                        "Esc duas vezes: desligado (ligue com `omasky shortcut esc on`)",
                    );
                }
                let clashes = conflicting_lines(text, &info);
                for line in &clashes {
                    r.add(
                        Level::Aviso,
                        format!(
                            "bindings.lua: a linha {line} usa as mesmas teclas do atalho do Omasky"
                        ),
                    );
                }
                if clashes.is_empty() {
                    r.add(
                        Level::Ok,
                        "bindings.lua: nenhuma outra linha usa essas teclas",
                    );
                }
                Some(info)
            }
            Err(e) => {
                r.add(
                    Level::Aviso,
                    format!("atalho do Omasky não encontrado ({e}); configure com `omasky shortcut set <TECLAS>`"),
                );
                None
            }
        };
        let plain = info
            .as_ref()
            .map(|i| i.plain_escape_binds.clone())
            .unwrap_or_else(|| shortcut::plain_escape_binds(text));
        for line in &plain {
            let consuming = line
                .checked_sub(1)
                .and_then(|i| text.lines().nth(i))
                .is_some_and(shortcut::line_consumes_escape);
            if consuming {
                r.add(
                    Level::Aviso,
                    format!("bindings.lua: o bind de Escape sem modificador na linha {line} rouba o Esc dos aplicativos e impede o Esc duas vezes"),
                );
            }
        }
    }
    check_hyprctl_binds(hyprctl_binds(ctx).await, keys.as_deref(), r);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    const FAKES: [&str; 15] = [
        "superwhisper",
        "ydotool",
        "qs",
        "grim",
        "slurp",
        "tesseract",
        "bwrap",
        "prlimit",
        "wtype",
        "hyprctl",
        "secret-tool",
        "busctl",
        "tmux",
        "wl-paste",
        "loginctl",
    ];

    fn chmod(p: &Path, mode: u32) {
        fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn mkdir(p: &Path, mode: u32) {
        fs::create_dir_all(p).unwrap();
        chmod(p, mode);
    }

    fn script(p: &Path, body: &str) {
        fs::write(p, body).unwrap();
        chmod(p, 0o755);
    }

    fn write_mode(p: &Path, text: &str, mode: u32) {
        fs::write(p, text).unwrap();
        chmod(p, mode);
    }

    /// Binário falso: registra os argumentos em `logs/<nome>.log` e imprime uma versão.
    fn fake_body(name: &str, logs: &Path) -> String {
        format!(
            "#!/bin/sh\necho \"$@\" >> {log}/{name}.log\n\
             case \"$1\" in --list-langs) printf 'List of languages (3):\\neng\\npor\\nosd\\n';; \
             *) echo '{name} 1.0';; esac\n",
            log = logs.display()
        )
    }

    /// Ambiente isolado em tempdir, saudável por padrão (tudo 0700/0600, binários falsos).
    struct Rig {
        root: TempDir,
        logs: TempDir,
        ctx: Ctx,
    }

    impl Rig {
        fn new() -> Self {
            Self::sem(&[])
        }

        fn sem(skip: &[&str]) -> Self {
            let root = TempDir::new().unwrap();
            let logs = TempDir::new().unwrap();
            let base = root.path();
            let runtime = base.join("run/omasky");
            for d in ["config", "data", "state", "run"] {
                mkdir(&base.join(d), 0o700);
            }
            mkdir(&runtime, 0o700);
            mkdir(&base.join("bin"), 0o755);
            for name in FAKES.iter().filter(|n| !skip.contains(n)) {
                script(&base.join("bin").join(name), &fake_body(name, logs.path()));
            }
            if !skip.contains(&"edge-tts") {
                mkdir(&base.join("data/edge-venv/bin"), 0o755);
                script(
                    &base.join("data/edge-venv/bin/edge-tts"),
                    &fake_body("edge-tts", logs.path()),
                );
            }
            let ctx = Ctx {
                config_dir: base.join("config"),
                data_dir: base.join("data"),
                state_dir: base.join("state"),
                runtime_dir: Some(runtime),
                bindings_path: base.join("hypr/bindings.lua"),
                path_var: base.join("bin").into(),
                hypr_signature: Some("teste".into()),
            };
            Self { root, logs, ctx }
        }

        fn path(&self) -> &Path {
            self.root.path()
        }

        fn config(&self, name: &str, text: &str, mode: u32) {
            write_mode(&self.ctx.config_dir.join(name), text, mode);
        }

        fn log(&self, name: &str) -> Option<String> {
            fs::read_to_string(self.logs.path().join(format!("{name}.log"))).ok()
        }

        async fn run(&self) -> (String, ExitCode) {
            let mut buf = Vec::new();
            let code = run(&self.ctx, Options::default(), &mut buf).await;
            (String::from_utf8(buf).unwrap(), code)
        }
    }

    fn exit_is(code: ExitCode, n: u8) -> bool {
        format!("{code:?}") == format!("{:?}", ExitCode::from(n))
    }

    /// Há uma linha que começa com `label` e contém `needle`.
    fn has(out: &str, label: &str, needle: &str) -> bool {
        out.lines()
            .any(|l| l.starts_with(label) && l.contains(needle))
    }

    /// Nomes, modos e conteúdo (ou alvo do link) de tudo sob `dir`.
    fn snapshot(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(&d).unwrap() {
                let p = e.unwrap().path();
                let meta = fs::symlink_metadata(&p).unwrap();
                let rel = p.strip_prefix(dir).unwrap().display().to_string();
                let mode = meta.permissions().mode();
                if meta.is_dir() {
                    out.push(format!("d {rel} {mode:o}"));
                    stack.push(p);
                } else if meta.is_symlink() {
                    out.push(format!("l {rel} {:?}", fs::read_link(&p).unwrap()));
                } else if meta.is_file() {
                    out.push(format!("f {rel} {mode:o} {:?}", fs::read(&p).unwrap()));
                } else {
                    out.push(format!("o {rel} {mode:o}"));
                }
            }
        }
        out.sort();
        out
    }

    #[tokio::test]
    async fn doctor_nao_cria_nem_altera_nada() {
        let rig = Rig::new();
        rig.config("config.toml", "[tasks]\nenabled = true\n", 0o600);
        mkdir(&rig.ctx.data_dir.join("notes"), 0o700);
        write_mode(&rig.ctx.data_dir.join("notes/a.md"), "nota", 0o600);
        let antes = snapshot(rig.path());
        let (out, _) = rig.run().await;
        assert!(!out.is_empty());
        assert_eq!(snapshot(rig.path()), antes);
    }

    #[test]
    fn fonte_do_doctor_sem_chamadas_de_escrita() {
        let src = include_str!("doctor.rs");
        let prod = src.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        for proibido in [
            "create_dir",
            "set_permissions",
            "fs::write",
            "fs::read_to_string",
            "File::create",
            "remove_",
            "rename",
            "OpenOptions",
            "set_len",
        ] {
            assert!(!prod.contains(proibido), "fonte contém `{proibido}`");
        }
    }

    #[test]
    fn doctor_le_tomls_uma_vez_sem_chamar_load() {
        let src = include_str!("doctor.rs");
        let prod = src.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        for proibido in ["Config::load", "ProvidersFile::load", "AgentsFile::load"] {
            assert!(
                !prod.contains(proibido),
                "doctor relê TOML por `{proibido}`"
            );
        }
        for usado in ["Config::parse", "ProvidersFile::parse", "AgentsFile::parse"] {
            assert!(prod.contains(usado), "doctor deveria usar `{usado}`");
        }
    }

    #[tokio::test]
    async fn dados_inseguros_sao_falha_critica() {
        // sanidade: o ambiente base não tem falha
        let (out, code) = Rig::new().run().await;
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));

        let rig = Rig::new();
        mkdir(&rig.ctx.data_dir.join("notes"), 0o755);
        let (out, code) = rig.run().await;
        assert!(has(&out, "[FALHA]", "notes"), "{out}");
        assert!(exit_is(code, 1));

        let rig = Rig::new();
        mkdir(&rig.ctx.data_dir.join("notes"), 0o700);
        write_mode(&rig.ctx.data_dir.join("notes/a.md"), "x", 0o644);
        let (out, code) = rig.run().await;
        assert!(has(&out, "[FALHA]", "a.md"), "{out}");
        assert!(exit_is(code, 1));

        let rig = Rig::new();
        chmod(rig.ctx.runtime_dir.as_ref().unwrap(), 0o750);
        let (out, code) = rig.run().await;
        assert!(has(&out, "[FALHA]", "omasky"), "{out}");
        assert!(exit_is(code, 1));
    }

    #[tokio::test]
    async fn config_legivel_e_aviso_e_gravavel_e_falha() {
        let rig = Rig::new();
        rig.config("config.toml", "", 0o644);
        let (out, code) = rig.run().await;
        assert!(has(&out, "[aviso]", "config.toml"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));

        for mode in [0o666, 0o664] {
            let rig = Rig::new();
            rig.config("config.toml", "", mode);
            let (out, code) = rig.run().await;
            assert!(has(&out, "[FALHA]", "config.toml"), "{mode:o}: {out}");
            assert!(exit_is(code, 1));
        }
    }

    #[tokio::test]
    async fn symlink_em_dados_falha_e_em_config_avisa() {
        let rig = Rig::new();
        let real = rig.path().join("real_notes");
        mkdir(&real, 0o700);
        symlink(&real, rig.ctx.data_dir.join("notes")).unwrap();
        let (out, code) = rig.run().await;
        assert!(has(&out, "[FALHA]", "notes"), "{out}");
        assert!(exit_is(code, 1));

        let rig = Rig::new();
        let real = rig.path().join("real.toml");
        write_mode(&real, "", 0o600);
        symlink(&real, rig.ctx.config_dir.join("config.toml")).unwrap();
        let (out, code) = rig.run().await;
        assert!(has(&out, "[aviso]", "config.toml"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));
    }

    #[tokio::test]
    async fn binario_ausente_e_critico_so_com_a_funcao_ligada() {
        let rig = Rig::sem(&["bwrap"]);
        rig.config("config.toml", "[tasks]\nenabled = true\n", 0o600);
        let (out, code) = rig.run().await;
        assert!(has(&out, "[FALHA]", "bwrap"), "{out}");
        assert!(exit_is(code, 1));

        let (out, code) = Rig::sem(&["bwrap"]).run().await;
        assert!(has(&out, "[aviso]", "bwrap"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));

        let rig = Rig::sem(&["qs"]);
        rig.config("config.toml", "[overlay]\nenabled = true\n", 0o600);
        let (out, code) = rig.run().await;
        assert!(has(&out, "[FALHA]", "qs"), "{out}");
        assert!(exit_is(code, 1));

        let (out, code) = Rig::sem(&["qs"]).run().await;
        assert!(has(&out, "[aviso]", "qs"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));

        for ausente in ["superwhisper", "edge-tts"] {
            let (out, code) = Rig::sem(&[ausente]).run().await;
            assert!(has(&out, "[FALHA]", ausente), "{out}");
            assert!(exit_is(code, 1));
        }
    }

    #[tokio::test]
    async fn versao_so_por_argv_fixo_com_timeout() {
        let rig = Rig::new();
        script(
            &rig.path().join("bin/qs"),
            "#!/bin/sh\nexec /usr/bin/sleep 6\n",
        );
        let inicio = Instant::now();
        let (out, _) = rig.run().await;
        assert!(inicio.elapsed() < Duration::from_secs(4), "lento demais");
        assert!(has(&out, "[não verificado]", "qs"), "{out}");

        assert!(!VERSION_ARGS.is_empty());
        for (nome, args) in VERSION_ARGS.iter().filter(|(n, _)| *n != "qs") {
            let log = rig.log(nome).unwrap_or_else(|| panic!("{nome} não rodou"));
            let esperado = args.join(" ");
            for linha in log.lines() {
                let extra = (*nome == "tesseract" && linha == "--list-langs")
                    || (*nome == "busctl" && linha == "--user status org.freedesktop.secrets")
                    || (*nome == "hyprctl" && linha == "binds -j");
                assert!(
                    linha == esperado || extra,
                    "{nome}: argv inesperado `{linha}`"
                );
            }
            assert!(
                log.lines().any(|l| l == esperado),
                "{nome}: sem `{esperado}`"
            );
        }
        // sem flag de versão confirmada: só presença, nunca executado
        for nome in [
            "grim",
            "slurp",
            "wtype",
            "superwhisper",
            "secret-tool",
            "tmux",
            "wl-paste",
            "loginctl",
            "ydotool",
        ] {
            assert!(rig.log(nome).is_none(), "{nome} não deveria rodar");
        }
    }

    #[tokio::test]
    async fn versao_do_hyprctl_usa_o_ambiente_da_sessao() {
        let mut rig = Rig::new();
        script(
            &rig.path().join("bin/hyprctl"),
            "#!/bin/sh\ncase \"$1\" in \
             version) if [ -z \"$HYPRLAND_INSTANCE_SIGNATURE\" ]; then exit 1; fi; \
             echo 'Hyprland 0.57.2';; \
             *) echo '[]';; esac\n",
        );
        let (out, code) = rig.run().await;
        assert!(has(&out, "[ok]", "Hyprland 0.57.2"), "{out}");
        assert!(exit_is(code, 0));

        rig.ctx.hypr_signature = None;
        let (out, code) = rig.run().await;
        assert!(has(&out, "[não verificado]", "hyprctl"), "{out}");
        assert!(exit_is(code, 0));
    }

    #[tokio::test]
    async fn agents_toml_e_validado_contra_providers() {
        let rig = Rig::new();
        rig.config(
            "agents.toml",
            "[agents.orchestrator]\nprovider = \"nao_existe\"\nmodel = \"m\"\n",
            0o600,
        );
        let (out, code) = rig.run().await;
        assert!(has(&out, "[FALHA]", "agents.toml"), "{out}");
        assert!(out.contains("nao_existe"), "{out}");
        assert!(exit_is(code, 1));

        let rig = Rig::new();
        rig.config(
            "providers.toml",
            "[providers.loc]\nname = \"L\"\nprotocol = \"openai-chat\"\n\
             base_url = \"http://127.0.0.1:1/v1\"\napi_key_env = \"CARGO_MANIFEST_DIR\"\n\
             default_model = \"m\"\n",
            0o600,
        );
        rig.config(
            "agents.toml",
            "[agents.orchestrator]\nprovider = \"loc\"\nmodel = \"m\"\n",
            0o600,
        );
        let (out, code) = rig.run().await;
        assert!(has(&out, "[ok]", "agents.toml: válido"), "{out}");
        assert!(exit_is(code, 0));
    }

    #[tokio::test]
    async fn secret_tool_encontrado_diz_que_nao_mostra_chaves() {
        let (out, _) = Rig::new().run().await;
        assert!(has(&out, "[ok]", "não mostra chaves"), "{out}");
        assert!(!out.contains("nunca lê"), "{out}");
    }

    #[tokio::test]
    async fn tesseract_sem_idioma_por_ou_eng_avisa() {
        let rig = Rig::new();
        script(
            &rig.path().join("bin/tesseract"),
            "#!/bin/sh\ncase \"$1\" in --list-langs) printf 'List:\\neng\\nosd\\n';; \
             *) echo 'tesseract 5';; esac\n",
        );
        let (out, code) = rig.run().await;
        assert!(has(&out, "[aviso]", "por"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));

        let (out, _) = Rig::new().run().await;
        assert!(!has(&out, "[aviso]", "idioma"), "{out}");
    }

    #[tokio::test]
    async fn config_invalida_e_critica_e_o_resto_continua() {
        let rig = Rig::new();
        rig.config("config.toml", "[modes.notes]\nenabled = true\n", 0o600);
        let (out, code) = rig.run().await;
        assert!(has(&out, "[FALHA]", "config.toml"), "{out}");
        assert!(exit_is(code, 1));
        for secao in [
            "Binários",
            "Permissões",
            "Socket",
            "Secret Service",
            "Providers",
        ] {
            assert!(out.contains(secao), "falta a seção {secao}: {out}");
        }
    }

    #[tokio::test]
    async fn socket_inseguro_e_critico_daemon_fora_e_aviso() {
        let rig = Rig::new();
        let sock = rig.ctx.runtime_dir.as_ref().unwrap().join("omasky.sock");
        let _listener = UnixListener::bind(&sock).unwrap();
        chmod(&sock, 0o666);
        let (out, code) = rig.run().await;
        assert!(has(&out, "[FALHA]", "socket"), "{out}");
        assert!(exit_is(code, 1));

        let rig = Rig::new();
        let sock = rig.ctx.runtime_dir.as_ref().unwrap().join("omasky.sock");
        write_mode(&sock, "", 0o600);
        let (out, code) = rig.run().await;
        assert!(has(&out, "[FALHA]", "socket"), "{out}");
        assert!(exit_is(code, 1));

        let (out, code) = Rig::new().run().await;
        assert!(has(&out, "[aviso]", "daemon"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));
    }

    #[tokio::test]
    async fn secret_service_indisponivel_e_aviso_nao_verificado() {
        let (out, code) = Rig::sem(&["busctl"]).run().await;
        assert!(has(&out, "[não verificado]", "busctl"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));

        let (out, code) = Rig::sem(&["secret-tool"]).run().await;
        assert!(has(&out, "[aviso]", "secret-tool"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));
    }

    #[tokio::test]
    async fn binarios_de_tmux_selecao_e_sessao_sao_avisos() {
        for ausente in ["tmux", "wl-paste", "loginctl"] {
            let (out, code) = Rig::sem(&[ausente]).run().await;
            assert!(has(&out, "[aviso]", ausente), "{out}");
            assert!(!out.contains("[FALHA]"), "{out}");
            assert!(exit_is(code, 0));
        }
    }

    #[tokio::test]
    async fn providers_sem_valor_da_chave_nem_base_url() {
        // a variável já existe em todo `cargo test`; o valor é o caminho do projeto
        let segredo = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        let rig = Rig::new();
        rig.config(
            "providers.toml",
            "[providers.loc]\nname = \"L\"\nprotocol = \"openai-chat\"\n\
             base_url = \"http://localhost:9/v1\"\napi_key_env = \"CARGO_MANIFEST_DIR\"\n\
             default_model = \"m\"\n\
             [providers.rem]\nname = \"R\"\nprotocol = \"openai-chat\"\n\
             base_url = \"https://api.exemplo.test/v1\"\nenabled = false\n\
             [providers.cli]\nname = \"C\"\nprotocol = \"claude-cli\"\n",
            0o600,
        );
        let (out, code) = rig.run().await;
        assert!(has(&out, "[info]", "loc"), "{out}");
        assert!(out.contains("local") && out.contains("REMOTO"), "{out}");
        assert!(out.contains("desativado") && out.contains("ativo"), "{out}");
        assert!(out.contains("CARGO_MANIFEST_DIR"), "{out}");
        assert!(out.contains("login"), "{out}");
        for proibido in [segredo.as_str(), "localhost", "exemplo.test", "9/v1"] {
            assert!(!out.contains(proibido), "vazou `{proibido}`: {out}");
        }
        assert!(exit_is(code, 0));

        let rig = Rig::new();
        rig.config(
            "providers.toml",
            "[providers.x]\nname = \"X\"\nprotocol = \"openai-chat\"\n\
             base_url = \"http://u:senha@h/v1\"\n",
            0o600,
        );
        let (out, code) = rig.run().await;
        assert!(has(&out, "[FALHA]", "providers.toml"), "{out}");
        assert!(!out.contains("u:senha") && !out.contains("@h"), "{out}");
        assert!(exit_is(code, 1));
    }

    #[tokio::test]
    async fn doctor_marca_falha_com_api_key_e_modo_inseguro() {
        let rig = Rig::new();
        rig.config(
            "providers.toml",
            "[providers.remoto]\nname = \"R\"\nprotocol = \"openai-chat\"\n\
             base_url = \"https://api.exemplo.test/v1\"\n\
             api_key = \"SEGREDO-XYZ\"\ndefault_model = \"m\"\n",
            0o644,
        );
        let (out, code) = rig.run().await;
        assert!(
            out.lines()
                .any(|l| l.starts_with("[FALHA]") && l.contains("chmod 600")),
            "{out}"
        );
        assert!(!out.contains("SEGREDO-XYZ"), "vazou a chave: {out}");
        assert!(exit_is(code, 1), "{out}");
    }

    #[tokio::test]
    async fn doctor_e_load_concordam_em_symlink_e_modo() {
        use omasky_brain::providers::ProvidersFile;

        // symlink para arquivo regular do mesmo dono com api_key e 0600: ambos aceitam
        let rig = Rig::new();
        let real = rig.path().join("real-providers.toml");
        write_mode(
            &real,
            "[providers.remoto]\nname = \"R\"\nprotocol = \"openai-chat\"\n\
             base_url = \"https://api.exemplo.test/v1\"\n\
             api_key = \"SEGREDO-XYZ\"\ndefault_model = \"m\"\n",
            0o600,
        );
        let link = rig.ctx.config_dir.join("providers.toml");
        symlink(&real, &link).unwrap();
        assert!(ProvidersFile::load(&link).is_ok());
        let (out, code) = rig.run().await;
        assert!(
            !out.lines()
                .any(|l| l.starts_with("[FALHA]") && l.contains("providers.toml")),
            "{out}"
        );
        assert!(!out.contains("SEGREDO-XYZ"), "vazou: {out}");
        assert!(exit_is(code, 0), "{out}");

        // symlink para FIFO: ambos recusam sem travar
        let rig = Rig::new();
        let fifo = rig.path().join("fifo.toml");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .expect("mkfifo")
                .success()
        );
        let link = rig.ctx.config_dir.join("providers.toml");
        symlink(&fifo, &link).unwrap();
        assert!(ProvidersFile::load(&link).is_err());
        let (out, code) = rig.run().await;
        assert!(has(&out, "[FALHA]", "providers.toml"), "{out}");
        assert!(exit_is(code, 1), "{out}");

        // arquivo 0644 com api_key: ambos recusam
        let rig = Rig::new();
        rig.config(
            "providers.toml",
            "[providers.remoto]\nname = \"R\"\nprotocol = \"openai-chat\"\n\
             base_url = \"https://api.exemplo.test/v1\"\n\
             api_key = \"SEGREDO-XYZ\"\ndefault_model = \"m\"\n",
            0o644,
        );
        assert!(ProvidersFile::load(&rig.ctx.config_dir.join("providers.toml")).is_err());
        let (out, code) = rig.run().await;
        assert!(
            out.lines()
                .any(|l| l.starts_with("[FALHA]") && l.contains("chmod 600")),
            "{out}"
        );
        assert!(!out.contains("SEGREDO-XYZ"), "vazou: {out}");
        assert!(exit_is(code, 1), "{out}");
    }

    #[tokio::test]
    async fn exit_code_0_com_avisos_e_1_com_critico() {
        let check = |level| Check {
            section: "s",
            level,
            text: "t".into(),
        };
        let sem_falha = [
            check(Level::Ok),
            check(Level::Aviso),
            check(Level::Info),
            check(Level::NaoVerificado),
        ];
        assert!(exit_is(exit_code(&sem_falha), 0));
        assert!(exit_is(exit_code(&[]), 0));
        let com_falha = [check(Level::Aviso), check(Level::Falha)];
        assert!(exit_is(exit_code(&com_falha), 1));

        // ponta a ponta: daemon fora (aviso) sai 0; config inválida sai 1
        let (out, code) = Rig::new().run().await;
        assert!(out.contains("[aviso]") && !out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));
        let rig = Rig::new();
        rig.config("config.toml", "[modes.notes]\nenabled = true\n", 0o600);
        let (_, code) = rig.run().await;
        assert!(exit_is(code, 1));
    }

    // --- tarefa 4: privacidade e --online -------------------------------------------------

    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PONG: &str = r#"{"model":"m","choices":[{"message":{"content":"pong"}}]}"#;

    /// Servidor HTTP falso em 127.0.0.1: conta as conexões e sempre responde `PONG`.
    fn fake_provider() -> (u16, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        std::thread::spawn(move || {
            while let Ok((mut s, _)) = listener.accept() {
                seen.fetch_add(1, Ordering::SeqCst);
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_lowercase();
                    if let Some(i) = text.find("\r\n\r\n") {
                        let len = text[..i]
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buf.len() >= i + 4 + len {
                            break;
                        }
                    }
                }
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{PONG}",
                    PONG.len()
                );
            }
        });
        (port, count)
    }

    fn providers_toml(port: u16) -> String {
        format!(
            "[providers.loc]\nname = \"L\"\nprotocol = \"openai-chat\"\n\
             base_url = \"http://127.0.0.1:{port}/v1\"\napi_key_env = \"CARGO_MANIFEST_DIR\"\n\
             default_model = \"m\"\n\
             [providers.off]\nname = \"O\"\nprotocol = \"openai-chat\"\n\
             base_url = \"http://127.0.0.1:{port}/v1\"\ndefault_model = \"m\"\nenabled = false\n"
        )
    }

    impl Rig {
        async fn run_online(&self) -> (String, ExitCode) {
            let mut buf = Vec::new();
            let code = run(&self.ctx, Options { online: true }, &mut buf).await;
            (String::from_utf8(buf).unwrap(), code)
        }
    }

    #[tokio::test]
    async fn online_testa_provider_ativo_sem_segredo() {
        let segredo = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        let (port, count) = fake_provider();
        let rig = Rig::new();
        rig.config("providers.toml", &providers_toml(port), 0o600);
        let (out, code) = rig.run_online().await;
        assert!(
            has(
                &out,
                "[info]",
                "vai enviar a mensagem \"ping\" a loc (local)"
            ),
            "{out}"
        );
        assert!(has(&out, "[ok]", "ok em"), "{out}");
        assert_eq!(count.load(Ordering::SeqCst), 1, "{out}");
        assert!(
            !out.contains("vai enviar a mensagem \"ping\" a off"),
            "{out}"
        );
        for proibido in [segredo.as_str(), "127.0.0.1", "/v1"] {
            assert!(!out.contains(proibido), "vazou `{proibido}`: {out}");
        }
        assert!(exit_is(code, 0));
    }

    struct SharedOut(Arc<std::sync::Mutex<String>>);

    impl std::io::Write for SharedOut {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().push_str(&String::from_utf8_lossy(b));
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn online_avisa_antes_de_enviar() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let out = Arc::new(std::sync::Mutex::new(String::new()));
        let seen = out.clone();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let at_connect = seen.lock().unwrap().clone();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_lowercase();
                if let Some(i) = text.find("\r\n\r\n") {
                    let len = text[..i]
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if buf.len() >= i + 4 + len {
                        break;
                    }
                }
            }
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{PONG}",
                PONG.len()
            );
            at_connect
        });
        let rig = Rig::new();
        rig.config("providers.toml", &providers_toml(port), 0o600);
        let mut writer = SharedOut(out.clone());
        let code = run(&rig.ctx, Options { online: true }, &mut writer).await;
        let at_connect = server.join().unwrap();
        assert!(
            at_connect.contains("vai enviar a mensagem \"ping\" a loc (local)"),
            "aviso não saiu antes do envio: {at_connect:?}"
        );
        let final_out = out.lock().unwrap().clone();
        assert!(has(&final_out, "[ok]", "ok em"), "{final_out}");
        assert!(exit_is(code, 0));
    }

    #[tokio::test]
    async fn online_nao_testa_claude_cli() {
        let rig = Rig::new();
        script(
            &rig.path().join("bin/claude"),
            &fake_body("claude", rig.logs.path()),
        );
        rig.config(
            "providers.toml",
            "[providers.cli]\nname = \"C\"\nprotocol = \"claude-cli\"\n",
            0o600,
        );
        let (out, code) = rig.run_online().await;
        assert!(has(&out, "[info]", "não testado"), "{out}");
        assert!(out.contains("omasky providers test cli"), "{out}");
        assert!(!out.contains("vai enviar"), "{out}");
        assert!(rig.log("claude").is_none(), "o claude foi executado");
        assert!(exit_is(code, 0));
    }

    #[tokio::test]
    async fn sem_online_nao_abre_conexao() {
        let (port, count) = fake_provider();
        let rig = Rig::new();
        rig.config("providers.toml", &providers_toml(port), 0o600);
        let (out, code) = rig.run().await;
        assert!(!out.contains("ping"), "{out}");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(count.load(Ordering::SeqCst), 0, "{out}");
        assert!(exit_is(code, 0));
    }

    #[tokio::test]
    async fn online_com_falha_e_aviso_nao_critico() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let rig = Rig::new();
        rig.config("providers.toml", &providers_toml(port), 0o600);
        let (out, code) = rig.run_online().await;
        assert!(has(&out, "[aviso]", "loc"), "{out}");
        assert!(has(&out, "[aviso]", "falhou"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(!out.contains("127.0.0.1"), "vazou o endereço: {out}");
        assert!(exit_is(code, 0));
    }

    #[tokio::test]
    async fn privacidade_lista_os_avisos_da_config_atual() {
        let rig = Rig::new();
        rig.config("config.toml", "[overlay]\nenabled = true\n", 0o600);
        let (out, _) = rig.run().await;
        assert!(out.contains("== Privacidade =="), "{out}");
        assert!(has(&out, "[info]", "Edge TTS"), "{out}");
        assert!(has(&out, "[info]", "overlay"), "{out}");
    }

    // --- tarefa 6: atalho e conflitos -----------------------------------------------------

    const TOGGLE: &str = r#"o.bind("SUPER + ALT + V", "Omasky: ouvir/parar", "/x/omasky toggle")"#;
    const HOLD: &str = r#"o.bind_hold("SUPER + ALT + V", "Omasky: ouvir (segurar)", "/x/omasky listen", "Omasky: parar (soltar)", "/x/omasky release")"#;

    impl Rig {
        fn bindings(&self, text: &str) {
            let p = &self.ctx.bindings_path;
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }

        /// `hyprctl` falso: `version` imprime uma versão e `binds -j` o JSON dado.
        fn hyprctl_binds(&self, json: &str) {
            let data = self.path().join("binds.json");
            fs::write(&data, json).unwrap();
            script(
                &self.path().join("bin/hyprctl"),
                &format!(
                    "#!/bin/sh\ncase \"$1\" in version) echo 'hyprctl 1.0';; \
                     binds) /usr/bin/cat {};; esac\n",
                    data.display()
                ),
            );
        }
    }

    #[tokio::test]
    async fn atalho_toggle_ou_hold_aparece_com_as_teclas() {
        let rig = Rig::new();
        rig.bindings(&format!("-- topo\n{TOGGLE}\n"));
        let (out, code) = rig.run().await;
        assert!(out.contains("== Atalho =="), "{out}");
        assert!(has(&out, "[ok]", "SUPER + ALT + V"), "{out}");
        assert!(has(&out, "[ok]", "toggle"), "{out}");
        assert!(!out.contains("segurar"), "{out}");
        assert!(has(&out, "[info]", "Esc duas vezes: desligado"), "{out}");
        assert!(exit_is(code, 0));

        let rig = Rig::new();
        let bloco = crate::shortcut::esc_block("/x/omasky");
        rig.bindings(&format!("{HOLD}\n{bloco}"));
        let (out, code) = rig.run().await;
        assert!(has(&out, "[ok]", "SUPER + ALT + V"), "{out}");
        assert!(has(&out, "[ok]", "segurar"), "{out}");
        assert!(has(&out, "[ok]", "Esc duas vezes: ligado"), "{out}");
        assert!(!out.contains("[aviso] Escape"), "{out}");
        assert!(exit_is(code, 0));
    }

    #[tokio::test]
    async fn atalho_ausente_e_aviso() {
        let rig = Rig::new();
        let (out, code) = rig.run().await;
        assert!(has(&out, "[aviso]", "omasky shortcut"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));

        let rig = Rig::new();
        rig.bindings("o.bind(\"SUPER + A\", \"Outro\", \"foo\")\n");
        let (out, code) = rig.run().await;
        assert!(has(&out, "[aviso]", "omasky shortcut"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));

        // sem a linha do Omasky, o Esc roubado no arquivo e no hyprctl ainda é avisado
        let rig = Rig::new();
        rig.bindings("o.bind(\"ESCAPE\", \"Fechar\", \"foo\")\n");
        rig.hyprctl_binds(
            r#"[{"modmask":0,"key":"Escape","non_consuming":false,"description":"x"}]"#,
        );
        let (out, _) = rig.run().await;
        assert!(has(&out, "[aviso]", "linha 1"), "{out}");
        assert!(out.matches("[aviso]").count() >= 2, "{out}");
        assert!(out.contains("Escape sem modificador consumido"), "{out}");
    }

    #[tokio::test]
    async fn conflito_no_bindings_e_aviso_com_numero_de_linha() {
        let rig = Rig::new();
        rig.bindings(&format!(
            "-- topo\n{TOGGLE}\n\
             o.bind(\"SUPER + ALT + V\", \"Outro\", \"SEGREDO_CMD\")\n\
             hl.bind(\"alt+super+v\", function() end)\n\
             -- o.bind(\"SUPER + ALT + V\", \"Comentado\", \"SEGREDO_CMD\")\n\
             o.bind(\"SUPER + ALT + B\", \"Livre\", \"SEGREDO_CMD\")\n"
        ));
        let (out, code) = rig.run().await;
        assert!(has(&out, "[aviso]", "linha 3"), "{out}");
        assert!(has(&out, "[aviso]", "linha 4"), "{out}");
        assert!(!out.contains("linha 2"), "{out}");
        assert!(!out.contains("linha 5"), "{out}");
        assert!(!out.contains("linha 6"), "{out}");
        assert!(!out.contains("SEGREDO_CMD"), "vazou o conteúdo: {out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));

        // mesma tecla chamando o mesmo executável do Omasky ainda é outro bind
        let rig = Rig::new();
        rig.bindings(&format!(
            "{TOGGLE}\no.bind(\"SUPER + ALT + V\", \"Outro\", \"/x/omasky toggle\")\n"
        ));
        let (out, _) = rig.run().await;
        assert!(has(&out, "[aviso]", "linha 2"), "{out}");
    }

    #[tokio::test]
    async fn conflito_no_hyprctl_binds_e_aviso() {
        let rig = Rig::new();
        rig.bindings(&format!("{TOGGLE}\n"));
        rig.hyprctl_binds(
            r#"[{"modmask":64,"key":"A","description":"x"},
                {"modmask":72,"key":"v","description":"Omasky: ouvir/parar"},
                {"modmask":72,"key":"V","description":"SEGREDO_DESC","non_consuming":false}]"#,
        );
        let (out, code) = rig.run().await;
        assert!(has(&out, "[aviso]", "hyprctl binds"), "{out}");
        assert!(!out.contains("SEGREDO_DESC"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));

        // só o bind do próprio Omasky e outras teclas: sem conflito
        let rig = Rig::new();
        rig.bindings(&format!("{TOGGLE}\n"));
        rig.hyprctl_binds(
            r#"[{"modmask":72,"key":"v","description":"Omasky: ouvir/parar"},
                {"modmask":64,"key":"V","description":"outras teclas"}]"#,
        );
        let (out, _) = rig.run().await;
        assert!(!has(&out, "[aviso]", "hyprctl binds"), "{out}");
        assert!(has(&out, "[ok]", "hyprctl binds"), "{out}");

        // bind release com as mesmas teclas não dispara o atalho no aperto
        let rig = Rig::new();
        rig.bindings(&format!("{TOGGLE}\n"));
        rig.hyprctl_binds(
            r#"[{"modmask":72,"key":"V","release":true,"description":"outro"},
                {"modmask":64,"key":"A","description":"outra tecla"}]"#,
        );
        let (out, _) = rig.run().await;
        assert!(has(&out, "[ok]", "hyprctl binds"), "{out}");

        // descrição "Omasky:" de outro bind não é escondida
        let rig = Rig::new();
        rig.bindings(&format!("{TOGGLE}\n"));
        rig.hyprctl_binds(
            r#"[{"modmask":72,"key":"V","description":"Omasky: outra coisa","non_consuming":false},
                {"modmask":64,"key":"A","description":"outra tecla"}]"#,
        );
        let (out, _) = rig.run().await;
        assert!(has(&out, "[aviso]", "hyprctl binds"), "{out}");

        // ignore_mods casa a tecla mesmo com outro modmask
        let rig = Rig::new();
        rig.bindings(&format!("{TOGGLE}\n"));
        rig.hyprctl_binds(
            r#"[{"modmask":64,"key":"V","ignore_mods":true,"description":"outro"},
                {"modmask":64,"key":"A","description":"outra tecla"}]"#,
        );
        let (out, _) = rig.run().await;
        assert!(has(&out, "[aviso]", "hyprctl binds"), "{out}");
    }

    #[tokio::test]
    async fn escape_consumindo_e_aviso_de_roubo() {
        let rig = Rig::new();
        rig.bindings(&format!(
            "{TOGGLE}\no.bind(\"ESCAPE\", \"Fechar\", \"SEGREDO_CMD\")\n\
             o.bind(\"SUPER + ESCAPE\", \"Menu\", \"foo\")\n"
        ));
        let (out, code) = rig.run().await;
        assert!(has(&out, "[aviso]", "Escape"), "{out}");
        assert!(has(&out, "[aviso]", "linha 2"), "{out}");
        assert!(!out.contains("linha 3"), "{out}");
        assert!(!out.contains("SEGREDO_CMD"), "{out}");
        assert!(exit_is(code, 0));

        // não consumindo na própria linha: sem aviso
        let rig = Rig::new();
        rig.bindings(&format!(
            "{TOGGLE}\no.bind(\"ESCAPE\", \"Obs\", \"foo\", {{ non_consuming = true }})\n"
        ));
        let (out, _) = rig.run().await;
        assert!(!has(&out, "[aviso]", "Escape"), "{out}");

        // non_consuming = false e comentário não são non_consuming
        for line in [
            r#"o.bind("ESCAPE", "Fechar", "foo", { non_consuming = false })"#,
            r#"o.bind("ESCAPE", "Fechar", "foo") -- non_consuming = true"#,
        ] {
            let rig = Rig::new();
            rig.bindings(&format!("{TOGGLE}\n{line}\n"));
            let (out, _) = rig.run().await;
            assert!(has(&out, "[aviso]", "Escape"), "{line}: {out}");
        }

        // bind_hold de Escape sem modificador também rouba o Esc
        let rig = Rig::new();
        rig.bindings(&format!(
            "{TOGGLE}\no.bind_hold(\"ESCAPE\", \"x\", \"foo\", \"y\", \"bar\")\n"
        ));
        let (out, _) = rig.run().await;
        assert!(has(&out, "[aviso]", "Escape"), "{out}");

        // pelo hyprctl: Escape sem modificador e consumindo
        let rig = Rig::new();
        rig.bindings(&format!("{TOGGLE}\n"));
        rig.hyprctl_binds(
            r#"[{"modmask":0,"key":"Escape","non_consuming":false,"description":"x"},
                {"modmask":0,"key":"Escape","non_consuming":true,"description":"Omasky: parar (Esc duas vezes)"}]"#,
        );
        let (out, code) = rig.run().await;
        assert!(has(&out, "[aviso]", "Escape"), "{out}");
        assert!(exit_is(code, 0));

        // o bloco do Omasky sozinho não é roubo
        let rig = Rig::new();
        rig.bindings(&format!(
            "{TOGGLE}\n{}",
            crate::shortcut::esc_block("/x/omasky")
        ));
        let (out, _) = rig.run().await;
        assert!(!has(&out, "[aviso]", "Escape"), "{out}");
    }

    #[tokio::test]
    async fn hyprctl_indisponivel_vira_nao_verificado() {
        // sem hyprctl no PATH
        let rig = Rig::sem(&["hyprctl"]);
        rig.bindings(&format!("{TOGGLE}\n"));
        let (out, code) = rig.run().await;
        assert!(has(&out, "[não verificado]", "hyprctl"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));

        // sem sessão: o `binds` falha
        let rig = Rig::new();
        rig.bindings(&format!("{TOGGLE}\n"));
        script(
            &rig.path().join("bin/hyprctl"),
            "#!/bin/sh\ncase \"$1\" in version) echo 'hyprctl 1.0';; *) exit 1;; esac\n",
        );
        let (out, code) = rig.run().await;
        assert!(has(&out, "[não verificado]", "hyprctl"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));

        // saída que não é JSON
        let rig = Rig::new();
        rig.bindings(&format!("{TOGGLE}\n"));
        rig.hyprctl_binds("isto não é json");
        let (out, code) = rig.run().await;
        assert!(has(&out, "[não verificado]", "hyprctl"), "{out}");
        assert!(exit_is(code, 0));

        // modificador desconhecido nas teclas
        let rig = Rig::new();
        rig.bindings("o.bind(\"MOD3 + V\", \"Omasky: ouvir/parar\", \"/x/omasky toggle\")\n");
        rig.hyprctl_binds("[]");
        let (out, code) = rig.run().await;
        assert!(has(&out, "[não verificado]", "MOD3"), "{out}");
        assert!(exit_is(code, 0));
    }

    // T15 (CA10)
    #[tokio::test]
    async fn pastas_permitidas_aparecem_e_pasta_inexistente_vira_aviso() {
        let rig = Rig::new();
        let real = rig.path().join("Docs");
        mkdir(&real, 0o755);
        let fantasma = rig.path().join("Sumiu");
        rig.config(
            "config.toml",
            &format!(
                "[folders]\nallow = [\"{}\", \"{}\"]\n",
                real.display(),
                fantasma.display()
            ),
            0o600,
        );
        let (out, _) = rig.run().await;
        assert!(has(&out, "[info]", "pastas permitidas"), "{out}");
        assert!(has(&out, "[info]", "nomes"), "{out}");
        assert!(has(&out, "[aviso]", "Sumiu"), "{out}");
        assert!(!has(&out, "[FALHA]", "Sumiu"), "{out}");
    }

    // T20 (CA13, D5): dependências novas ausentes avisam com a instalação, sem FALHA.
    #[tokio::test]
    async fn t20_deps_novas_faltando_avisam_com_instalacao() {
        for (ausente, pacote) in [
            ("wtype", "wtype"),
            ("ydotool", "ydotool"),
            ("tmux", "tmux"),
            ("wl-paste", "wl-clipboard"),
            ("loginctl", "systemd"),
        ] {
            let (out, code) = Rig::sem(&[ausente]).run().await;
            assert!(has(&out, "[aviso]", ausente), "{ausente}: {out}");
            assert!(
                out.lines()
                    .any(|l| l.starts_with("[aviso]") && l.contains(ausente) && l.contains("instale")),
                "{ausente} sem dica de instalação: {out}"
            );
            assert!(out.contains(pacote), "{ausente} sem pacote {pacote}: {out}");
            assert!(!out.contains("[FALHA]"), "{ausente}: {out}");
            assert!(exit_is(code, 0), "{ausente}: {out}");
        }
        // sem ydotool o uinput/grupo/socket ainda são conferidos, sem virar Falha
        let (out, code) = Rig::sem(&["ydotool"]).run().await;
        assert!(out.contains("uinput") || out.contains("/dev/uinput"), "{out}");
        assert!(out.contains("ydotoold"), "{out}");
        assert!(out.contains("grupo input"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0));
        // com ydotool presente, some o aviso de binário ausente e sobra o ambiente
        let (out, _) = Rig::new().run().await;
        assert!(has(&out, "[ok]", "ydotool"), "{out}");
        assert!(has(&out, "[ok]", "wtype"), "{out}");
        assert!(has(&out, "[ok]", "wl-paste"), "{out}");
        assert!(has(&out, "[ok]", "loginctl"), "{out}");
        assert!(has(&out, "[ok]", "tmux"), "{out}");
    }

    // T20 (CA13, D1/D5)
    #[tokio::test]
    async fn t20_voz_kokoro_confere_kokoro_e_dispensa_edge() {
        // edge é Falha quando o provider é edge e o comando falta
        let (out, code) = Rig::sem(&["edge-tts"]).run().await;
        assert!(has(&out, "[FALHA]", "edge-tts"), "{out}");
        assert!(out.contains("edge-tts"), "{out}");
        assert!(exit_is(code, 1), "{out}");

        // kokoro sem comando é Falha mesmo com edge presente, e não cita edge-tts
        let rig = Rig::new();
        rig.config(
            "config.toml",
            "[mouth]\nprovider = \"kokoro\"\nvoice = \"pf_dora\"\nrate = \"1.0\"\n",
            0o600,
        );
        let (out, code) = rig.run().await;
        assert!(has(&out, "[FALHA]", "kokoro-tts"), "{out}");
        assert!(out.contains("kokoro-onnx") || out.contains("kokoro-venv"), "{out}");
        assert!(!out.contains("edge-tts"), "{out}");
        assert!(exit_is(code, 1), "{out}");

        // kokoro com comando falso passa e dispensa edge-tts
        let rig = Rig::new();
        let cmd = rig.path().join("bin/kokoro-tts");
        script(&cmd, &fake_body("kokoro-tts", rig.logs.path()));
        rig.config(
            "config.toml",
            &format!(
                "[mouth]\nprovider = \"kokoro\"\nvoice = \"pf_dora\"\nrate = \"1.0\"\nkokoro_command = \"{}\"\n",
                cmd.display()
            ),
            0o600,
        );
        let (out, code) = rig.run().await;
        assert!(has(&out, "[ok]", "kokoro-tts"), "{out}");
        assert!(!out.contains("edge-tts"), "{out}");
        assert!(!out.contains("[FALHA]"), "{out}");
        assert!(exit_is(code, 0), "{out}");
    }

    // T15 (CA8, C7): provider ativo, voz local/remota e aviso remoto, sem vazar chave.
    #[tokio::test]
    async fn t15_doctor_mostra_provider_e_voz_sem_chave() {
        let segredo = "SEGREDO-DO-DOCTOR-KOKORO";
        let rig = Rig::new();
        let kokoro = rig.path().join("bin/kokoro-tts");
        script(&kokoro, &fake_body("kokoro-tts", rig.logs.path()));
        rig.config(
            "config.toml",
            &format!(
                "[mouth]\nprovider = \"kokoro\"\nvoice = \"pf_dora\"\nrate = \"1.0\"\nkokoro_command = \"{}\"\n",
                kokoro.display()
            ),
            0o600,
        );
        rig.config(
            "providers.toml",
            &format!(
                "[providers.rem]\nname = \"Remoto\"\nprotocol = \"openai-chat\"\n\
                 base_url = \"https://api.exemplo.test/v1\"\napi_key = \"{segredo}\"\n\
                 default_model = \"m\"\nenabled = true\n"
            ),
            0o600,
        );
        rig.config(
            "agents.toml",
            "[agents.orchestrator]\nprovider = \"rem\"\nmodel = \"m\"\n",
            0o600,
        );
        let (out, code) = rig.run().await;
        assert!(has(&out, "[info]", "provider ativo: rem (REMOTO)"), "{out}");
        assert!(has(&out, "[info]", "voz: kokoro (local)"), "{out}");
        assert!(has(&out, "[info]", "provider remoto ativo"), "{out}");
        assert!(has(&out, "[info]", "ativar ou definir um provider remoto"), "{out}");
        assert!(out.contains("Kokoro local"), "{out}");
        assert!(!out.contains(segredo), "vazou a chave: {out}");
        assert!(!out.contains("exemplo.test"), "vazou a URL: {out}");
        assert!(exit_is(code, 0), "{out}");

        // provider local ativo e voz edge
        let rig = Rig::new();
        rig.config(
            "providers.toml",
            "[providers.loc]\nname = \"L\"\nprotocol = \"openai-chat\"\n\
             base_url = \"http://127.0.0.1:9/v1\"\napi_key_env = \"CARGO_MANIFEST_DIR\"\n\
             default_model = \"m\"\nenabled = true\n",
            0o600,
        );
        rig.config(
            "agents.toml",
            "[agents.orchestrator]\nprovider = \"loc\"\nmodel = \"m\"\n",
            0o600,
        );
        let (out, code) = rig.run().await;
        assert!(has(&out, "[info]", "provider ativo: loc (local)"), "{out}");
        assert!(has(&out, "[info]", "voz: edge-tts (remota (Edge TTS))"), "{out}");
        assert!(!out.contains("provider remoto ativo"), "{out}");
        assert!(exit_is(code, 0), "{out}");
    }
}
