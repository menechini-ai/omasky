use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use omasky_brain::agents::AgentsFile;
use omasky_brain::claude_cli::{AuthState, ClaudeCli, MSG_API_KEY, MSG_LOGGED_OUT, MSG_NO_MODELS};
use omasky_brain::providers::{
    ChatRequest, HttpProvider, KeySource, LlmProvider, Message, Protocol, ProviderCfg,
    ProvidersFile, Secret, key_source, keyring_set, redact_toml_secrets,
};
use omasky_core::client;
use omasky_core::config::{Config, config_dir, data_dir, runtime_dir, socket_path, state_dir};
use omasky_core::daemon::{Daemon, bind_socket};
use omasky_core::settings::{AddOptions, SetOutcome, SettingsPaths};
use omasky_core::desktop::{needs_confirmation, op_to_cmd};
use omasky_core::notes::Notes;
use omasky_core::overlay::{OverlayHost, QsLauncher};
use omasky_core::protocol::{MAX_LINE, Request, Response};
use omasky_core::setup::{
    build_any_runner, build_any_runner_with_vision, build_runner_with_vision,
};
use omasky_core::state::Mode;
use omasky_core::task_service::TaskService;
use omasky_core::tasks::{Task, TaskSet};
use omasky_core::user_intents::{self, UserLoad, catalog_from};
use omasky_core::vision::ScreenGrant;
use omasky_ears::Superwhisper;
use omasky_hands::SystemExecutor;
use omasky_hands::discovery::Discovery;
use omasky_hands::hypr::Hyprctl;
use omasky_hands::sandbox::{BinError, BindMode, Bins, SandboxCtx, resolve_trusted_bin};
use omasky_hands::screen::ScreenReader;
use omasky_hands::taskrun::{TaskRunner, check_sandbox};
use omasky_intents::{Action, Intent, Intents, Lang, Origin, ScreenTarget, normalize};
use omasky_brain::usage::UsageMeter;
use omasky_mouth::{EdgeTts, KokoroTts, Tts};
use tokio_util::sync::CancellationToken;

/// `omasky release`: tentativas e pausa (cobre soltar antes de a gravação ter sessão).
const RELEASE_ATTEMPTS: u32 = 8;
const RELEASE_DELAY: std::time::Duration = std::time::Duration::from_millis(150);

/// Agentes que leem a tela.
const VISION: &str = "vision";
const BROWSER: &str = "browser";

/// `agents ask` arma o grant de tela só para estes agentes.
fn screen_agent(id: &str) -> bool {
    id == VISION || id == BROWSER
}

mod doctor;
mod plugin;
mod privacy;
mod shortcut;

#[derive(Parser)]
#[command(
    name = "omasky",
    version,
    about = "Assistente de voz nativo para Omarchy"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Inicia o daemon (em primeiro plano; use o serviço systemd para segundo plano)
    Start,
    /// Para de gravar e processa o que foi dito
    Stop,
    /// Alterna entre ouvir e parar
    Toggle,
    /// Soltar a tecla de segurar para falar: para e processa; sem gravação, não faz nada
    #[command(hide = true)]
    Release,
    /// Mostra o estado atual
    Status,
    /// Confere o ambiente sem alterar nada (somente leitura)
    Doctor {
        /// Também testa os providers ativos com a mensagem "ping" (envia texto a eles)
        #[arg(long)]
        online: bool,
    },
    /// Começa a ouvir
    Listen,
    /// Cancela a operação atual (gravação, fala ou execução)
    Cancel,
    /// Confirma a ação pendente (por exemplo, fechar a janela)
    Confirm {
        /// Id do pedido (padrão: o pedido atual)
        id: Option<u64>,
    },
    /// Recusa a ação pendente
    Deny {
        /// Id do pedido (padrão: o pedido atual)
        id: Option<u64>,
    },
    /// Encerra o daemon
    Quit,
    /// Fala o texto em voz alta
    Say { text: String },
    /// Trata o texto como se tivesse sido ouvido
    Send { text: String },
    /// Mostra os eventos do daemon
    Events,
    /// Comandos locais
    Intents {
        #[command(subcommand)]
        command: IntentsCmd,
    },
    /// Provedores de modelos (API key, base URL, modelos)
    Providers {
        #[command(subcommand)]
        command: ProvidersCmd,
    },
    /// Agentes de IA (lista e perguntas diretas, fora do daemon)
    Agents {
        #[command(subcommand)]
        command: AgentsCmd,
    },
    /// Tarefas de fundo do tasks.toml, rodadas em sandbox (bubblewrap)
    Tasks {
        #[command(subcommand)]
        command: TasksCmd,
    },
    /// Modo do daemon: normal, reunião (ignora tudo) ou notas (o que você dita vira arquivo)
    Mode {
        #[arg(value_enum)]
        mode: ModeArg,
    },
    /// Plugin de barra do Omarchy
    Plugin {
        #[command(subcommand)]
        command: PluginCmd,
    },
    /// Ajustes efetivos (sem segredo) e gravação validada
    Settings {
        #[command(subcommand)]
        command: SettingsCmd,
    },
    /// Medidor de uso diário dos providers
    Usage {
        /// Saída em JSON
        #[arg(long)]
        json: bool,
    },
    /// Reconstrói o daemon em processo com os TOMLs atuais (só ocioso, fora de reunião/notas)
    Reload,
    /// Overlay na tela (gota e legendas): liga, desliga, mostra o estado ou instala
    Overlay {
        #[command(subcommand)]
        command: OverlayCmd,
    },
    /// Barra de digitação (abre, fecha ou alterna)
    Bar {
        #[command(subcommand)]
        command: BarCmd,
    },
    /// Atalho do Omasky no bindings.lua do Hyprland
    Shortcut {
        #[command(subcommand)]
        command: ShortcutCmd,
    },
    /// Descobre o que o Omarchy oferece (somente leitura)
    Discover {
        /// Saída em JSON
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        command: DiscoverCmd,
    },
}

/// Argumento de `omasky mode`; `status` só consulta.
#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Meeting,
    Notes,
    Normal,
    Status,
}

impl ModeArg {
    fn request(self) -> Request {
        let mode = match self {
            ModeArg::Meeting => Mode::Meeting,
            ModeArg::Notes => Mode::Notes,
            ModeArg::Normal => Mode::Normal,
            ModeArg::Status => return Request::GetMode,
        };
        Request::SetMode { mode }
    }
}

#[derive(Subcommand)]
enum PluginCmd {
    /// Copia o plugin (omasky.status ou omasky.settings) para o diretório de plugins do Omarchy
    Install {
        /// Plugin a instalar: omasky.status (padrão) ou omasky.settings
        #[arg(long)]
        id: Option<String>,
        /// Não pergunta antes de copiar
        #[arg(long)]
        yes: bool,
        /// Pasta do plugin (padrão: quickshell/omasky.status do código-fonte)
        #[arg(long)]
        from: Option<PathBuf>,
        /// Destino (padrão: ~/.config/omarchy/plugins/omasky.status)
        #[arg(long)]
        dest: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum OverlayCmd {
    /// Liga o overlay (exige [overlay] enabled = true)
    On,
    /// Desliga o overlay
    Off,
    /// Mostra se o overlay está ligado
    Status,
    /// Copia o renderizador para ~/.local/share/omasky/overlay (nunca sobrescreve)
    Install {
        /// Não pergunta antes de copiar
        #[arg(long)]
        yes: bool,
        /// Pasta do overlay (padrão: quickshell/omasky.overlay do código-fonte)
        #[arg(long)]
        from: Option<PathBuf>,
        /// Destino (padrão: ~/.local/share/omasky/overlay)
        #[arg(long)]
        dest: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum BarCmd {
    /// Abre a barra
    Open,
    /// Fecha a barra
    Close,
    /// Alterna a barra
    Toggle,
    /// Envia um pedido JSON lido da entrada padrão
    #[command(hide = true)]
    Request,
}

#[derive(Subcommand)]
enum ShortcutCmd {
    /// Mostra as teclas do atalho atual
    Show,
    /// Troca as teclas do atalho (ex.: "SUPER + ALT + V"); faz backup do arquivo
    Set {
        /// Teclas separadas por " + "
        keys: String,
        /// Não pergunta antes de gravar
        #[arg(long)]
        yes: bool,
        /// Segurar para falar: a tecla ouve ao apertar e para ao soltar
        #[arg(long, conflicts_with = "toggle")]
        hold: bool,
        /// Um toque liga e outro desliga (padrão)
        #[arg(long)]
        toggle: bool,
    },
    /// Esc duas vezes para tudo (bloco opt-in no bindings.lua)
    Esc {
        #[command(subcommand)]
        action: EscCmd,
    },
    /// Atalho da barra de digitação (bloco opt-in no bindings.lua)
    Bar {
        #[command(subcommand)]
        action: ShortcutBarCmd,
    },
}

#[derive(Subcommand)]
enum ShortcutBarCmd {
    /// Acrescenta o bloco com as teclas dadas; faz backup do arquivo
    On {
        /// Teclas separadas por " + "
        keys: String,
        /// Não pergunta antes de gravar
        #[arg(long)]
        yes: bool,
    },
    /// Remove o bloco; faz backup do arquivo
    Off {
        /// Não pergunta antes de gravar
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum EscCmd {
    /// Acrescenta o bloco; faz backup do arquivo
    On {
        /// Não pergunta antes de gravar
        #[arg(long)]
        yes: bool,
    },
    /// Remove o bloco; faz backup do arquivo
    Off {
        /// Não pergunta antes de gravar
        #[arg(long)]
        yes: bool,
    },
    /// Diz se o bloco está ligado ou desligado
    Show,
}

#[derive(Subcommand)]
enum SettingsCmd {
    /// Mostra os ajustes efetivos (sem segredo)
    Get {
        /// Saída em JSON estável para o painel
        #[arg(long)]
        json: bool,
    },
    /// Grava uma chave permitida (valida, faz backup e troca atômica)
    Set {
        key: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
        /// Confirma o aviso de privacidade ao ativar/definir provider remoto
        #[arg(long)]
        yes: bool,
    },
    /// Guarda a chave no Secret Service (lida só da entrada padrão)
    SetKey { id: String },
}

#[derive(Subcommand)]
enum ProvidersCmd {
    /// Lista os provedores configurados e de onde vem a chave
    List,
    /// Envia uma mensagem mínima ao modelo para testar a conexão
    Test {
        id: String,
        #[arg(long)]
        model: Option<String>,
    },
    /// Lista os modelos que o serviço informa
    Models { id: String },
    /// Guarda a chave no Secret Service (lida da entrada padrão)
    SetKey { id: String },
    /// Lista os templates fixos de providers (sem segredo)
    Catalog {
        /// Saída em JSON
        #[arg(long)]
        json: bool,
    },
    /// Cria um provider a partir de um template, desligado e sem chave
    Add {
        template: String,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        protocol: Option<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        api_key_env: Option<String>,
        /// Confirma o aviso ao adicionar provider remoto
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum AgentsCmd {
    /// Lista os agentes, o provider e o modelo de cada um
    List,
    /// Pergunta direto a um agente ativo
    Ask {
        id: String,
        text: String,
        /// Autoriza o envio do texto da tela a um provider REMOTO (só vale para os agentes `vision` e `browser`)
        #[arg(long)]
        confirm_screen: bool,
    },
}

#[derive(Subcommand)]
enum DiscoverCmd {
    /// Comandos públicos do Omarchy
    Commands {
        query: Option<String>,
        #[arg(long, default_value_t = 40)]
        limit: usize,
    },
    /// Argumentos e exemplos de um comando
    Command {
        route: String,
    },
    /// Atalhos do Hyprland
    Shortcuts {
        query: Option<String>,
        #[arg(long, default_value_t = 40)]
        limit: usize,
    },
    /// Aplicativos instalados
    Apps {
        query: Option<String>,
        #[arg(long, default_value_t = 40)]
        limit: usize,
    },
    Themes,
    Plugins,
    Monitors,
    Workspaces,
    /// Janelas abertas (os títulos podem conter dados sensíveis)
    Windows,
}

#[derive(Subcommand)]
enum TasksCmd {
    /// Lista as tarefas (local, sem daemon)
    List,
    /// Mostra argv, binds, rede, limites e parâmetros de uma tarefa (local)
    Show { id: String },
    /// Valida o tasks.toml, acha bwrap e prlimit e roda uma sonda (local)
    Check,
    /// Roda uma tarefa pelo daemon, depois de mostrar o resumo e pedir confirmação
    Run {
        id: String,
        /// Parâmetro da tarefa, no formato nome=valor (repita para vários)
        #[arg(long = "param", value_name = "NOME=VALOR")]
        params: Vec<String>,
        /// Confirma sem perguntar (obrigatório fora de um terminal)
        #[arg(long)]
        yes: bool,
    },
    /// Mostra o último resultado de cada tarefa (daemon)
    Status,
    /// Cancela uma tarefa, ou todas as que rodam (daemon)
    Cancel { id: Option<String> },
}

#[derive(Subcommand)]
enum IntentsCmd {
    /// Lista os comandos locais embutidos
    List,
    /// Mostra o que uma frase faria, sem executar
    Test { phrase: String },
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("erro: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    match cli.command {
        Cmd::Start => {
            rt.block_on(start())?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Intents { command } => {
            rt.block_on(intents(command));
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Plugin {
            command:
                PluginCmd::Install {
                    id,
                    yes,
                    from,
                    dest,
                },
        } => {
            plugin::install(id.as_deref(), from, dest, yes)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Settings { command } => rt.block_on(settings(command)),
        Cmd::Usage { json } => {
            usage_cmd(json)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Reload => rt.block_on(daemon_message(&Request::Reload)),
        Cmd::Overlay { command } => match command {
            OverlayCmd::On => rt.block_on(daemon_message(&Request::SetOverlay { on: true })),
            OverlayCmd::Off => rt.block_on(daemon_message(&Request::SetOverlay { on: false })),
            OverlayCmd::Status => rt.block_on(daemon_message(&Request::GetOverlay)),
            OverlayCmd::Install { yes, from, dest } => {
                plugin::install_overlay(from, dest, yes)?;
                Ok(ExitCode::SUCCESS)
            }
        },
        Cmd::Bar { command } => rt.block_on(bar(command)),
        Cmd::Shortcut { command } => {
            match command {
                ShortcutCmd::Show => shortcut::show(None)?,
                ShortcutCmd::Set {
                    keys,
                    yes,
                    hold,
                    toggle,
                } => {
                    let mode = match (hold, toggle) {
                        (true, _) => Some(shortcut::ShortcutMode::Hold),
                        (_, true) => Some(shortcut::ShortcutMode::Toggle),
                        _ => None,
                    };
                    shortcut::set(&keys, mode, yes, None)?
                }
                ShortcutCmd::Esc { action } => match action {
                    EscCmd::On { yes } => shortcut::esc_on(yes, None)?,
                    EscCmd::Off { yes } => shortcut::esc_off(yes, None)?,
                    EscCmd::Show => shortcut::esc_show(None)?,
                },
                ShortcutCmd::Bar { action } => match action {
                    ShortcutBarCmd::On { keys, yes } => shortcut::bar_on(&keys, yes, None)?,
                    ShortcutBarCmd::Off { yes } => shortcut::bar_off(yes, None)?,
                },
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Mode { mode } => rt.block_on(daemon_message(&mode.request())),
        Cmd::Tasks { command } => rt.block_on(tasks(command)),
        Cmd::Providers { command } => rt.block_on(providers(command)),
        Cmd::Agents { command } => rt.block_on(agents(command)),
        Cmd::Discover { json, command } => rt.block_on(discover(json, command)),
        Cmd::Doctor { online } => {
            let ctx = doctor::Ctx::from_env();
            let mut out = std::io::stdout();
            Ok(rt.block_on(doctor::run(&ctx, doctor::Options { online }, &mut out)))
        }
        Cmd::Release => {
            let sock = socket_path()?;
            let resp = rt.block_on(client::release(&sock, RELEASE_ATTEMPTS, RELEASE_DELAY))?;
            if let Some(Response::Ok { state, .. }) = resp {
                println!("{state:?}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Events => {
            rt.block_on(client::events(&socket_path()?))?;
            Ok(ExitCode::SUCCESS)
        }
        other => {
            let req = match other {
                Cmd::Stop => Request::Stop,
                Cmd::Toggle => Request::Toggle,
                Cmd::Status => Request::Status,
                Cmd::Listen => Request::Listen,
                Cmd::Cancel => Request::Cancel,
                Cmd::Quit => Request::Quit,
                Cmd::Confirm { id } => Request::Confirm { accept: true, id },
                Cmd::Deny { id } => Request::Confirm { accept: false, id },
                Cmd::Say { text } => Request::Say { text },
                Cmd::Send { text } => Request::Send { text },
                _ => unreachable!(),
            };
            match rt.block_on(client::request(&socket_path()?, &req))? {
                Response::Ok { state, message } => {
                    match message {
                        Some(m) => println!("{state:?}: {m}"),
                        None => println!("{state:?}"),
                    }
                    Ok(ExitCode::SUCCESS)
                }
                resp @ Response::Pending { .. } => {
                    println!("{}", serde_json::to_string(&resp)?);
                    Ok(ExitCode::SUCCESS)
                }
                Response::Error { message } => {
                    eprintln!("erro: {message}");
                    Ok(ExitCode::FAILURE)
                }
            }
        }
    }
}

fn is_claude_cli(cfg: &ProviderCfg) -> bool {
    cfg.protocol == Protocol::ClaudeCli
}

async fn make_daemon(process: &CancellationToken) -> Result<(Daemon, Option<Arc<OverlayHost>>)> {
    let (cfg, path) = Config::load(None)?;
    tracing::info!("configuração: {}", path.display());
    let (providers, providers_warning) =
        ProvidersFile::load_lenient(&config_dir().join("providers.toml"));
    if let Some(w) = providers_warning {
        tracing::warn!("providers.toml: {w}");
    }
    let agents = AgentsFile::load(&config_dir().join("agents.toml")).unwrap_or_default();
    for notice in privacy::notices(&cfg, &providers, &agents) {
        tracing::info!("privacidade: {notice}");
    }
    let notes_dir = data_dir().join("notes");

    let stt = Arc::new(Superwhisper::new(&cfg.ears));
    let tts: Arc<dyn Tts> = if cfg.mouth.provider == "kokoro" {
        Arc::new(KokoroTts::new(
            &cfg.mouth,
            cfg.kokoro_command(),
            runtime_dir()?,
        ))
    } else {
        Arc::new(EdgeTts::new(
            &cfg.mouth,
            cfg.edge_command(),
            runtime_dir()?,
        ))
    };
    // O mesmo desktop vai ao daemon (intents) e ao runner (ferramentas de agente).
    let desktop = Arc::new(Hyprctl::default());
    let tasks = cfg.tasks.enabled.then(setup_tasks);
    let task_intents = tasks.as_ref().map(|t| t.set.intents()).unwrap_or_default();
    let (intents, problems) = load_intents(task_intents).await;
    for p in &problems {
        tracing::warn!("{p}");
    }
    // O mesmo `grant` vai ao daemon (que o arma) e ao runner (que o consome).
    let grant = ScreenGrant::new();
    let cfg_notes = cfg.modes.notes.enabled;
    let overlay = cfg
        .overlay
        .enabled
        .then(|| overlay_host(cfg.general.language))
        .flatten();
    let window_titles = cfg.vision.window_titles;
    // O mesmo leitor serve ao runner (ferramenta) e ao daemon (sondagem do workspace).
    let screen = Arc::new(ScreenReader {
        window_titles,
        ..ScreenReader::default()
    });
    let mut daemon = Daemon::new(cfg, stt, tts, Arc::new(SystemExecutor::default()))
        .with_desktop(desktop.clone())
        .with_vision(grant.clone())
        .with_tmux(Arc::new(omasky_hands::tmux::SystemTmux::default()))
        .with_act(Arc::new(omasky_hands::act::SystemAct::default()))
        .with_bar_surface(Arc::new(omasky_hands::bar::HyprBar::default()))
        .with_workspace(screen.clone(), window_titles)
        .with_process_shutdown(process.clone())
        .with_intents(intents);
    if cfg_notes {
        daemon = daemon.with_notes(Arc::new(Notes::new(notes_dir)));
    }
    let task_set = tasks.as_ref().map(|t| t.set.clone());
    if let Some(t) = tasks {
        let service = TaskService::new(t.set.clone(), t.runner, t.ctx, daemon.shutdown_token());
        daemon = daemon.with_tasks(Arc::new(service), t.set);
    }
    match build_runner_with_vision(
        &config_dir().join("providers.toml"),
        &config_dir().join("agents.toml"),
        desktop,
        screen,
        grant,
        task_set,
    )
    .await
    {
        Ok(Some(runner)) => {
            if let Some(info) = runner.describe(omasky_brain::ORCHESTRATOR) {
                tracing::info!(
                    "agentes ativos: o texto das frases livres vai ao provider '{}' (modelo {}, {})",
                    info.provider,
                    info.model,
                    if info.remote { "REMOTO" } else { "local" }
                );
            }
            daemon = daemon.with_runner(runner);
        }
        Ok(None) => tracing::info!("sem agente orchestrator ativo: frases livres viram eco"),
        Err(e) => return Err(anyhow::anyhow!(redact_toml_secrets(&e))),
    }
    if let Some(host) = &overlay {
        daemon = daemon.with_overlay(host.clone());
    }
    Ok((daemon, overlay))
}

async fn start() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "omasky=info".into()),
        )
        .init();
    let sock = socket_path()?;
    replace_running_daemon(&sock).await?;
    let (listener, uid) =
        bind_socket(&sock).with_context(|| format!("criar o socket {}", sock.display()))?;
    let listener = Arc::new(listener);
    tracing::info!("escutando em {}", sock.display());
    let token = CancellationToken::new();
    let signal_token = token.clone();
    tokio::spawn(async move {
        let mut term =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async { match term.as_mut() { Some(t) => { t.recv().await; } None => std::future::pending().await } } => {}
        }
        signal_token.cancel();
    });

    let (first, mut overlay) = match make_daemon(&token).await {
        Ok(pair) => pair,
        Err(e) => {
            let _ = std::fs::remove_file(&sock);
            return Err(e);
        }
    };
    let mut daemon = Arc::new(first);
    // Só depois do bind: o renderizador já encontra o socket do daemon.
    if let Some(host) = &overlay
        && let Err(e) = host.on().await
    {
        tracing::warn!("overlay não iniciou: {e}");
    }
    loop {
        let current = daemon.clone();
        tokio::select! {
            _ = token.cancelled() => break,
            _ = current.clone().serve_shared(listener.clone(), uid) => {}
        }
        if token.is_cancelled() || current.shutdown_token().is_cancelled() {
            break;
        }
        if !current.reload_requested() {
            continue;
        }
        current.clear_reload();
        match make_daemon(&token).await {
            Ok((next, next_overlay)) => {
                if current.shutdown_token().is_cancelled() {
                    if let Some(host) = &overlay {
                        host.shutdown().await;
                    }
                    if let Some(host) = &next_overlay {
                        host.shutdown().await;
                    }
                    break;
                }
                if let Some(host) = &overlay {
                    host.shutdown().await;
                }
                current.retire();
                if let Some(host) = &next_overlay
                    && let Err(e) = host.on().await
                {
                    tracing::warn!("overlay não iniciou: {e}");
                }
                overlay = next_overlay;
                daemon = Arc::new(next);
                tracing::info!("recarregado em processo");
            }
            Err(e) => {
                tracing::error!("recarregamento falhou; mantendo o daemon anterior: {e}");
                if current.shutdown_token().is_cancelled() {
                    break;
                }
            }
        }
    }
    daemon.overlay_shutdown().await;
    let _ = std::fs::remove_file(&sock);
    tracing::info!("encerrado");
    Ok(())
}

/// Host do overlay com o `qs` real; sem `qs` no PATH só avisa e o overlay fica indisponível.
fn overlay_host(lang: Lang) -> Option<Arc<OverlayHost>> {
    match QsLauncher::resolve(data_dir().join("overlay"), lang) {
        Ok(launcher) => Some(Arc::new(OverlayHost::new(Arc::new(launcher)))),
        Err(e) => {
            tracing::warn!("overlay indisponível: {e}");
            None
        }
    }
}

/// Embutidas mais as de `intents.toml` (só leitura) e os problemas encontrados.
/// `extra` são as intents de tarefa (`tarefa_<id>`), juntadas às do usuário.
async fn load_intents(extra: Vec<Intent>) -> (Intents, Vec<String>) {
    let catalog = catalog_from(&Discovery::default()).await;
    let UserLoad {
        intents: mut user,
        mut problems,
    } = user_intents::load(&config_dir().join("intents.toml"), &catalog);
    user.extend(extra);
    // `load` já devolveu os avisos de conflito dos intents do usuário; aqui só entram os das
    // tarefas (frase repetida ou que sobrescreve embutido).
    let (all, messages) = Intents::with_user(user);
    problems.extend(
        messages
            .into_iter()
            .filter(|m| m.starts_with("intent 'tarefa_")),
    );
    (all, problems)
}

/// Se já há um daemon do usuário no socket, pede que ele encerre (`Quit`, o mesmo de
/// `omasky quit`) e espera o socket ficar livre. Nunca envia sinal a processo nenhum: um daemon
/// que não sai em 5 s vira erro. Sem daemon (ou socket que não responde), não faz nada.
async fn replace_running_daemon(sock: &std::path::Path) -> Result<()> {
    use std::time::{Duration, Instant};
    if tokio::net::UnixStream::connect(sock).await.is_err() {
        return Ok(());
    }
    tracing::info!("já há um omasky em execução: pedindo que ele encerre para assumir o lugar");
    let ask = omasky_core::client::request(sock, &omasky_core::protocol::Request::Quit);
    match tokio::time::timeout(Duration::from_secs(2), ask).await {
        Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {}
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if tokio::net::UnixStream::connect(sock).await.is_err() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    anyhow::bail!(
        "o omasky que já roda não encerrou em 5 s; encerre-o por conta própria (`omasky quit`)"
    )
}

fn describe(action: &Action) -> String {
    match action {
        Action::Exec { argv, .. } => argv.join(" "),
        Action::StopListening => "(interno) parar de ouvir".to_string(),
        Action::Desktop(op) => format!("(desktop) {op:?}"),
        Action::ReadScreen(_) => "(leitura de tela)".to_string(),
        Action::ReadWindow(_) => "(leitura de janela)".to_string(),
        Action::ReadPage => "(leitura da página)".to_string(),
        Action::ReadTmux => "(leitura do tmux)".to_string(),
        Action::TypeText { alias, .. } => match alias {
            Some(a) => format!("(digitar) {a:?}"),
            None => "(digitar)".to_string(),
        },
        Action::SendShortcut(s) => format!("(atalho) {}", s.as_str()),
        Action::ClickText(_) => "(clique)".to_string(),
        Action::FillField { .. } => "(preencher campo)".to_string(),
        Action::ListFolder(_) => "(listagem de pasta)".to_string(),
        Action::ReadWorkspace(n) => format!("(leitura de workspace) {n}"),
        Action::RunTask(id) => format!("(tarefa) {id}"),
        Action::WebSearch { scope, .. } => format!("(pesquisa web) {scope:?}"),
        Action::SetMode(m) => format!("(modo) {m:?}"),
        Action::SetAutonomy(m) => format!("(autonomia) {m:?}"),
    }
}

fn origin_label(origin: Origin) -> &'static str {
    match origin {
        Origin::User => "usuário",
        Origin::Builtin => "embutido",
    }
}

async fn intents(cmd: IntentsCmd) {
    let (intents, problems) = load_intents(Vec::new()).await;
    for p in &problems {
        eprintln!("problema: {p}");
    }
    match cmd {
        IntentsCmd::List => {
            for i in intents.all() {
                println!(
                    "{} [{}]: {}",
                    i.name,
                    origin_label(i.origin()),
                    describe(&i.action)
                );
                for lang in [Lang::PtBr, Lang::EnUs] {
                    let sample: Vec<&str> = i
                        .phrases()
                        .filter(|(l, _)| *l == lang)
                        .map(|(_, p)| p.as_str())
                        .take(4)
                        .collect();
                    println!("  {lang:?}: {}", sample.join(" | "));
                }
            }
        }
        IntentsCmd::Test { phrase } => match intents.find(&phrase) {
            Some((i, lang)) => {
                let confirm = match &i.action {
                    Action::Desktop(op) => needs_confirmation(&op_to_cmd(op)),
                    Action::TypeText { .. }
                    | Action::SendShortcut(_)
                    | Action::ClickText(_)
                    | Action::FillField { .. } => true,
                    _ => false,
                };
                println!(
                    "{} [{}] ({lang:?}) executaria: {}",
                    i.name,
                    origin_label(i.origin()),
                    describe(&i.action)
                );
                println!("confirmação: {}", if confirm { "sim" } else { "não" });
            }
            None => println!(
                "sem correspondência para \"{}\": a frase seguiria para o modelo",
                normalize(&phrase)
            ),
        },
    }
}

/// Tarefas prontas para a partida: o conjunto, o runner (ausente sem bwrap ou prlimit) e o ambiente.
struct TasksSetup {
    set: Arc<TaskSet>,
    runner: Option<Arc<TaskRunner>>,
    ctx: SandboxCtx,
}

/// Carrega o `tasks.toml`, acha `bwrap` e `prlimit` e registra os avisos de privacidade.
fn setup_tasks() -> TasksSetup {
    let ctx = sandbox_ctx();
    let load = TaskSet::load(&tasks_path(), &ctx);
    for p in &load.problems {
        tracing::warn!("{p}");
    }
    let set = Arc::new(load.set);
    let runner = sandbox_bins().map(|bins| {
        Arc::new(TaskRunner {
            bins,
            log_dir: state_dir().join("tasks"),
        })
    });
    if runner.is_none() {
        tracing::warn!("tarefas indisponíveis: falta o bwrap ou o prlimit no PATH");
    }
    tracing::info!("privacidade: o id da tarefa pode ser falado pelo TTS, que pode ser remoto");
    for task in set.iter().filter(|t| t.spec.network) {
        tracing::warn!("a tarefa {} tem rede aberta", task.id);
    }
    tracing::info!("tarefas ligadas: {} no tasks.toml", set.len());
    TasksSetup { set, runner, ctx }
}

fn tasks_path() -> PathBuf {
    config_dir().join("tasks.toml")
}

/// Ambiente real do usuário para o sandbox (home, runtime, config e state do Omasky).
fn sandbox_ctx() -> SandboxCtx {
    use std::os::unix::fs::MetadataExt;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| match std::fs::metadata("/proc/self") {
            Ok(m) => PathBuf::from(format!("/run/user/{}", m.uid())),
            Err(_) => PathBuf::from("/run"),
        });
    SandboxCtx {
        home,
        runtime_dir,
        config_dir: config_dir(),
        state_dir: state_dir(),
        daemon_pid: std::process::id(),
    }
}

/// `bwrap`/`prlimit` do PATH, recusando binário ou pasta gravável por grupo ou outros.
fn find_bin(name: &str) -> Result<PathBuf, BinError> {
    resolve_trusted_bin(name, &std::env::var_os("PATH").unwrap_or_default())
}

fn sandbox_bins() -> Option<Bins> {
    let found = |name: &str| match find_bin(name) {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!("{name}: {e}");
            None
        }
    };
    let (bwrap, prlimit) = (found("bwrap"), found("prlimit"));
    Some(Bins {
        bwrap: bwrap?,
        prlimit: prlimit?,
    })
}

async fn tasks(cmd: TasksCmd) -> Result<ExitCode> {
    match cmd {
        TasksCmd::List => tasks_list(),
        TasksCmd::Show { id } => tasks_show(&id),
        TasksCmd::Check => tasks_check().await,
        TasksCmd::Run { id, params, yes } => tasks_run(&id, &params, yes).await,
        TasksCmd::Status => daemon_message(&Request::TaskStatus).await,
        TasksCmd::Cancel { id } => daemon_message(&Request::TaskCancel { id }).await,
    }
}

/// Carrega o `tasks.toml` local; os problemas vão ao `stderr` (sem eco de valores).
fn load_tasks() -> (TaskSet, SandboxCtx) {
    let ctx = sandbox_ctx();
    let load = TaskSet::load(&tasks_path(), &ctx);
    for p in &load.problems {
        eprintln!("problema: {p}");
    }
    (load.set, ctx)
}

fn tasks_list() -> Result<ExitCode> {
    let (set, _) = load_tasks();
    if set.is_empty() {
        println!("nenhuma tarefa em {}", tasks_path().display());
    }
    for t in set.iter() {
        println!(
            "{}: {} | rede: {} | {}",
            t.id,
            t.description,
            if t.spec.network { "sim" } else { "não" },
            limits_text(t)
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn limits_text(task: &Task) -> String {
    let l = &task.spec.limits;
    format!(
        "{}s, {} KiB de saída, {} MiB de memória",
        l.timeout.as_secs(),
        l.max_output / 1024,
        l.memory_mib
    )
}

/// Resumo de uma tarefa com o argv dado (com `{nome}` ou já com os valores).
fn print_task(task: &Task, argv: &[String]) {
    println!("{}: {}", task.id, task.description);
    println!("  argv: {}", argv.join(" "));
    println!("  cwd: {}", task.spec.cwd.display());
    for b in &task.spec.binds {
        let mode = match b.mode {
            BindMode::Ro => "ro",
            BindMode::Rw => "rw",
        };
        println!("  bind {mode}: {}", b.path.display());
    }
    println!(
        "  rede: {}",
        if task.spec.network {
            "aberta"
        } else {
            "fechada"
        }
    );
    if task.spec.network {
        println!("  AVISO: esta tarefa tem rede aberta");
    }
    println!("  limites: {}", limits_text(task));
    for (name, p) in &task.params {
        println!("  parâmetro {name}: regex {}", p.pattern);
    }
    for phrase in &task.say {
        println!("  frase: {phrase}");
    }
}

fn tasks_show(id: &str) -> Result<ExitCode> {
    let (set, _) = load_tasks();
    let task = set
        .get(id)
        .with_context(|| format!("tarefa '{id}' não existe no tasks.toml"))?;
    print_task(task, &task.spec.argv);
    Ok(ExitCode::SUCCESS)
}

/// Valida o arquivo, resolve os binários e roda UMA sonda; nunca roda tarefa do usuário.
async fn tasks_check() -> Result<ExitCode> {
    let ctx = sandbox_ctx();
    let load = TaskSet::load(&tasks_path(), &ctx);
    println!("tasks.toml: {} tarefa(s) válida(s)", load.set.len());
    for p in &load.problems {
        println!("problema: {p}");
    }
    let (bwrap, prlimit) = (find_bin("bwrap"), find_bin("prlimit"));
    for (name, found) in [("bwrap", &bwrap), ("prlimit", &prlimit)] {
        match found {
            Ok(p) => println!("{name}: {}", p.display()),
            Err(e) => println!("{name}: {e}"),
        }
    }
    let probe_ok = match (bwrap, prlimit) {
        (Ok(bwrap), Ok(prlimit)) => match check_sandbox(&Bins { bwrap, prlimit }, &ctx).await {
            Ok(()) => {
                println!("sonda: ok");
                true
            }
            Err(msg) => {
                println!("sonda: {msg}");
                false
            }
        },
        _ => {
            println!("sonda: não executada (falta bwrap ou prlimit)");
            false
        }
    };
    Ok(if load.problems.is_empty() && probe_ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// `nome=valor` repetido vira o mapa de parâmetros; nome repetido é erro.
fn parse_params(raw: &[String]) -> Result<std::collections::BTreeMap<String, String>> {
    let mut out = std::collections::BTreeMap::new();
    for item in raw {
        let (name, value) = item
            .split_once('=')
            .with_context(|| "use --param nome=valor")?;
        anyhow::ensure!(
            out.insert(name.to_string(), value.to_string()).is_none(),
            "parâmetro '{name}' repetido"
        );
    }
    Ok(out)
}

/// Pergunta "s/N" no terminal. Sem terminal recusa: só `--yes` confirma.
fn confirm_on_tty(id: &str, network: bool) -> Result<bool> {
    use std::io::{BufRead, IsTerminal, Write};
    anyhow::ensure!(
        std::io::stdin().is_terminal(),
        "sem terminal para confirmar a tarefa '{id}'; repita com --yes"
    );
    let open = if network { " (com rede aberta)" } else { "" };
    eprint!("Rodar a tarefa '{id}'{open}? [s/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(matches!(line.trim().to_lowercase().as_str(), "s" | "sim"))
}

async fn tasks_run(id: &str, raw: &[String], yes: bool) -> Result<ExitCode> {
    let (cfg, _) = Config::load(None)?;
    anyhow::ensure!(
        cfg.tasks.enabled,
        "tarefas desligadas; ligue com `[tasks] enabled = true` no config.toml"
    );
    let (set, _) = load_tasks();
    let given = parse_params(raw)?;
    let prepared = set
        .prepare(id, &given)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let task = set
        .get(id)
        .with_context(|| format!("tarefa '{id}' não existe no tasks.toml"))?;
    print_task(task, &prepared.argv_final);
    if !yes && !confirm_on_tty(id, task.spec.network)? {
        eprintln!("cancelado");
        return Ok(ExitCode::FAILURE);
    }
    // Só o que o usuário viu e confirmou: o daemon compara com a cópia dele.
    let network = task.spec.network;
    daemon_message(&Request::TaskRun {
        id: id.to_string(),
        params: given,
        confirmed_network: network,
        expect_network: network,
    })
    .await
}

async fn bar(cmd: BarCmd) -> Result<ExitCode> {
    match cmd {
        BarCmd::Open => bar_toggle(Some(true)).await,
        BarCmd::Close => bar_toggle(Some(false)).await,
        BarCmd::Toggle => bar_toggle(None).await,
        BarCmd::Request => bar_request().await,
    }
}

async fn bar_toggle(open: Option<bool>) -> Result<ExitCode> {
    let (cfg, _) = Config::load(None)?;
    anyhow::ensure!(
        cfg.overlay.enabled,
        "barra desligada: ative [overlay] enabled = true no config.toml"
    );
    let sock = socket_path()?;
    match client::request(&sock, &Request::GetOverlay).await? {
        Response::Ok {
            message: Some(message),
            ..
        } if message.trim() == "overlay: on" => {}
        Response::Ok { .. } => {
            anyhow::bail!("overlay desligado em execução; ligue com `omasky overlay on`")
        }
        Response::Error { message } => {
            eprintln!("erro: {message}");
            return Ok(ExitCode::FAILURE);
        }
        Response::Pending { .. } => {
            anyhow::bail!("resposta inesperada do daemon para get_overlay")
        }
    }
    daemon_message(&Request::Bar { open }).await
}

async fn bar_request() -> Result<ExitCode> {
    use std::io::{BufRead, BufReader, Read};
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock()).take(MAX_LINE as u64 + 1);
    let mut raw = Vec::new();
    reader.read_until(b'\n', &mut raw)?;
    if raw.len() > MAX_LINE {
        anyhow::bail!("linha acima do teto MAX_LINE");
    }
    let line = String::from_utf8(raw).map_err(|_| anyhow::anyhow!("JSON inválido"))?;
    let line = line.trim();
    if line.is_empty() {
        anyhow::bail!("linha vazia: pedido JSON ausente");
    }
    let req: Request = serde_json::from_str(line)
        .map_err(|_| anyhow::anyhow!("JSON inválido: pedido malformado"))?;
    let allowed = matches!(
        req,
        Request::Bar { .. }
            | Request::BarSend { .. }
            | Request::Pending
            | Request::Confirm { .. }
            | Request::Toggle
    );
    anyhow::ensure!(
        allowed,
        "pedido recusado: comando fora da lista aceita por `bar request`"
    );
    let resp = client::request(&socket_path()?, &req).await?;
    println!("{}", serde_json::to_string(&resp)?);
    Ok(ExitCode::SUCCESS)
}

/// Pedido ao daemon: imprime a mensagem fixa da resposta; erro vira saída != 0.
async fn daemon_message(req: &Request) -> Result<ExitCode> {
    match client::request(&socket_path()?, req).await? {
        Response::Ok { state, message } => {
            match message {
                Some(m) => println!("{m}"),
                None => println!("{state:?}"),
            }
            Ok(ExitCode::SUCCESS)
        }
        resp @ Response::Pending { .. } => {
            println!("{}", serde_json::to_string(&resp)?);
            Ok(ExitCode::SUCCESS)
        }
        Response::Error { message } => {
            eprintln!("erro: {message}");
            Ok(ExitCode::FAILURE)
        }
    }
}

async fn settings(cmd: SettingsCmd) -> Result<ExitCode> {
    let paths = SettingsPaths::from_env();
    match cmd {
        SettingsCmd::Get { json } => {
            let view = omasky_core::settings::view(&paths)
                .await
                .map_err(anyhow::Error::msg)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&view).map_err(anyhow::Error::msg)?
                );
            } else {
                print!("{}", omasky_core::settings::render_text(&view));
            }
            Ok(ExitCode::SUCCESS)
        }
        SettingsCmd::Set { key, value, yes } => {
            match omasky_core::settings::set_value(&paths, &key, &value, yes)
                .map_err(anyhow::Error::msg)?
            {
                SetOutcome::Written { path, notice } => {
                    if let Some(n) = notice {
                        eprintln!("aviso: {n}");
                    }
                    println!("ok: {key} gravado em {}", path.display());
                    Ok(ExitCode::SUCCESS)
                }
                SetOutcome::ConfirmationNeeded { notice } => {
                    eprintln!("aviso: {notice}");
                    eprintln!("nada foi gravado; repita o comando com --yes para confirmar");
                    Ok(ExitCode::FAILURE)
                }
            }
        }
        SettingsCmd::SetKey { id } => {
            let providers_path = config_dir().join("providers.toml");
            let (file, _) = ProvidersFile::load_lenient(&providers_path);
            if file.providers.get(&id).is_some_and(is_claude_cli) {
                anyhow::bail!("o claude-cli usa o login do plano e não aceita chave");
            }
            let key = read_secret(&id)?;
            keyring_set(&id, &key).await?;
            println!("chave de '{id}' guardada no Secret Service");
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn usage_cmd(json: bool) -> Result<()> {
    let path = state_dir().join("usage.json");
    let file = UsageMeter::read(&path);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&file).map_err(anyhow::Error::msg)?
        );
    } else {
        if file.days.is_empty() {
            println!("sem uso registrado");
        }
        for (day, providers) in &file.days {
            for (provider, u) in providers {
                println!(
                    "{day} {provider}: calls={} input_tokens={} output_tokens={}",
                    u.calls, u.input_tokens, u.output_tokens
                );
            }
        }
    }
    Ok(())
}

async fn providers(cmd: ProvidersCmd) -> Result<ExitCode> {
    let providers_path = config_dir().join("providers.toml");
    match &cmd {
        ProvidersCmd::Catalog { json } => {
            let list = omasky_core::settings::catalog();
            if *json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&list).map_err(anyhow::Error::msg)?
                );
            } else {
                for t in &list {
                    println!(
                        "{}: {} [{}] {} {} chave={} {}",
                        t.id,
                        t.name,
                        t.protocol,
                        if t.base_url.is_empty() {
                            "(informe --base-url)"
                        } else {
                            &t.base_url
                        },
                        if t.local { "local" } else { "remoto" },
                        if t.api_key_env.is_empty() {
                            "(nenhuma)"
                        } else {
                            &t.api_key_env
                        },
                        if t.local { "" } else { "REMOTO" }
                    );
                }
            }
            return Ok(ExitCode::SUCCESS);
        }
        ProvidersCmd::Add {
            template,
            id,
            base_url,
            protocol,
            name,
            api_key_env,
            yes,
        } => {
            let paths = SettingsPaths::from_env();
            let opts = AddOptions {
                id: id.clone(),
                base_url: base_url.clone(),
                protocol: protocol.clone(),
                name: name.clone(),
                api_key_env: api_key_env.clone(),
                yes: *yes,
            };
            return match omasky_core::settings::add_provider(&paths, template, &opts)
                .map_err(anyhow::Error::msg)?
            {
                SetOutcome::Written { path, notice } => {
                    if let Some(n) = notice {
                        eprintln!("aviso: {n}");
                    }
                    println!("ok: provider '{template}' gravado em {}", path.display());
                    Ok(ExitCode::SUCCESS)
                }
                SetOutcome::ConfirmationNeeded { notice } => {
                    eprintln!("aviso: {notice}");
                    eprintln!("nada foi gravado; repita o comando com --yes para confirmar");
                    Ok(ExitCode::FAILURE)
                }
            }
        }
        _ => {}
    }
    let (file, warning) = if matches!(cmd, ProvidersCmd::SetKey { .. }) {
        ProvidersFile::load_lenient(&providers_path)
    } else {
        let file = ProvidersFile::load(&providers_path)
            .map_err(|e| anyhow::anyhow!("{}", redact_toml_secrets(&e.to_string())))?;
        (file, None)
    };
    match cmd {
        ProvidersCmd::List => {
            if file.providers.is_empty() {
                println!(
                    "nenhum provider configurado; crie {} (modelo em config/providers.example.toml)",
                    providers_path.display()
                );
            }
            for (id, c) in &file.providers {
                let source = key_source(id, c).await;
                let key = match source {
                    KeySource::Env(v) => format!("chave: variável {v}"),
                    KeySource::File => "chave: arquivo providers.toml".to_string(),
                    KeySource::Keyring => "chave: Secret Service".to_string(),
                    KeySource::Login => "claude -p (login do plano)".to_string(),
                    KeySource::None if c.api_key_env.is_empty() => "sem chave".to_string(),
                    KeySource::None => format!("chave AUSENTE (defina {})", c.api_key_env),
                };
                let (endpoint, no_model) = if is_claude_cli(c) {
                    ("claude -p", "(padrão do plano)")
                } else {
                    (c.base_url.as_str(), "(nenhum)")
                };
                println!(
                    "{id}: {} [{:?}] {endpoint} modelo={} {} {} | {key}",
                    c.name,
                    c.protocol,
                    if c.default_model.is_empty() {
                        no_model
                    } else {
                        &c.default_model
                    },
                    if c.is_local() { "local" } else { "REMOTO" },
                    if c.enabled { "ativo" } else { "desativado" },
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        ProvidersCmd::SetKey { id } => {
            if let Some(w) = warning {
                eprintln!(
                    "aviso: providers.toml não carregou ({w}); a chave será gravada no Secret Service mesmo assim"
                );
            }
            if file.providers.get(&id).is_some_and(is_claude_cli) {
                anyhow::bail!("o claude-cli usa o login do plano e não aceita chave");
            }
            let key = read_secret(&id)?;
            keyring_set(&id, &key).await?;
            println!("chave de '{id}' guardada no Secret Service");
            if let Some(c) = file.providers.get(&id) {
                if c.api_key.is_some() {
                    eprintln!(
                        "aviso: o provider '{id}' tem api_key em providers.toml, que vence o Secret Service; a chave gravada será ignorada"
                    );
                } else if !c.api_key_env.is_empty()
                    && std::env::var(&c.api_key_env)
                        .ok()
                        .is_some_and(|v| !v.trim().is_empty())
                {
                    eprintln!(
                        "aviso: a variável {} (api_key_env) vence o Secret Service; a chave gravada será ignorada",
                        c.api_key_env
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        ProvidersCmd::Models { id } => {
            let cfg = file.get(&id)?;
            anyhow::ensure!(!is_claude_cli(cfg), MSG_NO_MODELS);
            let p = HttpProvider::new(&id, cfg).await?;
            notice(cfg.is_local(), &cfg.base_url, "a consulta de modelos");
            for m in p.models(&CancellationToken::new()).await? {
                println!("{m}");
            }
            Ok(ExitCode::SUCCESS)
        }
        ProvidersCmd::Test { id, model } => {
            let cfg = file.get(&id)?;
            if is_claude_cli(cfg) {
                return test_claude(&id, cfg).await;
            }
            let p = HttpProvider::new(&id, cfg).await?;
            notice(cfg.is_local(), &cfg.base_url, "a mensagem \"ping\"");
            let req = ChatRequest {
                model,
                messages: vec![Message::user("Responda apenas: pong")],
                max_tokens: Some(16),
                ..Default::default()
            };
            let started = std::time::Instant::now();
            let r = p.chat(&req, &CancellationToken::new()).await?;
            println!(
                "ok em {} ms | modelo {} | tokens {:?}/{:?} | resposta: {}",
                started.elapsed().as_millis(),
                r.model,
                r.input_tokens,
                r.output_tokens,
                r.text.trim()
            );
            Ok(ExitCode::SUCCESS)
        }
        ProvidersCmd::Catalog { .. } | ProvidersCmd::Add { .. } => unreachable!(),
    }
}

const MSG_UNCONFIRMED: &str =
    "não consegui confirmar o login do plano; o Omasky não vai usar este provider até confirmar";

/// Teste do `claude-cli` sem consultar o modelo: só `--version` e `auth status`.
async fn test_claude(id: &str, cfg: &ProviderCfg) -> Result<ExitCode> {
    eprintln!("aviso: {}", privacy::CLAUDE_NOTICE);
    let status = ClaudeCli::new(id, cfg)?
        .check(&CancellationToken::new())
        .await?;
    let login = match status.auth {
        AuthState::LoggedIn => "plano",
        AuthState::LoggedOut => "deslogado",
        AuthState::ApiKey => "chave de API",
        AuthState::Unknown => "desconhecido",
    };
    println!("versão: {}", status.version);
    println!("login: {login}");
    println!(
        "teste de conexão sem consultar o modelo: nenhuma frase foi enviada e nada foi gasto do plano"
    );
    if status.auth == AuthState::LoggedIn {
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!(
        "{}",
        match status.auth {
            AuthState::ApiKey => MSG_API_KEY,
            AuthState::Unknown => MSG_UNCONFIRMED,
            _ => MSG_LOGGED_OUT,
        }
    );
    Ok(ExitCode::FAILURE)
}

async fn agents(cmd: AgentsCmd) -> Result<ExitCode> {
    let providers_path = config_dir().join("providers.toml");
    let agents_path = config_dir().join("agents.toml");
    let file = AgentsFile::load(&agents_path).map_err(anyhow::Error::msg)?;
    // `agents ask vision`/`browser` precisam do leitor de tela e do grant que eles mesmos armam.
    let grant = ScreenGrant::new();
    let built = match &cmd {
        AgentsCmd::Ask { id, .. } if screen_agent(id) => {
            build_any_runner_with_vision(
                &providers_path,
                &agents_path,
                Arc::new(ScreenReader::default()),
                grant.clone(),
                None,
            )
            .await
        }
        _ => build_any_runner(&providers_path, &agents_path).await,
    };
    let Some(runner) = built.map_err(anyhow::Error::msg)? else {
        let msg = if file.agents.is_empty() {
            format!(
                "nenhum agente ativo; crie {} (modelo em config/agents.example.toml)",
                agents_path.display()
            )
        } else {
            format!(
                "nenhum agente ativo em {} (todos com enabled = false)",
                agents_path.display()
            )
        };
        if matches!(cmd, AgentsCmd::Ask { .. }) {
            anyhow::bail!(msg);
        }
        println!("{msg}");
        return Ok(ExitCode::SUCCESS);
    };
    match cmd {
        AgentsCmd::List => {
            for (id, a) in &file.agents {
                match runner.describe(id).filter(|_| a.enabled) {
                    Some(i) => println!(
                        "{id}: provider={} modelo={} {} ferramentas=[{}]",
                        i.provider,
                        i.model,
                        if i.remote { "remoto" } else { "local" },
                        a.allowed_tools.join(", ")
                    ),
                    None => println!("{id}: desativado"),
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        AgentsCmd::Ask {
            id,
            text,
            confirm_screen,
        } => {
            let Some(info) = runner.describe(&id).filter(|_| runner.has_agent(&id)) else {
                anyhow::bail!("agente '{id}' não existe ou está desativado em agents.toml");
            };
            // Falha antes de qualquer captura: o `grant` só é armado depois desta checagem.
            let _grant = screen_agent(&id)
                .then(|| {
                    anyhow::ensure!(
                        !info.remote || confirm_screen,
                        "o agente '{id}' usa o provider REMOTO '{}': o texto da tela sairia da máquina; repita com --confirm-screen para autorizar",
                        info.provider
                    );
                    eprintln!(
                        "aviso: leitura de tela: o texto extraído por OCR vai ao provider '{}' ({})",
                        info.provider,
                        if info.remote { "REMOTO" } else { "local" }
                    );
                    Ok(grant.arm(ScreenTarget::Screen))
                })
                .transpose()?;
            let (providers, warning) = ProvidersFile::load_lenient(&providers_path);
            if let Some(w) = warning {
                eprintln!("aviso: providers.toml: {w}");
            }
            let providers = Some(providers);
            let claude = |provider: &str| {
                providers
                    .as_ref()
                    .is_some_and(|p| p.get(provider).is_ok_and(is_claude_cli))
            };
            if claude(&info.provider) {
                eprintln!("aviso: {}", privacy::CLAUDE_NOTICE);
            }
            eprintln!(
                "aviso: o texto será enviado ao provider '{}' (modelo {}, {})",
                info.provider,
                info.model,
                if info.remote { "REMOTO" } else { "local" }
            );
            let outcome = runner
                .run(&id, &text, &CancellationToken::new())
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!("{}", outcome.text);
            for a in outcome.agents.iter().filter(|a| a.agent != id) {
                if claude(&a.provider) && !claude(&info.provider) {
                    eprintln!("aviso: {}", privacy::CLAUDE_NOTICE);
                }
                eprintln!(
                    "aviso: o agente '{}' usou o provider '{}' (modelo {}, {})",
                    a.agent,
                    a.provider,
                    a.model,
                    if a.remote { "REMOTO" } else { "local" }
                );
            }
            for t in &outcome.tools {
                eprintln!(
                    "ferramenta: {} ({}) {}",
                    t.tool,
                    t.agent,
                    if t.ok { "ok" } else { "falhou" }
                );
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn notice(local: bool, url: &str, what: &str) {
    if local {
        eprintln!("processamento local: {what} vai para {url}");
    } else {
        eprintln!("aviso: {what} será enviada ao serviço remoto {url}");
    }
}

fn read_secret(id: &str) -> Result<Secret> {
    use std::io::{BufRead, IsTerminal, Write};
    let tty = std::io::stdin().is_terminal();
    if tty {
        eprint!("chave de '{id}' (não aparece na tela): ");
        let _ = std::io::stderr().flush();
        let _ = std::process::Command::new("stty").arg("-echo").status();
    }
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    if tty {
        let _ = std::process::Command::new("stty").arg("echo").status();
        eprintln!();
    }
    read?;
    let key = line.trim();
    anyhow::ensure!(!key.is_empty(), "chave vazia");
    Secret::new(key).map_err(|e| anyhow::anyhow!("{e}"))
}

async fn discover(json: bool, cmd: DiscoverCmd) -> Result<ExitCode> {
    let d = Discovery::default();
    let show = |value: serde_json::Value, line: &dyn Fn(&serde_json::Value) -> String| {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_default()
            );
        } else if let Some(items) = value.as_array() {
            for i in items {
                println!("{}", line(i));
            }
        }
    };
    let s = |v: &serde_json::Value, k: &str| v[k].as_str().unwrap_or("").to_string();
    match cmd {
        DiscoverCmd::Commands { query, limit } => {
            let v = d.commands(query.as_deref().unwrap_or(""), limit).await?;
            show(serde_json::to_value(v)?, &|c| {
                format!("{} {} - {}", s(c, "route"), s(c, "args"), s(c, "summary"))
            });
        }
        DiscoverCmd::Command { route } => {
            let c = d.command_details(&route).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&c)?);
            } else {
                println!("{} {}\n{}", c.route, c.args, c.summary);
                if c.requires_sudo {
                    println!("(exige sudo)");
                }
                for e in &c.examples {
                    println!("  exemplo: {e}");
                }
            }
        }
        DiscoverCmd::Shortcuts { query, limit } => {
            let v = d.shortcuts(query.as_deref().unwrap_or(""), limit).await?;
            show(serde_json::to_value(v)?, &|x| {
                format!("{} -> {}", s(x, "keys"), s(x, "action"))
            });
        }
        DiscoverCmd::Apps { query, limit } => {
            let v = d.applications(query.as_deref().unwrap_or(""), limit);
            show(serde_json::to_value(v)?, &|x| {
                format!("{} ({})", s(x, "name"), s(x, "id"))
            });
        }
        DiscoverCmd::Themes => {
            let v = d.themes().await?;
            show(serde_json::to_value(v)?, &|x| {
                x.as_str().unwrap_or("").to_string()
            });
        }
        DiscoverCmd::Plugins => {
            let v = d.plugins();
            show(serde_json::to_value(v)?, &|x| {
                format!(
                    "{} ({}) - {}",
                    s(x, "name"),
                    s(x, "id"),
                    s(x, "description")
                )
            });
        }
        DiscoverCmd::Monitors => show(serde_json::Value::Array(d.monitors().await?), &|x| {
            x.to_string()
        }),
        DiscoverCmd::Workspaces => show(serde_json::Value::Array(d.workspaces().await?), &|x| {
            x.to_string()
        }),
        DiscoverCmd::Windows => show(serde_json::Value::Array(d.windows().await?), &|x| {
            x.to_string()
        }),
    }
    Ok(ExitCode::SUCCESS)
}
