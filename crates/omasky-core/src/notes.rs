//! Notas ditadas: linhas com horário em `<pasta>/AAAA-MM-DD.md`, pasta 0700 e arquivo 0600.
//!
//! Só acrescenta ao fim do arquivo do dia: nada é apagado nem reescrito. Os erros têm texto
//! fixo, sem caminho nem conteúdo.

use std::fs::{DirBuilder, Metadata, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

use crate::safe_read::O_NOFOLLOW;

/// Teto de bytes de uma linha de nota, sem o `\n`.
pub const MAX_LINE: usize = 4096;
/// Teto de bytes do arquivo de um dia.
pub const MAX_DAY: u64 = 262_144;

const ELOOP: i32 = 40;
/// Constante de Linux (a mesma de `safe_read`): um FIFO plantado não prende a thread no `open`.
const O_NONBLOCK: i32 = 0o4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NotesError {
    #[error("nota longa demais")]
    LineTooLong,
    #[error("arquivo de notas do dia cheio")]
    DayFull,
    #[error("pasta ou arquivo de notas inseguro")]
    Unsafe,
    #[error("relógio indisponível ou inválido")]
    Clock,
    #[error("falha ao gravar a nota")]
    Io,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteOutcome {
    Saved,
    /// Nada sobrou depois de sanitizar; nada foi gravado.
    Ignored,
}

/// Fonte de data e hora, trocável nos testes.
pub trait NoteClock: Send + Sync {
    /// `("AAAA-MM-DD", "HH:MM:SS")`. O chamador valida o formato.
    fn now(&self) -> Result<(String, String), NotesError>;
}

/// Relógio do sistema: `/usr/bin/date` com argumento fixo e ambiente limpo (só `TZ`).
pub struct DateClock;

impl NoteClock for DateClock {
    fn now(&self) -> Result<(String, String), NotesError> {
        let mut cmd = Command::new("/usr/bin/date");
        cmd.arg("+%Y-%m-%d %H:%M:%S").env_clear();
        if let Some(tz) = std::env::var_os("TZ") {
            cmd.env("TZ", tz);
        }
        let out = cmd
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_err(|_| NotesError::Clock)?;
        let text = std::str::from_utf8(&out.stdout).map_err(|_| NotesError::Clock)?;
        let (date, time) = text.trim_end().split_once(' ').ok_or(NotesError::Clock)?;
        Ok((date.to_string(), time.to_string()))
    }
}

pub struct Notes {
    dir: PathBuf,
    clock: Arc<dyn NoteClock>,
}

impl Notes {
    pub fn new(dir: PathBuf) -> Self {
        Self::with_clock(dir, Arc::new(DateClock))
    }

    pub fn with_clock(dir: PathBuf, clock: Arc<dyn NoteClock>) -> Self {
        Self { dir, clock }
    }

    /// Cria a pasta (0700) se faltar e confere que é segura. Nunca muda permissões.
    pub fn prepare(&self) -> Result<(), NotesError> {
        match std::fs::symlink_metadata(&self.dir) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.dir)
                .map_err(|_| NotesError::Io)?,
            Err(_) => return Err(NotesError::Io),
        }
        let meta = std::fs::symlink_metadata(&self.dir).map_err(|_| NotesError::Io)?;
        if meta.is_dir() && owned_private(&meta)? {
            Ok(())
        } else {
            Err(NotesError::Unsafe)
        }
    }

    /// Acrescenta `- HH:MM:SS <texto>` ao arquivo do dia, com os tetos de linha e de dia.
    pub fn append(&self, text: &str) -> Result<NoteOutcome, NotesError> {
        let Some(text) = sanitize(text) else {
            return Ok(NoteOutcome::Ignored);
        };
        let (date, time) = self.clock.now()?;
        if !valid_date(&date) || !valid_time(&time) {
            return Err(NotesError::Clock);
        }
        let line = format!("- {time} {text}");
        if line.len() > MAX_LINE {
            return Err(NotesError::LineTooLong);
        }
        self.prepare()?;
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(O_NOFOLLOW | O_NONBLOCK)
            .open(self.dir.join(format!("{date}.md")))
            .map_err(|e| match e.raw_os_error() {
                Some(ELOOP) => NotesError::Unsafe,
                _ => NotesError::Io,
            })?;
        let meta = file.metadata().map_err(|_| NotesError::Io)?;
        if !meta.is_file() || !owned_private(&meta)? || meta.nlink() != 1 {
            return Err(NotesError::Unsafe);
        }
        let payload = if meta.len() == 0 {
            format!("# Notas {date}\n\n{line}\n")
        } else {
            format!("{line}\n")
        };
        if meta.len() + payload.len() as u64 > MAX_DAY {
            return Err(NotesError::DayFull);
        }
        file.write_all(payload.as_bytes())
            .map_err(|_| NotesError::Io)?;
        Ok(NoteOutcome::Saved)
    }
}

/// Do uid do processo e sem acesso de grupo ou outros.
fn owned_private(meta: &Metadata) -> Result<bool, NotesError> {
    let me = std::fs::metadata("/proc/self").map_err(|_| NotesError::Io)?;
    Ok(meta.uid() == me.uid() && meta.mode() & 0o077 == 0)
}

fn digits(s: &str) -> Option<u32> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok())?
}

/// `AAAA-MM-DD` exato: vira nome de arquivo, então nada além disso passa.
fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !s.is_ascii() {
        return false;
    }
    matches!(
        (digits(&s[0..4]), digits(&s[5..7]), digits(&s[8..10])),
        (Some(_), Some(1..=12), Some(1..=31))
    )
}

/// `HH:MM:SS` exato.
fn valid_time(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 8 || b[2] != b':' || b[5] != b':' || !s.is_ascii() {
        return false;
    }
    matches!(
        (digits(&s[0..2]), digits(&s[3..5]), digits(&s[6..8])),
        (Some(0..=23), Some(0..=59), Some(0..=60))
    )
}

fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}'
        | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// Uma linha só: controles, espaços e invisíveis viram um espaço; marcação é escapada.
/// `None` quando nada sobra.
pub fn sanitize(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut gap = false;
    for c in text.chars() {
        if c.is_whitespace() || c.is_control() || is_invisible(c) {
            gap = !out.is_empty();
            continue;
        }
        if gap {
            out.push(' ');
            gap = false;
        }
        if matches!(c, '\\' | '`' | '<' | '>' | '[' | ']') {
            out.push('\\');
        }
        out.push(c);
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::Path;
    use std::sync::Arc;

    struct Fixed(&'static str, &'static str);
    impl NoteClock for Fixed {
        fn now(&self) -> Result<(String, String), NotesError> {
            Ok((self.0.to_string(), self.1.to_string()))
        }
    }

    fn notes(dir: &Path) -> Notes {
        Notes::with_clock(dir.join("notes"), Arc::new(Fixed("2026-12-22", "10:11:12")))
    }

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().mode() & 0o777
    }

    fn read(dir: &Path) -> String {
        fs::read_to_string(dir.join("notes/2026-12-22.md")).unwrap()
    }

    #[test]
    fn sanitiza_controles_e_quebras_de_linha() {
        let out = sanitize("a\nb\rc\td\u{2028}e\u{202e}f\u{200b}g\u{0}h").unwrap();
        assert_eq!(out, "a b c d e f g h");
        assert!(!out.contains('\n'));
        assert_eq!(sanitize("  a   b  ").unwrap(), "a b");
    }

    #[test]
    fn escapa_marcacao_e_monta_a_linha() {
        assert_eq!(sanitize("\\`<>[]x").unwrap(), "\\\\\\`\\<\\>\\[\\]x");
        let t = tempfile::tempdir().unwrap();
        let n = notes(t.path());
        assert_eq!(n.append("<b>oi</b> [x](y)").unwrap(), NoteOutcome::Saved);
        let body = read(t.path());
        assert!(
            body.ends_with("- 10:11:12 \\<b\\>oi\\</b\\> \\[x\\](y)\n"),
            "{body}"
        );
    }

    #[test]
    fn cria_pasta_0700_arquivo_0600_cabecalho_e_append() {
        let t = tempfile::tempdir().unwrap();
        let n = notes(t.path());
        n.append("primeira").unwrap();
        n.append("segunda").unwrap();
        assert_eq!(mode(&t.path().join("notes")), 0o700);
        assert_eq!(mode(&t.path().join("notes/2026-12-22.md")), 0o600);
        let body = read(t.path());
        assert_eq!(body.matches("# Notas 2026-12-22").count(), 1);
        assert!(body.starts_with("# Notas 2026-12-22\n"));
        assert!(
            body.ends_with("- 10:11:12 primeira\n- 10:11:12 segunda\n"),
            "{body}"
        );
        // uma nova instância só acrescenta, sem outro cabeçalho
        notes(t.path()).append("terceira").unwrap();
        assert_eq!(read(t.path()).matches("# Notas").count(), 1);
    }

    #[test]
    fn recusa_pasta_ou_arquivo_inseguro_sem_alterar() {
        // pasta 0755: recusa e não faz chmod
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("notes");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let n = notes(t.path());
        assert_eq!(n.prepare(), Err(NotesError::Unsafe));
        assert_eq!(n.append("x"), Err(NotesError::Unsafe));
        assert_eq!(mode(&dir), 0o755);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);

        // pasta é symlink
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("real")).unwrap();
        fs::set_permissions(t.path().join("real"), fs::Permissions::from_mode(0o700)).unwrap();
        symlink(t.path().join("real"), t.path().join("notes")).unwrap();
        assert_eq!(notes(t.path()).append("x"), Err(NotesError::Unsafe));
        assert_eq!(fs::read_dir(t.path().join("real")).unwrap().count(), 0);

        // arquivo 0644, symlink e hardlink
        let t = tempfile::tempdir().unwrap();
        let n = notes(t.path());
        n.prepare().unwrap();
        let file = t.path().join("notes/2026-12-22.md");
        fs::write(&file, "antes\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(n.append("x"), Err(NotesError::Unsafe));
        assert_eq!(fs::read_to_string(&file).unwrap(), "antes\n");
        fs::remove_file(&file).unwrap();

        let alvo = t.path().join("alvo.md");
        fs::write(&alvo, "alvo\n").unwrap();
        fs::set_permissions(&alvo, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&alvo, &file).unwrap();
        assert_eq!(n.append("x"), Err(NotesError::Unsafe));
        assert_eq!(fs::read_to_string(&alvo).unwrap(), "alvo\n");
        fs::remove_file(&file).unwrap();

        fs::hard_link(&alvo, &file).unwrap();
        assert_eq!(n.append("x"), Err(NotesError::Unsafe));
        assert_eq!(fs::read_to_string(&alvo).unwrap(), "alvo\n");
    }

    #[test]
    fn linha_acima_de_4kib_e_recusada() {
        let t = tempfile::tempdir().unwrap();
        let n = notes(t.path());
        n.append("ok").unwrap();
        let antes = read(t.path());
        // "- 10:11:12 " tem 11 bytes: 4085 de texto dão 4096, o limite.
        assert_eq!(n.append(&"a".repeat(4086)), Err(NotesError::LineTooLong));
        assert_eq!(read(t.path()), antes);
        assert_eq!(n.append(&"a".repeat(4085)).unwrap(), NoteOutcome::Saved);
        assert_eq!(MAX_LINE, 4096);
    }

    #[test]
    fn teto_de_256kib_por_dia_recusa() {
        let t = tempfile::tempdir().unwrap();
        let n = notes(t.path());
        n.prepare().unwrap();
        let file = t.path().join("notes/2026-12-22.md");
        fs::write(&file, vec![b'a'; MAX_DAY as usize]).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(n.append("x"), Err(NotesError::DayFull));
        assert_eq!(fs::metadata(&file).unwrap().len(), MAX_DAY);
        assert_eq!(MAX_DAY, 262_144);
    }

    #[test]
    fn relogio_invalido_nao_vira_caminho() {
        for (d, h) in [
            ("../x", "10:11:12"),
            ("2026-12-22/x", "10:11:12"),
            ("2026-13-01", "10:11:12"),
            ("2026-12-22", "25:00:00"),
            ("2026-12-22", "10:11"),
            ("", ""),
        ] {
            let t = tempfile::tempdir().unwrap();
            let n = Notes::with_clock(t.path().join("notes"), Arc::new(Fixed(d, h)));
            assert_eq!(n.append("x"), Err(NotesError::Clock), "{d} {h}");
            assert!(
                fs::read_dir(t.path().join("notes"))
                    .map(|mut r| r.next().is_none())
                    .unwrap_or(true)
            );
        }
    }

    fn production() -> &'static str {
        include_str!("notes.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap()
    }

    #[test]
    fn notes_nunca_apaga_nem_sobrescreve() {
        let src = production();
        for banned in [
            "remove_file",
            "remove_dir",
            "fs::write",
            "File::create",
            "set_len",
            "truncate",
            "rename",
        ] {
            assert!(!src.contains(banned), "fonte de produção contém {banned}");
        }
    }

    #[test]
    fn nota_vazia_apos_sanitizar_e_ignorada() {
        assert_eq!(sanitize(" \n\t\u{200b}\u{202e} "), None);
        let t = tempfile::tempdir().unwrap();
        let n = notes(t.path());
        assert_eq!(n.append(" \n\t\u{2028} ").unwrap(), NoteOutcome::Ignored);
        assert!(!t.path().join("notes").exists());
    }

    #[test]
    fn relogio_usa_so_o_date_de_argv_fixo() {
        let src = production();
        assert_eq!(src.matches("Command::new(").count(), 1);
        assert!(src.contains("Command::new(\"/usr/bin/date\")"));
        assert!(src.contains("env_clear()"));
        assert!(src.contains("+%Y-%m-%d %H:%M:%S"));
        // o relógio real devolve data e hora no formato validado
        let (d, h) = DateClock.now().unwrap();
        assert_eq!((d.len(), h.len()), (10, 8));
    }
}
