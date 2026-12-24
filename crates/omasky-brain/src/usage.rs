//! Medidor de uso diário por provider: `~/.local/state/omasky/usage.json` (0700/0600).
//!
//! Só data, provider e contadores; nunca texto, modelo, prompt ou segredo. Escrita atômica
//! (temp + rename), leitura tolerante a arquivo ausente/corrompido e retenção de 31 dias.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

const MAX_USAGE_BYTES: u64 = 1024 * 1024;
const KEEP_DAYS: usize = 31;
static SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderUsage {
    #[serde(default)]
    pub calls: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
}

/// Data local `YYYY-MM-DD`.
pub fn local_date() -> String {
    let Some((y, m, d, _, _, _)) = local_time() else {
        return "1970-01-01".into();
    };
    format!("{y:04}-{m:02}-{d:02}")
}

/// Carimbo local `AAAAMMDDHHMMSS` (nome do backup de `settings set`).
pub fn local_stamp() -> String {
    let Some((y, m, d, h, mi, s)) = local_time() else {
        return "19700101000000".into();
    };
    format!("{y:04}{m:02}{d:02}{h:02}{mi:02}{s:02}")
}

fn local_time() -> Option<(i32, i32, i32, i32, i32, i32)> {
    // SAFETY: `time` e `localtime_r` recebem ponteiros válidos para estruturas locais.
    unsafe {
        let mut t: libc::time_t = 0;
        if libc::time(&mut t) == -1 {
            return None;
        }
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return None;
        }
        Some((
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec,
        ))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageFile {
    /// data `YYYY-MM-DD` -> provider -> contadores
    #[serde(default)]
    pub days: BTreeMap<String, BTreeMap<String, ProviderUsage>>,
}

impl UsageFile {
    pub fn providers_on(&self, date: &str) -> BTreeMap<String, ProviderUsage> {
        self.days.get(date).cloned().unwrap_or_default()
    }

    fn prune(&mut self) {
        while self.days.len() > KEEP_DAYS {
            let Some(old) = self.days.keys().next().cloned() else {
                break;
            };
            self.days.remove(&old);
        }
    }
}

#[derive(Debug, Clone)]
pub struct UsageMeter {
    path: PathBuf,
}

impl UsageMeter {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Lê o arquivo de forma tolerante: ausente, symlink, ilegível ou corrompido vira vazio.
    pub fn read(path: &Path) -> UsageFile {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        const O_NONBLOCK: i32 = 0o4000;
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(_) => return UsageFile::default(),
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_USAGE_BYTES {
            return UsageFile::default();
        }
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW_FLAG | O_NONBLOCK)
            .open(path)
        else {
            return UsageFile::default();
        };
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return UsageFile::default();
        }
        let mut text = String::new();
        if file.take(MAX_USAGE_BYTES + 1).read_to_string(&mut text).is_err()
            || text.len() as u64 > MAX_USAGE_BYTES
        {
            return UsageFile::default();
        }
        serde_json::from_str(&text).unwrap_or_default()
    }

    pub fn load(&self) -> UsageFile {
        Self::read(&self.path)
    }

    /// Registra uma chamada de provider na data local de hoje. Erro é só dele: quem chama
    /// decide (o chat nunca falha por causa do medidor).
    pub fn record(
        &self,
        provider: &str,
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
    ) -> Result<(), String> {
        self.record_at(
            &local_date(),
            provider,
            input_tokens.unwrap_or(0),
            output_tokens.unwrap_or(0),
        )
    }

    /// Como `record`, com data explícita (testes).
    pub fn record_at(
        &self,
        date: &str,
        provider: &str,
        input_tokens: u64,
        output_tokens: u64,
    ) -> Result<(), String> {
        if !valid_date(date) || provider.is_empty() || provider.len() > 64 {
            return Err("registro de uso inválido".into());
        }
        let mut file = self.load();
        let day = file.days.entry(date.to_string()).or_default();
        let entry = day.entry(provider.to_string()).or_default();
        entry.calls = entry.calls.saturating_add(1);
        entry.input_tokens = entry.input_tokens.saturating_add(input_tokens);
        entry.output_tokens = entry.output_tokens.saturating_add(output_tokens);
        file.prune();
        let text = serde_json::to_string_pretty(&file)
            .map_err(|_| "não consegui serializar o uso".to_string())?;
        self.write_atomic(text.as_bytes())
    }

    fn write_atomic(&self, bytes: &[u8]) -> Result<(), String> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|_| "não consegui preparar a pasta de estado".to_string())?;
        let _ = std::fs::set_permissions(parent, std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "nome de arquivo de uso inválido".to_string())?;
        let tmp = parent.join(format!(
            ".{name}.tmp-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&tmp);
        let result = (|| {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|_| "não consegui criar o arquivo de uso".to_string())?;
            f.write_all(bytes)
                .map_err(|_| "não consegui escrever o uso".to_string())?;
            let _ = f.sync_all();
            drop(f);
            std::fs::rename(&tmp, &self.path)
                .map_err(|_| "não consegui trocar o arquivo de uso".to_string())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }
}

fn valid_date(d: &str) -> bool {
    let b = d.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 4 | 7) || c.is_ascii_digit())
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
const O_NOFOLLOW_FLAG: i32 = 0o400000;
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
const O_NOFOLLOW_FLAG: i32 = 0o100000;
#[cfg(not(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "arm",
    target_arch = "aarch64"
)))]
compile_error!("arquitetura sem O_NOFOLLOW definido");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registra_por_dia_e_provider_com_0600_e_0700() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let state = d.path().join("state");
        let path = state.join("usage.json");
        let meter = UsageMeter::new(path.clone());
        meter
            .record_at("2026-12-22", "openai", 5, 2)
            .unwrap();
        meter
            .record_at("2026-12-22", "openai", 1, 0)
            .unwrap();
        meter.record_at("2026-12-21", "local", 0, 0).unwrap();
        let f = UsageMeter::read(&path);
        let p = f.providers_on("2026-12-22");
        assert_eq!(
            p.get("openai"),
            Some(&ProviderUsage {
                calls: 2,
                input_tokens: 6,
                output_tokens: 2
            })
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&state).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let leftovers: Vec<_> = std::fs::read_dir(&state)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with('.'))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn mantem_31_dias_e_ignora_corrompido() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("usage.json");
        let meter = UsageMeter::new(path.clone());
        for day in 1..=35 {
            meter
                .record_at(&format!("2026-01-{day:02}"), "p", 1, 1)
                .unwrap();
        }
        let f = UsageMeter::read(&path);
        assert_eq!(f.days.len(), 31);
        assert!(!f.days.contains_key("2026-01-01"));
        assert!(f.days.contains_key("2026-01-35") || f.days.len() == 31);

        std::fs::write(&path, "não é json").unwrap();
        let f = UsageMeter::read(&path);
        assert!(f.days.is_empty());
        // gravar depois de corrompido recomeça limpo
        meter.record_at("2026-12-22", "p", 3, 4).unwrap();
        assert_eq!(UsageMeter::read(&path).days.len(), 1);
    }

    #[test]
    fn symlink_de_uso_e_ignorado() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("real.json");
        std::fs::write(&real, r#"{"days":{"2026-12-22":{"p":{"calls":9}}}}"#).unwrap();
        let link = d.path().join("usage.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(UsageMeter::read(&link).days.is_empty());
    }

    #[test]
    fn data_e_carimbo_locais() {
        let d = local_date();
        assert!(valid_date(&d), "{d}");
        let s = local_stamp();
        assert_eq!(s.len(), 14);
        assert!(s.bytes().all(|b| b.is_ascii_digit()));
    }
}
