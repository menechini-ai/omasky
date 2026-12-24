//! `omasky tasks ...` como processo: `bwrap` e `prlimit` falsos, PATH só com os falsos e
//! HOME e XDG isolados. O `bwrap` real nunca é alcançado.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use omasky_testutil::fake_bin;

const TASKS: &str = r#"
[[tasks]]
id = "listar"
description = "Lista os dados"
argv = ["/usr/bin/echo", "ola"]
binds = [{ path = "~/dados", mode = "ro" }, { path = "~/saida", mode = "rw" }]
timeout_secs = 30
max_output_kib = 64
memory_mib = 512

[[tasks]]
id = "baixar"
description = "Baixa um arquivo"
argv = ["/usr/bin/echo", "{alvo}"]
network = true
say = ["baixar o arquivo"]

[tasks.params.alvo]
regex = "[a-z]+"
default = "padrao"

[[tasks]]
id = "lenta"
description = "Fica dormindo"
argv = ["/usr/bin/sleep", "30"]
"#;

/// Anota o lançamento; `sleep` dorme de verdade (o filho tem PATH vazio), o resto escreve.
const BWRAP: &str = r#"printf '%s\n' "$*" >> CALLS
case "$*" in
  *sleep*) exec /usr/bin/sleep 30 ;;
esac
echo saida-fake-xyz
exit 0"#;

const PRLIMIT: &str = "while [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec \"$@\"";

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.root().join("calls")).unwrap_or_default()
    }

    fn cmd(&self, args: &[&str]) -> Command {
        self.cmd_with_path(args, &self.root().join("bin"))
    }

    fn cmd_with_path(&self, args: &[&str], path: &Path) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_omasky"));
        c.args(args)
            .env_clear()
            .env("HOME", self.root())
            .env("XDG_CONFIG_HOME", self.root())
            .env("XDG_DATA_HOME", self.root().join("data"))
            .env("XDG_STATE_HOME", self.root().join("state"))
            .env("XDG_RUNTIME_DIR", self.root().join("run"))
            .env("PATH", path);
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `enabled` liga `[tasks]`; `with_bins` põe o `bwrap` e o `prlimit` falsos no PATH.
fn env(enabled: bool, with_bins: bool) -> Env {
    let e = Env {
        dir: tempfile::tempdir().unwrap(),
    };
    let root = e.root();
    let cfg = root.join("omasky");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::create_dir_all(root.join("run")).unwrap();
    std::fs::create_dir_all(root.join("dados")).unwrap();
    std::fs::create_dir_all(root.join("saida")).unwrap();
    std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let tasks = cfg.join("tasks.toml");
    std::fs::write(&tasks, TASKS).unwrap();
    std::fs::set_permissions(&tasks, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(
        cfg.join("config.toml"),
        format!("[tasks]\nenabled = {enabled}\n"),
    )
    .unwrap();
    if with_bins {
        let calls = root.join("calls");
        fake_bin(
            &root.join("bin"),
            "bwrap",
            &BWRAP.replace("CALLS", &calls.display().to_string()),
        );
        fake_bin(&root.join("bin"), "prlimit", PRLIMIT);
    }
    e
}

fn until(mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..100 {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Daemon real; encerra no fim (ou se o teste falhar).
struct Daemon<'a> {
    env: &'a Env,
    child: Child,
}

impl<'a> Daemon<'a> {
    fn start(env: &'a Env) -> Self {
        let child = env
            .cmd(&["start"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let d = Daemon { env, child };
        assert!(
            until(|| env.run(&["status"]).status.success()),
            "o daemon não subiu"
        );
        d
    }

    fn quit(mut self) -> String {
        let _ = self.env.run(&["quit"]);
        let _ = self.child.wait();
        let (mut out, mut err) = (String::new(), String::new());
        if let Some(mut s) = self.child.stdout.take() {
            let _ = std::io::Read::read_to_string(&mut s, &mut out);
        }
        if let Some(mut s) = self.child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut s, &mut err);
        }
        format!("{out}\n{err}")
    }
}

impl Drop for Daemon<'_> {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn status(e: &Env) -> String {
    text(&e.run(&["tasks", "status"]).stdout)
}

#[test]
fn tasks_list_show_e_check_sem_daemon() {
    let e = env(false, true);
    let list = e.run(&["tasks", "list"]);
    let (so, se) = (text(&list.stdout), text(&list.stderr));
    assert_eq!(list.status.code(), Some(0), "{so}\n{se}");
    assert!(
        so.contains("listar") && so.contains("Lista os dados"),
        "{so}"
    );
    assert!(so.contains("baixar") && so.contains("lenta"), "{so}");
    let baixar = so.lines().find(|l| l.contains("baixar")).unwrap();
    assert!(baixar.contains("rede: sim"), "{baixar}");
    assert!(
        so.lines()
            .find(|l| l.contains("listar"))
            .unwrap()
            .contains("rede: não"),
        "{so}"
    );
    assert!(
        so.contains("30s") && so.contains("64 KiB") && so.contains("512 MiB"),
        "{so}"
    );

    let show = e.run(&["tasks", "show", "listar"]);
    let (so, se) = (text(&show.stdout), text(&show.stderr));
    assert_eq!(show.status.code(), Some(0), "{so}\n{se}");
    assert!(so.contains("argv: /usr/bin/echo ola"), "{so}");
    let home = e.root().display().to_string();
    assert!(so.contains(&format!("bind ro: {home}/dados")), "{so}");
    assert!(so.contains(&format!("bind rw: {home}/saida")), "{so}");
    assert!(so.contains("rede: fechada"), "{so}");
    assert!(!so.contains("rede aberta"), "{so}");

    let show = e.run(&["tasks", "show", "baixar"]);
    let so = text(&show.stdout);
    assert_eq!(show.status.code(), Some(0), "{so}");
    assert!(so.contains("esta tarefa tem rede aberta"), "{so}");
    assert!(so.contains("alvo") && so.contains("[a-z]+"), "{so}");
    assert!(so.contains("frase: baixar arquivo"), "{so}");
    assert!(!e.run(&["tasks", "show", "nao_existe"]).status.success());
    assert_eq!(e.calls(), "", "list e show não lançam o bwrap");

    let check = e.run(&["tasks", "check"]);
    let (so, se) = (text(&check.stdout), text(&check.stderr));
    assert_eq!(check.status.code(), Some(0), "{so}\n{se}");
    assert!(so.contains("bwrap: /") && so.contains("prlimit: /"), "{so}");
    assert!(so.contains("sonda: ok"), "{so}");
    let calls = e.calls();
    assert_eq!(calls.lines().count(), 1, "só a sonda: {calls}");
    assert!(calls.contains("/usr/bin/true"), "{calls}");
    assert!(
        !calls.contains("echo") && !calls.contains("sleep"),
        "{calls}"
    );

    // Sem bwrap no PATH: falha e não há sonda.
    let vazio = e.root().join("vazio");
    std::fs::create_dir_all(&vazio).unwrap();
    let out = e
        .cmd_with_path(&["tasks", "check"], &vazio)
        .output()
        .unwrap();
    let so = text(&out.stdout);
    assert!(!out.status.success(), "{so}");
    assert!(so.contains("bwrap") && !so.contains("sonda: ok"), "{so}");
    assert_eq!(e.calls().lines().count(), 1);
}

#[test]
fn tasks_run_status_cancel_pelo_daemon() {
    let e = env(true, true);
    let d = Daemon::start(&e);

    assert_eq!(status(&e).trim(), "nenhuma tarefa");
    let run = e.run(&["tasks", "run", "listar", "--yes"]);
    let (so, se) = (text(&run.stdout), text(&run.stderr));
    assert_eq!(run.status.code(), Some(0), "{so}\n{se}");
    assert!(so.contains("listar"), "{so}");
    assert!(
        until(|| status(&e).contains("listar: concluída")),
        "{}",
        status(&e)
    );
    assert!(status(&e).contains("(log: "), "{}", status(&e));

    let run = e.run(&["tasks", "run", "lenta", "--yes"]);
    assert_eq!(run.status.code(), Some(0), "{}", text(&run.stderr));
    assert!(
        until(|| status(&e).contains("lenta: rodando")),
        "{}",
        status(&e)
    );
    let again = e.run(&["tasks", "run", "lenta", "--yes"]);
    assert!(
        !again.status.success(),
        "a mesma tarefa não roda duas vezes"
    );
    let cancel = e.run(&["tasks", "cancel", "lenta"]);
    assert_eq!(cancel.status.code(), Some(0), "{}", text(&cancel.stderr));
    assert!(text(&cancel.stdout).contains("1 tarefa(s) cancelada(s)"));
    assert!(
        until(|| status(&e).contains("lenta: cancelada")),
        "{}",
        status(&e)
    );
    let nada = e.run(&["tasks", "cancel"]);
    assert_eq!(nada.status.code(), Some(0));
    assert!(text(&nada.stdout).contains("nenhuma tarefa rodando"));

    let unknown = e.run(&["tasks", "run", "nao_existe", "--yes"]);
    assert!(!unknown.status.success());
    let bad = e.run(&["tasks", "run", "baixar", "--param", "alvo=-x", "--yes"]);
    assert!(!bad.status.success());

    let all_out = format!("{}{}", status(&e), text(&run.stdout));
    assert!(!all_out.contains("saida-fake-xyz"), "{all_out}");
    let logs = d.quit();
    assert!(!logs.contains("saida-fake-xyz"), "{logs}");
    assert!(
        logs.contains("o id da tarefa pode ser falado pelo TTS"),
        "{logs}"
    );
    assert!(logs.contains("a tarefa baixar tem rede aberta"), "{logs}");
    // listar e lenta chegaram ao bwrap; as recusas não.
    assert_eq!(e.calls().lines().count(), 2, "{}", e.calls());
}

#[test]
fn tasks_run_sem_yes_fora_de_tty_recusa() {
    let e = env(true, true);
    for id in ["listar", "baixar"] {
        let out = e.run(&["tasks", "run", id]);
        let se = text(&out.stderr);
        assert!(!out.status.success(), "{id}: {se}");
        assert!(se.contains("--yes"), "{id}: {se}");
        assert!(!se.contains("daemon"), "não deve chegar ao daemon: {se}");
    }
    assert_eq!(e.calls(), "", "o bwrap falso não pode ser chamado");

    // Parâmetro inválido é recusado antes da confirmação.
    let bad = e.run(&["tasks", "run", "baixar", "--param", "alvo=-x"]);
    assert!(!bad.status.success());
    assert!(text(&bad.stderr).contains("alvo"), "{}", text(&bad.stderr));
    assert_eq!(e.calls(), "");
}

#[test]
fn tasks_run_desligado_recusa() {
    let e = env(false, true);
    let out = e.run(&["tasks", "run", "listar", "--yes"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("tarefas desligadas"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(e.calls(), "");
}

// --- Volta 1 ------------------------------------------------------------------------------

fn log_dir(e: &Env) -> std::path::PathBuf {
    e.root().join("state/omasky/tasks")
}

#[test]
fn tasks_run_com_log_cheio_sai_com_erro_e_nao_lanca() {
    use std::os::unix::fs::DirBuilderExt;
    let e = env(true, true);
    let dir = log_dir(&e);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    for i in 0..50 {
        std::fs::write(dir.join(format!("listar-1-{i}.log")), "x\n").unwrap();
    }
    let d = Daemon::start(&e);
    let run = e.run(&["tasks", "run", "listar", "--yes"]);
    let (so, se) = (text(&run.stdout), text(&run.stderr));
    assert!(!run.status.success(), "{so}\n{se}");
    assert!(
        se.contains("diretório de logs está cheio; apague logs antigos em "),
        "{so}\n{se}"
    );
    assert!(!so.contains("iniciada"), "{so}");
    assert_eq!(e.calls(), "", "nada pode lançar");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 50);
    drop(d.quit());
}

#[test]
fn bwrap_ou_prlimit_gravavel_por_outros_e_recusado() {
    for alvo in ["pasta", "bwrap", "prlimit"] {
        let e = env(true, true);
        let bin = e.root().join("bin");
        let path = if alvo == "pasta" {
            bin.clone()
        } else {
            bin.join(alvo)
        };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o777)).unwrap();
        let check = e.run(&["tasks", "check"]);
        let so = text(&check.stdout);
        assert!(!check.status.success(), "{alvo}: {so}");
        assert!(so.contains("gravável por grupo ou outros"), "{alvo}: {so}");
        assert!(!so.contains("sonda: ok"), "{alvo}: {so}");
        assert_eq!(e.calls(), "", "{alvo}: nada pode executar");
        // O daemon sobe degradado e recusa rodar.
        let d = Daemon::start(&e);
        let run = e.run(&["tasks", "run", "listar", "--yes"]);
        assert!(!run.status.success(), "{alvo}");
        assert!(
            text(&run.stderr).contains("tarefas indisponíveis"),
            "{alvo}: {}",
            text(&run.stderr)
        );
        assert_eq!(e.calls(), "", "{alvo}: nada pode executar");
        drop(d.quit());
    }
}

#[test]
fn saida_da_tarefa_nao_aparece_no_cli_nem_no_daemon() {
    let e = env(true, true);
    let calls = e.root().join("calls");
    fake_bin(
        &e.root().join("bin"),
        "bwrap",
        &format!(
            "printf '%s\\n' \"$*\" >> {}\necho SEGREDO-SAIDA\necho SEGREDO-SAIDA >&2\nexit 3",
            calls.display()
        ),
    );
    let d = Daemon::start(&e);
    let mut seen = String::new();
    let mut take = |o: Output| {
        seen.push_str(&text(&o.stdout));
        seen.push_str(&text(&o.stderr));
    };
    take(e.run(&["tasks", "run", "listar", "--yes"]));
    assert!(until(|| status(&e).contains("listar: falhou")));
    take(e.run(&["tasks", "status"]));
    take(e.run(&["tasks", "check"]));
    take(e.run(&["tasks", "show", "listar"]));
    let logs = d.quit();
    seen.push_str(&logs);
    assert!(!seen.contains("SEGREDO-SAIDA"), "{seen}");
    let logged: String = std::fs::read_dir(log_dir(&e))
        .unwrap()
        .map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap())
        .collect();
    assert!(logged.contains("SEGREDO-SAIDA"), "o log guarda a saída");
}

#[test]
fn tasks_run_yes_envia_confirmacao_de_rede() {
    let e = env(true, true);
    let d = Daemon::start(&e);
    let run = e.run(&["tasks", "run", "baixar", "--yes"]);
    let (so, se) = (text(&run.stdout), text(&run.stderr));
    assert_eq!(run.status.code(), Some(0), "{so}\n{se}");
    assert!(until(|| e.calls().lines().count() == 1), "{}", e.calls());
    d.quit();
}

#[test]
fn tasks_run_com_arquivo_sem_rede_e_daemon_com_rede_nao_roda() {
    let e = env(true, true);
    let d = Daemon::start(&e);
    // O arquivo muda depois da partida: o daemon segue com `network = true`.
    let tasks = e.root().join("omasky/tasks.toml");
    std::fs::write(&tasks, TASKS.replace("network = true", "network = false")).unwrap();
    let run = e.run(&["tasks", "run", "baixar", "--yes"]);
    let (so, se) = (text(&run.stdout), text(&run.stderr));
    assert_ne!(run.status.code(), Some(0), "{so}\n{se}");
    assert!(
        se.contains("a tarefa mudou desde que você a viu"),
        "{so}\n{se}"
    );
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(e.calls(), "", "o bwrap não podia ser chamado");
    d.quit();
}
