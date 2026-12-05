// Comandos IPC próprios do app. Um por canal de `docs/ipc.md` já migrado:
// `settings:get` vira `settings_get` e assim por diante.
//
// Ficam num módulo próprio, e não no raiz do crate, porque o `#[tauri::command]` exporta os
// macros auxiliares para o raiz e os reimporta no módulo atual: no raiz, os dois nomes colidem.

use std::sync::Mutex;

use serde_json::Value;
use tauri::{AppHandle, Emitter, Runtime, State};

use crate::{config::Config, i18n::I18n, lock, settings, translations, tray, windows};

/// Configurações completas (`settings:get`).
#[tauri::command]
pub async fn settings_get(config: State<'_, Mutex<Config>>) -> Result<Value, String> {
    Ok(lock(&config).get())
}

/// Aplica um patch (`settings:set`) e devolve as configurações atualizadas.
/// Emite `settings:changed` com as configurações completas só se alguma chave mudou de fato.
#[tauri::command]
pub async fn settings_set<R: Runtime>(app: AppHandle<R>, config: State<'_, Mutex<Config>>, patch: Value) -> Result<Value, String> {
    let changed = lock(&config).set(patch)?;
    let settings = lock(&config).get();
    if !changed.is_empty() {
        // Nesta fase só existe a janela principal; o evento sai para todos os ouvintes
        // (inclusive o ouvinte do próprio app usado nos testes).
        let _ = app.emit(SETTINGS_CHANGED_EVENT, &settings);
        apply_changes(&app, &changed);
    }
    Ok(settings)
}

/// Dicionário do idioma da interface (`i18n:get`). As traduções da bandeja passam a usar o mesmo idioma.
#[tauri::command]
pub async fn i18n_get(config: State<'_, Mutex<Config>>, i18n: State<'_, Mutex<I18n>>) -> Result<Value, String> {
    let language = lock(&config).text("uiLanguage").to_string();
    let mut i18n = lock(&i18n);
    i18n.load(&language);
    Ok(i18n.dict().clone())
}

/// Evento com as configurações completas quando alguma chave muda.
const SETTINGS_CHANGED_EVENT: &str = "settings:changed";

/// Reage às chaves que mudaram, como o `config.on('changed')` de main.js
/// (aqui só o que já tem equivalente nesta fase).
fn apply_changes<R: Runtime>(app: &AppHandle<R>, changed: &[String]) {
    let (language, theme, window_mode) = {
        let config = settings(app);
        let changed_to = |key: &str| changed.iter().any(|k| k == key).then(|| config.text(key).to_string());
        (changed_to("uiLanguage"), changed_to("theme"), changed_to("windowMode"))
    };
    if let Some(language) = language {
        translations(app).load(&language);
        let _ = tray::refresh(app);
    }
    if let Some(theme) = theme {
        windows::set_theme(app, &theme);
    }
    if let Some(window_mode) = window_mode {
        windows::set_window_mode(app, &window_mode);
    }
}
