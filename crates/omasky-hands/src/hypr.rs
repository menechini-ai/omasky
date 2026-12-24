//! Controle do Hyprland por `hyprctl dispatch <expressão Lua>`.
//!
//! As expressões vêm só de enums e de inteiros validados, nunca de texto livre, e o
//! `hyprctl` roda por `argv` direto, sem shell.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::HandsError;

/// Workspace de 1 a 10 (id global do Hyprland; em multi-monitor pode não ser o slot do monitor).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Workspace(u8);

impl Workspace {
    pub fn new(n: u8) -> Result<Self, HandsError> {
        if (1..=10).contains(&n) {
            Ok(Self(n))
        } else {
            Err(HandsError::Failed("workspace fora de 1 a 10".into()))
        }
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

/// Endereço de janela do Hyprland (`0x` e 1 a 16 dígitos hexadecimais minúsculos). Guardado
/// como número: a expressão é sempre remontada, nunca copia o texto recebido.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowAddress(u64);

impl WindowAddress {
    pub fn new(raw: &str) -> Result<Self, HandsError> {
        let digits = raw.strip_prefix("0x").filter(|d| {
            (1..=16).contains(&d.len()) && d.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        });
        digits
            .and_then(|d| u64::from_str_radix(d, 16).ok())
            .map(Self)
            .ok_or_else(|| HandsError::Failed("endereço de janela inválido".into()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cycle {
    Next,
    Previous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// Lista fechada de ações do desktop. Cada uma vira uma única expressão Lua fixa.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HyprCmd {
    FocusWorkspace(Workspace),
    FocusWindow(WindowAddress),
    MoveWindowToWorkspace(Workspace),
    SwitchWorkspace(Cycle),
    FocusDirection(Direction),
    ToggleFullscreen,
    ToggleMaximized,
    ToggleFloating,
    CloseActiveWindow,
}

impl HyprCmd {
    pub fn expression(&self) -> String {
        match self {
            Self::FocusWorkspace(w) => format!(r#"hl.dsp.focus({{ workspace = "{}" }})"#, w.get()),
            Self::FocusWindow(a) => {
                format!(r#"hl.dsp.focus({{ window = "address:0x{:x}" }})"#, a.0)
            }
            Self::MoveWindowToWorkspace(w) => format!(
                r#"hl.dsp.window.move({{ workspace = "{}", follow = true }})"#,
                w.get()
            ),
            Self::SwitchWorkspace(Cycle::Next) => r#"hl.dsp.focus({ workspace = "m+1" })"#.into(),
            Self::SwitchWorkspace(Cycle::Previous) => {
                r#"hl.dsp.focus({ workspace = "m-1" })"#.into()
            }
            Self::FocusDirection(d) => {
                let letter = match d {
                    Direction::Left => "l",
                    Direction::Right => "r",
                    Direction::Up => "u",
                    Direction::Down => "d",
                };
                format!(r#"hl.dsp.focus({{ direction = "{letter}" }})"#)
            }
            Self::ToggleFullscreen => r#"hl.dsp.window.fullscreen({ mode = "fullscreen" })"#.into(),
            Self::ToggleMaximized => r#"hl.dsp.window.fullscreen({ mode = "maximized" })"#.into(),
            Self::ToggleFloating => r#"hl.dsp.window.float({ action = "toggle" })"#.into(),
            Self::CloseActiveWindow => "hl.dsp.window.close()".into(),
        }
    }

    /// Todas as variantes, com todos os valores possíveis (usado para auditar as expressões).
    pub fn all() -> Vec<HyprCmd> {
        let workspaces = (1..=10).filter_map(|n| Workspace::new(n).ok());
        let mut all = Vec::new();
        for w in workspaces {
            all.push(HyprCmd::FocusWorkspace(w));
            all.push(HyprCmd::MoveWindowToWorkspace(w));
        }
        all.extend([
            HyprCmd::FocusWindow(WindowAddress(0xffff_ffff_ffff_ffff)),
            HyprCmd::SwitchWorkspace(Cycle::Next),
            HyprCmd::SwitchWorkspace(Cycle::Previous),
            HyprCmd::FocusDirection(Direction::Left),
            HyprCmd::FocusDirection(Direction::Right),
            HyprCmd::FocusDirection(Direction::Up),
            HyprCmd::FocusDirection(Direction::Down),
            HyprCmd::ToggleFullscreen,
            HyprCmd::ToggleMaximized,
            HyprCmd::ToggleFloating,
            HyprCmd::CloseActiveWindow,
        ]);
        all
    }
}

#[async_trait]
pub trait Desktop: Send + Sync {
    async fn dispatch(&self, cmd: &HyprCmd, token: &CancellationToken) -> Result<(), HandsError>;
}

pub struct Hyprctl {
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

/// Limite de leitura do stdout do hyprctl (a resposta esperada é "ok").
const MAX_STDOUT: u64 = 4096;

impl Default for Hyprctl {
    fn default() -> Self {
        Self {
            bin: resolve_hyprctl(),
            timeout: Duration::from_secs(5),
        }
    }
}

#[async_trait]
impl Desktop for Hyprctl {
    async fn dispatch(&self, cmd: &HyprCmd, token: &CancellationToken) -> Result<(), HandsError> {
        let mut child = Command::new(&self.bin)
            .arg("dispatch")
            .arg(cmd.expression())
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
        // Cancelar ou estourar o tempo descarta o future e, com ele, o processo (kill_on_drop).
        let run = async {
            let mut buf = Vec::new();
            let mut stdout = stdout;
            (&mut stdout).take(MAX_STDOUT).read_to_end(&mut buf).await?;
            // Descarta o excedente para o filho não receber SIGPIPE nem bloquear na escrita.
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
        let stdout = String::from_utf8_lossy(&buf);
        let first = stdout.lines().next().unwrap_or("").trim();
        if status.success() && first == "ok" {
            Ok(())
        } else {
            Err(HandsError::Failed("o Hyprland recusou o comando".into()))
        }
    }
}

/// Desktop desligado: toda ação falha.
pub struct Unavailable;

#[async_trait]
impl Desktop for Unavailable {
    async fn dispatch(&self, _cmd: &HyprCmd, _token: &CancellationToken) -> Result<(), HandsError> {
        Err(HandsError::Unavailable("desktop desligado".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn ws(n: u8) -> Workspace {
        Workspace::new(n).unwrap()
    }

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

    fn hyprctl(bin: PathBuf, ms: u64) -> Hyprctl {
        Hyprctl {
            bin,
            timeout: Duration::from_millis(ms),
        }
    }

    /// Confere que o pid gravado pelo script existe e some logo depois do erro.
    async fn assert_morto(pidfile: &Path) {
        let pid = std::fs::read_to_string(pidfile)
            .expect("script não gravou o pid")
            .trim()
            .to_string();
        let proc = PathBuf::from(format!("/proc/{pid}"));
        for _ in 0..50 {
            if !proc.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("processo {pid} continua vivo");
    }

    // T1
    #[test]
    fn expressoes_exatas_por_variante() {
        let casos = [
            (
                HyprCmd::FocusWorkspace(ws(5)),
                r#"hl.dsp.focus({ workspace = "5" })"#,
            ),
            (
                HyprCmd::MoveWindowToWorkspace(ws(10)),
                r#"hl.dsp.window.move({ workspace = "10", follow = true })"#,
            ),
            (
                HyprCmd::SwitchWorkspace(Cycle::Next),
                r#"hl.dsp.focus({ workspace = "m+1" })"#,
            ),
            (
                HyprCmd::SwitchWorkspace(Cycle::Previous),
                r#"hl.dsp.focus({ workspace = "m-1" })"#,
            ),
            (
                HyprCmd::FocusDirection(Direction::Left),
                r#"hl.dsp.focus({ direction = "l" })"#,
            ),
            (
                HyprCmd::ToggleFullscreen,
                r#"hl.dsp.window.fullscreen({ mode = "fullscreen" })"#,
            ),
            (
                HyprCmd::ToggleMaximized,
                r#"hl.dsp.window.fullscreen({ mode = "maximized" })"#,
            ),
            (
                HyprCmd::ToggleFloating,
                r#"hl.dsp.window.float({ action = "toggle" })"#,
            ),
            (HyprCmd::CloseActiveWindow, "hl.dsp.window.close()"),
        ];
        for (cmd, esperado) in casos {
            assert_eq!(cmd.expression(), esperado, "{cmd:?}");
        }
    }

    #[test]
    fn workspace_fora_de_1_a_10_nao_constroi() {
        assert!(Workspace::new(0).is_err());
        assert!(Workspace::new(11).is_err());
        assert!(Workspace::new(255).is_err());
        for n in 1..=10 {
            assert_eq!(Workspace::new(n).unwrap().get(), n);
        }
    }

    #[test]
    fn expressoes_so_tem_caracteres_seguros() {
        let todas = HyprCmd::all();
        assert!(todas.len() >= 9, "faltam variantes em all()");
        assert!(todas.iter().any(|c| matches!(c, HyprCmd::FocusWindow(_))));
        for cmd in todas {
            let e = cmd.expression();
            assert!(!e.is_empty(), "{cmd:?}");
            assert!(
                e.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_.(){}=\", +-:".contains(c)),
                "caractere fora da lista em: {e}"
            );
            assert!(!e.contains([';', '\\', '`', '$', '\n']), "{e}");
        }
    }

    #[test]
    fn window_address_so_aceita_hex_curto() {
        for ok in ["0x1a2b", "0x0", "0xffffffffffffffff"] {
            assert!(WindowAddress::new(ok).is_ok(), "{ok}");
        }
        for ruim in [
            "",
            "0x",
            "1a2b",
            "0X1a2b",
            "0x1A2B",
            "0x1a2b;",
            "0x1a2b ",
            "0x1a\"2b",
            "0x1g",
            "0x12345678901234567",
            " 0x1a2b",
        ] {
            assert!(WindowAddress::new(ruim).is_err(), "{ruim:?}");
        }
    }

    #[test]
    fn focus_window_expressao_exata() {
        let a = WindowAddress::new("0x1a2b").unwrap();
        assert_eq!(
            HyprCmd::FocusWindow(a).expression(),
            r#"hl.dsp.focus({ window = "address:0x1a2b" })"#
        );
    }

    // T2
    #[tokio::test]
    async fn script_recebe_so_dispatch_e_a_expressao() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("argv.txt");
        let bin = script(
            dir.path(),
            &format!("printf '%s\\n' \"$@\" > {}\necho ok", log.display()),
        );
        let cmd = HyprCmd::FocusWorkspace(ws(3));
        hyprctl(bin, 5000)
            .dispatch(&cmd, &CancellationToken::new())
            .await
            .unwrap();
        let argv = std::fs::read_to_string(&log).unwrap();
        assert_eq!(argv, format!("dispatch\n{}\n", cmd.expression()));
    }

    // T24
    #[tokio::test]
    async fn dispatch_descarta_excedente_do_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), "echo ok\nhead -c 1048576 /dev/zero");
        let start = std::time::Instant::now();
        hyprctl(bin, 5000)
            .dispatch(&HyprCmd::CloseActiveWindow, &CancellationToken::new())
            .await
            .unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn excedente_drenado_deixa_o_processo_terminar() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let bin = script(
            dir.path(),
            &format!(
                "echo $$ > {}\necho ok\nhead -c 1048576 /dev/zero",
                pidfile.display()
            ),
        );
        hyprctl(bin, 5000)
            .dispatch(&HyprCmd::CloseActiveWindow, &CancellationToken::new())
            .await
            .unwrap();
        assert_morto(&pidfile).await;
    }

    #[tokio::test]
    async fn so_a_primeira_linha_ok_vale() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), "echo ok\necho lixo");
        hyprctl(bin, 5000)
            .dispatch(&HyprCmd::CloseActiveWindow, &CancellationToken::new())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn resposta_diferente_de_ok_e_falha_sem_eco_do_argumento() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), "echo \"error: x\"");
        let cmd = HyprCmd::FocusWorkspace(ws(3));
        let e = hyprctl(bin, 5000)
            .dispatch(&cmd, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
        assert!(!e.to_string().contains(&cmd.expression()), "{e}");
        assert!(!e.to_string().contains("error: x"), "{e}");
    }

    #[tokio::test]
    async fn ok_so_na_segunda_linha_e_falha() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), "echo erro\necho ok");
        let e = hyprctl(bin, 5000)
            .dispatch(&HyprCmd::ToggleFloating, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
    }

    #[tokio::test]
    async fn saida_ok_com_codigo_de_erro_e_falha() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), "echo ok\nexit 1");
        let e = hyprctl(bin, 5000)
            .dispatch(&HyprCmd::ToggleFloating, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Failed(_)), "{e:?}");
    }

    #[tokio::test]
    async fn hyprctl_ausente_e_indisponivel() {
        let e = hyprctl(PathBuf::from("/nao/existe/hyprctl"), 5000)
            .dispatch(&HyprCmd::ToggleFloating, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Unavailable(_)), "{e:?}");
    }

    #[tokio::test]
    async fn timeout_termina_o_processo() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let bin = script(
            dir.path(),
            &format!("echo $$ > {}\nexec sleep 5", pidfile.display()),
        );
        let e = hyprctl(bin, 300)
            .dispatch(&HyprCmd::ToggleFloating, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Timeout), "{e:?}");
        assert_morto(&pidfile).await;
    }

    #[tokio::test]
    async fn cancelamento_termina_o_processo() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let bin = script(
            dir.path(),
            &format!("echo $$ > {}\nexec sleep 5", pidfile.display()),
        );
        let token = CancellationToken::new();
        let t2 = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            t2.cancel();
        });
        let e = hyprctl(bin, 5000)
            .dispatch(&HyprCmd::ToggleFloating, &token)
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Cancelled), "{e:?}");
        assert_morto(&pidfile).await;
    }

    #[tokio::test]
    async fn unavailable_sempre_erra() {
        let e = Unavailable
            .dispatch(&HyprCmd::CloseActiveWindow, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, HandsError::Unavailable(_)), "{e:?}");
    }
}
