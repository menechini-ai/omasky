//! Descoberta do ambiente Omarchy. Somente leitura: nada do que é encontrado é executado.
//!
//! Prefere interfaces estruturadas (`omarchy commands --json`, `hyprctl -j`, `manifest.json`
//! dos plugins). Os atalhos só existem como texto (`omarchy menu keybindings --print`) e são
//! lidos de forma defensiva. Não lê arquivos de configuração do usuário, só lista.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::process::Command;

#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("{0} indisponível")]
    Unavailable(String),
    #[error("falha ao consultar {0}: {1}")]
    Failed(String, String),
    #[error("comando '{0}' não encontrado no catálogo")]
    NotFound(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommandInfo {
    pub route: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub args: String,
    #[serde(default)]
    pub examples: Vec<String>,
    #[serde(default)]
    pub requires_sudo: bool,
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Shortcut {
    pub keys: String,
    pub action: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct App {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Plugin {
    pub id: String,
    pub name: String,
    pub kinds: Vec<String>,
    pub description: String,
}

pub struct Discovery {
    pub omarchy: String,
    pub hyprctl: String,
    pub plugins_dir: PathBuf,
    pub app_dirs: Vec<PathBuf>,
}

impl Default for Discovery {
    fn default() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));
        let system =
            std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        let mut app_dirs = vec![data.join("applications")];
        app_dirs.extend(
            system
                .split(':')
                .filter(|s| !s.is_empty())
                .map(|s| Path::new(s).join("applications")),
        );
        Self {
            omarchy: "omarchy".into(),
            hyprctl: "hyprctl".into(),
            // Plugins ficam ao lado da configuração do Omarchy (`~/.config/omarchy/plugins`).
            plugins_dir: std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"))
                .join("omarchy/plugins"),
            app_dirs,
        }
    }
}

/// Palavras da consulta, todas obrigatórias, sem diferenciar maiúsculas.
fn matches(query: &str, haystack: &str) -> bool {
    let h = haystack.to_lowercase();
    query
        .split_whitespace()
        .all(|w| h.contains(&w.to_lowercase()))
}

async fn run(bin: &str, args: &[&str]) -> Result<String, DiscoveryError> {
    let child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| DiscoveryError::Unavailable(bin.to_string()))?;
    let out = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .map_err(|_| DiscoveryError::Failed(bin.to_string(), "demorou demais".into()))?
        .map_err(|e| DiscoveryError::Failed(bin.to_string(), e.to_string()))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr)
            .lines()
            .next()
            .unwrap_or("sem mensagem")
            .to_string();
        return Err(DiscoveryError::Failed(bin.to_string(), msg));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

impl Discovery {
    /// Catálogo de comandos públicos (os ocultos ficam de fora).
    pub async fn commands(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<CommandInfo>, DiscoveryError> {
        let mut all = self.catalogue().await?;
        all.retain(|c| matches(query, &format!("{} {}", c.route, c.summary)));
        all.sort_by(|a, b| a.route.cmp(&b.route));
        all.truncate(limit);
        Ok(all)
    }

    pub async fn command_details(&self, route: &str) -> Result<CommandInfo, DiscoveryError> {
        let wanted = route.split_whitespace().collect::<Vec<_>>().join(" ");
        let wanted = wanted
            .strip_prefix("omarchy ")
            .unwrap_or(&wanted)
            .to_string();
        self.catalogue()
            .await?
            .into_iter()
            .find(|c| c.route.strip_prefix("omarchy ").unwrap_or(&c.route) == wanted)
            .ok_or(DiscoveryError::NotFound(route.to_string()))
    }

    async fn catalogue(&self) -> Result<Vec<CommandInfo>, DiscoveryError> {
        let text = run(&self.omarchy, &["commands", "--json"]).await?;
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| DiscoveryError::Failed("omarchy commands".into(), e.to_string()))?;
        let list = v["commands"].as_array().ok_or_else(|| {
            DiscoveryError::Failed("omarchy commands".into(), "sem 'commands'".into())
        })?;
        Ok(list
            .iter()
            .filter_map(|c| serde_json::from_value::<CommandInfo>(c.clone()).ok())
            .filter(|c| !c.hidden)
            .collect())
    }

    /// Atalhos do Hyprland, no formato "TECLAS → ação". Linhas que não seguem o formato são ignoradas.
    pub async fn shortcuts(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Shortcut>, DiscoveryError> {
        let text = run(&self.omarchy, &["menu", "keybindings", "--print"]).await?;
        Ok(parse_shortcuts(&text)
            .into_iter()
            .filter(|s| matches(query, &format!("{} {}", s.keys, s.action)))
            .take(limit)
            .collect())
    }

    pub async fn themes(&self) -> Result<Vec<String>, DiscoveryError> {
        let text = run(&self.omarchy, &["theme", "list"]).await?;
        Ok(text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect())
    }

    /// Plugins do shell, pelo `manifest.json` (só id, nome, tipos e descrição).
    pub fn plugins(&self) -> Vec<Plugin> {
        let Ok(entries) = std::fs::read_dir(&self.plugins_dir) else {
            return vec![];
        };
        let mut out: Vec<Plugin> = entries
            .flatten()
            .filter_map(|e| {
                let text = std::fs::read_to_string(e.path().join("manifest.json")).ok()?;
                let v: Value = serde_json::from_str(&text).ok()?;
                let folder = e.file_name().to_string_lossy().into_owned();
                Some(Plugin {
                    id: v["id"].as_str().unwrap_or(&folder).to_string(),
                    name: v["name"].as_str().unwrap_or(&folder).to_string(),
                    kinds: v["kinds"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|k| k.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default(),
                    description: v["description"].as_str().unwrap_or("").to_string(),
                })
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Aplicativos instalados (`.desktop` visíveis). Não expõe o campo `Exec`.
    pub fn applications(&self, query: &str, limit: usize) -> Vec<App> {
        let mut seen = std::collections::BTreeMap::new();
        // Diretórios na ordem de precedência: o primeiro arquivo com um id vence.
        for dir in &self.app_dirs {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for e in entries.flatten() {
                let path = e.path();
                if path.extension().and_then(|x| x.to_str()) != Some("desktop") {
                    continue;
                }
                let id = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if seen.contains_key(&id) {
                    continue;
                }
                if let Some(name) = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|t| desktop_name(&t))
                {
                    seen.insert(id, name);
                } else {
                    seen.insert(id, String::new()); // oculto: reserva o id para não aparecer de outro diretório
                }
            }
        }
        seen.into_iter()
            .filter(|(_, n)| !n.is_empty())
            .map(|(id, name)| App { id, name })
            .filter(|a| matches(query, &format!("{} {}", a.id, a.name)))
            .take(limit)
            .collect()
    }

    pub async fn monitors(&self) -> Result<Vec<Value>, DiscoveryError> {
        self.hypr(
            "monitors",
            &[
                "name",
                "description",
                "width",
                "height",
                "refreshRate",
                "scale",
                "focused",
                "activeWorkspace",
            ],
        )
        .await
    }

    pub async fn workspaces(&self) -> Result<Vec<Value>, DiscoveryError> {
        self.hypr("workspaces", &["id", "name", "monitor", "windows"])
            .await
    }

    /// Janelas abertas. Os títulos podem conter dados sensíveis (abas, documentos).
    pub async fn windows(&self) -> Result<Vec<Value>, DiscoveryError> {
        self.hypr(
            "clients",
            &[
                "address",
                "class",
                "title",
                "workspace",
                "monitor",
                "floating",
                "fullscreen",
                "pid",
            ],
        )
        .await
    }

    async fn hypr(&self, what: &str, fields: &[&str]) -> Result<Vec<Value>, DiscoveryError> {
        let text = run(&self.hyprctl, &["-j", what]).await?;
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| DiscoveryError::Failed(self.hyprctl.clone(), e.to_string()))?;
        let list = v.as_array().ok_or_else(|| {
            DiscoveryError::Failed(self.hyprctl.clone(), "esperava uma lista".into())
        })?;
        Ok(list
            .iter()
            .map(|item| {
                let mut o = serde_json::Map::new();
                for f in fields {
                    if let Some(x) = item.get(*f) {
                        o.insert((*f).to_string(), x.clone());
                    }
                }
                Value::Object(o)
            })
            .collect())
    }
}

fn parse_shortcuts(text: &str) -> Vec<Shortcut> {
    text.lines()
        .filter_map(|l| {
            let (keys, action) = l.split_once('→')?;
            let (keys, action) = (keys.trim(), action.trim());
            (!keys.is_empty() && !action.is_empty()).then(|| Shortcut {
                keys: keys.to_string(),
                action: action.to_string(),
            })
        })
        .collect()
}

/// `Name=` da seção `[Desktop Entry]`, ou `None` se o aplicativo estiver oculto.
fn desktop_name(text: &str) -> Option<String> {
    let mut in_entry = false;
    let (mut name, mut hidden) = (None, false);
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some(v) = line.strip_prefix("Name=") {
            name.get_or_insert(v.trim().to_string());
        } else if matches!(line, "NoDisplay=true" | "Hidden=true") {
            hidden = true;
        }
    }
    if hidden {
        None
    } else {
        name.filter(|n| !n.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(dir: &Path, name: &str, body: &str) -> String {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        omasky_testutil::wait_executable(&p);
        p.to_string_lossy().into_owned()
    }

    const CATALOGUE: &str = r#"{"ok":true,"commands":[
      {"route":"omarchy theme set","summary":"Apply a theme","args":"<name>","examples":["omarchy theme set Nord"],"requires_sudo":false,"hidden":false},
      {"route":"omarchy theme list","summary":"List available themes","args":"","examples":[],"requires_sudo":false,"hidden":false},
      {"route":"omarchy secret internal","summary":"x","args":"","examples":[],"requires_sudo":false,"hidden":true}]}"#;

    fn fake(dir: &Path) -> Discovery {
        let omarchy = script(
            dir,
            "omarchy",
            &format!(
                "case \"$1 $2\" in\n 'commands --json') cat <<'EOF'\n{CATALOGUE}\nEOF\n;;\n 'menu keybindings') printf 'SUPER + RETURN   → Terminal\\nlinha sem seta\\nSUPER + K → Keybindings\\n';;\n 'theme list') printf 'Nord\\nCatppuccin\\n\\n';;\n *) exit 3;;\nesac"
            ),
        );
        let hyprctl = script(
            dir,
            "hyprctl",
            "echo '[{\"name\":\"eDP-1\",\"width\":1920,\"height\":1200,\"token\":\"nao-deve-sair\"}]'",
        );
        Discovery {
            omarchy,
            hyprctl,
            plugins_dir: dir.join("plugins"),
            app_dirs: vec![dir.join("apps-user"), dir.join("apps-sys")],
        }
    }

    #[tokio::test]
    async fn catalogo_oculta_comandos_internos_e_filtra() {
        let d = tempfile::tempdir().unwrap();
        let disc = fake(d.path());
        let all = disc.commands("", 50).await.unwrap();
        assert_eq!(all.len(), 2);
        let themes = disc.commands("THEME apply", 50).await.unwrap();
        assert_eq!(themes.len(), 1);
        assert_eq!(themes[0].route, "omarchy theme set");
        assert_eq!(disc.commands("", 1).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn detalhes_com_ou_sem_prefixo() {
        let d = tempfile::tempdir().unwrap();
        let disc = fake(d.path());
        assert_eq!(
            disc.command_details("theme set").await.unwrap().examples,
            vec!["omarchy theme set Nord"]
        );
        assert!(disc.command_details("omarchy theme set").await.is_ok());
        assert!(matches!(
            disc.command_details("secret internal").await,
            Err(DiscoveryError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn atalhos_ignoram_linhas_fora_do_formato() {
        let d = tempfile::tempdir().unwrap();
        let s = fake(d.path()).shortcuts("", 10).await.unwrap();
        assert_eq!(
            s,
            vec![
                Shortcut {
                    keys: "SUPER + RETURN".into(),
                    action: "Terminal".into()
                },
                Shortcut {
                    keys: "SUPER + K".into(),
                    action: "Keybindings".into()
                }
            ]
        );
        assert_eq!(
            fake(d.path()).shortcuts("keybind", 10).await.unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn temas() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            fake(d.path()).themes().await.unwrap(),
            vec!["Nord", "Catppuccin"]
        );
    }

    #[tokio::test]
    async fn hyprctl_so_devolve_campos_conhecidos() {
        let d = tempfile::tempdir().unwrap();
        let m = fake(d.path()).monitors().await.unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0]["name"], "eDP-1");
        assert!(m[0].get("token").is_none());
    }

    #[tokio::test]
    async fn ferramenta_ausente_e_erro_claro() {
        let disc = Discovery {
            omarchy: "/nao/existe/omarchy".into(),
            ..Discovery::default()
        };
        assert!(matches!(
            disc.commands("", 5).await,
            Err(DiscoveryError::Unavailable(_))
        ));
    }

    #[test]
    fn plugins_pelo_manifesto() {
        let d = tempfile::tempdir().unwrap();
        let disc = fake(d.path());
        std::fs::create_dir_all(d.path().join("plugins/a")).unwrap();
        std::fs::write(
            d.path().join("plugins/a/manifest.json"),
            r#"{"id":"x.a","name":"A","kinds":["bar-widget"],"description":"d","segredo":"nao"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(d.path().join("plugins/quebrado")).unwrap();
        std::fs::write(d.path().join("plugins/quebrado/manifest.json"), "{ruim").unwrap();
        let p = disc.plugins();
        assert_eq!(
            p,
            vec![Plugin {
                id: "x.a".into(),
                name: "A".into(),
                kinds: vec!["bar-widget".into()],
                description: "d".into()
            }]
        );
    }

    #[test]
    fn aplicativos_ocultos_e_precedencia() {
        let d = tempfile::tempdir().unwrap();
        let disc = fake(d.path());
        for dir in ["apps-user", "apps-sys"] {
            std::fs::create_dir_all(d.path().join(dir)).unwrap();
        }
        std::fs::write(
            d.path().join("apps-user/foo.desktop"),
            "[Desktop Entry]\nName=Foo do usuário\nExec=foo --perigo\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("apps-sys/foo.desktop"),
            "[Desktop Entry]\nName=Foo do sistema\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("apps-sys/bar.desktop"),
            "[Desktop Entry]\nName=Bar\n[Desktop Action x]\nName=Ação\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("apps-sys/oculto.desktop"),
            "[Desktop Entry]\nName=Oculto\nNoDisplay=true\n",
        )
        .unwrap();
        std::fs::write(d.path().join("apps-sys/leia.txt"), "x").unwrap();
        let apps = disc.applications("", 10);
        assert_eq!(
            apps,
            vec![
                App {
                    id: "bar".into(),
                    name: "Bar".into()
                },
                App {
                    id: "foo".into(),
                    name: "Foo do usuário".into()
                }
            ]
        );
        assert_eq!(disc.applications("fo", 10).len(), 1);
    }
}
