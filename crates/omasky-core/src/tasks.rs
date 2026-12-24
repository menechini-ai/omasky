//! Loader do `~/.config/omasky/tasks.toml`: tarefas de fundo do usuário (Fase 5a).
//!
//! Só leitura segura e validação, sem executar nada. Problemas citam índice e campo,
//! nunca o valor recebido. A execução fica em `omasky-hands` (sandbox e runner).
//!
//! Regex: `regex-automata` (motor linear, sem backtracking) já presente no `Cargo.lock`;
//! o crate `regex` não está no cache offline (P6a).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use omasky_hands::sandbox::{
    Bind, BindMode, Limits, MAX_BINDS, SandboxCtx, SandboxError, TaskSpec, resolve_binds,
};
use omasky_intents::{Action, Intent, Lang, valid_task_id};
use regex_automata::meta::{Config as RegexConfig, Regex};
use serde::Deserialize;
use thiserror::Error;

use crate::safe_read;
use crate::user_intents::{EntryError, fail, field_in_message, parse_phrases};

const MAX_BYTES: u64 = 64 * 1024;
const MAX_TASKS: usize = 32;
const MAX_ARGV: usize = 32;
const MAX_ARG_BYTES: usize = 512;
const MAX_DESCRIPTION: usize = 120;
const MAX_REGEX_CHARS: usize = 200;
const REGEX_SIZE_LIMIT: usize = 64 * 1024;
const MAX_VALUE_CHARS: usize = 128;

/// Programas que executam código arbitrário por argumento: sem parâmetros e sem `-c` e afins.
const INTERPRETERS: [&str; 24] = [
    "sh", "bash", "dash", "zsh", "fish", "ksh", "env", "perl", "ruby", "node", "lua", "php", "awk",
    "busybox", "sudo", "doas", "su", "pkexec", "xargs", "gawk", "mawk", "nawk", "tclsh", "expect",
];
const EVAL_FLAGS: [&str; 5] = ["-c", "-e", "-E", "--eval", "-x"];

/// Falha ao preparar uma execução. As frases são fixas e nunca citam o valor recebido.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TaskError {
    #[error("tarefa desconhecida")]
    Unknown,
    #[error("parâmetro '{0}' inválido")]
    BadParam(String),
}

/// Parâmetro nomeado de uma tarefa: o valor só vale se casar a regex inteira.
#[derive(Debug, Clone)]
pub struct Param {
    pub pattern: String,
    pub default: Option<String>,
    re: Regex,
}

impl Param {
    fn accepts(&self, value: &str) -> bool {
        let n = value.chars().count();
        (1..=MAX_VALUE_CHARS).contains(&n)
            && !value.starts_with('-')
            && !value.chars().any(char::is_control)
            && self.re.is_match(value)
    }
}

#[derive(Debug, Clone)]
pub struct Task {
    pub id: String,
    pub description: String,
    /// Argv com os `{nome}` ainda no lugar; os binds já têm `~` expandido.
    pub spec: TaskSpec,
    pub params: BTreeMap<String, Param>,
    pub say: Vec<String>,
    pub lang: Lang,
}

/// Execução pronta para o sandbox: spec e argv com os parâmetros já substituídos.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub spec: TaskSpec,
    pub argv_final: Vec<String>,
}

#[derive(Debug, Default)]
pub struct TaskSet {
    tasks: Vec<Task>,
}

/// Resultado do carregamento: tarefas válidas e problemas por entrada ou do arquivo.
#[derive(Debug, Default)]
pub struct TaskLoad {
    pub set: TaskSet,
    pub problems: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    description: String,
    argv: Vec<String>,
    cwd: Option<String>,
    binds: Option<Vec<BindEntry>>,
    network: Option<bool>,
    timeout_secs: Option<u64>,
    max_output_kib: Option<u64>,
    memory_mib: Option<u64>,
    say: Option<Vec<String>>,
    lang: Option<String>,
    params: Option<BTreeMap<String, ParamEntry>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindEntry {
    path: String,
    mode: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ParamEntry {
    regex: String,
    default: Option<String>,
}

fn problem(index: usize, field: &str, reason: &str) -> String {
    format!("tasks.toml #{index} (campo {field}): {reason}")
}

fn file_problem(reason: &str) -> TaskLoad {
    TaskLoad {
        set: TaskSet::default(),
        problems: vec![format!("tasks.toml: {reason}")],
    }
}

impl TaskSet {
    /// Lê e valida o arquivo. Ausente: zero tarefas e zero problemas (nunca cria o arquivo).
    pub fn load(path: &Path, ctx: &SandboxCtx) -> TaskLoad {
        let text = match safe_read::read_text(path, MAX_BYTES) {
            Ok(Some(text)) => text,
            Ok(None) => return TaskLoad::default(),
            Err(reason) => return file_problem(&reason),
        };
        let Ok(root) = text.parse::<toml::Table>() else {
            return file_problem("TOML inválido");
        };
        let entries = match root.get("tasks") {
            None => return TaskLoad::default(),
            Some(toml::Value::Array(list)) => list,
            Some(_) => return file_problem("'tasks' deve ser uma lista de tabelas"),
        };
        let mut problems = Vec::new();
        let mut tasks: Vec<Task> = Vec::new();
        let mut ids = BTreeSet::new();
        for (i, value) in entries.iter().enumerate() {
            let index = i + 1;
            if index > MAX_TASKS {
                problems.push(problem(index, "tasks", "limite de 32 tarefas"));
                continue;
            }
            match parse_entry(value, ctx, &ids) {
                Ok((task, warnings)) => {
                    problems.extend(warnings.into_iter().map(|w| problem(index, "say", &w)));
                    ids.insert(task.id.clone());
                    tasks.push(task);
                }
                Err(e) => problems.push(problem(index, &e.field, &e.reason)),
            }
        }
        TaskLoad {
            set: TaskSet { tasks },
            problems,
        }
    }

    pub fn get(&self, id: &str) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Task> {
        self.tasks.iter()
    }

    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Valida os valores contra as regexes (ou os defaults) e monta o argv final.
    pub fn prepare(
        &self,
        id: &str,
        given: &BTreeMap<String, String>,
    ) -> Result<Prepared, TaskError> {
        let task = self.get(id).ok_or(TaskError::Unknown)?;
        if let Some(extra) = given.keys().find(|k| !task.params.contains_key(*k)) {
            return Err(TaskError::BadParam(display_name(extra)));
        }
        let mut chosen: BTreeMap<&str, &str> = BTreeMap::new();
        for (name, param) in &task.params {
            let value = given
                .get(name)
                .or(param.default.as_ref())
                .filter(|v| param.accepts(v))
                .ok_or_else(|| TaskError::BadParam(name.clone()))?;
            chosen.insert(name, value);
        }
        let argv_final = task
            .spec
            .argv
            .iter()
            .map(|arg| match placeholder(arg).and_then(|n| chosen.get(n)) {
                Some(value) => (*value).to_string(),
                None => arg.clone(),
            })
            .collect();
        Ok(Prepared {
            spec: task.spec.clone(),
            argv_final,
        })
    }

    /// Um intent do usuário `tarefa_<id>` para cada tarefa com `say`.
    pub fn intents(&self) -> Vec<Intent> {
        self.tasks
            .iter()
            .filter(|t| !t.say.is_empty())
            .map(|t| {
                let phrases: Vec<&str> = t.say.iter().map(String::as_str).collect();
                Intent::user(
                    &format!("tarefa_{}", t.id),
                    Action::RunTask(t.id.clone()),
                    t.lang,
                    &phrases,
                    None,
                )
            })
            .collect()
    }
}

/// Nome vindo de fora só aparece na frase se tiver a forma de um nome de parâmetro.
fn display_name(name: &str) -> String {
    if valid_task_id(name) {
        name.into()
    } else {
        "?".into()
    }
}

/// `{nome}` exato; qualquer outro elemento é literal.
fn placeholder(arg: &str) -> Option<&str> {
    let name = arg.strip_prefix('{')?.strip_suffix('}')?;
    valid_task_id(name).then_some(name)
}

fn expand_home(raw: &str, home: &Path) -> String {
    match raw.strip_prefix("~/") {
        Some(rest) => home.join(rest).to_string_lossy().into_owned(),
        None if raw == "~" => home.to_string_lossy().into_owned(),
        None => raw.to_string(),
    }
}

fn parse_entry(
    value: &toml::Value,
    ctx: &SandboxCtx,
    taken_ids: &BTreeSet<String>,
) -> Result<(Task, Vec<String>), EntryError> {
    let entry: Entry = value
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| EntryError {
            field: field_in_message(e.message()),
            reason: "campo desconhecido, ausente ou com tipo inválido".into(),
        })?;
    if !valid_task_id(&entry.id) {
        return fail("id", "use de 1 a 40 caracteres de [a-z0-9_]");
    }
    if taken_ids.contains(&entry.id) {
        return fail("id", "id repetido");
    }
    if entry.description.is_empty()
        || entry.description.chars().count() > MAX_DESCRIPTION
        || entry.description.chars().any(char::is_control)
    {
        return fail("description", "use de 1 a 120 caracteres, sem controle");
    }
    let params = parse_params(entry.params.as_ref())?;
    let argv = parse_argv(&entry.argv, &params, &ctx.home)?;
    let binds = parse_binds(entry.binds.as_deref().unwrap_or(&[]), ctx)?;
    let cwd = parse_cwd(entry.cwd.as_deref(), &binds, &ctx.home)?;
    let limits = Limits {
        timeout: Duration::from_secs(in_range(entry.timeout_secs, 60, 1, 3600, "timeout_secs")?),
        max_output: usize::try_from(in_range(
            entry.max_output_kib,
            256,
            1,
            256,
            "max_output_kib",
        )?)
        .unwrap_or(0)
            * 1024,
        memory_mib: in_range(entry.memory_mib, 1024, 64, 8192, "memory_mib")?,
    };
    let lang = match entry.lang.as_deref() {
        None | Some("pt-BR") => Lang::PtBr,
        Some("en-US") => Lang::EnUs,
        Some(_) => return fail("lang", "use pt-BR ou en-US"),
    };
    let (say, warnings) = match &entry.say {
        None => (Vec::new(), Vec::new()),
        Some(raw) => parse_phrases(raw)?,
    };
    if !say.is_empty() && params.values().any(|p| p.default.is_none()) {
        return fail("say", "tarefa com parâmetro sem default não pode ter frase");
    }
    let spec = TaskSpec {
        id: entry.id.clone(),
        argv,
        cwd,
        binds,
        network: entry.network.unwrap_or(false),
        limits,
    };
    let task = Task {
        id: entry.id,
        description: entry.description,
        spec,
        params,
        say,
        lang,
    };
    Ok((task, warnings))
}

fn in_range(
    value: Option<u64>,
    default: u64,
    min: u64,
    max: u64,
    field: &str,
) -> Result<u64, EntryError> {
    let v = value.unwrap_or(default);
    if (min..=max).contains(&v) {
        Ok(v)
    } else {
        fail(field, format!("use um valor de {min} a {max}"))
    }
}

/// Compila `re` sozinha (rejeita parênteses soltos) e depois ancorada como `\A(?:re)\z`.
fn compile_anchored(re: &str) -> Result<Regex, EntryError> {
    let bad = || EntryError {
        field: "params".into(),
        reason: "regex inválida ou grande demais".into(),
    };
    if re.is_empty() || re.chars().count() > MAX_REGEX_CHARS {
        return Err(bad());
    }
    let builder = || {
        Regex::builder()
            .configure(RegexConfig::new().nfa_size_limit(Some(REGEX_SIZE_LIMIT)))
            .clone()
    };
    builder().build(re).map_err(|_| bad())?;
    builder()
        .build(&format!(r"\A(?:{re})\z"))
        .map_err(|_| bad())
}

fn parse_params(
    raw: Option<&BTreeMap<String, ParamEntry>>,
) -> Result<BTreeMap<String, Param>, EntryError> {
    let mut out = BTreeMap::new();
    for (name, p) in raw.into_iter().flatten() {
        if !valid_task_id(name) {
            return fail("params", "nome de parâmetro inválido");
        }
        let param = Param {
            pattern: p.regex.clone(),
            default: p.default.clone(),
            re: compile_anchored(&p.regex)?,
        };
        if param.default.as_deref().is_some_and(|d| !param.accepts(d)) {
            return fail("params", "o default não casa a regex");
        }
        out.insert(name.clone(), param);
    }
    Ok(out)
}

fn parse_argv(
    raw: &[String],
    params: &BTreeMap<String, Param>,
    home: &Path,
) -> Result<Vec<String>, EntryError> {
    if raw.is_empty() || raw.len() > MAX_ARGV {
        return fail("argv", "use de 1 a 32 elementos");
    }
    if raw
        .iter()
        .any(|a| a.len() > MAX_ARG_BYTES || a.contains('\0'))
    {
        return fail("argv", "elemento com mais de 512 bytes ou com NUL");
    }
    let program = expand_home(&raw[0], home);
    if !normalized_absolute(&program) {
        return fail(
            "argv",
            "o primeiro elemento deve ser caminho absoluto normalizado",
        );
    }
    let mut used = BTreeSet::new();
    let mut argv = vec![program];
    for arg in &raw[1..] {
        match placeholder(arg) {
            Some(name) if params.contains_key(name) => {
                used.insert(name);
                argv.push(arg.clone());
            }
            Some(_) => return fail("argv", "placeholder sem parâmetro declarado"),
            None if arg.contains(['{', '}']) => {
                return fail("argv", "chaves só valem como placeholder exato {nome}");
            }
            None => argv.push(expand_home(arg, home)),
        }
    }
    if params.keys().any(|name| !used.contains(name.as_str())) {
        return fail("params", "parâmetro declarado e não usado no argv");
    }
    if is_interpreter(&argv[0]) {
        if !params.is_empty() {
            return fail("argv", "interpretador não aceita parâmetros");
        }
        if argv[1..].iter().any(|a| EVAL_FLAGS.contains(&a.as_str())) {
            return fail(
                "argv",
                "interpretador não aceita código inline (-c, -e, -x)",
            );
        }
    }
    Ok(argv)
}

fn normalized_absolute(p: &str) -> bool {
    let path = Path::new(p);
    path.is_absolute()
        && !p.contains(['{', '}'])
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
        && path.components().collect::<PathBuf>() == path
}

fn is_interpreter(program: &str) -> bool {
    let base = Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    base.starts_with("python") || INTERPRETERS.contains(&base)
}

fn parse_binds(raw: &[BindEntry], ctx: &SandboxCtx) -> Result<Vec<Bind>, EntryError> {
    if raw.len() > MAX_BINDS {
        return fail("binds", "use no máximo 16 binds");
    }
    let mut out = Vec::new();
    for (i, b) in raw.iter().enumerate() {
        let n = i + 1;
        let mode = match b.mode.as_deref() {
            None | Some("ro") => BindMode::Ro,
            Some("rw") => BindMode::Rw,
            Some(_) => return fail("binds", format!("bind {n}: modo deve ser ro ou rw")),
        };
        let bind = Bind {
            path: PathBuf::from(expand_home(&b.path, &ctx.home)),
            mode,
        };
        // Só a parte léxica vale no carregamento; o caminho pode não existir ainda.
        let probe = TaskSpec {
            id: String::new(),
            argv: Vec::new(),
            cwd: PathBuf::from("/tmp"),
            binds: vec![bind.clone()],
            network: false,
            limits: Limits {
                timeout: Duration::from_secs(1),
                max_output: 0,
                memory_mib: 64,
            },
        };
        match resolve_binds(&probe, ctx) {
            Err(SandboxError::InvalidBind(_)) => {
                return fail("binds", format!("bind {n}: caminho inválido"));
            }
            Err(SandboxError::ForbiddenBind(_)) => {
                return fail("binds", format!("bind {n}: caminho proibido"));
            }
            Err(SandboxError::BadContext) => return fail("binds", "ambiente do sandbox inválido"),
            _ => {}
        }
        out.push(bind);
    }
    Ok(out)
}

fn parse_cwd(raw: Option<&str>, binds: &[Bind], home: &Path) -> Result<PathBuf, EntryError> {
    let cwd = PathBuf::from(expand_home(raw.unwrap_or("/tmp"), home));
    let s = cwd.to_string_lossy();
    let clean = cwd.is_absolute()
        && s.len() <= 4096
        && !s.chars().any(char::is_control)
        && !cwd.components().any(|c| matches!(c, Component::ParentDir));
    if !clean {
        return fail("cwd", "use caminho absoluto, sem `..` nem controle");
    }
    if cwd.starts_with("/tmp") || binds.iter().any(|b| cwd.starts_with(&b.path)) {
        Ok(cwd)
    } else {
        fail("cwd", "precisa estar dentro de um bind ou de /tmp")
    }
}

/// Frases fixas da fase 5a. Só o id (validado) entra no texto, nunca valores nem saída.
pub mod text {
    use omasky_intents::Lang;

    /// Resultado de uma tarefa, sem detalhes da saída.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Outcome {
        Finished,
        Failed,
        Timeout,
        Cancelled,
        OutputLimit,
    }

    pub fn question(lang: Lang, id: &str) -> String {
        match lang {
            Lang::PtBr => format!("Rodar a tarefa {id}? Diga sim ou não."),
            Lang::EnUs => format!("Run the task {id}? Say yes or no."),
        }
    }

    pub fn started(lang: Lang, id: &str) -> String {
        match lang {
            Lang::PtBr => format!("Tarefa {id} iniciada."),
            Lang::EnUs => format!("Task {id} started."),
        }
    }

    pub fn finished(lang: Lang, id: &str, outcome: Outcome) -> String {
        match (lang, outcome) {
            (Lang::PtBr, Outcome::Finished) => format!("Tarefa {id} concluída."),
            (Lang::PtBr, Outcome::Failed) => format!("A tarefa {id} falhou."),
            (Lang::PtBr, Outcome::Timeout) => format!("A tarefa {id} passou do tempo."),
            (Lang::PtBr, Outcome::Cancelled) => format!("Tarefa {id} cancelada."),
            (Lang::PtBr, Outcome::OutputLimit) => {
                format!("A tarefa {id} passou do limite de saída.")
            }
            (Lang::EnUs, Outcome::Finished) => format!("Task {id} finished."),
            (Lang::EnUs, Outcome::Failed) => format!("Task {id} failed."),
            (Lang::EnUs, Outcome::Timeout) => format!("Task {id} timed out."),
            (Lang::EnUs, Outcome::Cancelled) => format!("Task {id} cancelled."),
            (Lang::EnUs, Outcome::OutputLimit) => format!("Task {id} exceeded the output limit."),
        }
    }

    pub fn busy(lang: Lang) -> &'static str {
        match lang {
            Lang::PtBr => "Já há tarefas demais rodando.",
            Lang::EnUs => "Too many tasks are already running.",
        }
    }

    pub fn unavailable(lang: Lang) -> &'static str {
        match lang {
            Lang::PtBr => "tarefas indisponíveis: falta o bwrap",
            Lang::EnUs => "tasks unavailable: bwrap is missing",
        }
    }

    pub fn disabled(lang: Lang) -> &'static str {
        match lang {
            Lang::PtBr => "As tarefas estão desligadas na configuração.",
            Lang::EnUs => "Tasks are turned off in the configuration.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omasky_intents::Origin;
    use std::os::unix::fs::PermissionsExt;

    const SECRET: &str = "SEGREDOXYZ";

    struct Rig {
        dir: tempfile::TempDir,
        ctx: SandboxCtx,
    }

    fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join("data")).unwrap();
        std::fs::create_dir_all(home.join("outro")).unwrap();
        let ctx = SandboxCtx {
            home: home.clone(),
            runtime_dir: dir.path().join("run"),
            config_dir: home.join(".config/omasky"),
            state_dir: home.join(".local/state/omasky"),
            daemon_pid: std::process::id(),
        };
        Rig { dir, ctx }
    }

    impl Rig {
        fn home(&self) -> String {
            self.ctx.home.to_string_lossy().into_owned()
        }

        fn write_mode(&self, content: &str, mode: u32) -> std::path::PathBuf {
            let path = self.dir.path().join("tasks.toml");
            std::fs::write(&path, content).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        }

        fn load(&self, content: &str) -> TaskLoad {
            TaskSet::load(&self.write_mode(content, 0o600), &self.ctx)
        }

        /// Uma entrada com os campos dados sobrescrevendo os padrões; `params` vem por último.
        fn entry(&self, over: &[(&str, &str)], params: &str) -> String {
            let mut fields = vec![
                ("id", "\"t1\"".to_string()),
                ("description", "\"d\"".to_string()),
                ("argv", "[\"/usr/bin/true\"]".to_string()),
            ];
            for (k, v) in over {
                let v = v.replace("{HOME}", &self.home());
                match fields.iter_mut().find(|(name, _)| name == k) {
                    Some(slot) => slot.1 = v,
                    None => fields.push((k, v)),
                }
            }
            let body: String = fields.iter().map(|(k, v)| format!("{k} = {v}\n")).collect();
            format!("[[tasks]]\n{body}{params}\n")
        }

        /// Uma única entrada que precisa dar exatamente 1 problema e nenhuma tarefa.
        fn problem(&self, over: &[(&str, &str)], params: &str) -> String {
            let r = self.load(&self.entry(over, params));
            assert!(r.set.is_empty(), "deveria recusar: {over:?} {params}");
            assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
            r.problems[0].clone()
        }

        fn ok(&self, over: &[(&str, &str)], params: &str) -> TaskSet {
            let r = self.load(&self.entry(over, params));
            assert!(r.problems.is_empty(), "{:?}", r.problems);
            assert_eq!(r.set.len(), 1);
            r.set
        }
    }

    fn values(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    const ECHO_P: [(&str, &str); 1] = [("argv", "[\"/usr/bin/echo\", \"{nome}\"]")];

    fn param(re: &str) -> String {
        format!("[tasks.params.nome]\nregex = '{re}'\n")
    }

    #[test]
    fn loader_aceita_valido_e_ausente_nao_cria() {
        let rig = rig();
        let ausente = rig.dir.path().join("tasks.toml");
        let r = TaskSet::load(&ausente, &rig.ctx);
        assert!(r.set.is_empty() && r.problems.is_empty());
        assert!(!ausente.exists());

        let toml = format!(
            "{}{}",
            rig.entry(
                &[
                    ("id", "\"listar\""),
                    ("description", "\"Lista a pasta\""),
                    ("argv", "[\"/usr/bin/ls\", \"-l\"]"),
                    (
                        "binds",
                        "[{ path = \"{HOME}/data\" }, { path = \"~/outro\", mode = \"rw\" }]"
                    ),
                    ("cwd", "\"{HOME}/data\""),
                    ("say", "[\"lista a pasta\"]"),
                ],
                ""
            ),
            rig.entry(
                &[
                    ("id", "\"outra\""),
                    ("network", "true"),
                    ("timeout_secs", "300")
                ],
                ""
            )
        );
        let r = rig.load(&toml);
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert_eq!(r.set.len(), 2);
        let t = r.set.get("listar").unwrap();
        assert_eq!(t.description, "Lista a pasta");
        assert_eq!(t.spec.argv, ["/usr/bin/ls", "-l"]);
        assert_eq!(t.spec.binds.len(), 2);
        assert_eq!(t.spec.binds[0].mode, BindMode::Ro);
        assert_eq!(t.spec.binds[1].mode, BindMode::Rw);
        assert_eq!(t.spec.binds[1].path, rig.ctx.home.join("outro"));
        assert!(!t.spec.network);
        assert_eq!(t.spec.limits.timeout.as_secs(), 60);
        assert_eq!(t.spec.limits.max_output, 256 * 1024);
        assert_eq!(t.spec.limits.memory_mib, 1024);
        let o = r.set.get("outra").unwrap();
        assert!(o.spec.network);
        assert_eq!(o.spec.cwd, std::path::PathBuf::from("/tmp"));
        assert_eq!(o.spec.limits.timeout.as_secs(), 300);
        assert!(r.set.get("nao_existe").is_none());
        // Só a tarefa com `say` vira intent do usuário.
        let intents = r.set.intents();
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].name, "tarefa_listar");
        assert_eq!(intents[0].action, Action::RunTask("listar".into()));
        assert_eq!(intents[0].origin(), Origin::User);
        assert!(intents[0].phrases().count() == 1);
    }

    #[test]
    fn loader_recusa_arquivo_inseguro() {
        let rig = rig();
        let ok = rig.entry(&[], "");
        let cases = [
            ("modo 0666", rig.write_mode(&ok, 0o666)),
            ("modo 0620", rig.write_mode(&ok, 0o620)),
        ];
        for (label, path) in cases {
            let r = TaskSet::load(&path, &rig.ctx);
            assert!(r.set.is_empty(), "{label}");
            assert_eq!(r.problems.len(), 1, "{label}: {:?}", r.problems);
            assert!(r.problems[0].starts_with("tasks.toml: "), "{label}");
        }
        let grande = format!("# {}\n{ok}", "a".repeat(65 * 1024));
        let r = rig.load(&grande);
        assert!(r.set.is_empty());
        assert_eq!(r.problems.len(), 1);
        let r = rig.load("[[tasks\nx");
        assert_eq!(r.problems.len(), 1);
        // symlink para um arquivo bom.
        let real = rig.write_mode(&ok, 0o600);
        let link = rig.dir.path().join("link.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let r = TaskSet::load(&link, &rig.ctx);
        assert!(r.set.is_empty());
        assert_eq!(r.problems.len(), 1);
        // pai gravável por outros.
        std::fs::set_permissions(rig.dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        let r = TaskSet::load(&real, &rig.ctx);
        assert!(r.set.is_empty());
        assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
        std::fs::set_permissions(rig.dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        // FIFO não bloqueia.
        let fifo = rig.dir.path().join("fifo.toml");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let ctx = rig.ctx.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(TaskSet::load(&fifo, &ctx));
        });
        let r = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("load bloqueou num FIFO");
        assert!(r.set.is_empty());
        assert_eq!(r.problems.len(), 1);
    }

    #[test]
    fn entrada_invalida_nao_derruba_as_outras() {
        let rig = rig();
        let toml = format!(
            "{}{}{}{}",
            rig.entry(&[("id", "\"a\"")], ""),
            rig.entry(&[("id", "\"b\""), ("shell", &format!("\"{SECRET}\""))], ""),
            rig.entry(&[("id", "\"a\"")], ""),
            rig.entry(&[("id", "\"c\"")], ""),
        );
        let r = rig.load(&toml);
        let ids: Vec<&str> = r.set.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["a", "c"]);
        assert_eq!(r.problems.len(), 2, "{:?}", r.problems);
        assert!(r.problems[0].starts_with("tasks.toml #2 (campo shell): "));
        assert!(r.problems[1].starts_with("tasks.toml #3 (campo id): "));
        assert!(!r.problems.join(" ").contains(SECRET));
        // Valor inválido também não é ecoado.
        let p = rig.problem(&[("id", &format!("\"{SECRET}\""))], "");
        assert!(
            p.starts_with("tasks.toml #1 (campo id): ") && !p.contains(SECRET),
            "{p}"
        );
        let p = rig.problem(&[("description", &format!("\"{SECRET}\\n\""))], "");
        assert!(
            p.contains("(campo description)") && !p.contains(SECRET),
            "{p}"
        );
        // Mais de 32 tarefas: as 32 primeiras valem, as demais viram problema.
        let many: String = (0..34)
            .map(|i| rig.entry(&[("id", &format!("\"t{i}\""))], ""))
            .collect();
        let r = rig.load(&many);
        assert_eq!(r.set.len(), 32);
        assert_eq!(r.problems.len(), 2, "{:?}", r.problems);
        assert!(r.problems[0].starts_with("tasks.toml #33 (campo "));
    }

    #[test]
    fn argv_invalido_e_recusado() {
        let rig = rig();
        let bad: Vec<(&str, &str)> = vec![
            ("relativo", "[\"ls\", \"-l\"]"),
            ("com ..", "[\"/usr/../bin/ls\"]"),
            ("vazio", "[]"),
            ("chave aberta", "[\"/usr/bin/echo\", \"{x\"]"),
            ("chave fechada", "[\"/usr/bin/echo\", \"a}\"]"),
            ("placeholder misto", "[\"/usr/bin/echo\", \"--a={nome}\"]"),
            ("argv0 placeholder", "[\"{nome}\"]"),
            (
                "placeholder sem parametro",
                "[\"/usr/bin/echo\", \"{nome}\"]",
            ),
            ("elemento com NUL", "[\"/usr/bin/echo\", \"a\\u0000b\"]"),
            ("shell -c", "[\"/usr/bin/sh\", \"-c\", \"ls\"]"),
            ("python -c", "[\"/usr/bin/python3.12\", \"-c\", \"1\"]"),
            ("perl -e", "[\"/usr/bin/perl\", \"-e\", \"1\"]"),
            ("env", "[\"/usr/bin/env\", \"-x\"]"),
        ];
        for (label, argv) in &bad {
            let p = rig.problem(&[("argv", argv)], "");
            assert!(
                p.starts_with("tasks.toml #1 (campo argv): "),
                "{label}: {p}"
            );
        }
        let long: String = format!("[\"/usr/bin/echo\", \"{}\"]", "a".repeat(513));
        assert!(rig.problem(&[("argv", &long)], "").contains("(campo argv)"));
        let muitos = format!("[\"/usr/bin/echo\"{}]", ", \"a\"".repeat(32));
        assert!(
            rig.problem(&[("argv", &muitos)], "")
                .contains("(campo argv)")
        );
        // Parâmetro declarado e não usado.
        let p = rig.problem(&[], &param("a"));
        assert!(p.contains("(campo "), "{p}");
        // Interpretador com parâmetro, mesmo sem -c.
        let p = rig.problem(&[("argv", "[\"/usr/bin/bash\", \"{nome}\"]")], &param("a"));
        assert!(p.contains("(campo "), "{p}");
        // Interpretador sem parâmetro e com script fixo vale; o literal `~/` expande.
        rig.ok(
            &[
                ("argv", "[\"/usr/bin/bash\", \"~/data/backup.sh\"]"),
                ("binds", "[{ path = \"{HOME}/data\" }]"),
            ],
            "",
        );
        // Placeholder repetido vale.
        rig.ok(
            &[("argv", "[\"/usr/bin/echo\", \"{nome}\", \"{nome}\"]")],
            &param("a"),
        );
    }

    #[test]
    fn parametro_so_com_casamento_inteiro() {
        let rig = rig();
        let set = rig.ok(&ECHO_P, &param("a|b"));
        let prep = |v: &str| set.prepare("t1", &values(&[("nome", v)]));
        let a = prep("a").unwrap();
        assert_eq!(a.argv_final, ["/usr/bin/echo", "a"]);
        assert_eq!(a.spec.id, "t1");
        assert_eq!(prep("b").unwrap().argv_final[1], "b");
        for bad in ["ab-x", "ab", "xa", "a\n", "c"] {
            let e = prep(bad).unwrap_err();
            assert_eq!(e.to_string(), "parâmetro 'nome' inválido", "{bad:?}");
        }
        let any = rig.ok(&ECHO_P, &param(".+"));
        let prep = |v: &str| any.prepare("t1", &values(&[("nome", v)]));
        assert!(prep("ok-1").is_ok());
        assert!(prep(&"a".repeat(128)).is_ok());
        for bad in ["", "-x", "--help", "a\u{7}b", "a\0b", &"a".repeat(129)] {
            assert!(prep(bad).is_err(), "{bad:?}");
        }
        // Frases fixas, sem eco do valor.
        let e = any.prepare("t1", &values(&[("nome", SECRET), ("extra", "x")]));
        assert!(!e.unwrap_err().to_string().contains(SECRET));
        assert_eq!(
            any.prepare("nao_existe", &values(&[]))
                .unwrap_err()
                .to_string(),
            "tarefa desconhecida"
        );
        // Ausente sem default recusa; com default usa o default.
        assert!(any.prepare("t1", &values(&[])).is_err());
        let d = rig.ok(&ECHO_P, &format!("{}default = \"padrao\"\n", param(".+")));
        assert_eq!(
            d.prepare("t1", &values(&[])).unwrap().argv_final[1],
            "padrao"
        );
        // Default que não casa a regex recusa a tarefa.
        let p = rig.problem(&ECHO_P, &format!("{}default = \"zzz\"\n", param("a|b")));
        assert!(p.contains("(campo "), "{p}");
        // Parâmetro sem default impede `say`; com default a voz vale.
        let say = [("argv", ECHO_P[0].1), ("say", "[\"roda a tarefa\"]")];
        let p = rig.problem(&say, &param("a"));
        assert!(p.contains("(campo say)"), "{p}");
        let voz = rig.ok(&say, &format!("{}default = \"a\"\n", param("a")));
        assert_eq!(voz.intents().len(), 1);
    }

    #[test]
    fn regex_invalida_ou_grande_recusa_a_tarefa() {
        let rig = rig();
        for re in [
            "(",
            "[a-",
            // Tenta escapar da âncora.
            "a)|(?:b",
            r"(\w{50}){4}",
        ] {
            let p = rig.problem(&ECHO_P, &param(re));
            assert!(p.starts_with("tasks.toml #1 (campo "), "{re}: {p}");
            assert!(re.len() < 4 || !p.contains(re), "{re}: {p}");
        }
        let longa = format!("{}{}", "a".repeat(100), "b".repeat(101));
        let p = rig.problem(&ECHO_P, &param(&longa));
        assert!(p.contains("(campo "), "{p}");
        // 200 caracteres ainda valem.
        rig.ok(&ECHO_P, &param(&"a".repeat(200)));
    }

    #[test]
    fn bind_e_cwd_validos() {
        let rig = rig();
        let bind = |path: &str, mode: &str| format!("[{{ path = \"{path}\", mode = \"{mode}\" }}]");
        // `~` expandido, cwd dentro do bind.
        let set = rig.ok(
            &[("binds", &bind("~/data", "rw")), ("cwd", "\"~/data/sub\"")],
            "",
        );
        let t = set.get("t1").unwrap();
        assert_eq!(t.spec.binds[0].path, rig.ctx.home.join("data"));
        assert_eq!(t.spec.cwd, rig.ctx.home.join("data/sub"));
        // 16 binds valem, 17 não.
        let n = |k: usize| {
            let items: Vec<String> = (0..k)
                .map(|_| "{ path = \"{HOME}/data\" }".to_string())
                .collect();
            format!("[{}]", items.join(", "))
        };
        rig.ok(&[("binds", &n(16))], "");
        assert!(
            rig.problem(&[("binds", &n(17))], "")
                .contains("(campo binds)")
        );
        let casos = [
            ("relativo", bind("data", "ro")),
            ("com ..", bind("{HOME}/data/../outro", "ro")),
            ("modo inválido", bind("{HOME}/data", "wx")),
            ("home inteiro", bind("{HOME}", "ro")),
            ("ssh", bind("{HOME}/.ssh", "ro")),
            ("gnupg", bind("~/.gnupg", "ro")),
            ("config do omasky", bind("~/.config/omasky", "ro")),
            ("raiz", bind("/", "ro")),
            ("/home", bind("/home", "ro")),
            ("/proc", bind("/proc/1", "ro")),
            (
                "runtime",
                bind(&format!("{}/bus", rig.ctx.runtime_dir.display()), "ro"),
            ),
        ];
        for (label, b) in &casos {
            let p = rig.problem(&[("binds", b)], "");
            assert!(
                p.starts_with("tasks.toml #1 (campo binds): "),
                "{label}: {p}"
            );
            assert!(!p.contains("ssh") && !p.contains("gnupg"), "{label}: {p}");
        }
        // Bind sem `path` ou com campo extra.
        assert!(
            rig.problem(&[("binds", "[{ mode = \"ro\" }]")], "")
                .contains("(campo ")
        );
        // cwd: fora dos binds e relativo recusam; /tmp e subpasta de /tmp valem.
        for cwd in [
            "\"/var\"",
            "\"rel\"",
            "\"/var/lib/data\"",
            "\"/tmp/../etc\"",
        ] {
            let p = rig.problem(&[("cwd", cwd)], "");
            assert!(p.contains("(campo cwd)"), "{cwd}: {p}");
        }
        rig.ok(&[("cwd", "\"/tmp/trabalho\"")], "");
        rig.ok(
            &[
                ("binds", &bind("{HOME}/data", "ro")),
                ("cwd", "\"{HOME}/data\""),
            ],
            "",
        );
        // Limites numéricos.
        for (k, v) in [
            ("timeout_secs", "0"),
            ("timeout_secs", "3601"),
            ("max_output_kib", "0"),
            ("max_output_kib", "257"),
            ("memory_mib", "63"),
            ("memory_mib", "8193"),
        ] {
            assert!(
                rig.problem(&[(k, v)], "").contains(&format!("(campo {k})")),
                "{k}={v}"
            );
        }
        let set = rig.ok(
            &[
                ("timeout_secs", "3600"),
                ("max_output_kib", "1"),
                ("memory_mib", "8192"),
            ],
            "",
        );
        let l = &set.get("t1").unwrap().spec.limits;
        assert_eq!(
            (l.timeout.as_secs(), l.max_output, l.memory_mib),
            (3600, 1024, 8192)
        );
    }

    #[test]
    fn descricao_say_e_lang() {
        let rig = rig();
        for d in ["\"\"", &format!("\"{}\"", "a".repeat(121))] {
            assert!(
                rig.problem(&[("description", d)], "")
                    .contains("(campo description)")
            );
        }
        rig.ok(&[("description", &format!("\"{}\"", "a".repeat(120)))], "");
        assert!(rig.problem(&[("say", "[]")], "").contains("(campo say)"));
        assert!(
            rig.problem(&[("lang", "\"xx-YY\"")], "")
                .contains("(campo lang)")
        );
        let set = rig.ok(&[("say", "[\"roda a tarefa\"]"), ("lang", "\"en-US\"")], "");
        assert_eq!(set.intents()[0].phrases().next().unwrap().0, Lang::EnUs);
        for id in ["\"\"", "\"A\"", "\"a-b\""] {
            assert!(rig.problem(&[("id", id)], "").contains("(campo id)"));
        }
    }

    #[test]
    fn frases_fixas_em_pt_e_en() {
        for lang in [Lang::PtBr, Lang::EnUs] {
            for s in [
                text::question(lang, "limpar"),
                text::started(lang, "limpar"),
                text::finished(lang, "limpar", text::Outcome::Finished),
                text::finished(lang, "limpar", text::Outcome::Failed),
                text::finished(lang, "limpar", text::Outcome::Timeout),
                text::finished(lang, "limpar", text::Outcome::Cancelled),
                text::finished(lang, "limpar", text::Outcome::OutputLimit),
                text::busy(lang).to_string(),
                text::unavailable(lang).to_string(),
                text::disabled(lang).to_string(),
            ] {
                assert!(!s.is_empty());
            }
        }
        assert_eq!(
            text::question(Lang::PtBr, "limpar"),
            "Rodar a tarefa limpar? Diga sim ou não."
        );
        assert_eq!(
            text::started(Lang::PtBr, "limpar"),
            "Tarefa limpar iniciada."
        );
        assert!(text::unavailable(Lang::PtBr).starts_with("tarefas indisponíveis"));
    }

    #[test]
    fn exemplo_contar_linhas_recusa_ponto_ponto() {
        let rig = rig();
        std::fs::create_dir_all(rig.ctx.home.join("Notas")).unwrap();
        let load = rig.load(include_str!("../../../config/tasks.example.toml"));
        assert!(load.problems.is_empty(), "{:?}", load.problems);
        let arg = |v: &str| BTreeMap::from([("arquivo".to_string(), v.to_string())]);
        assert!(load.set.prepare("contar_linhas", &arg("notas.txt")).is_ok());
        for bad in ["..", ".", "../x", "a/b", ".oculto", "-x"] {
            assert!(
                load.set.prepare("contar_linhas", &arg(bad)).is_err(),
                "{bad}"
            );
        }
    }
}
