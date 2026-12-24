//! Leitura e envio literal ao tmux, sempre por `argv` direto e sem shell.
//!
//! Alvo, linhas e texto são validados antes de qualquer execução; erros são fixos e nunca
//! repetem stderr, alvo inválido ou texto.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::guard::{ScreenGuard, SystemGuard};

use crate::{HandsError, sanitize_output};

pub const MAX_TMUX_BYTES: usize = 16 * 1024;
pub const MAX_TMUX_CHARS: usize = 4000;
pub const MAX_LINES: u16 = 500;
pub const DEFAULT_LINES: u16 = 200;
const MAX_TEXT_CHARS: usize = 500;
const EMPTY: &str = "(sem texto)";

pub fn valid_target(target: &str) -> bool {
    if !(1..=64).contains(&target.len()) {
        return false;
    }
    if let Some(rest) = target.strip_prefix('%') {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    !target.starts_with('-')
        && target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Texto permitido em `tmux_send`: 1 a 500 caracteres, sem NUL/controle fora de `\n`/`\t`.
pub fn valid_text(text: &str) -> bool {
    let n = text.chars().count();
    (1..=MAX_TEXT_CHARS).contains(&n)
        && text
            .chars()
            .all(|c| !c.is_control() || matches!(c, '\n' | '\t'))
}

/// `tmux capture-pane -p -t <alvo> -S -<linhas>`; alvo já validado quando vem daqui.
pub fn capture_argv(target: &str, lines: u16) -> Result<Vec<String>, HandsError> {
    if !valid_target(target) {
        return Err(HandsError::Failed("alvo do tmux inválido".into()));
    }
    if !(1..=MAX_LINES).contains(&lines) {
        return Err(HandsError::Failed("linhas do tmux fora de 1 a 500".into()));
    }
    Ok(vec![
        "tmux".into(),
        "capture-pane".into(),
        "-p".into(),
        "-t".into(),
        target.into(),
        "-S".into(),
        format!("-{lines}"),
    ])
}

/// `tmux send-keys -t <alvo> -l -- <texto>`; `--` protege texto iniciado por `-`.
pub fn send_argv(target: &str, text: &str) -> Result<Vec<String>, HandsError> {
    if !valid_target(target) {
        return Err(HandsError::Failed("alvo do tmux inválido".into()));
    }
    if !valid_text(text) {
        return Err(HandsError::Failed("texto do tmux inválido".into()));
    }
    Ok(vec![
        "tmux".into(),
        "send-keys".into(),
        "-t".into(),
        target.into(),
        "-l".into(),
        "--".into(),
        text.into(),
    ])
}

fn resolve_in_path(name: &str) -> PathBuf {
    std::env::var_os("PATH")
        .and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|d| d.join(name))
                .find(|p| p.is_absolute() && p.is_file())
        })
        .unwrap_or_else(|| PathBuf::from(name))
}

#[async_trait]
pub trait Tmux: Send + Sync {
    async fn capture(
        &self,
        target: Option<&str>,
        lines: u16,
        token: &CancellationToken,
    ) -> Result<String, HandsError>;
    async fn send(
        &self,
        target: Option<&str>,
        text: &str,
        token: &CancellationToken,
    ) -> Result<(), HandsError>;
}

pub struct SystemTmux {
    pub bin: PathBuf,
    pub timeout: Duration,
    pub max_bytes: usize,
    pub max_chars: usize,
    pub guard: Arc<dyn ScreenGuard>,
}

impl Default for SystemTmux {
    fn default() -> Self {
        Self {
            bin: resolve_in_path("tmux"),
            timeout: Duration::from_secs(5),
            max_bytes: MAX_TMUX_BYTES,
            max_chars: MAX_TMUX_CHARS,
            guard: Arc::new(SystemGuard::default()),
        }
    }
}

/// Desligado: toda operação falha.
pub struct UnavailableTmux;

#[async_trait]
impl Tmux for UnavailableTmux {
    async fn capture(
        &self,
        _target: Option<&str>,
        _lines: u16,
        _token: &CancellationToken,
    ) -> Result<String, HandsError> {
        Err(HandsError::Unavailable("tmux desligado".into()))
    }

    async fn send(
        &self,
        _target: Option<&str>,
        _text: &str,
        _token: &CancellationToken,
    ) -> Result<(), HandsError> {
        Err(HandsError::Unavailable("tmux desligado".into()))
    }
}

struct RawOutput {
    stdout: Vec<u8>,
}

async fn run(
    bin: &PathBuf,
    args: &[String],
    capture_stdout: bool,
    max: usize,
    timeout: Duration,
    token: &CancellationToken,
) -> Result<RawOutput, HandsError> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(if capture_stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => HandsError::Unavailable("tmux".into()),
        _ => HandsError::Failed("não foi possível iniciar o tmux".into()),
    })?;
    let run = async move {
        let mut child = child;
        let mut buf = Vec::new();
        if let Some(mut out) = child.stdout.take() {
            (&mut out)
                .take(max as u64 + 1)
                .read_to_end(&mut buf)
                .await
                .map_err(|_| HandsError::Failed("falha ao ler a saída do tmux".into()))?;
            if buf.len() > max {
                buf.truncate(max);
            }
            tokio::io::copy(&mut out, &mut tokio::io::sink())
                .await
                .map_err(|_| HandsError::Failed("falha ao ler a saída do tmux".into()))?;
        }
        let status = child
            .wait()
            .await
            .map_err(|_| HandsError::Failed("falha ao esperar o tmux".into()))?;
        if status.success() {
            Ok(RawOutput { stdout: buf })
        } else {
            Err(HandsError::Failed("o tmux falhou".into()))
        }
    };
    tokio::select! {
        _ = token.cancelled() => Err(HandsError::Cancelled),
        r = tokio::time::timeout(timeout, run) => r.unwrap_or(Err(HandsError::Timeout)),
    }
}

impl SystemTmux {
    async fn resolve_target(
        &self,
        target: Option<&str>,
        token: &CancellationToken,
    ) -> Result<String, HandsError> {
        if let Some(t) = target {
            if !valid_target(t) {
                return Err(HandsError::Failed("alvo do tmux inválido".into()));
            }
            return Ok(t.to_string());
        }
        let args = [
            "display-message".to_string(),
            "-p".to_string(),
            "#{pane_id}".to_string(),
        ];
        let out = run(&self.bin, &args, true, 64, self.timeout, token).await?;
        let text = String::from_utf8_lossy(&out.stdout);
        let id = text.trim();
        if id.starts_with('%') && valid_target(id) {
            Ok(id.to_string())
        } else {
            Err(HandsError::Failed(
                "não foi possível identificar o painel do tmux".into(),
            ))
        }
    }
}

#[async_trait]
impl Tmux for SystemTmux {
    async fn capture(
        &self,
        target: Option<&str>,
        lines: u16,
        token: &CancellationToken,
    ) -> Result<String, HandsError> {
        self.guard
            .check(token)
            .await
            .map_err(HandsError::Blocked)?;
        let target = self.resolve_target(target, token).await?;
        let argv = capture_argv(&target, lines)?;
        let out = run(
            &self.bin,
            &argv[1..],
            true,
            self.max_bytes,
            self.timeout,
            token,
        )
        .await?;
        let text = sanitize_output(&String::from_utf8_lossy(&out.stdout), self.max_chars);
        if text.is_empty() {
            Ok(EMPTY.to_string())
        } else {
            Ok(text)
        }
    }

    async fn send(
        &self,
        target: Option<&str>,
        text: &str,
        token: &CancellationToken,
    ) -> Result<(), HandsError> {
        self.guard
            .check(token)
            .await
            .map_err(HandsError::Blocked)?;
        let target = self.resolve_target(target, token).await?;
        let argv = send_argv(&target, text)?;
        run(
            &self.bin,
            &argv[1..],
            false,
            self.max_bytes,
            self.timeout,
            token,
        )
        .await
        .map(|_| ())
    }
}

/// Resultado do envio verificado ao tmux.
pub enum SendVerified {
    /// Enviado; `Some(true)` se a saída mudou, `Some(false)` se não, `None` sem verificação.
    Sent(Option<bool>),
    /// O painel tem senha/pagamento (ou está vazio/indisponível): nada foi enviado.
    SensitiveRefused,
}

/// Captura o painel antes (recusa se houver senha/pagamento), envia e recaptura para comparar.
/// Nunca devolve o conteúdo nos erros.
pub async fn send_verified(
    tmux: &dyn Tmux,
    target: Option<&str>,
    text: &str,
    token: &CancellationToken,
) -> Result<SendVerified, HandsError> {
    let before = tmux.capture(target, DEFAULT_LINES, token).await?;
    if crate::act::refuses(None, &before) {
        return Ok(SendVerified::SensitiveRefused);
    }
    tmux.send(target, text, token).await?;
    let changed = tmux
        .capture(target, DEFAULT_LINES, token)
        .await
        .ok()
        .map(|after| after != before);
    Ok(SendVerified::Sent(changed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::ScreenBlocked;
    use omasky_testutil::fake_bin;

    struct Allow;
    #[async_trait]
    impl ScreenGuard for Allow {
        async fn check(&self, _token: &CancellationToken) -> Result<(), ScreenBlocked> {
            Ok(())
        }
    }

    struct Block;
    #[async_trait]
    impl ScreenGuard for Block {
        async fn check(&self, _token: &CancellationToken) -> Result<(), ScreenBlocked> {
            Err(ScreenBlocked::Locked)
        }
    }

    fn tmux(bin: PathBuf, guard: Arc<dyn ScreenGuard>) -> SystemTmux {
        SystemTmux {
            bin,
            timeout: Duration::from_secs(2),
            max_bytes: MAX_TMUX_BYTES,
            max_chars: MAX_TMUX_CHARS,
            guard,
        }
    }

    #[test]
    fn capture_e_send_argv_exatos() {
        assert_eq!(
            capture_argv("%3", 200).unwrap(),
            ["tmux", "capture-pane", "-p", "-t", "%3", "-S", "-200"]
        );
        assert_eq!(
            capture_argv("sessao.1", 1).unwrap(),
            ["tmux", "capture-pane", "-p", "-t", "sessao.1", "-S", "-1"]
        );
        assert_eq!(
            send_argv("%3", "echo oi").unwrap(),
            ["tmux", "send-keys", "-t", "%3", "-l", "--", "echo oi"]
        );
    }

    #[test]
    fn alvo_linhas_e_texto_invalidos_recusam() {
        for bad in ["-x", "; rm", "a b", "", "%", "%a", &"a".repeat(65), &format!("%{}", "1".repeat(64))] {
            assert!(capture_argv(bad, 10).is_err(), "{bad:?}");
            assert!(send_argv(bad, "ok").is_err(), "{bad:?}");
        }
        assert!(capture_argv("%1", 0).is_err());
        assert!(capture_argv("%1", 501).is_err());
        assert!(send_argv("%1", "").is_err());
        assert!(send_argv("%1", &"a".repeat(501)).is_err());
        assert!(send_argv("%1", "a\0b").is_err());
        assert!(send_argv("%1", "a\u{1b}b").is_err());
        assert!(send_argv("%1", "linha\noutra\tok").is_ok());
        assert!(send_argv("%1", "-comeca-com-hifen").is_ok());
    }

    #[tokio::test]
    async fn captura_limita_sanitiza_e_nao_ecoa_erro() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let log = p.join("log");
        let bin = fake_bin(
            p,
            "tmux",
            &format!(
                "printf '%s\\n' \"$@\" > {}\nprintf 'ok\\033[31m\\001\\n\\n\\n{}\n'\n",
                log.display(),
                "x".repeat(5000)
            ),
        );
        let t = tmux(bin, Arc::new(Allow));
        let out = t
            .capture(Some("%2"), 200, &CancellationToken::new())
            .await
            .unwrap();
        assert!(out.starts_with("ok[31m\n\nxxx"), "{out}");
        assert!(out.ends_with("…(truncado)"), "{out}");
        assert_eq!(out.chars().count(), 4000 + "…(truncado)".chars().count());
        let argv = std::fs::read_to_string(&log).unwrap();
        assert_eq!(argv, "capture-pane\n-p\n-t\n%2\n-S\n-200\n");
    }

    #[tokio::test]
    async fn alvo_padrao_resolve_painel_ativo() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let log = p.join("log");
        let bin = fake_bin(
            p,
            "tmux",
            &format!(
                "echo \"$*\" >> {}\nif [ \"$1\" = display-message ]; then echo '%7'; else echo conteudo; fi",
                log.display()
            ),
        );
        let t = tmux(bin, Arc::new(Allow));
        let out = t
            .capture(None, DEFAULT_LINES, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, "conteudo");
        let log = std::fs::read_to_string(log).unwrap();
        assert_eq!(
            log,
            "display-message -p #{pane_id}\ncapture-pane -p -t %7 -S -200\n"
        );
    }

    #[tokio::test]
    async fn erro_e_ausente_sao_fixos_sem_vazar_texto() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_bin(dir.path(), "tmux", "echo 'SEGREDO-TXT' >&2\nexit 1");
        let t = tmux(bin, Arc::new(Allow));
        let e = t
            .send(Some("%1"), "SEGREDO-TXT", &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(!e.to_string().contains("SEGREDO"), "{e}");
        let mut t = tmux(dir.path().join("nao-existe"), Arc::new(Allow));
        t.bin = dir.path().join("nao-existe");
        let e = t
            .capture(Some("%1"), 10, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Unavailable(_)), "{e:?}");
    }

    #[tokio::test]
    async fn send_passa_pela_guarda_antes_de_executar() {
        let dir = tempfile::tempdir().unwrap();
        let marca = dir.path().join("rodou");
        let bin = fake_bin(
            dir.path(),
            "tmux",
            &format!("touch {}\necho ok", marca.display()),
        );
        let t = tmux(bin, Arc::new(Block));
        let e = t
            .send(Some("%1"), "oi", &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Blocked(ScreenBlocked::Locked)));
        assert!(!marca.exists());
    }

    #[tokio::test]
    async fn unavailable_erra_sem_executar() {
        assert!(matches!(
            UnavailableTmux
                .capture(Some("%1"), 10, &CancellationToken::new())
                .await,
            Err(HandsError::Unavailable(_))
        ));
        assert!(matches!(
            UnavailableTmux
                .send(Some("%1"), "oi", &CancellationToken::new())
                .await,
            Err(HandsError::Unavailable(_))
        ));
    }
}
