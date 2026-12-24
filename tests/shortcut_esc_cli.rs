//! `omasky shortcut esc on|off|show` como processo, sempre com `OMASKY_BINDINGS` em tempdir.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const LINE: &str = r#"o.bind("SUPER + SHIFT + V", "Omasky: ouvir/parar", "/x/omasky toggle")"#;
const BEGIN: &str =
    "-- omasky:esc-stop begin (gerenciado pelo omasky; remova com: omasky shortcut esc off)";
const END: &str = "-- omasky:esc-stop end";

/// Texto canônico da decisão 6-3, com o executável da linha de teste.
const CANONICAL: &str = r#"-- omasky:esc-stop begin (gerenciado pelo omasky; remova com: omasky shortcut esc off)
do
  local gen = 0
  local armed = false
  o.bind("ESCAPE", "Omasky: parar (Esc duas vezes)", function()
    if armed then
      armed = false
      gen = gen + 1
      hl.exec_cmd("/x/omasky cancel")
    else
      armed = true
      gen = gen + 1
      local mine = gen
      hl.timer(function() if gen == mine then armed = false end end, { timeout = 500, type = "oneshot" })
    end
  end, { non_consuming = true })
end
-- omasky:esc-stop end
"#;

fn sample() -> String {
    format!("-- topo\no.bind(\"SUPER + A\", \"Outro\", \"foo\")\n{LINE}\n-- fim\n")
}

fn file(dir: &Path, body: &str) -> PathBuf {
    let p = dir.join("bindings.lua");
    std::fs::write(&p, body).unwrap();
    p
}

fn run(args: &[&str], bindings: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_omasky"))
        .args(["shortcut", "esc"])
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

/// Recusou: exit 1, arquivo igual, nenhum backup e nenhum arquivo novo.
fn assert_untouched(dir: &Path, f: &Path, original: &str, out: &Output) {
    assert_refused(out);
    assert_eq!(std::fs::read_to_string(f).unwrap(), original);
    assert!(backups(dir).is_empty());
    assert_eq!(entries(dir), 1);
}

#[test]
fn esc_on_acrescenta_o_bloco_com_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let original = sample();
    let f = file(tmp.path(), &original);
    assert_ok(&run(&["on", "--yes"], &f));
    let now = std::fs::read_to_string(&f).unwrap();
    assert_eq!(now, format!("{original}{CANONICAL}"));
    let baks = backups(tmp.path());
    assert_eq!(baks.len(), 1);
    assert_eq!(std::fs::read_to_string(&baks[0]).unwrap(), original);
    assert_eq!(entries(tmp.path()), 2, "sobrou temporário");
}

#[test]
fn bloco_esc_e_o_texto_canonico_non_consuming() {
    let tmp = tempfile::tempdir().unwrap();
    let f = file(tmp.path(), &sample());
    assert_ok(&run(&["on", "--yes"], &f));
    let now = std::fs::read_to_string(&f).unwrap();
    let block = &now[sample().len()..];
    assert_eq!(block, CANONICAL);
    assert!(block.contains("non_consuming = true"));
    assert!(block.contains("hl.timer("));
    assert!(block.contains("timeout = 500"));
    assert_eq!(block.matches("hl.exec_cmd(").count(), 1);
    assert!(block.contains("hl.exec_cmd(\"/x/omasky cancel\")"));
}

#[test]
fn esc_on_e_idempotente() {
    let tmp = tempfile::tempdir().unwrap();
    let f = file(tmp.path(), &sample());
    assert_ok(&run(&["on", "--yes"], &f));
    let after_first = std::fs::read_to_string(&f).unwrap();
    assert_ok(&run(&["on", "--yes"], &f));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), after_first);
    assert_eq!(
        backups(tmp.path()).len(),
        1,
        "segunda execução criou backup"
    );
    assert_eq!(entries(tmp.path()), 2);
}

#[test]
fn esc_recusa_bind_escape_simples_existente() {
    for bad in [
        r#"o.bind("ESCAPE", "x", "foo")"#,
        r#"hl.bind("Escape", function() end)"#,
        r#"o.rebind("ESCAPE", "x", "foo")"#,
        r#"o.bind_hold("ESCAPE", "x", "foo", "y", "bar")"#,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let original = format!("{}{bad}\n", sample());
        let f = file(tmp.path(), &original);
        let out = run(&["on", "--yes"], &f);
        assert_untouched(tmp.path(), &f, &original, &out);
    }
    // SUPER + ESCAPE e linha comentada não contam.
    let tmp = tempfile::tempdir().unwrap();
    let original = format!(
        "{}o.bind(\"SUPER + ESCAPE\", \"x\", \"foo\")\n-- o.bind(\"ESCAPE\", \"x\", \"foo\")\n  -- hl.bind(\"Escape\", f)\n",
        sample()
    );
    let f = file(tmp.path(), &original);
    assert_ok(&run(&["on", "--yes"], &f));
    assert!(std::fs::read_to_string(&f).unwrap().ends_with(CANONICAL));
}

#[test]
fn esc_off_remove_so_o_bloco_com_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let original = sample();
    let f = file(tmp.path(), &original);
    assert_ok(&run(&["on", "--yes"], &f));
    // Texto depois do bloco também deve sobreviver.
    let with_block = format!("{}-- depois\n", std::fs::read_to_string(&f).unwrap());
    std::fs::write(&f, &with_block).unwrap();
    assert_ok(&run(&["off", "--yes"], &f));
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        format!("{original}-- depois\n")
    );
    let baks = backups(tmp.path());
    assert_eq!(baks.len(), 2);
    let contents: Vec<String> = baks
        .iter()
        .map(|b| std::fs::read_to_string(b).unwrap())
        .collect();
    assert!(contents.contains(&with_block));
    // Sem bloco: sai 0, nada muda, nenhum backup novo.
    assert_ok(&run(&["off", "--yes"], &f));
    assert_eq!(backups(tmp.path()).len(), 2);
}

#[test]
fn esc_marcadores_quebrados_sao_recusados() {
    let filler = "-- x\n".repeat(40);
    let cases = [
        format!("{BEGIN}\ndo end\n"),
        format!("{END}\n"),
        format!("{END}\n{BEGIN}\n"),
        format!("{CANONICAL}{CANONICAL}"),
        format!("{BEGIN}\n{BEGIN}\n{END}\n"),
        format!("{BEGIN}\n{filler}{END}\n"),
    ];
    for extra in cases {
        for args in [["on", "--yes"], ["off", "--yes"], ["show", "--yes"]] {
            let tmp = tempfile::tempdir().unwrap();
            let original = format!("{}{extra}", sample());
            let f = file(tmp.path(), &original);
            let out = run(&args[..if args[0] == "show" { 1 } else { 2 }], &f);
            assert_untouched(tmp.path(), &f, &original, &out);
        }
    }
}

#[test]
fn esc_show_informa_o_estado() {
    let tmp = tempfile::tempdir().unwrap();
    let f = file(tmp.path(), &sample());
    let out = run(&["show"], &f);
    assert_ok(&out);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "desligado");
    assert_ok(&run(&["on", "--yes"], &f));
    let out = run(&["show"], &f);
    assert_ok(&out);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ligado");
}

#[test]
fn esc_sem_yes_e_sem_terminal_recusa() {
    let tmp = tempfile::tempdir().unwrap();
    let original = sample();
    let f = file(tmp.path(), &original);
    let out = run(&["on"], &f);
    assert_untouched(tmp.path(), &f, &original, &out);
    assert!(String::from_utf8_lossy(&out.stderr).contains("--yes"));
    // O mesmo vale para desligar.
    assert_ok(&run(&["on", "--yes"], &f));
    let with_block = std::fs::read_to_string(&f).unwrap();
    let out = run(&["off"], &f);
    assert_refused(&out);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), with_block);
    assert_eq!(backups(tmp.path()).len(), 1);
}
