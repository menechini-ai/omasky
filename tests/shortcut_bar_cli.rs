//! `omasky shortcut bar on|off` como processo, sempre com `OMASKY_BINDINGS` em tempdir.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const LINE: &str = r#"o.bind("SUPER + SHIFT + V", "Omasky: ouvir/parar", "/x/omasky toggle")"#;
const BEGIN_PREFIX: &str = "-- omasky:bar begin";
const END: &str = "-- omasky:bar end";
const ESC_BLOCK: &str = "-- omasky:esc-stop begin (gerenciado pelo omasky; remova com: omasky shortcut esc off)\ndo end\n-- omasky:esc-stop end\n";

fn sample() -> String {
    format!("-- topo\no.bind(\"SUPER + A\", \"Outro\", \"foo\")\n{ESC_BLOCK}{LINE}\n-- fim\n")
}

fn file(dir: &Path, body: &str) -> PathBuf {
    let p = dir.join("bindings.lua");
    std::fs::write(&p, body).unwrap();
    p
}

fn run(args: &[&str], bindings: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_omasky"))
        .args(["shortcut", "bar"])
        .args(args)
        .env("OMASKY_BINDINGS", bindings)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn assert_ok(out: &Output) {
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn assert_refused(out: &Output) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("panicked"), "pânico em vez de recusa: {err}");
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
    assert!(err.contains("erro:"), "stderr: {err}");
}

fn backups(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("bindings.lua.omasky-bak-")
        })
        .collect();
    v.sort();
    v
}

fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

/// Texto entre os marcadores `-- omasky:bar begin` e `-- omasky:bar end`, sem os marcadores.
fn bar_block(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let begin = lines
        .iter()
        .position(|l| l.trim_start().starts_with(BEGIN_PREFIX))?;
    let end = lines.iter().position(|l| l.trim() == END)?;
    assert!(begin < end, "marcadores fora de ordem");
    Some(lines[begin + 1..end].join("\n"))
}

#[test]
fn bar_on_acrescenta_o_bloco_com_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let original = sample();
    let f = file(tmp.path(), &original);
    assert_ok(&run(&["on", "SUPER + ALT + B", "--yes"], &f));
    let now = std::fs::read_to_string(&f).unwrap();
    assert!(now.starts_with(&original), "o restante foi alterado:\n{now}");
    let block = bar_block(&now).expect("bloco bar ausente");
    assert!(
        block.contains(
            r#"o.bind("SUPER + ALT + B", "Omasky: barra", "/x/omasky bar toggle")"#
        ),
        "bloco inesperado:\n{block}"
    );
    let baks = backups(tmp.path());
    assert_eq!(baks.len(), 1, "{baks:?}");
    assert_eq!(std::fs::read_to_string(&baks[0]).unwrap(), original);
    assert_eq!(entries(tmp.path()), 2, "sobrou temporário");
}

#[test]
fn bar_off_remove_so_o_bloco_e_preserva_o_resto() {
    let tmp = tempfile::tempdir().unwrap();
    let original = sample();
    let f = file(tmp.path(), &original);
    assert_ok(&run(&["on", "SUPER + ALT + B", "--yes"], &f));
    let before_off = format!("{}-- depois\n", std::fs::read_to_string(&f).unwrap());
    std::fs::write(&f, &before_off).unwrap();
    assert_ok(&run(&["off", "--yes"], &f));
    let now = std::fs::read_to_string(&f).unwrap();
    assert!(bar_block(&now).is_none(), "bloco bar sobrou:\n{now}");
    assert!(now.contains(ESC_BLOCK), "outro bloco do omasky sumiu:\n{now}");
    assert_eq!(now, format!("{original}-- depois\n"));
    let baks = backups(tmp.path());
    assert_eq!(baks.len(), 2, "{baks:?}");
    let contents: Vec<String> = baks
        .iter()
        .map(|b| std::fs::read_to_string(b).unwrap())
        .collect();
    assert!(contents.contains(&before_off));
    assert!(contents.contains(&original));
}

#[test]
fn bar_recusa_teclas_invalidas_sem_tocar() {
    let tmp = tempfile::tempdir().unwrap();
    let original = sample();
    let f = file(tmp.path(), &original);
    let out = run(&["on", "SUPER + \"B\"", "--yes"], &f);
    assert_refused(&out);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), original);
    assert!(backups(tmp.path()).is_empty());
    assert_eq!(entries(tmp.path()), 1);
}
