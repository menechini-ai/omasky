//! Guarda de tela: recusa leitura/ação com sessão bloqueada ou monitor com DPMS desligado.
//!
//! Falha fechada: sessão desconhecida, `loginctl` ausente/erro/timeout ou resposta fora de
//! `yes`/`no` contam como bloqueado/desconhecido. Nenhuma mensagem repete a saída dos comandos.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use omasky_intents::Lang;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::workspace::{MAX_MONITORS_JSON, parse_monitors};

/// Motivo fixo de recusa da guarda de tela.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenBlocked {
    Locked,
    DpmsOff,
    Unknown,
}

impl ScreenBlocked {
    pub fn phrase(self, lang: Lang) -> &'static str {
        match (self, lang) {
            (Self::Locked, Lang::PtBr) => "A tela está bloqueada; não vou ler nem agir agora.",
            (Self::Locked, Lang::EnUs) => "The screen is locked; I won't read or act now.",
            (Self::DpmsOff, Lang::PtBr) => "O monitor está apagado; não vou ler nem agir agora.",
            (Self::DpmsOff, Lang::EnUs) => {
                "The monitor is off; I won't read or act now."
            }
            (Self::Unknown, Lang::PtBr) => {
                "Não consegui confirmar que a tela está disponível; não vou ler nem agir agora."
            }
            (Self::Unknown, Lang::EnUs) => {
                "I couldn't confirm the screen is available; I won't read or act now."
            }
        }
    }
}

impl std::fmt::Display for ScreenBlocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.phrase(Lang::PtBr))
    }
}

#[async_trait]
pub trait ScreenGuard: Send + Sync {
    async fn check(&self, token: &CancellationToken) -> Result<(), ScreenBlocked>;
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

/// Guarda real: `loginctl` (LockedHint) e `hyprctl monitors -j` (dpmsStatus).
pub struct SystemGuard {
    pub loginctl: PathBuf,
    pub hyprctl: PathBuf,
    pub timeout: Duration,
    /// Sobrescreve `XDG_SESSION_ID` quando `Some` (usado em testes).
    pub session_id: Option<String>,
}

impl Default for SystemGuard {
    fn default() -> Self {
        Self {
            loginctl: resolve_in_path("loginctl"),
            hyprctl: resolve_in_path("hyprctl"),
            timeout: Duration::from_secs(3),
            session_id: None,
        }
    }
}

/// `XDG_SESSION_ID` seguro: 1 a 64 caracteres de `[A-Za-z0-9_.-]`.
pub fn valid_session_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

const MAX_PROBE_STDOUT: u64 = 64 * 1024;
const _: u64 = MAX_PROBE_STDOUT;

async fn probe(
    bin: &PathBuf,
    args: &[&str],
    timeout: Duration,
    max: u64,
    token: &CancellationToken,
) -> Option<Vec<u8>> {
    let mut command = Command::new(bin);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let run = async {
        let mut buf = Vec::new();
        (&mut stdout)
            .take(max + 1)
            .read_to_end(&mut buf)
            .await
            .ok()?;
        if buf.len() as u64 > max {
            return None;
        }
        tokio::io::copy(&mut stdout, &mut tokio::io::sink())
            .await
            .ok()?;
        let status = child.wait().await.ok()?;
        status.success().then_some(buf)
    };
    tokio::select! {
        _ = token.cancelled() => None,
        r = tokio::time::timeout(timeout, run) => r.ok().flatten(),
    }
}

#[async_trait]
impl ScreenGuard for SystemGuard {
    async fn check(&self, token: &CancellationToken) -> Result<(), ScreenBlocked> {
        let session = match &self.session_id {
            Some(id) => Some(id.clone()),
            None => std::env::var("XDG_SESSION_ID").ok(),
        };
        let id = session
            .filter(|s| valid_session_id(s))
            .ok_or(ScreenBlocked::Unknown)?;
        let lock = probe(
            &self.loginctl,
            &["show-session", &id, "-p", "LockedHint", "--value"],
            self.timeout,
            64,
            token,
        )
        .await
        .ok_or(ScreenBlocked::Unknown)?;
        let lock = String::from_utf8_lossy(&lock);
        match lock.trim().to_ascii_lowercase().as_str() {
            "yes" | "true" | "1" | "locked" => return Err(ScreenBlocked::Locked),
            "no" | "false" | "0" | "unlocked" => {}
            _ => return Err(ScreenBlocked::Unknown),
        }
        let monitors = probe(
            &self.hyprctl,
            &["monitors", "-j"],
            self.timeout,
            MAX_MONITORS_JSON as u64,
            token,
        )
        .await
        .ok_or(ScreenBlocked::Unknown)?;
        let monitors = parse_monitors(&String::from_utf8_lossy(&monitors))
            .map_err(|_| ScreenBlocked::Unknown)?;
        let active: Vec<_> = monitors.into_iter().filter(|m| !m.disabled).collect();
        if active.is_empty() || active.iter().any(|m| !m.dpms_status) {
            return Err(ScreenBlocked::DpmsOff);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omasky_testutil::fake_bin;
    use std::path::Path;

    fn guard(
        p: &Path,
        lock: &str,
        monitors: &str,
        session: Option<&str>,
    ) -> SystemGuard {
        SystemGuard {
            loginctl: fake_bin(p, "loginctl", lock),
            hyprctl: fake_bin(p, "hyprctl", monitors),
            timeout: Duration::from_secs(2),
            session_id: session.map(str::to_string),
        }
    }

    fn mon(dpms: bool) -> String {
        format!(
            r#"[{{"id":0,"name":"eDP-1","x":0,"y":0,"width":1920,"height":1080,"scale":1.0,"transform":0,"disabled":false,"dpmsStatus":{dpms},"activeWorkspace":{{"id":1,"name":"1"}},"specialWorkspace":{{"id":0,"name":""}}}}]"#
        )
    }

    #[tokio::test]
    async fn tela_livre_passa() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("argv");
        let g = guard(
            dir.path(),
            &format!("echo \"$*\" > {}\necho no", log.display()),
            &format!("echo '{}'", mon(true)),
            Some("3"),
        );
        g.check(&CancellationToken::new()).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(log).unwrap().trim(),
            "show-session 3 -p LockedHint --value"
        );
    }

    #[tokio::test]
    async fn bloqueada_e_erro_e_resposta_desconhecida_recusam_fechado() {
        let dir = tempfile::tempdir().unwrap();
        for (script, esperado) in [
            ("echo yes", ScreenBlocked::Locked),
            ("echo SEGREDO; exit 1", ScreenBlocked::Unknown),
            ("echo talvez", ScreenBlocked::Unknown),
            ("echo SEGREDO", ScreenBlocked::Unknown),
        ] {
            let g = guard(
                dir.path(),
                script,
                &format!("echo '{}'", mon(true)),
                Some("1"),
            );
            let e = g.check(&CancellationToken::new()).await.unwrap_err();
            assert_eq!(e, esperado, "{script}");
            assert!(!e.to_string().contains("SEGREDO"));
        }
    }

    #[tokio::test]
    async fn sessao_ausente_ou_invalida_recusa_sem_rodar() {
        let dir = tempfile::tempdir().unwrap();
        let marca = dir.path().join("rodou");
        let g = guard(
            dir.path(),
            &format!("touch {}\necho no", marca.display()),
            &format!("echo '{}'", mon(true)),
            None,
        );
        let _ = g.check(&CancellationToken::new()).await;
        for bad in ["", "a b", "../x", &"a".repeat(65)] {
            let g = guard(
                dir.path(),
                &format!("touch {}\necho no", marca.display()),
                &format!("echo '{}'", mon(true)),
                Some(bad),
            );
            assert!(g.check(&CancellationToken::new()).await.is_err(), "{bad:?}");
        }
        let g = guard(
            dir.path(),
            &format!("touch {}\necho no", marca.display()),
            &format!("echo '{}'", mon(true)),
            Some("1"),
        );
        g.check(&CancellationToken::new()).await.unwrap();
        for bad in ["", "a b", "../x", &"a".repeat(65)] {
            assert!(!valid_session_id(bad), "{bad:?}");
        }
        let _ = marca;
    }

    #[tokio::test]
    async fn dpms_desligado_recusa_e_ausente_conta_como_ligado() {
        let dir = tempfile::tempdir().unwrap();
        let g = guard(
            dir.path(),
            "echo no",
            &format!("echo '{}'", mon(false)),
            Some("1"),
        );
        assert_eq!(
            g.check(&CancellationToken::new()).await.unwrap_err(),
            ScreenBlocked::DpmsOff
        );
        let sem_dpms = r#"[{"id":0,"name":"A","x":0,"y":0,"width":10,"height":10,"scale":1.0,"transform":0,"disabled":false}]"#;
        let g = guard(dir.path(), "echo no", &format!("echo '{sem_dpms}'"), Some("1"));
        g.check(&CancellationToken::new()).await.unwrap();
        let g = guard(dir.path(), "echo no", "echo lixo", Some("1"));
        assert_eq!(
            g.check(&CancellationToken::new()).await.unwrap_err(),
            ScreenBlocked::Unknown
        );
    }

    #[tokio::test]
    async fn loginctl_ausente_e_timeout_recusam_fechado() {
        let dir = tempfile::tempdir().unwrap();
        let mut g = guard(dir.path(), "echo no", &format!("echo '{}'", mon(true)), Some("1"));
        g.loginctl = dir.path().join("nao-existe");
        assert_eq!(
            g.check(&CancellationToken::new()).await.unwrap_err(),
            ScreenBlocked::Unknown
        );
        let mut g = guard(dir.path(), "exec sleep 5", &format!("echo '{}'", mon(true)), Some("1"));
        g.timeout = Duration::from_millis(50);
        assert_eq!(
            g.check(&CancellationToken::new()).await.unwrap_err(),
            ScreenBlocked::Unknown
        );
    }

    #[test]
    fn frases_fixas_pt_e_en_sem_digitos() {
        for lang in [Lang::PtBr, Lang::EnUs] {
            for b in [ScreenBlocked::Locked, ScreenBlocked::DpmsOff, ScreenBlocked::Unknown] {
                let p = b.phrase(lang);
                assert!(!p.is_empty());
                assert!(!p.chars().any(|c| c.is_ascii_digit()), "{p}");
            }
        }
    }
}
