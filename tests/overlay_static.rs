//! T23 a T27 (CA23 a CA27): leitura estática do overlay QML. Detecta padrões, não toda fuga possível.

use std::path::PathBuf;

fn raiz() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// (nome, conteúdo) de cada `*.qml` e `*.js` do overlay.
fn fontes() -> Vec<(String, String)> {
    let dir = raiz().join("quickshell/omasky.overlay");
    let mut out = Vec::new();
    for e in std::fs::read_dir(&dir).expect("pasta do overlay inexistente") {
        let p = e.unwrap().path();
        let nome = p.file_name().unwrap().to_string_lossy().to_string();
        if nome.ends_with(".qml") || nome.ends_with(".js") {
            out.push((nome, std::fs::read_to_string(&p).unwrap()));
        }
    }
    for esperado in ["shell.qml", "Surface.qml", "Orb.qml", "Caption.qml"] {
        assert!(out.iter().any(|(n, _)| n == esperado), "{esperado} ausente");
    }
    out
}

fn fonte(nome: &str) -> String {
    fontes()
        .into_iter()
        .find(|(n, _)| n == nome)
        .unwrap_or_else(|| panic!("{nome} ausente"))
        .1
}

/// Código sem linhas de comentário `//`.
fn sem_comentarios(src: &str) -> String {
    src.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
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
fn todo_text_do_overlay_usa_plaintext() {
    let mut total = 0;
    for (nome, src) in fontes() {
        for corpo in corpos_de_text(&sem_comentarios(&src)) {
            total += 1;
            assert!(
                corpo.contains("textFormat: Text.PlainText"),
                "{nome}: Text sem textFormat: Text.PlainText"
            );
        }
    }
    assert!(total >= 1, "nenhum Text encontrado");
}

#[test]
fn superficie_e_click_through_overlay_sem_foco() {
    let s = sem_comentarios(&fonte("Surface.qml"));
    assert!(s.contains("mask: Region {}"), "mask Region {{}} ausente");
    assert!(s.contains("WlrLayershell.namespace: \"omasky-overlay\""));
    assert!(s.contains("WlrLayershell.layer: WlrLayer.Overlay"));
    assert!(s.contains("WlrLayershell.keyboardFocus: WlrKeyboardFocus.None"));
    assert!(
        s.contains("ExclusionMode.Ignore"),
        "exclusionMode Ignore ausente"
    );
    for proibido in ["MouseArea", "HoverHandler", "TapHandler"] {
        assert!(!s.contains(proibido), "Surface.qml tem {proibido}");
    }
}

#[test]
fn sem_shell_nem_servico_remoto_nem_escrita() {
    for (nome, src) in fontes() {
        let code = sem_comentarios(&src);
        let baixo = src.to_lowercase();
        let marca = concat!("cl", "aude");
        assert!(!baixo.contains(marca), "{nome}: menciona {marca}");
        for proibido in [
            "sh -c",
            "bash -c",
            "Socket",
            "XMLHttpRequest",
            "WebSocket",
            "http://",
            "https://",
            "setText(",
            "writeFile",
            "FileWriter",
            "Qt.openUrlExternally",
            "SKYDIVE_",
            "WebRTC",
            "writeAdapter",
        ] {
            assert!(!code.contains(proibido), "{nome}: contém {proibido}");
        }
        assert!(!code.contains("\"/tmp"), "{nome}: escreve em /tmp");
        // Geometry guarda só números: nada de class/title/pid/address no código.
        for campo in ["class", "title", "pid", "address"] {
            for l in code.lines() {
                let l = l.to_lowercase();
                let achou = l
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(|w| w == campo);
                assert!(!achou, "{nome}: usa '{campo}' em: {l}");
            }
        }
    }
}

#[test]
fn animacao_infinita_so_condicionada_e_sem_timer_repetido() {
    for (nome, src) in fontes() {
        let code = sem_comentarios(&src);
        assert!(
            !code.contains("repeat: true"),
            "{nome}: Timer com repeat: true"
        );
        for (i, _) in code.match_indices("loops: Animation.Infinite") {
            let inicio = code[..i].rfind("Animation {").unwrap_or(0);
            let fim = code[i..].find('}').map_or(code.len(), |k| i + k);
            let bloco = &code[inicio..fim];
            assert!(
                bloco.contains("running: root.animated &&"),
                "{nome}: animação infinita sem condição `running`"
            );
        }
    }
    let orb = sem_comentarios(&fonte("Orb.qml"));
    assert!(orb.contains("loops: Animation.Infinite"));
}

#[test]
fn arquivos_adaptados_tem_cabecalho_e_third_party_tem_a_licenca() {
    for nome in ["Surface.qml", "Geometry.js", "shell.qml"] {
        let primeira = fonte(nome).lines().next().unwrap_or("").to_string();
        for parte in [
            "Adapted from skydive-omarchy",
            "MIT License",
            "Copyright (c) 2026 Ivan Malison",
            "THIRD_PARTY.md",
        ] {
            assert!(primeira.contains(parte), "{nome}: cabeçalho sem {parte}");
        }
    }
    let tp = std::fs::read_to_string(raiz().join("THIRD_PARTY.md")).expect("THIRD_PARTY.md");
    for parte in [
        "MIT License",
        "Copyright (c) 2026 Ivan Malison",
        "Permission is hereby granted, free of charge, to any person obtaining a copy",
        "The above copyright notice and this permission notice shall be included in all",
        "THE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND",
        "SOFTWARE.",
    ] {
        assert!(tp.contains(parte), "THIRD_PARTY.md sem: {parte}");
    }
}
