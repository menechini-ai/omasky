//! Leitura segura de arquivos de configuração do usuário (`intents.toml`, `tasks.toml`).

use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

// Constantes de Linux para não adicionar a crate libc.
const O_NONBLOCK: i32 = 0o4000;
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
pub(crate) const O_NOFOLLOW: i32 = 0o100000;
#[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
pub(crate) const O_NOFOLLOW: i32 = 0o400000;

/// Lê sem seguir symlink e confere diretório pai, tipo, dono, modo e tamanho no descritor já aberto.
/// `Ok(None)` quando o arquivo não existe. Os erros nunca citam o caminho nem o conteúdo.
pub fn read_text(path: &Path, max_bytes: u64) -> Result<Option<String>, String> {
    let unreadable = || "não foi possível ler o arquivo".to_string();
    let link = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(unreadable()),
    };
    if !link.file_type().is_file() {
        return Err("não é um arquivo regular (symlink não é seguido)".into());
    }
    // NOFOLLOW recusa symlink trocado após o lstat; NONBLOCK impede travar num FIFO.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)
        .map_err(|_| unreadable())?;
    let meta = file.metadata().map_err(|_| unreadable())?;
    // O descritor aberto precisa ser o mesmo arquivo visto sem seguir links.
    if !meta.is_file() || meta.ino() != link.ino() || meta.dev() != link.dev() {
        return Err("o arquivo mudou durante a leitura".into());
    }
    let me = std::fs::metadata("/proc/self").map_err(|_| "uid do processo desconhecido")?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let parent_meta =
        std::fs::metadata(parent.unwrap_or(Path::new("."))).map_err(|_| unreadable())?;
    if parent_meta.uid() != me.uid() || parent_meta.mode() & 0o022 != 0 {
        return Err("o diretório pai deve ser seu e sem escrita por grupo ou outros".into());
    }
    if meta.uid() != me.uid() {
        return Err("o arquivo pertence a outro usuário".into());
    }
    if meta.mode() & 0o022 != 0 {
        return Err("o arquivo é gravável por grupo ou outros".into());
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unreadable())?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!("arquivo maior que {} KiB", max_bytes / 1024));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| "arquivo não é UTF-8".into())
}
