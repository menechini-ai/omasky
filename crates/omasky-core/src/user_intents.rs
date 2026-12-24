//! Loader do `~/.config/omasky/intents.toml`: intents definidos pelo usuário (Fase 4e).
//!
//! Só I/O de arquivo e validação. Problemas citam índice e campo, nunca o valor recebido.

use std::collections::BTreeSet;
use std::path::Path;

use crate::safe_read;
use omasky_hands::discovery::Discovery;
use omasky_intents::{Action, Intent, Intents, Lang, Origin};
use serde::Deserialize;

/// Catálogo usado para validar `launch` e `omarchy`.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    /// Ids de apps descobertos (sem `.desktop`).
    pub apps: BTreeSet<String>,
    /// Rotas do catálogo `omarchy commands --json`, sem o prefixo `omarchy`.
    pub commands: Vec<String>,
    /// `false` quando o catálogo `omarchy` não pôde ser lido.
    pub commands_ok: bool,
}

/// Resultado do carregamento: intents válidos e problemas por entrada ou do arquivo.
#[derive(Debug, Default)]
pub struct UserLoad {
    pub intents: Vec<Intent>,
    pub problems: Vec<String>,
}

const MAX_BYTES: u64 = 64 * 1024;
const MAX_ENTRIES: usize = 64;
const MAX_PHRASES: usize = 16;
const MAX_REPLY_CHARS: usize = 120;

/// Entrada de `[[intents]]`; campos desconhecidos são rejeitados.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    say: Vec<String>,
    lang: Option<String>,
    launch: Option<String>,
    omarchy: Option<String>,
    desktop: Option<String>,
    reply: Option<String>,
}

/// Falha de uma entrada: campo e motivo. Nunca contém o valor do usuário.
pub(crate) struct EntryError {
    pub(crate) field: String,
    pub(crate) reason: String,
}

pub(crate) fn fail<T>(field: &str, reason: impl Into<String>) -> Result<T, EntryError> {
    Err(EntryError {
        field: field.to_string(),
        reason: reason.into(),
    })
}

fn problem(index: usize, field: &str, reason: &str) -> String {
    format!("intents.toml #{index} (campo {field}): {reason}")
}

fn file_problem(reason: &str) -> UserLoad {
    UserLoad {
        intents: Vec::new(),
        problems: vec![format!("intents.toml: {reason}")],
    }
}

/// Lê e valida o arquivo. Ausente: zero intents e zero problemas (nunca cria o arquivo).
pub fn load(path: &Path, catalog: &Catalog) -> UserLoad {
    let text = match safe_read::read_text(path, MAX_BYTES) {
        Ok(Some(text)) => text,
        Ok(None) => return UserLoad::default(),
        Err(reason) => return file_problem(&reason),
    };
    let Ok(root) = text.parse::<toml::Table>() else {
        return file_problem("TOML inválido");
    };
    let entries = match root.get("intents") {
        None => return UserLoad::default(),
        Some(toml::Value::Array(list)) => list,
        Some(_) => return file_problem("'intents' deve ser uma lista de tabelas"),
    };
    if entries.len() > MAX_ENTRIES {
        return file_problem("mais de 64 entradas");
    }
    let builtin = Intents::builtin();
    let mut names: BTreeSet<String> = builtin.all().iter().map(|i| i.name.clone()).collect();
    let mut problems = Vec::new();
    let mut accepted = Vec::new();
    for (i, value) in entries.iter().enumerate() {
        let index = i + 1;
        match parse_entry(value, catalog, &names) {
            Ok((intent, warnings)) => {
                problems.extend(warnings.into_iter().map(|w| problem(index, "say", &w)));
                names.insert(intent.name.clone());
                accepted.push(intent);
            }
            Err(e) => problems.push(problem(index, &e.field, &e.reason)),
        }
    }
    let (combined, messages) = Intents::with_user(accepted);
    problems.extend(messages.into_iter().map(|m| format!("intents.toml: {m}")));
    let intents = combined
        .all()
        .iter()
        .filter(|i| i.origin() == Origin::User)
        .cloned()
        .collect();
    UserLoad { intents, problems }
}

/// Campo citado entre crases na mensagem do serde, só se for seguro de mostrar.
pub(crate) fn field_in_message(message: &str) -> String {
    if !(message.starts_with("unknown field") || message.starts_with("missing field")) {
        return "entrada".into();
    }
    let name: String = message
        .split('`')
        .nth(1)
        .unwrap_or("")
        .chars()
        .take(40)
        .collect();
    let safe = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if safe { name } else { "entrada".into() }
}

fn valid_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Valida uma entrada isoladamente. Devolve o intent e avisos sobre `say`.
fn parse_entry(
    value: &toml::Value,
    catalog: &Catalog,
    taken_names: &BTreeSet<String>,
) -> Result<(Intent, Vec<String>), EntryError> {
    let entry: Entry = value
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| EntryError {
            field: field_in_message(e.message()),
            reason: "campo desconhecido, ausente ou com tipo inválido".into(),
        })?;
    if !valid_name(&entry.name) {
        return fail("name", "use de 1 a 40 caracteres de [a-z0-9_]");
    }
    if taken_names.contains(&entry.name) {
        return fail("name", "nome repetido ou igual ao de um intent embutido");
    }
    let (phrases, warnings) = parse_phrases(&entry.say)?;
    let lang = match entry.lang.as_deref() {
        None | Some("pt-BR") => Lang::PtBr,
        Some("en-US") => Lang::EnUs,
        Some(_) => return fail("lang", "use pt-BR ou en-US"),
    };
    let action = parse_action(&entry, catalog)?;
    if let Some(reply) = &entry.reply
        && (reply.is_empty()
            || reply.chars().count() > MAX_REPLY_CHARS
            || reply.chars().any(char::is_control))
    {
        return fail("reply", "use de 1 a 120 caracteres, sem controle");
    }
    let refs: Vec<&str> = phrases.iter().map(String::as_str).collect();
    let intent = Intent::user(&entry.name, action, lang, &refs, entry.reply.as_deref());
    Ok((intent, warnings))
}

/// Frases normalizadas e sem repetição; repetidas viram aviso.
pub(crate) fn parse_phrases(say: &[String]) -> Result<(Vec<String>, Vec<String>), EntryError> {
    if say.is_empty() || say.len() > MAX_PHRASES {
        return fail("say", "use de 1 a 16 frases");
    }
    let mut phrases: Vec<String> = Vec::new();
    let mut warnings = Vec::new();
    for raw in say {
        let phrase = omasky_intents::validate_phrase(raw).map_err(|reason| EntryError {
            field: "say".into(),
            reason,
        })?;
        if phrases.contains(&phrase) {
            warnings.push("frase repetida na mesma entrada, ignorada".to_string());
        } else {
            phrases.push(phrase);
        }
    }
    Ok((phrases, warnings))
}

fn parse_action(entry: &Entry, catalog: &Catalog) -> Result<Action, EntryError> {
    match (&entry.launch, &entry.omarchy, &entry.desktop) {
        (Some(id), None, None) => launch_action(id, catalog),
        (None, Some(route), None) => omarchy_action(route, catalog),
        (None, None, Some(op)) => omasky_intents::parse_desktop_op(op)
            .map(Action::Desktop)
            .or_else(|reason| fail("desktop", reason)),
        _ => fail(
            "launch",
            "use exatamente um entre launch, omarchy e desktop",
        ),
    }
}

fn launch_action(id: &str, catalog: &Catalog) -> Result<Action, EntryError> {
    let argv = omasky_policy::user_launch_argv(id).or_else(|reason| fail("launch", reason))?;
    if !catalog.apps.contains(id) {
        return fail("launch", "aplicativo não encontrado entre os instalados");
    }
    Ok(Action::Exec { argv, detach: true })
}

fn omarchy_action(route: &str, catalog: &Catalog) -> Result<Action, EntryError> {
    let (argv, detach) =
        omasky_policy::user_omarchy(route).or_else(|reason| fail("omarchy", reason))?;
    if !catalog.commands_ok {
        return fail("omarchy", "catálogo do omarchy indisponível");
    }
    let words: Vec<&str> = route.split_whitespace().collect();
    let known = catalog.commands.iter().any(|c| {
        let prefix: Vec<&str> = c.split_whitespace().collect();
        !prefix.is_empty() && words.starts_with(&prefix)
    });
    if !known {
        return fail("omarchy", "rota fora do catálogo do omarchy");
    }
    Ok(Action::Exec { argv, detach })
}

/// Monta o catálogo; falha do omarchy vira catálogo sem rotas e `commands_ok = false`.
pub async fn catalog_from(discovery: &Discovery) -> Catalog {
    let apps = discovery
        .applications("", usize::MAX)
        .into_iter()
        .map(|a| a.id)
        .collect();
    match discovery.commands("", usize::MAX).await {
        Ok(list) => Catalog {
            apps,
            commands: list
                .into_iter()
                .map(|c| {
                    c.route
                        .strip_prefix("omarchy ")
                        .unwrap_or(&c.route)
                        .to_string()
                })
                .collect(),
            commands_ok: true,
        },
        Err(_) => Catalog {
            apps,
            commands: Vec::new(),
            commands_ok: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omasky_intents::{Action, DesktopOp, Origin};
    use std::os::unix::fs::PermissionsExt;

    const SECRET: &str = "SEGREDOXYZ";

    fn catalog() -> Catalog {
        Catalog {
            apps: ["firefox", "org.gnome.Nautilus"].map(String::from).into(),
            commands: ["system lock", "launch browser", "theme bg next"]
                .map(String::from)
                .into(),
            commands_ok: true,
        }
    }

    #[test]
    pub(crate) fn field_in_message_so_com_unknown_ou_missing() {
        assert_eq!(field_in_message("unknown field `foo`, expected x"), "foo");
        assert_eq!(field_in_message("missing field `name`"), "name");
        assert_eq!(
            field_in_message("invalid type: string `segredo`, expected a map"),
            "entrada"
        );
    }

    fn write_mode(dir: &tempfile::TempDir, content: &str, mode: u32) -> std::path::PathBuf {
        let path = dir.path().join("intents.toml");
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    fn load_str(content: &str, catalog: &Catalog) -> UserLoad {
        let dir = tempfile::tempdir().unwrap();
        load(&write_mode(&dir, content, 0o600), catalog)
    }

    /// Uma entrada `launch` com o campo extra dado.
    fn entry(extra: &str) -> String {
        format!("[[intents]]\nname = \"x\"\nsay = [\"abrir coisa\"]\n{extra}\n")
    }

    fn problem_of(content: &str) -> String {
        let r = load_str(content, &catalog());
        assert!(
            r.intents.is_empty(),
            "entrada deveria ser rejeitada: {content}"
        );
        assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
        r.problems[0].clone()
    }

    fn accepted(content: &str) -> UserLoad {
        let r = load_str(content, &catalog());
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert_eq!(r.intents.len(), 1);
        r
    }

    #[test]
    fn sem_arquivo_nao_muda_nada() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("intents.toml");
        let r = load(&path, &catalog());
        assert!(r.intents.is_empty() && r.problems.is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn entrada_invalida_nao_derruba_as_outras() {
        let toml = "[[intents]]\nname = \"a\"\nsay = [\"abrir primeiro\"]\nlaunch = \"firefox\"\n\n\
            [[intents]]\nname = \"b\"\nsay = [\"abrir dois\"]\nshell = \"x\"\n\n\
            [[intents]]\nname = \"c\"\nsay = [\"abrir tres\"]\ndesktop = \"close_window\"\n";
        let r = load_str(toml, &catalog());
        let names: Vec<&str> = r.intents.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["a", "c"]);
        assert_eq!(r.problems.len(), 1);
        assert!(r.problems[0].contains("#2") && r.problems[0].contains("shell"));
        // argv e url desconhecidos também são campos inválidos.
        for field in ["argv = \"x\"", "url = \"x\""] {
            let p = problem_of(&entry(field));
            assert!(p.starts_with("intents.toml #1 (campo "), "{p}");
        }
    }

    #[test]
    fn arquivo_inseguro_ou_quebrado_e_ignorado() {
        let ok = entry("launch = \"firefox\"");
        let dir = tempfile::tempdir().unwrap();
        let cases: Vec<(&str, std::path::PathBuf)> = vec![
            ("quebrado", write_mode(&dir, "[[intents\nx", 0o600)),
            (
                "grande",
                write_mode(&dir, &format!("# {}\n{ok}", "a".repeat(65 * 1024)), 0o600),
            ),
            ("modo 0666", write_mode(&dir, &ok, 0o666)),
            ("modo 0620", write_mode(&dir, &ok, 0o620)),
        ];
        for (label, path) in cases {
            let r = load(&path, &catalog());
            assert!(r.intents.is_empty(), "{label}");
            assert_eq!(r.problems.len(), 1, "{label}: {:?}", r.problems);
        }
        // symlink para um arquivo bom.
        let dir2 = tempfile::tempdir().unwrap();
        let real = write_mode(&dir2, &ok, 0o600);
        let link = dir2.path().join("link.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let r = load(&link, &catalog());
        assert!(r.intents.is_empty());
        assert_eq!(r.problems.len(), 1);
        // A checagem de tipo decide (a de inode também recusaria, mas com outra mensagem).
        assert!(
            r.problems[0].contains("não é um arquivo regular"),
            "{:?}",
            r.problems
        );
        // O arquivo regular ao lado, com a mesma entrada, vale.
        let r = load(&real, &catalog());
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert_eq!(r.intents.len(), 1);
        // mais de 64 entradas.
        let many: String = (0..65)
            .map(|i| format!("[[intents]]\nname = \"n{i}\"\nsay = [\"abrir n{i} agora\"]\nlaunch = \"firefox\"\n"))
            .collect();
        let r = load_str(&many, &catalog());
        assert!(r.intents.is_empty());
        assert_eq!(r.problems.len(), 1);
        // Dono diferente do uid atual: não testável sem privilégio (chown); coberto só por revisão.
    }

    #[test]
    fn diretorio_pai_gravavel_por_outros_e_recusado() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_mode(&dir, &entry("launch = \"firefox\""), 0o600);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        let r = load(&path, &catalog());
        assert!(r.intents.is_empty());
        assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
        assert!(r.problems[0].contains("diretório"), "{:?}", r.problems);
    }

    #[test]
    fn fifo_no_lugar_do_arquivo_nao_bloqueia() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("intents.toml");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(load(&path, &catalog()));
        });
        let r = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("load bloqueou num FIFO");
        assert!(r.intents.is_empty());
        assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
    }

    #[test]
    fn limites_de_frase_nome_e_reply() {
        // Nome inválido e duplicado.
        for name in ["", "Maiusc", "a-b", &"a".repeat(41)] {
            let t = format!(
                "[[intents]]\nname = \"{name}\"\nsay = [\"abrir coisa\"]\nlaunch = \"firefox\"\n"
            );
            let p = problem_of(&t);
            assert!(p.contains("(campo name)"), "{p}");
        }
        let dup = format!(
            "{}{}",
            entry("launch = \"firefox\""),
            entry("launch = \"firefox\"")
        );
        let r = load_str(&dup, &catalog());
        assert_eq!(r.problems.len(), 1);
        assert!(r.problems[0].contains("#2"));
        // say: 0 e 17 frases.
        let p = problem_of("[[intents]]\nname = \"x\"\nsay = []\nlaunch = \"firefox\"\n");
        assert!(p.contains("(campo say)"), "{p}");
        let many: Vec<String> = (0..17).map(|i| format!("\"frase numero {i}\"")).collect();
        let t = format!(
            "[[intents]]\nname = \"x\"\nsay = [{}]\nlaunch = \"firefox\"\n",
            many.join(",")
        );
        assert!(problem_of(&t).contains("(campo say)"));
        // Frase duplicada na mesma entrada: deduplicada, com aviso.
        let t = "[[intents]]\nname = \"x\"\nsay = [\"abrir coisa\", \"Abrir  coisa\"]\nlaunch = \"firefox\"\n";
        let r = load_str(t, &catalog());
        assert_eq!(r.intents.len(), 1);
        assert_eq!(r.intents[0].phrases().count(), 1);
        assert_eq!(r.problems.len(), 1);
        // reply: 120 vale; 121 e quebra de linha não.
        let r = accepted(&entry(&format!(
            "launch = \"firefox\"\nreply = \"{}\"",
            "a".repeat(120)
        )));
        assert_eq!(r.intents[0].origin(), Origin::User);
        for bad in [
            format!("reply = \"{}\"", "a".repeat(121)),
            "reply = \"a\\nb\"".to_string(),
        ] {
            let p = problem_of(&entry(&format!("launch = \"firefox\"\n{bad}")));
            assert!(p.contains("(campo reply)"), "{p}");
        }
        // lang inválido.
        let p = problem_of(&entry("launch = \"firefox\"\nlang = \"xx-YY\""));
        assert!(p.contains("(campo lang)"), "{p}");
        // 0 ou 2 tipos de ação.
        assert_eq!(problem_of(&entry("")).matches("intents.toml #1").count(), 1);
        problem_of(&entry("launch = \"firefox\"\ndesktop = \"close_window\""));
        // Valor sensível não é ecoado.
        let p = problem_of(&entry(&format!("launch = \"{SECRET}\"")));
        assert!(!p.contains(SECRET), "{p}");
        let p = problem_of(&entry(&format!(
            "reply = \"{SECRET}\\n\"\nlaunch = \"firefox\""
        )));
        assert!(!p.contains(SECRET), "{p}");
        let t = format!("[[intents]]\nname = \"x\"\nsay = [\"{SECRET}\"]\nlaunch = \"firefox\"\n");
        assert!(!problem_of(&t).contains(SECRET));
    }

    #[test]
    fn launch_exige_app_descoberto_e_id_seguro() {
        let r = accepted(&entry("launch = \"firefox\""));
        assert_eq!(
            r.intents[0].action,
            Action::Exec {
                argv: vec!["gtk-launch".into(), "firefox".into()],
                detach: true
            }
        );
        for bad in ["-x", "a;b", "a/b", "a b", "firefox.desktop", "inexistente"] {
            let p = problem_of(&entry(&format!("launch = \"{bad}\"")));
            assert!(p.contains("(campo launch)"), "{p}");
        }
    }

    #[test]
    fn omarchy_exige_allowlist_e_catalogo() {
        let r = accepted(&entry("omarchy = \"system lock\""));
        assert_eq!(
            r.intents[0].action,
            Action::Exec {
                argv: ["omarchy", "system", "lock"].map(String::from).into(),
                detach: false
            }
        );
        for bad in [
            "system reboot",
            "system shutdown",
            "system logout",
            "pkg install x",
            "capture screenshot", // na allowlist, fora do catálogo de teste
            "theme set x",        // fora da allowlist
        ] {
            let p = problem_of(&entry(&format!("omarchy = \"{bad}\"")));
            assert!(p.contains("(campo omarchy)"), "{p}");
        }
        // Catálogo indisponível: só `omarchy` vira problema; launch e desktop seguem.
        let off = Catalog {
            commands: vec![],
            commands_ok: false,
            ..catalog()
        };
        let t = format!(
            "{}{}{}",
            entry("omarchy = \"system lock\""),
            entry("launch = \"firefox\"")
                .replace("name = \"x\"", "name = \"y\"")
                .replace("abrir coisa", "abrir outra"),
            entry("desktop = \"close_window\"")
                .replace("name = \"x\"", "name = \"z\"")
                .replace("abrir coisa", "abrir terceira"),
        );
        let r = load_str(&t, &off);
        assert_eq!(r.intents.len(), 2);
        assert_eq!(r.problems.len(), 1);
        assert!(r.problems[0].contains("#1") && r.problems[0].contains("omarchy"));
    }

    #[test]
    fn desktop_vira_op() {
        let r = accepted(&entry("desktop = \"close_window\""));
        assert_eq!(r.intents[0].action, Action::Desktop(DesktopOp::CloseWindow));
        let valid = [
            "focus_workspace 3",
            "move_window_to_workspace 2",
            "close_window",
            "toggle_fullscreen",
            "toggle_maximized",
            "toggle_floating",
            "next_workspace",
            "previous_workspace",
        ];
        for v in valid {
            accepted(&entry(&format!("desktop = \"{v}\"")));
        }
        let r = accepted(&entry("desktop = \"focus_workspace 3\""));
        assert_eq!(
            r.intents[0].action,
            Action::Desktop(DesktopOp::FocusWorkspace(3))
        );
        for bad in [
            "focus_workspace 11",
            "focus_workspace",
            "rm",
            "focus_workspace 3 x",
        ] {
            let p = problem_of(&entry(&format!("desktop = \"{bad}\"")));
            assert!(p.contains("(campo desktop)"), "{p}");
        }
    }

    fn script(dir: &std::path::Path, name: &str, body: &str) -> String {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        omasky_testutil::wait_executable(&p);
        p.to_string_lossy().into_owned()
    }

    fn fake_discovery(dir: &std::path::Path, omarchy_body: &str) -> Discovery {
        let apps = dir.join("apps");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::write(
            apps.join("firefox.desktop"),
            "[Desktop Entry]\nName=Firefox\n",
        )
        .unwrap();
        Discovery {
            omarchy: script(dir, "omarchy", omarchy_body),
            hyprctl: "hyprctl-inexistente".into(),
            plugins_dir: dir.join("plugins"),
            app_dirs: vec![apps],
        }
    }

    #[tokio::test]
    async fn catalogo_vem_dos_apps_e_do_omarchy() {
        let dir = tempfile::tempdir().unwrap();
        let json = r#"{"commands":[{"route":"omarchy system lock"},{"route":"omarchy secret","hidden":true}]}"#;
        let d = fake_discovery(dir.path(), &format!("echo '{json}'"));
        let c = catalog_from(&d).await;
        assert!(c.commands_ok);
        assert!(c.apps.contains("firefox"));
        assert_eq!(c.commands, ["system lock"]);
    }

    #[tokio::test]
    async fn catalogo_com_falha_vira_commands_ok_false() {
        let dir = tempfile::tempdir().unwrap();
        let d = fake_discovery(dir.path(), "exit 3");
        let c = catalog_from(&d).await;
        assert!(!c.commands_ok && c.commands.is_empty());
        assert!(c.apps.contains("firefox"));
    }

    #[test]
    fn nome_embutido_e_proibido() {
        let t = "[[intents]]\nname = \"abrir_terminal\"\nsay = [\"abrir coisa\"]\nlaunch = \"firefox\"\n";
        assert!(problem_of(t).contains("(campo name)"));
    }
}
