//! Frases fixas dos modos reunião e notas, em pt e en. Nunca carregam texto do usuário.

use omasky_intents::Lang;

fn pick(lang: Lang, pt: &'static str, en: &'static str) -> &'static str {
    match lang {
        Lang::PtBr => pt,
        Lang::EnUs => en,
    }
}

/// Falada ao entrar em `notes` por voz.
pub fn entered(lang: Lang) -> &'static str {
    pick(lang, "Modo notas ativado.", "Notes mode is on.")
}

/// Falada ao voltar a `normal` por voz.
pub fn normal(lang: Lang) -> &'static str {
    pick(lang, "Modo normal.", "Normal mode.")
}

/// Erro: o modo notas não está ligado na configuração.
pub fn notes_off(lang: Lang) -> &'static str {
    pick(
        lang,
        "as notas estão desligadas; ative [modes.notes] enabled = true no config.toml",
        "notes are off; set [modes.notes] enabled = true in config.toml",
    )
}

/// Erro: a pasta de notas não pôde ser usada.
pub fn notes_unavailable(lang: Lang) -> &'static str {
    pick(
        lang,
        "a pasta de notas não está disponível ou não é segura",
        "the notes folder is unavailable or not safe to use",
    )
}

/// Falada quando a nota passa do teto por linha.
pub fn line_too_long(lang: Lang) -> &'static str {
    pick(
        lang,
        "Nota longa demais; não foi salva.",
        "That note is too long; it was not saved.",
    )
}

/// Falada quando o arquivo do dia chegou ao teto.
pub fn day_full(lang: Lang) -> &'static str {
    pick(
        lang,
        "O arquivo de notas de hoje está cheio.",
        "Today's notes file is full.",
    )
}

/// Falada quando a gravação falha.
pub fn note_failed(lang: Lang) -> &'static str {
    pick(
        lang,
        "Não consegui salvar a nota.",
        "I couldn't save the note.",
    )
}

/// Erro: tarefas não rodam fora do modo normal.
pub fn tasks_blocked(lang: Lang) -> &'static str {
    pick(
        lang,
        "tarefas indisponíveis neste modo; use `omasky mode normal`",
        "tasks are unavailable in this mode; use `omasky mode normal`",
    )
}

/// Erro: fala pedida durante a reunião.
pub fn say_blocked(lang: Lang) -> &'static str {
    pick(
        lang,
        "a fala está indisponível no modo reunião",
        "speech is unavailable in meeting mode",
    )
}

/// Erro: os modos estão desligados na configuração.
pub fn modes_off(lang: Lang) -> &'static str {
    pick(
        lang,
        "modos desligados; ative [modes] enabled = true no config.toml",
        "modes are off; set [modes] enabled = true in config.toml",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use omasky_intents::Lang;

    #[test]
    fn frases_fixas_de_modo_nas_duas_linguas() {
        let fns: [fn(Lang) -> &'static str; 10] = [
            entered,
            normal,
            notes_off,
            notes_unavailable,
            line_too_long,
            day_full,
            note_failed,
            tasks_blocked,
            say_blocked,
            modes_off,
        ];
        assert_eq!(entered(Lang::PtBr), "Modo notas ativado.");
        assert_eq!(normal(Lang::PtBr), "Modo normal.");
        for f in fns {
            let (pt, en) = (f(Lang::PtBr), f(Lang::EnUs));
            assert!(!pt.is_empty() && !en.is_empty());
            assert_ne!(pt, en);
            for s in [pt, en] {
                assert!(!s.contains('{') && !s.contains('/'), "{s}");
            }
        }
    }
}
