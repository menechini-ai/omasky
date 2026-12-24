//! Texto para voz: `edge-tts` (serviço Microsoft Edge TTS, em um venv do uv) ou `kokoro`
//! local por um comando externo que recebe o texto pela entrada padrão.
//!
//! Privacidade: no `edge-tts` o texto falado é enviado ao serviço da Microsoft; no `kokoro`
//! nada sai da máquina.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use serde::Deserialize;

/// Configuração de `[mouth]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Mouth {
    pub enabled: bool,
    pub provider: String,
    /// Caminho do executável `edge-tts`. Vazio usa o venv do uv em `~/.local/share/omasky`.
    pub edge_command: String,
    /// Caminho do comando do `kokoro`. Vazio usa `~/.local/share/omasky/kokoro-tts`.
    pub kokoro_command: String,
    pub voice: String,
    pub rate: String,
    pub volume: String,
    pub player: String,
    pub timeout_secs: u64,
}

impl Default for Mouth {
    fn default() -> Self {
        Self {
            enabled: true,
            provider: "edge-tts".into(),
            edge_command: String::new(),
            kokoro_command: String::new(),
            voice: "pt-BR-FranciscaNeural".into(),
            rate: "+0%".into(),
            volume: "+0%".into(),
            player: "ffplay".into(),
            timeout_secs: 30,
        }
    }
}

fn percent_ok(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3
        && b.len() <= 5
        && (b[0] == b'+' || b[0] == b'-')
        && b[b.len() - 1] == b'%'
        && b[1..b.len() - 1].iter().all(u8::is_ascii_digit)
}

/// Converte a taxa do `mouth.rate` para a velocidade numérica do Kokoro (0.5..=2.0).
/// Percentual: `+N%` vira `1.0 + N/100`; `-N%` vira `1.0 - N/100`.
pub fn kokoro_speed(rate: &str) -> Option<f32> {
    let speed = if let Some(rest) = rate.strip_suffix('%') {
        let (sign, digits) = match rest.as_bytes().first() {
            Some(b'+') => (1.0f32, &rest[1..]),
            Some(b'-') => (-1.0f32, &rest[1..]),
            _ => return None,
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n: f32 = digits.parse().ok()?;
        1.0 + sign * (n / 100.0)
    } else {
        rate.parse::<f32>().ok()?
    };
    (speed.is_finite() && (0.5..=2.0).contains(&speed)).then_some(speed)
}

fn valid_kokoro_voice(v: &str) -> bool {
    (1..=40).contains(&v.len())
        && v
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn valid_edge_voice(v: &str) -> bool {
    !v.is_empty()
        && v.starts_with(|c: char| c.is_ascii_alphabetic())
        && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Voz válida para o provider de voz (`edge-tts` ou `kokoro`).
pub fn voice_ok(provider: &str, voice: &str) -> bool {
    match provider {
        "edge-tts" => valid_edge_voice(voice),
        "kokoro" => valid_kokoro_voice(voice),
        _ => false,
    }
}

/// Taxa válida para o provider de voz (`edge-tts`: ±N%; `kokoro`: 0.5..2.0 ou ±N%).
pub fn rate_ok(provider: &str, rate: &str) -> bool {
    match provider {
        "edge-tts" => percent_ok(rate),
        "kokoro" => kokoro_speed(rate).is_some(),
        _ => false,
    }
}

/// Voz padrão de cada provider, usada ao trocar de provider em `settings set`.
pub fn default_voice(provider: &str) -> &'static str {
    match provider {
        "kokoro" => "pf_dora",
        _ => "pt-BR-FranciscaNeural",
    }
}

/// Taxa padrão de cada provider.
pub fn default_rate(provider: &str) -> &'static str {
    match provider {
        "kokoro" => "1.0",
        _ => "+0%",
    }
}

/// Nome do executável do reprodutor, sem o caminho.
pub fn player_name(player: &str) -> &str {
    Path::new(player)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
}

impl Mouth {
    /// `true` quando a voz é local (Kokoro); `edge-tts` envia o texto à Microsoft.
    pub fn is_local(&self) -> bool {
        self.provider == "kokoro"
    }

    pub fn validate(&self) -> Result<(), String> {
        if !matches!(self.provider.as_str(), "edge-tts" | "kokoro") {
            return Err("mouth.provider: use 'edge-tts' ou 'kokoro'".into());
        }
        if self.timeout_secs == 0 {
            return Err("mouth.timeout_secs deve ser maior que zero".into());
        }
        if self.provider == "kokoro" {
            if !valid_kokoro_voice(&self.voice) {
                return Err("mouth.voice: no kokoro use [a-z0-9_-]{1,40}".into());
            }
            if kokoro_speed(&self.rate).is_none() {
                return Err("mouth.rate: no kokoro use 0.5..2.0 ou +/-N%".into());
            }
        } else {
            if !valid_edge_voice(&self.voice) {
                return Err("mouth.voice: use um nome como pt-BR-FranciscaNeural".into());
            }
            if !percent_ok(&self.rate) {
                return Err("mouth.rate e mouth.volume: use o formato +0% ou -10%".into());
            }
        }
        if !percent_ok(&self.volume) {
            return Err("mouth.rate e mouth.volume: use o formato +0% ou -10%".into());
        }
        if !matches!(player_name(&self.player), "ffplay" | "mpv") {
            return Err("mouth.player: use ffplay ou mpv".into());
        }
        Ok(())
    }
}

/// Limite de caracteres falados por vez.
const MAX_SPOKEN: usize = 1000;

#[derive(Debug, Error)]
pub enum MouthError {
    #[error("edge-tts indisponível: {0}")]
    Unavailable(String),
    #[error("falha ao falar: {0}")]
    Failed(String),
    #[error("a fala demorou demais")]
    Timeout,
    #[error("cancelado")]
    Cancelled,
}

#[async_trait]
pub trait Tts: Send + Sync {
    /// Fala o texto. Cancelar o token interrompe a fala imediatamente (barge-in).
    async fn speak(&self, text: &str, token: &CancellationToken) -> Result<(), MouthError>;
}

pub struct EdgeTts {
    cmd: PathBuf,
    cfg: Mouth,
    dir: PathBuf,
    counter: AtomicU64,
}

impl EdgeTts {
    /// `edge_command`: caminho do executável `edge-tts` já resolvido.
    pub fn new(cfg: &Mouth, edge_command: PathBuf, runtime_dir: PathBuf) -> Self {
        Self {
            cmd: edge_command,
            cfg: cfg.clone(),
            dir: runtime_dir,
            counter: AtomicU64::new(0),
        }
    }

    fn file(&self) -> PathBuf {
        self.dir.join(format!(
            "tts-{}-{}.mp3",
            std::process::id(),
            self.counter.fetch_add(1, Ordering::Relaxed)
        ))
    }

    async fn run(&self, cmd: &mut Command, missing: &str) -> Result<(), MouthError> {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let child = cmd.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                MouthError::Unavailable(format!("{missing} não encontrado"))
            }
            _ => MouthError::Failed(e.to_string()),
        })?;
        let out = child
            .wait_with_output()
            .await
            .map_err(|e| MouthError::Failed(e.to_string()))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(MouthError::Failed(
                String::from_utf8_lossy(&out.stderr)
                    .lines()
                    .last()
                    .unwrap_or("sem mensagem")
                    .to_string(),
            ))
        }
    }

    async fn synth_and_play(&self, text: &str, file: &PathBuf) -> Result<(), MouthError> {
        // Valores com `=`: um texto ou taxa começando com "-" não vira opção.
        let mut synth = Command::new(&self.cmd);
        synth
            .arg(format!("--voice={}", self.cfg.voice))
            .arg(format!("--rate={}", self.cfg.rate))
            .arg(format!("--volume={}", self.cfg.volume))
            .arg(format!("--text={text}"))
            .arg(format!("--write-media={}", file.display()));
        self.run(&mut synth, &self.cmd.display().to_string())
            .await?;

        let mut play = Command::new(&self.cfg.player);
        match player_name(&self.cfg.player) {
            "mpv" => play.args(["--no-video", "--really-quiet"]),
            _ => play.args(["-nodisp", "-autoexit", "-loglevel", "quiet"]),
        };
        play.arg(file);
        self.run(&mut play, &self.cfg.player).await
    }
}

#[async_trait]
impl Tts for EdgeTts {
    async fn speak(&self, text: &str, token: &CancellationToken) -> Result<(), MouthError> {
        let text: String = text.trim().chars().take(MAX_SPOKEN).collect();
        if text.is_empty() {
            return Ok(());
        }
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.dir)
                .map_err(|e| MouthError::Failed(e.to_string()))?;
        }
        let file = self.file();
        let result = tokio::select! {
            _ = token.cancelled() => Err(MouthError::Cancelled),
            r = tokio::time::timeout(Duration::from_secs(self.cfg.timeout_secs), self.synth_and_play(&text, &file)) => {
                r.unwrap_or(Err(MouthError::Timeout))
            }
        };
        let _ = std::fs::remove_file(&file);
        result
    }
}

/// Voz local Kokoro: comando fixo, texto pela entrada padrão, WAV temporário 0600 apagado
/// sempre. Causa de `Debug`/erro nunca traz o texto falado.
#[derive(Debug)]
pub struct KokoroTts {
    cmd: PathBuf,
    cfg: Mouth,
    dir: PathBuf,
    counter: AtomicU64,
}

impl KokoroTts {
    pub fn new(cfg: &Mouth, command: PathBuf, runtime_dir: PathBuf) -> Self {
        Self {
            cmd: command,
            cfg: cfg.clone(),
            dir: runtime_dir,
            counter: AtomicU64::new(0),
        }
    }

    fn file(&self) -> PathBuf {
        self.dir.join(format!(
            "kokoro-{}-{}.wav",
            std::process::id(),
            self.counter.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn make_file(&self, file: &Path) -> Result<(), MouthError> {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::remove_file(file);
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(file)
            .map_err(|_| MouthError::Failed("não consegui criar o arquivo de áudio".into()))?;
        Ok(())
    }

    async fn run_synth(&self, text: &str, file: &Path) -> Result<(), MouthError> {
        let speed = kokoro_speed(&self.cfg.rate).unwrap_or(1.0);
        let mut synth = Command::new(&self.cmd);
        synth
            .arg(format!("--voice={}", self.cfg.voice))
            .arg(format!("--speed={speed}"))
            .arg(format!("--output={}", file.display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = synth.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                MouthError::Unavailable("kokoro não encontrado".into())
            } else {
                MouthError::Failed("não consegui iniciar o kokoro".into())
            }
        })?;
        if let Some(mut stdin) = child.stdin.take()
            && stdin.write_all(text.as_bytes()).await.is_err()
        {
            let _ = child.start_kill();
            return Err(MouthError::Failed("falha ao passar o texto ao kokoro".into()));
        }
        let status = child
            .wait()
            .await
            .map_err(|_| MouthError::Failed("falha ao executar o kokoro".into()))?;
        if status.success() {
            Ok(())
        } else {
            Err(MouthError::Failed("falha ao falar com o kokoro".into()))
        }
    }

    async fn run_player(&self, file: &Path) -> Result<(), MouthError> {
        let mut play = Command::new(&self.cfg.player);
        match player_name(&self.cfg.player) {
            "mpv" => play.args(["--no-video", "--really-quiet"]),
            _ => play.args(["-nodisp", "-autoexit", "-loglevel", "quiet"]),
        };
        play.arg(file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = play
            .spawn()
            .map_err(|_| MouthError::Failed("reprodutor de áudio indisponível".into()))?;
        let status = child
            .wait()
            .await
            .map_err(|_| MouthError::Failed("falha no reprodutor de áudio".into()))?;
        if status.success() {
            Ok(())
        } else {
            Err(MouthError::Failed("falha no reprodutor de áudio".into()))
        }
    }

    async fn synth_and_play(&self, text: &str, file: &Path) -> Result<(), MouthError> {
        self.run_synth(text, file).await?;
        self.run_player(file).await
    }
}

#[async_trait]
impl Tts for KokoroTts {
    async fn speak(&self, text: &str, token: &CancellationToken) -> Result<(), MouthError> {
        let text: String = text.trim().chars().take(MAX_SPOKEN).collect();
        if text.is_empty() {
            return Ok(());
        }
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.dir)
                .map_err(|_| MouthError::Failed("não consegui preparar a pasta de execução".into()))?;
        }
        let file = self.file();
        let result = if let Err(e) = self.make_file(&file) {
            Err(e)
        } else {
            tokio::select! {
                _ = token.cancelled() => Err(MouthError::Cancelled),
                r = tokio::time::timeout(
                    Duration::from_secs(self.cfg.timeout_secs),
                    self.synth_and_play(&text, &file),
                ) => r.unwrap_or(Err(MouthError::Timeout)),
            }
        };
        let _ = std::fs::remove_file(&file);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(path: &std::path::Path, body: &str) {
        std::fs::write(
            path,
            format!("#!/bin/sh\n{}\n{body}\n", omasky_testutil::PROBE_GUARD),
        )
        .unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        omasky_testutil::wait_executable(path);
    }

    fn tts(dir: &std::path::Path, edge: &str, player: &str, timeout: u64) -> EdgeTts {
        let edge_path = dir.join("edge");
        script(&edge_path, edge);
        let player_path = dir.join("ffplay");
        script(&player_path, player);
        let cfg = Mouth {
            player: player_path.to_string_lossy().into(),
            timeout_secs: timeout,
            ..Mouth::default()
        };
        EdgeTts::new(&cfg, edge_path, dir.join("run"))
    }

    // Grava os argumentos recebidos e cria o arquivo de mídia como o edge-tts real faria.
    fn edge_ok(dir: &std::path::Path) -> String {
        format!(
            "echo \"$@\" > '{d}/edge-args'\nfor a in \"$@\"; do case \"$a\" in --write-media=*) touch \"${{a#--write-media=}}\";; esac; done",
            d = dir.display()
        )
    }

    #[tokio::test]
    async fn fala_e_apaga_o_arquivo() {
        let d = tempfile::tempdir().unwrap();
        let t = tts(d.path(), &edge_ok(d.path()), "exit 0", 5);
        t.speak("Você disse: olá", &CancellationToken::new())
            .await
            .unwrap();
        let args = std::fs::read_to_string(d.path().join("edge-args")).unwrap();
        assert!(args.contains("--voice=pt-BR-FranciscaNeural"), "{args}");
        assert!(args.contains("--text=Você disse: olá"), "{args}");
        let left: Vec<_> = std::fs::read_dir(d.path().join("run")).unwrap().collect();
        assert!(left.is_empty(), "arquivo temporário ficou: {left:?}");
    }

    #[tokio::test]
    async fn texto_com_hifen_vira_valor_da_opcao() {
        let d = tempfile::tempdir().unwrap();
        let t = tts(d.path(), &edge_ok(d.path()), "exit 0", 5);
        t.speak("--help", &CancellationToken::new()).await.unwrap();
        assert!(
            std::fs::read_to_string(d.path().join("edge-args"))
                .unwrap()
                .contains("--text=--help")
        );
    }

    #[tokio::test]
    async fn edge_tts_ausente() {
        let d = tempfile::tempdir().unwrap();
        let t = EdgeTts::new(
            &Mouth::default(),
            PathBuf::from("/nao/existe/edge-tts"),
            d.path().join("run"),
        );
        assert!(matches!(
            t.speak("oi", &CancellationToken::new()).await,
            Err(MouthError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn falha_do_edge_tts() {
        let d = tempfile::tempdir().unwrap();
        let t = tts(d.path(), "echo 'sem rede' >&2; exit 1", "exit 0", 5);
        match t.speak("oi", &CancellationToken::new()).await {
            Err(MouthError::Failed(m)) => assert_eq!(m, "sem rede"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn timeout() {
        let d = tempfile::tempdir().unwrap();
        let t = tts(d.path(), "sleep 5", "exit 0", 1);
        let r = t.speak("oi", &CancellationToken::new()).await;
        assert!(matches!(r, Err(MouthError::Timeout)), "{r:?}");
    }

    #[tokio::test]
    async fn cancelar_interrompe_a_reproducao() {
        let d = tempfile::tempdir().unwrap();
        let t = tts(d.path(), &edge_ok(d.path()), "sleep 5", 10);
        let token = CancellationToken::new();
        let t2 = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            t2.cancel();
        });
        let started = std::time::Instant::now();
        assert!(matches!(
            t.speak("oi", &token).await,
            Err(MouthError::Cancelled)
        ));
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(
            std::fs::read_dir(d.path().join("run"))
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[tokio::test]
    async fn texto_vazio_nao_faz_nada() {
        let d = tempfile::tempdir().unwrap();
        let t = tts(d.path(), "exit 1", "exit 1", 5);
        t.speak("   ", &CancellationToken::new()).await.unwrap();
    }

    fn kokoro_tts(dir: &std::path::Path, body: &str, timeout: u64) -> (KokoroTts, PathBuf) {
        let cmd = dir.join("kokoro");
        script(&cmd, body);
        let player = dir.join("ffplay");
        script(&player, "exit 0");
        let cfg = Mouth {
            provider: "kokoro".into(),
            voice: "af_heart".into(),
            rate: "1.0".into(),
            player: player.to_string_lossy().into(),
            timeout_secs: timeout,
            ..Mouth::default()
        };
        (KokoroTts::new(&cfg, cmd, dir.join("run")), dir.join("run"))
    }

    #[test]
    fn validacao_cobre_edge_e_kokoro() {
        let mut m = Mouth::default();
        m.validate().unwrap();
        m.provider = "kokoro".into();
        m.voice = "pt-BR-FranciscaNeural".into();
        assert!(m.validate().is_err());
        m.voice = "af_heart".into();
        m.rate = "1.0".into();
        m.validate().unwrap();
        m.rate = "+0%".into();
        m.validate().unwrap();
        m.rate = "2.5".into();
        assert!(m.validate().is_err());
        m.rate = "+20%".into();
        m.validate().unwrap();
        assert_eq!(kokoro_speed("+0%"), Some(1.0));
        assert_eq!(kokoro_speed("1.5"), Some(1.5));
        assert_eq!(kokoro_speed("0.4"), None);
        m.provider = "outro".into();
        assert!(m.validate().is_err());
    }

    #[tokio::test]
    async fn kokoro_usa_stdin_arquivo_0600_e_apaga() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let body = format!(
            "echo \"$@\" > '{d}/kargs'\ncat > '{d}/kstdin'\nout=\"\"\nfor a in \"$@\"; do case \"$a\" in --output=*) out=\"${{a#--output=}}\";; esac; done\n[ -n \"$out\" ] && echo wav > \"$out\"\nstat -c %a \"$out\" > '{d}/kmode'",
            d = d.path().display()
        );
        let (t, run) = kokoro_tts(d.path(), &body, 5);
        t.speak("olá segredo", &CancellationToken::new()).await.unwrap();
        let args = std::fs::read_to_string(d.path().join("kargs")).unwrap();
        assert!(args.contains("--voice=af_heart"), "{args}");
        assert!(args.contains("--speed=1"), "{args}");
        assert!(!args.contains("olá segredo"), "texto vazou no argv: {args}");
        assert_eq!(
            std::fs::read_to_string(d.path().join("kstdin")).unwrap(),
            "olá segredo"
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("kmode"))
                .unwrap()
                .trim(),
            "600"
        );
        assert!(std::fs::read_dir(&run).unwrap().next().is_none());
        let _: &dyn std::fmt::Debug = &t;
        // Arquivo temporário nunca sobra.
        let dir_mode = std::fs::metadata(&run).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
    }

    #[tokio::test]
    async fn kokoro_falha_e_ausente_sao_erro_fixo_sem_texto() {
        let d = tempfile::tempdir().unwrap();
        let (t, _) = kokoro_tts(d.path(), "echo segredo >&2; exit 1", 5);
        match t.speak("segredo", &CancellationToken::new()).await {
            Err(MouthError::Failed(msg)) => assert!(!msg.contains("segredo") && !msg.contains("segredo"), "{msg}"),
            other => panic!("{other:?}"),
        }
        let cfg = Mouth {
            provider: "kokoro".into(),
            voice: "af_heart".into(),
            rate: "1.0".into(),
            ..Mouth::default()
        };
        let t = KokoroTts::new(&cfg, PathBuf::from("/nao/existe/kokoro"), d.path().join("run"));
        match t.speak("segredo", &CancellationToken::new()).await {
            Err(MouthError::Unavailable(msg)) => {
                assert!(!msg.contains("segredo"), "{msg}");
                assert!(!msg.contains("segredo"), "{msg}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn kokoro_timeout_e_cancelamento_apagam_o_arquivo() {
        let d = tempfile::tempdir().unwrap();
        let body = "out=\"\"\nfor a in \"$@\"; do case \"$a\" in --output=*) out=\"${a#--output=}\";; esac; done\n[ -n \"$out\" ] && echo wav > \"$out\"\nexec sleep 10";
        let (t, run) = kokoro_tts(d.path(), body, 1);
        let r = t.speak("oi", &CancellationToken::new()).await;
        assert!(matches!(r, Err(MouthError::Timeout)), "{r:?}");
        assert!(std::fs::read_dir(&run).unwrap().next().is_none());

        let (t, run) = kokoro_tts(d.path(), body, 10);
        let token = CancellationToken::new();
        let t2 = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            t2.cancel();
        });
        let started = std::time::Instant::now();
        assert!(matches!(
            t.speak("oi", &token).await,
            Err(MouthError::Cancelled)
        ));
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(std::fs::read_dir(&run).unwrap().next().is_none());
    }
}
