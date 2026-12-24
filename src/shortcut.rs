//! `omasky shortcut show|set`: lê e troca as teclas (e o modo) da linha única do Omasky no
//! `bindings.lua`.
//!
//! Só a linha do Omasky é tocada, em uma das duas formas: `o.bind("<teclas>", "Omasky:
//! ouvir/parar", "<exe> toggle")` ou `o.bind_hold("<teclas>", ...)` (segurar para falar). A gravação faz backup,
//! escreve num temporário irmão e troca por `rename` (atômico), preservando o modo.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, IsTerminal, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};

const BIND_PREFIX: &str = "o.bind(\"";
/// Tamanho máximo aceito para o `bindings.lua`.
const MAX_BYTES: u64 = 1024 * 1024;
/// `O_NONBLOCK` no Linux: abrir um FIFO sem escritor não trava.
const O_NONBLOCK: i32 = 0o4000;

const BIND_LABEL: &str = "\", \"Omasky: ouvir/parar\"";
const HOLD_PREFIX: &str = "o.bind_hold(\"";
const HOLD_LABEL: &str = "\", \"Omasky: ouvir (segurar)\", \"";
const HOLD_MID: &str = " listen\", \"Omasky: parar (soltar)\", \"";
/// Onde o Omarchy define `o.bind_hold` (`OMASKY_OMARCHY_HELPERS` o substitui nos testes).
const DEFAULT_HELPERS: &str = "/usr/share/omarchy/default/hypr/helpers.lua";

/// Como o atalho dispara: um toque alterna, ou segurar fala e soltar para.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutMode {
    Toggle,
    Hold,
}

/// O que há na linha do Omasky, lido pelo `shortcut` e pelo `doctor`.
#[derive(Debug)]
pub struct Inspect {
    pub keys: String,
    pub mode: ShortcutMode,
    /// Há o bloco gerenciado do Esc (marcadores quebrados contam como ausente).
    pub esc_block: bool,
    /// Linhas (a partir de 1) com bind de Esc sem modificador fora do bloco.
    pub plain_escape_binds: Vec<usize>,
    /// Linha (a partir de 1) da linha do atalho do Omasky no arquivo.
    pub line: usize,
}

/// Lê o `bindings.lua` com teto de 1 MiB e recusa de FIFO/arquivo enorme.
pub fn read_bindings(path: Option<PathBuf>) -> Result<String> {
    read(&bindings_path(path)?)
}

/// Lê a linha do Omasky. `path` substitui o caminho padrão (uso interno).
pub fn inspect(path: Option<PathBuf>) -> Result<Inspect> {
    inspect_text(&read_bindings(path)?)
}

/// Inspeciona texto já lido com [`read_bindings`] (o doctor lê uma vez só).
pub fn inspect_text(text: &str) -> Result<Inspect> {
    let bind = find_line(text)?;
    let keys = text[bind.keys.clone()].to_string();
    let mode = bind.mode;
    let esc_block = matches!(esc_span(text), Ok(Some(_)));
    let plain_escape_binds = plain_escape_binds(text);
    let line = text[..bind.whole.start].matches('\n').count() + 1;
    Ok(Inspect {
        keys,
        mode,
        esc_block,
        plain_escape_binds,
        line,
    })
}

/// Mostra as teclas do atalho do Omasky, com `(segurar)` no modo hold.
pub fn show(path: Option<PathBuf>) -> Result<()> {
    let info = inspect(path)?;
    let keys = display_safe(&info.keys);
    match info.mode {
        ShortcutMode::Toggle => println!("{keys}"),
        ShortcutMode::Hold => println!("{keys} (segurar)"),
    }
    Ok(())
}

/// Texto vindo do arquivo do usuário sem caracteres de controle (evita injeção no terminal).
fn display_safe(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Troca as teclas e, se `mode` vier, o modo do atalho; com backup e confirmação (a menos que
/// `yes`). Sem `mode`, o modo atual fica e só as teclas mudam.
pub fn set(keys: &str, mode: Option<ShortcutMode>, yes: bool, path: Option<PathBuf>) -> Result<()> {
    ensure!(
        valid_keys(keys),
        "teclas inválidas: use letras, números e _ separados por \" + \" (ex.: SUPER + ALT + V)"
    );
    let (target, meta) = open_target(path)?;
    let text = read(&target)?;
    let line = find_line(&text)?;
    let old_keys = &text[line.keys.clone()];
    ensure!(
        !old_keys.is_empty(),
        "a linha do Omasky tem teclas vazias; corrija o arquivo à mão"
    );
    let old_line = &text[line.whole.clone()];
    let new_line = match mode {
        // Só o trecho entre aspas muda.
        None => format!(
            "{}{keys}{}",
            &text[line.whole.start..line.keys.start],
            &text[line.keys.end..line.whole.end]
        ),
        Some(mode) => {
            let exe = line.exe.as_deref().filter(|e| valid_exe(e)).with_context(|| {
                "o executável da linha não segue o padrão /caminho/omasky (letras, números e _ . / -); corrija o arquivo à mão"
            })?;
            if mode == ShortcutMode::Hold {
                ensure_hold_helper()?;
            }
            render(keys, mode, exe)
        }
    };
    let mut new_text = String::with_capacity(text.len() + new_line.len());
    new_text.push_str(&text[..line.whole.start]);
    new_text.push_str(&new_line);
    new_text.push_str(&text[line.whole.end..]);
    if !yes
        && !confirm(&format!(
            "antes:  {}\ndepois: {}",
            display_safe(old_line),
            display_safe(&new_line)
        ))?
    {
        bail!("troca cancelada");
    }
    let backup = commit(&target, &meta, &text, &new_text)?;

    println!("Atalho trocado: {} -> {keys}", display_safe(old_keys));
    if let Some(new_mode) = mode.filter(|m| *m != line.mode) {
        println!("Modo: {}", mode_name(new_mode));
    }
    println!("Backup: {}", backup.display());
    println!("Confira conflitos com: omasky discover shortcuts");
    println!("O Hyprland recarrega o arquivo sozinho; se não, rode: hyprctl reload");
    Ok(())
}

/// Resolve o arquivo a gravar: segue o link, e só aceita arquivo regular do próprio uid.
fn open_target(path: Option<PathBuf>) -> Result<(PathBuf, fs::Metadata)> {
    let path = bindings_path(path)?;
    let target = fs::canonicalize(&path)
        .with_context(|| format!("não foi possível abrir {}", path.display()))?;
    let meta = fs::metadata(&target)?;
    ensure!(
        meta.is_file(),
        "o alvo não é um arquivo regular: {}",
        target.display()
    );
    ensure!(
        meta.uid() == self_uid()?,
        "o arquivo não pertence ao seu usuário: {}",
        target.display()
    );
    Ok((target, meta))
}

/// Faz o backup do texto lido e troca o arquivo por `new_text`; aborta se ele mudou no meio.
fn commit(target: &Path, meta: &fs::Metadata, text: &str, new_text: &str) -> Result<PathBuf> {
    let unchanged = || -> Result<()> {
        ensure!(
            read(target)? == text,
            "o arquivo mudou durante a troca; nada foi alterado: {}",
            target.display()
        );
        Ok(())
    };
    unchanged()?;
    let backup = write_backup(target, text.as_bytes(), meta.mode())?;
    if let Err(e) = write_atomic(target, new_text.as_bytes(), text, meta.mode()) {
        let _ = fs::remove_file(&backup);
        return Err(e);
    }
    Ok(backup)
}

const ESC_BEGIN: &str =
    "-- omasky:esc-stop begin (gerenciado pelo omasky; remova com: omasky shortcut esc off)";
const ESC_END: &str = "-- omasky:esc-stop end";
const ESC_BEGIN_TAG: &str = "-- omasky:esc-stop begin";
const BAR_BEGIN: &str =
    "-- omasky:bar begin (gerenciado pelo omasky; remova com: omasky shortcut bar off)";
const BAR_END: &str = "-- omasky:bar end";
/// Tamanho máximo do bloco gerenciado, marcadores incluídos.
const ESC_MAX_LINES: usize = 40;

/// Bloco gerenciado do Esc duas vezes (decisão 6-3): `non_consuming`, janela de 500 ms e
/// `<exe> cancel` na segunda tecla. `exe` já validado por [`valid_exe`].
pub fn esc_block(exe: &str) -> String {
    format!(
        "{ESC_BEGIN}
do
  local gen = 0
  local armed = false
  o.bind(\"ESCAPE\", \"Omasky: parar (Esc duas vezes)\", function()
    if armed then
      armed = false
      gen = gen + 1
      hl.exec_cmd(\"{exe} cancel\")
    else
      armed = true
      gen = gen + 1
      local mine = gen
      hl.timer(function() if gen == mine then armed = false end end, {{ timeout = 500, type = \"oneshot\" }})
    end
  end, {{ non_consuming = true }})
end
{ESC_END}
"
    )
}

/// Bloco gerenciado da barra: um bind fixo para `<exe> bar toggle`.
pub fn bar_block(keys: &str, exe: &str) -> String {
    format!(
        "{BAR_BEGIN}
o.bind(\"{keys}\", \"Omasky: barra\", \"{exe} bar toggle\")
{BAR_END}
"
    )
}

/// Faixa de linhas (índices a partir de 0, fim exclusivo) do bloco gerenciado: `None` se não há
/// nenhum marcador; erro se estiverem quebrados, duplicados ou o bloco passar de 40 linhas.
fn esc_span(text: &str) -> Result<Option<std::ops::Range<usize>>> {
    managed_span(text, ESC_BEGIN_TAG, ESC_END, "Esc")
}

fn bar_span(text: &str) -> Result<Option<std::ops::Range<usize>>> {
    managed_span(text, "-- omasky:bar begin", BAR_END, "barra")
}

fn managed_span(
    text: &str,
    begin_tag: &str,
    end_line: &str,
    label: &str,
) -> Result<Option<std::ops::Range<usize>>> {
    let (mut begins, mut ends) = (Vec::new(), Vec::new());
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.starts_with(begin_tag) {
            begins.push(i);
        } else if line == end_line {
            ends.push(i);
        }
    }
    match (begins.as_slice(), ends.as_slice()) {
        ([], []) => Ok(None),
        (&[b], &[e]) if b < e && e - b < ESC_MAX_LINES => Ok(Some(b..e + 1)),
        _ => bail!(
            "marcadores do bloco {label} quebrados, duplicados ou com mais de {ESC_MAX_LINES} linhas; corrija o arquivo à mão"
        ),
    }
}

/// Linhas (a partir de 1) com `o.bind`, `o.rebind`, `o.bind_hold` ou `hl.bind` de Esc sem
/// modificador, fora do bloco gerenciado e fora de comentário.
pub fn plain_escape_binds(text: &str) -> Vec<usize> {
    let managed = esc_span(text).ok().flatten().unwrap_or(0..0);
    text.lines()
        .enumerate()
        .filter(|(i, line)| !managed.contains(i) && is_plain_escape_bind(line))
        .map(|(i, _)| i + 1)
        .collect()
}

fn is_plain_escape_bind(line: &str) -> bool {
    let line = line.trim_start();
    let Some(args) = ["o.bind(", "o.rebind(", "o.bind_hold(", "hl.bind("]
        .iter()
        .find_map(|p| line.strip_prefix(p))
    else {
        return false;
    };
    let args = args.trim_start();
    let Some(quote) = args.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
        return false;
    };
    args[1..]
        .split_once(quote)
        .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("escape"))
}

/// Se a linha de bind de Escape consome o Esc (não tem `non_consuming = true` no argumento de
/// opções, fora de comentário). `non_consuming = false` conta como consumindo.
pub fn line_consumes_escape(line: &str) -> bool {
    !has_non_consuming_true(strip_lua_comment(line))
}

/// Corta um comentário `--` fora de string Lua.
fn strip_lua_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let (mut quote, mut i) = (None, 0);
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn has_non_consuming_true(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut start = 0;
    while let Some(pos) = text[start..].find("non_consuming") {
        let i = start + pos;
        start = i + "non_consuming".len();
        let before = i.checked_sub(1).is_none_or(|j| !is_ident(bytes[j]));
        let after = bytes.get(start).is_none_or(|b| !is_ident(*b));
        if !before || !after {
            continue;
        }
        let rest = text[start..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        if &rest[..end] == "true" {
            return true;
        }
    }
    false
}

/// Estado do bloco Esc no arquivo (`ligado` ou `desligado`).
pub fn esc_show(path: Option<PathBuf>) -> Result<()> {
    let text = read(&bindings_path(path)?)?;
    let on = esc_span(&text)?.is_some();
    println!("{}", if on { "ligado" } else { "desligado" });
    Ok(())
}

/// Executável do Omasky: da linha do atalho ou o binário atual.
fn shortcut_exe(text: &str) -> Result<String> {
    if let Some(exe) = find_line(text)
        .ok()
        .and_then(|l| l.exe)
        .filter(|e| valid_exe(e))
    {
        return Ok(exe);
    }
    let current = std::env::current_exe().context("não achei o executável atual")?;
    current
        .to_str()
        .filter(|e| valid_exe(e))
        .map(str::to_owned)
        .with_context(|| {
            format!(
                "o executável {} não segue o padrão /caminho/omasky (letras, números e _ . / -)",
                current.display()
            )
        })
}

/// Acrescenta o bloco ao fim do `bindings.lua`, com backup e confirmação (a menos que `yes`).
fn append_managed(
    target: &Path,
    meta: &fs::Metadata,
    text: &str,
    block: &str,
    yes: bool,
) -> Result<PathBuf> {
    if !yes
        && !confirm(&format!(
            "vai acrescentar ao fim de {}:\n{block}",
            target.display()
        ))?
    {
        bail!("troca cancelada");
    }
    let sep = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    commit(target, meta, text, &format!("{text}{sep}{block}"))
}

/// Remove só o trecho entre os marcadores, com backup e confirmação (a menos que `yes`).
fn remove_managed(
    target: &Path,
    meta: &fs::Metadata,
    text: &str,
    span: std::ops::Range<usize>,
    label: &str,
    yes: bool,
) -> Result<PathBuf> {
    let new_text: String = text
        .split_inclusive('\n')
        .enumerate()
        .filter(|(i, _)| !span.contains(i))
        .map(|(_, l)| l)
        .collect();
    if !yes && !confirm(&format!("vai remover o bloco {label} de {}", target.display()))? {
        bail!("troca cancelada");
    }
    commit(target, meta, text, &new_text)
}

/// Acrescenta o bloco Esc ao fim do `bindings.lua`, com backup e confirmação (a menos que `yes`).
pub fn esc_on(yes: bool, path: Option<PathBuf>) -> Result<()> {
    let (target, meta) = open_target(path)?;
    let text = read(&target)?;
    if esc_span(&text)?.is_some() {
        println!("Esc duas vezes: ligado (nada a fazer)");
        return Ok(());
    }
    let lines = plain_escape_binds(&text);
    ensure!(
        lines.is_empty(),
        "já existe bind de Escape sem modificador (linha {}); o Esc duas vezes não pode coexistir com ele",
        lines
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
    let exe = shortcut_exe(&text)?;
    let block = esc_block(&exe);
    let backup = append_managed(&target, &meta, &text, &block, yes)?;
    println!("Esc duas vezes: ligado");
    println!("Backup: {}", backup.display());
    println!("O Hyprland recarrega o arquivo sozinho; se não, rode: hyprctl reload");
    Ok(())
}

/// Remove só o trecho entre os marcadores, com backup e confirmação (a menos que `yes`).
pub fn esc_off(yes: bool, path: Option<PathBuf>) -> Result<()> {
    let (target, meta) = open_target(path)?;
    let text = read(&target)?;
    let Some(span) = esc_span(&text)? else {
        println!("Esc duas vezes: desligado (nada a fazer)");
        return Ok(());
    };
    let backup = remove_managed(&target, &meta, &text, span, "Esc", yes)?;
    println!("Esc duas vezes: desligado");
    println!("Backup: {}", backup.display());
    println!("O Hyprland recarrega o arquivo sozinho; se não, rode: hyprctl reload");
    Ok(())
}

/// Acrescenta o bloco da barra ao fim do `bindings.lua`, com backup e confirmação.
pub fn bar_on(keys: &str, yes: bool, path: Option<PathBuf>) -> Result<()> {
    ensure!(
        valid_keys(keys),
        "teclas inválidas: use letras, números e _ separados por \" + \" (ex.: SUPER + ALT + B)"
    );
    let (target, meta) = open_target(path)?;
    let text = read(&target)?;
    if bar_span(&text)?.is_some() {
        println!("Barra: ligado (nada a fazer)");
        return Ok(());
    }
    let exe = shortcut_exe(&text)?;
    let block = bar_block(keys, &exe);
    let backup = append_managed(&target, &meta, &text, &block, yes)?;
    println!("Barra: ligado");
    println!("Backup: {}", backup.display());
    println!("O Hyprland recarrega o arquivo sozinho; se não, rode: hyprctl reload");
    Ok(())
}

/// Remove só o bloco da barra, com backup e confirmação.
pub fn bar_off(yes: bool, path: Option<PathBuf>) -> Result<()> {
    let (target, meta) = open_target(path)?;
    let text = read(&target)?;
    let Some(span) = bar_span(&text)? else {
        println!("Barra: desligado (nada a fazer)");
        return Ok(());
    };
    let backup = remove_managed(&target, &meta, &text, span, "da barra", yes)?;
    println!("Barra: desligado");
    println!("Backup: {}", backup.display());
    println!("O Hyprland recarrega o arquivo sozinho; se não, rode: hyprctl reload");
    Ok(())
}

fn mode_name(mode: ShortcutMode) -> &'static str {
    match mode {
        ShortcutMode::Toggle => "alternar (toggle)",
        ShortcutMode::Hold => "segurar para falar (hold)",
    }
}

/// A linha do Omasky no modo pedido.
fn render(keys: &str, mode: ShortcutMode, exe: &str) -> String {
    match mode {
        ShortcutMode::Toggle => {
            format!("o.bind(\"{keys}\", \"Omasky: ouvir/parar\", \"{exe} toggle\")")
        }
        ShortcutMode::Hold => format!(
            "o.bind_hold(\"{keys}\", \"Omasky: ouvir (segurar)\", \"{exe} listen\", \"Omasky: parar (soltar)\", \"{exe} release\")"
        ),
    }
}

/// `^/[A-Za-z0-9_./-]+$`
fn valid_exe(exe: &str) -> bool {
    exe.starts_with('/')
        && exe.len() > 1
        && exe
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-'))
}

/// O modo hold só serve se o helper do Omarchy define `o.bind_hold`.
fn ensure_hold_helper() -> Result<()> {
    let path = std::env::var_os("OMASKY_OMARCHY_HELPERS")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from(DEFAULT_HELPERS), PathBuf::from);
    let text = read(&path)?;
    ensure!(
        text.lines()
            .any(|l| l.trim_start().starts_with("function o.bind_hold(")),
        "o helper do Omarchy não define o.bind_hold ({}); use o modo toggle",
        path.display()
    );
    Ok(())
}

fn bindings_path(path: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(p) = path {
        return Ok(p);
    }
    if let Some(p) = std::env::var_os("OMASKY_BINDINGS").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(x) => PathBuf::from(x),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME não está definido")?)
            .join(".config"),
    };
    Ok(base.join("hypr").join("bindings.lua"))
}

/// Lê só arquivo regular de até 1 MiB (FIFO, dispositivo e arquivo enorme são recusados).
fn read(path: &Path) -> Result<String> {
    let ctx = || format!("não foi possível ler {}", path.display());
    ensure!(
        fs::metadata(path).with_context(ctx)?.is_file(),
        "não é um arquivo regular: {}",
        path.display()
    );
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(path)
        .with_context(ctx)?;
    ensure!(
        file.metadata().with_context(ctx)?.is_file(),
        "não é um arquivo regular: {}",
        path.display()
    );
    let mut text = String::new();
    file.take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .with_context(ctx)?;
    ensure!(
        text.len() as u64 <= MAX_BYTES,
        "arquivo maior que 1 MiB: {}",
        path.display()
    );
    Ok(text)
}

/// `^[A-Za-z0-9_]+( \+ [A-Za-z0-9_]+)*$`
fn valid_keys(keys: &str) -> bool {
    !keys.is_empty()
        && keys
            .split(" + ")
            .all(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}

/// A linha do Omasky no texto, em bytes.
struct BindLine {
    /// A linha inteira, sem a quebra.
    whole: std::ops::Range<usize>,
    /// Só as teclas, entre as aspas.
    keys: std::ops::Range<usize>,
    mode: ShortcutMode,
    /// Executável lido da linha, ainda sem validar.
    exe: Option<String>,
}

/// Acha a única linha não comentada do Omasky, em qualquer das duas formas.
fn find_line(text: &str) -> Result<BindLine> {
    let mut found = Vec::new();
    let mut start = 0;
    for raw in text.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        if let Some((keys, mode, exe)) = parse_line(line) {
            found.push(BindLine {
                whole: start..start + line.len(),
                keys: start + keys.start..start + keys.end,
                mode,
                exe,
            });
        }
        start += raw.len();
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => bail!(
            "nenhuma linha do atalho do Omasky encontrada (o.bind ... \"Omasky: ouvir/parar\" ou o.bind_hold ... \"Omasky: ouvir (segurar)\")"
        ),
        n => bail!("{n} linhas do atalho do Omasky encontradas; deixe apenas uma"),
    }
}

/// Faixa das teclas dentro da linha, o modo e o executável (se a linha tiver a forma esperada).
fn parse_line(line: &str) -> Option<(std::ops::Range<usize>, ShortcutMode, Option<String>)> {
    let indent = line.len() - line.trim_start().len();
    let rest = &line[indent..];
    if let Some(after) = rest.strip_prefix(BIND_PREFIX) {
        let end = after.find('"')?;
        let tail = after[end..].strip_prefix(BIND_LABEL)?;
        let exe = tail
            .strip_prefix(", \"")
            .and_then(|t| t.strip_suffix(" toggle\")"))
            .map(str::to_owned);
        let start = indent + BIND_PREFIX.len();
        return Some((start..start + end, ShortcutMode::Toggle, exe));
    }
    let after = rest.strip_prefix(HOLD_PREFIX)?;
    let end = after.find('"')?;
    let tail = after[end..].strip_prefix(HOLD_LABEL)?;
    let exe = tail.split_once(HOLD_MID).and_then(|(listen, release)| {
        (release.strip_suffix(" release\")") == Some(listen)).then(|| listen.to_owned())
    });
    let start = indent + HOLD_PREFIX.len();
    Some((start..start + end, ShortcutMode::Hold, exe))
}

fn self_uid() -> Result<u32> {
    Ok(fs::metadata("/proc/self")
        .context("não foi possível descobrir o usuário atual")?
        .uid())
}

/// Pergunta `[s/N]` mostrando o resumo da troca; sem terminal, recusa.
fn confirm(summary: &str) -> Result<bool> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        bail!("sem terminal para confirmar; use --yes");
    }
    println!("{summary}");
    print!("Gravar a troca? [s/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    stdin.lock().read_line(&mut line)?;
    Ok(matches!(line.trim().to_lowercase().as_str(), "s" | "sim"))
}

/// Copia o conteúdo para `<arquivo>.omasky-bak-AAAAMMDDHHMMSS[-N]` sem sobrescrever outro.
fn write_backup(target: &Path, content: &[u8], mode: u32) -> Result<PathBuf> {
    let stamp = timestamp();
    let name = target
        .file_name()
        .context("o arquivo precisa ter um nome")?
        .to_string_lossy();
    for n in 0..1000 {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("-{n}")
        };
        let backup = target.with_file_name(format!("{name}.omasky-bak-{stamp}{suffix}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode & 0o777)
            .open(&backup)
        {
            Ok(mut f) => {
                f.write_all(content)?;
                f.sync_all()?;
                return Ok(backup);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("não foi possível criar {}", backup.display()));
            }
        }
    }
    bail!("não foi possível escolher um nome de backup livre")
}

/// Grava num temporário ao lado, confere que o alvo ainda é `expected` e troca por `rename`,
/// preservando o modo.
fn write_atomic(target: &Path, content: &[u8], expected: &str, mode: u32) -> Result<()> {
    let name = target
        .file_name()
        .context("o arquivo precisa ter um nome")?
        .to_string_lossy();
    let tmp = target.with_file_name(format!(".{name}.omasky-tmp-{}", std::process::id()));
    let result = (|| -> Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode & 0o777)
            .open(&tmp)
            .with_context(|| format!("não foi possível criar {}", tmp.display()))?;
        f.write_all(content)?;
        f.sync_all()?;
        // O umask pode ter reduzido o modo na criação.
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode & 0o777))?;
        ensure!(
            read(target)? == expected,
            "o arquivo mudou durante a troca; nada foi alterado: {}",
            target.display()
        );
        fs::rename(&tmp, target)
            .with_context(|| format!("não foi possível gravar {}", target.display()))?;
        if let Some(parent) = target.parent() {
            fs::File::open(parent)
                .and_then(|d| d.sync_all())
                .with_context(|| format!("não foi possível sincronizar {}", parent.display()))?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// `AAAAMMDDHHMMSS` em UTC.
fn timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rem) = ((secs / 86400) as i64, secs % 86400);
    // Dias desde 1970-01-01 para data civil (algoritmo de Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}
