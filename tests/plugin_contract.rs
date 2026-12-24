//! T1 (CA1): o fixture de eventos do plugin precisa casar com o protocolo real do daemon.

use std::collections::BTreeSet;
use std::path::PathBuf;

use omasky_core::protocol::Event;

fn plugin_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("quickshell/omasky.status")
}

#[test]
fn fixture_cobre_todas_as_variantes_e_estados() {
    let texto = std::fs::read_to_string(plugin_dir().join("tests/events.jsonl")).expect("fixture");
    let mut variantes = BTreeSet::new();
    let mut estados = BTreeSet::new();
    let mut invalidas = 0;
    for linha in texto.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Event>(linha) {
            Ok(ev) => {
                let v = serde_json::to_value(&ev).unwrap();
                variantes.insert(v["type"].as_str().unwrap().to_string());
                if let Some(s) = v.get("state").and_then(|s| s.as_str()) {
                    estados.insert(s.to_string());
                }
                if let Event::Heard { text } | Event::Reply { text } = &ev {
                    assert!(text.chars().count() > 600, "texto longo esperado");
                }
                if let Event::ConfirmRequest { id, .. } = ev {
                    assert_eq!(id, 7);
                }
            }
            Err(_) => invalidas += 1,
        }
    }
    assert_eq!(invalidas, 0, "linhas inválidas no fixture");
    let esperadas = [
        "state",
        "heard",
        "intent",
        "reply",
        "provider",
        "tool",
        "confirm_request",
        "action",
        "error",
    ];
    assert_eq!(variantes, esperadas.iter().map(|s| s.to_string()).collect());
    let est = [
        "idle",
        "listening",
        "transcribing",
        "thinking",
        "executing",
        "speaking",
        "confirming",
        "interrupted",
        "error",
    ];
    assert_eq!(estados, est.iter().map(|s| s.to_string()).collect());
}

#[test]
fn manifest_tem_o_id_do_plugin() {
    let texto = std::fs::read_to_string(plugin_dir().join("manifest.json"))
        .expect("manifest.json ausente (criado na tarefa 3)");
    let m: serde_json::Value = serde_json::from_str(&texto).expect("manifest inválido");
    assert_eq!(m["id"], "omasky.status");
}
