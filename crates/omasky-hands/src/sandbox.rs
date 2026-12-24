//! Montagem do argv do `bwrap` (dentro do `prlimit`) para as tarefas de fundo.
//! Sem shell: todo valor é um elemento de argv separado. Os erros citam o índice
//! do bind, nunca o caminho.
//!
//! Decisão 8 (ajustada pela tarefa 1): com `network = true`, além de `--share-net`, entram
//! `--ro-bind-try` de `/etc/resolv.conf`, `/etc/hosts`, `/etc/nsswitch.conf`, `/etc/ssl`,
//! `/etc/ca-certificates` e `/run/systemd/resolve` (destino do symlink do `resolv.conf`).
//!
//! `/tmp` e home vão em `--tmpfs` de 64 MiB (`--size` antes de cada um). Sem `--nproc` no
//! `prlimit`: `RLIMIT_NPROC` conta o uid inteiro e a tarefa não subiria numa sessão cheia (R-g).
//!
//! Limitação (R-a): o `--proc /proc` mostra as entradas do kernel (acpi, kcore, sys…) dentro do
//! sandbox; só os PIDs são do namespace. Não há seccomp nem `--disable-userns`; o argv não muda.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use thiserror::Error;

/// Máximo de binds por tarefa (decisão 1).
pub const MAX_BINDS: usize = 16;
const FSIZE_BYTES: u64 = 64 * 1024 * 1024;
/// Teto de cada `--tmpfs` (/tmp e home): 64 MiB.
const TMPFS_BYTES: &str = "67108864";
const NOFILE: u64 = 1024;
const CPU_MARGEM_SECS: u64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindMode {
    Ro,
    Rw,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bind {
    pub path: PathBuf,
    pub mode: BindMode,
}

#[derive(Debug, Clone)]
pub struct Limits {
    pub timeout: Duration,
    pub max_output: usize,
    pub memory_mib: u64,
}

#[derive(Debug, Clone)]
pub struct TaskSpec {
    pub id: String,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub binds: Vec<Bind>,
    pub network: bool,
    pub limits: Limits,
}

/// Ambiente do usuário, injetável para testes.
#[derive(Debug, Clone)]
pub struct SandboxCtx {
    pub home: PathBuf,
    pub runtime_dir: PathBuf,
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub daemon_pid: u32,
}

#[derive(Debug, Clone)]
pub struct Bins {
    pub bwrap: PathBuf,
    pub prlimit: PathBuf,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SandboxError {
    #[error("bind {0}: caminho inválido (precisa ser absoluto, sem `..` nem controle)")]
    InvalidBind(usize),
    #[error("bind {0}: caminho proibido")]
    ForbiddenBind(usize),
    #[error("bind {0}: não existe ou não pôde ser resolvido")]
    MissingBind(usize),
    #[error("bind {0}: precisa ser diretório ou arquivo regular")]
    BadKindBind(usize),
    #[error("mais de {MAX_BINDS} binds")]
    TooManyBinds,
    #[error("cwd inválido ou fora dos binds")]
    BadCwd,
    #[error("comando vazio ou com NUL")]
    BadCommand,
    #[error("ambiente do sandbox inválido")]
    BadContext,
}

/// Falha ao resolver `bwrap` ou `prlimit` no PATH. As frases são fixas, sem caminho.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum BinError {
    #[error("não encontrado no PATH")]
    Missing,
    #[error("recusado: o binário ou a pasta dele é gravável por grupo ou outros")]
    Writable,
}

fn writable_by_others(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o022 != 0)
}

/// Primeiro executável `name` nas entradas absolutas do PATH dado. Recusa se ele, a pasta dele
/// ou o destino real (e a pasta do destino) forem graváveis por grupo ou outros.
/// Mesma regra de `resolve_bin` do provider `claude` (crate `omasky-brain`).
pub fn resolve_trusted_bin(name: &str, path_var: &OsStr) -> Result<PathBuf, BinError> {
    let found = std::env::split_paths(path_var)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|f| fs::metadata(f).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
        .ok_or(BinError::Missing)?;
    let real = found.canonicalize().map_err(|_| BinError::Missing)?;
    let unsafe_place = [
        Some(found.as_path()),
        found.parent(),
        Some(real.as_path()),
        real.parent(),
    ]
    .into_iter()
    .flatten()
    .any(writable_by_others);
    if unsafe_place {
        return Err(BinError::Writable);
    }
    Ok(found)
}

/// Caminhos que nenhum bind pode igualar, conter ou cobrir (decisão 6). Lexical.
pub fn forbidden_binds(ctx: &SandboxCtx) -> Vec<PathBuf> {
    let h = &ctx.home;
    let mut v = vec![
        h.clone(),
        h.join(".ssh"),
        h.join(".gnupg"),
        h.join(".config/omasky"),
        h.join(".local/share/keyrings"),
        h.join(".local/state/omasky"),
        ctx.config_dir.clone(),
        ctx.state_dir.clone(),
        ctx.runtime_dir.clone(),
    ];
    v.extend(
        [
            ".aws",
            ".config/gh",
            ".mozilla",
            ".config/google-chrome",
            ".config/chromium",
            ".local/share/omasky",
            ".config/Code",
        ]
        .map(|rel| h.join(rel)),
    );
    // `/tmp` e `/var/tmp`: um bind entraria depois do `--tmpfs /tmp` e exporia sockets do host.
    v.extend(
        [
            "/proc", "/sys", "/dev", "/boot", "/root", "/run", "/var/run", "/", "/home", "/tmp",
            "/var/tmp", "/mnt", "/media", "/etc", "/usr", "/var",
        ]
        .map(PathBuf::from),
    );
    v.push(PathBuf::from(format!("/proc/{}", ctx.daemon_pid)));
    v
}

fn is_clean_absolute(p: &Path) -> bool {
    let Some(s) = p.to_str() else { return false };
    p.is_absolute()
        && s.len() <= 4096
        && !s.chars().any(char::is_control)
        && !p.components().any(|c| matches!(c, Component::ParentDir))
}

/// `p` é igual, está dentro ou é ancestral de algum proibido. Dentro do home só
/// vale o que não encosta nos proibidos: o home e seus ancestrais não "contêm" o resto.
fn hits_forbidden(p: &Path, forbidden: &[PathBuf], home: &Path) -> bool {
    forbidden.iter().any(|f| {
        let cobre_home = home.starts_with(f);
        p == f || f.starts_with(p) || (!cobre_home && p.starts_with(f))
    })
}

/// Lista lexical mais a forma canônica de cada entrada que existe.
fn forbidden_all(ctx: &SandboxCtx) -> Vec<PathBuf> {
    let mut v = forbidden_binds(ctx);
    let canon: Vec<PathBuf> = v.iter().filter_map(|p| p.canonicalize().ok()).collect();
    v.extend(canon);
    v
}

fn home_canon(ctx: &SandboxCtx) -> PathBuf {
    ctx.home.canonicalize().unwrap_or_else(|_| ctx.home.clone())
}

/// Confere cada bind (lexical, depois canônico e tipo) e devolve os binds canônicos.
pub fn resolve_binds(spec: &TaskSpec, ctx: &SandboxCtx) -> Result<Vec<Bind>, SandboxError> {
    if spec.binds.len() > MAX_BINDS {
        return Err(SandboxError::TooManyBinds);
    }
    if !is_clean_absolute(&ctx.home) {
        return Err(SandboxError::BadContext);
    }
    let forbidden = forbidden_all(ctx);
    let homes = [ctx.home.clone(), home_canon(ctx)];
    let blocked = |p: &Path| homes.iter().any(|h| hits_forbidden(p, &forbidden, h));
    spec.binds
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if !is_clean_absolute(&b.path) {
                return Err(SandboxError::InvalidBind(i));
            }
            if blocked(&b.path) {
                return Err(SandboxError::ForbiddenBind(i));
            }
            let real = b
                .path
                .canonicalize()
                .map_err(|_| SandboxError::MissingBind(i))?;
            if blocked(&real) {
                return Err(SandboxError::ForbiddenBind(i));
            }
            let meta = fs::metadata(&real).map_err(|_| SandboxError::MissingBind(i))?;
            if !(meta.is_dir() || meta.is_file()) {
                return Err(SandboxError::BadKindBind(i));
            }
            Ok(Bind {
                path: real,
                mode: b.mode,
            })
        })
        .collect()
}

/// `cwd` precisa ser `/tmp` ou estar dentro de um bind; devolve-o reescrito para o bind canônico.
fn resolve_cwd(spec: &TaskSpec, resolved: &[Bind]) -> Result<PathBuf, SandboxError> {
    if !is_clean_absolute(&spec.cwd) {
        return Err(SandboxError::BadCwd);
    }
    if spec.cwd.starts_with("/tmp") {
        return Ok(spec.cwd.clone());
    }
    spec.binds
        .iter()
        .zip(resolved)
        .find_map(|(orig, real)| {
            let rest = spec.cwd.strip_prefix(&orig.path).ok()?;
            Some(real.path.join(rest))
        })
        .ok_or(SandboxError::BadCwd)
}

/// Sonda de `check`: a mesma montagem, sem binds nem rede, rodando `/usr/bin/true`.
pub fn probe_spec() -> TaskSpec {
    TaskSpec {
        id: "probe".into(),
        argv: vec!["/usr/bin/true".into()],
        cwd: "/tmp".into(),
        binds: Vec::new(),
        network: false,
        limits: Limits {
            timeout: Duration::from_secs(5),
            max_output: 4096,
            memory_mib: 1024,
        },
    }
}

fn push<const N: usize>(out: &mut Vec<String>, items: [&str; N]) {
    out.extend(items.iter().map(|s| s.to_string()));
}

/// Argv do `prlimit` (sem o programa; este é `bins.prlimit`): `--as=… -- <bwrap> <flags> -- <comando>`.
/// Sem efeito colateral: só lê o disco para canonicalizar os binds. Ordem: decisão 8.
pub fn sandbox_argv(
    spec: &TaskSpec,
    argv_final: &[String],
    ctx: &SandboxCtx,
    bins: &Bins,
) -> Result<Vec<String>, SandboxError> {
    if argv_final.is_empty() || argv_final.iter().any(|a| a.contains('\0')) {
        return Err(SandboxError::BadCommand);
    }
    let binds = resolve_binds(spec, ctx)?;
    let cwd = resolve_cwd(spec, &binds)?;
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let home = text(&ctx.home);

    let mut a = vec![
        format!(
            "--as={}",
            spec.limits.memory_mib.saturating_mul(1024 * 1024)
        ),
        format!("--fsize={FSIZE_BYTES}"),
        "--core=0".into(),
        format!("--nofile={NOFILE}"),
        format!(
            "--cpu={}",
            spec.limits
                .timeout
                .as_secs()
                .saturating_add(CPU_MARGEM_SECS)
        ),
        "--".into(),
        text(&bins.bwrap),
    ];
    push(
        &mut a,
        ["--die-with-parent", "--new-session", "--unshare-all"],
    );
    if spec.network {
        push(&mut a, ["--share-net"]);
    }
    push(&mut a, ["--cap-drop", "ALL", "--clearenv"]);
    for (k, v) in [
        ("PATH", "/usr/bin:/bin"),
        ("HOME", home.as_str()),
        ("LANG", "C.UTF-8"),
        ("TMPDIR", "/tmp"),
    ] {
        push(&mut a, ["--setenv", k, v]);
    }
    push(&mut a, ["--ro-bind", "/usr", "/usr"]);
    for (alvo, destino) in [
        ("usr/bin", "/bin"),
        ("usr/lib", "/lib"),
        ("usr/lib", "/lib64"),
        ("usr/bin", "/sbin"),
    ] {
        push(&mut a, ["--symlink", alvo, destino]);
    }
    push(
        &mut a,
        ["--ro-bind-try", "/etc/ld.so.cache", "/etc/ld.so.cache"],
    );
    if spec.network {
        for p in [
            "/etc/resolv.conf",
            "/etc/hosts",
            "/etc/nsswitch.conf",
            "/etc/ssl",
            "/etc/ca-certificates",
            // `/etc/resolv.conf` costuma ser symlink para `../run/systemd/resolve/stub-resolv.conf`.
            "/run/systemd/resolve",
        ] {
            push(&mut a, ["--ro-bind-try", p, p]);
        }
    }
    push(&mut a, ["--proc", "/proc", "--dev", "/dev"]);
    // `--size` vale só para o `--tmpfs` seguinte (bwrap 0.13.1).
    push(&mut a, ["--size", TMPFS_BYTES, "--tmpfs", "/tmp"]);
    push(&mut a, ["--size", TMPFS_BYTES, "--tmpfs", &home]);
    for b in &binds {
        let flag = match b.mode {
            BindMode::Ro => "--ro-bind",
            BindMode::Rw => "--bind",
        };
        let p = text(&b.path);
        push(&mut a, [flag, &p, &p]);
    }
    push(&mut a, ["--chdir", &text(&cwd), "--"]);
    a.extend(argv_final.iter().cloned());
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::path::Path;

    struct Env {
        _dir: tempfile::TempDir,
        root: PathBuf,
        ctx: SandboxCtx,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        let runtime = root.join("run");
        for d in [
            &home,
            &runtime,
            &home.join(".ssh"),
            &home.join(".gnupg"),
            &home.join(".config/omasky"),
            &home.join(".local/share/keyrings"),
            &home.join(".local/state/omasky"),
            &home.join("Downloads"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        let ctx = SandboxCtx {
            config_dir: home.join(".config/omasky"),
            state_dir: home.join(".local/state/omasky"),
            home,
            runtime_dir: runtime,
            daemon_pid: 4242,
        };
        Env {
            _dir: dir,
            root,
            ctx,
        }
    }

    fn bins() -> Bins {
        Bins {
            bwrap: "/usr/bin/bwrap".into(),
            prlimit: "/usr/bin/prlimit".into(),
        }
    }

    fn spec(binds: Vec<Bind>, network: bool) -> TaskSpec {
        TaskSpec {
            id: "t".into(),
            argv: vec!["/usr/bin/echo".into()],
            cwd: "/tmp".into(),
            binds,
            network,
            limits: Limits {
                timeout: Duration::from_secs(60),
                max_output: 256 * 1024,
                memory_mib: 1024,
            },
        }
    }

    fn bind(p: &Path, mode: BindMode) -> Bind {
        Bind {
            path: p.to_path_buf(),
            mode,
        }
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn bwrap_argv_exato_sem_rede() {
        let e = env();
        let ro = e.ctx.home.join("Downloads");
        let rw = e.root.join("work");
        std::fs::create_dir(&rw).unwrap();
        let sp = spec(
            vec![bind(&ro, BindMode::Ro), bind(&rw, BindMode::Rw)],
            false,
        );
        let argv = sandbox_argv(&sp, &s(&["/usr/bin/echo", "ola"]), &e.ctx, &bins()).unwrap();
        let i = argv.iter().position(|a| a == "/usr/bin/bwrap").unwrap();
        let home = e.ctx.home.to_str().unwrap();
        let (ro, rw) = (ro.to_str().unwrap(), rw.to_str().unwrap());
        let want = s(&[
            "--die-with-parent",
            "--new-session",
            "--unshare-all",
            "--cap-drop",
            "ALL",
            "--clearenv",
            "--setenv",
            "PATH",
            "/usr/bin:/bin",
            "--setenv",
            "HOME",
            home,
            "--setenv",
            "LANG",
            "C.UTF-8",
            "--setenv",
            "TMPDIR",
            "/tmp",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib",
            "/lib64",
            "--symlink",
            "usr/bin",
            "/sbin",
            "--ro-bind-try",
            "/etc/ld.so.cache",
            "/etc/ld.so.cache",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--size",
            "67108864",
            "--tmpfs",
            "/tmp",
            "--size",
            "67108864",
            "--tmpfs",
            home,
            "--ro-bind",
            ro,
            ro,
            "--bind",
            rw,
            rw,
            "--chdir",
            "/tmp",
            "--",
            "/usr/bin/echo",
            "ola",
        ]);
        assert_eq!(argv[i + 1..].to_vec(), want);
        assert!(!argv.iter().any(|a| a == "--share-net"));
    }

    #[test]
    fn share_net_so_com_network_true() {
        let e = env();
        let sem = sandbox_argv(
            &spec(vec![], false),
            &s(&["/usr/bin/true"]),
            &e.ctx,
            &bins(),
        )
        .unwrap();
        assert!(
            !sem.iter()
                .any(|a| a == "--share-net" || a.contains("resolv"))
        );
        let com =
            sandbox_argv(&spec(vec![], true), &s(&["/usr/bin/true"]), &e.ctx, &bins()).unwrap();
        let u = com.iter().position(|a| a == "--unshare-all").unwrap();
        assert_eq!(com[u + 1], "--share-net");
        assert_eq!(com.iter().filter(|a| *a == "--share-net").count(), 1);
        for p in [
            "/etc/resolv.conf",
            "/etc/hosts",
            "/etc/nsswitch.conf",
            "/etc/ssl",
            "/etc/ca-certificates",
            "/run/systemd/resolve",
        ] {
            let k = com
                .windows(3)
                .any(|w| w[0] == "--ro-bind-try" && w[1] == p && w[2] == p);
            assert!(k, "falta {p}");
        }
    }

    #[test]
    fn binds_proibidos_sao_recusados() {
        let e = env();
        let c = &e.ctx;
        let proibidos = [
            c.home.clone(),
            c.home.join(".ssh"),
            c.home.join(".ssh/id"),
            c.home.join(".gnupg"),
            c.home.join(".config/omasky"),
            c.home.join(".local/share/keyrings"),
            c.home.join(".local/state/omasky"),
            c.runtime_dir.clone(),
            c.runtime_dir.join("bus"),
            "/proc/4242".into(),
            "/proc".into(),
            "/sys".into(),
            "/dev".into(),
            "/run".into(),
            "/".into(),
            "/home".into(),
            c.home.parent().unwrap().to_path_buf(),
            // Um bind rw de `/tmp` entraria DEPOIS do `--tmpfs /tmp` e exporia o `.X11-unix`
            // e os `ssh-*/agent` do host.
            "/tmp".into(),
            "/var/tmp".into(),
            "/mnt".into(),
            "/media".into(),
            "/etc".into(),
            "/etc/ssl".into(),
            "/usr".into(),
            "/usr/share".into(),
            "/var".into(),
            "/var/log".into(),
            c.home.join(".aws"),
            c.home.join(".aws/credentials"),
            c.home.join(".config/gh"),
            c.home.join(".mozilla"),
            c.home.join(".config/google-chrome"),
            c.home.join(".config/chromium"),
            c.home.join(".local/share/omasky"),
            c.home.join(".config/Code"),
        ];
        for p in proibidos {
            let sp = spec(
                vec![
                    bind(&e.root.join("home/Downloads"), BindMode::Ro),
                    bind(&p, BindMode::Ro),
                ],
                false,
            );
            let err = resolve_binds(&sp, c).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("bind 1"), "{p:?}: {msg}");
            assert!(
                !msg.contains(p.to_str().unwrap()) || p == Path::new("/"),
                "{msg}"
            );
            assert!(!msg.contains(e.root.to_str().unwrap()), "{msg}");
            assert!(sandbox_argv(&sp, &s(&["/usr/bin/true"]), c, &bins()).is_err());
        }
        assert!(forbidden_binds(c).contains(&c.home.join(".ssh")));
        // Dentro do home, fora dos proibidos, vale.
        let ok = spec(vec![bind(&c.home.join("Downloads"), BindMode::Ro)], false);
        assert_eq!(resolve_binds(&ok, c).unwrap().len(), 1);
        // Relativo e com `..` também recusam, sem citar o caminho.
        for p in ["rel/x", "/tmp/../etc"] {
            let sp = spec(vec![bind(Path::new(p), BindMode::Ro)], false);
            let msg = resolve_binds(&sp, c).unwrap_err().to_string();
            assert!(msg.contains("bind 0") && !msg.contains(p), "{msg}");
        }
    }

    #[test]
    fn bind_por_symlink_para_proibido_e_recusado() {
        let e = env();
        let c = &e.ctx;
        for (nome, alvo) in [
            ("l_ssh", c.home.join(".ssh")),
            ("l_home", c.home.clone()),
            ("l_run", c.runtime_dir.clone()),
            ("l_raiz", "/".into()),
            ("l_proc", "/proc".into()),
        ] {
            let link = e.root.join(nome);
            std::os::unix::fs::symlink(&alvo, &link).unwrap();
            let sp = spec(vec![bind(&link, BindMode::Ro)], false);
            let msg = resolve_binds(&sp, c).unwrap_err().to_string();
            assert!(msg.contains("bind 0"), "{nome}: {msg}");
            assert!(!msg.contains(nome), "{msg}");
        }
        // Symlink para pasta inofensiva resolve para o destino real.
        let link = e.root.join("l_ok");
        std::os::unix::fs::symlink(c.home.join("Downloads"), &link).unwrap();
        let r = resolve_binds(&spec(vec![bind(&link, BindMode::Ro)], false), c).unwrap();
        assert_eq!(r[0].path, c.home.join("Downloads"));
    }

    #[test]
    fn bind_de_socket_ou_fifo_e_recusado() {
        let e = env();
        let sock = e.root.join("sock");
        let _l = UnixListener::bind(&sock).unwrap();
        let fifo = e.root.join("fifo");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let file = e.root.join("arquivo");
        std::fs::write(&file, "x").unwrap();
        for p in [&sock, &fifo] {
            let msg = resolve_binds(&spec(vec![bind(p, BindMode::Ro)], false), &e.ctx)
                .unwrap_err()
                .to_string();
            assert!(msg.contains("bind 0"), "{msg}");
        }
        let ok = resolve_binds(&spec(vec![bind(&file, BindMode::Rw)], false), &e.ctx).unwrap();
        assert_eq!(ok[0].mode, BindMode::Rw);
        let falta = spec(vec![bind(&e.root.join("nao-existe"), BindMode::Ro)], false);
        assert!(resolve_binds(&falta, &e.ctx).is_err());
    }

    #[test]
    fn prlimit_envolve_o_bwrap_com_limites() {
        let e = env();
        let mut sp = spec(vec![], false);
        sp.limits.memory_mib = 512;
        sp.limits.timeout = Duration::from_secs(30);
        let argv = sandbox_argv(&sp, &s(&["/usr/bin/true"]), &e.ctx, &bins()).unwrap();
        assert_eq!(
            argv[..7].to_vec(),
            s(&[
                "--as=536870912",
                "--fsize=67108864",
                "--core=0",
                "--nofile=1024",
                "--cpu=35",
                "--",
                "/usr/bin/bwrap",
            ])
        );
        assert_eq!(argv[7], "--die-with-parent");
    }

    #[test]
    fn ambiente_so_por_setenv_e_valor_e_um_elemento() {
        let e = env();
        let valor = "--evil=a b;$(x)";
        let argv = sandbox_argv(
            &spec(vec![], false),
            &s(&["/usr/bin/echo", valor, "{nome}"]),
            &e.ctx,
            &bins(),
        )
        .unwrap();
        let c = argv.iter().position(|a| a == "--clearenv").unwrap();
        let setenvs: Vec<_> = argv[c + 1..]
            .iter()
            .enumerate()
            .filter(|(_, a)| *a == "--setenv")
            .collect();
        assert_eq!(setenvs.len(), 4);
        assert!(
            argv[c + 1..c + 13]
                .iter()
                .step_by(3)
                .all(|a| a == "--setenv")
        );
        let n = argv.len();
        assert_eq!(argv[n - 2], valor);
        assert_eq!(argv[n - 3], "/usr/bin/echo");
        assert_eq!(argv[n - 4], "--");
        assert!(argv.iter().filter(|a| a.contains(valor)).count() == 1);
        // Entradas inválidas.
        assert!(sandbox_argv(&spec(vec![], false), &[], &e.ctx, &bins()).is_err());
        assert!(sandbox_argv(&spec(vec![], false), &s(&["/x\0y"]), &e.ctx, &bins()).is_err());
        let mut longo = spec(vec![], false);
        longo.binds = (0..17)
            .map(|_| bind(Path::new("/tmp"), BindMode::Ro))
            .collect();
        assert!(sandbox_argv(&longo, &s(&["/usr/bin/true"]), &e.ctx, &bins()).is_err());
        let mut cwd = spec(vec![], false);
        cwd.cwd = "/etc".into();
        assert!(sandbox_argv(&cwd, &s(&["/usr/bin/true"]), &e.ctx, &bins()).is_err());
        assert!(probe_spec().binds.is_empty());
    }

    #[test]
    fn resolve_trusted_bin_recusa_gravavel_por_outros() {
        use std::os::unix::fs::PermissionsExt;
        let e = env();
        let bin = e.root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let set = |p: &Path, m: u32| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap()
        };
        set(&bin, 0o755);
        let path = std::env::join_paths([Path::new("rel"), &bin]).unwrap();
        assert_eq!(
            resolve_trusted_bin("bwrap", &path),
            Err(BinError::Missing),
            "relativo é ignorado e a pasta está vazia"
        );
        let f = bin.join("bwrap");
        std::fs::write(&f, "#!/bin/sh\n").unwrap();
        set(&f, 0o755);
        assert_eq!(resolve_trusted_bin("bwrap", &path).unwrap(), f);
        for (alvo, modo) in [(&f, 0o775), (&f, 0o757), (&bin, 0o777), (&bin, 0o775)] {
            set(alvo, modo);
            let err = resolve_trusted_bin("bwrap", &path).unwrap_err();
            assert_eq!(err, BinError::Writable, "{alvo:?} {modo:o}");
            assert!(!err.to_string().contains(e.root.to_str().unwrap()));
            set(&f, 0o755);
            set(&bin, 0o755);
        }
        // Symlink: vale o destino real e a pasta dele.
        let real = e.root.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let alvo = real.join("prlimit");
        std::fs::write(&alvo, "#!/bin/sh\n").unwrap();
        set(&alvo, 0o755);
        std::os::unix::fs::symlink(&alvo, bin.join("prlimit")).unwrap();
        assert!(resolve_trusted_bin("prlimit", &path).is_ok());
        set(&real, 0o777);
        assert_eq!(
            resolve_trusted_bin("prlimit", &path),
            Err(BinError::Writable)
        );
        set(&real, 0o755);
    }
}
