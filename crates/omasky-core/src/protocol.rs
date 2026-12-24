//! Protocolo do socket: uma mensagem JSON por linha.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::autonomy::Autonomy;
use crate::state::{Mode, State};

/// Tamanho máximo de uma linha de pedido.
pub const MAX_LINE: usize = 64 * 1024;
/// Tamanho máximo de texto aceito em `say` e `send`.
pub const MAX_TEXT: usize = 2000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Status,
    /// Começa a gravar.
    Listen,
    /// Para de gravar e processa o que foi dito.
    Stop,
    Toggle,
    /// Aborta a operação atual (gravação, fala ou execução).
    Cancel,
    /// Fala o texto em voz alta.
    Say {
        text: String,
    },
    /// Trata o texto como se tivesse sido ouvido.
    Send {
        text: String,
    },
    /// Recebe eventos de estado até a conexão fechar.
    Events,
    /// Responde ao pedido de confirmação pendente (`id` ausente vale para o atual).
    Confirm {
        accept: bool,
        id: Option<u64>,
    },
    /// Roda uma tarefa do `tasks.toml` em segundo plano (ação explícita, sem voz de confirmação).
    TaskRun {
        id: String,
        #[serde(default)]
        params: BTreeMap<String, String>,
        /// O CLI só envia `true` depois do "s" no terminal ou do `--yes`; só vale para `network = true`.
        #[serde(default)]
        confirmed_network: bool,
        /// Valor de `network` que o CLI mostrou ao usuário; se o daemon tem outro, recusa.
        #[serde(default)]
        expect_network: bool,
    },
    /// Resume o último resultado de cada tarefa (texto fixo, sem conteúdo do log).
    TaskStatus,
    /// Cancela uma tarefa (`id`) ou todas as que estão rodando (sem `id`).
    TaskCancel {
        #[serde(default)]
        id: Option<String>,
    },
    /// Troca o modo do daemon (normal, reunião ou notas).
    SetMode {
        mode: Mode,
    },
    /// Informa o modo atual.
    GetMode,
    /// Informa o nível de autonomia (confirm, dry-run, guide).
    GetAutonomy,
    /// Liga ou desliga o overlay na tela (exige `[overlay] enabled = true`).
    SetOverlay {
        on: bool,
    },
    /// Informa se o overlay está ligado.
    GetOverlay,
    /// Abre, fecha ou alterna a barra (`open` ausente alterna).
    Bar {
        #[serde(default)]
        open: Option<bool>,
    },
    /// Trata o texto digitado na barra como se tivesse sido dito.
    BarSend {
        text: String,
    },
    /// Detalhe do pedido de confirmação pendente (só vai a quem pediu).
    Pending,
    /// Reconstrói o daemon em processo com os TOMLs atuais (só em `Idle` e modo normal).
    Reload,
    /// Encerra o daemon.
    Quit,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Ok {
        state: State,
        message: Option<String>,
    },
    Pending {
        id: u64,
        name: String,
        fields: Vec<PendingField>,
        ttl_secs: u64,
    },
    Error {
        message: String,
    },
}

/// Campo do pedido pendente (`key` e `value`) devolvido só pela resposta `pending`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingField {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    State {
        state: State,
    },
    Heard {
        text: String,
    },
    Intent {
        name: String,
    },
    Reply {
        text: String,
    },
    /// Aviso de privacidade: qual provider e modelo vão receber o texto, e se é remoto.
    Provider {
        agent: String,
        provider: String,
        model: String,
        remote: bool,
    },
    /// Auditoria de uma ferramenta chamada por um agente (sem argumentos nem resultado).
    Tool {
        agent: String,
        name: String,
        ok: bool,
    },
    /// Pedido de confirmação de uma ação perigosa (sem argumentos nem título de janela).
    ConfirmRequest {
        id: u64,
        name: String,
        ttl_secs: u64,
    },
    /// Auditoria de uma ação do desktop (`status`: executed, failed, denied, cancelled, expired, planned).
    Action {
        source: String,
        name: String,
        risk: String,
        status: String,
    },
    /// O modo mudou (ou é o modo atual, logo após o estado inicial).
    Mode {
        mode: Mode,
    },
    /// O nível de autonomia mudou (ou é o atual, no início do stream fora de `confirm`).
    Autonomy {
        mode: Autonomy,
    },
    /// Passo atual (rótulo fixo, sem frase, argv nem texto lido). `sensitive`: a resposta
    /// deste turno pode derivar de tela, OCR ou tarefa.
    Step {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<StepTarget>,
        #[serde(default)]
        sensitive: bool,
    },
    /// O overlay foi ligado ou desligado (ou é o estado atual, no início do stream).
    Overlay {
        on: bool,
    },
    /// A barra abriu ou fechou (`hidden` só no fechamento temporário durante uma ação/captura).
    Bar {
        open: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        hidden: bool,
    },
    Error {
        message: String,
    },
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Alvo de um passo: só números, nunca título nem classe de janela.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepTarget {
    Workspace { id: u8 },
    ActiveWindow,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::Autonomy;

    #[test]
    fn pedido_ida_e_volta() {
        let r = Request::Say {
            text: "olá".into()
        };
        let s = serde_json::to_string(&r).unwrap();
        assert_eq!(s, r#"{"cmd":"say","text":"olá"}"#);
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), r);
    }

    #[test]
    fn comando_desconhecido_e_recusado() {
        assert!(serde_json::from_str::<Request>(r#"{"cmd":"rm"}"#).is_err());
    }

    #[test]
    fn confirm_ida_e_volta() {
        let r = Request::Confirm {
            accept: true,
            id: Some(7),
        };
        let s = serde_json::to_string(&r).unwrap();
        assert_eq!(s, r#"{"cmd":"confirm","accept":true,"id":7}"#);
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), r);
        let sem_id: Request = serde_json::from_str(r#"{"cmd":"confirm","accept":false}"#).unwrap();
        assert_eq!(
            sem_id,
            Request::Confirm {
                accept: false,
                id: None
            }
        );
    }

    #[test]
    fn pedidos_de_tarefa_ida_e_volta() {
        let r = Request::TaskRun {
            id: "backup".into(),
            params: BTreeMap::from([("dir".to_string(), "docs".to_string())]),
            confirmed_network: false,
            expect_network: false,
        };
        let s = serde_json::to_string(&r).unwrap();
        assert_eq!(
            s,
            r#"{"cmd":"task_run","id":"backup","params":{"dir":"docs"},"confirmed_network":false,"expect_network":false}"#
        );
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), r);
        let sem_params: Request = serde_json::from_str(r#"{"cmd":"task_run","id":"x"}"#).unwrap();
        assert_eq!(
            sem_params,
            Request::TaskRun {
                id: "x".into(),
                params: BTreeMap::new(),
                confirmed_network: false,
                expect_network: false
            }
        );
        assert_eq!(
            serde_json::to_string(&Request::TaskStatus).unwrap(),
            r#"{"cmd":"task_status"}"#
        );
        let c: Request = serde_json::from_str(r#"{"cmd":"task_cancel"}"#).unwrap();
        assert_eq!(c, Request::TaskCancel { id: None });
    }

    fn keys(e: &Event) -> Vec<String> {
        let v = serde_json::to_value(e).unwrap();
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    }

    #[test]
    fn eventos_de_confirmacao_tem_so_as_chaves_definidas() {
        let c = Event::ConfirmRequest {
            id: 1,
            name: "close_active_window".into(),
            ttl_secs: 10,
        };
        assert_eq!(keys(&c), ["id", "name", "ttl_secs", "type"]);
        assert_eq!(serde_json::to_value(&c).unwrap()["type"], "confirm_request");
        let a = Event::Action {
            source: "desktop".into(),
            name: "focus_workspace".into(),
            risk: "write".into(),
            status: "executed".into(),
        };
        assert_eq!(keys(&a), ["name", "risk", "source", "status", "type"]);
        assert_eq!(serde_json::to_value(&a).unwrap()["type"], "action");
        for e in [c, a] {
            let s = serde_json::to_string(&e).unwrap();
            assert_eq!(serde_json::from_str::<Event>(&s).unwrap(), e);
        }
    }

    #[test]
    fn pedidos_e_evento_de_modo_ida_e_volta() {
        let set = Request::SetMode { mode: Mode::Notes };
        let s = serde_json::to_string(&set).unwrap();
        assert_eq!(s, r#"{"cmd":"set_mode","mode":"notes"}"#);
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), set);
        let get = Request::GetMode;
        let s = serde_json::to_string(&get).unwrap();
        assert_eq!(s, r#"{"cmd":"get_mode"}"#);
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), get);
        let e = Event::Mode {
            mode: Mode::Meeting,
        };
        let s = serde_json::to_string(&e).unwrap();
        assert_eq!(s, r#"{"type":"mode","mode":"meeting"}"#);
        assert_eq!(serde_json::from_str::<Event>(&s).unwrap(), e);
    }

    #[test]
    fn evento_de_modo_tem_so_as_chaves_mode_e_type() {
        let e = Event::Mode { mode: Mode::Normal };
        assert_eq!(keys(&e), ["mode", "type"]);
    }

    // T6
    #[test]
    fn pedidos_e_evento_de_autonomia_ida_e_volta() {
        let get = Request::GetAutonomy;
        let s = serde_json::to_string(&get).unwrap();
        assert_eq!(s, r#"{"cmd":"get_autonomy"}"#);
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), get);
        let e = Event::Autonomy {
            mode: Autonomy::DryRun,
        };
        let s = serde_json::to_string(&e).unwrap();
        assert_eq!(s, r#"{"type":"autonomy","mode":"dry-run"}"#);
        assert_eq!(serde_json::from_str::<Event>(&s).unwrap(), e);
    }

    // T6
    #[test]
    fn evento_de_autonomia_tem_so_as_chaves_mode_e_type() {
        let e = Event::Autonomy {
            mode: Autonomy::Confirm,
        };
        assert_eq!(keys(&e), ["mode", "type"]);
    }

    // T2
    #[test]
    fn pedidos_e_eventos_de_overlay_ida_e_volta() {
        let set = Request::SetOverlay { on: true };
        let s = serde_json::to_string(&set).unwrap();
        assert_eq!(s, r#"{"cmd":"set_overlay","on":true}"#);
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), set);
        let s = serde_json::to_string(&Request::GetOverlay).unwrap();
        assert_eq!(s, r#"{"cmd":"get_overlay"}"#);
        assert_eq!(
            serde_json::from_str::<Request>(&s).unwrap(),
            Request::GetOverlay
        );
        let ws = Event::Step {
            label: "mudando para o workspace 3".into(),
            target: Some(StepTarget::Workspace { id: 3 }),
            sensitive: false,
        };
        let s = serde_json::to_string(&ws).unwrap();
        assert_eq!(
            s,
            r#"{"type":"step","label":"mudando para o workspace 3","target":{"kind":"workspace","id":3},"sensitive":false}"#
        );
        assert_eq!(serde_json::from_str::<Event>(&s).unwrap(), ws);
        let win = Event::Step {
            label: "fechando a janela".into(),
            target: Some(StepTarget::ActiveWindow),
            sensitive: false,
        };
        let s = serde_json::to_string(&win).unwrap();
        assert_eq!(
            s,
            r#"{"type":"step","label":"fechando a janela","target":{"kind":"active_window"},"sensitive":false}"#
        );
        assert_eq!(serde_json::from_str::<Event>(&s).unwrap(), win);
        let sem: Event = serde_json::from_str(r#"{"type":"step","label":"lendo a tela"}"#).unwrap();
        assert_eq!(
            sem,
            Event::Step {
                label: "lendo a tela".into(),
                target: None,
                sensitive: false
            }
        );
        let o = Event::Overlay { on: true };
        let s = serde_json::to_string(&o).unwrap();
        assert_eq!(s, r#"{"type":"overlay","on":true}"#);
        assert_eq!(serde_json::from_str::<Event>(&s).unwrap(), o);
    }

    // T3
    #[test]
    fn step_e_overlay_tem_so_as_chaves_do_contrato() {
        let sem = Event::Step {
            label: "lendo a tela".into(),
            target: None,
            sensitive: true,
        };
        assert_eq!(keys(&sem), ["label", "sensitive", "type"]);
        let com = Event::Step {
            label: "fechando a janela".into(),
            target: Some(StepTarget::ActiveWindow),
            sensitive: false,
        };
        assert_eq!(keys(&com), ["label", "sensitive", "target", "type"]);
        assert_eq!(keys(&Event::Overlay { on: false }), ["on", "type"]);
    }
}
