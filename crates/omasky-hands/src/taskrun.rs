//! Runner das tarefas de fundo: lança `prlimit … bwrap …` (argv de `sandbox_argv`), grava a
//! saída num log 0600 e mata o grupo no timeout, no cancelamento e no excesso de saída.
//!
//! A saída da tarefa é dado não confiável: só vai ao log, nunca a `tracing` nem a erro.
//! O runner NUNCA apaga log. A retenção é por recusa: acima dos limites a tarefa não inicia
//! e o usuário limpa a pasta.

use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use thiserror::Error;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::sandbox::{
    Bins, SandboxCtx, SandboxError, TaskSpec, probe_spec, resolve_binds, sandbox_argv,
};

/// Máximo de logs por id, no diretório e de bytes no total (decisão 10).
const MAX_LOGS_PER_ID: usize = 50;
const MAX_LOGS_TOTAL: usize = 200;
const MAX_LOG_BYTES: u64 = 64 * 1024 * 1024;
const KILL_BINS: &[&str] = &["/usr/bin/kill", "/bin/kill"];
const KILL_WAIT: Duration = Duration::from_secs(2);
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const MSG_PROBE: &str = "o sandbox não funciona nesta máquina: a sonda do bwrap falhou";

/// `O_NOFOLLOW` do Linux (sem `libc`): `create_new` já recusa symlink, esta flag reforça.
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
const O_NOFOLLOW: i32 = 0o100000;
#[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
const O_NOFOLLOW: i32 = 0o400000;

static SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunResult {
    Finished,
    Failed(i32),
    Timeout,
    Cancelled,
    OutputLimit,
    SpawnFailed,
}

impl RunResult {
    fn name(self) -> &'static str {
        match self {
            Self::Finished => "finished",
            Self::Failed(_) => "failed",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::OutputLimit => "output_limit",
            Self::SpawnFailed => "spawn_failed",
        }
    }

    fn code(self) -> i32 {
        match self {
            Self::Finished => 0,
            Self::Failed(n) => n,
            _ => -1,
        }
    }
}

#[derive(Debug)]
pub struct RunReport {
    pub result: RunResult,
    /// Bytes de saída gravados no log (sem cabeçalho nem rodapé).
    pub bytes: u64,
    pub log: PathBuf,
}

#[derive(Debug, Error)]
pub enum TaskRunError {
    #[error("{0}")]
    Sandbox(#[from] SandboxError),
    #[error("o diretório de logs está cheio; apague logs antigos em {}", .0.display())]
    LogDirFull(PathBuf),
    #[error("diretório de logs inseguro: precisa ser seu, 0700 e sem symlink")]
    LogDirUnsafe,
    #[error("falha ao gravar o log da tarefa")]
    Io(#[source] std::io::Error),
}

pub struct TaskRunner {
    pub bins: Bins,
    pub log_dir: PathBuf,
}

fn epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Diretório de logs: criado 0700; existente precisa ser real, do dono e sem acesso a outros.
fn ensure_log_dir(dir: &Path) -> Result<(), TaskRunError> {
    if fs::symlink_metadata(dir).is_err() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(TaskRunError::Io)?;
    }
    let meta = fs::symlink_metadata(dir).map_err(TaskRunError::Io)?;
    let me = fs::metadata("/proc/self").map_err(TaskRunError::Io)?.uid();
    if meta.is_dir() && meta.uid() == me && meta.mode() & 0o077 == 0 {
        Ok(())
    } else {
        Err(TaskRunError::LogDirUnsafe)
    }
}

/// Recusa (nunca remove) se já há logs demais do id, no diretório ou em bytes.
fn check_retention(dir: &Path, id: &str) -> Result<(), TaskRunError> {
    let prefix = format!("{id}-");
    let (mut total, mut per_id, mut bytes) = (0usize, 0usize, 0u64);
    for entry in fs::read_dir(dir).map_err(TaskRunError::Io)?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !(meta.is_file() && name.ends_with(".log")) {
            continue;
        }
        total += 1;
        bytes += meta.len();
        per_id += usize::from(name.starts_with(&prefix));
    }
    if per_id >= MAX_LOGS_PER_ID || total >= MAX_LOGS_TOTAL || bytes >= MAX_LOG_BYTES {
        return Err(TaskRunError::LogDirFull(dir.to_path_buf()));
    }
    Ok(())
}

/// `<id>-<epoch>-<seq>.log`, `create_new` 0600; colisão tenta o próximo `seq`.
fn create_log(dir: &Path, id: &str, now: u64) -> Result<(File, PathBuf), TaskRunError> {
    for _ in 0..1000 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{id}-{now}-{seq}.log"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(O_NOFOLLOW)
            .open(&path)
        {
            Ok(f) => return Ok((f, path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(TaskRunError::Io(e)),
        }
    }
    Err(TaskRunError::Io(std::io::ErrorKind::AlreadyExists.into()))
}

/// Arquivo de log com teto de bytes de saída.
struct Log {
    file: File,
    max: u64,
    written: u64,
    last: Option<u8>,
}

impl Log {
    fn raw(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.file.write_all(data)
    }

    /// Grava até o teto; devolve `true` se `data` passou dele.
    fn append(&mut self, data: &[u8]) -> std::io::Result<bool> {
        let room = usize::try_from(self.max - self.written).unwrap_or(usize::MAX);
        let take = data.len().min(room);
        if take > 0 {
            self.raw(&data[..take])?;
            self.written += take as u64;
            self.last = Some(data[take - 1]);
        }
        Ok(take < data.len())
    }

    /// Linha de marcador sempre em linha própria, mesmo se a saída não terminou em `\n`.
    fn marker(&mut self, line: &str) -> std::io::Result<()> {
        if self.last.is_some_and(|b| b != b'\n') {
            self.raw(b"\n")?;
            self.last = Some(b'\n');
        }
        self.raw(format!("{line}\n").as_bytes())
    }
}

enum Pumped {
    Eof,
    Over,
}

/// Lê stdout e stderr juntos, sob um único teto, até os dois fecharem ou o teto estourar.
async fn pump(
    mut out: ChildStdout,
    mut err: ChildStderr,
    log: &mut Log,
) -> std::io::Result<Pumped> {
    let (mut ob, mut eb) = ([0u8; 8192], [0u8; 8192]);
    let (mut out_open, mut err_open) = (true, true);
    while out_open || err_open {
        let (is_out, n) = tokio::select! {
            r = out.read(&mut ob), if out_open => (true, r.unwrap_or(0)),
            r = err.read(&mut eb), if err_open => (false, r.unwrap_or(0)),
        };
        if n == 0 {
            if is_out {
                out_open = false;
            } else {
                err_open = false;
            }
        } else if log.append(&(if is_out { ob } else { eb })[..n])? {
            return Ok(Pumped::Over);
        }
    }
    Ok(Pumped::Eof)
}

/// Mata o grupo `pid` por `kill -KILL -- -<pid>` (sem libc), com o `kill` de caminho fixo.
async fn kill_pgid(pid: u32) {
    let Some(kill) = KILL_BINS.iter().find(|k| Path::new(k).exists()) else {
        return;
    };
    let _ = tokio::time::timeout(
        KILL_WAIT,
        Command::new(kill)
            .args(["-KILL", "--"])
            .arg(format!("-{pid}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
    )
    .await;
}

/// Mata o grupo inteiro; `start_kill` é a reserva se não houver `kill` absoluto.
async fn kill_group(child: &mut Child) {
    if let Some(pid) = child.id() {
        kill_pgid(pid).await;
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(KILL_WAIT, child.wait()).await;
}

fn command(bins: &Bins, args: &[String]) -> Command {
    let mut c = Command::new(&bins.prlimit);
    c.args(args)
        .env_clear()
        .stdin(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    c
}

/// Espera `fut` até o cancelamento ou o prazo; os dois viram o resultado correspondente.
async fn bounded<T>(
    token: &CancellationToken,
    deadline: Instant,
    fut: impl Future<Output = T>,
) -> Result<T, RunResult> {
    tokio::select! {
        _ = token.cancelled() => Err(RunResult::Cancelled),
        _ = tokio::time::sleep_until(deadline) => Err(RunResult::Timeout),
        v = fut => Ok(v),
    }
}

enum Ended {
    Exit(ExitStatus),
    Stop(RunResult),
    Io(std::io::Error),
}

fn exit_result(status: ExitStatus) -> RunResult {
    use std::os::unix::process::ExitStatusExt;
    match status.code() {
        Some(0) => RunResult::Finished,
        Some(n) => RunResult::Failed(n),
        None => RunResult::Failed(status.signal().map_or(-1, |s| 128 + s)),
    }
}

impl TaskRunner {
    /// Checagem prévia, sem lançar nada: binds resolvem e não são proibidos; diretório de logs
    /// seguro (criado se faltar) e dentro da retenção. Recusa cedo, antes de `run`.
    pub fn preflight(&self, spec: &TaskSpec, ctx: &SandboxCtx) -> Result<(), TaskRunError> {
        resolve_binds(spec, ctx)?;
        self.check_log_dir(&spec.id)
    }

    fn check_log_dir(&self, id: &str) -> Result<(), TaskRunError> {
        ensure_log_dir(&self.log_dir)?;
        check_retention(&self.log_dir, id)
    }

    /// Roda a tarefa no sandbox. `argv_final` já vem com os parâmetros substituídos.
    pub async fn run(
        &self,
        spec: &TaskSpec,
        argv_final: &[String],
        ctx: &SandboxCtx,
        token: &CancellationToken,
    ) -> Result<RunReport, TaskRunError> {
        let args = sandbox_argv(spec, argv_final, ctx, &self.bins)?;
        self.check_log_dir(&spec.id)?;
        let start = epoch();
        let (file, path) = create_log(&self.log_dir, &spec.id, start)?;
        let mut log = Log {
            file,
            max: spec.limits.max_output as u64,
            written: 0,
            last: None,
        };
        log.marker(&format!("# omasky task id={} inicio={start}", spec.id))
            .map_err(TaskRunError::Io)?;
        let spawned = command(&self.bins, &args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let result = match spawned {
            Err(_) => RunResult::SpawnFailed,
            Ok(child) => self.supervise(child, spec, token, &mut log).await?,
        };
        if result == RunResult::OutputLimit {
            log.marker("# truncado").map_err(TaskRunError::Io)?;
        }
        log.marker(&format!(
            "# fim resultado={} codigo={} bytes={}",
            result.name(),
            result.code(),
            log.written
        ))
        .map_err(TaskRunError::Io)?;
        Ok(RunReport {
            result,
            bytes: log.written,
            log: path,
        })
    }

    async fn supervise(
        &self,
        mut child: Child,
        spec: &TaskSpec,
        token: &CancellationToken,
        log: &mut Log,
    ) -> Result<RunResult, TaskRunError> {
        let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
            kill_group(&mut child).await;
            return Ok(RunResult::SpawnFailed);
        };
        let pid = child.id();
        let deadline = Instant::now() + spec.limits.timeout;
        let ended = match bounded(token, deadline, pump(out, err, log)).await {
            Err(stop) => Ended::Stop(stop),
            Ok(Err(e)) => Ended::Io(e),
            Ok(Ok(Pumped::Over)) => Ended::Stop(RunResult::OutputLimit),
            Ok(Ok(Pumped::Eof)) => match bounded(token, deadline, child.wait()).await {
                Err(stop) => Ended::Stop(stop),
                Ok(Ok(status)) => Ended::Exit(status),
                Ok(Err(e)) => Ended::Io(e),
            },
        };
        match ended {
            Ended::Exit(status) => {
                // netos órfãos: o líder já foi colhido, o grupo ainda pode ter vivos
                if let Some(pid) = pid {
                    kill_pgid(pid).await;
                }
                Ok(exit_result(status))
            }
            Ended::Stop(result) => {
                kill_group(&mut child).await;
                Ok(result)
            }
            Ended::Io(e) => {
                kill_group(&mut child).await;
                Err(TaskRunError::Io(e))
            }
        }
    }
}

/// Sonda de `check`: a mesma montagem do runner com `probe_spec` (`/usr/bin/true`).
/// Em falha devolve frase fixa, sem a saída do `bwrap`.
pub async fn check_sandbox(bins: &Bins, ctx: &SandboxCtx) -> Result<(), String> {
    let argv = vec!["/usr/bin/true".to_string()];
    let args = sandbox_argv(&probe_spec(), &argv, ctx, bins).map_err(|_| MSG_PROBE.to_string())?;
    let mut child = command(bins, &args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| MSG_PROBE.to_string())?;
    match tokio::time::timeout(PROBE_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(_) => Err(MSG_PROBE.to_string()),
        Err(_) => {
            kill_group(&mut child).await;
            Err(MSG_PROBE.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::Limits;
    use omasky_testutil::fake_bin;
    use std::os::unix::fs::PermissionsExt;

    struct Rig {
        _dir: tempfile::TempDir,
        dir: PathBuf,
        runner: TaskRunner,
        ctx: SandboxCtx,
    }

    /// `prlimit` falso: grava o primeiro argumento e executa o que vem depois do `--`.
    fn rig(bwrap_body: &str) -> Rig {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().canonicalize().unwrap();
        let prlimit = fake_bin(
            &dir,
            "prlimit",
            &format!(
                "echo \"$1\" > {}/prlimit_arg\nwhile [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec \"$@\"",
                dir.display()
            ),
        );
        let bwrap = fake_bin(&dir, "bwrap", bwrap_body);
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let ctx = SandboxCtx {
            config_dir: home.join(".config/omasky"),
            state_dir: home.join(".local/state/omasky"),
            home,
            runtime_dir: dir.join("run"),
            daemon_pid: 4242,
        };
        let runner = TaskRunner {
            bins: Bins { bwrap, prlimit },
            log_dir: dir.join("logs/tasks"),
        };
        Rig {
            _dir: t,
            dir,
            runner,
            ctx,
        }
    }

    fn spec(timeout: Duration, max_output: usize) -> TaskSpec {
        TaskSpec {
            id: "t".into(),
            argv: vec!["/usr/bin/true".into()],
            cwd: "/tmp".into(),
            binds: Vec::new(),
            network: false,
            limits: Limits {
                timeout,
                max_output,
                memory_mib: 1024,
            },
        }
    }

    fn ok_spec() -> TaskSpec {
        spec(Duration::from_secs(20), 256 * 1024)
    }

    fn cmd(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    async fn assert_morto(pidfile: &Path) {
        let pid = std::fs::read_to_string(pidfile)
            .expect("script não gravou o pid")
            .trim()
            .to_string();
        for _ in 0..150 {
            match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Err(_) => return,
                Ok(s) if s.contains(") Z") => return,
                Ok(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
        panic!("processo {pid} continua vivo");
    }

    async fn run(r: &Rig, spec: &TaskSpec, token: &CancellationToken) -> RunReport {
        r.runner
            .run(spec, &cmd(&["/usr/bin/true"]), &r.ctx, token)
            .await
            .unwrap()
    }

    const DORMINHOCO: &str = "echo $$ > \"$(dirname \"$0\")/fpid\"\nsleep 60 &\necho $! > \"$(dirname \"$0\")/npid\"\nwait";

    // T17
    #[tokio::test]
    async fn log_0600_em_diretorio_0700_com_cabecalho_e_rodape() {
        let r = rig("echo ola");
        let rep = run(&r, &ok_spec(), &CancellationToken::new()).await;
        assert_eq!(rep.result, RunResult::Finished);
        let dmode = std::fs::metadata(&r.runner.log_dir)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(dmode & 0o777, 0o700);
        let fmode = std::fs::metadata(&rep.log).unwrap().permissions().mode();
        assert_eq!(fmode & 0o777, 0o600);
        let nome = rep.log.file_name().unwrap().to_str().unwrap().to_string();
        assert!(nome.starts_with("t-") && nome.ends_with(".log"), "{nome}");
        let txt = std::fs::read_to_string(&rep.log).unwrap();
        let linhas: Vec<&str> = txt.lines().collect();
        assert!(linhas[0].starts_with("# omasky task id=t inicio="), "{txt}");
        assert_eq!(linhas[1], "ola");
        assert_eq!(
            linhas.last().copied().unwrap(),
            "# fim resultado=finished codigo=0 bytes=4"
        );
        assert_eq!(rep.bytes, 4);
        // `prlimit` envolveu o `bwrap`.
        let arg = std::fs::read_to_string(r.dir.join("prlimit_arg")).unwrap();
        assert!(arg.starts_with("--as="), "{arg}");
    }

    // T18
    #[tokio::test]
    async fn saida_acima_do_teto_mata_e_trunca() {
        let r = rig(
            "echo $$ > \"$(dirname \"$0\")/fpid\"\nhead -c 307200 /dev/zero | tr '\\0' x\nsleep 60",
        );
        let rep = run(&r, &ok_spec(), &CancellationToken::new()).await;
        assert_eq!(rep.result, RunResult::OutputLimit);
        assert_eq!(rep.bytes, 256 * 1024);
        let txt = std::fs::read(&rep.log).unwrap();
        assert!(txt.len() <= 256 * 1024 + 512, "{}", txt.len());
        let s = String::from_utf8_lossy(&txt);
        assert!(s.contains("\n# truncado\n"));
        assert!(
            s.trim_end()
                .ends_with("resultado=output_limit codigo=-1 bytes=262144")
        );
        assert_morto(&r.dir.join("fpid")).await;
    }

    // T19
    #[tokio::test]
    async fn timeout_mata_o_grupo() {
        let r = rig(DORMINHOCO);
        let rep = run(
            &r,
            &spec(Duration::from_secs(1), 4096),
            &CancellationToken::new(),
        )
        .await;
        assert_eq!(rep.result, RunResult::Timeout);
        assert_morto(&r.dir.join("fpid")).await;
        assert_morto(&r.dir.join("npid")).await;
        let txt = std::fs::read_to_string(&rep.log).unwrap();
        assert!(txt.contains("# fim resultado=timeout"), "{txt}");
    }

    // T20
    #[tokio::test]
    async fn cancelamento_mata_o_grupo() {
        let r = rig(DORMINHOCO);
        let token = CancellationToken::new();
        let t2 = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(700)).await;
            t2.cancel();
        });
        let rep = run(&r, &ok_spec(), &token).await;
        assert_eq!(rep.result, RunResult::Cancelled);
        assert_morto(&r.dir.join("fpid")).await;
        assert_morto(&r.dir.join("npid")).await;
        let txt = std::fs::read_to_string(&rep.log).unwrap();
        assert!(txt.contains("# fim resultado=cancelled"), "{txt}");
    }

    // T21
    #[tokio::test]
    async fn diretorio_de_logs_cheio_recusa_sem_apagar() {
        let r = rig("echo $$ >> \"$(dirname \"$0\")/chamadas\"");
        std::fs::create_dir_all(&r.runner.log_dir).unwrap();
        std::fs::set_permissions(&r.runner.log_dir, std::fs::Permissions::from_mode(0o700))
            .unwrap();
        for i in 0..50 {
            std::fs::write(r.runner.log_dir.join(format!("t-1-{i}.log")), "x").unwrap();
        }
        let e = r
            .runner
            .run(
                &ok_spec(),
                &cmd(&["/usr/bin/true"]),
                &r.ctx,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(e, TaskRunError::LogDirFull(_)), "{e:?}");
        assert_eq!(
            e.to_string(),
            format!(
                "o diretório de logs está cheio; apague logs antigos em {}",
                r.runner.log_dir.display()
            )
        );
        assert_eq!(std::fs::read_dir(&r.runner.log_dir).unwrap().count(), 50);
        assert!(!r.dir.join("chamadas").exists());
        // Outro id ainda cabe.
        let mut outro = ok_spec();
        outro.id = "u".into();
        let rep = run(&r, &outro, &CancellationToken::new()).await;
        assert_eq!(rep.result, RunResult::Finished);
        assert_eq!(std::fs::read_dir(&r.runner.log_dir).unwrap().count(), 51);
    }

    #[tokio::test]
    async fn diretorio_de_logs_inseguro_e_recusado() {
        let r = rig("true");
        std::fs::create_dir_all(&r.runner.log_dir).unwrap();
        std::fs::set_permissions(&r.runner.log_dir, std::fs::Permissions::from_mode(0o770))
            .unwrap();
        let e = r
            .runner
            .run(
                &ok_spec(),
                &cmd(&["/usr/bin/true"]),
                &r.ctx,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(e, TaskRunError::LogDirUnsafe), "{e:?}");
        // Symlink no lugar do diretório.
        let alvo = r.dir.join("alvo");
        std::fs::create_dir(&alvo).unwrap();
        std::fs::set_permissions(&alvo, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = r.dir.join("link");
        std::os::unix::fs::symlink(&alvo, &link).unwrap();
        let runner = TaskRunner {
            bins: r.runner.bins.clone(),
            log_dir: link,
        };
        let e = runner
            .run(
                &ok_spec(),
                &cmd(&["/usr/bin/true"]),
                &r.ctx,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(e, TaskRunError::LogDirUnsafe), "{e:?}");
    }

    // T22
    #[tokio::test]
    async fn filho_sem_ambiente_e_stdin_nulo() {
        let r = rig("/usr/bin/env\nreadlink /proc/self/fd/0\nread x && echo leu");
        let rep = run(&r, &ok_spec(), &CancellationToken::new()).await;
        let txt = std::fs::read_to_string(&rep.log).unwrap();
        let corpo: Vec<&str> = txt.lines().filter(|l| !l.starts_with("# ")).collect();
        assert!(corpo.contains(&"/dev/null"), "{txt}");
        assert!(!corpo.contains(&"leu"), "{txt}");
        for l in corpo.iter().filter(|l| l.contains('=')) {
            assert!(
                ["PWD=", "SHLVL=", "_=", "OLDPWD="]
                    .iter()
                    .any(|p| l.starts_with(p)),
                "variável inesperada: {l}"
            );
        }
    }

    // T23
    #[tokio::test]
    async fn codigo_de_saida_vira_resultado() {
        let r = rig("exit 0");
        assert_eq!(
            run(&r, &ok_spec(), &CancellationToken::new()).await.result,
            RunResult::Finished
        );
        let r3 = rig("exit 3");
        let rep = run(&r3, &ok_spec(), &CancellationToken::new()).await;
        assert_eq!(rep.result, RunResult::Failed(3));
        let txt = std::fs::read_to_string(&rep.log).unwrap();
        assert!(
            txt.contains("# fim resultado=failed codigo=3 bytes=0"),
            "{txt}"
        );
        let mut sem = rig("exit 0");
        sem.runner.bins.prlimit = sem.dir.join("nao-existe-prlimit");
        let rep = run(&sem, &ok_spec(), &CancellationToken::new()).await;
        assert_eq!(rep.result, RunResult::SpawnFailed);
        let txt = std::fs::read_to_string(&rep.log).unwrap();
        assert!(txt.contains("# fim resultado=spawn_failed"), "{txt}");
    }

    // T24
    #[test]
    fn runner_nunca_apaga() {
        let src = include_str!("taskrun.rs");
        let (prod, _) = src.split_once("#[cfg(test)]").unwrap();
        for proibido in ["remove_file", "remove_dir", "fs::remove"] {
            assert!(
                !prod.contains(proibido),
                "o runner não pode usar {proibido}"
            );
        }
    }

    // T8
    #[tokio::test]
    async fn bwrap_real_roda_echo_e_nao_ve_ssh() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().canonicalize().unwrap();
        let home = dir.join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let ctx = SandboxCtx {
            config_dir: home.join(".config/omasky"),
            state_dir: home.join(".local/state/omasky"),
            home: home.clone(),
            runtime_dir: dir.join("run"),
            daemon_pid: std::process::id(),
        };
        let bins = Bins {
            bwrap: "/usr/bin/bwrap".into(),
            prlimit: "/usr/bin/prlimit".into(),
        };
        if let Err(e) = check_sandbox(&bins, &ctx).await {
            println!("SKIP bwrap real indisponível: {e}");
            return;
        }
        let runner = TaskRunner {
            bins,
            log_dir: dir.join("logs"),
        };
        let token = CancellationToken::new();
        let rep = runner
            .run(
                &ok_spec(),
                &cmd(&["/usr/bin/echo", "ola-omasky"]),
                &ctx,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(rep.result, RunResult::Finished);
        let txt = std::fs::read_to_string(&rep.log).unwrap();
        assert!(txt.contains("ola-omasky"), "{txt}");
        let ssh = home.join(".ssh");
        let rep = runner
            .run(
                &ok_spec(),
                &cmd(&["/usr/bin/test", "-e", ssh.to_str().unwrap()]),
                &ctx,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(rep.result, RunResult::Failed(1));
    }
}
