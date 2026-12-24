//! `omasky shortcut` como processo, sempre com `OMASKY_BINDINGS` em arquivo temporário.
//!
//! Política para symlink em OMASKY_BINDINGS: segue o link e grava no ALVO apenas se ele for
//! arquivo regular do próprio uid; caso contrário (alvo inexistente, diretório etc.) recusa.
//! O link em si é preservado (a troca atômica ocorre ao lado do alvo).

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const LINE: &str = r#"o.bind("SUPER + SHIFT + V", "Omasky: ouvir/parar", "/x/omasky toggle")"#;

fn file(dir: &Path, body: &str) -> PathBuf {
    let p = dir.join("bindings.lua");
    std::fs::write(&p, body).unwrap();
    p
}

fn sample() -> String {
    format!(
        "-- topo\no.bind(\"SUPER + A\", \"Outro\", \"foo\")\n-- {LINE}\n{LINE}\n\n-- fim sem quebra"
    )
}

fn run(args: &[&str], bindings: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_omasky"))
        .arg("shortcut")
        .args(args)
        .env("OMASKY_BINDINGS", bindings)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn assert_refused(out: &Output) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("panicked"), "pânico em vez de recusa: {err}");
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
    assert!(err.contains("erro:"), "stderr: {err}");
}

fn backups(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("bindings.lua.omasky-bak-"))
        .collect();
    v.sort();
    v
}

fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn show_imprime_as_teclas() {
    let tmp = tempfile::tempdir().unwrap();
    let f = file(tmp.path(), &sample());
    let out = run(&["show"], &f);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "SUPER + SHIFT + V"
    );
}

#[test]
fn set_troca_so_a_linha_cria_backup_e_preserva_modo() {
    let tmp = tempfile::tempdir().unwrap();
    let original = sample();
    let f = file(tmp.path(), &original);
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o640)).unwrap();
    let out = run(&["set", "SUPER + ALT + V", "--yes"], &f);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stderr: {err}");
    let expected = original.replacen(
        &format!("\n{LINE}\n"),
        &format!(
            "\n{}\n",
            LINE.replace("SUPER + SHIFT + V", "SUPER + ALT + V")
        ),
        1,
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), expected);
    let b = backups(tmp.path());
    assert_eq!(b.len(), 1, "{b:?}");
    let suffix = b[0].trim_start_matches("bindings.lua.omasky-bak-");
    assert_eq!(suffix.len(), 14);
    assert!(suffix.bytes().all(|c| c.is_ascii_digit()), "{suffix}");
    assert_eq!(
        std::fs::read_to_string(tmp.path().join(&b[0])).unwrap(),
        original
    );
    let mode = std::fs::metadata(&f).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("discover shortcuts"), "{stdout}");
    let show = run(&["show"], &f);
    assert_eq!(
        String::from_utf8_lossy(&show.stdout).trim(),
        "SUPER + ALT + V"
    );
}

#[test]
fn backup_existente_nao_e_sobrescrito() {
    let tmp = tempfile::tempdir().unwrap();
    let f = file(tmp.path(), &sample());
    for _ in 0..2 {
        let out = run(&["set", "SUPER + ALT + V", "--yes"], &f);
        assert!(out.status.success());
        let out = run(&["set", "SUPER + SHIFT + V", "--yes"], &f);
        assert!(out.status.success());
    }
    let b = backups(tmp.path());
    assert_eq!(b.len(), 4, "{b:?}");
}

#[test]
fn teclas_invalidas_sao_recusadas_sem_tocar() {
    let tmp = tempfile::tempdir().unwrap();
    let original = sample();
    let f = file(tmp.path(), &original);
    for bad in [
        "x\"; rm -rf ~",
        "SUPER + \"V\"",
        "SUPER +\nV",
        "",
        "SUPER+V",
        " SUPER + V",
        "SUPER + ",
        "SUPER + V\n",
    ] {
        let out = run(&["set", bad, "--yes"], &f);
        assert_refused(&out);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), original, "{bad:?}");
    }
    assert_eq!(entries(tmp.path()), 1, "nada além do arquivo original");
}

#[test]
fn zero_ou_duas_linhas_dao_erro_sem_alterar() {
    let tmp = tempfile::tempdir().unwrap();
    for body in [
        "o.bind(\"SUPER + A\", \"Outro\", \"foo\")\n".to_string(),
        format!("{LINE}\n{LINE}\n"),
    ] {
        let f = file(tmp.path(), &body);
        assert_refused(&run(&["set", "SUPER + ALT + V", "--yes"], &f));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), body);
        assert_refused(&run(&["show"], &f));
    }
    assert_eq!(entries(tmp.path()), 1);
}

#[test]
fn linha_comentada_nao_conta() {
    let tmp = tempfile::tempdir().unwrap();
    let body = format!("-- {LINE}\n--{LINE}\n");
    let f = file(tmp.path(), &body);
    assert_refused(&run(&["set", "SUPER + ALT + V", "--yes"], &f));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), body);
}

#[test]
fn sem_yes_e_sem_terminal_recusa() {
    let tmp = tempfile::tempdir().unwrap();
    let original = sample();
    let f = file(tmp.path(), &original);
    let out = run(&["set", "SUPER + ALT + V"], &f);
    assert_refused(&out);
    assert!(String::from_utf8_lossy(&out.stderr).contains("--yes"));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), original);
    assert_eq!(entries(tmp.path()), 1);
}

#[test]
fn arquivo_inexistente_e_erro_sem_criar_nada() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("bindings.lua");
    assert_refused(&run(&["set", "SUPER + ALT + V", "--yes"], &f));
    assert_refused(&run(&["show"], &f));
    assert_eq!(entries(tmp.path()), 0);
}

#[test]
fn symlink_para_arquivo_regular_grava_no_alvo_e_mantem_o_link() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let target = file(&real, &sample());
    let link = tmp.path().join("link.lua");
    symlink(&target, &link).unwrap();
    let out = run(&["set", "SUPER + ALT + V", "--yes"], &link);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    assert!(
        std::fs::read_to_string(&target)
            .unwrap()
            .contains("\"SUPER + ALT + V\"")
    );
}

#[test]
fn symlink_para_alvo_inexistente_ou_diretorio_recusa() {
    let tmp = tempfile::tempdir().unwrap();
    let link = tmp.path().join("link.lua");
    symlink(tmp.path().join("nao-existe"), &link).unwrap();
    assert_refused(&run(&["set", "SUPER + ALT + V", "--yes"], &link));
    let link2 = tmp.path().join("link2.lua");
    symlink(tmp.path(), &link2).unwrap();
    assert_refused(&run(&["set", "SUPER + ALT + V", "--yes"], &link2));
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
}

fn set_yes(body: &str, keys: &str) -> (Output, String) {
    let tmp = tempfile::tempdir().unwrap();
    let f = file(tmp.path(), body);
    let out = run(&["set", keys, "--yes"], &f);
    (out, std::fs::read_to_string(&f).unwrap())
}

#[test]
fn set_troca_so_o_trecho_entre_aspas_mesmo_com_teclas_curtas() {
    for old in ["o", "bind", "b"] {
        let line = format!(r#"o.bind("{old}", "Omasky: ouvir/parar", ".../omasky toggle")"#);
        let body = format!("-- topo\n{line}\n-- fim\n");
        let (out, got) = set_yes(&body, "SUPER + ALT + V");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let want = "-- topo\no.bind(\"SUPER + ALT + V\", \"Omasky: ouvir/parar\", \".../omasky toggle\")\n-- fim\n";
        assert_eq!(got, want, "teclas antigas {old:?}");
    }
}

#[test]
fn set_recusa_teclas_antigas_vazias_sem_alterar() {
    let body = "o.bind(\"\", \"Omasky: ouvir/parar\", \"x\")\n";
    let (out, got) = set_yes(body, "SUPER + V");
    assert_refused(&out);
    assert_eq!(got, body);
}

#[test]
fn show_e_set_nao_imprimem_caracteres_de_controle() {
    let tmp = tempfile::tempdir().unwrap();
    let body = "o.bind(\"SUPER + \x1b[31mV\", \"Omasky: ouvir/parar\", \"/x/omasky toggle\")\n";
    let f = file(tmp.path(), body);
    let show = run(&["show"], &f);
    let stdout = String::from_utf8_lossy(&show.stdout);
    assert!(show.status.success(), "{stdout}");
    assert!(!stdout.contains('\x1b'), "controle no show: {stdout:?}");
    assert!(stdout.contains('?'), "{stdout:?}");

    let set = run(&["set", "SUPER + ALT + V", "--yes"], &f);
    let stdout = String::from_utf8_lossy(&set.stdout);
    assert!(
        set.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&set.stderr)
    );
    assert!(!stdout.contains('\x1b'), "controle no set: {stdout:?}");
    let now = std::fs::read_to_string(&f).unwrap();
    assert!(now.contains("SUPER + ALT + V"), "{now}");
}

#[cfg(unix)]
#[test]
fn show_e_set_recusam_fifo_e_arquivo_grande_sem_travar() {
    let tmp = tempfile::tempdir().unwrap();
    let fifo = tmp.path().join("fifo.lua");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    assert_refused(&run(&["show"], &fifo));
    assert_refused(&run(&["set", "SUPER + V", "--yes"], &fifo));

    let big = tmp.path().join("big.lua");
    std::fs::write(&big, vec![b'a'; 1024 * 1024 + 1]).unwrap();
    assert_refused(&run(&["show"], &big));
    assert_refused(&run(&["set", "SUPER + V", "--yes"], &big));
    assert_eq!(entries(tmp.path()), 2, "nada deve ser criado");
}

// ---- modo hold (segurar para falar) ----

const HELPER_OK: &str = "local o = {}\nfunction o.bind(keys) end\nfunction o.bind_hold(keys, a, b, c, d, options)\nend\n";
const HOLD_LINE: &str = r#"o.bind_hold("SUPER + SHIFT + V", "Omasky: ouvir (segurar)", "/x/omasky listen", "Omasky: parar (soltar)", "/x/omasky release")"#;

fn helpers(dir: &Path, body: &str) -> PathBuf {
    let p = dir.join("helpers.lua");
    std::fs::write(&p, body).unwrap();
    p
}

fn run_h(args: &[&str], bindings: &Path, helpers: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_omasky"))
        .arg("shortcut")
        .args(args)
        .env("OMASKY_BINDINGS", bindings)
        .env("OMASKY_OMARCHY_HELPERS", helpers)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn hold_sample() -> String {
    sample().replacen(&format!("\n{LINE}\n"), &format!("\n{HOLD_LINE}\n"), 1)
}

#[test]
fn set_hold_troca_a_linha_para_bind_hold_com_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("w");
    std::fs::create_dir(&work).unwrap();
    let original = sample();
    let f = file(&work, &original);
    let h = helpers(tmp.path(), HELPER_OK);
    let out = run_h(&["set", "SUPER + ALT + V", "--hold", "--yes"], &f, &h);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stderr: {err}");
    let new_line = HOLD_LINE.replace("SUPER + SHIFT + V", "SUPER + ALT + V");
    let expected = original.replacen(&format!("\n{LINE}\n"), &format!("\n{new_line}\n"), 1);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), expected);
    let b = backups(&work);
    assert_eq!(b.len(), 1, "{b:?}");
    assert_eq!(std::fs::read_to_string(work.join(&b[0])).unwrap(), original);
}

#[test]
fn show_informa_o_modo_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let f = file(tmp.path(), &hold_sample());
    let out = run(&["show"], &f);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "SUPER + SHIFT + V (segurar)"
    );
    let f = file(tmp.path(), &sample());
    let out = run(&["show"], &f);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "SUPER + SHIFT + V"
    );
}

#[test]
fn set_sem_flag_mantem_o_modo_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let original = hold_sample();
    let f = file(tmp.path(), &original);
    let out = run(&["set", "SUPER + ALT + V", "--yes"], &f);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let new_line = HOLD_LINE.replace("SUPER + SHIFT + V", "SUPER + ALT + V");
    let expected = original.replacen(HOLD_LINE, &new_line, 1);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), expected);
}

#[test]
fn set_toggle_volta_ao_bind_simples() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("w");
    std::fs::create_dir(&work).unwrap();
    let original = hold_sample();
    let f = file(&work, &original);
    let out = run(&["set", "SUPER + SHIFT + V", "--toggle", "--yes"], &f);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), sample());
    let b = backups(&work);
    assert_eq!(b.len(), 1, "{b:?}");
    assert_eq!(std::fs::read_to_string(work.join(&b[0])).unwrap(), original);
}

#[test]
fn hold_recusa_sem_o_helper_bind_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("w");
    std::fs::create_dir(&work).unwrap();
    let original = sample();
    let f = file(&work, &original);
    let sem = helpers(tmp.path(), "local o = {}\nfunction o.bind(keys) end\n");
    assert_refused(&run_h(
        &["set", "SUPER + ALT + V", "--hold", "--yes"],
        &f,
        &sem,
    ));
    let ausente = tmp.path().join("nao-existe.lua");
    assert_refused(&run_h(
        &["set", "SUPER + ALT + V", "--hold", "--yes"],
        &f,
        &ausente,
    ));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), original);
    assert_eq!(entries(&work), 1, "sem backup");
}

#[test]
fn hold_recusa_executavel_fora_do_padrao() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("w");
    std::fs::create_dir(&work).unwrap();
    let h = helpers(tmp.path(), HELPER_OK);
    for exe in [
        "/x/o masky",
        "/x/o\\\"masky",
        "/x/o;rm",
        "relativo/omasky",
        "/x/o$(id)",
    ] {
        let body =
            format!("o.bind(\"SUPER + SHIFT + V\", \"Omasky: ouvir/parar\", \"{exe} toggle\")\n");
        let f = file(&work, &body);
        assert_refused(&run_h(
            &["set", "SUPER + ALT + V", "--hold", "--yes"],
            &f,
            &h,
        ));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), body, "{exe:?}");
        assert_eq!(entries(&work), 1, "{exe:?}");
    }
}

#[test]
fn hold_e_toggle_juntos_sao_recusados() {
    let tmp = tempfile::tempdir().unwrap();
    let original = sample();
    let f = file(tmp.path(), &original);
    let out = run(
        &["set", "SUPER + ALT + V", "--hold", "--toggle", "--yes"],
        &f,
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {err}");
    assert!(err.contains("cannot be used with"), "{err}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), original);
    assert_eq!(entries(tmp.path()), 1);
}
