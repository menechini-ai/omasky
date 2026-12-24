//! Política: decide o que pode ser executado. Tudo passa por aqui, inclusive intents locais.
//!
//! Lista explícita de comandos exatos. O que não está na lista é negado, venha de onde vier.

pub mod registry;
pub mod open_url;
pub mod web_search;

pub use open_url::{open_url_argv, valid_url};
pub use web_search::{percent_encode, search_argv, valid_query};

use omasky_intents::{Action, DesktopOp, valid_task_id};

fn valid_act_text(text: &str) -> bool {
    let n = text.chars().count();
    (1..=500).contains(&n)
        && !text.trim().is_empty()
        && text
            .chars()
            .all(|c| !c.is_control() || matches!(c, '\n' | '\t'))
}

fn valid_click_text(text: &str) -> bool {
    let n = text.chars().count();
    (1..=200).contains(&n) && !text.trim().is_empty() && !text.chars().any(char::is_control)
}

fn valid_label(label: &str) -> bool {
    let n = label.chars().count();
    (1..=100).contains(&n) && !label.trim().is_empty() && !label.chars().any(char::is_control)
}

/// Comandos permitidos, com argumentos exatos. Não há shell nem comando livre.
const ALLOWED: &[&[&str]] = &[
    &["omarchy", "launch", "terminal"],
    &["omarchy", "launch", "browser"],
    &["omarchy", "launch", "files"],
    &["omarchy", "audio", "output", "volume", "raise"],
    &["omarchy", "audio", "output", "volume", "lower"],
    &["omarchy", "audio", "output", "volume", "mute-toggle"],
    &["omarchy", "brightness", "display", "+10%"],
    &["omarchy", "brightness", "display", "10%-"],
    &["omarchy", "system", "lock"],
    &["omarchy", "capture", "screenshot"],
];

/// Rotas `omarchy` que o `intents.toml` do usuário pode pedir (positivo; confere com o catálogo).
const USER_OMARCHY: &[&str] = &[
    "launch terminal",
    "launch browser",
    "launch files",
    "audio output volume raise",
    "audio output volume lower",
    "audio output volume mute-toggle",
    "brightness display +10%",
    "brightness display 10%-",
    "system lock",
    "capture screenshot",
];

/// Palavras que nunca entram numa rota do usuário, mesmo que a allowlist as contenha por engano.
const USER_OMARCHY_BLOCKED: &[&str] = &[
    "reboot",
    "shutdown",
    "logout",
    "poweroff",
    "pkg",
    "remove",
    "install",
    "update",
    "reset",
    "refresh",
    "setup",
    "migrate",
    "uninstall",
];

/// Id de `.desktop` válido: 1 a 128 caracteres, começa com alfanumérico ASCII, resto `[A-Za-z0-9._-]`,
/// sem sufixo `.desktop`.
fn valid_desktop_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && id.len() <= 128
        && !id.ends_with(".desktop")
}

/// Argv para abrir um app pelo id do `.desktop` (sem o sufixo). Sem shell.
pub fn user_launch_argv(id: &str) -> Result<Vec<String>, String> {
    if valid_desktop_id(id) {
        Ok(vec!["gtk-launch".into(), id.into()])
    } else {
        Err("id de aplicativo inválido".into())
    }
}

/// Bloqueada se alguma palavra da rota começa por palavra proibida (cobre `reboot-now`, `pkg-x`).
fn is_blocked(route: &str) -> bool {
    route.split_whitespace().any(|w| {
        let w = w.to_lowercase();
        USER_OMARCHY_BLOCKED.iter().any(|b| w.starts_with(b))
    })
}

/// Argv e `detach` de uma rota `omarchy` pedida pelo usuário; só a allowlist, nunca a lista de bloqueio.
pub fn user_omarchy(route: &str) -> Result<(Vec<String>, bool), String> {
    user_omarchy_in(route, USER_OMARCHY)
}

fn user_omarchy_in(route: &str, allowlist: &[&str]) -> Result<(Vec<String>, bool), String> {
    if is_blocked(route) {
        return Err("rota bloqueada".into());
    }
    if !allowlist.contains(&route) {
        return Err("rota fora da lista permitida".into());
    }
    let mut argv = vec!["omarchy".to_string()];
    argv.extend(route.split(' ').map(String::from));
    Ok((argv, route.starts_with("launch ")))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny(String),
}

#[derive(Debug, Default, Clone)]
pub struct Policy;

impl Policy {
    pub fn check(&self, action: &Action) -> Decision {
        match action {
            Action::StopListening
            | Action::SetMode(_)
            | Action::SetAutonomy(_)
            | Action::ReadScreen(_)
            | Action::ReadWindow(_)
            | Action::ReadPage
            | Action::ReadTmux
            | Action::ListFolder(_) => Decision::Allow,
            Action::TypeText { text, .. } => {
                if valid_act_text(text) {
                    Decision::Allow
                } else {
                    Decision::Deny("texto digitado inválido".into())
                }
            }
            Action::SendShortcut(_) => Decision::Allow,
            Action::ClickText(text) => {
                if valid_click_text(text) {
                    Decision::Allow
                } else {
                    Decision::Deny("texto de clique inválido".into())
                }
            }
            Action::FillField { field, value } => {
                if valid_label(field) && valid_act_text(value) {
                    Decision::Allow
                } else {
                    Decision::Deny("campo ou valor inválido".into())
                }
            }
            Action::ReadWorkspace(n) if (1..=10).contains(n) => Decision::Allow,
            Action::ReadWorkspace(_) => Decision::Deny("workspace fora de 1 a 10".into()),
            Action::RunTask(id) if valid_task_id(id) => Decision::Allow,
            Action::RunTask(_) => Decision::Deny("id de tarefa inválido".into()),
            Action::Desktop(op) => match op {
                DesktopOp::FocusWorkspace(n) | DesktopOp::MoveWindowToWorkspace(n)
                    if !(1..=10).contains(n) =>
                {
                    Decision::Deny("workspace fora de 1 a 10".into())
                }
                _ => Decision::Allow,
            },
            Action::WebSearch { scope, query } => {
                if web_search::search_argv(*scope, query).is_ok() {
                    Decision::Allow
                } else {
                    Decision::Deny("termo de pesquisa inválido".into())
                }
            }
            Action::Exec { argv, .. } => {
                if let [bin, id] = argv.as_slice()
                    && bin == "gtk-launch"
                {
                    return if valid_desktop_id(id) {
                        Decision::Allow
                    } else {
                        Decision::Deny("id de aplicativo inválido".into())
                    };
                }
                if ALLOWED
                    .iter()
                    .any(|a| a.len() == argv.len() && a.iter().zip(argv).all(|(x, y)| x == y))
                {
                    Decision::Allow
                } else {
                    Decision::Deny(format!(
                        "comando fora da lista permitida: {}",
                        argv.first().map(String::as_str).unwrap_or("(vazio)")
                    ))
                }
            }
        }
    }
}

impl Policy {
    /// Fechar janela e rodar tarefa precisam do "sim" do usuário (DECISIONS 22, 23 e 31: ação
    /// Dangerous nunca executa sozinha). Para o desktop, o daemon decide por
    /// `omasky_core::desktop::needs_confirmation`; um teste em omasky-core exige que as duas concordem.
    pub fn requires_confirmation(&self, action: &Action) -> bool {
        matches!(
            action,
            Action::Desktop(DesktopOp::CloseWindow)
                | Action::RunTask(_)
                | Action::TypeText { .. }
                | Action::SendShortcut(_)
                | Action::ClickText(_)
                | Action::FillField { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omasky_intents::{DesktopOp, Intents};

    fn exec(argv: &[&str]) -> Action {
        Action::Exec {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            detach: false,
        }
    }

    // T30
    #[test]
    fn policy_run_task_exige_confirmacao() {
        let ok = Action::RunTask("limpar_cache".into());
        assert_eq!(Policy.check(&ok), Decision::Allow);
        assert!(Policy.requires_confirmation(&ok));
        for bad in ["", "Limpar", "a-b", "a b", "../x", &"a".repeat(41)] {
            let a = Action::RunTask(bad.into());
            assert!(matches!(Policy.check(&a), Decision::Deny(_)), "{bad}");
            assert!(Policy.requires_confirmation(&a), "{bad}");
        }
    }

    #[test]
    fn todo_intent_embutido_esta_na_lista() {
        for intent in Intents::builtin().all() {
            assert_eq!(
                Policy.check(&intent.action),
                Decision::Allow,
                "{}",
                intent.name
            );
        }
    }

    #[test]
    fn comando_desconhecido_e_negado() {
        assert!(matches!(
            Policy.check(&exec(&["rm", "-rf", "/"])),
            Decision::Deny(_)
        ));
        assert!(matches!(
            Policy.check(&exec(&["sh", "-c", "omarchy launch terminal"])),
            Decision::Deny(_)
        ));
        assert!(matches!(Policy.check(&exec(&[])), Decision::Deny(_)));
    }

    #[test]
    fn argumento_extra_ou_diferente_e_negado() {
        assert!(matches!(
            Policy.check(&exec(&["omarchy", "launch", "terminal", "rm"])),
            Decision::Deny(_)
        ));
        assert!(matches!(
            Policy.check(&exec(&["omarchy", "launch"])),
            Decision::Deny(_)
        ));
        assert!(matches!(
            Policy.check(&exec(&["omarchy", "system", "poweroff"])),
            Decision::Deny(_)
        ));
    }

    // T5
    #[test]
    fn todo_intent_de_desktop_embutido_e_permitido() {
        let desktop: Vec<_> = Intents::builtin()
            .all()
            .iter()
            .filter(|i| matches!(i.action, Action::Desktop(_)))
            .map(|i| (i.name.clone(), i.action.clone()))
            .collect();
        assert!(desktop.len() >= 8, "faltam intents de desktop embutidos");
        for (name, action) in desktop {
            assert_eq!(Policy.check(&action), Decision::Allow, "{name}");
            assert_eq!(
                Policy.requires_confirmation(&action),
                action == Action::Desktop(DesktopOp::CloseWindow),
                "{name}"
            );
        }
    }

    #[test]
    fn so_fechar_janela_exige_confirmacao() {
        let exige = |op| Policy.requires_confirmation(&Action::Desktop(op));
        assert!(exige(DesktopOp::CloseWindow));
        for op in [
            DesktopOp::FocusWorkspace(3),
            DesktopOp::MoveWindowToWorkspace(3),
            DesktopOp::ToggleFullscreen,
            DesktopOp::ToggleMaximized,
            DesktopOp::ToggleFloating,
            DesktopOp::NextWorkspace,
            DesktopOp::PreviousWorkspace,
        ] {
            assert!(!exige(op), "{op:?}");
        }
        assert!(!Policy.requires_confirmation(&Action::StopListening));
        assert!(!Policy.requires_confirmation(&exec(&["omarchy", "system", "lock"])));
    }

    #[test]
    fn desktop_valido_e_aceito() {
        for op in [
            DesktopOp::FocusWorkspace(1),
            DesktopOp::FocusWorkspace(10),
            DesktopOp::MoveWindowToWorkspace(5),
            DesktopOp::CloseWindow,
            DesktopOp::ToggleFullscreen,
            DesktopOp::ToggleMaximized,
            DesktopOp::ToggleFloating,
            DesktopOp::NextWorkspace,
            DesktopOp::PreviousWorkspace,
        ] {
            assert_eq!(
                Policy.check(&Action::Desktop(op)),
                Decision::Allow,
                "{op:?}"
            );
        }
    }

    #[test]
    fn workspace_fora_de_1_a_10_e_negado() {
        for op in [
            DesktopOp::FocusWorkspace(0),
            DesktopOp::FocusWorkspace(11),
            DesktopOp::MoveWindowToWorkspace(0),
            DesktopOp::MoveWindowToWorkspace(11),
        ] {
            assert!(
                matches!(Policy.check(&Action::Desktop(op)), Decision::Deny(_)),
                "{op:?}"
            );
        }
    }

    // T7
    #[test]
    fn gtk_launch_so_com_id_valido() {
        for argv in [
            &["gtk-launch", "-x"][..],
            &["sh", "-c", "x"],
            &["omarchy", "system", "reboot"],
            &["gtk-launch", "app;rm"],
            &["gtk-launch", "app", "extra"],
            &["gtk-launch", ""],
            &["gtk-launch", "a b"],
            &["gtk-launch", "a/b"],
            &["gtk-launch", "firefox.desktop"],
        ] {
            assert!(
                matches!(Policy.check(&exec(argv)), Decision::Deny(_)),
                "{argv:?}"
            );
        }
        let longo = "a".repeat(129);
        assert!(matches!(
            Policy.check(&exec(&["gtk-launch", &longo])),
            Decision::Deny(_)
        ));
        assert_eq!(
            Policy.check(&exec(&["gtk-launch", "org.gnome.Nautilus"])),
            Decision::Allow
        );
    }

    #[test]
    fn is_blocked_por_prefixo_de_palavra_sem_caixa() {
        for route in [
            "system reboot",
            "System Reboot",
            "system reboot-now",
            "pkg install x",
            "remove x",
            "update dev",
            "SHUTDOWN",
        ] {
            assert!(is_blocked(route), "{route}");
        }
        for route in ["system lock", "launch terminal", "theme bg next", ""] {
            assert!(!is_blocked(route), "{route}");
        }
    }

    #[test]
    fn rota_bloqueada_na_allowlist_ainda_e_recusada() {
        let lista = ["system reboot", "system lock"];
        assert_eq!(
            user_omarchy_in("system reboot", &lista),
            Err("rota bloqueada".into())
        );
        assert!(user_omarchy_in("system lock", &lista).is_ok());
    }

    #[test]
    fn toda_rota_do_usuario_e_permitida_pela_policy() {
        for route in USER_OMARCHY {
            let mut argv = vec!["omarchy".to_string()];
            argv.extend(route.split(' ').map(String::from));
            let action = Action::Exec {
                argv,
                detach: false,
            };
            assert_eq!(Policy.check(&action), Decision::Allow, "{route}");
        }
    }

    // T8
    #[test]
    fn allowlist_do_usuario_nao_toca_a_lista_de_bloqueio() {
        for route in USER_OMARCHY {
            assert!(
                !route.split(' ').any(|w| USER_OMARCHY_BLOCKED.contains(&w)),
                "{route}"
            );
        }
        for route in USER_OMARCHY {
            assert!(!is_blocked(route), "{route}");
        }
        for route in ["system reboot-now", "pkg-x", "System Reboot"] {
            assert!(user_omarchy(route).is_err(), "{route}");
        }
        for route in [
            "system reboot",
            "system shutdown",
            "system logout",
            "system poweroff",
            "pkg install x",
            "update dev",
            "rota inexistente",
        ] {
            assert!(user_omarchy(route).is_err(), "{route}");
        }
        let (argv, detach) = user_omarchy("system lock").unwrap();
        assert_eq!(argv, ["omarchy", "system", "lock"]);
        assert!(!detach);
        let (_, detach) = user_omarchy("launch terminal").unwrap();
        assert!(detach);
    }

    // T5
    #[test]
    fn policy_set_mode_permitido_sem_confirmacao() {
        use omasky_intents::ModeSwitch;
        for m in [ModeSwitch::Meeting, ModeSwitch::Notes, ModeSwitch::Normal] {
            let a = Action::SetMode(m);
            assert_eq!(Policy.check(&a), Decision::Allow, "{m:?}");
            assert!(!Policy.requires_confirmation(&a), "{m:?}");
        }
    }

    // T5
    #[test]
    fn policy_set_autonomy_permitido_sem_confirmacao() {
        use omasky_intents::AutonomySwitch;
        for m in [
            AutonomySwitch::Confirm,
            AutonomySwitch::DryRun,
            AutonomySwitch::Guide,
        ] {
            let a = Action::SetAutonomy(m);
            assert_eq!(Policy.check(&a), Decision::Allow, "{m:?}");
            assert!(!Policy.requires_confirmation(&a), "{m:?}");
        }
    }

    // T6
    #[test]
    fn ler_tela_e_permitido_sem_confirmacao() {
        use omasky_intents::ScreenTarget;
        for t in [ScreenTarget::Screen, ScreenTarget::ActiveWindow] {
            let a = Action::ReadScreen(t);
            assert_eq!(Policy.check(&a), Decision::Allow);
            assert!(!Policy.requires_confirmation(&a));
        }
        for a in [Action::ReadPage, Action::ReadTmux] {
            assert_eq!(Policy.check(&a), Decision::Allow, "{a:?}");
            assert!(!Policy.requires_confirmation(&a), "{a:?}");
        }
    }

    // T3
    #[test]
    fn policy_ler_workspace_valida_1_a_10() {
        for n in [1u8, 5, 10] {
            let a = Action::ReadWorkspace(n);
            assert_eq!(Policy.check(&a), Decision::Allow, "{n}");
            assert!(!Policy.requires_confirmation(&a), "{n}");
        }
        for n in [0u8, 11, 255] {
            assert!(
                matches!(Policy.check(&Action::ReadWorkspace(n)), Decision::Deny(_)),
                "{n}"
            );
        }
    }

    // T6 (CA3)
    #[test]
    fn policy_web_search_valida_termo_e_escopo() {
        use omasky_intents::SearchScope;
        let check = |scope, query: &str| {
            Policy.check(&Action::WebSearch {
                scope,
                query: query.to_string(),
            })
        };
        for scope in [
            SearchScope::Web,
            SearchScope::News,
            SearchScope::Images,
            SearchScope::Videos,
            SearchScope::DuckDuckGo,
        ] {
            assert_eq!(check(scope, "x"), Decision::Allow, "{scope:?} 1");
            assert_eq!(
                check(scope, &"a".repeat(100)),
                Decision::Allow,
                "{scope:?} 100"
            );
            let action = Action::WebSearch {
                scope,
                query: "x".into(),
            };
            assert!(!Policy.requires_confirmation(&action), "{scope:?}");
        }
        for query in ["", "   "] {
            assert!(
                matches!(check(SearchScope::Web, query), Decision::Deny(_)),
                "{query:?}"
            );
        }
        let longo = format!("SEGREDO_XYZ{}", "a".repeat(90));
        assert_eq!(longo.chars().count(), 101);
        for query in [
            longo.as_str(),
            "SEGREDO_XYZ\u{7}",
            "SEGREDO\u{7}XYZ",
            "SEGREDO_XYZ\t",
            "SEGREDO_XYZ\n",
        ] {
            match check(SearchScope::Web, query) {
                Decision::Deny(msg) => {
                    assert!(!msg.contains("SEGREDO"), "{query:?}: {msg}");
                    assert!(!msg.contains(query) || query.is_empty(), "{query:?}: {msg}");
                }
                Decision::Allow => panic!("deveria negar {query:?}"),
            }
        }
    }
}
