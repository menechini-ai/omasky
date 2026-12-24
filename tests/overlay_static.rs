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

fn bar() -> String {
    fonte("Bar.qml")
}

fn achatado(src: &str) -> String {
    src.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Valor de uma propriedade QML, juntando linhas de continuação mais indentadas.
fn valor_da_propriedade<'a>(src: &'a str, prop: &str) -> &'a str {
    let idx = src.find(prop).unwrap_or_else(|| panic!("{prop} ausente"));
    let linha = src[..idx].rfind('\n').map_or(0, |i| i + 1);
    let indent = src[linha..idx]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .count();
    let inicio = idx + prop.len();
    let mut fim = src.len();
    let mut pos = inicio;
    for segmento in src[inicio..].split_inclusive('\n') {
        if pos == inicio {
            pos += segmento.len();
            continue;
        }
        if segmento.trim().is_empty()
            || segmento
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .count()
                <= indent
        {
            fim = pos;
            break;
        }
        pos += segmento.len();
    }
    &src[inicio..fim]
}

fn corpos_de_objeto(src: &str, nome: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, _) in src.match_indices(nome) {
        let antes = src[..i].chars().last();
        if antes.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
            continue;
        }
        let depois = &src[i + nome.len()..];
        let Some(resto) = depois.trim_start().strip_prefix('{') else {
            continue;
        };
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
        out.push(resto[..fim].to_string());
    }
    out
}

fn contem_cor_hex(src: &str) -> bool {
    let b = src.as_bytes();
    (0..b.len()).any(|i| {
        b[i] == b'#' && i + 7 <= b.len() && b[i + 1..i + 7].iter().all(u8::is_ascii_hexdigit)
    })
}

#[test]
fn t6_bar_usa_process_com_argv_fixo_e_pedido_pela_stdin() {
    let code = sem_comentarios(&bar());
    let flat = achatado(&code);
    assert!(code.contains("Process {"), "Bar.qml precisa de um Process");
    assert!(
        flat.contains("\"bar\", \"request\"]"),
        "argv fixo terminando em \"bar\", \"request\" esperado"
    );
    assert!(
        code.contains("omasky")
            && (code.contains("omaskyBin") || code.contains("OMASKY_OVERLAY_BIN")),
        "o binário do pedido deve ser o omasky"
    );
    assert!(code.contains("stdinEnabled: true"), "stdinEnabled ausente");
    assert!(
        code.contains("write("),
        "o pedido deve ser escrito no stdin"
    );
    for linha in code.lines() {
        if !linha.to_lowercase().contains("command") {
            continue;
        }
        let baixo = linha.to_lowercase();
        for proibido in ["input", "draft", "typed", "text", "message"] {
            assert!(
                !baixo.contains(proibido),
                "texto digitado não pode entrar em command: {linha}"
            );
        }
    }
}

#[test]
fn t13_bar_visivel_e_foco_so_quando_aberta_e_idle_ou_interrupted() {
    let code = sem_comentarios(&bar());
    let visivel = valor_da_propriedade(&code, "visible:");
    assert!(
        visivel.contains("open"),
        "visible deve seguir o estado aberto: {visivel}"
    );
    assert!(
        !visivel.contains("!root.open")
            && !visivel.contains("!state.open")
            && !visivel.contains("!open"),
        "visible não pode estar invertido: {visivel}"
    );
    let foco = valor_da_propriedade(&code, "WlrLayershell.keyboardFocus:");
    assert!(
        foco.contains("BarModel.focus("),
        "keyboardFocus deve usar BarModel.focus: {foco}"
    );
    assert!(
        foco.contains("open"),
        "keyboardFocus deve depender de a barra estar aberta: {foco}"
    );
    assert!(
        foco.contains("WlrKeyboardFocus.None"),
        "keyboardFocus deve ser None quando fechada ou fora de idle/interrupted: {foco}"
    );
    assert!(
        foco.contains("?")
            && (foco.contains("WlrKeyboardFocus.Exclusive")
                || foco.contains("WlrKeyboardFocus.OnDemand")),
        "keyboardFocus precisa focar quando aberta em idle/interrupted: {foco}"
    );
}

#[test]
fn t14_botoes_permitir_cancelar_e_falar_so_por_mouse() {
    let code = sem_comentarios(&bar());
    for rotulo in [".allow", ".cancel", ".speak"] {
        assert!(code.contains(rotulo), "Bar.qml sem controle {rotulo}");
    }
    let areas = corpos_de_objeto(&code, "MouseArea");
    let taps = corpos_de_objeto(&code, "TapHandler");
    assert!(
        !areas.is_empty() || !taps.is_empty(),
        "os botões devem responder por mouse (MouseArea/TapHandler)"
    );
    assert!(
        code.contains("onClicked") || code.contains("onTapped"),
        "controles sem handler de clique"
    );
    assert!(
        !code.contains("Shortcut"),
        "Bar.qml não pode usar Shortcut nos controles"
    );
    for bloco in areas.into_iter().chain(taps) {
        for proibido in ["Keys", "focus: true"] {
            assert!(
                !bloco.contains(proibido),
                "controle de mouse com {proibido}: {bloco}"
            );
        }
    }
}

#[test]
fn t20_bar_sem_cor_literal_e_texto_sempre_plaintext() {
    let code = sem_comentarios(&bar());
    assert!(
        !contem_cor_hex(&code),
        "Bar.qml não pode ter cor #RRGGBB literal; use o tema"
    );
    let corpos = corpos_de_text(&code);
    assert!(!corpos.is_empty(), "Bar.qml não tem nenhum Text");
    for corpo in corpos {
        assert!(
            corpo.contains("textFormat: Text.PlainText"),
            "Bar.qml: Text sem textFormat: Text.PlainText:\n{corpo}"
        );
    }
}

#[test]
fn t21_bar_namespace_shell_e_instalador() {
    let code = sem_comentarios(&bar());
    assert!(
        code.contains("PanelWindow {"),
        "Bar.qml deve ser PanelWindow"
    );
    assert!(
        achatado(&code).contains("WlrLayershell.namespace: \"omasky-bar\""),
        "namespace deve ser exatamente omasky-bar (o daemon sonda esse nome)"
    );
    let shell = sem_comentarios(&fonte("shell.qml"));
    assert!(
        achatado(&shell).contains("Bar {"),
        "shell.qml deve instanciar Bar"
    );

    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("overlay");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_omasky"))
        .args(["overlay", "install", "--yes", "--from"])
        .arg(raiz().join("quickshell/omasky.overlay"))
        .arg("--dest")
        .arg(&dest)
        .env_clear()
        .env("HOME", tmp.path())
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env("XDG_DATA_HOME", tmp.path().join("data"))
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .env("XDG_RUNTIME_DIR", tmp.path().join("run"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "overlay install falhou: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    for nome in ["Bar.qml", "BarModel.js"] {
        assert!(
            dest.join(nome).is_file(),
            "o instalador do overlay não copiou {nome}"
        );
    }
}

#[test]
fn t22_bar_sem_wtype_nem_ydotool_em_qml_js() {
    let _ = bar();
    for (nome, src) in fontes() {
        let baixo = src.to_lowercase();
        for proibido in ["wtype", "ydotool"] {
            assert!(
                !baixo.contains(proibido),
                "{nome}: não pode usar {proibido}"
            );
        }
    }
}

#[test]
fn bar_permitir_so_apos_pending_confirmado() {
    let code = sem_comentarios(&bar());
    for token in [
        "allowEnabled",
        "pendingCheck",
        "pendingAsk",
        "pendingAnswer",
        "pendingCanAllow",
    ] {
        assert!(code.contains(token), "Bar.qml precisa de {token}");
    }
    assert!(
        code.contains("if (!root.allowEnabled) return"),
        "allow() precisa recusar quando allowEnabled for false"
    );
    let areas = corpos_de_objeto(&code, "MouseArea");
    let allow_area = areas
        .iter()
        .find(|b| b.contains("root.allow()"))
        .expect("MouseArea de Permitir ausente");
    assert!(
        allow_area.contains("enabled:") && allow_area.contains("allowEnabled"),
        "MouseArea de Permitir deve depender de allowEnabled: {allow_area}"
    );
    let cancel_area = areas
        .iter()
        .find(|b| b.contains("root.cancel()"))
        .expect("MouseArea de Cancelar ausente");
    assert!(
        !cancel_area.contains("allowEnabled") && !cancel_area.contains("enabled: false"),
        "Cancelar continua sempre habilitado: {cancel_area}"
    );
}

#[test]
fn bar_campos_do_pedido_em_flickable_com_botoes_fora() {
    let code = sem_comentarios(&bar());
    let flicks = corpos_de_objeto(&code, "Flickable");
    let pending_flick = flicks
        .iter()
        .find(|b| b.contains("pendingBody") || b.contains("root.pendingFields"))
        .expect("Flickable com os campos do pedido ausente");
    assert!(
        pending_flick.contains("Math.min("),
        "Flickable dos campos precisa de altura máxima"
    );
    assert!(
        pending_flick.contains("clip: true"),
        "Flickable dos campos precisa clip"
    );
    assert!(
        pending_flick.contains("Repeater"),
        "os campos do pedido devem ficar dentro do Flickable"
    );
    for corpo in &flicks {
        assert!(
            !corpo.contains("root.strings.allow") && !corpo.contains("root.strings.cancel"),
            "os botões Permitir/Cancelar devem ficar fora do Flickable"
        );
    }
    assert!(
        code.contains("root.strings.allow") && code.contains("root.strings.cancel"),
        "os botões Permitir/Cancelar precisam continuar existindo"
    );
}

#[test]
fn bar_pergunta_pending_sempre_aberta_em_confirming() {
    let code = sem_comentarios(&bar());
    assert!(
        !code.contains("if (st.pending && st.daemonState === \"confirming\")"),
        "syncPending não pode depender de já ter o pedido em mãos"
    );
    assert!(
        code.contains("st.daemonState === \"confirming\""),
        "syncPending precisa consultar pending sempre em confirming"
    );
    assert!(
        code.contains("root.askPending()"),
        "syncPending precisa perguntar pending"
    );
}
