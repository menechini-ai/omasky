//! Máquina de estados explícita do assistente.

use omasky_intents::ModeSwitch;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Modo de operação do daemon, independente do estado da máquina de voz.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Normal,
    Meeting,
    Notes,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Normal => "normal",
            Mode::Meeting => "meeting",
            Mode::Notes => "notes",
        }
    }
}

impl From<ModeSwitch> for Mode {
    fn from(m: ModeSwitch) -> Self {
        match m {
            ModeSwitch::Normal => Mode::Normal,
            ModeSwitch::Meeting => Mode::Meeting,
            ModeSwitch::Notes => Mode::Notes,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Idle,
    Listening,
    Transcribing,
    Thinking,
    Executing,
    Speaking,
    /// Espera o "sim" do usuário para uma ação perigosa.
    Confirming,
    Interrupted,
    Error,
}

#[derive(Debug, Error)]
#[error("transição inválida: {from:?} -> {to:?}")]
pub struct InvalidTransition {
    pub from: State,
    pub to: State,
}

impl State {
    pub fn can_go(self, to: State) -> bool {
        use State::*;
        match (self, to) {
            // Erro e interrupção valem em qualquer estado ativo; Error também a partir de Idle.
            (Idle, Interrupted) | (Interrupted, Interrupted) => false,
            (_, Interrupted) | (_, Error) => true,
            (Idle, Listening | Thinking | Speaking) => true,
            (Listening, Transcribing) => true,
            (Transcribing, Thinking) => true,
            (Thinking, Executing | Speaking | Idle | Confirming) => true,
            (Executing, Speaking | Idle) => true,
            (Speaking, Idle | Confirming) => true,
            (Confirming, Idle | Executing | Speaking | Listening) => true,
            (Interrupted, Idle | Listening) => true,
            (Error, Idle) => true,
            _ => false,
        }
    }
}

#[derive(Debug)]
pub struct StateMachine {
    state: State,
}

impl Default for StateMachine {
    fn default() -> Self {
        Self { state: State::Idle }
    }
}

impl StateMachine {
    pub fn state(&self) -> State {
        self.state
    }

    pub fn transition(&mut self, to: State) -> Result<(), InvalidTransition> {
        if self.state.can_go(to) {
            self.state = to;
            Ok(())
        } else {
            Err(InvalidTransition {
                from: self.state,
                to,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::State::*;
    use super::*;

    #[test]
    fn fluxo_de_voz_completo() {
        let mut m = StateMachine::default();
        for s in [Listening, Transcribing, Thinking, Executing, Speaking, Idle] {
            m.transition(s).unwrap();
        }
    }

    #[test]
    fn fluxo_de_eco() {
        let mut m = StateMachine::default();
        for s in [Listening, Transcribing, Thinking, Speaking, Idle] {
            m.transition(s).unwrap();
        }
    }

    #[test]
    fn nao_pula_etapas() {
        let mut m = StateMachine::default();
        assert!(m.transition(Transcribing).is_err());
        assert!(m.transition(Executing).is_err());
        m.transition(Listening).unwrap();
        assert!(m.transition(Speaking).is_err());
    }

    #[test]
    fn interrupcao_e_erro_a_qualquer_momento_ativo() {
        for s in [Listening, Transcribing, Thinking, Executing, Speaking] {
            assert!(s.can_go(Interrupted), "{s:?}");
            assert!(s.can_go(Error), "{s:?}");
        }
        assert!(!Idle.can_go(Interrupted));
    }

    #[test]
    fn confirming_so_depois_de_pensar_ou_falar() {
        let mut m = StateMachine::default();
        for s in [Thinking, Speaking, Confirming, Idle] {
            m.transition(s).unwrap();
        }
        assert!(!Idle.can_go(Confirming));
        assert!(Thinking.can_go(Confirming));
        for to in [Idle, Executing, Speaking, Listening] {
            assert!(Confirming.can_go(to), "{to:?}");
        }
        assert!(!Confirming.can_go(Transcribing));
    }

    #[test]
    fn erro_e_interrupcao_voltam_a_idle() {
        assert!(Error.can_go(Idle));
        assert!(Interrupted.can_go(Idle));
        assert!(Interrupted.can_go(Listening));
        assert!(!Error.can_go(Listening));
    }

    #[test]
    fn modo_padrao_normal_e_serializa_em_snake_case() {
        assert_eq!(Mode::default(), Mode::Normal);
        for (m, txt) in [
            (Mode::Normal, "normal"),
            (Mode::Meeting, "meeting"),
            (Mode::Notes, "notes"),
        ] {
            let json = serde_json::to_string(&m).unwrap();
            assert_eq!(json, format!("\"{txt}\""));
            assert_eq!(serde_json::from_str::<Mode>(&json).unwrap(), m);
            assert_eq!(m.as_str(), txt);
        }
    }

    #[test]
    fn mode_vem_do_mode_switch() {
        use omasky_intents::ModeSwitch;
        assert_eq!(Mode::from(ModeSwitch::Meeting), Mode::Meeting);
        assert_eq!(Mode::from(ModeSwitch::Notes), Mode::Notes);
        assert_eq!(Mode::from(ModeSwitch::Normal), Mode::Normal);
    }
}
