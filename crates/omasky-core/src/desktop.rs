//! Conversão entre intents, ferramentas de agente e comandos do Hyprland.
//!
//! Os enums são duplicados de propósito (`DesktopOp`, `HyprCmd`); aqui a ponte é um `match` exaustivo.

use omasky_hands::hypr::{Cycle, Direction, HyprCmd, Workspace};
use omasky_intents::{DesktopOp, Lang};
use omasky_policy::registry::Risk;
use serde_json::Value;

/// Intent local para comando do Hyprland.
pub fn op_to_cmd(op: &DesktopOp) -> HyprCmd {
    match op {
        DesktopOp::FocusWorkspace(n) => HyprCmd::FocusWorkspace(clamp(*n)),
        DesktopOp::MoveWindowToWorkspace(n) => HyprCmd::MoveWindowToWorkspace(clamp(*n)),
        DesktopOp::CloseWindow => HyprCmd::CloseActiveWindow,
        DesktopOp::ToggleFullscreen => HyprCmd::ToggleFullscreen,
        DesktopOp::ToggleMaximized => HyprCmd::ToggleMaximized,
        DesktopOp::ToggleFloating => HyprCmd::ToggleFloating,
        DesktopOp::NextWorkspace => HyprCmd::SwitchWorkspace(Cycle::Next),
        DesktopOp::PreviousWorkspace => HyprCmd::SwitchWorkspace(Cycle::Previous),
    }
}

/// O parser de intents já limita a 1..=10; se algo vier fora, cai no limite mais próximo.
fn clamp(n: u8) -> Workspace {
    Workspace::new(n.clamp(1, 10)).unwrap_or_else(|_| unreachable!("valor limitado a 1..=10"))
}

/// Ferramenta de ação do agente para comando. Valida de novo os argumentos (não confia no
/// schema): recusa argumento extra, tipo errado, workspace fora de 1 a 10 e ferramenta desconhecida.
pub fn cmd_from_tool(name: &str, args: &Value) -> Result<HyprCmd, String> {
    let obj = args
        .as_object()
        .ok_or_else(|| "argumentos devem ser um objeto".to_string())?;
    let allowed: &[&str] = match name {
        "focus_workspace" | "move_window_to_workspace" => &["workspace"],
        "switch_workspace" | "focus_direction" => &["direction"],
        "toggle_fullscreen" => &["mode"],
        "toggle_floating" | "close_active_window" => &[],
        _ => return Err(format!("ferramenta de ação desconhecida: {name}")),
    };
    // A chave vem do modelo: não é repetida na mensagem.
    if obj.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err("argumento inesperado".to_string());
    }
    let text = |key: &str| -> Result<&str, String> {
        obj.get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("falta '{key}' (texto)"))
    };
    let workspace = || -> Result<Workspace, String> {
        let n = obj
            .get("workspace")
            .and_then(Value::as_u64)
            .and_then(|n| u8::try_from(n).ok())
            .ok_or_else(|| "workspace deve ser um inteiro de 1 a 10".to_string())?;
        Workspace::new(n).map_err(|e| e.to_string())
    };
    match name {
        "focus_workspace" => workspace().map(HyprCmd::FocusWorkspace),
        "move_window_to_workspace" => workspace().map(HyprCmd::MoveWindowToWorkspace),
        "switch_workspace" => match text("direction")? {
            "next" => Ok(HyprCmd::SwitchWorkspace(Cycle::Next)),
            "prev" => Ok(HyprCmd::SwitchWorkspace(Cycle::Previous)),
            _ => Err("direction deve ser next ou prev".into()),
        },
        "focus_direction" => match text("direction")? {
            "l" => Ok(HyprCmd::FocusDirection(Direction::Left)),
            "r" => Ok(HyprCmd::FocusDirection(Direction::Right)),
            "u" => Ok(HyprCmd::FocusDirection(Direction::Up)),
            "d" => Ok(HyprCmd::FocusDirection(Direction::Down)),
            _ => Err("direction deve ser l, r, u ou d".into()),
        },
        "toggle_fullscreen" => match obj.get("mode") {
            None => Ok(HyprCmd::ToggleFullscreen),
            Some(_) => match text("mode")? {
                "fullscreen" => Ok(HyprCmd::ToggleFullscreen),
                "maximized" => Ok(HyprCmd::ToggleMaximized),
                _ => Err("mode deve ser fullscreen ou maximized".into()),
            },
        },
        "toggle_floating" => Ok(HyprCmd::ToggleFloating),
        _ => Ok(HyprCmd::CloseActiveWindow),
    }
}

/// Frase fixa de sucesso ao abrir uma pesquisa na web.
pub fn search_opened(lang: Lang) -> &'static str {
    match lang {
        Lang::PtBr => "Abrindo a pesquisa.",
        Lang::EnUs => "Opening the search.",
    }
}

/// Frase fixa de falha ao abrir uma pesquisa na web (nunca repete o termo nem o erro).
pub fn search_failed(lang: Lang) -> &'static str {
    match lang {
        Lang::PtBr => "Não consegui abrir a pesquisa.",
        Lang::EnUs => "I couldn't open the search.",
    }
}

/// Frase fixa de falha ao abrir uma URL (nunca repete o endereço nem o erro).
pub fn open_url_failed(lang: Lang) -> &'static str {
    match lang {
        Lang::PtBr => "Não consegui abrir o site.",
        Lang::EnUs => "I couldn't open the site.",
    }
}

/// Frase fixa quando uma ação do agente falhou e nada foi anunciado.
pub fn action_failed(lang: Lang) -> &'static str {
    match lang {
        Lang::PtBr => "Não consegui executar a ação.",
        Lang::EnUs => "I couldn't run the action.",
    }
}

/// Pergunta fixa de confirmação; `from_agent` deixa claro que o pedido não foi do usuário.
pub fn confirmation_question(lang: Lang, from_agent: bool) -> &'static str {
    match (lang, from_agent) {
        (Lang::PtBr, false) => "Fechar a janela ativa? Diga sim ou não.",
        (Lang::PtBr, true) => "O agente pediu: fechar a janela ativa? Diga sim ou não.",
        (Lang::EnUs, false) => "Close the active window? Say yes or no.",
        (Lang::EnUs, true) => "The agent asked to close the active window. Say yes or no.",
    }
}

/// Frase fixa de anúncio, sem argumentos nem texto do modelo. Aceita o nome da ferramenta
/// ou da intent (`close_window`, `next_workspace` etc.).
pub fn announce(tool_or_op: &str, lang: Lang) -> String {
    let (pt, en) = match tool_or_op {
        "focus_workspace" => ("Mudando de workspace.", "Switching workspace."),
        "move_window_to_workspace" => ("Janela movida de workspace.", "Window moved."),
        "switch_workspace" | "next_workspace" | "previous_workspace" => {
            ("Mudando de workspace.", "Switching workspace.")
        }
        "focus_direction" => ("Mudando o foco.", "Focus changed."),
        "toggle_fullscreen" => ("Tela cheia alternada.", "Fullscreen toggled."),
        "toggle_maximized" => ("Maximização alternada.", "Maximize toggled."),
        "toggle_floating" => ("Modo flutuante alternado.", "Floating toggled."),
        "close_active_window" | "close_window" => ("Fechando a janela.", "Closing the window."),
        "web_search" => ("Abrindo a pesquisa.", "Opening the search."),
        "open_url" => ("Abrindo o site.", "Opening the site."),
        _ => ("Feito.", "Done."),
    };
    match lang {
        Lang::PtBr => pt,
        Lang::EnUs => en,
    }
    .to_string()
}

/// Única decisão de "exige o sim do usuário", usada para intents e para agentes.
pub fn needs_confirmation(cmd: &HyprCmd) -> bool {
    risk_of(cmd) == Risk::Dangerous
}

/// Risco do comando, o mesmo que o registro declara para a ferramenta correspondente.
pub fn risk_of(cmd: &HyprCmd) -> Risk {
    match cmd {
        HyprCmd::CloseActiveWindow => Risk::Dangerous,
        HyprCmd::FocusWorkspace(_)
        | HyprCmd::MoveWindowToWorkspace(_)
        | HyprCmd::SwitchWorkspace(_)
        | HyprCmd::FocusDirection(_)
        | HyprCmd::FocusWindow(_)
        | HyprCmd::ToggleFullscreen
        | HyprCmd::ToggleMaximized
        | HyprCmd::ToggleFloating => Risk::Write,
    }
}

#[cfg(test)]
mod tests {
    use omasky_policy::registry::Registry;
    use serde_json::json;

    use super::*;

    fn ws(n: u8) -> Workspace {
        Workspace::new(n).unwrap()
    }

    #[test]
    fn converte_as_ferramentas() {
        let casos = [
            (
                "focus_workspace",
                json!({"workspace": 3}),
                HyprCmd::FocusWorkspace(ws(3)),
            ),
            (
                "move_window_to_workspace",
                json!({"workspace": 10}),
                HyprCmd::MoveWindowToWorkspace(ws(10)),
            ),
            (
                "switch_workspace",
                json!({"direction": "next"}),
                HyprCmd::SwitchWorkspace(Cycle::Next),
            ),
            (
                "switch_workspace",
                json!({"direction": "prev"}),
                HyprCmd::SwitchWorkspace(Cycle::Previous),
            ),
            (
                "focus_direction",
                json!({"direction": "l"}),
                HyprCmd::FocusDirection(Direction::Left),
            ),
            ("toggle_fullscreen", json!({}), HyprCmd::ToggleFullscreen),
            (
                "toggle_fullscreen",
                json!({"mode": "maximized"}),
                HyprCmd::ToggleMaximized,
            ),
            ("toggle_floating", json!({}), HyprCmd::ToggleFloating),
            ("close_active_window", json!({}), HyprCmd::CloseActiveWindow),
        ];
        for (name, args, esperado) in casos {
            assert_eq!(cmd_from_tool(name, &args), Ok(esperado), "{name} {args}");
        }
    }

    #[test]
    fn recusa_invalidos() {
        assert!(cmd_from_tool("focus_workspace", &json!({"workspace": 11})).is_err());
        assert!(cmd_from_tool("focus_workspace", &json!({"workspace": 0})).is_err());
        assert!(cmd_from_tool("focus_workspace", &json!({"workspace": "3"})).is_err());
        assert!(cmd_from_tool("focus_workspace", &json!({"workspace": 3, "x": 1})).is_err());
        assert!(cmd_from_tool("close_active_window", &json!({"x": 1})).is_err());
        assert!(cmd_from_tool("get_themes", &json!({})).is_err());
        assert!(cmd_from_tool("rm_rf", &json!({})).is_err());
    }

    #[test]
    fn op_to_cmd_cobre_todas_as_ops() {
        assert_eq!(
            op_to_cmd(&DesktopOp::FocusWorkspace(3)),
            HyprCmd::FocusWorkspace(ws(3))
        );
        assert_eq!(
            op_to_cmd(&DesktopOp::CloseWindow),
            HyprCmd::CloseActiveWindow
        );
        assert_eq!(
            op_to_cmd(&DesktopOp::ToggleMaximized),
            HyprCmd::ToggleMaximized
        );
        assert_eq!(
            op_to_cmd(&DesktopOp::NextWorkspace),
            HyprCmd::SwitchWorkspace(Cycle::Next)
        );
        assert_eq!(
            op_to_cmd(&DesktopOp::PreviousWorkspace),
            HyprCmd::SwitchWorkspace(Cycle::Previous)
        );
    }

    #[test]
    fn anuncio_e_fixo_e_nao_vaza_argumentos() {
        for lang in [Lang::PtBr, Lang::EnUs] {
            let a = announce("focus_workspace", lang);
            assert!(
                !a.is_empty() && !a.chars().any(|c| c.is_ascii_digit()),
                "{a}"
            );
        }
    }

    const TOOLS_E_OPS: [&str; 15] = [
        "focus_workspace",
        "move_window_to_workspace",
        "switch_workspace",
        "focus_direction",
        "toggle_fullscreen",
        "toggle_maximized",
        "toggle_floating",
        "close_active_window",
        "close_window",
        "next_workspace",
        "previous_workspace",
        "desconhecida",
        "",
        "get_themes",
        "delegate_agent",
    ];

    #[test]
    fn anuncios_sao_fixos_sem_digitos_nos_dois_idiomas() {
        for name in TOOLS_E_OPS {
            for lang in [Lang::PtBr, Lang::EnUs] {
                let a = announce(name, lang);
                assert!(
                    !a.is_empty() && !a.chars().any(|c| c.is_ascii_digit()),
                    "{name}: {a}"
                );
            }
        }
    }

    #[test]
    fn mensagem_de_argumento_extra_nao_repete_a_chave_do_modelo() {
        let chave = "k".repeat(200);
        let err = cmd_from_tool("toggle_floating", &json!({ chave.clone(): 1 })).unwrap_err();
        assert!(!err.contains("kkk"), "{err}");
    }

    #[test]
    fn pergunta_do_agente_e_diferente_da_do_usuario() {
        for lang in [Lang::PtBr, Lang::EnUs] {
            assert_ne!(
                confirmation_question(lang, true),
                confirmation_question(lang, false)
            );
        }
        assert_eq!(
            confirmation_question(Lang::PtBr, true),
            "O agente pediu: fechar a janela ativa? Diga sim ou não."
        );
    }

    /// Registro, política e `risk_of` precisam concordar para toda operação.
    #[test]
    fn politica_e_risk_of_concordam_para_toda_op() {
        let policy = omasky_policy::Policy;
        let ops = [
            DesktopOp::FocusWorkspace(3),
            DesktopOp::MoveWindowToWorkspace(3),
            DesktopOp::CloseWindow,
            DesktopOp::ToggleFullscreen,
            DesktopOp::ToggleMaximized,
            DesktopOp::ToggleFloating,
            DesktopOp::NextWorkspace,
            DesktopOp::PreviousWorkspace,
        ];
        // Um `match` sem curinga força este teste a crescer junto com `DesktopOp`.
        for op in &ops {
            match op {
                DesktopOp::FocusWorkspace(_)
                | DesktopOp::MoveWindowToWorkspace(_)
                | DesktopOp::CloseWindow
                | DesktopOp::ToggleFullscreen
                | DesktopOp::ToggleMaximized
                | DesktopOp::ToggleFloating
                | DesktopOp::NextWorkspace
                | DesktopOp::PreviousWorkspace => {}
            }
            let cmd = op_to_cmd(op);
            let dangerous = risk_of(&cmd) == Risk::Dangerous;
            assert_eq!(needs_confirmation(&cmd), dangerous, "{op:?}");
            assert_eq!(
                policy.requires_confirmation(&omasky_intents::Action::Desktop(*op)),
                dangerous,
                "{op:?}"
            );
        }
    }

    #[test]
    fn risco_do_registro_bate_com_risk_of_para_as_7_ferramentas() {
        let reg = Registry::builtin();
        let tools = [
            ("focus_workspace", json!({"workspace": 1})),
            ("move_window_to_workspace", json!({"workspace": 1})),
            ("switch_workspace", json!({"direction": "next"})),
            ("focus_direction", json!({"direction": "r"})),
            ("toggle_fullscreen", json!({})),
            ("toggle_floating", json!({})),
            ("close_active_window", json!({})),
        ];
        for (name, args) in tools {
            let cmd = cmd_from_tool(name, &args).unwrap();
            let spec = reg.get(name).unwrap();
            assert_eq!(spec.risk, risk_of(&cmd), "{name}");
        }
    }
}
