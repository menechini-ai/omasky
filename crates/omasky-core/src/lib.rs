//! Núcleo do Omasky: configuração, máquina de estados, protocolo do socket, daemon e cliente.
//!
//! Os módulos de voz, comandos locais, política e execução ficam em crates próprios
//! (`omasky-ears`, `omasky-mouth`, `omasky-intents`, `omasky-policy`, `omasky-hands`).

pub mod autonomy;
pub mod client;
pub mod config;
pub mod daemon;
pub mod desktop;
pub mod host;
pub mod modes;
pub mod notes;
pub mod overlay;
pub mod protocol;
pub mod safe_read;
pub mod settings;
pub mod setup;
pub mod state;
pub mod step;
pub mod task_service;
pub mod tasks;
pub mod user_intents;
pub mod vision;
