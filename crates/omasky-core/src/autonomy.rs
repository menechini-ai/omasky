//! Níveis de autonomia (confirm, dry-run, guide) e frases fixas.
//!
//! Todo texto aqui é fixo: nunca inclui frase dita, título de janela nem argv.

use omasky_intents::{AutonomySwitch, Lang};
use serde::{Deserialize, Serialize};

/// Tamanho máximo do rótulo de um passo planejado (cabe no overlay).
const MAX_LABEL: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Autonomy {
    /// Executa depois de confirmar, como sempre.
    #[default]
    Confirm,
    /// Mostra e fala o que faria, sem executar.
    DryRun,
    /// Como `DryRun`, mas a fala pede que o usuário faça o passo.
    Guide,
}

impl Autonomy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirm => "confirm",
            Self::DryRun => "dry-run",
            Self::Guide => "guide",
        }
    }

    /// Leitura tolerante do `[autonomy] mode`: o que não for reconhecido vale `Confirm`.
    pub fn from_config(text: &str) -> Self {
        match text {
            "dry-run" => Self::DryRun,
            "guide" => Self::Guide,
            _ => Self::Confirm,
        }
    }

    /// Rótulo do passo planejado, até 60 caracteres. `step` é texto fixo do daemon.
    pub fn plan_label(self, step: &str) -> String {
        let prefix = match self {
            Self::Guide => "guia",
            _ => "simulacao",
        };
        format!("{prefix}: {step}")
            .chars()
            .take(MAX_LABEL)
            .collect()
    }

    /// Fala do passo planejado. `step` é texto fixo do daemon.
    pub fn plan_spoken(self, lang: Lang, step: &str) -> String {
        let prefix = match (self, lang) {
            (Self::Guide, Lang::PtBr) => "Faca voce mesmo",
            (Self::Guide, Lang::EnUs) => "Do it yourself",
            (_, Lang::PtBr) => "Simulacao",
            (_, Lang::EnUs) => "Simulation",
        };
        format!("{prefix}: {step}.")
    }
}

impl From<AutonomySwitch> for Autonomy {
    fn from(switch: AutonomySwitch) -> Self {
        match switch {
            AutonomySwitch::Confirm => Self::Confirm,
            AutonomySwitch::DryRun => Self::DryRun,
            AutonomySwitch::Guide => Self::Guide,
        }
    }
}

/// Confirmação falada da troca de modo.
pub fn entered(autonomy: Autonomy, lang: Lang) -> &'static str {
    match (autonomy, lang) {
        (Autonomy::Confirm, Lang::PtBr) => "Modo confirmar ativado.",
        (Autonomy::Confirm, Lang::EnUs) => "Confirm mode on.",
        (Autonomy::DryRun, Lang::PtBr) => "Modo simulacao ativado.",
        (Autonomy::DryRun, Lang::EnUs) => "Dry run mode on.",
        (Autonomy::Guide, Lang::PtBr) => "Modo guia ativado.",
        (Autonomy::Guide, Lang::EnUs) => "Guide mode on.",
    }
}

/// Eco sem runner fora do modo `confirm`: frase fixa, nunca o texto dito (R7).
pub fn echo_blocked(autonomy: Autonomy, lang: Lang) -> &'static str {
    match (autonomy, lang) {
        (Autonomy::Guide, Lang::PtBr) => "Estou em modo guia; diga o passo que quer fazer.",
        (Autonomy::Guide, Lang::EnUs) => "I am in guide mode; tell me the step to do.",
        (_, Lang::PtBr) => "Estou em modo simulacao; nao executei nada.",
        (_, Lang::EnUs) => "I am in simulation mode; I did nothing.",
    }
}

/// Recusa de tarefa fora do modo `confirm`.
pub fn tasks_blocked(lang: Lang) -> &'static str {
    match lang {
        Lang::PtBr => "Erro: tarefas indisponiveis neste modo.",
        Lang::EnUs => "Error: tasks are unavailable in this mode.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omasky_intents::{AutonomySwitch, Lang};

    // T2
    #[test]
    fn from_config_e_tolerante() {
        for ruim in ["turbo", "", "DRY-RUN", "dry_run", " guide"] {
            assert_eq!(Autonomy::from_config(ruim), Autonomy::Confirm, "{ruim:?}");
        }
        assert_eq!(Autonomy::from_config("confirm"), Autonomy::Confirm);
        assert_eq!(Autonomy::from_config("dry-run"), Autonomy::DryRun);
        assert_eq!(Autonomy::from_config("guide"), Autonomy::Guide);
    }

    // T2
    #[test]
    fn as_str_serde_e_from_switch() {
        for (a, s) in [
            (Autonomy::Confirm, "confirm"),
            (Autonomy::DryRun, "dry-run"),
            (Autonomy::Guide, "guide"),
        ] {
            assert_eq!(a.as_str(), s);
            assert_eq!(serde_json::to_string(&a).unwrap(), format!("\"{s}\""));
            assert_eq!(Autonomy::from_config(s), a);
        }
        assert_eq!(Autonomy::from(AutonomySwitch::Confirm), Autonomy::Confirm);
        assert_eq!(Autonomy::from(AutonomySwitch::DryRun), Autonomy::DryRun);
        assert_eq!(Autonomy::from(AutonomySwitch::Guide), Autonomy::Guide);
    }

    // T2
    #[test]
    fn frases_fixas_pt_en() {
        assert_eq!(
            Autonomy::DryRun.plan_label("executando um comando"),
            "simulacao: executando um comando"
        );
        assert_eq!(
            Autonomy::Guide.plan_label("fechando a janela"),
            "guia: fechando a janela"
        );
        assert_eq!(
            Autonomy::DryRun.plan_spoken(Lang::PtBr, "executando um comando"),
            "Simulacao: executando um comando."
        );
        assert_eq!(
            Autonomy::Guide.plan_spoken(Lang::PtBr, "fechando a janela"),
            "Faca voce mesmo: fechando a janela."
        );
        assert_eq!(
            entered(Autonomy::DryRun, Lang::PtBr),
            "Modo simulacao ativado."
        );
        assert!(!entered(Autonomy::Guide, Lang::EnUs).is_empty());
        assert!(tasks_blocked(Lang::PtBr).contains("tarefas indisponiveis neste modo"));
    }

    // T2
    #[test]
    fn rotulo_do_plano_tem_ate_60_caracteres() {
        let longo = "x".repeat(200);
        for a in [Autonomy::DryRun, Autonomy::Guide] {
            assert!(a.plan_label(&longo).chars().count() <= 60);
        }
    }
}
