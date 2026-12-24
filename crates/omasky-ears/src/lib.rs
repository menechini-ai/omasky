//! Voz para texto. Na v1 usa só a CLI do Superwhisper: grava, para, e lê a transcrição.
//!
//! Sem streaming: `start`, depois `stop`, depois espera-se `status` ficar `idle` com a
//! transcrição em `last.text` da mesma sessão.

use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use thiserror::Error;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use serde::Deserialize;

/// Configuração de `[ears]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Ears {
    pub provider: String,
    pub binary: String,
    pub timeout_secs: u64,
    /// O Superwhisper cola a fala na janela ativa. Por padrão o Omasky recusa ouvir assim.
    pub allow_autopaste: bool,
}

impl Default for Ears {
    fn default() -> Self {
        Self {
            provider: "superwhisper".into(),
            binary: "superwhisper".into(),
            timeout_secs: 20,
            allow_autopaste: false,
        }
    }
}

impl Ears {
    pub fn validate(&self) -> Result<(), String> {
        if self.provider != "superwhisper" {
            return Err("ears.provider: só 'superwhisper' é suportado".into());
        }
        if self.timeout_secs == 0 {
            return Err("ears.timeout_secs deve ser maior que zero".into());
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum EarsError {
    #[error("Superwhisper indisponível: {0}")]
    Unavailable(String),
    #[error(
        "o Superwhisper está com colagem automática ligada e digitaria a fala nos aplicativos; desligue com `superwhisper general set autoPasteEnabled false` ou use ears.allow_autopaste = true"
    )]
    AutoPaste,
    #[error("a transcrição demorou demais")]
    Timeout,
    #[error("não ouvi nada")]
    Empty,
    #[error("falha no Superwhisper: {0}")]
    Failed(String),
    #[error("cancelado")]
    Cancelled,
}

#[async_trait]
pub trait Stt: Send + Sync {
    /// Começa a gravar. Devolve o identificador da sessão.
    async fn start(&self) -> Result<u64, EarsError>;
    /// Para a gravação e devolve o texto reconhecido da sessão.
    async fn finish(&self, session: u64, token: &CancellationToken) -> Result<String, EarsError>;
    /// Descarta a gravação em andamento.
    async fn cancel(&self) -> Result<(), EarsError>;
}

pub struct Superwhisper {
    bin: String,
    timeout: Duration,
    poll: Duration,
    allow_autopaste: bool,
}

impl Superwhisper {
    pub fn new(cfg: &Ears) -> Self {
        Self {
            bin: cfg.binary.clone(),
            timeout: Duration::from_secs(cfg.timeout_secs),
            poll: Duration::from_millis(150),
            allow_autopaste: cfg.allow_autopaste,
        }
    }

    async fn json(&self, args: &[&str]) -> Result<Value, EarsError> {
        let mut cmd = Command::new(&self.bin);
        cmd.args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        let child = cmd.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                EarsError::Unavailable(format!("{} não encontrado", self.bin))
            }
            _ => EarsError::Failed(e.to_string()),
        })?;
        let out = tokio::time::timeout(Duration::from_secs(8), child.wait_with_output())
            .await
            .map_err(|_| EarsError::Timeout)?
            .map_err(|e| EarsError::Failed(e.to_string()))?;
        if !out.status.success() {
            let msg = String::from_utf8_lossy(&out.stderr);
            return Err(EarsError::Failed(
                msg.lines().next().unwrap_or("sem mensagem").to_string(),
            ));
        }
        serde_json::from_slice(&out.stdout)
            .map_err(|e| EarsError::Failed(format!("resposta inesperada: {e}")))
    }
}

#[async_trait]
impl Stt for Superwhisper {
    async fn start(&self) -> Result<u64, EarsError> {
        let general = self.json(&["general", "show"]).await?;
        if general["config"]["autoPasteEnabled"]
            .as_bool()
            .unwrap_or(false)
            && !self.allow_autopaste
        {
            return Err(EarsError::AutoPaste);
        }
        let started = self.json(&["start"]).await?;
        started["session_id"]
            .as_u64()
            .ok_or_else(|| EarsError::Failed("sessão não informada".into()))
    }

    async fn finish(&self, session: u64, token: &CancellationToken) -> Result<String, EarsError> {
        self.json(&["stop"]).await?;
        let wait = async {
            loop {
                tokio::time::sleep(self.poll).await;
                let status = self.json(&["status"]).await?;
                let last = &status["last"];
                if status["phase"] == "idle" && last["session_id"].as_u64() == Some(session) {
                    return Ok(last["text"].as_str().unwrap_or("").trim().to_string());
                }
            }
        };
        let text: Result<String, EarsError> = tokio::select! {
            _ = token.cancelled() => {
                let _ = self.cancel().await;
                return Err(EarsError::Cancelled);
            }
            r = tokio::time::timeout(self.timeout, wait) => r.map_err(|_| EarsError::Timeout)?,
        };
        let text = text?;
        if text.is_empty() {
            Err(EarsError::Empty)
        } else {
            Ok(text)
        }
    }

    async fn cancel(&self) -> Result<(), EarsError> {
        self.json(&["cancel"]).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Cria um `superwhisper` falso. `autopaste` e `text` controlam as respostas.
    fn fake(
        dir: &std::path::Path,
        autopaste: bool,
        text: &str,
        session_in_last: u64,
    ) -> Superwhisper {
        let script = format!(
            "#!/bin/sh\n[ \"$OMASKY_TEST_PROBE\" = 1 ] && exit 0\ncase \"$1\" in\n general) echo '{{\"config\":{{\"autoPasteEnabled\":{autopaste}}}}}';;\n start) echo '{{\"ok\":true,\"phase\":\"recording\",\"session_id\":7}}';;\n stop) echo '{{\"ok\":true,\"phase\":\"stopping\",\"session_id\":7}}';;\n status) echo '{{\"phase\":\"idle\",\"last\":{{\"session_id\":{session_in_last},\"text\":\"{text}\"}}}}';;\n cancel) touch '{d}/cancelled'; echo '{{\"ok\":true}}';;\nesac\n",
            d = dir.display()
        );
        let path = dir.join("superwhisper");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        omasky_testutil::wait_executable(&path);
        let cfg = Ears {
            binary: path.to_string_lossy().into(),
            timeout_secs: 1,
            ..Ears::default()
        };
        let mut s = Superwhisper::new(&cfg);
        s.poll = Duration::from_millis(20);
        s
    }

    #[tokio::test]
    async fn fluxo_normal() {
        let d = tempfile::tempdir().unwrap();
        let s = fake(d.path(), false, "abrir terminal", 7);
        let sid = s.start().await.unwrap();
        assert_eq!(sid, 7);
        assert_eq!(
            s.finish(sid, &CancellationToken::new()).await.unwrap(),
            "abrir terminal"
        );
    }

    #[tokio::test]
    async fn colagem_automatica_e_recusada() {
        let d = tempfile::tempdir().unwrap();
        let s = fake(d.path(), true, "x", 7);
        assert!(matches!(s.start().await, Err(EarsError::AutoPaste)));
    }

    #[tokio::test]
    async fn texto_vazio() {
        let d = tempfile::tempdir().unwrap();
        let s = fake(d.path(), false, "   ", 7);
        assert!(matches!(
            s.finish(7, &CancellationToken::new()).await,
            Err(EarsError::Empty)
        ));
    }

    #[tokio::test]
    async fn transcricao_de_outra_sessao_expira() {
        let d = tempfile::tempdir().unwrap();
        let s = fake(d.path(), false, "velho", 3);
        assert!(matches!(
            s.finish(7, &CancellationToken::new()).await,
            Err(EarsError::Timeout)
        ));
    }

    #[tokio::test]
    async fn cancelar_durante_a_espera_chama_cancel() {
        let d = tempfile::tempdir().unwrap();
        let s = fake(d.path(), false, "velho", 3);
        let token = CancellationToken::new();
        let t = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            t.cancel();
        });
        assert!(matches!(
            s.finish(7, &token).await,
            Err(EarsError::Cancelled)
        ));
        assert!(d.path().join("cancelled").exists());
    }

    #[tokio::test]
    async fn superwhisper_ausente() {
        let cfg = Ears {
            binary: "/nao/existe/superwhisper".into(),
            ..Ears::default()
        };
        assert!(matches!(
            Superwhisper::new(&cfg).start().await,
            Err(EarsError::Unavailable(_))
        ));
    }
}
