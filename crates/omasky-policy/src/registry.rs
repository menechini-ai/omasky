//! Tool Registry: o que cada ferramenta é, quem pode usá-la e como seus argumentos são validados.
//!
//! O modelo só propõe chamadas. Nada executa sem passar por `Registry::authorize`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde_json::{Value, json};

use crate::open_url::valid_url;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    Desktop,
    Hyprland,
    Omarchy,
    Applications,
    System,
    Vision,
    Browser,
    Productivity,
    Tasks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
    /// Só consulta; não altera nada.
    Read,
    /// Altera o desktop ou arquivos. Executa sem confirmação; o daemon anuncia a ação.
    Write,
    /// Pode causar dano ou sair da máquina. O modelo nunca executa: gera um pedido que o usuário confirma.
    Dangerous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecMode {
    /// Responde e termina.
    Query,
    /// Dispara uma ação.
    Action,
}

#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema (subconjunto) dos argumentos.
    pub schema: Value,
    pub category: Category,
    pub risk: Risk,
    pub mode: ExecMode,
    pub timeout: Duration,
    /// Agentes que podem usar a ferramenta, no máximo. A lista do agente só restringe mais.
    pub agents: Vec<String>,
    /// Devolve dados pessoais (títulos de janela etc.): não deve ir a provider remoto sem aval.
    pub sensitive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Denial {
    UnknownTool(String),
    NotAllowedForAgent { agent: String, tool: String },
    NotAuthorizedInRegistry { agent: String, tool: String },
    InvalidArguments(String),
}

impl std::fmt::Display for Denial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Denial::UnknownTool(t) => write!(f, "a ferramenta '{t}' não existe"),
            Denial::NotAllowedForAgent { agent, tool } => {
                write!(
                    f,
                    "o agente '{agent}' não tem a ferramenta '{tool}' liberada"
                )
            }
            Denial::NotAuthorizedInRegistry { agent, tool } => {
                write!(
                    f,
                    "a ferramenta '{tool}' não é autorizada para o agente '{agent}'"
                )
            }
            Denial::InvalidArguments(m) => write!(f, "argumentos inválidos: {m}"),
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Registry {
    tools: BTreeMap<String, ToolSpec>,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, spec: ToolSpec) -> Result<(), String> {
        if !valid_name(&spec.name) {
            return Err(format!("nome de ferramenta inválido: '{}'", spec.name));
        }
        if self.tools.contains_key(&spec.name) {
            return Err(format!("ferramenta duplicada: '{}'", spec.name));
        }
        self.tools.insert(spec.name.clone(), spec);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&ToolSpec> {
        self.tools.get(name)
    }

    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    /// Ferramenta -> agentes que o registro autoriza.
    pub fn tool_agents(&self) -> BTreeMap<String, Vec<String>> {
        self.tools
            .iter()
            .map(|(n, s)| (n.clone(), s.agents.clone()))
            .collect()
    }

    /// Nomes das ferramentas sensíveis.
    pub fn sensitive_tools(&self) -> BTreeSet<String> {
        self.specs()
            .filter(|s| s.sensitive)
            .map(|s| s.name.clone())
            .collect()
    }

    pub fn specs(&self) -> impl Iterator<Item = &ToolSpec> {
        self.tools.values()
    }

    /// Ferramentas de leitura da Fase 3, `read_screen` (Fase 4b) e `delegate_agent`.
    pub fn builtin() -> Self {
        let none = json!({"type": "object", "properties": {}, "additionalProperties": false});
        let search = json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "maxLength": 100},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100}
            },
            "additionalProperties": false
        });
        let tool =
            |name: &str, description: &str, schema: &Value, category: Category, agents: &[&str]| {
                ToolSpec {
                    name: name.into(),
                    description: description.into(),
                    schema: schema.clone(),
                    category,
                    risk: Risk::Read,
                    mode: ExecMode::Query,
                    timeout: Duration::from_secs(10),
                    agents: agents.iter().map(|a| a.to_string()).collect(),
                    sensitive: false,
                }
            };
        let mut r = Self::new();
        let sensitive = |mut t: ToolSpec| {
            t.sensitive = true;
            t
        };
        let list = [
            sensitive(tool(
                "get_windows",
                "Lista as janelas abertas (classe, título, workspace). Os títulos podem conter dados sensíveis.",
                &none,
                Category::Hyprland,
                &["desktop"],
            )),
            sensitive(tool(
                "get_workspaces",
                "Lista os workspaces do Hyprland.",
                &none,
                Category::Hyprland,
                &["desktop", "system"],
            )),
            tool(
                "get_monitors",
                "Lista os monitores (resolução, escala, foco).",
                &none,
                Category::Hyprland,
                &["desktop", "system"],
            ),
            tool(
                "get_shortcuts",
                "Lista os atalhos de teclado do Hyprland; aceita filtro por texto.",
                &search,
                Category::Omarchy,
                &["desktop", "system"],
            ),
            tool(
                "get_applications",
                "Lista aplicativos instalados; aceita filtro por texto.",
                &search,
                Category::Applications,
                &["desktop", "system"],
            ),
            tool(
                "get_omarchy_commands",
                "Lista os comandos públicos do Omarchy; aceita filtro por texto.",
                &search,
                Category::Omarchy,
                &["system"],
            ),
            tool(
                "get_command_details",
                "Mostra argumentos e exemplos de um comando do Omarchy.",
                &json!({
                    "type": "object",
                    "properties": {"route": {"type": "string", "minLength": 1, "maxLength": 120}},
                    "required": ["route"],
                    "additionalProperties": false
                }),
                Category::Omarchy,
                &["system"],
            ),
            tool(
                "get_themes",
                "Lista os temas disponíveis do Omarchy.",
                &none,
                Category::Omarchy,
                &["system"],
            ),
            tool(
                "get_plugins",
                "Lista os plugins do shell do Omarchy.",
                &none,
                Category::Omarchy,
                &["system"],
            ),
        ];
        for t in list {
            r.register(t).expect("ferramentas embutidas são válidas");
        }
        let mut read_screen = sensitive(tool(
            "read_screen",
            "Lê o texto da tela inteira ou da janela ativa por OCR. O texto pode conter dados sensíveis.",
            &json!({
                "type": "object",
                "properties": {
                    "target": {"type": "string", "enum": ["screen", "active_window"]},
                    "query": {"type": "string", "minLength": 1, "maxLength": 100}
                },
                "required": ["target"],
                "additionalProperties": false
            }),
            Category::Vision,
            &["browser", "vision"],
        ));
        read_screen.timeout = Duration::from_secs(25);
        r.register(read_screen)
            .expect("ferramentas embutidas são válidas");
        let tmux_target = json!({"type": "string", "minLength": 1, "maxLength": 64});
        let mut read_tmux = sensitive(tool(
            "read_tmux",
            "Lê o texto do painel do tmux (padrão: painel ativo). O texto pode conter dados sensíveis.",
            &json!({
                "type": "object",
                "properties": {
                    "target": tmux_target.clone(),
                    "lines": {"type": "integer", "minimum": 1, "maximum": 500}
                },
                "additionalProperties": false
            }),
            Category::Vision,
            &["desktop", "vision"],
        ));
        read_tmux.timeout = Duration::from_secs(5);
        r.register(read_tmux)
            .expect("ferramentas embutidas são válidas");
        let mut read_page = sensitive(tool(
            "read_page_text",
            "Lê a seleção primária (texto selecionado na página). O texto pode conter dados sensíveis.",
            &none,
            Category::Vision,
            &["desktop", "vision"],
        ));
        read_page.timeout = Duration::from_secs(5);
        r.register(read_page)
            .expect("ferramentas embutidas são válidas");
        let mut tmux_send = tool(
            "tmux_send",
            "Envia texto literal ao painel do tmux. Exige confirmação do usuário.",
            &json!({
                "type": "object",
                "properties": {
                    "target": tmux_target,
                    "text": {"type": "string", "minLength": 1, "maxLength": 500}
                },
                "required": ["text"],
                "additionalProperties": false
            }),
            Category::Desktop,
            &["desktop"],
        );
        tmux_send.risk = Risk::Dangerous;
        tmux_send.mode = ExecMode::Action;
        tmux_send.timeout = Duration::from_secs(15);
        tmux_send.sensitive = true;
        r.register(tmux_send)
            .expect("ferramentas embutidas são válidas");
        let mut dangerous = |name: &str, description: &str, schema: Value, agents: &[&str]| {
            let mut t = tool(name, description, &schema, Category::Desktop, agents);
            t.risk = Risk::Dangerous;
            t.mode = ExecMode::Action;
            t.timeout = Duration::from_secs(15);
            t.sensitive = true;
            r.register(t)
                .expect("ferramentas embutidas são válidas");
        };
        dangerous(
            "type_text",
            "Digita texto na janela ativa ou no alias visível. Exige confirmação do usuário.",
            json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string", "minLength": 1, "maxLength": 500},
                    "alias": {"type": "string", "enum": ["browser", "terminal", "editor"]}
                },
                "required": ["text"],
                "additionalProperties": false
            }),
            &["browser", "desktop"],
        );
        dangerous(
            "send_shortcut",
            "Envia um atalho de teclado da allowlist. Exige confirmação do usuário.",
            json!({
                "type": "object",
                "properties": {
                    "shortcut": {
                        "type": "string",
                        "enum": ["save", "undo", "redo", "copy", "paste", "select_all", "cut"]
                    }
                },
                "required": ["shortcut"],
                "additionalProperties": false
            }),
            &["browser", "desktop"],
        );
        dangerous(
            "click_text",
            "Clica no texto único visível da janela ativa. Exige confirmação do usuário.",
            json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string", "minLength": 1, "maxLength": 200}
                },
                "required": ["text"],
                "additionalProperties": false
            }),
            &["browser", "desktop"],
        );
        dangerous(
            "fill_field",
            "Preenche um campo ao lado do rótulo visível. Exige confirmação do usuário.",
            json!({
                "type": "object",
                "properties": {
                    "field": {"type": "string", "minLength": 1, "maxLength": 100},
                    "value": {"type": "string", "minLength": 1, "maxLength": 500}
                },
                "required": ["field", "value"],
                "additionalProperties": false
            }),
            &["browser", "desktop"],
        );
        let mut read_workspace = sensitive(tool(
            "read_workspace",
            "Lista as janelas de um workspace (1 a 10) e lê o texto delas por OCR se estiver visível. O texto pode conter dados sensíveis.",
            &json!({
                "type": "object",
                "properties": {"workspace": {"type": "integer", "minimum": 1, "maximum": 10}},
                "required": ["workspace"],
                "additionalProperties": false
            }),
            Category::Vision,
            &["vision"],
        ));
        read_workspace.timeout = Duration::from_secs(40);
        r.register(read_workspace)
            .expect("ferramentas embutidas são válidas");
        r.register(sensitive(tool(
            "list_directory",
            "Lista nome, tipo e tamanho dos itens de uma pasta permitida (1 nível, até 200). Os nomes podem conter dados sensíveis.",
            &json!({
                "type": "object",
                "properties": {"path": {"type": "string", "minLength": 1, "maxLength": 200}},
                "required": ["path"],
                "additionalProperties": false
            }),
            Category::Vision,
            &["system", "vision"],
        )))
        .expect("ferramentas embutidas são válidas");
        let mut delegate = tool(
            "delegate_agent",
            "Entrega uma tarefa a outro agente e devolve a resposta dele.",
            &json!({
                "type": "object",
                "properties": {
                    "agent": {"type": "string", "minLength": 1, "maxLength": 32},
                    "task": {"type": "string", "minLength": 1, "maxLength": 2000}
                },
                "required": ["agent", "task"],
                "additionalProperties": false
            }),
            Category::Tasks,
            // Deve ser igual a `omasky_brain::ORCHESTRATOR` (policy não depende de brain); um
            // teste em omasky-core garante a igualdade.
            &["orchestrator"],
        );
        delegate.timeout = Duration::from_secs(120);
        r.register(delegate)
            .expect("ferramentas embutidas são válidas");
        for t in action_tools() {
            r.register(t).expect("ferramentas embutidas são válidas");
        }
        r.register(web_search_tool())
            .expect("ferramentas embutidas são válidas");
        r.register(open_url_tool())
            .expect("ferramentas embutidas são válidas");
        r.register(run_task_tool())
            .expect("ferramentas embutidas são válidas");
        r
    }

    /// Decide se `agent` pode chamar `tool` com `args`. A ordem importa: existência, lista do
    /// agente, autorização do registro, e, por fim, o schema dos argumentos.
    pub fn authorize(
        &self,
        agent: &str,
        allowed: &[String],
        tool: &str,
        args: &Value,
    ) -> Result<&ToolSpec, Denial> {
        let spec = self
            .get(tool)
            .ok_or_else(|| Denial::UnknownTool(tool.to_string()))?;
        if !allowed.iter().any(|a| a == tool) {
            return Err(Denial::NotAllowedForAgent {
                agent: agent.into(),
                tool: tool.into(),
            });
        }
        if !spec.agents.iter().any(|a| a == agent) {
            return Err(Denial::NotAuthorizedInRegistry {
                agent: agent.into(),
                tool: tool.into(),
            });
        }
        validate(&spec.schema, args).map_err(Denial::InvalidArguments)?;
        validate_tool_inputs(tool, args).map_err(Denial::InvalidArguments)?;
        Ok(spec)
    }
}

/// Regras que o subconjunto de JSON Schema não expressa: controles e formatos fechados.
/// As mensagens nunca repetem o valor recebido.
fn validate_tool_inputs(tool: &str, args: &Value) -> Result<(), String> {
    let no_control = |s: &str| !s.chars().any(char::is_control);
    let target = |args: &Value| {
        let Some(t) = args.get("target") else {
            return Ok(());
        };
        let t = t.as_str().unwrap_or_default();
        let valid = valid_tmux_target(t);
        valid
            .then_some(())
            .ok_or_else(|| "campo 'target' inválido".to_string())
    };
    match tool {
        "read_screen" => {
            if let Some(q) = args.get("query").and_then(Value::as_str)
                && !no_control(q)
            {
                return Err("campo 'query' inválido".into());
            }
        }
        "read_tmux" => target(args)?,
        "read_page_text" => {}
        "tmux_send" => {
            target(args)?;
            let text = args.get("text").and_then(Value::as_str).unwrap_or_default();
            if !valid_act_text(text) {
                return Err("campo 'text' inválido".into());
            }
        }
        "type_text" => {
            let text = args.get("text").and_then(Value::as_str).unwrap_or_default();
            if !valid_act_text(text) {
                return Err("campo 'text' inválido".into());
            }
        }
        "send_shortcut" => {
            let s = args
                .get("shortcut")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !matches!(
                s,
                "save" | "undo" | "redo" | "copy" | "paste" | "select_all" | "cut"
            ) {
                return Err("campo 'shortcut' inválido".into());
            }
        }
        "click_text" => {
            let text = args.get("text").and_then(Value::as_str).unwrap_or_default();
            let chars = text.chars().count();
            if !(1..=200).contains(&chars) || !no_control(text) || text.trim().is_empty() {
                return Err("campo 'text' inválido".into());
            }
        }
        "fill_field" => {
            let field = args.get("field").and_then(Value::as_str).unwrap_or_default();
            let value = args.get("value").and_then(Value::as_str).unwrap_or_default();
            let flen = field.chars().count();
            if !(1..=100).contains(&flen) || !no_control(field) || field.trim().is_empty() {
                return Err("campo 'field' inválido".into());
            }
            if !valid_act_text(value) {
                return Err("campo 'value' inválido".into());
            }
        }
        "open_url" => {
            let url = args.get("url").and_then(Value::as_str).unwrap_or_default();
            if !valid_url(url) {
                return Err("campo 'url' inválido".into());
            }
        }
        _ => {}
    }
    Ok(())
}

fn valid_act_text(text: &str) -> bool {
    let chars = text.chars().count();
    (1..=500).contains(&chars)
        && !text.trim().is_empty()
        && text
            .chars()
            .all(|c| !c.is_control() || matches!(c, '\n' | '\t'))
}

fn valid_tmux_target(target: &str) -> bool {
    if !(1..=64).contains(&target.len()) {
        return false;
    }
    if let Some(rest) = target.strip_prefix('%') {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    !target.starts_with('-')
        && target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Ferramentas de ação do agente `desktop`: seis Write e uma Dangerous.
fn action_tools() -> Vec<ToolSpec> {
    let action =
        |name: &str, description: &str, risk: Risk, properties: Value, required: &[&str]| {
            ToolSpec {
                name: name.into(),
                description: description.into(),
                schema: json!({
                    "type": "object",
                    "properties": properties,
                    "required": required,
                    "additionalProperties": false
                }),
                category: Category::Hyprland,
                risk,
                mode: ExecMode::Action,
                timeout: Duration::from_secs(5),
                agents: vec!["desktop".into()],
                sensitive: false,
            }
        };
    let workspace = json!({"workspace": {"type": "integer", "minimum": 1, "maximum": 10}});
    vec![
        action(
            "focus_workspace",
            "Foca o workspace de número 1 a 10.",
            Risk::Write,
            workspace.clone(),
            &["workspace"],
        ),
        action(
            "move_window_to_workspace",
            "Move a janela ativa para o workspace de número 1 a 10.",
            Risk::Write,
            workspace,
            &["workspace"],
        ),
        action(
            "switch_workspace",
            "Vai ao workspace anterior ou ao próximo.",
            Risk::Write,
            json!({"direction": {"type": "string", "enum": ["next", "prev"]}}),
            &["direction"],
        ),
        action(
            "focus_direction",
            "Foca a janela vizinha (l, r, u, d).",
            Risk::Write,
            json!({"direction": {"type": "string", "enum": ["l", "r", "u", "d"]}}),
            &["direction"],
        ),
        action(
            "toggle_fullscreen",
            "Alterna a tela cheia da janela ativa.",
            Risk::Write,
            json!({"mode": {"type": "string", "enum": ["fullscreen", "maximized"]}}),
            &[],
        ),
        action(
            "toggle_floating",
            "Alterna a janela ativa entre flutuante e em mosaico.",
            Risk::Write,
            json!({}),
            &[],
        ),
        action(
            "close_active_window",
            "Fecha a janela ativa. Exige confirmação do usuário.",
            Risk::Dangerous,
            json!({}),
            &[],
        ),
    ]
}

/// Pesquisa na web pelo navegador, pelos agentes `browser` e `desktop`.
fn web_search_tool() -> ToolSpec {
    ToolSpec {
        name: "web_search".into(),
        description: "Abre uma pesquisa na web no navegador, com escopo opcional (web, news, images, videos ou duckduckgo).".into(),
        schema: json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "minLength": 1, "maxLength": 100},
                "scope": {
                    "type": "string",
                    "enum": ["web", "news", "images", "videos", "duckduckgo"]
                }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
        category: Category::Browser,
        risk: Risk::Write,
        mode: ExecMode::Action,
        timeout: Duration::from_secs(5),
        agents: vec!["browser".into(), "desktop".into()],
        sensitive: false,
    }
}

/// Abre uma URL http/https no navegador, só pelo agente `browser`.
fn open_url_tool() -> ToolSpec {
    ToolSpec {
        name: "open_url".into(),
        description: "Abre um endereço http:// ou https:// no navegador.".into(),
        schema: json!({
            "type": "object",
            "properties": {
                "url": {"type": "string", "minLength": 1, "maxLength": 500}
            },
            "required": ["url"],
            "additionalProperties": false
        }),
        category: Category::Browser,
        risk: Risk::Write,
        mode: ExecMode::Action,
        timeout: Duration::from_secs(5),
        agents: vec!["browser".into()],
        sensitive: false,
    }
}

/// Roda uma tarefa do catálogo do usuário. Dangerous: o modelo só gera o pedido; o usuário confirma.
fn run_task_tool() -> ToolSpec {
    ToolSpec {
        name: "run_task".into(),
        description:
            "Pede para rodar uma tarefa do catálogo pelo id. Exige confirmação do usuário.".into(),
        schema: json!({
            "type": "object",
            "properties": {
                "id": {"type": "string", "minLength": 1, "maxLength": 40},
                "params": {"type": "object", "additionalProperties": {"type": "string"}}
            },
            "required": ["id"],
            "additionalProperties": false
        }),
        category: Category::Tasks,
        risk: Risk::Dangerous,
        mode: ExecMode::Action,
        timeout: Duration::from_secs(5),
        agents: vec!["tasks".into()],
        sensitive: true,
    }
}

const MAX_DEPTH: usize = 8;

/// Valida `value` contra o subconjunto de JSON Schema usado pelas ferramentas:
/// `type`, `properties`, `required`, `additionalProperties` (ausente conta como falso; `true` aceita tudo; um schema valida
/// cada campo extra),
/// `enum`, `minLength`, `maxLength`, `minimum`, `maximum`, `items` e `maxItems`.
pub fn validate(schema: &Value, value: &Value) -> Result<(), String> {
    check(schema, value, "argumentos", 0)
}

fn check(schema: &Value, value: &Value, path: &str, depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("{path}: aninhamento demais"));
    }
    if let Some(options) = schema["enum"].as_array()
        && !options.contains(value)
    {
        return Err(format!("{path}: valor fora da lista permitida"));
    }
    match schema["type"].as_str() {
        Some("object") => {
            let obj = value
                .as_object()
                .ok_or_else(|| format!("{path}: esperava um objeto"))?;
            if let Some(required) = schema["required"].as_array() {
                for key in required.iter().filter_map(Value::as_str) {
                    if !obj.contains_key(key) {
                        return Err(format!("falta o campo obrigatório '{key}'"));
                    }
                }
            }
            let props = schema["properties"].as_object();
            let extra = &schema["additionalProperties"];
            for (key, val) in obj {
                let sub = match props.and_then(|p| p.get(key)) {
                    Some(sub) => sub,
                    None if *extra == json!(true) => continue,
                    None if extra.is_object() => extra,
                    None => return Err(format!("campo não previsto '{key}'")),
                };
                check(sub, val, &format!("{path}.{key}"), depth + 1)?;
            }
            Ok(())
        }
        Some("string") => {
            let s = value
                .as_str()
                .ok_or_else(|| format!("{path}: esperava texto"))?;
            let len = s.chars().count() as u64;
            if let Some(min) = schema["minLength"].as_u64()
                && len < min
            {
                return Err(format!("{path}: menor que {min} caracteres"));
            }
            if let Some(max) = schema["maxLength"].as_u64()
                && len > max
            {
                return Err(format!("{path}: maior que {max} caracteres"));
            }
            Ok(())
        }
        Some(kind @ ("integer" | "number")) => {
            let n = if kind == "integer" {
                value.as_i64().map(|i| i as f64)
            } else {
                value.as_f64()
            }
            .ok_or_else(|| {
                format!(
                    "{path}: esperava número {}",
                    if kind == "integer" { "inteiro" } else { "" }
                )
            })?;
            if let Some(min) = schema["minimum"].as_f64()
                && n < min
            {
                return Err(format!("{path}: menor que {min}"));
            }
            if let Some(max) = schema["maximum"].as_f64()
                && n > max
            {
                return Err(format!("{path}: maior que {max}"));
            }
            Ok(())
        }
        Some("boolean") => value
            .is_boolean()
            .then_some(())
            .ok_or_else(|| format!("{path}: esperava verdadeiro ou falso")),
        Some("array") => {
            let items = value
                .as_array()
                .ok_or_else(|| format!("{path}: esperava uma lista"))?;
            if let Some(max) = schema["maxItems"].as_u64()
                && items.len() as u64 > max
            {
                return Err(format!("{path}: mais de {max} itens"));
            }
            if schema.get("items").is_some() {
                for (i, item) in items.iter().enumerate() {
                    check(&schema["items"], item, &format!("{path}[{i}]"), depth + 1)?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, risk: Risk, agents: &[&str], schema: Value) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: "d".into(),
            schema,
            category: Category::Omarchy,
            risk,
            mode: if risk == Risk::Read {
                ExecMode::Query
            } else {
                ExecMode::Action
            },
            timeout: Duration::from_secs(5),
            agents: agents.iter().map(|s| s.to_string()).collect(),
            sensitive: false,
        }
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn reg() -> Registry {
        let mut r = Registry::new();
        r.register(spec(
            "get_themes",
            Risk::Read,
            &["system"],
            json!({"type":"object","properties":{},"additionalProperties":false}),
        ))
        .unwrap();
        r.register(spec(
            "apaga_tudo",
            Risk::Dangerous,
            &["system"],
            json!({"type":"object"}),
        ))
        .unwrap();
        r
    }

    #[test]
    fn ferramenta_autorizada_passa() {
        let r = reg();
        let s = r
            .authorize("system", &strs(&["get_themes"]), "get_themes", &json!({}))
            .unwrap();
        assert_eq!(s.name, "get_themes");
    }

    #[test]
    fn ferramenta_nao_autorizada_e_negada() {
        let r = reg();
        // O agente não lista a ferramenta.
        assert_eq!(
            r.authorize("system", &strs(&[]), "get_themes", &json!({}))
                .unwrap_err(),
            Denial::NotAllowedForAgent {
                agent: "system".into(),
                tool: "get_themes".into()
            }
        );
        // O agente lista, mas o registro não o autoriza.
        assert_eq!(
            r.authorize("desktop", &strs(&["get_themes"]), "get_themes", &json!({}))
                .unwrap_err(),
            Denial::NotAuthorizedInRegistry {
                agent: "desktop".into(),
                tool: "get_themes".into()
            }
        );
        // Ferramenta que não existe.
        assert_eq!(
            r.authorize("system", &strs(&["x"]), "x", &json!({}))
                .unwrap_err(),
            Denial::UnknownTool("x".into())
        );
    }

    #[test]
    fn write_e_dangerous_autorizam_sem_confirmacao_no_registro() {
        let r = reg();
        let s = r
            .authorize("system", &strs(&["apaga_tudo"]), "apaga_tudo", &json!({}))
            .unwrap();
        assert_eq!(s.risk, Risk::Dangerous);
    }

    #[test]
    fn argumento_fora_do_schema() {
        let r = reg();
        let e = r
            .authorize(
                "system",
                &strs(&["get_themes"]),
                "get_themes",
                &json!({"extra": 1}),
            )
            .unwrap_err();
        assert!(
            matches!(e, Denial::InvalidArguments(ref m) if m.contains("extra")),
            "{e:?}"
        );
        let e = r
            .authorize(
                "system",
                &strs(&["get_themes"]),
                "get_themes",
                &json!("texto"),
            )
            .unwrap_err();
        assert!(matches!(e, Denial::InvalidArguments(_)));
    }

    #[test]
    fn registro_recusa_duplicata_e_nome_invalido() {
        let mut r = reg();
        assert!(
            r.register(spec(
                "get_themes",
                Risk::Read,
                &[],
                json!({"type":"object"})
            ))
            .is_err()
        );
        assert!(
            r.register(spec(
                "nome com espaço",
                Risk::Read,
                &[],
                json!({"type":"object"})
            ))
            .is_err()
        );
        assert!(
            r.register(spec("", Risk::Read, &[], json!({"type":"object"})))
                .is_err()
        );
    }

    #[test]
    fn schema_obrigatorios_tipos_e_limites() {
        let schema = json!({
            "type": "object",
            "properties": {
                "route": {"type": "string", "minLength": 1, "maxLength": 5},
                "limit": {"type": "integer", "minimum": 1, "maximum": 10},
                "mode": {"type": "string", "enum": ["a", "b"]},
                "on": {"type": "boolean"},
                "tags": {"type": "array", "items": {"type": "string"}, "maxItems": 2}
            },
            "required": ["route"],
            "additionalProperties": false
        });
        assert!(
            validate(
                &schema,
                &json!({"route": "abc", "limit": 3, "mode": "a", "on": true, "tags": ["x"]})
            )
            .is_ok()
        );
        assert!(
            validate(&schema, &json!({})).unwrap_err().contains("route"),
            "obrigatório"
        );
        assert!(
            validate(&schema, &json!({"route": "abcdef"})).is_err(),
            "maxLength"
        );
        assert!(
            validate(&schema, &json!({"route": ""})).is_err(),
            "minLength"
        );
        assert!(
            validate(&schema, &json!({"route": "a", "limit": 0})).is_err(),
            "minimum"
        );
        assert!(
            validate(&schema, &json!({"route": "a", "limit": 11})).is_err(),
            "maximum"
        );
        assert!(
            validate(&schema, &json!({"route": "a", "limit": 1.5})).is_err(),
            "inteiro"
        );
        assert!(
            validate(&schema, &json!({"route": "a", "limit": "3"})).is_err(),
            "tipo"
        );
        assert!(
            validate(&schema, &json!({"route": "a", "mode": "c"})).is_err(),
            "enum"
        );
        assert!(
            validate(&schema, &json!({"route": "a", "on": "sim"})).is_err(),
            "booleano"
        );
        assert!(
            validate(&schema, &json!({"route": "a", "tags": ["x", "y", "z"]})).is_err(),
            "maxItems"
        );
        assert!(
            validate(&schema, &json!({"route": "a", "tags": [1]})).is_err(),
            "items"
        );
        assert!(
            validate(&schema, &json!({"route": "a", "outro": 1})).is_err(),
            "propriedade extra"
        );
    }

    #[test]
    fn builtin_so_tem_leitura_e_delegar_e_do_orquestrador() {
        let r = Registry::builtin();
        for name in [
            "get_windows",
            "get_workspaces",
            "get_monitors",
            "get_shortcuts",
            "get_applications",
            "get_omarchy_commands",
            "get_command_details",
            "get_themes",
            "get_plugins",
            "delegate_agent",
        ] {
            let s = r.get(name).unwrap_or_else(|| panic!("falta {name}"));
            assert_eq!(s.risk, Risk::Read, "{name}");
            assert!(!s.agents.is_empty(), "{name}");
        }
        assert_eq!(
            r.get("delegate_agent").unwrap().agents,
            vec!["orchestrator"]
        );
        assert!(
            r.authorize(
                "desktop",
                &strs(&["delegate_agent"]),
                "delegate_agent",
                &json!({"agent": "system", "task": "x"})
            )
            .is_err()
        );
        assert!(
            r.authorize(
                "orchestrator",
                &strs(&["delegate_agent"]),
                "delegate_agent",
                &json!({"agent": "system", "task": "quais temas?"})
            )
            .is_ok()
        );
    }

    // T5
    #[test]
    fn builtin_read_screen_e_so_do_browser_e_vision_com_schema_estrito() {
        let r = Registry::builtin();
        let s = r.get("read_screen").expect("falta read_screen");
        assert_eq!(s.risk, Risk::Read);
        assert_eq!(s.category, Category::Vision);
        assert_eq!(s.mode, ExecMode::Query);
        assert_eq!(s.timeout, Duration::from_secs(25));
        assert!(s.sensitive);
        assert_eq!(s.agents, vec!["browser", "vision"]);
        let ok = |agent: &str, args: Value| {
            r.authorize(agent, &strs(&["read_screen"]), "read_screen", &args)
        };
        assert!(ok("vision", json!({"target": "screen"})).is_ok());
        assert!(ok("browser", json!({"target": "active_window"})).is_ok());
        assert!(ok("vision", json!({"target": "monitor"})).is_err());
        assert!(ok("browser", json!({})).is_err());
        assert!(ok("vision", json!({"target": "screen", "x": 1})).is_err());
        assert!(ok("orchestrator", json!({"target": "screen"})).is_err());
        assert!(ok("desktop", json!({"target": "screen"})).is_err());
        assert!(ok("system", json!({"target": "screen"})).is_err());
    }

    #[test]
    fn builtin_marca_ferramentas_sensiveis() {
        let r = Registry::builtin();
        assert_eq!(
            r.sensitive_tools().into_iter().collect::<Vec<_>>(),
            vec![
                "click_text",
                "fill_field",
                "get_windows",
                "get_workspaces",
                "list_directory",
                "read_page_text",
                "read_screen",
                "read_tmux",
                "read_workspace",
                "run_task",
                "send_shortcut",
                "tmux_send",
                "type_text"
            ]
        );
        assert_eq!(r.tool_agents()["get_themes"], vec!["system"]);
    }

    #[test]
    fn builtin_valida_argumentos_das_consultas() {
        let r = Registry::builtin();
        let allowed = strs(&["get_applications", "get_command_details"]);
        assert!(
            r.authorize(
                "desktop",
                &allowed,
                "get_applications",
                &json!({"query": "fire", "limit": 5})
            )
            .is_ok()
        );
        assert!(
            r.authorize(
                "desktop",
                &allowed,
                "get_applications",
                &json!({"limit": 1000})
            )
            .is_err()
        );
        assert!(
            r.authorize("system", &allowed, "get_command_details", &json!({}))
                .is_err()
        );
    }

    const WRITE_TOOLS: [&str; 6] = [
        "focus_workspace",
        "move_window_to_workspace",
        "switch_workspace",
        "focus_direction",
        "toggle_fullscreen",
        "toggle_floating",
    ];

    #[test]
    fn builtin_tem_6_write_e_2_dangerous_nao_leitura() {
        let r = Registry::builtin();
        for name in WRITE_TOOLS {
            let s = r.get(name).unwrap_or_else(|| panic!("falta {name}"));
            assert_eq!(s.risk, Risk::Write, "{name}");
            assert_eq!(s.mode, ExecMode::Action, "{name}");
            assert_eq!(s.agents, vec!["desktop"], "{name}");
        }
        let c = r
            .get("close_active_window")
            .expect("falta close_active_window");
        assert_eq!(c.risk, Risk::Dangerous);
        assert_eq!(c.agents, vec!["desktop"]);
        let n = r.specs().filter(|s| s.risk != Risk::Read).count();
        assert_eq!(
            n, 15,
            "6 Write + web_search + open_url + close_active_window + tmux_send + 4 ações do Grupo A + run_task"
        );
    }

    // T28
    #[test]
    fn builtin_run_task_e_dangerous_sensivel_so_do_agente_tasks() {
        let r = Registry::builtin();
        let t = r.get("run_task").expect("falta run_task");
        assert_eq!(t.risk, Risk::Dangerous);
        assert!(t.sensitive);
        assert_eq!(t.category, Category::Tasks);
        assert_eq!(t.mode, ExecMode::Action);
        assert_eq!(t.agents, vec!["tasks"]);
        assert_eq!(t.timeout, Duration::from_secs(5));
        assert!(r.sensitive_tools().contains("run_task"));
        assert_eq!(r.specs().filter(|s| s.risk != Risk::Read).count(), 15);
    }

    // T29
    #[test]
    fn run_task_recusa_args_invalidos() {
        let r = Registry::builtin();
        let allowed = strs(&["run_task"]);
        let go = |agent: &str, a: Value| r.authorize(agent, &allowed, "run_task", &a);
        assert!(go("tasks", json!({"id": "limpar_cache"})).is_ok());
        assert!(go("tasks", json!({"id": "x", "params": {"a": "b"}})).is_ok());
        assert!(go("tasks", json!({"id": "x", "params": {}})).is_ok());
        for bad in [
            json!({}),
            json!({"params": {"a": "b"}}),
            json!({"id": ""}),
            json!({"id": "a".repeat(41)}),
            json!({"id": 1}),
            json!({"id": "x", "extra": 1}),
            json!({"id": "x", "params": {"a": 1}}),
            json!({"id": "x", "params": "texto"}),
        ] {
            assert!(
                matches!(go("tasks", bad.clone()), Err(Denial::InvalidArguments(_))),
                "{bad}"
            );
        }
        assert!(go("tasks", json!({"id": "a".repeat(40)})).is_ok());
        assert!(matches!(
            go("desktop", json!({"id": "x"})),
            Err(Denial::NotAuthorizedInRegistry { .. })
        ));
    }

    #[test]
    fn builtin_valida_argumentos_das_acoes() {
        let r = Registry::builtin();
        let allowed = strs(&[
            "focus_workspace",
            "switch_workspace",
            "focus_direction",
            "toggle_fullscreen",
            "toggle_floating",
            "close_active_window",
        ]);
        let ok = |t: &str, a: Value| r.authorize("desktop", &allowed, t, &a);
        assert!(ok("focus_workspace", json!({"workspace": 3})).is_ok());
        for bad in [
            json!({"workspace": 0}),
            json!({"workspace": 11}),
            json!({"workspace": "3"}),
            json!({"workspace": 3, "x": 1}),
            json!({}),
        ] {
            assert!(
                matches!(
                    ok("focus_workspace", bad.clone()),
                    Err(Denial::InvalidArguments(_))
                ),
                "{bad}"
            );
        }
        assert!(ok("switch_workspace", json!({"direction": "next"})).is_ok());
        assert!(ok("switch_workspace", json!({"direction": "x"})).is_err());
        assert!(ok("focus_direction", json!({"direction": "l"})).is_ok());
        assert!(ok("toggle_fullscreen", json!({"mode": "maximized"})).is_ok());
        assert!(ok("toggle_floating", json!({})).is_ok());
        assert!(ok("toggle_floating", json!({"a": 1})).is_err());
        assert!(ok("close_active_window", json!({})).is_ok());
    }

    // T4
    #[test]
    fn builtin_read_workspace_e_read_sensivel_so_do_vision() {
        let r = Registry::builtin();
        let s = r.get("read_workspace").expect("falta read_workspace");
        assert_eq!(s.risk, Risk::Read);
        assert_eq!(s.category, Category::Vision);
        assert_eq!(s.mode, ExecMode::Query);
        assert_eq!(s.timeout, Duration::from_secs(40));
        assert!(s.sensitive);
        assert_eq!(s.agents, vec!["vision"]);
        assert!(r.sensitive_tools().contains("read_workspace"));
    }

    // T5
    #[test]
    fn read_workspace_recusa_args_invalidos() {
        let r = Registry::builtin();
        let allowed = strs(&["read_workspace"]);
        let go = |agent: &str, a: Value| r.authorize(agent, &allowed, "read_workspace", &a);
        assert!(go("vision", json!({"workspace": 1})).is_ok());
        assert!(go("vision", json!({"workspace": 10})).is_ok());
        for bad in [
            json!({}),
            json!({"workspace": 0}),
            json!({"workspace": 11}),
            json!({"workspace": "3"}),
            json!({"workspace": 3, "reveal": true}),
        ] {
            assert!(
                matches!(go("vision", bad.clone()), Err(Denial::InvalidArguments(_))),
                "{bad}"
            );
        }
        assert!(go("desktop", json!({"workspace": 3})).is_err());
    }

    // T7 (CA4)
    #[test]
    fn builtin_web_search_e_write_de_browser_e_desktop_com_schema_estrito() {
        let r = Registry::builtin();
        let s = r.get("web_search").expect("falta web_search");
        assert_eq!(s.risk, Risk::Write);
        assert_eq!(s.mode, ExecMode::Action);
        assert_eq!(s.category, Category::Browser);
        assert_eq!(s.agents, vec!["browser", "desktop"]);
        assert_eq!(s.timeout, Duration::from_secs(5));
        assert!(!s.sensitive);
        assert!(!r.sensitive_tools().contains("web_search"));
        let allowed = strs(&["web_search"]);
        let go = |agent: &str, args: Value| r.authorize(agent, &allowed, "web_search", &args);
        for agent in ["browser", "desktop"] {
            assert!(go(agent, json!({"query": "kubernetes"})).is_ok(), "{agent}");
            for scope in ["web", "news", "images", "videos", "duckduckgo"] {
                assert!(
                    go(agent, json!({"query": "kubernetes", "scope": scope})).is_ok(),
                    "{agent} {scope}"
                );
            }
            assert!(go(agent, json!({"query": "a".repeat(100)})).is_ok());
            for bad in [
                json!({}),
                json!({"query": ""}),
                json!({"query": "a".repeat(101)}),
                json!({"query": "kubernetes", "scope": "maps"}),
                json!({"query": "kubernetes", "extra": true}),
                json!({"query": 3}),
            ] {
                assert!(
                    matches!(go(agent, bad.clone()), Err(Denial::InvalidArguments(_))),
                    "{agent} {bad}"
                );
            }
        }
        assert!(matches!(
            go("system", json!({"query": "kubernetes"})),
            Err(Denial::NotAuthorizedInRegistry { .. })
        ));
        assert!(matches!(
            r.authorize(
                "desktop",
                &strs(&["other"]),
                "web_search",
                &json!({"query": "kubernetes"})
            ),
            Err(Denial::NotAllowedForAgent { .. })
        ));
    }

    #[test]
    fn builtin_open_url_e_write_so_do_browser_com_url_estrita() {
        let r = Registry::builtin();
        let s = r.get("open_url").expect("falta open_url");
        assert_eq!(s.risk, Risk::Write);
        assert_eq!(s.mode, ExecMode::Action);
        assert_eq!(s.category, Category::Browser);
        assert_eq!(s.agents, vec!["browser"]);
        assert_eq!(s.timeout, Duration::from_secs(5));
        assert!(!s.sensitive);
        assert!(!r.sensitive_tools().contains("open_url"));
        let allowed = strs(&["open_url"]);
        let go = |agent: &str, args: Value| r.authorize(agent, &allowed, "open_url", &args);
        assert!(go("browser", json!({"url": "https://example.com/a?b=1"})).is_ok());
        assert!(go("browser", json!({"url": "http://localhost:8080/"})).is_ok());
        for bad in [
            json!({}),
            json!({"url": ""}),
            json!({"url": "javascript:alert(1)"}),
            json!({"url": "file:///etc/passwd"}),
            json!({"url": "https://user:pass@example.com"}),
            json!({"url": "https://example.com/SEGREDO\u{7}"}),
            json!({"url": "https://exa mple.com"}),
            json!({"url": format!("https://example.com/{}", "a".repeat(600))}),
            json!({"url": "https://example.com", "extra": true}),
            json!({"url": 3}),
        ] {
            match go("browser", bad.clone()) {
                Err(Denial::InvalidArguments(m)) => {
                    assert!(!m.contains("SEGREDO"), "{bad}: {m}");
                }
                other => panic!("deveria negar {bad}: {other:?}"),
            }
        }
        for agent in ["desktop", "system", "vision", "orchestrator"] {
            assert!(
                matches!(
                    go(agent, json!({"url": "https://example.com"})),
                    Err(Denial::NotAuthorizedInRegistry { .. })
                ),
                "{agent}"
            );
        }
        assert!(matches!(
            r.authorize(
                "browser",
                &strs(&["web_search"]),
                "open_url",
                &json!({"url": "https://example.com"})
            ),
            Err(Denial::NotAllowedForAgent { .. })
        ));
    }

    // T11 (CA7)
    #[test]
    fn builtin_list_directory_e_read_sensivel_de_system_e_vision() {
        let r = Registry::builtin();
        let s = r.get("list_directory").expect("falta list_directory");
        assert_eq!(s.risk, Risk::Read);
        assert_eq!(s.mode, ExecMode::Query);
        assert_eq!(s.timeout, Duration::from_secs(10));
        assert!(s.sensitive);
        assert!(r.sensitive_tools().contains("list_directory"));
        let mut agentes = s.agents.clone();
        agentes.sort();
        assert_eq!(agentes, vec!["system", "vision"]);
    }

    // T11 (CA7)
    #[test]
    fn list_directory_recusa_args_invalidos() {
        let r = Registry::builtin();
        let allowed = strs(&["list_directory"]);
        let go = |agent: &str, a: Value| r.authorize(agent, &allowed, "list_directory", &a);
        assert!(go("vision", json!({"path": "/x/Downloads"})).is_ok());
        assert!(go("system", json!({"path": "/x/Downloads"})).is_ok());
        for bad in [
            json!({}),
            json!({"path": ""}),
            json!({"path": 3}),
            json!({"path": "/x", "recursive": true}),
        ] {
            assert!(
                matches!(go("vision", bad.clone()), Err(Denial::InvalidArguments(_))),
                "{bad}"
            );
        }
        assert!(go("desktop", json!({"path": "/x"})).is_err());
        assert!(go("orchestrator", json!({"path": "/x"})).is_err());
    }

    // T2 (B)
    #[test]
    fn builtin_read_tmux_e_page_e_do_desktop_e_vision_sensiveis() {
        let r = Registry::builtin();
        for (name, agents) in [
            ("read_tmux", vec!["desktop", "vision"]),
            ("read_page_text", vec!["desktop", "vision"]),
        ] {
            let s = r.get(name).unwrap_or_else(|| panic!("falta {name}"));
            assert_eq!(s.risk, Risk::Read, "{name}");
            assert_eq!(s.mode, ExecMode::Query, "{name}");
            assert_eq!(s.timeout, Duration::from_secs(5), "{name}");
            assert!(s.sensitive, "{name}");
            assert_eq!(s.agents, agents, "{name}");
        }
        let s = r.get("tmux_send").expect("falta tmux_send");
        assert_eq!(s.risk, Risk::Dangerous);
        assert_eq!(s.mode, ExecMode::Action);
        assert_eq!(s.category, Category::Desktop);
        assert_eq!(s.timeout, Duration::from_secs(15));
        assert!(s.sensitive);
        assert_eq!(s.agents, vec!["desktop"]);
    }

    // T2 (B)
    #[test]
    fn read_screen_query_e_read_tmux_e_page_e_tmux_send_validam_entrada() {
        let r = Registry::builtin();
        let screen = strs(&["read_screen"]);
        let rs = |a: Value| r.authorize("vision", &screen, "read_screen", &a);
        assert!(rs(json!({"target": "screen", "query": "erro"})).is_ok());
        for bad in [
            json!({"target": "screen", "query": ""}),
            json!({"target": "screen", "query": "a".repeat(101)}),
            json!({"target": "screen", "query": "SEGREDO\u{7}"}),
            json!({"target": "screen", "query": "SEGREDO\n"}),
            json!({"target": "screen", "query": "x", "extra": 1}),
        ] {
            match rs(bad.clone()) {
                Err(Denial::InvalidArguments(m)) => {
                    assert!(!m.contains("SEGREDO"), "{bad}: {m}");
                }
                other => panic!("deveria negar {bad}: {other:?}"),
            }
        }
        let tmux_read = strs(&["read_tmux"]);
        let rt = |agent: &str, a: Value| r.authorize(agent, &tmux_read, "read_tmux", &a);
        assert!(rt("vision", json!({})).is_ok());
        assert!(rt("desktop", json!({"target": "%3", "lines": 200})).is_ok());
        assert!(rt("desktop", json!({"target": "sessao.1", "lines": 500})).is_ok());
        for bad in [
            json!({"target": "-x"}),
            json!({"target": "a b"}),
            json!({"target": "%x"}),
            json!({"target": 3}),
            json!({"lines": 0}),
            json!({"lines": 501}),
            json!({"lines": "10"}),
            json!({"target": "%1", "extra": true}),
        ] {
            assert!(
                matches!(rt("vision", bad.clone()), Err(Denial::InvalidArguments(_))),
                "{bad}"
            );
        }
        assert!(rt("system", json!({})).is_err());
        let page = strs(&["read_page_text"]);
        let rp = |agent: &str, a: Value| r.authorize(agent, &page, "read_page_text", &a);
        assert!(rp("vision", json!({})).is_ok());
        assert!(rp("desktop", json!({})).is_ok());
        assert!(rp("desktop", json!({"x": 1})).is_err());
        assert!(rp("system", json!({})).is_err());
        let send = strs(&["tmux_send"]);
        let ts = |agent: &str, a: Value| r.authorize(agent, &send, "tmux_send", &a);
        assert!(ts("desktop", json!({"text": "echo oi"})).is_ok());
        assert!(ts("desktop", json!({"target": "%2", "text": "linha\noutra\tok"})).is_ok());
        assert!(ts("desktop", json!({"target": "%2", "text": "a".repeat(500)})).is_ok());
        for bad in [
            json!({}),
            json!({"text": ""}),
            json!({"text": "a".repeat(501)}),
            json!({"text": "SEGREDO\u{0}"}),
            json!({"text": "SEGREDO\u{1b}"}),
            json!({"target": "; rm", "text": "ok"}),
            json!({"text": "ok", "extra": 1}),
        ] {
            match ts("desktop", bad.clone()) {
                Err(Denial::InvalidArguments(m)) => {
                    assert!(!m.contains("SEGREDO"), "{bad}: {m}");
                }
                other => panic!("deveria negar {bad}: {other:?}"),
            }
        }
        assert!(matches!(
            ts("vision", json!({"text": "ok"})),
            Err(Denial::NotAuthorizedInRegistry { .. })
        ));
    }

    #[test]
    fn builtin_acoes_do_grupo_a_sao_dangerous_sensiveis_e_validam_entrada() {
        let r = Registry::builtin();
        for name in ["type_text", "send_shortcut", "click_text", "fill_field"] {
            let s = r.get(name).unwrap_or_else(|| panic!("falta {name}"));
            assert_eq!(s.risk, Risk::Dangerous, "{name}");
            assert_eq!(s.mode, ExecMode::Action, "{name}");
            assert_eq!(s.category, Category::Desktop, "{name}");
            assert_eq!(s.timeout, Duration::from_secs(15), "{name}");
            assert!(s.sensitive, "{name}");
            assert_eq!(s.agents, vec!["browser", "desktop"], "{name}");
            assert!(r.sensitive_tools().contains(name));
        }
        let type_text = strs(&["type_text"]);
        let tt = |a: Value| r.authorize("desktop", &type_text, "type_text", &a);
        assert!(tt(json!({"text": "olá mundo"})).is_ok());
        assert!(tt(json!({"text": "a\nb\\tok", "alias": "browser"})).is_ok());
        for bad in [
            json!({}),
            json!({"text": ""}),
            json!({"text": "   "}),
            json!({"text": "a".repeat(501)}),
            json!({"text": "SEGREDO\u{0}"}),
            json!({"text": "SEGREDO\u{1b}"}),
            json!({"text": "oi", "alias": "firefox"}),
            json!({"text": "oi", "extra": 1}),
        ] {
            match tt(bad.clone()) {
                Err(Denial::InvalidArguments(m)) => {
                    assert!(!m.contains("SEGREDO"), "{bad}: {m}");
                }
                other => panic!("deveria negar {bad}: {other:?}"),
            }
        }
        assert!(tt(json!({"text": "oi"})).is_ok());
        assert!(matches!(
            r.authorize("vision", &type_text, "type_text", &json!({"text": "oi"})),
            Err(Denial::NotAuthorizedInRegistry { .. })
        ));
        assert!(matches!(
            r.authorize(
                "browser",
                &strs(&["tmux_send"]),
                "tmux_send",
                &json!({"text": "oi"})
            ),
            Err(Denial::NotAuthorizedInRegistry { .. })
        ));
        let shortcut = strs(&["send_shortcut"]);
        let ss = |a: Value| r.authorize("desktop", &shortcut, "send_shortcut", &a);
        for good in ["save", "undo", "redo", "copy", "paste", "select_all", "cut"] {
            assert!(ss(json!({"shortcut": good})).is_ok(), "{good}");
        }
        for bad in [
            json!({}),
            json!({"shortcut": "ctrl+s"}),
            json!({"shortcut": "SAVE"}),
            json!({"shortcut": "save", "extra": 1}),
        ] {
            assert!(
                matches!(ss(bad.clone()), Err(Denial::InvalidArguments(_))),
                "{bad}"
            );
        }
        let click = strs(&["click_text"]);
        let ct = |a: Value| r.authorize("desktop", &click, "click_text", &a);
        assert!(ct(json!({"text": "Enviar"})).is_ok());
        for bad in [
            json!({}),
            json!({"text": ""}),
            json!({"text": "a".repeat(201)}),
            json!({"text": "SEGREDO\n"}),
            json!({"text": "oi", "extra": 1}),
        ] {
            match ct(bad.clone()) {
                Err(Denial::InvalidArguments(m)) => {
                    assert!(!m.contains("SEGREDO"), "{bad}: {m}");
                }
                other => panic!("deveria negar {bad}: {other:?}"),
            }
        }
        let fill = strs(&["fill_field"]);
        let ff = |a: Value| r.authorize("desktop", &fill, "fill_field", &a);
        assert!(ff(json!({"field": "Nome", "value": "Ana"})).is_ok());
        for bad in [
            json!({}),
            json!({"field": "Nome"}),
            json!({"field": "", "value": "Ana"}),
            json!({"field": "a".repeat(101), "value": "Ana"}),
            json!({"field": "SEGREDO\n", "value": "Ana"}),
            json!({"field": "Nome", "value": ""}),
            json!({"field": "Nome", "value": "a".repeat(501)}),
            json!({"field": "Nome", "value": "SEGREDO\u{0}"}),
            json!({"field": "Nome", "value": "Ana", "extra": 1}),
        ] {
            match ff(bad.clone()) {
                Err(Denial::InvalidArguments(m)) => {
                    assert!(!m.contains("SEGREDO"), "{bad}: {m}");
                }
                other => panic!("deveria negar {bad}: {other:?}"),
            }
        }
    }

}
