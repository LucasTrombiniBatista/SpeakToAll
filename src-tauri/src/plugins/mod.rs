//! Plugins e loja (Fase 6, decisão D5 do plano): o código dos plugins roda num webview oculto
//! (`plugins/plugin-host.html`), não mais no processo Node.
//!
//! - `manifest`: validação do `manifest.json` e comparação de versões (paridade com `plugins/index.js`);
//! - `host`: estado dos plugins, `processText` com prazo, eventos, comandos e kill switch;
//! - `store`: catálogo e instalação pelos Releases do GitHub (paridade com `plugins/store.js`);
//! - `app`: a ligação com o app de verdade (janela oculta, eventos, bandeja);
//! - `commands`: os comandos IPC da janela principal e os da janela `plugins`.

pub mod app;
pub mod commands;
pub mod host;
pub mod manifest;
pub mod store;

/// Comando registrado por um plugin (aparece na aba Plugins e na bandeja).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandInfo {
    pub plugin_id: String,
    pub id: String,
    pub name: String,
    pub plugin_name: String,
}
