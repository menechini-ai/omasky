//! Listagem somente leitura de pastas permitidas: só nome, tipo e tamanho; nunca abre arquivo.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::HandsError;

/// Máximo de itens devolvidos.
const MAX_ITEMS: usize = 200;
/// Máximo de entradas lidas do diretório antes de ordenar (limita memória).
const MAX_SCAN: usize = 20_000;
/// Máximo de caracteres de um nome na listagem.
const MAX_NAME: usize = 128;

fn refused() -> HandsError {
    HandsError::Failed("pasta não permitida".into())
}

/// Valida `path` contra a allowlist e devolve o caminho canônico.
/// Rejeita vazio, NUL, relativo e `..`; compara por componentes com as raízes canônicas.
pub fn resolve(path: &str, allow: &[PathBuf]) -> Result<PathBuf, HandsError> {
    if path.is_empty() || path.contains('\0') {
        return Err(refused());
    }
    let p = Path::new(path);
    if !p.is_absolute() || p.components().any(|c| c == Component::ParentDir) {
        return Err(refused());
    }
    let canonical = fs::canonicalize(p).map_err(|_| refused())?;
    let allowed = allow
        .iter()
        .filter_map(|root| fs::canonicalize(root).ok())
        .any(|root| canonical.starts_with(root));
    if allowed {
        Ok(canonical)
    } else {
        Err(refused())
    }
}

/// Caracteres que mudam a direção ou o aspecto do texto sem aparecer (categoria Cf) ou que
/// quebram linha (Zl, Zp): viram espaço, como os controles.
fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{2028}' | '\u{2029}'
        | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}'
        | '\u{FEFF}')
}

/// Nome seguro para exibir: sem aspas, controles, quebras nem formatação invisível, com
/// espaços seguidos colapsados e cortado em `MAX_NAME`.
fn sanitize_name(raw: &str) -> String {
    let mut out = String::new();
    let mut last_space = false;
    for c in raw.chars() {
        let space = c.is_control() || c.is_whitespace() || is_invisible(c) || c == '"' || c == '\'';
        if space {
            if !last_space && !out.is_empty() {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(c);
            last_space = false;
        }
        if out.chars().count() >= MAX_NAME {
            break;
        }
    }
    out.trim_end().to_string()
}

pub struct FolderLister;

impl FolderLister {
    /// Lista um nível de `path` (já dentro da allowlist): ordem estável por nome.
    pub fn list(path: &str, allow: &[PathBuf]) -> Result<String, HandsError> {
        let dir = resolve(path, allow)?;
        let read = fs::read_dir(&dir)
            .map_err(|_| HandsError::Failed("não foi possível listar a pasta".into()))?;
        // (nome, linha)
        let mut items: Vec<(String, String)> = Vec::new();
        for entry in read.flatten().take(MAX_SCAN) {
            let raw = entry.file_name();
            let Some(raw) = raw.to_str() else { continue };
            if raw.starts_with('.') {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            let name = sanitize_name(raw);
            let ft = meta.file_type();
            let line = if ft.is_symlink() {
                format!("link {name}")
            } else if ft.is_dir() {
                format!("dir {name}")
            } else if ft.is_file() {
                format!("file {name} {} bytes", meta.len())
            } else {
                format!("other {name}")
            };
            items.push((name, line));
        }
        items.sort();
        let lines: Vec<String> = items.into_iter().take(MAX_ITEMS).map(|i| i.1).collect();
        Ok(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    /// `tempdir/Downloads` real, devolvida já canônica junto com o tempdir dono.
    fn raiz() -> (TempDir, PathBuf) {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("Downloads");
        fs::create_dir(&root).unwrap();
        let root = fs::canonicalize(&root).unwrap();
        (tmp, root)
    }

    fn s(p: &Path) -> &str {
        p.to_str().unwrap()
    }

    fn lista(root: &Path, allow: &[PathBuf]) -> String {
        FolderLister::list(s(root), allow).expect("listagem")
    }

    /// Linhas da listagem que citam um nome com este prefixo.
    fn linhas<'a>(out: &'a str, prefixo: &str) -> Vec<&'a str> {
        out.lines().filter(|l| l.contains(prefixo)).collect()
    }

    // T7 (CA5)
    #[test]
    fn lista_200_itens_ordenados_sem_ocultos_e_sem_recursao() {
        let (_tmp, root) = raiz();
        for i in 0..250 {
            fs::write(root.join(format!("item_{i:03}")), b"x").unwrap();
        }
        fs::write(root.join(".oculto"), b"x").unwrap();
        fs::create_dir(root.join("sub_dir")).unwrap();
        fs::write(root.join("sub_dir/dentro_profundo"), b"x").unwrap();
        let allow = [root.clone()];

        let out = lista(&root, &allow);
        let itens = linhas(&out, "item_");
        assert_eq!(itens.len(), 200, "{out}");
        assert!(out.contains("item_000"), "{out}");
        assert!(out.contains("item_199"), "{out}");
        assert!(!out.contains("item_200"), "{out}");
        assert!(!out.contains(".oculto"), "{out}");
        assert!(!out.contains("dentro_profundo"), "{out}");
        assert_eq!(out, lista(&root, &allow), "ordem instável");
        let nomes: Vec<usize> = (0..200)
            .map(|i| out.find(&format!("item_{i:03}")).unwrap())
            .collect();
        assert!(nomes.windows(2).all(|w| w[0] < w[1]), "fora de ordem");
    }

    // T7 (CA5)
    #[test]
    fn listagem_traz_tipo_e_tamanho() {
        let (_tmp, root) = raiz();
        fs::write(root.join("arquivo_a"), b"12345").unwrap();
        fs::create_dir(root.join("pasta_b")).unwrap();
        let out = lista(&root, std::slice::from_ref(&root));
        let arq = linhas(&out, "arquivo_a");
        let dir = linhas(&out, "pasta_b");
        assert_eq!(arq.len(), 1, "{out}");
        assert_eq!(dir.len(), 1, "{out}");
        assert!(
            arq[0].contains("file") && arq[0].contains('5'),
            "{}",
            arq[0]
        );
        assert!(dir[0].contains("dir"), "{}", dir[0]);
    }

    // T8 (CA5)
    #[test]
    fn nunca_abre_arquivo_e_sanitiza_nomes() {
        let (_tmp, root) = raiz();
        let trancado = root.join("trancado");
        fs::write(&trancado, b"segredo").unwrap();
        fs::set_permissions(&trancado, fs::Permissions::from_mode(0o000)).unwrap();
        let estranho = "a\"b\nc";
        fs::write(root.join(estranho), b"x").unwrap();
        let longo = "x".repeat(250);
        fs::write(root.join(&longo), b"x").unwrap();

        let out = lista(&root, std::slice::from_ref(&root));
        assert!(
            out.contains("trancado"),
            "arquivo 0000 deve ser listado: {out}"
        );
        assert!(!out.contains("segredo"), "leu conteúdo: {out}");
        assert!(!out.contains("b\nc"), "quebra de linha crua: {out}");
        assert!(!out.contains('"'), "aspas cruas: {out}");
        assert!(!out.contains('\r'), "{out}");
        let maior_corrida = out
            .split(|c| c != 'x')
            .map(str::len)
            .max()
            .unwrap_or_default();
        assert!(
            (1..=128).contains(&maior_corrida),
            "nome cortado a 128: {maior_corrida}"
        );
    }

    // T9 (CA6)
    #[test]
    fn resolve_recusa_o_que_foge_da_allowlist() {
        let (tmp, root) = raiz();
        let allow = [root.clone()];
        fs::create_dir(tmp.path().join("Downloads2")).unwrap();
        fs::create_dir(tmp.path().join("fora")).unwrap();
        symlink(tmp.path().join("fora"), root.join("escape")).unwrap();
        let ruins = [
            format!("{}/../fora", s(&root)),
            format!("{}/sub/../../fora", s(&root)),
            "/etc".to_string(),
            "Downloads".to_string(),
            "relativo/x".to_string(),
            format!("{}\0x", s(&root)),
            s(&tmp.path().join("Downloads2")).to_string(),
            s(&root.join("escape")).to_string(),
            String::new(),
        ];
        for caminho in ruins {
            assert!(resolve(&caminho, &allow).is_err(), "{caminho:?}");
        }
    }

    // T9 (CA6)
    #[test]
    fn resolve_aceita_raiz_e_subpasta_real() {
        let (_tmp, root) = raiz();
        let allow = [root.clone()];
        fs::create_dir(root.join("sub")).unwrap();
        assert_eq!(resolve(s(&root), &allow).unwrap(), root);
        let sub = root.join("sub");
        assert_eq!(resolve(s(&sub), &allow).unwrap(), sub);
    }

    // T10 (CA6)
    #[test]
    fn symlink_para_fora_aparece_como_link_sem_tamanho() {
        let (_tmp, root) = raiz();
        symlink("/etc", root.join("atalho")).unwrap();
        let out = lista(&root, std::slice::from_ref(&root));
        let l = linhas(&out, "atalho");
        assert_eq!(l.len(), 1, "{out}");
        assert!(l[0].contains("link"), "{}", l[0]);
        assert!(
            !l[0].chars().any(|c| c.is_ascii_digit()),
            "link não tem tamanho: {}",
            l[0]
        );
        assert!(!out.contains("passwd"), "seguiu o link: {out}");
    }

    // T10 (CA6)
    #[test]
    fn raiz_inexistente_e_ignorada_e_allow_vazia_recusa_tudo() {
        let (tmp, root) = raiz();
        let fantasma = tmp.path().join("NaoExiste");
        let allow = [fantasma.clone(), root.clone()];
        assert!(FolderLister::list(s(&root), &allow).is_ok());
        assert!(FolderLister::list(s(&fantasma), &allow).is_err());
        assert!(FolderLister::list(s(&root), &[]).is_err());
        assert!(resolve(s(&root), &[]).is_err());
    }
}
