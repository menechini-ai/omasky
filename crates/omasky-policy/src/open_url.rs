//! URL para abrir no navegador pela ferramenta `open_url` do agente `browser`.
//!
//! Só `http://` e `https://`, sem controle, espaço ou credenciais; argv fixo sem shell.

const MAX_URL_CHARS: usize = 500;

/// URL aceita: `http://` ou `https://`, 1 a 500 caracteres, sem controle/espaço,
/// aspas, barra invertida, `<`/`>`/crase, credenciais (`@` no host) nem host vazio.
pub fn valid_url(url: &str) -> bool {
    if url.is_empty() || url.chars().count() > MAX_URL_CHARS {
        return false;
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    let Some(rest) = rest else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    if url.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(c, '"' | '\'' | '<' | '>' | '\\' | '`')
    }) {
        return false;
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty()
        && !host.starts_with('.')
        && !host.ends_with('.')
        && !host.contains('@')
        && !host.chars().all(|c| c == '.')
}

/// Argv fixo para abrir a URL; erros nunca repetem o endereço.
pub fn open_url_argv(url: &str) -> Result<Vec<String>, String> {
    if !valid_url(url) {
        return Err("endereço inválido".to_string());
    }
    Ok(vec![
        "omarchy".to_string(),
        "launch".to_string(),
        "browser".to_string(),
        url.to_string(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aceita_http_e_https_bem_formados() {
        for url in [
            "https://example.com",
            "https://example.com/",
            "http://localhost:8080/admin?x=1#top",
            "https://pt.wikipedia.org/wiki/Café",
            "https://example.com/a%20b?q=x&y=2",
        ] {
            assert!(valid_url(url), "{url}");
            let argv = open_url_argv(url).unwrap();
            assert_eq!(argv.len(), 4, "{url}");
            assert_eq!(&argv[..3], ["omarchy", "launch", "browser"]);
            assert_eq!(argv[3], url);
        }
        assert!(valid_url(&format!("https://example.com/{}", "a".repeat(480))));
    }

    #[test]
    fn recusa_esquemas_enderecos_invalidos_sem_ecoar() {
        let longo = format!("https://example.com/{}", "a".repeat(600));
        for bad in [
            "",
            "http://",
            "https://",
            "https://.example.com",
            "https://example.com.",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,oi",
            "ftp://example.com",
            "https://user:pass@example.com",
            "https://exa mple.com",
            "https://example.com/a\nb",
            "https://example.com/SEGREDO\u{7}",
            "https://example.com/\"x\"",
            "https://example.com/<x>",
            "https://example.com/`id`",
            "https://example.com/\\x",
            longo.as_str(),
        ] {
            assert!(!valid_url(bad), "{bad:?}");
            let err = open_url_argv(bad).unwrap_err();
            assert_eq!(err, "endereço inválido");
            assert!(!err.contains("SEGREDO"), "{bad:?}: {err}");
            assert!(!err.contains("example.com"), "{bad:?}: {err}");
        }
    }
}
