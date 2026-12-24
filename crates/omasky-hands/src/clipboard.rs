//! Leitura da seleção primária no Wayland (`wl-paste --primary`), sem gravar nada.
//!
//! Passa pela guarda de tela e nunca repete stderr nem o texto selecionado em erros.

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

pub const MAX_CLIPBOARD_BYTES: usize = 16 * 1024;
pub const MAX_CLIPBOARD_CHARS: usize = 4000;
const EMPTY: &str = "não há texto selecionado";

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
pub trait Clipboard: Send + Sync {
    async fn read_primary(&self, token: &CancellationToken) -> Result<String, HandsError>;
}

pub struct SystemClipboard {
    pub wl_paste: PathBuf,
    pub timeout: Duration,
    pub max_bytes: usize,
    pub max_chars: usize,
    pub guard: Arc<dyn ScreenGuard>,
}

impl Default for SystemClipboard {
    fn default() -> Self {
        Self {
            wl_paste: resolve_in_path("wl-paste"),
            timeout: Duration::from_secs(5),
            max_bytes: MAX_CLIPBOARD_BYTES,
            max_chars: MAX_CLIPBOARD_CHARS,
            guard: Arc::new(SystemGuard::default()),
        }
    }
}

/// Desligado: toda leitura falha com erro fixo.
pub struct UnavailableClipboard;

#[async_trait]
impl Clipboard for UnavailableClipboard {
    async fn read_primary(&self, _token: &CancellationToken) -> Result<String, HandsError> {
        Err(HandsError::Unavailable("wl-paste".into()))
    }
}

#[async_trait]
impl Clipboard for SystemClipboard {
    async fn read_primary(&self, token: &CancellationToken) -> Result<String, HandsError> {
        self.guard
            .check(token)
            .await
            .map_err(HandsError::Blocked)?;
        let mut cmd = Command::new(&self.wl_paste);
        cmd.args(["--primary", "--no-newline"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => HandsError::Unavailable("wl-paste".into()),
            _ => HandsError::Failed("não foi possível iniciar o wl-paste".into()),
        })?;
        let run = async move {
            let Some(mut out) = child.stdout.take() else {
                return Err(HandsError::Failed("falha ao ler a seleção".into()));
            };
            let mut buf = Vec::new();
            let cap = self.max_bytes as u64;
            (&mut out)
                .take(cap)
                .read_to_end(&mut buf)
                .await
                .map_err(|_| HandsError::Failed("falha ao ler a seleção".into()))?;
            tokio::io::copy(&mut out, &mut tokio::io::sink())
                .await
                .map_err(|_| HandsError::Failed("falha ao ler a seleção".into()))?;
            let status = child
                .wait()
                .await
                .map_err(|_| HandsError::Failed("falha ao esperar o wl-paste".into()))?;
            if !status.success() {
                return Err(HandsError::Failed("o wl-paste falhou".into()));
            }
            let text = sanitize_output(&String::from_utf8_lossy(&buf), self.max_chars);
            if text.is_empty() {
                Ok(EMPTY.to_string())
            } else {
                Ok(text)
            }
        };
        tokio::select! {
            _ = token.cancelled() => Err(HandsError::Cancelled),
            r = tokio::time::timeout(self.timeout, run) => r.unwrap_or(Err(HandsError::Timeout)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::ScreenBlocked;
    use omasky_testutil::fake_bin;
    use std::path::Path;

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
            Err(ScreenBlocked::DpmsOff)
        }
    }

    fn clip(p: &Path, script: &str, guard: Arc<dyn ScreenGuard>) -> SystemClipboard {
        SystemClipboard {
            wl_paste: fake_bin(p, "wl-paste", script),
            timeout: Duration::from_secs(2),
            max_bytes: MAX_CLIPBOARD_BYTES,
            max_chars: MAX_CLIPBOARD_CHARS,
            guard,
        }
    }

    #[tokio::test]
    async fn le_primaria_com_argv_exato_e_limpa() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("argv");
        let c = clip(
            dir.path(),
            &format!(
                "printf '%s\\n' \"$@\" > {}\nprintf 'oi\\033[31m\\001\\n\\n\\nSEGREDO\\n'\n",
                log.display()
            ),
            Arc::new(Allow),
        );
        let out = c.read_primary(&CancellationToken::new()).await.unwrap();
        assert_eq!(out, "oi[31m\n\nSEGREDO");
        assert_eq!(
            std::fs::read_to_string(log).unwrap().trim(),
            "--primary\n--no-newline"
        );
    }

    #[tokio::test]
    async fn vazio_tem_frase_fixa() {
        let dir = tempfile::tempdir().unwrap();
        let c = clip(dir.path(), "printf ' \\n\\t'", Arc::new(Allow));
        let out = c.read_primary(&CancellationToken::new()).await.unwrap();
        assert_eq!(out, EMPTY);
    }

    #[tokio::test]
    async fn limite_de_caracteres_e_respeitado() {
        let dir = tempfile::tempdir().unwrap();
        let c = clip(
            dir.path(),
            &format!("printf '%s' '{}'\n", "a".repeat(6000)),
            Arc::new(Allow),
        );
        let out = c.read_primary(&CancellationToken::new()).await.unwrap();
        assert_eq!(out.chars().count(), 4000 + "…(truncado)".chars().count());
        assert!(out.ends_with("…(truncado)"));
    }

    #[tokio::test]
    async fn erro_e_ausente_sao_fixos_sem_vazar_texto() {
        let dir = tempfile::tempdir().unwrap();
        let c = clip(
            dir.path(),
            "echo 'SEGREDO-TXT' >&2\nexit 1",
            Arc::new(Allow),
        );
        let e = c.read_primary(&CancellationToken::new()).await.unwrap_err();
        assert!(!e.to_string().contains("SEGREDO"), "{e}");
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
        let mut c = clip(dir.path(), "echo ok", Arc::new(Allow));
        c.wl_paste = dir.path().join("nao-existe");
        let e = c.read_primary(&CancellationToken::new()).await.unwrap_err();
        assert!(matches!(e, HandsError::Unavailable(_)), "{e:?}");
    }

    #[tokio::test]
    async fn guarda_bloqueia_antes_de_executar() {
        let dir = tempfile::tempdir().unwrap();
        let marca = dir.path().join("rodou");
        let c = clip(
            dir.path(),
            &format!("touch {}\necho ok", marca.display()),
            Arc::new(Block),
        );
        let e = c.read_primary(&CancellationToken::new()).await.unwrap_err();
        assert!(matches!(e, HandsError::Blocked(ScreenBlocked::DpmsOff)));
        assert!(!marca.exists());
    }

    #[tokio::test]
    async fn unavailable_erra() {
        assert!(matches!(
            UnavailableClipboard.read_primary(&CancellationToken::new()).await,
            Err(HandsError::Unavailable(_))
        ));
    }
}
