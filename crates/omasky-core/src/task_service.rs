//! Serviço de tarefas em segundo plano (fase 5a): concorrência, cancelamento e último resultado.
//!
//! Máx. 2 tarefas ao mesmo tempo e uma por id (decisão 11). As recusas não iniciam nada.
//! O texto de `status` é fixo: nunca traz saída da tarefa nem valores de parâmetros.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use omasky_hands::sandbox::SandboxCtx;
use omasky_hands::taskrun::{RunReport, RunResult, TaskRunError, TaskRunner};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::tasks::{TaskError, TaskSet, text::Outcome};

/// Tarefas simultâneas no máximo.
pub const MAX_CONCURRENT: usize = 2;

/// Motivo de uma recusa em `start`. Nenhuma recusa lança processo.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum StartError {
    #[error("tarefa desconhecida")]
    Unknown,
    #[error("parâmetro '{0}' inválido")]
    BadParam(String),
    #[error("já há tarefas demais rodando")]
    Busy,
    #[error("a tarefa já está rodando")]
    AlreadyRunning,
    #[error("tarefas indisponíveis: falta o bwrap")]
    Unavailable,
    #[error("o diretório de logs está cheio; apague logs antigos em {}", .0.display())]
    LogDirFull(PathBuf),
    #[error("a tarefa não pôde ser preparada: confira os binds e o diretório de logs")]
    Sandbox,
    #[error("as tarefas estão desligadas na configuração")]
    Disabled,
}

impl From<TaskError> for StartError {
    fn from(e: TaskError) -> Self {
        match e {
            TaskError::Unknown => Self::Unknown,
            TaskError::BadParam(name) => Self::BadParam(name),
        }
    }
}

impl From<TaskRunError> for StartError {
    fn from(e: TaskRunError) -> Self {
        match e {
            TaskRunError::LogDirFull(dir) => Self::LogDirFull(dir),
            _ => Self::Sandbox,
        }
    }
}

/// Último resultado de uma tarefa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Last {
    pub outcome: Outcome,
    /// Código de saída (`-1` quando não há: tempo, cancelamento, limite).
    pub code: i32,
    pub bytes: u64,
    /// Log gravado, se a execução chegou a criá-lo.
    pub log: Option<PathBuf>,
}

#[derive(Default)]
struct State {
    running: BTreeMap<String, CancellationToken>,
    last: BTreeMap<String, Last>,
}

pub struct TaskService {
    set: Arc<TaskSet>,
    runner: Option<Arc<TaskRunner>>,
    ctx: SandboxCtx,
    shutdown: CancellationToken,
    state: Arc<Mutex<State>>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn last_of(report: Result<RunReport, TaskRunError>) -> Last {
    match report {
        Ok(r) => {
            let (outcome, code) = match r.result {
                RunResult::Finished => (Outcome::Finished, 0),
                RunResult::Failed(n) => (Outcome::Failed, n),
                RunResult::Timeout => (Outcome::Timeout, -1),
                RunResult::Cancelled => (Outcome::Cancelled, -1),
                RunResult::OutputLimit => (Outcome::OutputLimit, -1),
                RunResult::SpawnFailed => (Outcome::Failed, -1),
            };
            Last {
                outcome,
                code,
                bytes: r.bytes,
                log: Some(r.log),
            }
        }
        Err(_) => failed_last(),
    }
}

/// Resultado de uma execução que não chegou a terminar (erro do runner ou pânico).
fn failed_last() -> Last {
    Last {
        outcome: Outcome::Failed,
        code: -1,
        bytes: 0,
        log: None,
    }
}

/// Posse do id em `running`. `finish` troca "rodando" por `last` de uma vez; se a tarefa for
/// derrubada antes (pânico do runner), o `Drop` libera o id e registra a falha.
struct Slot {
    state: Arc<Mutex<State>>,
    id: String,
    finished: bool,
}

impl Slot {
    fn finish(mut self, last: Last) {
        self.release(last);
    }

    fn release(&mut self, last: Last) {
        let mut state = lock(&self.state);
        state.running.remove(&self.id);
        state.last.insert(self.id.clone(), last);
        self.finished = true;
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if !self.finished {
            self.release(failed_last());
        }
    }
}

/// Espera a execução, guarda o resultado, libera o slot e só então avisa `on_done`.
async fn supervise(
    slot: Slot,
    run: impl Future<Output = Result<RunReport, TaskRunError>>,
    on_done: impl FnOnce(Outcome),
) {
    let report = run.await;
    if let Err(e) = &report {
        tracing::warn!(task = %slot.id, erro = %e, "a execução da tarefa falhou");
    }
    let last = last_of(report);
    tracing::info!(
        task = %slot.id,
        outcome = ?last.outcome,
        code = last.code,
        bytes = last.bytes,
        "tarefa terminou"
    );
    let outcome = last.outcome;
    slot.finish(last);
    on_done(outcome);
}

fn outcome_text(o: Outcome) -> &'static str {
    match o {
        Outcome::Finished => "concluída",
        Outcome::Failed => "falhou",
        Outcome::Timeout => "passou do tempo",
        Outcome::Cancelled => "cancelada",
        Outcome::OutputLimit => "passou do limite de saída",
    }
}

impl TaskService {
    pub fn new(
        set: Arc<TaskSet>,
        runner: Option<Arc<TaskRunner>>,
        ctx: SandboxCtx,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            set,
            runner,
            ctx,
            shutdown,
            state: Arc::default(),
        }
    }

    /// Valida, confere os limites e roda em segundo plano. `on_done` recebe o resultado ao fim.
    /// `source` (intent, cli ou agente) só vai ao `tracing`.
    pub fn start(
        &self,
        id: &str,
        params: BTreeMap<String, String>,
        source: &str,
        on_done: impl FnOnce(Outcome) + Send + 'static,
    ) -> Result<(), StartError> {
        let prepared = self.set.prepare(id, &params)?;
        let runner = self.runner.clone().ok_or(StartError::Unavailable)?;
        runner.preflight(&prepared.spec, &self.ctx).map_err(|e| {
            tracing::warn!(task = id, erro = %e, "tarefa recusada antes de iniciar");
            StartError::from(e)
        })?;
        let (slot, token) = self.reserve(id)?;
        tracing::info!(task = id, source, "tarefa iniciada");
        let ctx = self.ctx.clone();
        tokio::spawn(async move {
            let run = runner.run(&prepared.spec, &prepared.argv_final, &ctx, &token);
            supervise(slot, run, on_done).await;
        });
        Ok(())
    }

    /// Reserva o id em `running` (uma por id, `MAX_CONCURRENT` no total).
    fn reserve(&self, id: &str) -> Result<(Slot, CancellationToken), StartError> {
        let token = self.shutdown.child_token();
        let mut state = lock(&self.state);
        if state.running.contains_key(id) {
            return Err(StartError::AlreadyRunning);
        }
        if state.running.len() >= MAX_CONCURRENT {
            return Err(StartError::Busy);
        }
        state.running.insert(id.to_string(), token.clone());
        let slot = Slot {
            state: Arc::clone(&self.state),
            id: id.to_string(),
            finished: false,
        };
        Ok((slot, token))
    }

    /// Cancela a tarefa `id` ou todas (`None`). Devolve quantas estavam rodando.
    pub fn cancel(&self, id: Option<&str>) -> usize {
        let state = lock(&self.state);
        let mut n = 0;
        for (name, token) in &state.running {
            if id.is_none_or(|wanted| wanted == name) && !token.is_cancelled() {
                token.cancel();
                n += 1;
            }
        }
        n
    }

    pub fn running(&self) -> usize {
        lock(&self.state).running.len()
    }

    pub fn last(&self, id: &str) -> Option<Last> {
        lock(&self.state).last.get(id).cloned()
    }

    /// Uma linha por tarefa conhecida pelo serviço, em texto fixo.
    pub fn status(&self) -> String {
        let state = lock(&self.state);
        let mut ids: Vec<&String> = state.running.keys().chain(state.last.keys()).collect();
        ids.sort();
        ids.dedup();
        if ids.is_empty() {
            return "nenhuma tarefa".to_string();
        }
        let lines: Vec<String> = ids
            .into_iter()
            .map(
                |id| match (state.running.contains_key(id), state.last.get(id)) {
                    (true, _) => format!("{id}: rodando"),
                    (false, Some(last)) => {
                        let text = outcome_text(last.outcome);
                        match &last.log {
                            Some(log) => format!("{id}: {text} (log: {})", log.display()),
                            None => format!("{id}: {text}"),
                        }
                    }
                    (false, None) => format!("{id}: rodando"),
                },
            )
            .collect();
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use omasky_hands::sandbox::Bins;
    use omasky_testutil::fake_bin;
    use tokio::sync::mpsc;

    const TOML: &str = r#"
[[tasks]]
id = "a"
description = "a"
argv = ["/usr/bin/sleep", "30"]
[[tasks]]
id = "b"
description = "b"
argv = ["/usr/bin/sleep", "30"]
[[tasks]]
id = "c"
description = "c"
argv = ["/usr/bin/sleep", "30"]
"#;

    struct Rig {
        _dir: tempfile::TempDir,
        dir: PathBuf,
        svc: TaskService,
        shutdown: CancellationToken,
    }

    fn ctx(home: &Path) -> SandboxCtx {
        SandboxCtx {
            config_dir: home.join(".config/omasky"),
            state_dir: home.join(".local/state/omasky"),
            home: home.to_path_buf(),
            runtime_dir: home.join("run"),
            daemon_pid: 4242,
        }
    }

    /// `bwrap` falso: conta cada lançamento em `launches` e depois executa `body`.
    fn rig(body: &str, with_runner: bool) -> Rig {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().canonicalize().unwrap();
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let ctx = ctx(&home);
        let toml = dir.join("tasks.toml");
        std::fs::write(&toml, TOML).unwrap();
        let load = TaskSet::load(&toml, &ctx);
        assert!(load.problems.is_empty(), "{:?}", load.problems);
        let prlimit = fake_bin(
            &dir,
            "prlimit",
            "while [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec \"$@\"",
        );
        let bwrap = fake_bin(
            &dir,
            "bwrap",
            &format!("echo x >> {}/launches\n{body}", dir.display()),
        );
        let runner = with_runner.then(|| {
            Arc::new(TaskRunner {
                bins: Bins { bwrap, prlimit },
                log_dir: dir.join("logs/tasks"),
            })
        });
        let shutdown = CancellationToken::new();
        let svc = TaskService::new(Arc::new(load.set), runner, ctx, shutdown.clone());
        Rig {
            _dir: t,
            dir,
            svc,
            shutdown,
        }
    }

    impl Rig {
        fn launches(&self) -> usize {
            std::fs::read_to_string(self.dir.join("launches")).map_or(0, |s| s.lines().count())
        }

        fn start(&self, id: &str, tx: &mpsc::UnboundedSender<Outcome>) -> Result<(), StartError> {
            let tx = tx.clone();
            self.svc.start(id, BTreeMap::new(), "cli", move |o| {
                let _ = tx.send(o);
            })
        }
    }

    async fn wait_launches(rig: &Rig, n: usize) {
        for _ in 0..200 {
            if rig.launches() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("lançamentos esperados: {n}, vistos: {}", rig.launches());
    }

    #[tokio::test]
    async fn no_maximo_duas_tarefas_e_uma_por_id() {
        let rig = rig("exec sleep 30", true);
        let (tx, _rx) = mpsc::unbounded_channel();
        rig.start("a", &tx).unwrap();
        rig.start("b", &tx).unwrap();
        wait_launches(&rig, 2).await;
        assert_eq!(rig.svc.running(), 2);
        assert_eq!(rig.start("c", &tx), Err(StartError::Busy));
        assert_eq!(rig.start("a", &tx), Err(StartError::AlreadyRunning));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(rig.launches(), 2, "recusa não pode lançar processo");
        assert_eq!(rig.svc.running(), 2);
        assert_eq!(rig.svc.cancel(None), 2);
    }

    #[tokio::test]
    async fn sem_bwrap_ou_prlimit_nao_inicia() {
        let rig = rig("exec sleep 30", false);
        let (tx, _rx) = mpsc::unbounded_channel();
        assert_eq!(rig.start("a", &tx), Err(StartError::Unavailable));
        assert_eq!(rig.start("zzz", &tx), Err(StartError::Unknown));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(rig.launches(), 0);
        assert_eq!(rig.svc.running(), 0);
    }

    #[tokio::test]
    async fn cancel_mata_e_status_mostra_ultimo() {
        let rig = rig("echo ola\nexec sleep 30", true);
        let (tx, mut rx) = mpsc::unbounded_channel();
        assert_eq!(rig.svc.status(), "nenhuma tarefa");
        rig.start("a", &tx).unwrap();
        wait_launches(&rig, 1).await;
        assert_eq!(rig.svc.status(), "a: rodando");
        assert_eq!(rig.svc.cancel(Some("a")), 1);
        assert_eq!(rig.svc.cancel(Some("a")), 0);
        let done = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap();
        assert_eq!(done, Some(Outcome::Cancelled));
        assert_eq!(rig.svc.running(), 0);
        let last = rig.svc.last("a").unwrap();
        assert_eq!((last.outcome, last.code), (Outcome::Cancelled, -1));
        let log = last.log.unwrap();
        assert!(log.starts_with(rig.dir.join("logs/tasks")));
        let status = rig.svc.status();
        assert_eq!(status, format!("a: cancelada (log: {})", log.display()));
        assert!(!status.contains("ola"), "status nunca mostra o log");
    }

    #[tokio::test]
    async fn encerrar_o_daemon_cancela_todas() {
        let rig = rig("exec sleep 30", true);
        let (tx, mut rx) = mpsc::unbounded_channel();
        rig.start("a", &tx).unwrap();
        rig.start("b", &tx).unwrap();
        wait_launches(&rig, 2).await;
        rig.shutdown.cancel();
        for _ in 0..2 {
            let o = tokio::time::timeout(Duration::from_secs(10), rx.recv())
                .await
                .unwrap();
            assert_eq!(o, Some(Outcome::Cancelled));
        }
        assert_eq!(rig.svc.running(), 0);
    }

    #[tokio::test]
    async fn panico_do_runner_libera_o_slot() {
        let rig = rig("true", true);
        let (slot, _token) = rig.svc.reserve("a").unwrap();
        let handle = tokio::spawn(supervise(
            slot,
            async {
                assert!(!std::hint::black_box(true), "runner quebrou");
                Err(TaskRunError::LogDirUnsafe)
            },
            |_| panic!("on_done não pode rodar"),
        ));
        assert!(handle.await.unwrap_err().is_panic());
        assert_eq!(rig.svc.running(), 0, "o id sai de `running` no Drop");
        let last = rig.svc.last("a").unwrap();
        assert_eq!(
            (last.outcome, last.code, last.log),
            (Outcome::Failed, -1, None)
        );
        let (tx, _rx) = mpsc::unbounded_channel();
        assert!(rig.start("a", &tx).is_ok(), "o id pode rodar de novo");
        rig.svc.cancel(None);
    }

    #[tokio::test]
    async fn log_cheio_ou_inseguro_recusa_antes_de_reservar_e_lancar() {
        use std::os::unix::fs::PermissionsExt;
        let rig = rig("true", true);
        let logs = rig.dir.join("logs/tasks");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        let err = rig.start("a", &tx).unwrap_err();
        assert_eq!(err, StartError::Sandbox);
        assert_eq!(
            err.to_string(),
            "a tarefa não pôde ser preparada: confira os binds e o diretório de logs"
        );
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o700)).unwrap();
        for i in 0..50 {
            std::fs::write(logs.join(format!("a-1-{i}.log")), "x").unwrap();
        }
        let err = rig.start("a", &tx).unwrap_err();
        assert_eq!(err, StartError::LogDirFull(logs.clone()));
        assert_eq!(
            err.to_string(),
            format!(
                "o diretório de logs está cheio; apague logs antigos em {}",
                logs.display()
            )
        );
        assert_eq!(rig.svc.running(), 0);
        assert!(rig.svc.last("a").is_none());
        assert_eq!(rig.launches(), 0);
        assert_eq!(std::fs::read_dir(&logs).unwrap().count(), 50);
        // Outro id não é afetado pelo teto por id.
        assert!(rig.start("b", &tx).is_ok());
    }
}
