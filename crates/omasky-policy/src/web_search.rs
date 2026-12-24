use omasky_intents::SearchScope;

const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// Percent-encoding por byte UTF-8: só `A-Za-z0-9-._~` passam; o resto vira `%XX` maiúsculo.
pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Termo válido: 1 a 100 caracteres, sem controle e não vazio depois do `trim`.
pub fn valid_query(query: &str) -> bool {
    let len = query.chars().count();
    (1..=100).contains(&len) && !query.trim().is_empty() && !query.chars().any(char::is_control)
}

/// URL fixa de cada escopo (sempre https).
fn search_base(scope: SearchScope) -> &'static str {
    match scope {
        SearchScope::Web => "https://www.google.com/search?q=",
        SearchScope::News => "https://www.google.com/search?tbm=nws&q=",
        SearchScope::Images => "https://www.google.com/search?tbm=isch&q=",
        SearchScope::Videos => "https://www.google.com/search?tbm=vid&q=",
        SearchScope::DuckDuckGo => "https://duckduckgo.com/?q=",
    }
}

/// Argv para abrir a pesquisa no navegador, sem shell. Erros nunca repetem o termo.
pub fn search_argv(scope: SearchScope, query: &str) -> Result<Vec<String>, String> {
    if !valid_query(query) {
        return Err("termo de pesquisa inválido".to_string());
    }
    let mut url = String::from(search_base(scope));
    url.push_str(&percent_encode(query));
    Ok(vec![
        "omarchy".to_string(),
        "launch".to_string(),
        "browser".to_string(),
        url,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    // T3 (CA2)
    #[test]
    fn percent_encode_so_unreserved_e_utf8() {
        assert_eq!(percent_encode("AZaz09-._~"), "AZaz09-._~");
        assert_eq!(percent_encode(" "), "%20");
        assert_eq!(
            percent_encode("&=?#/%+;\"'"),
            "%26%3D%3F%23%2F%25%2B%3B%22%27"
        );
        assert_eq!(percent_encode("café"), "caf%C3%A9");
        assert_eq!(percent_encode("😀"), "%F0%9F%98%80");
        assert_eq!(
            percent_encode("c++ & café?#/=%"),
            "c%2B%2B%20%26%20caf%C3%A9%3F%23%2F%3D%25"
        );
    }

    // T4 (CA2)
    #[test]
    fn search_argv_tabela_fixa_dos_cinco_escopos() {
        let argv = |scope, term| search_argv(scope, term).unwrap();
        let launch = |url: &str| {
            vec![
                "omarchy".to_string(),
                "launch".to_string(),
                "browser".to_string(),
                url.to_string(),
            ]
        };
        assert_eq!(
            argv(SearchScope::Web, "kubernetes"),
            launch("https://www.google.com/search?q=kubernetes")
        );
        assert_eq!(
            argv(SearchScope::News, "kubernetes"),
            launch("https://www.google.com/search?tbm=nws&q=kubernetes")
        );
        assert_eq!(
            argv(SearchScope::Images, "kubernetes"),
            launch("https://www.google.com/search?tbm=isch&q=kubernetes")
        );
        assert_eq!(
            argv(SearchScope::Videos, "kubernetes"),
            launch("https://www.google.com/search?tbm=vid&q=kubernetes")
        );
        assert_eq!(
            argv(SearchScope::DuckDuckGo, "kubernetes"),
            launch("https://duckduckgo.com/?q=kubernetes")
        );
    }

    // T5 (CA2)
    #[test]
    fn argv_de_termos_adversariais_e_sempre_url_https_escapada() {
        let permitido =
            |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~' | '%');
        for term in [
            "--new-window",
            "; rm -rf /",
            "https://evil.com",
            "$(id)",
            "`id`",
        ] {
            let argv = search_argv(SearchScope::Web, term)
                .unwrap_or_else(|e| panic!("{term:?} recusado: {e}"));
            assert_eq!(argv.len(), 4, "{term:?}");
            assert_eq!(argv[0], "omarchy", "{term:?}");
            assert_eq!(argv[1], "launch", "{term:?}");
            assert_eq!(argv[2], "browser", "{term:?}");
            assert!(argv[3].starts_with("https://"), "{term:?}: {}", argv[3]);
            let q = argv[3]
                .split_once("q=")
                .map(|(_, q)| q)
                .unwrap_or_else(|| panic!("{term:?}: sem q= em {}", argv[3]));
            assert!(!q.is_empty(), "{term:?}");
            assert!(
                q.chars().all(permitido),
                "{term:?}: trecho inseguro em {q:?}"
            );
            assert!(
                !argv[3].contains(' ') && !argv[3].contains(';'),
                "{term:?}: {}",
                argv[3]
            );
        }
    }

    // T14 (CA7)
    #[test]
    fn todo_char_ascii_e_termos_utf8_fixos_nunca_geram_url_insegura() {
        let permitido =
            |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~' | '%');
        let check = |term: &str| match search_argv(SearchScope::Web, term) {
            Err(_) => {}
            Ok(argv) => {
                assert_eq!(argv.len(), 4, "{term:?}");
                assert_eq!(argv[0], "omarchy", "{term:?}");
                assert_eq!(argv[1], "launch", "{term:?}");
                assert_eq!(argv[2], "browser", "{term:?}");
                assert!(argv[3].starts_with("https://"), "{term:?}: {}", argv[3]);
                let q = argv[3]
                    .split_once("q=")
                    .map(|(_, q)| q)
                    .unwrap_or_else(|| panic!("{term:?}: sem q= em {}", argv[3]));
                assert!(!q.is_empty(), "{term:?}");
                assert!(
                    q.chars().all(permitido),
                    "{term:?}: trecho inseguro em {q:?}"
                );
                assert!(!argv[3].contains(' '), "{term:?}: {}", argv[3]);
            }
        };
        for code in 0u8..=127 {
            let term = char::from(code).to_string();
            if code < 32 || code == 127 || code == b' ' {
                assert!(
                    search_argv(SearchScope::Web, &term).is_err(),
                    "ASCII {code} deveria ser recusado"
                );
            } else {
                check(&term);
            }
        }
        for term in [
            "café",
            "ação",
            "😀",
            "中文",
            "a\u{0301}",
            "\u{7}abc",
            "a\u{7}b",
            "a\u{0}b",
            "  ",
            "\u{200b}",
            "'; DROP TABLE users;--",
            "`id`",
            "$(id)",
            "../../etc/passwd",
            "https://exemplo.com/?a=1&b=2",
        ] {
            check(term);
        }
    }
}
