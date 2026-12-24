//! Passo atual do Omasky: rótulo FIXO (tabela fechada pt/en) para o overlay.
//!
//! O rótulo nunca carrega frase, argv, título, classe nem texto lido; a única parte dinâmica
//! é o número do workspace (1 a 10).

use omasky_intents::{DesktopOp, Lang};

use crate::protocol::StepTarget;

const GENERIC_TOOL: (&str, &str) = ("usando uma ferramenta", "using a tool");

/// Nomes de ferramenta conhecidos de agentes (lista fechada); o resto vira rótulo genérico.
const READ_TOOLS: [&str; 9] = [
    "get_windows",
    "get_workspaces",
    "get_monitors",
    "get_themes",
    "get_plugins",
    "get_shortcuts",
    "get_applications",
    "get_omarchy_commands",
    "get_command_details",
];
const ACTION_TOOLS: [&str; 8] = [
    "focus_workspace",
    "move_window_to_workspace",
    "close_active_window",
    "toggle_fullscreen",
    "toggle_maximized",
    "toggle_floating",
    "next_workspace",
    "previous_workspace",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    FocusWorkspace(u8),
    MoveWindow(u8),
    CloseWindow,
    Fullscreen,
    Maximized,
    Floating,
    NextWorkspace,
    PreviousWorkspace,
    Command,
    ReadScreen,
    AnalyzeWorkspace(u8),
    AnalyzeWindow,
    ListFolder,
    ReadTmux,
    ReadPage,
    TmuxSend,
    TypeText,
    Shortcut,
    ClickText,
    FillField,
    Task,
    WebSearch,
    OpenUrl,
    ToolRead,
    ToolAction,
    ToolOther,
}

/// Passo atual; só expõe rótulo fixo, alvo numérico e se a resposta pode ser sensível.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step(Kind);

/// Workspace válido (1 a 10); fora disso não vira alvo nem aparece no rótulo.
fn valid(n: u8) -> Option<u8> {
    (1..=10).contains(&n).then_some(n)
}

impl Step {
    pub fn desktop(op: &DesktopOp) -> Step {
        Step(match *op {
            DesktopOp::FocusWorkspace(n) => Kind::FocusWorkspace(n),
            DesktopOp::MoveWindowToWorkspace(n) => Kind::MoveWindow(n),
            DesktopOp::CloseWindow => Kind::CloseWindow,
            DesktopOp::ToggleFullscreen => Kind::Fullscreen,
            DesktopOp::ToggleMaximized => Kind::Maximized,
            DesktopOp::ToggleFloating => Kind::Floating,
            DesktopOp::NextWorkspace => Kind::NextWorkspace,
            DesktopOp::PreviousWorkspace => Kind::PreviousWorkspace,
        })
    }

    pub fn command() -> Step {
        Step(Kind::Command)
    }

    pub fn read_screen() -> Step {
        Step(Kind::ReadScreen)
    }

    pub fn analyze_workspace(n: u8) -> Step {
        Step(Kind::AnalyzeWorkspace(n))
    }

    pub fn analyze_window() -> Step {
        Step(Kind::AnalyzeWindow)
    }

    pub fn list_folder() -> Step {
        Step(Kind::ListFolder)
    }

    pub fn read_tmux() -> Step {
        Step(Kind::ReadTmux)
    }

    pub fn read_page() -> Step {
        Step(Kind::ReadPage)
    }

    pub fn tmux_send() -> Step {
        Step(Kind::TmuxSend)
    }

    pub fn type_text() -> Step {
        Step(Kind::TypeText)
    }

    pub fn send_shortcut() -> Step {
        Step(Kind::Shortcut)
    }

    pub fn click_text() -> Step {
        Step(Kind::ClickText)
    }

    pub fn fill_field() -> Step {
        Step(Kind::FillField)
    }

    pub fn task() -> Step {
        Step(Kind::Task)
    }

    pub fn web_search() -> Step {
        Step(Kind::WebSearch)
    }

    pub fn open_url() -> Step {
        Step(Kind::OpenUrl)
    }

    /// O nome só escolhe uma linha da tabela; nunca aparece no rótulo.
    pub fn tool(name: &str) -> Step {
        Step(match name {
            "read_tmux" => Kind::ReadTmux,
            "read_page_text" => Kind::ReadPage,
            "tmux_send" => Kind::TmuxSend,
            "type_text" => Kind::TypeText,
            "send_shortcut" => Kind::Shortcut,
            "click_text" => Kind::ClickText,
            "fill_field" => Kind::FillField,
            "open_url" => Kind::OpenUrl,
            _ if READ_TOOLS.contains(&name) => Kind::ToolRead,
            _ if ACTION_TOOLS.contains(&name) => Kind::ToolAction,
            _ => Kind::ToolOther,
        })
    }

    pub fn label(&self, lang: Lang) -> String {
        let (pt, en) = match self.0 {
            Kind::FocusWorkspace(n) | Kind::AnalyzeWorkspace(n) | Kind::MoveWindow(n)
                if valid(n).is_some() =>
            {
                return self.numbered(lang, n);
            }
            Kind::FocusWorkspace(_) | Kind::NextWorkspace | Kind::PreviousWorkspace => {
                ("mudando de workspace", "switching workspace")
            }
            Kind::MoveWindow(_) => ("movendo a janela", "moving the window"),
            Kind::AnalyzeWorkspace(_) => ("lendo o workspace", "reading the workspace"),
            Kind::AnalyzeWindow => ("lendo a janela", "reading the window"),
            Kind::ListFolder => ("listando uma pasta", "listing a folder"),
            Kind::ReadTmux => ("lendo o tmux", "reading tmux"),
            Kind::ReadPage => ("lendo a página", "reading the page"),
            Kind::TmuxSend => ("enviando ao tmux", "sending to tmux"),
            Kind::TypeText => ("digitando texto", "typing text"),
            Kind::Shortcut => ("enviando um atalho", "sending a shortcut"),
            Kind::ClickText => ("clicando na tela", "clicking the screen"),
            Kind::FillField => ("preenchendo um campo", "filling a field"),
            Kind::CloseWindow => ("fechando a janela", "closing the window"),
            Kind::Fullscreen => ("alternando tela cheia", "toggling fullscreen"),
            Kind::Maximized => ("alternando maximizada", "toggling maximize"),
            Kind::Floating => ("alternando flutuante", "toggling floating"),
            Kind::Command => ("executando um comando", "running a command"),
            Kind::ReadScreen => ("lendo a tela", "reading the screen"),
            Kind::Task => ("rodando uma tarefa", "running a task"),
            Kind::WebSearch => ("pesquisando na web", "searching the web"),
            Kind::OpenUrl => ("abrindo o site", "opening the site"),
            Kind::ToolRead => ("consultando o desktop", "checking the desktop"),
            Kind::ToolAction => ("executando uma ação", "running an action"),
            Kind::ToolOther => GENERIC_TOOL,
        };
        match lang {
            Lang::PtBr => pt,
            Lang::EnUs => en,
        }
        .to_string()
    }

    fn numbered(&self, lang: Lang, n: u8) -> String {
        match (self.0, lang) {
            (Kind::FocusWorkspace(_), Lang::PtBr) => format!("mudando para o workspace {n}"),
            (Kind::FocusWorkspace(_), Lang::EnUs) => format!("switching to workspace {n}"),
            (Kind::MoveWindow(_), Lang::PtBr) => format!("movendo a janela para o {n}"),
            (Kind::MoveWindow(_), Lang::EnUs) => format!("moving the window to {n}"),
            (_, Lang::PtBr) => format!("lendo o workspace {n}"),
            (_, Lang::EnUs) => format!("reading workspace {n}"),
        }
    }

    pub fn target(&self) -> Option<StepTarget> {
        match self.0 {
            Kind::FocusWorkspace(n) | Kind::MoveWindow(n) | Kind::AnalyzeWorkspace(n) => {
                valid(n).map(|id| StepTarget::Workspace { id })
            }
            Kind::CloseWindow | Kind::Fullscreen | Kind::Maximized | Kind::Floating => {
                Some(StepTarget::ActiveWindow)
            }
            _ => None,
        }
    }

    /// A resposta deste turno pode derivar de tela, OCR, tarefa ou leitura do desktop
    /// (títulos e classes de janela).
    pub fn sensitive(&self) -> bool {
        matches!(
            self.0,
            Kind::ReadScreen
                | Kind::AnalyzeWorkspace(_)
                | Kind::AnalyzeWindow
                | Kind::ListFolder
                | Kind::ReadTmux
                | Kind::ReadPage
                | Kind::TmuxSend
                | Kind::TypeText
                | Kind::Shortcut
                | Kind::ClickText
                | Kind::FillField
                | Kind::Task
                | Kind::ToolRead
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::StepTarget;
    use omasky_intents::{DesktopOp, Lang};

    const OPS: [DesktopOp; 8] = [
        DesktopOp::FocusWorkspace(3),
        DesktopOp::MoveWindowToWorkspace(10),
        DesktopOp::CloseWindow,
        DesktopOp::ToggleFullscreen,
        DesktopOp::ToggleMaximized,
        DesktopOp::ToggleFloating,
        DesktopOp::NextWorkspace,
        DesktopOp::PreviousWorkspace,
    ];

    fn todos() -> Vec<Step> {
        let mut v: Vec<Step> = OPS.iter().map(Step::desktop).collect();
        v.extend([
            Step::command(),
            Step::read_screen(),
            Step::analyze_workspace(1),
            Step::analyze_workspace(10),
            Step::task(),
            Step::tool("get_windows"),
            Step::tool("close_active_window"),
            Step::tool("qualquer_coisa"),
        ]);
        v
    }

    // T4
    #[test]
    fn rotulos_de_passo_sao_fixos_curtos_e_sem_controle() {
        for step in todos() {
            for lang in [Lang::PtBr, Lang::EnUs] {
                let l = step.label(lang);
                let n = l.chars().count();
                assert!((1..=48).contains(&n), "{l:?}");
                assert!(!l.chars().any(|c| c.is_control()), "{l:?}");
                assert!(!l.contains(['{', '}']), "{l:?}");
            }
        }
        assert_eq!(
            Step::desktop(&DesktopOp::FocusWorkspace(3)).label(Lang::PtBr),
            "mudando para o workspace 3"
        );
        assert_eq!(Step::read_screen().label(Lang::PtBr), "lendo a tela");
        assert_eq!(Step::command().label(Lang::PtBr), "executando um comando");
    }

    // T5
    #[test]
    fn passo_de_desktop_tem_o_alvo_certo() {
        assert_eq!(
            Step::desktop(&DesktopOp::FocusWorkspace(3)).target(),
            Some(StepTarget::Workspace { id: 3 })
        );
        assert_eq!(
            Step::desktop(&DesktopOp::MoveWindowToWorkspace(10)).target(),
            Some(StepTarget::Workspace { id: 10 })
        );
        for op in [
            DesktopOp::CloseWindow,
            DesktopOp::ToggleFullscreen,
            DesktopOp::ToggleMaximized,
            DesktopOp::ToggleFloating,
        ] {
            assert_eq!(Step::desktop(&op).target(), Some(StepTarget::ActiveWindow));
        }
        assert_eq!(Step::desktop(&DesktopOp::NextWorkspace).target(), None);
        assert_eq!(Step::desktop(&DesktopOp::PreviousWorkspace).target(), None);
        // Fora de 1 a 10 não vira alvo.
        assert_eq!(Step::desktop(&DesktopOp::FocusWorkspace(0)).target(), None);
        assert_eq!(Step::desktop(&DesktopOp::FocusWorkspace(11)).target(), None);
    }

    // T6
    #[test]
    fn passo_de_leitura_e_tarefa_e_sensivel() {
        assert!(Step::read_screen().sensitive());
        assert!(Step::task().sensitive());
        assert!(Step::analyze_workspace(2).sensitive());
        assert_eq!(
            Step::analyze_workspace(2).target(),
            Some(StepTarget::Workspace { id: 2 })
        );
        assert_eq!(Step::task().target(), None);
        assert_eq!(Step::read_screen().target(), None);
        assert!(!Step::desktop(&DesktopOp::FocusWorkspace(1)).sensitive());
        assert!(!Step::command().sensitive());
    }

    #[test]
    fn leitura_do_desktop_por_ferramenta_e_sensivel() {
        for nome in READ_TOOLS {
            assert!(Step::tool(nome).sensitive(), "{nome}");
        }
        assert!(!Step::tool("focus_workspace").sensitive());
        assert!(!Step::tool("qualquer_coisa").sensitive());
    }

    // T7
    #[test]
    fn ferramenta_ou_intent_desconhecida_vira_rotulo_generico() {
        let nome = "segredo_xyz";
        let s = Step::tool(nome);
        assert_eq!(s.label(Lang::PtBr), "usando uma ferramenta");
        assert_eq!(s.label(Lang::EnUs), "using a tool");
        assert!(!s.label(Lang::PtBr).contains(nome));
        assert_eq!(s.target(), None);
        assert!(!s.sensitive());
        let conhecida = Step::tool("get_windows");
        assert!(!conhecida.label(Lang::PtBr).contains("get_windows"));
    }

    // T9 (CA5)
    #[test]
    fn passo_de_pesquisa_na_web_tem_rotulo_fixo_sem_alvo_e_nao_sensivel() {
        let step = Step::web_search();
        assert_eq!(step.label(Lang::PtBr), "pesquisando na web");
        assert_eq!(step.label(Lang::EnUs), "searching the web");
        for lang in [Lang::PtBr, Lang::EnUs] {
            let l = step.label(lang);
            let n = l.chars().count();
            assert!((1..=48).contains(&n), "{l:?}");
            assert!(!l.chars().any(|c| c.is_control()), "{l:?}");
        }
        assert_eq!(step.target(), None);
        assert!(!step.sensitive());
    }

    #[test]
    fn passo_de_abrir_site_tem_rotulo_fixo_sem_alvo_e_nao_sensivel() {
        let step = Step::open_url();
        assert_eq!(step.label(Lang::PtBr), "abrindo o site");
        assert_eq!(step.label(Lang::EnUs), "opening the site");
        assert_eq!(Step::tool("open_url"), step);
        assert_eq!(step.target(), None);
        assert!(!step.sensitive());
        for lang in [Lang::PtBr, Lang::EnUs] {
            let l = step.label(lang);
            let n = l.chars().count();
            assert!((1..=48).contains(&n), "{l:?}");
            assert!(!l.chars().any(|c| c.is_control()), "{l:?}");
        }
    }

    // T14 (CA9)
    #[test]
    fn passo_de_analisar_janela_e_sensivel_com_rotulo_fixo_sem_alvo() {
        let step = Step::analyze_window();
        assert!(step.sensitive());
        assert_eq!(step.target(), None);
        for lang in [Lang::PtBr, Lang::EnUs] {
            let l = step.label(lang);
            let n = l.chars().count();
            assert!((1..=48).contains(&n), "{l:?}");
            assert!(!l.chars().any(|c| c.is_control()), "{l:?}");
            for classe in ["firefox", "foot", "kitty", "code", "navegador", "terminal"] {
                assert!(!l.to_lowercase().contains(classe), "{l:?}");
            }
        }
    }

    // T2/T9 (B): passos de tmux e seleção; o de envio também é sensível.
    #[test]
    fn passos_de_tmux_e_pagina_sao_fixos_sensiveis_e_sem_alvo() {
        for (step, pt, en) in [
            (Step::read_tmux(), "lendo o tmux", "reading tmux"),
            (Step::read_page(), "lendo a página", "reading the page"),
            (Step::tmux_send(), "enviando ao tmux", "sending to tmux"),
        ] {
            assert!(step.sensitive());
            assert_eq!(step.target(), None);
            assert_eq!(step.label(Lang::PtBr), pt);
            assert_eq!(step.label(Lang::EnUs), en);
            for lang in [Lang::PtBr, Lang::EnUs] {
                let l = step.label(lang);
                let n = l.chars().count();
                assert!((1..=48).contains(&n), "{l:?}");
                assert!(!l.chars().any(|c| c.is_control()), "{l:?}");
            }
        }
        for (name, kind_step) in [
            ("read_tmux", Step::read_tmux()),
            ("read_page_text", Step::read_page()),
            ("tmux_send", Step::tmux_send()),
            ("type_text", Step::type_text()),
            ("send_shortcut", Step::send_shortcut()),
            ("click_text", Step::click_text()),
            ("fill_field", Step::fill_field()),
        ] {
            assert_eq!(Step::tool(name), kind_step, "{name}");
            assert!(Step::tool(name).sensitive(), "{name}");
        }
    }

    // T14 (CA9), parte de pasta
    #[test]
    fn passo_de_listar_pasta_e_sensivel_com_rotulo_fixo_sem_alvo() {
        let step = Step::list_folder();
        assert!(step.sensitive());
        assert_eq!(step.target(), None);
        for lang in [Lang::PtBr, Lang::EnUs] {
            let l = step.label(lang);
            let n = l.chars().count();
            assert!((1..=48).contains(&n), "{l:?}");
            assert!(!l.chars().any(|c| c.is_control()), "{l:?}");
            for nome in ["downloads", "documentos", "desktop", "imagens", "pictures"] {
                assert!(!l.to_lowercase().contains(nome), "{l:?}");
            }
        }
    }
}
    #[test]
    fn passos_do_grupo_a_sao_fixos_sensiveis_e_sem_alvo() {
        for (step, pt, en) in [
            (Step::type_text(), "digitando texto", "typing text"),
            (Step::send_shortcut(), "enviando um atalho", "sending a shortcut"),
            (Step::click_text(), "clicando na tela", "clicking the screen"),
            (Step::fill_field(), "preenchendo um campo", "filling a field"),
        ] {
            assert!(step.sensitive());
            assert_eq!(step.target(), None);
            assert_eq!(step.label(Lang::PtBr), pt);
            assert_eq!(step.label(Lang::EnUs), en);
            for lang in [Lang::PtBr, Lang::EnUs] {
                let l = step.label(lang);
                let n = l.chars().count();
                assert!((1..=48).contains(&n), "{l:?}");
                assert!(!l.chars().any(|c| c.is_control()), "{l:?}");
            }
        }
    }

