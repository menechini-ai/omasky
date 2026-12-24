//! Superfície da barra na tela: informa se ela ainda está mapeada.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::HandsError;

/// Namespace da camada de barra do Omasky.
const BAR_NAMESPACE: &str = "omasky-bar";
/// Limite de leitura do stdout do `hyprctl -j layers`.
const MAX_STDOUT: u64 = 1_048_576;

/// `mapped`: a barra está visível na tela agora?
#[async_trait]
pub trait BarSurface: Send + Sync {
    async fn mapped(&self, _token: &CancellationToken) -> Result<bool, HandsError> {
        Ok(false)
    }
}

/// Superfície sem barra: nunca está mapeada.
pub struct NoBar;

impl BarSurface for NoBar {}

/// Sonda real: pergunta ao Hyprland quais camadas estão mapeadas.
pub struct HyprBar {
    pub bin: PathBuf,
    pub timeout: Duration,
}

/// Caminho absoluto do `hyprctl` no PATH; sem achar, mantém o nome e falha na execução.
fn resolve_hyprctl() -> PathBuf {
    std::env::var_os("PATH")
        .and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|d| d.join("hyprctl"))
                .find(|p| p.is_absolute() && p.is_file())
        })
        .unwrap_or_else(|| PathBuf::from("hyprctl"))
}

impl Default for HyprBar {
    fn default() -> Self {
        Self {
            bin: resolve_hyprctl(),
            timeout: Duration::from_secs(5),
        }
    }
}

/// Existe uma camada com namespace `omasky-bar` em qualquer nível do JSON?
fn has_bar_layer(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Array(items) => items.iter().any(has_bar_layer),
        serde_json::Value::Object(map) => {
            map.get("namespace").and_then(serde_json::Value::as_str) == Some(BAR_NAMESPACE)
                || map.values().any(has_bar_layer)
        }
        _ => false,
    }
}

fn parse_layers(raw: &str) -> Result<bool, HandsError> {
    let value: serde_json::Value = serde_json::from_str(raw)
        .map_err(|_| HandsError::Failed("resposta inválida do hyprctl layers".into()))?;
    Ok(has_bar_layer(&value))
}

#[async_trait]
impl BarSurface for HyprBar {
    async fn mapped(&self, token: &CancellationToken) -> Result<bool, HandsError> {
        let mut child = Command::new(&self.bin)
            .arg("-j")
            .arg("layers")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => HandsError::Unavailable("hyprctl".into()),
                _ => HandsError::Failed("não foi possível iniciar o hyprctl".into()),
            })?;
        let stdout = child.stdout.take().expect("stdout em pipe");
        let run = async {
            let mut buf = Vec::new();
            let mut stdout = stdout;
            (&mut stdout).take(MAX_STDOUT).read_to_end(&mut buf).await?;
            tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await?;
            let status = child.wait().await?;
            Ok::<_, std::io::Error>((status, buf))
        };
        let (status, buf) = tokio::select! {
            _ = token.cancelled() => return Err(HandsError::Cancelled),
            r = tokio::time::timeout(self.timeout, run) => match r {
                Err(_) => return Err(HandsError::Timeout),
                Ok(Err(_)) => return Err(HandsError::Failed("falha ao ler a saída do hyprctl".into())),
                Ok(Ok(out)) => out,
            },
        };
        if !status.success() {
            return Err(HandsError::Failed("o hyprctl falhou".into()));
        }
        let raw = String::from_utf8_lossy(&buf);
        parse_layers(&raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn script(dir: &Path, body: &str) -> PathBuf {
        let p = dir.join("hyprctl");
        std::fs::write(
            &p,
            format!("#!/bin/sh\n{}\n{body}\n", omasky_testutil::PROBE_GUARD),
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        omasky_testutil::wait_executable(&p);
        p
    }

    fn bar(bin: PathBuf, ms: u64) -> HyprBar {
        HyprBar {
            bin,
            timeout: Duration::from_millis(ms),
        }
    }

    #[tokio::test]
    async fn layers_com_namespace_mapeado_e_argv_fixo() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("argv.txt");
        let bin = script(
            dir.path(),
            &format!(
                "printf '%s\\n' \"$@\" > {}\ncat <<'EOF'\n{{\"DP-1\":[{{\"address\":\"0x1\",\"namespace\":\"omasky-bar\",\"pid\":1}}]}}\nEOF",
                log.display()
            ),
        );
        let mapped = bar(bin, 5000)
            .mapped(&CancellationToken::new())
            .await
            .unwrap();
        assert!(mapped);
        let argv = std::fs::read_to_string(&log).unwrap();
        assert_eq!(argv, "-j\nlayers\n");
    }

    #[tokio::test]
    async fn json_sem_namespace_nao_mapeia() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(
            dir.path(),
            r#"echo '[{"namespace":"outra-bar","pid":2}]'"#,
        );
        let mapped = bar(bin, 5000)
            .mapped(&CancellationToken::new())
            .await
            .unwrap();
        assert!(!mapped);
    }

    #[tokio::test]
    async fn json_invalido_e_erro() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), "echo 'isto nao e json'");
        let e = bar(bin, 5000)
            .mapped(&CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
    }

    #[tokio::test]
    async fn comando_falho_e_erro() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), "echo '[]'\nexit 1");
        let e = bar(bin, 5000)
            .mapped(&CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
    }

    #[tokio::test]
    async fn timeout_termina_o_processo() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), "exec sleep 5");
        let e = bar(bin, 200)
            .mapped(&CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Timeout), "{e:?}");
    }
}
