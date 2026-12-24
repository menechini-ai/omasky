//! Comandos locais: frases curtas e exatas que rodam sem chamar modelo de IA.
//!
//! A correspondência é sempre da frase inteira normalizada, nunca de uma palavra solta
//! dentro de uma frase maior. O que não casa segue para o modelo (fases seguintes).

use std::collections::HashMap;

use serde::Deserialize;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// Idioma de uma frase ou de uma resposta.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Default)]
pub enum Lang {
    #[default]
    #[serde(rename = "pt-BR")]
    PtBr,
    #[serde(rename = "en-US")]
    EnUs,
}

/// Palavras de ativação e cortesia removidas do começo da frase.
const PREFIXES: &[&[&str]] = &[
    &["ei"],
    &["oi"],
    &["ola"],
    &["hey"],
    &["oma"],
    &["omasky"],
    &["por", "favor"],
    &["pode"],
    &["poderia"],
    &["consegue"],
    &["vamos"],
    &["please"],
    &["can", "you"],
    &["could", "you"],
    &["would", "you"],
];
/// Cortesias removidas do fim da frase.
const SUFFIXES: &[&[&str]] = &[
    &["por", "favor"],
    &["please"],
    &["agora"],
    &["now"],
    &["ai"],
    &["ae"],
];
/// Artigos removidos em qualquer posição (a frase inteira precisa casar mesmo assim).
const ARTICLES: &[&str] = &["o", "a", "os", "as", "um", "uma", "the", "an"];

/// Minúsculas, sem acentos nem pontuação, um espaço entre palavras, sem ativação e cortesia.
pub fn normalize(text: &str) -> String {
    let plain: String = text
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let mut words: Vec<&str> = plain.split_whitespace().collect();
    strip(&mut words, PREFIXES, true);
    strip(&mut words, SUFFIXES, false);
    words.retain(|w| !ARTICLES.contains(w));
    words.join(" ")
}

fn strip(words: &mut Vec<&str>, patterns: &[&[&str]], front: bool) {
    loop {
        let hit = patterns.iter().find(|p| {
            words.len() > p.len()
                && if front {
                    words[..p.len()] == ***p
                } else {
                    words[words.len() - p.len()..] == ***p
                }
        });
        match hit {
            Some(p) if front => {
                words.drain(..p.len());
            }
            Some(p) => {
                let n = words.len() - p.len();
                words.truncate(n);
            }
            None => return,
        }
    }
}

/// Operação de desktop como dado puro. O `core` converte para o comando do Hyprland.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopOp {
    FocusWorkspace(u8),
    MoveWindowToWorkspace(u8),
    CloseWindow,
    ToggleFullscreen,
    ToggleMaximized,
    ToggleFloating,
    NextWorkspace,
    PreviousWorkspace,
}

/// Resposta a um pedido de confirmação.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    Unclear,
}

/// Classifica a frase inteira normalizada. Qualquer coisa fora das listas é `Unclear`.
pub fn confirmation(text: &str) -> Answer {
    match normalize(text).as_str() {
        "sim" | "confirmo" | "confirma" | "confirmar" | "confirm" | "confirmed" | "yes" => {
            Answer::Yes
        }
        "nao" | "cancela" | "cancelar" | "cancele" | "no" | "cancel" => Answer::No,
        _ => Answer::Unclear,
    }
}

/// Escopo de uma pesquisa na web extraída por frase local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchScope {
    Web,
    News,
    Images,
    Videos,
    DuckDuckGo,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Executa um programa com argumentos fixos (sem shell). `detach`: não espera terminar.
    Exec { argv: Vec<String>, detach: bool },
    /// Pesquisa na web pelo atalho local ou pela ferramenta `web_search`.
    WebSearch { scope: SearchScope, query: String },
    /// Para de ouvir; não executa nada no sistema.
    StopListening,
    /// Troca o modo do daemon. Só as intents embutidas de controle a criam.
    SetMode(ModeSwitch),
    /// Troca o modo de autonomia do daemon. Só as intents embutidas de controle a criam.
    SetAutonomy(AutonomySwitch),
    /// Ação no desktop (Hyprland), executada pelo `core`.
    Desktop(DesktopOp),
    /// Lê o texto da tela por OCR. Só as intents embutidas a criam; o `intents.toml` não.
    ReadScreen(ScreenTarget),
    /// Lista e lê o texto das janelas do workspace N (1 a 10). Só as intents embutidas a criam.
    ReadWorkspace(u8),
    /// Lê por OCR a janela visível cuja classe casa com o alias. Só as intents embutidas a criam.
    ReadWindow(WindowAlias),
    /// Lê a seleção primária (página). Só as intents embutidas a criam.
    ReadPage,
    /// Lê o painel do tmux. Só as intents embutidas a criam.
    ReadTmux,
    /// Digita texto na janela ativa ou no alias visível. Sempre exige confirmação.
    TypeText {
        text: String,
        alias: Option<WindowAlias>,
    },
    /// Envia um atalho da allowlist. Sempre exige confirmação.
    SendShortcut(Shortcut),
    /// Clica no texto único da janela ativa. Sempre exige confirmação.
    ClickText(String),
    /// Preenche um campo ao lado do rótulo. Sempre exige confirmação.
    FillField { field: String, value: String },
    /// Lista nome, tipo e tamanho de uma pasta conhecida. Só as intents embutidas a criam.
    ListFolder(FolderKey),
    /// Roda uma tarefa do catálogo do usuário pelo id. Sempre exige confirmação.
    RunTask(String),
}

/// Atalho de teclado da allowlist fechada.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Shortcut {
    Save,
    Undo,
    Redo,
    Copy,
    Paste,
    SelectAll,
    Cut,
}

impl Shortcut {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Save => "save",
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::Copy => "copy",
            Self::Paste => "paste",
            Self::SelectAll => "select_all",
            Self::Cut => "cut",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "save" => Some(Self::Save),
            "undo" => Some(Self::Undo),
            "redo" => Some(Self::Redo),
            "copy" => Some(Self::Copy),
            "paste" => Some(Self::Paste),
            "select_all" => Some(Self::SelectAll),
            "cut" => Some(Self::Cut),
            _ => None,
        }
    }
}

/// Modo pedido por uma frase de controle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeSwitch {
    Meeting,
    Notes,
    Normal,
}

/// Autonomia pedida por uma frase de controle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutonomySwitch {
    Confirm,
    DryRun,
    Guide,
}

/// Id de tarefa válido: 1 a 40 caracteres de `[a-z0-9_]`.
pub fn valid_task_id(id: &str) -> bool {
    (1..=40).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// O que capturar na leitura de tela.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenTarget {
    Screen,
    ActiveWindow,
}

/// Pasta conhecida que a voz pode pedir para listar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FolderKey {
    Downloads,
    Documents,
    Desktop,
    Pictures,
}

impl FolderKey {
    /// Nomes de diretório (minúsculos) que a chave aceita na raiz da allowlist.
    pub fn dir_names(self) -> &'static [&'static str] {
        match self {
            Self::Downloads => &["downloads"],
            Self::Documents => &["documents", "documentos"],
            Self::Desktop => &["desktop"],
            Self::Pictures => &["pictures", "imagens"],
        }
    }
}

/// App pedido por nome genérico ("navegador", "terminal", "editor").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAlias {
    Browser,
    Terminal,
    Editor,
}

impl WindowAlias {
    /// Classes exatas (minúsculas) que o alias aceita.
    pub fn classes(self) -> &'static [&'static str] {
        match self {
            Self::Browser => &[
                "firefox",
                "org.mozilla.firefox",
                "chromium",
                "google-chrome",
                "brave-browser",
                "zen",
                "vivaldi-stable",
                "microsoft-edge",
            ],
            Self::Terminal => &[
                "foot",
                "kitty",
                "alacritty",
                "ghostty",
                "xterm",
                "org.gnome.terminal",
            ],
            Self::Editor => &[
                "code",
                "com.microsoft.vscode",
                "cursor",
                "zed",
                "dev.zed.zed",
                "sublime_text",
                "gedit",
            ],
        }
    }
}

/// De onde vem o intent: embutido no binário ou definido pelo usuário.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Builtin,
    User,
}

#[derive(Debug, Clone)]
pub struct Intent {
    pub name: String,
    pub action: Action,
    origin: Origin,
    phrases: Vec<(Lang, String)>,
    reply_pt: String,
    reply_en: String,
}

impl Intent {
    /// Intent do usuário: frases já normalizadas; sem `reply`, valem "Pronto."/"Done.".
    pub fn user(
        name: &str,
        action: Action,
        lang: Lang,
        phrases: &[&str],
        reply: Option<&str>,
    ) -> Self {
        let phrase = |p: &&str| (lang, normalize(p));
        let say = |default: &str| reply.unwrap_or(default).to_string();
        Self {
            name: name.to_string(),
            action,
            origin: Origin::User,
            phrases: phrases.iter().map(phrase).collect(),
            reply_pt: say("Pronto."),
            reply_en: say("Done."),
        }
    }

    pub fn origin(&self) -> Origin {
        self.origin
    }

    /// Frase de controle: parada ou troca de modo, sempre embutida.
    pub fn is_control(&self) -> bool {
        self.origin == Origin::Builtin
            && matches!(self.action, Action::StopListening | Action::SetMode(_))
    }

    pub fn reply(&self, lang: Lang) -> &str {
        match lang {
            Lang::PtBr => &self.reply_pt,
            Lang::EnUs => &self.reply_en,
        }
    }

    pub fn phrases(&self) -> impl Iterator<Item = &(Lang, String)> {
        self.phrases.iter()
    }
}

/// Valida e normaliza uma frase do usuário (2 a 8 palavras, até 80 caracteres brutos).
/// Os erros não repetem o valor recebido.
pub fn validate_phrase(raw: &str) -> Result<String, String> {
    if raw.chars().count() > 80 {
        return Err("frase com mais de 80 caracteres".to_string());
    }
    if raw.split_whitespace().count() > 8 {
        return Err("frase com mais de 8 palavras".to_string());
    }
    let phrase = normalize(raw);
    match phrase.split_whitespace().count() {
        0 => return Err("frase vazia".to_string()),
        1 => return Err("frase de uma palavra; use ao menos 2".to_string()),
        2..=8 => {}
        _ => return Err("frase com mais de 8 palavras".to_string()),
    }
    if confirmation(&phrase) != Answer::Unclear {
        return Err("frase reservada para respostas de confirmação".to_string());
    }
    static BUILTIN: std::sync::OnceLock<Intents> = std::sync::OnceLock::new();
    if BUILTIN
        .get_or_init(Intents::builtin)
        .is_stop_phrase(&phrase)
    {
        return Err("frase reservada para parar de ouvir".to_string());
    }
    if BUILTIN
        .get_or_init(Intents::builtin)
        .find_control(&phrase)
        .is_some_and(|(i, _)| matches!(i.action, Action::SetMode(_)))
    {
        return Err("frase reservada para controle de modo".to_string());
    }
    if BUILTIN
        .get_or_init(Intents::builtin)
        .find_autonomy(&phrase)
        .is_some()
    {
        return Err("frase reservada para controle de autonomia".to_string());
    }
    Ok(phrase)
}

/// Número de workspace de 1 a 10, só com dígitos.
fn workspace_number(arg: &str) -> Result<u8, String> {
    let digits = !arg.is_empty() && arg.bytes().all(|b| b.is_ascii_digit());
    match arg.parse::<u8>() {
        Ok(n) if digits && (1..=10).contains(&n) => Ok(n),
        _ => Err("número de workspace deve ser de 1 a 10".to_string()),
    }
}

/// Gramática fechada das operações de desktop aceitas no `intents.toml`.
pub fn parse_desktop_op(text: &str) -> Result<DesktopOp, String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    match words.as_slice() {
        ["focus_workspace", n] => workspace_number(n).map(DesktopOp::FocusWorkspace),
        ["move_window_to_workspace", n] => {
            workspace_number(n).map(DesktopOp::MoveWindowToWorkspace)
        }
        ["close_window"] => Ok(DesktopOp::CloseWindow),
        ["toggle_fullscreen"] => Ok(DesktopOp::ToggleFullscreen),
        ["toggle_maximized"] => Ok(DesktopOp::ToggleMaximized),
        ["toggle_floating"] => Ok(DesktopOp::ToggleFloating),
        ["next_workspace"] => Ok(DesktopOp::NextWorkspace),
        ["previous_workspace"] => Ok(DesktopOp::PreviousWorkspace),
        _ => Err("operação de desktop desconhecida ou com argumentos inválidos".to_string()),
    }
}

pub struct Intents {
    list: Vec<Intent>,
    index: HashMap<String, (usize, Lang)>,
    /// Frases embutidas cobertas por um intent do usuário (para `find_with(.., false)`).
    shadowed: HashMap<String, (usize, Lang)>,
}

impl Intents {
    pub fn builtin() -> Self {
        Self::from_list(builtin_list())
    }

    /// Só vale para os embutidos: a duplicata é erro de programação, não de configuração.
    fn from_list(list: Vec<Intent>) -> Self {
        let mut index = HashMap::new();
        for (i, intent) in list.iter().enumerate() {
            for (lang, phrase) in &intent.phrases {
                let previous = index.insert(phrase.clone(), (i, *lang));
                assert!(
                    previous.is_none(),
                    "frase duplicada entre intents: {phrase}"
                );
            }
        }
        Self {
            list,
            index,
            shadowed: HashMap::new(),
        }
    }

    pub fn all(&self) -> &[Intent] {
        &self.list
    }

    fn is_stop_phrase(&self, phrase: &str) -> bool {
        self.index
            .get(phrase)
            .is_some_and(|(i, _)| self.list[*i].action == Action::StopListening)
    }

    /// Combina os embutidos com os do usuário. Devolve também os avisos e problemas.
    ///
    /// O usuário vence embutidas (com aviso). Um intent do usuário que repete frase de outro
    /// do usuário ou colide com `StopListening` é rejeitado inteiro, com um problema.
    pub fn with_user(user: Vec<Intent>) -> (Self, Vec<String>) {
        let mut all = Self::builtin();
        let mut messages = Vec::new();
        for intent in user {
            let mut overrides = Vec::new();
            let mut rejection = None;
            for (_, phrase) in &intent.phrases {
                match all.index.get(phrase) {
                    Some((i, _)) if all.list[*i].origin == Origin::User => {
                        rejection = Some("frase repetida em outro intent do usuário");
                    }
                    Some((i, _)) if all.list[*i].action == Action::StopListening => {
                        rejection = Some("frase reservada para parar de ouvir");
                    }
                    Some((i, _)) if matches!(all.list[*i].action, Action::SetMode(_)) => {
                        rejection = Some("frase reservada para controle de modo");
                    }
                    Some((i, _)) if matches!(all.list[*i].action, Action::SetAutonomy(_)) => {
                        rejection = Some("frase reservada para controle de autonomia");
                    }
                    Some(_) => overrides.push(phrase.clone()),
                    None => {}
                }
                if rejection.is_some() {
                    break;
                }
            }
            if let Some(reason) = rejection {
                messages.push(format!("intent '{}' ignorado: {reason}", intent.name));
                continue;
            }
            let position = all.list.len();
            for phrase in overrides {
                messages.push(format!(
                    "intent '{}' sobrescreve embutido em uma frase",
                    intent.name
                ));
                if let Some(old) = all.index.get(&phrase).copied() {
                    all.shadowed.insert(phrase, old);
                }
            }
            for (lang, phrase) in &intent.phrases {
                all.index.insert(phrase.clone(), (position, *lang));
            }
            all.list.push(intent);
        }
        (all, messages)
    }

    /// Como `find`, mas `allow_user = false` ignora os intents do usuário.
    pub fn find_with(&self, text: &str, allow_user: bool) -> Option<(&Intent, Lang)> {
        let key = normalize(text);
        let (i, lang) = self.index.get(&key)?;
        if allow_user || self.list[*i].origin == Origin::Builtin {
            return Some((&self.list[*i], *lang));
        }
        self.shadowed
            .get(&key)
            .map(|(i, lang)| (&self.list[*i], *lang))
    }

    /// Como `find`, mas só devolve frases de controle (parada e troca de modo).
    pub fn find_control(&self, text: &str) -> Option<(&Intent, Lang)> {
        self.find_with(text, false)
            .filter(|(intent, _)| intent.is_control())
    }

    /// Como `find_with(false)`, mas só devolve frases de controle de autonomia.
    pub fn find_autonomy(&self, text: &str) -> Option<(&Intent, Lang)> {
        self.find_with(text, false)
            .filter(|(intent, _)| matches!(intent.action, Action::SetAutonomy(_)))
    }

    /// Procura a frase inteira. `None` significa que a frase deve seguir para o modelo.
    pub fn find(&self, text: &str) -> Option<(&Intent, Lang)> {
        self.find_with(text, true)
    }

    /// Extrai uma pesquisa na web a partir dos prefixos fixos pt/en. Nunca usa regex nem
    /// reconstrói o termo: devolve o trecho original, preservando caixa e acento.
    pub fn find_web_search(&self, text: &str) -> Option<(SearchScope, String, Lang)> {
        let words = words(text);
        if words.is_empty() {
            return None;
        }
        let mut end = words.len();
        let mut web_suffix = false;
        loop {
            if let Some(p) = SEARCH_SUFFIXES
                .iter()
                .find(|p| end >= p.len() && seq_at(&words, end - p.len(), p))
            {
                end -= p.len();
                web_suffix = true;
                continue;
            }
            if let Some(p) = SUFFIXES
                .iter()
                .find(|p| end >= p.len() && seq_at(&words, end - p.len(), p))
            {
                end -= p.len();
                continue;
            }
            break;
        }
        if end == 0 {
            return None;
        }
        let first = words[0].key.as_str();
        let lang = match first {
            "search" => Lang::EnUs,
            "pesquisar" | "pesquisa" | "pesquise" | "buscar" | "busca" | "busque" => Lang::PtBr,
            _ => return None,
        };
        // Substantivo ("pesquisa X"): só com sufixo web, ou quando parece um pedido curto
        // ("pesquisa argocd"): até 4 palavras e a seguinte não é conector nem verbo comum
        // ("pesquisa de mercado...", "pesquisa mostra que...").
        if matches!(first, "pesquisa" | "busca") && !web_suffix && !short_noun_request(&words[..end])
        {
            return None;
        }
        let mut pos = 1;
        if lang == Lang::EnUs && seq_at(&words, pos, &["for"]) {
            pos += 1;
        }
        let mut scope = SearchScope::Web;
        let mut scoped = false;
        loop {
            if pos >= end {
                break;
            }
            let key = words[pos].key.as_str();
            if !scoped {
                let next = match key {
                    "noticias" | "news" => Some(SearchScope::News),
                    "imagens" | "images" => Some(SearchScope::Images),
                    "videos" => Some(SearchScope::Videos),
                    _ => None,
                };
                if let Some(next) = next {
                    scope = next;
                    scoped = true;
                    pos += 1;
                    continue;
                }
            }
            if matches!(key, "por" | "sobre" | "for") {
                pos += 1;
                continue;
            }
            break;
        }
        if pos >= end {
            return None;
        }
        let term = trim_term(&text[words[pos].start..words[end - 1].end]);
        if term.is_empty() {
            return None;
        }
        Some((scope, term.to_string(), lang))
    }

    /// Extrai "digite <texto> [no navegador/terminal/editor]" ou "type <texto> [in/on the alias]".
    pub fn find_type_text(&self, text: &str) -> Option<(String, Option<WindowAlias>, Lang)> {
        let all = words(text);
        let mut start = skip_leading_courtesy(&all, 0);
        let end = trim_trailing_courtesy(&all, all.len());
        if start >= end {
            return None;
        }
        let lang = match all[start].key.as_str() {
            "digite" | "digita" => Lang::PtBr,
            "type" => Lang::EnUs,
            _ => return None,
        };
        start += 1;
        if start >= end {
            return None;
        }
        let (content_end, alias) = strip_alias(&all, start, end, lang);
        let end = trim_trailing_courtesy(&all, content_end);
        if start >= end {
            return None;
        }
        let term = trim_term(&text[all[start].start..all[end - 1].end]);
        if term.is_empty() {
            return None;
        }
        Some((term.to_string(), alias, lang))
    }

    /// Extrai "clique em <texto>" ou "click [on] <texto>".
    pub fn find_click_text(&self, text: &str) -> Option<(String, Lang)> {
        let all = words(text);
        let mut start = skip_leading_courtesy(&all, 0);
        let end = trim_trailing_courtesy(&all, all.len());
        if start >= end {
            return None;
        }
        let lang = match all[start].key.as_str() {
            "clique" | "clica" => Lang::PtBr,
            "click" => Lang::EnUs,
            _ => return None,
        };
        start += 1;
        if start < end {
            let prep = match lang {
                Lang::PtBr => matches!(all[start].key.as_str(), "em" | "no" | "na"),
                Lang::EnUs => all[start].key == "on",
            };
            if prep {
                start += 1;
            }
        }
        if start >= end {
            return None;
        }
        let term = trim_term(&text[all[start].start..all[end - 1].end]);
        if term.is_empty() {
            return None;
        }
        Some((term.to_string(), lang))
    }

    /// Extrai "preencha <campo> com <valor>" ou "fill [in] <campo> with <valor>".
    pub fn find_fill_field(&self, text: &str) -> Option<(String, String, Lang)> {
        let all = words(text);
        let mut start = skip_leading_courtesy(&all, 0);
        let end = trim_trailing_courtesy(&all, all.len());
        if start >= end {
            return None;
        }
        let lang = match all[start].key.as_str() {
            "preencha" | "preenche" | "preencher" => Lang::PtBr,
            "fill" => Lang::EnUs,
            _ => return None,
        };
        start += 1;
        if lang == Lang::EnUs && start < end && all[start].key == "in" {
            start += 1;
        }
        let sep_key = match lang {
            Lang::PtBr => "com",
            Lang::EnUs => "with",
        };
        let sep = (start + 1..end.saturating_sub(1)).find(|&i| all[i].key == sep_key)?;
        if start >= sep {
            return None;
        }
        let field = trim_term(&text[all[start].start..all[sep - 1].end]);
        let value_end = trim_trailing_courtesy(&all, end);
        if sep + 1 >= value_end {
            return None;
        }
        let value = trim_term(&text[all[sep + 1].start..all[value_end - 1].end]);
        if field.is_empty() || value.is_empty() {
            return None;
        }
        Some((field.to_string(), value.to_string(), lang))
    }
}

fn skip_leading_courtesy(words: &[Word], mut pos: usize) -> usize {
    loop {
        let Some(p) = PREFIXES.iter().find(|p| {
            pos + p.len() < words.len()
                && words[pos..pos + p.len()]
                    .iter()
                    .zip(p.iter())
                    .all(|(w, k)| w.key == *k)
        }) else {
            return pos;
        };
        pos += p.len();
    }
}

fn trim_trailing_courtesy(words: &[Word], mut end: usize) -> usize {
    loop {
        let Some(p) = SUFFIXES.iter().find(|p| {
            end > p.len()
                && words[end - p.len()..end]
                    .iter()
                    .zip(p.iter())
                    .all(|(w, k)| w.key == *k)
        }) else {
            return end;
        };
        end -= p.len();
    }
}

fn strip_alias(
    words: &[Word],
    start: usize,
    end: usize,
    lang: Lang,
) -> (usize, Option<WindowAlias>) {
    let pt: &[(&[&str], WindowAlias)] = &[
        (&["no", "navegador"], WindowAlias::Browser),
        (&["na", "navegador"], WindowAlias::Browser),
        (&["no", "terminal"], WindowAlias::Terminal),
        (&["na", "terminal"], WindowAlias::Terminal),
        (&["no", "editor"], WindowAlias::Editor),
        (&["na", "editor"], WindowAlias::Editor),
    ];
    let en: &[(&[&str], WindowAlias)] = &[
        (&["in", "the", "browser"], WindowAlias::Browser),
        (&["on", "the", "browser"], WindowAlias::Browser),
        (&["in", "the", "terminal"], WindowAlias::Terminal),
        (&["on", "the", "terminal"], WindowAlias::Terminal),
        (&["in", "the", "editor"], WindowAlias::Editor),
        (&["on", "the", "editor"], WindowAlias::Editor),
        (&["in", "browser"], WindowAlias::Browser),
        (&["on", "browser"], WindowAlias::Browser),
        (&["in", "terminal"], WindowAlias::Terminal),
        (&["on", "terminal"], WindowAlias::Terminal),
        (&["in", "editor"], WindowAlias::Editor),
        (&["on", "editor"], WindowAlias::Editor),
    ];
    let patterns = match lang {
        Lang::PtBr => pt,
        Lang::EnUs => en,
    };
    for (pat, alias) in patterns {
        let n = pat.len();
        if end >= start + n
            && words[end - n..end]
                .iter()
                .zip(pat.iter())
                .all(|(w, k)| w.key == *k)
        {
            return (end - n, Some(*alias));
        }
    }
    (end, None)
}

/// "pesquisa argocd", "busca bolo de cenoura": o substantivo seguido de um termo curto.
fn short_noun_request(words: &[Word]) -> bool {
    const NOT_A_TERM: &[&str] = &[
        "de", "da", "do", "das", "dos", "e", "que", "com", "para", "em", "no", "na", "nos", "nas",
        "foi", "era", "eh", "mostra", "mostrou", "indica", "indicou", "diz", "disse", "aponta",
        "apontou", "revela", "revelou", "deu", "ficou", "esta", "estava", "sera", "tem", "teve",
        "um", "uma", "o", "a", "os", "as",
    ];
    words.len() >= 2
        && words.len() <= 5
        && !NOT_A_TERM.contains(&words[1].key.as_str())
}

/// Apara espaços e pontuação de frase nas pontas, preservando pontuação interna.
fn trim_term(term: &str) -> &str {
    term.trim_matches(|c: char| c.is_whitespace() || matches!(c, '.' | ',' | ';' | ':' | '!' | '?'))
}

const SEARCH_SUFFIXES: &[&[&str]] = &[
    &["na", "web"],
    &["na", "internet"],
    &["on", "the", "web"],
    &["online"],
];

struct Word {
    start: usize,
    end: usize,
    key: String,
}

fn word_key(text: &str) -> String {
    text.nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn words(text: &str) -> Vec<Word> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            if let Some(s) = start.take() {
                out.push(Word {
                    start: s,
                    end: i,
                    key: word_key(&text[s..i]),
                });
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        out.push(Word {
            start: s,
            end: text.len(),
            key: word_key(&text[s..]),
        });
    }
    out
}

fn seq_at(words: &[Word], at: usize, keys: &[&str]) -> bool {
    at + keys.len() <= words.len()
        && words[at..at + keys.len()]
            .iter()
            .zip(keys)
            .all(|(w, key)| w.key == *key)
}

fn combos(verbs: &[&str], objects: &[&str]) -> Vec<String> {
    verbs
        .iter()
        .flat_map(|v| objects.iter().map(move |o| format!("{v} {o}")))
        .collect()
}

fn exec(argv: &[&str], detach: bool) -> Action {
    Action::Exec {
        argv: argv.iter().map(|s| s.to_string()).collect(),
        detach,
    }
}

fn intent(
    name: &'static str,
    action: Action,
    pt: Vec<String>,
    en: Vec<String>,
    replies: (&'static str, &'static str),
) -> Intent {
    let phrases = pt
        .into_iter()
        .map(|p| (Lang::PtBr, normalize(&p)))
        .chain(en.into_iter().map(|p| (Lang::EnUs, normalize(&p))))
        .collect();
    Intent {
        name: name.to_string(),
        action,
        origin: Origin::Builtin,
        phrases,
        reply_pt: replies.0.to_string(),
        reply_en: replies.1.to_string(),
    }
}

fn list(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

const WS_PT: [&str; 10] = [
    "", "dois", "tres", "quatro", "cinco", "seis", "sete", "oito", "nove", "dez",
];
const WS_EN: [&str; 10] = [
    "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
];
const FOCUS_NAMES: [&str; 10] = [
    "workspace_1",
    "workspace_2",
    "workspace_3",
    "workspace_4",
    "workspace_5",
    "workspace_6",
    "workspace_7",
    "workspace_8",
    "workspace_9",
    "workspace_10",
];
const MOVE_NAMES: [&str; 10] = [
    "mover_janela_1",
    "mover_janela_2",
    "mover_janela_3",
    "mover_janela_4",
    "mover_janela_5",
    "mover_janela_6",
    "mover_janela_7",
    "mover_janela_8",
    "mover_janela_9",
    "mover_janela_10",
];

/// Frases "<verbo> <N>" para N de 1 a 10, com dígitos e por extenso ("um" fica de fora).
fn numbered(verbs: &[&str], words: &[&str; 10], n: usize) -> Vec<String> {
    let mut forms = vec![(n + 1).to_string()];
    if !words[n].is_empty() {
        forms.push(words[n].to_string());
    }
    verbs
        .iter()
        .flat_map(|v| forms.iter().map(move |f| format!("{v} {f}")))
        .collect()
}

const READ_WS_NAMES: [&str; 10] = [
    "ler_workspace_1",
    "ler_workspace_2",
    "ler_workspace_3",
    "ler_workspace_4",
    "ler_workspace_5",
    "ler_workspace_6",
    "ler_workspace_7",
    "ler_workspace_8",
    "ler_workspace_9",
    "ler_workspace_10",
];

/// "analisa workspace N" e variantes; a frase só casa com o número (nunca do foco).
fn read_workspace_intents() -> Vec<Intent> {
    (0..10usize)
        .map(|n| {
            intent(
                READ_WS_NAMES[n],
                // `n` é 0..10, então `n + 1` cabe em u8.
                Action::ReadWorkspace((n + 1) as u8),
                // "analisar o workspace N" vira "analisar workspace N" no `normalize`.
                numbered(
                    &[
                        "analisa workspace",
                        "analisar workspace",
                        "analise workspace",
                        "o que tem no workspace",
                        "leia tela do workspace",
                        "ler tela do workspace",
                        "analisa tela do workspace",
                        "analise tela do workspace",
                        "analisar tela do workspace",
                    ],
                    &WS_PT,
                    n,
                ),
                numbered(
                    &[
                        "analyze workspace",
                        "analyse workspace",
                        "what is in workspace",
                        "what is on workspace",
                        "read screen of workspace",
                        "read screen in workspace",
                        "analyze screen of workspace",
                    ],
                    &WS_EN,
                    n,
                ),
                ("Analisando o workspace.", "Analyzing the workspace."),
            )
        })
        .collect()
}

fn read_window_intents() -> Vec<Intent> {
    let alias = |name, a, pt: &[&str], en: &[&str], say| {
        intent(name, Action::ReadWindow(a), list(pt), list(en), say)
    };
    vec![
        alias(
            "ler_janela_navegador",
            WindowAlias::Browser,
            &[
                "analisa o navegador",
                "analisar o navegador",
                "analise o navegador",
            ],
            &["analyze the browser", "analyse the browser"],
            ("Analisando o navegador.", "Analyzing the browser."),
        ),
        alias(
            "ler_janela_terminal",
            WindowAlias::Terminal,
            &[
                "analisa o terminal",
                "analisar o terminal",
                "analise o terminal",
            ],
            &["analyze the terminal", "analyse the terminal"],
            ("Analisando o terminal.", "Analyzing the terminal."),
        ),
        alias(
            "ler_janela_editor",
            WindowAlias::Editor,
            &["analisa o editor", "analisar o editor", "analise o editor"],
            &["analyze the editor", "analyse the editor"],
            ("Analisando o editor.", "Analyzing the editor."),
        ),
    ]
}

fn new_read_intents() -> Vec<Intent> {
    vec![
        intent(
            "ler_pagina",
            Action::ReadPage,
            list(&["leia a página", "ler a página"]),
            list(&["read the page"]),
            ("Lendo a página.", "Reading the page."),
        ),
        intent(
            "ler_tmux",
            Action::ReadTmux,
            list(&["leia o tmux", "ler o tmux"]),
            list(&["read tmux"]),
            ("Lendo o tmux.", "Reading tmux."),
        ),
    ]
}

fn shortcut_intents() -> Vec<Intent> {
    let entries: [(&str, Shortcut, &[&str], &[&str]); 7] = [
        (
            "atalho_salvar",
            Shortcut::Save,
            &["salvar", "salva", "salve"],
            &["save"],
        ),
        (
            "atalho_desfazer",
            Shortcut::Undo,
            &["desfazer", "desfaz"],
            &["undo"],
        ),
        (
            "atalho_refazer",
            Shortcut::Redo,
            &["refazer", "refaz"],
            &["redo"],
        ),
        (
            "atalho_copiar",
            Shortcut::Copy,
            &["copiar", "copia", "copie"],
            &["copy"],
        ),
        (
            "atalho_colar",
            Shortcut::Paste,
            &["colar", "cola", "cole"],
            &["paste"],
        ),
        (
            "atalho_selecionar_tudo",
            Shortcut::SelectAll,
            &["selecionar tudo", "seleciona tudo", "selecione tudo"],
            &["select all"],
        ),
        (
            "atalho_recortar",
            Shortcut::Cut,
            &["recortar", "recorta", "recorte", "cortar"],
            &["cut"],
        ),
    ];
    entries
        .iter()
        .map(|(name, shortcut, pt, en)| {
            intent(
                name,
                Action::SendShortcut(*shortcut),
                list(pt),
                list(en),
                ("Pronto.", "Done."),
            )
        })
        .collect()
}

fn list_folder_intents() -> Vec<Intent> {
    let folder = |name, k, pt: &[&str], en: &[&str], say| {
        intent(name, Action::ListFolder(k), list(pt), list(en), say)
    };
    vec![
        folder(
            "listar_downloads",
            FolderKey::Downloads,
            &["o que tem em downloads", "o que tem na pasta downloads"],
            &["what is in downloads", "what is in the downloads folder"],
            ("Listando Downloads.", "Listing Downloads."),
        ),
        folder(
            "listar_documentos",
            FolderKey::Documents,
            &["o que tem em documentos", "o que tem na pasta documentos"],
            &["what is in documents", "what is in the documents folder"],
            ("Listando Documentos.", "Listing Documents."),
        ),
        folder(
            "listar_desktop",
            FolderKey::Desktop,
            &["o que tem em desktop", "o que tem na area de trabalho"],
            &["what is in desktop", "what is on the desktop"],
            ("Listando o Desktop.", "Listing the Desktop."),
        ),
        folder(
            "listar_imagens",
            FolderKey::Pictures,
            &["o que tem em imagens", "o que tem na pasta imagens"],
            &["what is in pictures", "what is in the pictures folder"],
            ("Listando Imagens.", "Listing Pictures."),
        ),
    ]
}

fn workspace_intents() -> Vec<Intent> {
    let mut out = Vec::new();
    for n in 0..10usize {
        // `n` é 0..10, então `n + 1` cabe em u8.
        let ws = (n + 1) as u8;
        out.push(intent(
            FOCUS_NAMES[n],
            Action::Desktop(DesktopOp::FocusWorkspace(ws)),
            numbered(
                &[
                    "ir para workspace",
                    "va para workspace",
                    "ir para area de trabalho",
                ],
                &WS_PT,
                n,
            ),
            numbered(&["go to workspace", "switch to workspace"], &WS_EN, n),
            ("Pronto.", "Done."),
        ));
        out.push(intent(
            MOVE_NAMES[n],
            Action::Desktop(DesktopOp::MoveWindowToWorkspace(ws)),
            numbered(
                &["mover janela para workspace", "mande janela para workspace"],
                &WS_PT,
                n,
            ),
            numbered(
                &["move window to workspace", "send window to workspace"],
                &WS_EN,
                n,
            ),
            ("Pronto.", "Done."),
        ));
    }
    out
}

fn desktop_intents() -> Vec<Intent> {
    let mut v = workspace_intents();
    let simple = [
        (
            "fechar_janela",
            DesktopOp::CloseWindow,
            list(&["fechar janela", "fecha janela", "feche janela"]),
            list(&["close window"]),
            ("Fechando a janela.", "Closing the window."),
        ),
        (
            "tela_cheia",
            DesktopOp::ToggleFullscreen,
            list(&["tela cheia"]),
            list(&["fullscreen", "full screen"]),
            ("Pronto.", "Done."),
        ),
        (
            "maximizar",
            DesktopOp::ToggleMaximized,
            list(&["maximizar", "maximiza", "maximize janela"]),
            list(&["maximize", "maximize window"]),
            ("Pronto.", "Done."),
        ),
        (
            "alternar_flutuante",
            DesktopOp::ToggleFloating,
            list(&["alternar flutuante", "janela flutuante"]),
            list(&["toggle floating", "floating window"]),
            ("Pronto.", "Done."),
        ),
        (
            "workspace_proximo",
            DesktopOp::NextWorkspace,
            list(&["proximo workspace", "workspace seguinte"]),
            list(&["next workspace"]),
            ("Pronto.", "Done."),
        ),
        (
            "workspace_anterior",
            DesktopOp::PreviousWorkspace,
            list(&["workspace anterior", "anterior workspace"]),
            list(&["previous workspace", "prev workspace"]),
            ("Pronto.", "Done."),
        ),
    ];
    for (name, op, pt, en, replies) in simple {
        v.push(intent(name, Action::Desktop(op), pt, en, replies));
    }
    v
}

fn builtin_list() -> Vec<Intent> {
    let mut all = base_list();
    all.extend(desktop_intents());
    all.extend(screen_intents());
    all.extend(read_workspace_intents());
    all.extend(read_window_intents());
    all.extend(new_read_intents());
    all.extend(shortcut_intents());
    all.extend(list_folder_intents());
    all.extend(mode_intents());
    all.extend(autonomy_intents());
    all
}

fn autonomy_intents() -> Vec<Intent> {
    let switch = |name, mode, pt: &[&str], en: &[&str]| {
        intent(
            name,
            Action::SetAutonomy(mode),
            list(pt),
            list(en),
            ("Pronto.", "Done."),
        )
    };
    vec![
        switch(
            "modo_simulacao",
            AutonomySwitch::DryRun,
            &["modo simulacao"],
            &["dry run mode"],
        ),
        switch(
            "modo_guia",
            AutonomySwitch::Guide,
            &["modo guia"],
            &["guide mode"],
        ),
        switch(
            "modo_confirmar",
            AutonomySwitch::Confirm,
            &["modo confirmar"],
            &["confirm mode"],
        ),
    ]
}

fn mode_intents() -> Vec<Intent> {
    let switch = |name, mode, pt: &[&str], en: &[&str]| {
        intent(
            name,
            Action::SetMode(mode),
            list(pt),
            list(en),
            ("Pronto.", "Done."),
        )
    };
    vec![
        switch(
            "modo_reuniao",
            ModeSwitch::Meeting,
            &[
                "modo reunião",
                "entrar no modo reunião",
                "entrar em modo reunião",
                "ativar modo reunião",
                "iniciar modo reunião",
            ],
            &[
                "meeting mode",
                "enter meeting mode",
                "start meeting mode",
                "activate meeting mode",
            ],
        ),
        switch(
            "modo_notas",
            ModeSwitch::Notes,
            &[
                "modo notas",
                "modo de notas",
                "entrar no modo notas",
                "ativar modo notas",
                "iniciar modo notas",
            ],
            &[
                "notes mode",
                "note taking mode",
                "enter notes mode",
                "start notes mode",
            ],
        ),
        switch(
            "modo_normal",
            ModeSwitch::Normal,
            &[
                "modo normal",
                "sair do modo",
                "sair do modo reunião",
                "sair do modo notas",
                "voltar ao modo normal",
            ],
            &[
                "normal mode",
                "exit mode",
                "leave mode",
                "exit meeting mode",
                "exit notes mode",
                "back to normal mode",
            ],
        ),
    ]
}

fn screen_intents() -> Vec<Intent> {
    vec![
        intent(
            "ler_tela",
            Action::ReadScreen(ScreenTarget::Screen),
            // "ler tela" já é "ler a tela" depois do `normalize` (artigos saem).
            list(&["leia a tela", "ler a tela", "o que está na tela"]),
            list(&["read the screen", "what is on the screen"]),
            ("Lendo a tela.", "Reading the screen."),
        ),
        intent(
            "ler_janela_ativa",
            Action::ReadScreen(ScreenTarget::ActiveWindow),
            list(&[
                "leia a janela ativa",
                "ler a janela ativa",
                "o que está na janela",
                "analisa a janela",
                "analisar a janela",
                "analise a janela",
                "leia o terminal",
                "ler o terminal",
                "o que tem no terminal",
            ]),
            list(&["read the active window", "what is in this window"]),
            ("Lendo a janela ativa.", "Reading the active window."),
        ),
    ]
}

fn base_list() -> Vec<Intent> {
    let abrir = ["abrir", "abre", "abra", "iniciar", "inicia", "inicie"];
    let open = ["open", "launch", "start"];
    vec![
        intent(
            "abrir_terminal",
            exec(&["omarchy", "launch", "terminal"], true),
            combos(&abrir, &["terminal", "novo terminal", "console"]),
            combos(&open, &["terminal", "new terminal", "console"]),
            ("Abrindo o terminal.", "Opening the terminal."),
        ),
        intent(
            "abrir_navegador",
            exec(&["omarchy", "launch", "browser"], true),
            combos(&abrir, &["navegador", "browser"]),
            combos(&open, &["browser", "web browser", "navegador"]),
            ("Abrindo o navegador.", "Opening the browser."),
        ),
        intent(
            "abrir_arquivos",
            exec(&["omarchy", "launch", "files"], true),
            combos(
                &abrir,
                &[
                    "arquivos",
                    "gerenciador de arquivos",
                    "explorador de arquivos",
                ],
            ),
            combos(&open, &["files", "file manager", "file explorer"]),
            ("Abrindo os arquivos.", "Opening files."),
        ),
        intent(
            "volume_aumentar",
            exec(&["omarchy", "audio", "output", "volume", "raise"], false),
            [
                combos(
                    &["aumentar", "aumenta", "aumente", "subir", "sobe", "suba"],
                    &["volume"],
                ),
                list(&["mais volume", "volume mais"]),
            ]
            .concat(),
            list(&[
                "volume up",
                "raise volume",
                "increase volume",
                "turn up volume",
                "louder",
            ]),
            ("Volume aumentado.", "Volume up."),
        ),
        intent(
            "volume_diminuir",
            exec(&["omarchy", "audio", "output", "volume", "lower"], false),
            [
                combos(
                    &[
                        "diminuir", "diminui", "diminua", "abaixar", "abaixa", "abaixe", "baixar",
                        "baixa", "baixe", "reduzir", "reduza",
                    ],
                    &["volume"],
                ),
                list(&["menos volume"]),
            ]
            .concat(),
            list(&[
                "volume down",
                "lower volume",
                "decrease volume",
                "reduce volume",
                "turn down volume",
                "quieter",
            ]),
            ("Volume diminuído.", "Volume down."),
        ),
        intent(
            "silenciar",
            exec(
                &["omarchy", "audio", "output", "volume", "mute-toggle"],
                false,
            ),
            list(&[
                "silenciar",
                "silencia",
                "silencie",
                "mutar",
                "muta",
                "silenciar audio",
                "silencie audio",
                "desmutar",
            ]),
            list(&["mute", "unmute", "mute audio", "toggle mute"]),
            ("Pronto.", "Done."),
        ),
        intent(
            "brilho_aumentar",
            exec(&["omarchy", "brightness", "display", "+10%"], false),
            [
                combos(&["aumentar", "aumenta", "aumente"], &["brilho"]),
                list(&["mais brilho"]),
            ]
            .concat(),
            list(&[
                "brightness up",
                "increase brightness",
                "raise brightness",
                "brighter",
            ]),
            ("Brilho aumentado.", "Brightness up."),
        ),
        intent(
            "brilho_diminuir",
            exec(&["omarchy", "brightness", "display", "10%-"], false),
            [
                combos(
                    &[
                        "diminuir", "diminui", "diminua", "reduzir", "reduza", "baixar", "baixe",
                    ],
                    &["brilho"],
                ),
                list(&["menos brilho"]),
            ]
            .concat(),
            list(&[
                "brightness down",
                "decrease brightness",
                "lower brightness",
                "reduce brightness",
                "dimmer",
            ]),
            ("Brilho diminuído.", "Brightness down."),
        ),
        intent(
            "bloquear_tela",
            exec(&["omarchy", "system", "lock"], true),
            combos(
                &["bloquear", "bloqueia", "bloqueie", "travar", "trave"],
                &["tela"],
            ),
            list(&["lock screen", "lock computer", "lock"]),
            ("Bloqueando a tela.", "Locking the screen."),
        ),
        intent(
            "captura_de_tela",
            exec(&["omarchy", "capture", "screenshot"], true),
            [
                combos(
                    &["fazer", "faz", "tirar", "tira", "tire"],
                    &[
                        "captura de tela",
                        "captura",
                        "print",
                        "print da tela",
                        "screenshot",
                    ],
                ),
                list(&["captura de tela"]),
            ]
            .concat(),
            list(&[
                "take screenshot",
                "screenshot",
                "capture screen",
                "take screen capture",
            ]),
            ("Captura de tela.", "Screenshot."),
        ),
        intent(
            "parar_de_ouvir",
            Action::StopListening,
            list(&[
                "parar de ouvir",
                "para de ouvir",
                "pare de ouvir",
                "parar escuta",
                "chega",
                "cancelar",
                "cancela",
                "cancele",
            ]),
            list(&["stop listening", "cancel", "never mind", "nevermind"]),
            ("Parei de ouvir.", "Stopped listening."),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(text: &str) -> Option<String> {
        // `builtin()` por chamada é barato e evita estado global nos testes.
        let intents = Intents::builtin();
        intents.find(text).map(|(i, _)| i.name.clone())
    }

    #[test]
    fn cortesia_e_ativacao_sao_ignoradas() {
        assert_eq!(
            name("Por favor, abra o terminal").as_deref(),
            Some("abrir_terminal")
        );
        assert_eq!(
            name("Oma, abre o terminal!").as_deref(),
            Some("abrir_terminal")
        );
        assert_eq!(
            name("Can you open the terminal please").as_deref(),
            Some("abrir_terminal")
        );
        assert_eq!(name("ABRIR NAVEGADOR.").as_deref(), Some("abrir_navegador"));
    }

    #[test]
    fn acentos_nao_importam() {
        assert_eq!(name("Silenciar áudio").as_deref(), Some("silenciar"));
        assert_eq!(name("diminua o brilho").as_deref(), Some("brilho_diminuir"));
    }

    #[test]
    fn idioma_e_reportado() {
        let intents = Intents::builtin();
        assert_eq!(intents.find("lock screen").unwrap().1, Lang::EnUs);
        assert_eq!(intents.find("bloquear a tela").unwrap().1, Lang::PtBr);
    }

    #[test]
    fn frase_longa_com_palavra_conhecida_vai_para_o_modelo() {
        assert_eq!(
            name("Me explique como abrir o terminal e qual a diferença entre os shells"),
            None
        );
        assert_eq!(name("abrir o terminal e o navegador"), None);
        assert_eq!(name("não quero abrir o terminal"), None);
    }

    #[test]
    fn palavra_isolada_nao_casa() {
        assert_eq!(name("terminal"), None);
        assert_eq!(name("volume"), None);
        assert_eq!(name(""), None);
        assert_eq!(name("por favor"), None);
    }

    #[test]
    fn nao_ha_frase_duplicada() {
        // `from_list` entra em pânico em duplicatas.
        let _ = Intents::builtin();
    }

    #[test]
    fn parar_de_ouvir_nao_executa_nada() {
        let intents = Intents::builtin();
        let (i, _) = intents.find("para de ouvir").unwrap();
        assert_eq!(i.action, Action::StopListening);
    }

    fn op(text: &str) -> Option<DesktopOp> {
        match Intents::builtin().find(text) {
            Some((i, _)) => match i.action {
                Action::Desktop(op) => Some(op),
                _ => None,
            },
            None => None,
        }
    }

    // T3
    #[test]
    fn ir_para_workspace_n() {
        assert_eq!(
            op("ir para o workspace 3"),
            Some(DesktopOp::FocusWorkspace(3))
        );
        assert_eq!(op("go to workspace 3"), Some(DesktopOp::FocusWorkspace(3)));
        assert_eq!(
            op("go to workspace 10"),
            Some(DesktopOp::FocusWorkspace(10))
        );
        assert_eq!(
            op("ir para o workspace dois"),
            Some(DesktopOp::FocusWorkspace(2))
        );
        assert_eq!(
            op("go to workspace ten"),
            Some(DesktopOp::FocusWorkspace(10))
        );
        assert_eq!(
            op("ir para o workspace 1"),
            Some(DesktopOp::FocusWorkspace(1))
        );
    }

    #[test]
    fn workspace_invalido_nao_casa() {
        for frase in [
            "ir para o workspace 11",
            "workspace 11",
            "workspace",
            "workspace 0",
            "ir para o workspace",
            "ir para o workspace um",
            "go to workspace eleven",
        ] {
            assert_eq!(op(frase), None, "{frase}");
        }
    }

    // T3 (C4)
    #[test]
    fn frases_de_desktop_mapeiam_para_a_operacao() {
        assert_eq!(op("fechar janela"), Some(DesktopOp::CloseWindow));
        assert_eq!(op("close window"), Some(DesktopOp::CloseWindow));
        assert_eq!(op("tela cheia"), Some(DesktopOp::ToggleFullscreen));
        assert_eq!(op("fullscreen"), Some(DesktopOp::ToggleFullscreen));
        assert_eq!(op("maximizar"), Some(DesktopOp::ToggleMaximized));
        assert_eq!(op("maximize"), Some(DesktopOp::ToggleMaximized));
        assert_eq!(op("alternar flutuante"), Some(DesktopOp::ToggleFloating));
        assert_eq!(op("toggle floating"), Some(DesktopOp::ToggleFloating));
        assert_eq!(op("próximo workspace"), Some(DesktopOp::NextWorkspace));
        assert_eq!(op("next workspace"), Some(DesktopOp::NextWorkspace));
        assert_eq!(op("workspace anterior"), Some(DesktopOp::PreviousWorkspace));
        assert_eq!(op("previous workspace"), Some(DesktopOp::PreviousWorkspace));
        assert_eq!(
            op("move window to workspace 2"),
            Some(DesktopOp::MoveWindowToWorkspace(2))
        );
        assert_eq!(
            op("mover janela para o workspace 4"),
            Some(DesktopOp::MoveWindowToWorkspace(4))
        );
    }

    #[test]
    fn frase_longa_com_fechar_janela_vai_para_o_modelo() {
        assert_eq!(op("não quero fechar janela"), None);
        assert_eq!(op("fechar janela do navegador e abrir o terminal"), None);
    }

    #[test]
    fn frases_longas_com_tela_cheia_ou_maximizar_vao_para_o_modelo() {
        assert_eq!(
            op("coloque o navegador em tela cheia e abra o terminal"),
            None
        );
        assert_eq!(op("não quero tela cheia agora"), None);
        assert_eq!(op("maximizar a janela do navegador por favor depois"), None);
        assert_eq!(op("quero maximizar o terminal e o navegador"), None);
    }

    #[test]
    fn confirme_nao_e_resposta_sim() {
        assert_eq!(confirmation("confirme"), Answer::Unclear);
        assert_eq!(confirmation("sim"), Answer::Yes);
    }

    #[test]
    fn nao_ha_frase_duplicada_com_os_intents_de_desktop() {
        // `from_list` entra em pânico em duplicatas.
        let intents = Intents::builtin();
        assert!(
            intents
                .all()
                .iter()
                .any(|i| matches!(i.action, Action::Desktop(_))),
            "faltam intents de desktop"
        );
    }

    // T6
    #[test]
    fn frases_de_leitura_de_tela() {
        let intents = Intents::builtin();
        let alvo = |text: &str| match intents.find(text) {
            Some((i, _)) => match i.action {
                Action::ReadScreen(t) => Some(t),
                _ => None,
            },
            None => None,
        };
        for f in [
            "leia a tela",
            "ler a tela",
            "o que está na tela",
            "ler tela",
            "read the screen",
            "what is on the screen",
            "ei omasky, por favor leia a tela",
        ] {
            assert_eq!(alvo(f), Some(ScreenTarget::Screen), "{f}");
        }
        for f in [
            "leia a janela ativa",
            "ler a janela ativa",
            "o que está na janela",
            "read the active window",
            "what is in this window",
            "analisa a janela",
        ] {
            assert_eq!(alvo(f), Some(ScreenTarget::ActiveWindow), "{f}");
        }
        for f in ["leia", "tela cheia", "workspace 3", "read"] {
            assert_eq!(alvo(f), None, "{f}");
        }
    }

    #[test]
    fn frases_de_pagina_e_tmux() {
        let intents = Intents::builtin();
        for f in ["leia a página", "ler a página", "read the page"] {
            let (i, _) = intents.find(f).unwrap_or_else(|| panic!("{f}"));
            assert!(matches!(i.action, Action::ReadPage), "{f}");
        }
        for f in ["leia o tmux", "ler o tmux", "read tmux"] {
            let (i, _) = intents.find(f).unwrap_or_else(|| panic!("{f}"));
            assert!(matches!(i.action, Action::ReadTmux), "{f}");
        }
        let (i, _) = intents.find("analisa o terminal").unwrap();
        assert!(matches!(i.action, Action::ReadWindow(WindowAlias::Terminal)));
        let (i, _) = intents.find("leia o terminal").unwrap();
        assert!(matches!(i.action, Action::ReadScreen(ScreenTarget::ActiveWindow)));
        let (i, _) = intents.find("leia a tela").unwrap();
        assert!(matches!(i.action, Action::ReadScreen(ScreenTarget::Screen)));
    }

    #[test]
    fn usuario_nao_cria_leitura_de_tela() {
        assert!(parse_desktop_op("read_screen").is_err());
        assert!(parse_desktop_op("ReadScreen").is_err());
        assert!(parse_desktop_op("leia a tela").is_err());
        let toml_ok = Intents::builtin()
            .all()
            .iter()
            .filter(|i| matches!(i.action, Action::ReadScreen(_)))
            .all(|i| i.origin == Origin::Builtin);
        assert!(toml_ok);
    }

    // T4
    #[test]
    fn respostas_de_confirmacao() {
        for f in [
            "sim",
            "Confirmo",
            "yes",
            "confirma",
            "confirmar",
            "confirm",
            "Confirmed.",
            "Sim!",
        ] {
            assert_eq!(confirmation(f), Answer::Yes, "{f}");
        }
        for f in [
            "não", "nao", "cancela", "cancelar", "cancele", "no", "cancel", "No.",
        ] {
            assert_eq!(confirmation(f), Answer::No, "{f}");
        }
        for f in [
            "sim, mas não",
            "fechar janela",
            "",
            "talvez",
            "yes please close it now and more",
        ] {
            assert_eq!(confirmation(f), Answer::Unclear, "{f}");
        }
    }

    fn user_intent(phrase: &str, action: Action) -> Intent {
        Intent::user("meu", action, Lang::PtBr, &[phrase], Some("Abrindo."))
    }

    fn exec_user(phrase: &str) -> Intent {
        user_intent(phrase, exec(&["gtk-launch", "firefox"], true))
    }

    // T1
    #[test]
    fn usuario_vence_embutida_com_aviso() {
        let (intents, avisos) = Intents::with_user(vec![exec_user("abrir terminal")]);
        let (i, _) = intents.find("abrir terminal").unwrap();
        assert_eq!(i.origin(), Origin::User);
        assert_eq!(i.reply(Lang::PtBr), "Abrindo.");
        assert_eq!(
            avisos
                .iter()
                .filter(|a| a.contains("sobrescreve embutido"))
                .count(),
            1
        );
        let (nav, _) = intents.find("abrir navegador").unwrap();
        assert_eq!(nav.origin(), Origin::Builtin);
    }

    // T2
    #[test]
    fn duplicata_entre_usuarios_ignora_a_segunda() {
        let a = exec_user("abre meu navegador");
        let b = user_intent("abre meu navegador", Action::StopListening);
        let (intents, problemas) = Intents::with_user(vec![a, b]);
        assert_eq!(problemas.len(), 1);
        let (i, _) = intents.find("abre meu navegador").unwrap();
        assert!(matches!(i.action, Action::Exec { .. }));
    }

    // T3
    #[test]
    fn stop_listening_nao_pode_ser_sobrescrita() {
        let (intents, problemas) = Intents::with_user(vec![exec_user("para de ouvir")]);
        assert_eq!(problemas.len(), 1);
        let (i, _) = intents.find("para de ouvir").unwrap();
        assert_eq!(i.action, Action::StopListening);
        assert_eq!(i.origin(), Origin::Builtin);
    }

    // T4
    #[test]
    fn valida_frase() {
        assert_eq!(
            validate_phrase("Abre meu Navegador!"),
            Ok("abre meu navegador".to_string())
        );
        let longa = format!("abre {}", "a".repeat(80));
        for ruim in [
            "",
            "   ",
            "navegador",
            "um dois tres quatro cinco seis sete oito nove",
            longa.as_str(),
            "sim",
            "cancelar",
            "para de ouvir",
        ] {
            assert!(validate_phrase(ruim).is_err(), "{ruim}");
        }
    }

    // T5
    #[test]
    fn parse_desktop_op_gramatica_fechada() {
        let validos = [
            ("focus_workspace 3", DesktopOp::FocusWorkspace(3)),
            (
                "move_window_to_workspace 10",
                DesktopOp::MoveWindowToWorkspace(10),
            ),
            ("close_window", DesktopOp::CloseWindow),
            ("toggle_fullscreen", DesktopOp::ToggleFullscreen),
            ("toggle_maximized", DesktopOp::ToggleMaximized),
            ("toggle_floating", DesktopOp::ToggleFloating),
            ("next_workspace", DesktopOp::NextWorkspace),
            ("previous_workspace", DesktopOp::PreviousWorkspace),
        ];
        for (txt, op) in validos {
            assert_eq!(parse_desktop_op(txt), Ok(op), "{txt}");
        }
        for ruim in [
            "focus_workspace 11",
            "focus_workspace",
            "rm",
            "focus_workspace 3 x",
        ] {
            assert!(parse_desktop_op(ruim).is_err(), "{ruim}");
        }
    }

    // T6
    #[test]
    fn find_with_false_ignora_usuario() {
        let (intents, _) = Intents::with_user(vec![exec_user("abre meu navegador")]);
        assert!(intents.find_with("abre meu navegador", true).is_some());
        assert!(intents.find_with("abre meu navegador", false).is_none());
        let (i, _) = intents.find_with("abrir terminal", false).unwrap();
        assert_eq!(i.origin(), Origin::Builtin);
    }

    #[test]
    fn conflito_e_detectado_depois_de_normalizar() {
        let (intents, avisos) = Intents::with_user(vec![exec_user("Por favor, ABRIR o Terminal!")]);
        assert_eq!(avisos.len(), 1);
        let (i, _) = intents.find("abrir terminal").unwrap();
        assert_eq!(i.origin(), Origin::User);
        let (_, problemas) = Intents::with_user(vec![exec_user("Pará de ouvir!")]);
        assert_eq!(problemas.len(), 1);
    }

    #[test]
    fn find_with_false_ainda_acha_embutidas_e_a_sombreada() {
        let (intents, _) = Intents::with_user(vec![exec_user("abrir terminal")]);
        let (i, _) = intents.find_with("abrir terminal", false).unwrap();
        assert_eq!(i.origin(), Origin::Builtin);
        assert!(intents.find_with("fechar janela", false).is_some());
    }

    #[test]
    fn intent_de_tarefa_usa_run_task_e_nao_colide_com_parada() {
        assert!(valid_task_id("limpar_cache1"));
        assert!(valid_task_id(&"a".repeat(40)));
        for bad in ["", "Abc", "a-b", "a b", &"a".repeat(41)] {
            assert!(!valid_task_id(bad), "{bad}");
        }
        let tarefa = user_intent("roda a limpeza", Action::RunTask("limpar_cache".into()));
        let (intents, problemas) = Intents::with_user(vec![tarefa]);
        assert!(problemas.is_empty(), "{problemas:?}");
        let (i, _) = intents.find("roda a limpeza").unwrap();
        assert_eq!(i.action, Action::RunTask("limpar_cache".into()));
        assert_eq!(i.origin(), Origin::User);
        let (parar, _) = intents.find("para de ouvir").unwrap();
        assert_eq!(parar.action, Action::StopListening);
        // Frase de parada continua reservada.
        let colide = user_intent("para de ouvir", Action::RunTask("x".into()));
        let (_, problemas) = Intents::with_user(vec![colide]);
        assert_eq!(problemas.len(), 1);
        // Tarefa que sobrescreve embutida: `find_with(false)` devolve a embutida.
        let sombra = user_intent("abrir terminal", Action::RunTask("x".into()));
        let (intents, _) = Intents::with_user(vec![sombra]);
        let (i, _) = intents.find_with("abrir terminal", false).unwrap();
        assert_eq!(i.origin(), Origin::Builtin);
    }

    const CONTROLE: &[(ModeSwitch, Lang, &str)] = &[
        (ModeSwitch::Meeting, Lang::PtBr, "modo reunião"),
        (ModeSwitch::Meeting, Lang::PtBr, "entrar no modo reunião"),
        (ModeSwitch::Meeting, Lang::PtBr, "entrar em modo reunião"),
        (ModeSwitch::Meeting, Lang::PtBr, "ativar modo reunião"),
        (ModeSwitch::Meeting, Lang::PtBr, "iniciar modo reunião"),
        (ModeSwitch::Meeting, Lang::EnUs, "meeting mode"),
        (ModeSwitch::Meeting, Lang::EnUs, "enter meeting mode"),
        (ModeSwitch::Meeting, Lang::EnUs, "start meeting mode"),
        (ModeSwitch::Meeting, Lang::EnUs, "activate meeting mode"),
        (ModeSwitch::Notes, Lang::PtBr, "modo notas"),
        (ModeSwitch::Notes, Lang::PtBr, "modo de notas"),
        (ModeSwitch::Notes, Lang::PtBr, "entrar no modo notas"),
        (ModeSwitch::Notes, Lang::PtBr, "ativar modo notas"),
        (ModeSwitch::Notes, Lang::PtBr, "iniciar modo notas"),
        (ModeSwitch::Notes, Lang::EnUs, "notes mode"),
        (ModeSwitch::Notes, Lang::EnUs, "note taking mode"),
        (ModeSwitch::Notes, Lang::EnUs, "enter notes mode"),
        (ModeSwitch::Notes, Lang::EnUs, "start notes mode"),
        (ModeSwitch::Normal, Lang::PtBr, "modo normal"),
        (ModeSwitch::Normal, Lang::PtBr, "sair do modo"),
        (ModeSwitch::Normal, Lang::PtBr, "sair do modo reunião"),
        (ModeSwitch::Normal, Lang::PtBr, "sair do modo notas"),
        (ModeSwitch::Normal, Lang::PtBr, "voltar ao modo normal"),
        (ModeSwitch::Normal, Lang::EnUs, "normal mode"),
        (ModeSwitch::Normal, Lang::EnUs, "exit mode"),
        (ModeSwitch::Normal, Lang::EnUs, "leave mode"),
        (ModeSwitch::Normal, Lang::EnUs, "exit meeting mode"),
        (ModeSwitch::Normal, Lang::EnUs, "exit notes mode"),
        (ModeSwitch::Normal, Lang::EnUs, "back to normal mode"),
    ];

    // T1
    #[test]
    fn frases_de_controle_de_modo_pt_en() {
        let intents = Intents::builtin();
        for (modo, lang, frase) in CONTROLE {
            let (i, l) = intents
                .find_control(frase)
                .unwrap_or_else(|| panic!("sem controle: {frase}"));
            assert_eq!(i.action, Action::SetMode(*modo), "{frase}");
            assert_eq!(l, *lang, "{frase}");
            assert_eq!(i.origin(), Origin::Builtin, "{frase}");
        }
        let nomes: Vec<_> = intents
            .all()
            .iter()
            .filter(|i| matches!(i.action, Action::SetMode(_)))
            .map(|i| i.name.as_str())
            .collect();
        assert_eq!(nomes, ["modo_reuniao", "modo_notas", "modo_normal"]);
        assert!(intents.find_control("abrir terminal").is_none());
        assert!(intents.find_control("modo").is_none());
    }

    // T2
    #[test]
    fn controle_nao_colide_com_parada_nem_confirmacao() {
        let intents = Intents::builtin();
        for (_, _, frase) in CONTROLE {
            assert_eq!(confirmation(frase), Answer::Unclear, "{frase}");
            let (i, _) = intents.find(frase).unwrap();
            assert!(matches!(i.action, Action::SetMode(_)), "{frase}");
            assert_ne!(i.action, Action::StopListening, "{frase}");
        }
        for parada in ["parar de ouvir", "stop listening", "cancelar"] {
            let (i, _) = intents.find(parada).unwrap();
            assert_eq!(i.action, Action::StopListening, "{parada}");
        }
    }

    // T3
    #[test]
    fn usuario_nao_reusa_frase_de_controle() {
        let (intents, problemas) = Intents::with_user(vec![exec_user("Modo reunião!")]);
        assert_eq!(problemas.len(), 1);
        assert!(problemas[0].contains("frase reservada para controle de modo"));
        let (i, _) = intents.find("modo reunião").unwrap();
        assert_eq!(i.action, Action::SetMode(ModeSwitch::Meeting));
        assert_eq!(i.origin(), Origin::Builtin);
        let (i, _) = intents.find_with("modo reunião", false).unwrap();
        assert_eq!(i.action, Action::SetMode(ModeSwitch::Meeting));
        for (_, _, frase) in CONTROLE {
            let erro = validate_phrase(frase).unwrap_err();
            assert_eq!(erro, "frase reservada para controle de modo", "{frase}");
        }
    }

    // T4
    #[test]
    fn is_control_so_para_parada_e_modo_embutidos() {
        let intents = Intents::builtin();
        for i in intents.all() {
            let esperado = matches!(i.action, Action::StopListening | Action::SetMode(_));
            assert_eq!(i.is_control(), esperado, "{}", i.name);
        }
        assert!(intents.all().iter().any(|i| i.is_control()));
        let usuario = user_intent("fazer algo", Action::StopListening);
        assert!(!usuario.is_control());
        let usuario = user_intent("fazer outra coisa", Action::SetMode(ModeSwitch::Notes));
        assert!(!usuario.is_control());
        assert!(!exec_user("abre meu navegador").is_control());
    }

    const AUTONOMIA: &[(AutonomySwitch, Lang, &str)] = &[
        (AutonomySwitch::DryRun, Lang::PtBr, "modo simulacao"),
        (AutonomySwitch::DryRun, Lang::EnUs, "dry run mode"),
        (AutonomySwitch::Guide, Lang::PtBr, "modo guia"),
        (AutonomySwitch::Guide, Lang::EnUs, "guide mode"),
        (AutonomySwitch::Confirm, Lang::PtBr, "modo confirmar"),
        (AutonomySwitch::Confirm, Lang::EnUs, "confirm mode"),
    ];

    // T3
    #[test]
    fn frases_de_autonomia_pt_en() {
        let intents = Intents::builtin();
        for (modo, lang, frase) in AUTONOMIA {
            let (i, l) = intents
                .find_autonomy(frase)
                .unwrap_or_else(|| panic!("sem autonomia: {frase}"));
            assert_eq!(i.action, Action::SetAutonomy(*modo), "{frase}");
            assert_eq!(l, *lang, "{frase}");
            assert_eq!(i.origin(), Origin::Builtin, "{frase}");
        }
        assert!(intents.find_autonomy("abrir terminal").is_none());
    }

    // T4
    #[test]
    fn autonomia_nao_colide_com_parada_nem_modo() {
        let intents = Intents::builtin();
        for (_, _, frase) in AUTONOMIA {
            assert_eq!(confirmation(frase), Answer::Unclear, "{frase}");
            let (i, _) = intents.find(frase).unwrap();
            assert_ne!(i.action, Action::StopListening, "{frase}");
            assert!(
                !matches!(i.action, Action::SetMode(_)),
                "colide com SetMode: {frase}"
            );
        }
        let _ = Intents::builtin();
    }

    // T3
    #[test]
    fn usuario_nao_reusa_frase_de_autonomia() {
        for (_, _, frase) in AUTONOMIA {
            let (_, problemas) = Intents::with_user(vec![exec_user(frase)]);
            assert_eq!(problemas.len(), 1, "{frase}");
            assert!(problemas[0].contains("reservada"), "{frase}");
            let erro = validate_phrase(frase).unwrap_err();
            assert!(erro.contains("reservada"), "{frase}");
        }
    }

    // T4
    #[test]
    fn is_control_falso_para_autonomia() {
        let intents = Intents::builtin();
        let autonomia: Vec<_> = intents
            .all()
            .iter()
            .filter(|i| matches!(i.action, Action::SetAutonomy(_)))
            .collect();
        assert!(!autonomia.is_empty());
        for i in autonomia {
            assert!(!i.is_control(), "{}", i.name);
        }
    }

    // T1
    #[test]
    fn frases_de_ler_workspace() {
        let intents = Intents::builtin();
        let alvo = |text: &str| match intents.find(text) {
            Some((i, _)) => match i.action {
                Action::ReadWorkspace(n) => Some(n),
                _ => None,
            },
            None => None,
        };
        let pt = [
            "dois", "tres", "quatro", "cinco", "seis", "sete", "oito", "nove", "dez",
        ];
        let en = [
            "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        ];
        for n in 1..=10u8 {
            for f in [
                "analisa workspace",
                "analisar workspace",
                "analise workspace",
                "analisar o workspace",
                "o que tem no workspace",
                "leia a tela do workspace",
                "ler a tela do workspace",
                "analise a tela do workspace",
                "analyze workspace",
                "analyse workspace",
                "what is in workspace",
                "what is on workspace",
                "read the screen of workspace",
                "analyze screen of workspace",
            ] {
                assert_eq!(alvo(&format!("{f} {n}")), Some(n), "{f} {n}");
            }
        }
        for (i, (p, e)) in pt.iter().zip(en).enumerate() {
            let n = (i + 2) as u8;
            assert_eq!(alvo(&format!("analisar o workspace {p}")), Some(n), "{p}");
            assert_eq!(alvo(&format!("o que tem no workspace {p}")), Some(n), "{p}");
            assert_eq!(alvo(&format!("analyze workspace {e}")), Some(n), "{e}");
            assert_eq!(alvo(&format!("what is on workspace {e}")), Some(n), "{e}");
        }
        assert_eq!(alvo("analyze workspace one"), Some(1));
        assert_eq!(alvo("Oma, analisa workspace 3 por favor"), Some(3));
        for f in [
            "analisa workspace um",
            "analisa workspace",
            "workspace 3",
            "analisa workspace 11",
            "analisa workspace 0",
        ] {
            assert_eq!(alvo(f), None, "{f}");
        }
    }

    // T2
    #[test]
    fn ler_workspace_nao_colide_com_foco_e_mover() {
        let intents = Intents::builtin();
        for (f, op) in [
            ("ir para workspace 3", DesktopOp::FocusWorkspace(3)),
            ("go to workspace three", DesktopOp::FocusWorkspace(3)),
            (
                "mover janela para workspace 3",
                DesktopOp::MoveWindowToWorkspace(3),
            ),
            (
                "move window to workspace 3",
                DesktopOp::MoveWindowToWorkspace(3),
            ),
        ] {
            let (i, _) = intents.find(f).expect(f);
            assert_eq!(i.action, Action::Desktop(op), "{f}");
        }
        for m in ["modo reunião", "meeting mode", "modo normal"] {
            let (i, _) = intents.find(m).expect(m);
            assert!(matches!(i.action, Action::SetMode(_)), "{m}");
        }
        let n = intents
            .all()
            .iter()
            .filter(|i| matches!(i.action, Action::ReadWorkspace(_)))
            .inspect(|i| assert_eq!(i.origin(), Origin::Builtin))
            .count();
        assert_eq!(n, 10);
    }

    // T1 (CA1)
    #[test]
    fn find_web_search_extrai_termo_escopo_e_idioma() {
        let intents = Intents::builtin();
        let search = |text: &str| intents.find_web_search(text);
        assert_eq!(
            search("pesquisar kubernetes"),
            Some((SearchScope::Web, "kubernetes".to_string(), Lang::PtBr))
        );
        assert_eq!(
            search("Pesquisa Kubernetes na web"),
            Some((SearchScope::Web, "Kubernetes".to_string(), Lang::PtBr))
        );
        assert_eq!(
            search("buscar receita de bolo por favor"),
            Some((SearchScope::Web, "receita de bolo".to_string(), Lang::PtBr))
        );
        assert_eq!(
            search("search rust async"),
            Some((SearchScope::Web, "rust async".to_string(), Lang::EnUs))
        );
        assert_eq!(
            search("search for cats"),
            Some((SearchScope::Web, "cats".to_string(), Lang::EnUs))
        );
        assert_eq!(
            search("search for rust async por favor"),
            Some((SearchScope::Web, "rust async".to_string(), Lang::EnUs))
        );
        assert_eq!(
            search("pesquisar noticias sobre Brasil"),
            Some((SearchScope::News, "Brasil".to_string(), Lang::PtBr))
        );
        assert_eq!(
            search("Pesquisar Café com Açúcar"),
            Some((SearchScope::Web, "Café com Açúcar".to_string(), Lang::PtBr))
        );
        let (scope, term, _) = search("pesquisar kubernetes").unwrap();
        assert_eq!(
            Action::WebSearch { scope, query: term },
            Action::WebSearch {
                scope: SearchScope::Web,
                query: "kubernetes".to_string()
            }
        );
    }

    // T2 (CA1, correção 1)
    #[test]
    fn find_web_search_substantivo_exige_sufixo_web_e_apara_pontuacao() {
        let intents = Intents::builtin();
        let search = |text: &str| intents.find_web_search(text);
        for text in [
            "Pesquisa de mercado mostra queda nas vendas",
            "pesquisa mostra que o mercado caiu",
            "busca de preços ficou ruim",
            "a pesquisa foi boa",
            "a busca foi boa",
        ] {
            assert_eq!(search(text), None, "{text}");
        }
        for (text, term) in [
            ("pesquisa kubernetes na web", "kubernetes"),
            ("Pesquisa Kubernetes na web", "Kubernetes"),
            ("pesquisa kubernetes na internet", "kubernetes"),
            ("busca bolo online", "bolo"),
            ("busca bolo on the web", "bolo"),
            ("pesquisa argocd", "argocd"),
            ("Pesquisa Argo CD", "Argo CD"),
            ("busca bolo de cenoura", "bolo de cenoura"),
        ] {
            assert_eq!(
                search(text),
                Some((SearchScope::Web, term.to_string(), Lang::PtBr)),
                "{text}"
            );
        }
        for (text, term) in [
            ("Pesquisar Kubernetes.", "Kubernetes"),
            ("pesquisar Kubernetes!", "Kubernetes"),
            ("buscar bolo, por favor", "bolo"),
            ("pesquisar c++ tutorial", "c++ tutorial"),
        ] {
            assert_eq!(
                search(text),
                Some((SearchScope::Web, term.to_string(), Lang::PtBr)),
                "{text}"
            );
        }
        assert_eq!(search("pesquisar ..."), None);
    }

    // T2 (CA1)
    #[test]
    fn find_web_search_nao_casa_frases_vazias_e_intent_exato_do_usuario_vence() {
        let intents = Intents::builtin();
        for text in [
            "pesquisar",
            "pesquisar na web",
            "abrir navegador",
            "o que é kubernetes",
        ] {
            assert_eq!(intents.find_web_search(text), None, "{text}");
        }
        let (intents, problemas) = Intents::with_user(vec![exec_user("pesquisar kubernetes")]);
        assert!(problemas.is_empty(), "{problemas:?}");
        let (exact, _) = intents
            .find("Pesquisar Kubernetes")
            .expect("intent exato do usuário");
        assert_eq!(exact.origin(), Origin::User);
        assert_eq!(exact.reply(Lang::PtBr), "Abrindo.");
    }

    fn janela(intents: &Intents, text: &str) -> Option<WindowAlias> {
        match intents.find(text) {
            Some((i, _)) => match i.action {
                Action::ReadWindow(a) => Some(a),
                _ => None,
            },
            None => None,
        }
    }

    // T1 (CA1)
    #[test]
    fn frases_de_ler_janela_por_alias() {
        let intents = Intents::builtin();
        let casos = [
            ("analisa o navegador", WindowAlias::Browser),
            ("analisa o terminal", WindowAlias::Terminal),
            ("analisa o editor", WindowAlias::Editor),
            ("analyze the browser", WindowAlias::Browser),
            ("analyze the terminal", WindowAlias::Terminal),
            ("analyze the editor", WindowAlias::Editor),
            ("Oma, analisa o terminal por favor", WindowAlias::Terminal),
            ("analisa o navegador por favor", WindowAlias::Browser),
        ];
        for (frase, esperado) in casos {
            assert_eq!(janela(&intents, frase), Some(esperado), "{frase}");
        }
        let n = intents
            .all()
            .iter()
            .filter(|i| matches!(i.action, Action::ReadWindow(_)))
            .inspect(|i| assert_eq!(i.origin(), Origin::Builtin))
            .count();
        assert!(n >= 3, "esperava intents embutidas para os 3 aliases: {n}");
    }

    // T2 (CA1)
    #[test]
    fn frases_que_nao_sao_janela_por_alias() {
        let intents = Intents::builtin();
        for frase in ["analisa o firefox", "analisa o", "leia a tela"] {
            assert_eq!(janela(&intents, frase), None, "{frase}");
        }
        let (i, _) = intents.find("analisa workspace 3").expect("workspace 3");
        assert!(matches!(i.action, Action::ReadWorkspace(3)));
    }

    fn pasta(intents: &Intents, text: &str) -> Option<FolderKey> {
        match intents.find(text) {
            Some((i, _)) => match i.action {
                Action::ListFolder(k) => Some(k),
                _ => None,
            },
            None => None,
        }
    }

    // T-pasta (CA4): frases locais de listar pasta
    #[test]
    fn frases_de_listar_pasta_por_chave() {
        let intents = Intents::builtin();
        let casos = [
            ("o que tem em Downloads", FolderKey::Downloads),
            ("o que tem em Documentos", FolderKey::Documents),
            ("o que tem em Desktop", FolderKey::Desktop),
            ("o que tem em Imagens", FolderKey::Pictures),
            ("what is in downloads", FolderKey::Downloads),
            ("what is in documents", FolderKey::Documents),
            ("what is in desktop", FolderKey::Desktop),
            ("what is in pictures", FolderKey::Pictures),
            (
                "Oma, o que tem em Downloads por favor",
                FolderKey::Downloads,
            ),
        ];
        for (frase, esperado) in casos {
            assert_eq!(pasta(&intents, frase), Some(esperado), "{frase}");
        }
        let n = intents
            .all()
            .iter()
            .filter(|i| matches!(i.action, Action::ListFolder(_)))
            .inspect(|i| assert_eq!(i.origin(), Origin::Builtin))
            .count();
        assert!(n >= 4, "esperava intents embutidas para as 4 pastas: {n}");
    }

    // T-pasta (CA6): nada de caminho livre
    #[test]
    fn frases_que_nao_sao_pasta_conhecida() {
        let intents = Intents::builtin();
        for frase in [
            "o que tem em /etc",
            "o que tem em",
            "o que tem em Projetos",
            "what is in /home",
        ] {
            assert_eq!(pasta(&intents, frase), None, "{frase}");
        }
    }
    fn type_text(intents: &Intents, text: &str) -> Option<(String, Option<WindowAlias>, Lang)> {
        intents.find_type_text(text)
    }

    #[test]
    fn frases_de_digitar_com_alias_e_sem_alias() {
        let intents = Intents::builtin();
        assert_eq!(
            type_text(&intents, "digite olá mundo"),
            Some(("olá mundo".into(), None, Lang::PtBr))
        );
        assert_eq!(
            type_text(&intents, "Digite Olá Mundo no navegador"),
            Some(("Olá Mundo".into(), Some(WindowAlias::Browser), Lang::PtBr))
        );
        assert_eq!(
            type_text(&intents, "type hello world in the editor"),
            Some(("hello world".into(), Some(WindowAlias::Editor), Lang::EnUs))
        );
        assert_eq!(
            type_text(&intents, "type abc on the terminal"),
            Some(("abc".into(), Some(WindowAlias::Terminal), Lang::EnUs))
        );
        assert_eq!(
            type_text(&intents, "Oma, por favor digite Ação 123 no terminal agora"),
            Some(("Ação 123".into(), Some(WindowAlias::Terminal), Lang::PtBr))
        );
        for bad in [
            "digite",
            "digite no navegador",
            "type",
            "type in the browser",
            "clique em Enviar",
            "digite oi e depois abra o terminal",
        ] {
            if bad == "digite oi e depois abra o terminal" {
                // O prefixo manda: o texto é tudo o que vier depois.
                assert_eq!(
                    type_text(&intents, bad).map(|(t, _, _)| t),
                    Some("oi e depois abra o terminal".into())
                );
            } else {
                assert_eq!(type_text(&intents, bad), None, "{bad}");
            }
        }
    }

    #[test]
    fn frases_de_atalho_mapeiam_allowlist_fechada() {
        let intents = Intents::builtin();
        let casos = [
            ("salvar", Shortcut::Save),
            ("save", Shortcut::Save),
            ("desfazer", Shortcut::Undo),
            ("undo", Shortcut::Undo),
            ("refazer", Shortcut::Redo),
            ("redo", Shortcut::Redo),
            ("copiar", Shortcut::Copy),
            ("copy", Shortcut::Copy),
            ("colar", Shortcut::Paste),
            ("paste", Shortcut::Paste),
            ("selecionar tudo", Shortcut::SelectAll),
            ("select all", Shortcut::SelectAll),
            ("recortar", Shortcut::Cut),
            ("cut", Shortcut::Cut),
        ];
        for (f, s) in casos {
            let (i, _) = intents.find(f).unwrap_or_else(|| panic!("{f}"));
            assert_eq!(i.action, Action::SendShortcut(s), "{f}");
        }
        assert_eq!(Shortcut::parse("save"), Some(Shortcut::Save));
        assert_eq!(Shortcut::parse("ctrl+s"), None);
        assert_eq!(Shortcut::Redo.as_str(), "redo");
        let (i, _) = intents.find("analisa o terminal").unwrap();
        assert!(matches!(i.action, Action::ReadWindow(WindowAlias::Terminal)));
        let (i, _) = intents.find("leia o terminal").unwrap();
        assert!(matches!(
            i.action,
            Action::ReadScreen(ScreenTarget::ActiveWindow)
        ));
    }

    #[test]
    fn frases_de_clicar_e_preencher() {
        let intents = Intents::builtin();
        assert_eq!(
            intents.find_click_text("clique em Enviar"),
            Some(("Enviar".into(), Lang::PtBr))
        );
        assert_eq!(
            intents.find_click_text("Clica no Botão Salvar"),
            Some(("Botão Salvar".into(), Lang::PtBr))
        );
        assert_eq!(
            intents.find_click_text("click Send on the page"),
            Some(("Send on the page".into(), Lang::EnUs))
        );
        assert_eq!(
            intents.find_fill_field("preencha Nome com Ana"),
            Some(("Nome".into(), "Ana".into(), Lang::PtBr))
        );
        assert_eq!(
            intents.find_fill_field("Preencha o Campo com Ação 1"),
            Some(("o Campo".into(), "Ação 1".into(), Lang::PtBr))
        );
        assert_eq!(
            intents.find_fill_field("fill Name with Ana"),
            Some(("Name".into(), "Ana".into(), Lang::EnUs))
        );
        assert_eq!(
            intents.find_fill_field("fill in Name with Ana"),
            Some(("Name".into(), "Ana".into(), Lang::EnUs))
        );
        for bad in [
            "clique em",
            "click",
            "click on",
            "preencha Nome com",
            "preencha com Ana",
            "fill Name with",
            "preencha Nome",
        ] {
            assert_eq!(intents.find_click_text(bad), None, "{bad}");
            assert_eq!(intents.find_fill_field(bad), None, "{bad}");
        }
    }

    #[test]
    fn intent_exato_do_usuario_vence_a_extraccao_livre() {
        let (intents, problemas) = Intents::with_user(vec![exec_user("digite oi")]);
        assert!(problemas.is_empty(), "{problemas:?}");
        let (i, _) = intents.find("digite oi").expect("intent exato");
        assert_eq!(i.origin(), Origin::User);
        assert_eq!(i.reply(Lang::PtBr), "Abrindo.");
    }

}
