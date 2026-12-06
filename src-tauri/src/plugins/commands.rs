//! Comandos IPC de plugins e loja.
//!
//! Dois grupos, com permissões separadas (capabilities `main` e `plugins`):
//! - `plugins_*` e `store_*`: a tela de Plugins da janela principal (canais `plugins:*` e `store:*` do Electron);
//! - `plugin_*`: a API que o código dos plugins usa, só para a janela oculta `plugins`.

use std::sync::Arc;

use serde_json::Value;
use tauri::{AppHandle, Runtime, State};
use tauri_plugin_opener::OpenerExt;

use super::{host::PluginHost, store::Store};
use crate::{commands::blocking, notes::Notes};

/* ---------- janela principal ---------- */

#[tauri::command]
pub async fn plugins_list(host: State<'_, Arc<PluginHost>>) -> Result<Vec<Value>, String> {
    Ok(host.list())
}

#[tauri::command]
pub async fn plugins_enable(host: State<'_, Arc<PluginHost>>, id: String) -> Result<Vec<Value>, String> {
    host.enable(&id).await
}

#[tauri::command]
pub async fn plugins_disable(host: State<'_, Arc<PluginHost>>, id: String) -> Result<Vec<Value>, String> {
    host.disable(&id)
}

#[tauri::command]
pub async fn plugins_reload(host: State<'_, Arc<PluginHost>>) -> Result<Vec<Value>, String> {
    Ok(host.reload().await)
}

#[tauri::command]
pub async fn plugins_run_command(host: State<'_, Arc<PluginHost>>, plugin_id: String, command_id: String) -> Result<(), String> {
    host.run_command(&plugin_id, &command_id).await
}

/// Abre a pasta de plugins no Explorer.
#[tauri::command]
pub async fn plugins_open_folder<R: Runtime>(app: AppHandle<R>, host: State<'_, Arc<PluginHost>>) -> Result<(), String> {
    let dir = host.dir().to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    app.opener().open_path(dir.to_string_lossy(), None::<&str>).map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn store_catalog(store: State<'_, Arc<Store>>) -> Result<Value, String> {
    store.fetch_catalog().await
}

#[tauri::command]
pub async fn store_install(store: State<'_, Arc<Store>>, id: String) -> Result<Value, String> {
    store.install(&id).await
}

#[tauri::command]
pub async fn store_uninstall(store: State<'_, Arc<Store>>, id: String) -> Result<Vec<Value>, String> {
    store.uninstall(&id).await
}

#[tauri::command]
pub async fn store_updates(store: State<'_, Arc<Store>>) -> Result<Vec<Value>, String> {
    store.check_updates().await
}

#[tauri::command]
pub async fn store_update(store: State<'_, Arc<Store>>, id: String) -> Result<Value, String> {
    store.update(&id).await
}

/* ---------- janela dos plugins: protocolo com a página ---------- */

/// A página carregou e já escuta as mensagens do Rust.
#[tauri::command]
pub async fn plugin_host_ready(host: State<'_, Arc<PluginHost>>) -> Result<(), String> {
    host.page_ready();
    Ok(())
}

/// Resposta a um pedido (`load`, `process`, `run-command`).
#[tauri::command]
pub async fn plugin_host_reply(host: State<'_, Arc<PluginHost>>, id: u64, ok: bool, value: Value) -> Result<(), String> {
    host.reply(id, ok, value);
    Ok(())
}

/// Comandos e processadores atuais de um plugin (`commands: [{id, name}]`).
#[tauri::command]
pub async fn plugin_host_state(host: State<'_, Arc<PluginHost>>, plugin_id: String, commands: Value, processors: usize) -> Result<(), String> {
    let commands = commands
        .as_array()
        .map(|items| items.iter().filter_map(|item| Some((item.get("id")?.as_str()?.to_string(), item.get("name")?.as_str()?.to_string()))).collect())
        .unwrap_or_default();
    host.plugin_state(&plugin_id, commands, processors);
    Ok(())
}

/// Erro em tempo de execução de um plugin (evento, intervalo...).
#[tauri::command]
pub async fn plugin_host_fail(host: State<'_, Arc<PluginHost>>, plugin_id: String, message: String) -> Result<(), String> {
    host.fail(&plugin_id, &message);
    Ok(())
}

/* ---------- janela dos plugins: a API dos plugins ---------- */

#[tauri::command]
pub async fn plugin_notify(host: State<'_, Arc<PluginHost>>, plugin_id: String, message: String) -> Result<(), String> {
    host.notify(&plugin_id, &message);
    Ok(())
}

#[tauri::command]
pub async fn plugin_settings_get(host: State<'_, Arc<PluginHost>>) -> Result<Value, String> {
    Ok(host.get_settings())
}

#[tauri::command]
pub async fn plugin_data_load(host: State<'_, Arc<PluginHost>>, plugin_id: String) -> Result<Value, String> {
    let host = host.inner().clone();
    blocking(move || host.load_data(&plugin_id)).await
}

#[tauri::command]
pub async fn plugin_data_save(host: State<'_, Arc<PluginHost>>, plugin_id: String, data: Value) -> Result<(), String> {
    let host = host.inner().clone();
    blocking(move || host.save_data(&plugin_id, &data)).await
}

#[tauri::command]
pub async fn plugin_notes_list(notes: State<'_, Arc<Notes>>) -> Result<Value, String> {
    let notes = notes.inner().clone();
    Ok(Value::Array(blocking(move || notes.list()).await?))
}

#[tauri::command]
pub async fn plugin_notes_get(notes: State<'_, Arc<Notes>>, id: String) -> Result<Value, String> {
    let notes = notes.inner().clone();
    blocking(move || Ok(notes.get(&id).unwrap_or(Value::Null))).await
}

#[tauri::command]
pub async fn plugin_notes_create(notes: State<'_, Arc<Notes>>, partial: Value) -> Result<Value, String> {
    let notes = notes.inner().clone();
    blocking(move || notes.create(partial)).await
}

#[tauri::command]
pub async fn plugin_notes_update(notes: State<'_, Arc<Notes>>, id: String, patch: Value) -> Result<Value, String> {
    let notes = notes.inner().clone();
    blocking(move || Ok(notes.update(&id, patch)?.unwrap_or(Value::Null))).await
}

/// Nomes de todos os comandos do grupo da janela `plugins` (usado pelo teste de capabilities).
pub const PLUGIN_WINDOW_COMMANDS: [&str; 12] = [
    "plugin_host_ready", "plugin_host_reply", "plugin_host_state", "plugin_host_fail", "plugin_notify", "plugin_settings_get",
    "plugin_data_load", "plugin_data_save", "plugin_notes_list", "plugin_notes_get", "plugin_notes_create", "plugin_notes_update",
];

/// Nomes dos comandos da janela principal.
pub const MAIN_WINDOW_COMMANDS: [&str; 11] = [
    "plugins_list", "plugins_enable", "plugins_disable", "plugins_reload", "plugins_run_command", "plugins_open_folder",
    "store_catalog", "store_install", "store_uninstall", "store_updates", "store_update",
];
