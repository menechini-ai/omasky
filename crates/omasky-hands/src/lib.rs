//! Execução de ações no desktop. Sempre por `argv` direto, nunca por shell.

pub mod act;
pub mod bar;
pub mod clipboard;
pub mod discovery;
pub mod folders;
pub mod guard;
pub mod hypr;
pub mod sandbox;
pub mod screen;
pub mod taskrun;
pub mod tmux;
pub mod tools;
pub mod workspace;

use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use thiserror::Error;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::guard::ScreenBlocked;

#[derive(Debug, Error)]
pub enum HandsError {
    #[error("comando indisponível: {0}")]
    Unavailable(String),
    #[error("o comando falhou: {0}")]
    Failed(String),
    #[error("o comando demorou demais")]
    Timeout,
    #[error("janela não encontrada")]
    NotFound,
    #[error("cancelado")]
    Cancelled,
    #[error("não foi possível restaurar o workspace e o foco originais")]
    RestoreFailed,
    #[error("{0}")]
    Blocked(ScreenBlocked),
    #[error("não há texto selecionado")]
    Empty,
}

/// Limpa controles, colapsa linhas vazias e corta em `max_chars` caracteres.
pub(crate) fn sanitize_output(raw: &str, max_chars: usize) -> String {
    let text: String = raw
        .chars()
        .filter_map(|c| match c {
            '\n' => Some('\n'),
            '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    let mut out = String::new();
    for line in text.lines().map(str::trim_end) {
        if line.is_empty() && (out.is_empty() || out.ends_with("\n\n")) {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    let out = out.trim_end();
    match out.char_indices().nth(max_chars) {
        Some((cut, _)) => format!("{}…(truncado)", &out[..cut]),
        None => out.to_string(),
    }
}

#[async_trait]
pub trait Executor: Send + Sync {
    /// `detach`: aplicativos de longa duração. Basta iniciar; não se espera o fim.
    async fn run(
        &self,
        argv: &[String],
        detach: bool,
        token: &CancellationToken,
    ) -> Result<(), HandsError>;
}

pub struct SystemExecutor {
    pub timeout: Duration,
}

impl Default for SystemExecutor {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
        }
    }
}

#[async_trait]
impl Executor for SystemExecutor {
    async fn run(
        &self,
        argv: &[String],
        detach: bool,
        token: &CancellationToken,
    ) -> Result<(), HandsError> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| HandsError::Failed("comando vazio".into()))?;
        let mut cmd = Command::new(program);
        cmd.args(args).stdin(Stdio::null());
        let unavailable = |e: std::io::Error| match e.kind() {
            std::io::ErrorKind::NotFound => HandsError::Unavailable(program.clone()),
            _ => HandsError::Failed(e.to_string()),
        };
        if detach {
            // Grupo de processos próprio: o aplicativo sobrevive ao daemon e a cancelamentos.
            cmd.stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0);
            let child = cmd.spawn().map_err(unavailable)?;
            drop(child);
            return Ok(());
        }
        cmd.stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let child = cmd.spawn().map_err(unavailable)?;
        tokio::select! {
            _ = token.cancelled() => Err(HandsError::Cancelled),
            r = tokio::time::timeout(self.timeout, child.wait_with_output()) => match r {
                Err(_) => Err(HandsError::Timeout),
                Ok(Err(e)) => Err(HandsError::Failed(e.to_string())),
                Ok(Ok(out)) if out.status.success() => Ok(()),
                Ok(Ok(out)) => Err(HandsError::Failed(String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("sem mensagem").to_string())),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[tokio::test]
    async fn comando_ok() {
        SystemExecutor::default()
            .run(&argv(&["true"]), false, &CancellationToken::new())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn comando_com_falha() {
        let e = SystemExecutor::default()
            .run(&argv(&["false"]), false, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)));
    }

    #[tokio::test]
    async fn comando_inexistente() {
        let e = SystemExecutor::default()
            .run(
                &argv(&["omasky-nao-existe"]),
                true,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Unavailable(_)));
    }

    #[tokio::test]
    async fn timeout() {
        let ex = SystemExecutor {
            timeout: Duration::from_millis(100),
        };
        let e = ex
            .run(&argv(&["sleep", "5"]), false, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Timeout));
    }

    #[tokio::test]
    async fn cancelamento() {
        let token = CancellationToken::new();
        let t2 = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            t2.cancel();
        });
        let e = SystemExecutor::default()
            .run(&argv(&["sleep", "5"]), false, &token)
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Cancelled));
    }
}
