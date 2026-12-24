//! `omasky plugin install` como processo, sempre com `--from` e `--dest` em temporário.
//!
//! Política escolhida para symlink na fonte: a instalação é RECUSADA (código 1, nada criado
//! no destino); o link nunca é seguido nem copiado como arquivo.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn source(root: &Path) -> PathBuf {
    let src = root.join("src-plugin");
    std::fs::create_dir_all(src.join("i18n")).unwrap();
    std::fs::create_dir_all(src.join("tests")).unwrap();
    std::fs::write(src.join("manifest.json"), r#"{"id":"omasky.status"}"#).unwrap();
    std::fs::write(src.join("BarWidget.qml"), "Item {}\n").unwrap();
    std::fs::write(src.join("i18n/en.json"), "{}").unwrap();
    std::fs::write(src.join("tests/events.jsonl"), "{}\n").unwrap();
    src
}

/// Roda o binário com stdin fechado (não é terminal).
fn install(args: &[&str], from: &Path, dest: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_omasky"))
        .args(["plugin", "install"])
        .args(args)
        .arg("--from")
        .arg(from)
        .arg("--dest")
        .arg(dest)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// Recusa limpa: código 1 (erro tratado), não pânico (101).
fn assert_refused(out: &Output) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("panicked"), "pânico em vez de recusa: {err}");
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
    assert!(err.contains("erro:"), "stderr: {err}");
}

#[test]
fn destino_livre_com_yes_copia_e_omite_tests() {
    let tmp = tempfile::tempdir().unwrap();
    let src = source(tmp.path());
    let dest = tmp.path().join("plugins/omasky.status");
    let out = install(&["--yes"], &src, &dest);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stderr: {err}");
    assert_eq!(
        std::fs::read_to_string(dest.join("manifest.json")).unwrap(),
        r#"{"id":"omasky.status"}"#
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("BarWidget.qml")).unwrap(),
        "Item {}\n"
    );
    assert!(dest.join("i18n/en.json").is_file());
    assert!(!dest.join("tests").exists(), "tests/ não deve ser copiado");
}

#[test]
fn destino_existente_e_recusado_e_fica_intacto() {
    let tmp = tempfile::tempdir().unwrap();
    let src = source(tmp.path());
    let dest = tmp.path().join("omasky.status");
    std::fs::create_dir_all(&dest).unwrap();
    let old = dest.join("antigo.txt");
    std::fs::write(&old, b"conteudo \x00\xff antigo").unwrap();
    let out = install(&["--yes"], &src, &dest);
    assert_refused(&out);
    assert_eq!(std::fs::read(&old).unwrap(), b"conteudo \x00\xff antigo");
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 1);
}

#[test]
fn sem_yes_e_sem_terminal_e_recusado_e_nada_e_criado() {
    let tmp = tempfile::tempdir().unwrap();
    let src = source(tmp.path());
    let dest = tmp.path().join("plugins/omasky.status");
    let out = install(&[], &src, &dest);
    assert_refused(&out);
    assert!(!dest.exists());
    assert!(!dest.parent().unwrap().exists());
}

#[test]
fn fonte_inexistente_ou_sem_manifest_e_recusada() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("plugins/omasky.status");
    let out = install(&["--yes"], &tmp.path().join("nao-existe"), &dest);
    assert_refused(&out);
    assert!(!dest.exists());

    let vazia = tmp.path().join("vazia");
    std::fs::create_dir_all(&vazia).unwrap();
    std::fs::write(vazia.join("BarWidget.qml"), "Item {}\n").unwrap();
    let out = install(&["--yes"], &vazia, &dest);
    assert_refused(&out);
    assert!(!dest.exists());
}

#[test]
fn symlink_na_fonte_nao_e_seguido() {
    let tmp = tempfile::tempdir().unwrap();
    let src = source(tmp.path());
    let secret = tmp.path().join("segredo.txt");
    std::fs::write(&secret, "SEGREDO").unwrap();
    std::os::unix::fs::symlink(&secret, src.join("link.txt")).unwrap();
    let dest = tmp.path().join("plugins/omasky.status");
    let out = install(&["--yes"], &src, &dest);
    assert_refused(&out);
    // Nada do alvo do link pode ter sido copiado.
    assert!(!dest.join("link.txt").exists());
    assert!(!dest.exists(), "recusa não deixa cópia parcial");
}

#[test]
fn mensagem_final_cita_o_comando_de_habilitar() {
    let tmp = tempfile::tempdir().unwrap();
    let src = source(tmp.path());
    let dest = tmp.path().join("plugins/omasky.status");
    let out = install(&["--yes"], &src, &dest);
    assert!(out.status.success());
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        all.contains("omarchy plugin enable omasky.status"),
        "saída: {all}"
    );
}

#[test]
fn arquivos_copiados_ficam_0644_e_pastas_0755() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let src = source(tmp.path());
    std::fs::set_permissions(
        src.join("BarWidget.qml"),
        std::fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    std::fs::set_permissions(src.join("i18n"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dest = tmp.path().join("out/omasky.status");
    let out = install(&["--yes"], &src, &dest);
    assert!(out.status.success());
    let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(dest.join("BarWidget.qml")), 0o644);
    assert_eq!(mode(dest.join("i18n/en.json")), 0o644);
    assert_eq!(mode(dest.join("i18n")), 0o755);
    assert_eq!(mode(dest), 0o755);
}
