//! T5 (CA8) e T14: leitura estática dos plugins QML. Detecta padrões, não toda fuga possível.

use std::path::PathBuf;

fn plugins() -> Vec<PathBuf> {
    ["omasky.status", "omasky.settings"]
        .iter()
        .map(|n| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("quickshell").join(n))
        .collect()
}

/// (nome, conteúdo) de cada `*.qml` e do `Model.js`.
fn fontes(dir: &PathBuf) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).expect("diretório do plugin") {
        let p = e.unwrap().path();
        let nome = p.file_name().unwrap().to_string_lossy().to_string();
        if nome.ends_with(".qml") || nome == "Model.js" {
            out.push((nome, std::fs::read_to_string(&p).unwrap()));
        }
    }
    assert!(
        out.iter().any(|(n, _)| n == "BarWidget.qml"),
        "BarWidget.qml ausente em {}",
        dir.display()
    );
    out
}

/// Corpo (entre chaves) de cada objeto `Text { ... }`, ignorando `TextBlock {` etc.
fn corpos_de_text(src: &str) -> Vec<String> {
    let mut corpos = Vec::new();
    for (i, _) in src.match_indices("Text {") {
        let antes = src[..i].chars().last();
        if antes.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
            continue;
        }
        let resto = &src[i + "Text {".len()..];
        let mut nivel = 1;
        let mut fim = resto.len();
        for (j, c) in resto.char_indices() {
            match c {
                '{' => nivel += 1,
                '}' => {
                    nivel -= 1;
                    if nivel == 0 {
                        fim = j;
                        break;
                    }
                }
                _ => {}
            }
        }
        corpos.push(resto[..fim].to_string());
    }
    corpos
}

#[test]
fn todo_text_usa_plaintext() {
    for dir in plugins() {
        let mut total = 0;
        for (nome, src) in fontes(&dir) {
            for corpo in corpos_de_text(&src) {
                total += 1;
                assert!(
                    corpo.contains("textFormat: Text.PlainText"),
                    "{}/{nome}: Text sem textFormat: Text.PlainText:\n{corpo}",
                    dir.display()
                );
            }
        }
        assert!(
            total > 0,
            "nenhum Text encontrado em {}: o widget está vazio?",
            dir.display()
        );
    }
}

#[test]
fn sem_shell_livre_nem_caminhos_do_usuario() {
    for dir in plugins() {
        for (nome, src) in fontes(&dir) {
            for proibido in ["sh -c", "execDetached([\"sh\"", "~/.config", "bindings.lua"] {
                assert!(
                    !src.contains(proibido),
                    "{}/{nome} contém `{proibido}`",
                    dir.display()
                );
            }
        }
    }
}

#[test]
fn manifest_casa_com_o_diretorio() {
    for dir in plugins() {
        let m: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap())
                .unwrap();
        assert_eq!(
            m["id"].as_str().unwrap(),
            dir.file_name().unwrap().to_str().unwrap()
        );
        let kinds = m["kinds"].as_array().expect("kinds");
        assert!(kinds.iter().any(|k| k == "bar-widget"));
        let entry = m["entryPoints"]["barWidget"].as_str().expect("entryPoints");
        assert!(dir.join(entry).is_file(), "entrypoint {entry} ausente");
    }
}

// T14 (CA8): o painel de configurações não guarda chave, não usa shell e pede
// confirmação antes de ativar provider remoto.
#[test]
fn painel_settings_nao_guarda_chave_nem_usa_shell() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("quickshell/omasky.settings");
    let m: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(m["id"], "omasky.settings");
    assert_eq!(m["entryPoints"]["barWidget"], "BarWidget.qml");
    let schema = m["barWidget"]["schema"].as_array().expect("schema");
    assert_eq!(schema[0]["key"], "omaskyBin");
    assert_eq!(schema[0]["defaultValue"], "omasky");
    for (nome, src) in fontes(&dir) {
        for proibido in [
            "localStorage",
            "settings.value",
            "Settings {",
            "api_key\"",
            "secretText",
            "execDetached",
        ] {
            assert!(
                !src.contains(proibido),
                "{nome} contém `{proibido}`: chave não pode ser guardada/executada"
            );
        }
    }
    let model = std::fs::read_to_string(dir.join("Model.js")).unwrap();
    assert!(
        model.contains("[\"settings\", \"set-key\", String(id)]"),
        "set-key deve receber só o id; a chave vai no stdin"
    );
    assert!(
        model.contains("function setArgv(key, value, yes)"),
        "setArgv fixo esperado"
    );
    assert!(
        model.contains("if (yes === true) argv.push(\"--yes\")"),
        "--yes só depois da confirmação"
    );
    let widget = std::fs::read_to_string(dir.join("BarWidget.qml")).unwrap();
    assert!(
        widget.contains("echoMode: TextInput.Password"),
        "campo de chave deve ser mascarado"
    );
}
