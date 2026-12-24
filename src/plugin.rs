//! `omasky plugin install` e `omasky overlay install`: copiam uma pasta de `quickshell/` sem
//! sobrescrever nada que já exista no destino.

use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use omasky_core::config::data_dir;

const PLUGIN_ID: &str = "omasky.status";
const SETTINGS_PLUGIN_ID: &str = "omasky.settings";
const OVERLAY_ID: &str = "omasky.overlay";

/// O que se instala: o nome (nas mensagens) e o arquivo que prova que a pasta é válida.
struct Kit {
    kind: &'static str,
    id: &'static str,
    marker: &'static str,
    /// Extensões aceitas nos arquivos da raiz (`None`: qualquer uma).
    root_exts: Option<&'static [&'static str]>,
}

fn plugin_kit(id: &str) -> Result<Kit> {
    match id {
        PLUGIN_ID => Ok(Kit {
            kind: "plugin",
            id: PLUGIN_ID,
            marker: "manifest.json",
            root_exts: None,
        }),
        SETTINGS_PLUGIN_ID => Ok(Kit {
            kind: "plugin",
            id: SETTINGS_PLUGIN_ID,
            marker: "manifest.json",
            root_exts: None,
        }),
        _ => bail!("plugin desconhecido: '{id}' (use omasky.status ou omasky.settings)"),
    }
}
const OVERLAY: Kit = Kit {
    kind: "overlay",
    id: OVERLAY_ID,
    marker: "shell.qml",
    root_exts: Some(&["qml", "js", "json", "md", "txt"]),
};

/// Instala o plugin (`omasky.status` por padrão). Nunca sobrescreve um destino existente.
pub fn install(
    id: Option<&str>,
    from: Option<PathBuf>,
    dest: Option<PathBuf>,
    yes: bool,
) -> Result<()> {
    let kit = plugin_kit(id.unwrap_or(PLUGIN_ID))?;
    let dest = match dest {
        Some(d) => d,
        None => default_dest(kit.id)?,
    };
    install_kit(&kit, from, &dest, yes)?;
    println!("Plugin instalado em {}", dest.display());
    println!("Para ligar na barra: omarchy plugin enable {}", kit.id);
    Ok(())
}

/// Instala o renderizador do overlay em `data_dir()/overlay`. Nunca sobrescreve.
pub fn install_overlay(from: Option<PathBuf>, dest: Option<PathBuf>, yes: bool) -> Result<()> {
    let dest = dest.unwrap_or_else(|| data_dir().join("overlay"));
    install_kit(&OVERLAY, from, &dest, yes)?;
    println!("Overlay instalado em {}", dest.display());
    println!("Para ligar: [overlay] enabled = true no config.toml e `omasky overlay on`");
    Ok(())
}

fn install_kit(kit: &Kit, from: Option<PathBuf>, dest: &Path, yes: bool) -> Result<()> {
    let from = from.unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("quickshell")
            .join(kit.id)
    });

    if !from.is_dir() {
        bail!("a pasta do {} não existe: {}", kit.kind, from.display());
    }
    if !from.join(kit.marker).is_file() {
        bail!(
            "a pasta do {} não tem {}: {}",
            kit.kind,
            kit.marker,
            from.display()
        );
    }
    if dest.symlink_metadata().is_ok() {
        bail!(
            "o destino já existe e não será sobrescrito: {}",
            dest.display()
        );
    }
    let mut files = Vec::new();
    collect(&from, Path::new(""), kit.root_exts, &mut files)?;

    if !yes && !confirm(&from, dest)? {
        bail!("instalação cancelada");
    }

    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("não foi possível criar {}", parent.display()))?;
    let name = dest
        .file_name()
        .context("o destino precisa ter um nome de pasta")?
        .to_string_lossy();
    let tmp = parent.join(format!(".{name}.tmp-{}", std::process::id()));
    if let Err(e) = copy_all(&from, &tmp, &files) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, dest) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e).with_context(|| format!("não foi possível criar {}", dest.display()));
    }
    Ok(())
}

fn default_dest(id: &str) -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(x) => PathBuf::from(x),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME não está definido")?)
            .join(".config"),
    };
    Ok(base.join("omarchy").join("plugins").join(id))
}

/// Pergunta `[s/N]`; sem terminal, recusa.
fn confirm(from: &Path, dest: &Path) -> Result<bool> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        bail!("sem terminal para confirmar; use --yes");
    }
    print!("Copiar {} para {}? [s/N] ", from.display(), dest.display());
    std::io::stdout().flush()?;
    let mut line = String::new();
    stdin.lock().read_line(&mut line)?;
    Ok(matches!(line.trim().to_lowercase().as_str(), "s" | "sim"))
}

/// Lista os arquivos (caminhos relativos), pulando `tests/` na raiz e tudo cujo nome começa com
/// `.`; na raiz só entram as extensões de `root_exts`; symlink recusa tudo.
fn collect(
    root: &Path,
    rel: &Path,
    root_exts: Option<&[&str]>,
    files: &mut Vec<PathBuf>,
) -> Result<()> {
    for entry in fs::read_dir(root.join(rel))
        .with_context(|| format!("não foi possível ler {}", root.join(rel).display()))?
    {
        let entry = entry?;
        let rel_path = rel.join(entry.file_name());
        let at_root = rel.as_os_str().is_empty();
        if entry.file_name().to_string_lossy().starts_with('.')
            || (at_root && entry.file_name() == "tests")
        {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            bail!(
                "a fonte contém um link simbólico, recusado: {}",
                rel_path.display()
            );
        } else if kind.is_dir() {
            collect(root, &rel_path, root_exts, files)?;
        } else if kind.is_file() {
            let allowed = !at_root
                || root_exts.is_none_or(|exts| {
                    rel_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| exts.contains(&e))
                });
            if allowed {
                files.push(rel_path);
            }
        } else {
            bail!("tipo de arquivo não suportado: {}", rel_path.display());
        }
    }
    Ok(())
}

fn copy_all(from: &Path, to: &Path, files: &[PathBuf]) -> Result<()> {
    fs::create_dir(to).with_context(|| format!("não foi possível criar {}", to.display()))?;
    for rel in files {
        let target = to.join(rel);
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::copy(from.join(rel), &target)
            .with_context(|| format!("não foi possível copiar {}", rel.display()))?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644))?;
    }
    // Pastas com 0755, independente do umask e da fonte.
    set_dir_modes(to)?;
    Ok(())
}

fn set_dir_modes(dir: &Path) -> Result<()> {
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755))?;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            set_dir_modes(&entry.path())?;
        }
    }
    Ok(())
}
