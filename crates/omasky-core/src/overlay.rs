//! Host do overlay na tela: supervisiona um único processo `qs -p <pasta>` (a gota).
//!
//! O host só toca o filho que ele mesmo criou (o `Child` fica com a tarefa-observadora), nunca
//! usa shell e não busca processos por nome. A lista de variáveis de ambiente é fechada.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use omasky_intents::Lang;
use thiserror::Error;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

/// Binários de `qs` procurados no PATH, em ordem.
const QS_NAMES: [&str; 2] = ["qs", "quickshell"];
/// `kill` de caminho fixo (nunca resolvido pelo PATH).
const KILL_BINS: [&str; 2] = ["/usr/bin/kill", "/bin/kill"];
/// Tempo que o filho tem para sair depois do TERM, antes do `start_kill`.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// Saída antes disso conta como falha de inicialização (só o status é registrado).
const EARLY_EXIT: Duration = Duration::from_secs(5);

/// Variáveis herdadas pelo renderizador; chaves de provider nunca estão aqui.
pub const ENV_ALLOWED: [&str; 9] = [
    "HOME",
    "PATH",
    "XDG_RUNTIME_DIR",
    "WAYLAND_DISPLAY",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "LANG",
];

#[derive(Debug, Error)]
pub enum OverlayError {
    #[error("overlay não instalado; rode `omasky overlay install`")]
    NotInstalled,
    #[error("o Quickshell (qs) não foi encontrado no PATH")]
    QsMissing,
    #[error("não foi possível iniciar o overlay")]
    Spawn,
}

/// Processo do overlay em execução; o fake dos testes implementa este trait.
#[async_trait]
pub trait OverlayProcess: Send {
    /// Espera o processo terminar sozinho.
    async fn wait(&mut self);
    /// Pede a parada (TERM e, se preciso, kill) e só volta com o processo encerrado.
    async fn stop(&mut self);
}

/// Processo iniciado por um `OverlayLauncher`.
pub struct Running(Box<dyn OverlayProcess>);

impl Running {
    pub fn new(process: impl OverlayProcess + 'static) -> Self {
        Self(Box::new(process))
    }
}

#[async_trait]
pub trait OverlayLauncher: Send + Sync {
    async fn start(&self) -> Result<Running, OverlayError>;
}

/// Instância viva: a tarefa-observadora é dona do processo.
struct Instance {
    stop: CancellationToken,
    observer: tokio::task::JoinHandle<()>,
}

pub struct OverlayHost {
    launcher: Arc<dyn OverlayLauncher>,
    /// Mantido durante o spawn e a parada: nunca há duas instâncias.
    slot: Mutex<Option<Instance>>,
    on: watch::Sender<bool>,
}

impl OverlayHost {
    pub fn new(launcher: Arc<dyn OverlayLauncher>) -> Self {
        Self {
            launcher,
            slot: Mutex::new(None),
            on: watch::channel(false).0,
        }
    }

    pub fn is_on(&self) -> bool {
        *self.on.borrow()
    }

    /// Cada troca de estado (ligou, desligou, morreu) chega aqui.
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.on.subscribe()
    }

    /// Liga o overlay. `Ok(true)`: iniciou agora; `Ok(false)`: já estava ligado.
    pub async fn on(&self) -> Result<bool, OverlayError> {
        let mut slot = self.slot.lock().await;
        if slot.as_ref().is_some_and(|i| !i.observer.is_finished()) {
            return Ok(false);
        }
        let Running(mut process) = self.launcher.start().await?;
        let stop = CancellationToken::new();
        let (token, on) = (stop.clone(), self.on.clone());
        let observer = tokio::spawn(async move {
            tokio::select! {
                () = process.wait() => {}
                () = token.cancelled() => process.stop().await,
            }
            on.send_replace(false);
        });
        self.on.send_replace(true);
        *slot = Some(Instance { stop, observer });
        Ok(true)
    }

    /// Desliga o overlay. `false`: não havia processo vivo (no-op).
    pub async fn off(&self) -> bool {
        // O lock fica até o processo parar: um `on` concorrente espera, sem segunda instância.
        let mut slot = self.slot.lock().await;
        let Some(instance) = slot.take() else {
            return false;
        };
        let was_running = !instance.observer.is_finished();
        instance.stop.cancel();
        let _ = instance.observer.await;
        was_running
    }

    pub async fn shutdown(&self) {
        self.off().await;
    }
}

/// Recusa pasta ausente, sem `shell.qml` regular, ou pasta/arquivo que sejam symlink.
pub fn check_dir(dir: &Path) -> Result<(), OverlayError> {
    // `symlink_metadata` não segue o link: symlink nunca é `is_dir` nem `is_file`.
    let is_dir = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    let is_file = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
    if is_dir(dir) && is_file(&dir.join("shell.qml")) {
        Ok(())
    } else {
        Err(OverlayError::NotInstalled)
    }
}

fn lang_tag(lang: Lang) -> &'static str {
    match lang {
        Lang::PtBr => "pt-BR",
        Lang::EnUs => "en-US",
    }
}

/// Comando do renderizador: argv fixo, sem shell, ambiente limpo, grupo de processos próprio.
pub fn build_command(qs: &Path, dir: &Path, bin: &Path, lang: Lang) -> Command {
    command_with(|k| std::env::var_os(k), qs, dir, bin, lang)
}

fn command_with(
    env: impl Fn(&str) -> Option<OsString>,
    qs: &Path,
    dir: &Path,
    bin: &Path,
    lang: Lang,
) -> Command {
    let mut cmd = Command::new(qs);
    cmd.arg("-p").arg(dir).env_clear();
    for key in ENV_ALLOWED {
        if let Some(value) = env(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("OMASKY_OVERLAY_BIN", bin)
        .env("OMASKY_OVERLAY_LANG", lang_tag(lang))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    cmd
}

/// Lançador real: `qs -p <pasta>`.
pub struct QsLauncher {
    qs: PathBuf,
    dir: PathBuf,
    exe: PathBuf,
    lang: Lang,
}

impl QsLauncher {
    /// Acha o `qs` (ou `quickshell`) por caminho absoluto no PATH e usa o próprio executável.
    pub fn resolve(dir: PathBuf, lang: Lang) -> Result<Self, OverlayError> {
        let paths = std::env::var_os("PATH").ok_or(OverlayError::QsMissing)?;
        let qs = QS_NAMES
            .iter()
            .flat_map(|name| std::env::split_paths(&paths).map(move |d| d.join(name)))
            .find(|p| p.is_absolute() && p.is_file())
            .ok_or(OverlayError::QsMissing)?;
        let exe = std::env::current_exe().map_err(|_| OverlayError::Spawn)?;
        Ok(Self::with_bin(qs, dir, exe, lang))
    }

    pub fn with_bin(qs: PathBuf, dir: PathBuf, exe: PathBuf, lang: Lang) -> Self {
        Self { qs, dir, exe, lang }
    }
}

#[async_trait]
impl OverlayLauncher for QsLauncher {
    async fn start(&self) -> Result<Running, OverlayError> {
        check_dir(&self.dir)?;
        let child = build_command(&self.qs, &self.dir, &self.exe, self.lang)
            .spawn()
            .map_err(|_| OverlayError::Spawn)?;
        Ok(Running::new(QsProcess {
            child,
            started: Instant::now(),
        }))
    }
}

struct QsProcess {
    child: Child,
    started: Instant,
}

/// `kill -<sinal> -- -<pgid>` com o `kill` de caminho fixo; o grupo é o do filho que criamos.
async fn signal_group(signal: &str, pgid: u32) {
    let Some(kill) = KILL_BINS.iter().find(|k| Path::new(k).exists()) else {
        return;
    };
    let _ = Command::new(kill)
        .args([signal, "--"])
        .arg(format!("-{pgid}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

#[async_trait]
impl OverlayProcess for QsProcess {
    async fn wait(&mut self) {
        if let Ok(status) = self.child.wait().await
            && self.started.elapsed() < EARLY_EXIT
        {
            tracing::warn!("o overlay terminou logo após iniciar (status: {status})");
        }
    }

    async fn stop(&mut self) {
        // `id()` só vale com o filho não colhido; depois de colhido, o pid pode ser reaproveitado.
        if let Some(pid) = self.child.id() {
            signal_group("-TERM", pid).await;
        }
        if tokio::time::timeout(STOP_WAIT, self.child.wait())
            .await
            .is_err()
        {
            if let Some(pid) = self.child.id() {
                signal_group("-KILL", pid).await;
            }
            let _ = self.child.start_kill();
            let _ = self.child.wait().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    use omasky_intents::Lang;

    use super::*;

    const NOT_INSTALLED: &str = "overlay não instalado; rode `omasky overlay install`";

    fn fake_env(key: &str) -> Option<OsString> {
        match key {
            "HOME" => Some("/home/u".into()),
            "PATH" => Some("/usr/bin".into()),
            "WAYLAND_DISPLAY" => Some("wayland-1".into()),
            "OPENAI_API_KEY" => Some("segredo-1".into()),
            "ANTHROPIC_API_KEY" => Some("segredo-2".into()),
            "EDITOR" => Some("vim".into()),
            _ => None,
        }
    }

    // T37 (CA37)
    #[test]
    fn comando_do_qs_tem_argv_fixo_e_ambiente_limpo() {
        let cmd = command_with(
            fake_env,
            Path::new("/usr/bin/qs"),
            Path::new("/d/overlay"),
            Path::new("/usr/bin/omasky"),
            Lang::PtBr,
        );
        let std_cmd = cmd.as_std();
        assert_eq!(std_cmd.get_program(), "/usr/bin/qs");
        let args: Vec<_> = std_cmd.get_args().collect();
        assert_eq!(args, ["-p", "/d/overlay"]);
        let envs: Vec<(String, String)> = std_cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )
            })
            .collect();
        for (k, _) in &envs {
            assert!(
                ENV_ALLOWED.contains(&k.as_str()) || k.starts_with("OMASKY_OVERLAY_"),
                "{k}"
            );
        }
        let get = |k: &str| envs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("HOME"), Some("/home/u"));
        assert_eq!(get("WAYLAND_DISPLAY"), Some("wayland-1"));
        assert_eq!(get("OMASKY_OVERLAY_BIN"), Some("/usr/bin/omasky"));
        assert_eq!(get("OMASKY_OVERLAY_LANG"), Some("pt-BR"));
        assert_eq!(get("LANG"), None, "ausente no pai, ausente no filho");
        for proibido in ["OPENAI_API_KEY", "ANTHROPIC_API_KEY", "EDITOR"] {
            assert_eq!(get(proibido), None, "{proibido} não pode ser herdada");
        }
        let en = command_with(
            fake_env,
            Path::new("/usr/bin/qs"),
            Path::new("/d/overlay"),
            Path::new("/usr/bin/omasky"),
            Lang::EnUs,
        );
        let lang = en
            .as_std()
            .get_envs()
            .find(|(k, _)| *k == "OMASKY_OVERLAY_LANG");
        assert_eq!(
            lang.and_then(|(_, v)| v),
            Some(std::ffi::OsStr::new("en-US"))
        );
        assert!(
            format!("{:?}", cmd.as_std()).starts_with("env -i"),
            "o ambiente do pai não pode vazar: {:?}",
            cmd.as_std()
        );
    }

    /// Cria `dir/shell.qml` sem escrever em disco por código do host (copia um arquivo comum).
    fn put_shell(dir: &Path) {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        std::fs::copy(src, dir.join("shell.qml")).unwrap();
    }

    // T38 (CA38)
    #[test]
    fn pasta_sem_shell_qml_ou_symlink_e_recusada() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let recusa = |p: &PathBuf| {
            let e = check_dir(p).unwrap_err();
            assert!(matches!(e, OverlayError::NotInstalled), "{p:?}");
            assert_eq!(e.to_string(), NOT_INSTALLED);
        };
        // Pasta ausente.
        recusa(&root.join("nao-existe"));
        // Pasta sem `shell.qml`.
        let vazia = root.join("vazia");
        std::fs::create_dir(&vazia).unwrap();
        recusa(&vazia);
        // `shell.qml` que é pasta.
        let falso = root.join("falso");
        std::fs::create_dir_all(falso.join("shell.qml")).unwrap();
        recusa(&falso);
        // Pasta que é symlink para uma pasta boa.
        let boa = root.join("boa");
        std::fs::create_dir(&boa).unwrap();
        put_shell(&boa);
        check_dir(&boa).expect("pasta boa");
        let link = root.join("link");
        symlink(&boa, &link).unwrap();
        recusa(&link);
        // `shell.qml` que é symlink.
        let com_link = root.join("com_link");
        std::fs::create_dir(&com_link).unwrap();
        symlink(boa.join("shell.qml"), com_link.join("shell.qml")).unwrap();
        recusa(&com_link);
    }

    // T39 (CA39)
    #[test]
    fn host_so_sinaliza_o_proprio_filho() {
        let fonte = include_str!("overlay.rs");
        // As agulhas são montadas aqui para o próprio teste não as conter por inteiro.
        let proibidos = [
            ["pk", "ill"].concat(),
            ["kill", "all"].concat(),
            ["pid", "of"].concat(),
            ["sh", " -c"].concat(),
        ];
        for p in proibidos {
            assert!(!fonte.contains(&p), "overlay.rs não pode conter `{p}`");
        }
    }
}
