// Comandos IPC próprios do app. Um por canal de `docs/ipc.md` já migrado:
// `settings:get` vira `settings_get` e assim por diante.
//
// Ficam num módulo próprio, e não no raiz do crate, porque o `#[tauri::command]` exporta os
// macros auxiliares para o raiz e os reimporta no módulo atual: no raiz, os dois nomes colidem.

use std::sync::Mutex;

use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tauri_plugin_opener::OpenerExt;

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
    // `set` e `get` sob a mesma trava: outra chamada não pode entrar entre a gravação e a
    // leitura, senão a resposta poderia não ser o que acabou de ser salvo.
    let (changed, settings) = {
        let mut config = lock(&config);
        let changed = config.set(patch)?;
        let settings = config.get();
        (changed, settings)
    };
    if !changed.is_empty() {
        // Nesta fase só existe a janela principal; o evento sai para todos os ouvintes
        // (inclusive o ouvinte do próprio app usado nos testes).
        let _ = app.emit(SETTINGS_CHANGED_EVENT, &settings);
        apply_changes(&app, &changed);
    }
    Ok(settings)
}

/// Abre um link no navegador padrão (`open-external`). O renderer já filtra, mas o Rust
/// valida de novo: nada além de `http`/`https` chega ao `tauri-plugin-opener`.
#[tauri::command]
pub async fn open_external<R: Runtime>(app: AppHandle<R>, url: String) -> Result<(), String> {
    if !is_web_url(&url) {
        return Err("só links http:// ou https:// podem ser abertos".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(|error| error.to_string())
}

/// Minha janela principal. Os comandos de barra de título só existem para ela.
fn main_window<R: Runtime>(app: &AppHandle<R>) -> Result<tauri::WebviewWindow<R>, String> {
    app.get_webview_window(windows::LABEL).ok_or_else(|| "a janela principal não está aberta".into())
}

#[tauri::command]
pub fn window_minimize<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    main_window(&app)?.minimize().map_err(|error| error.to_string())
}

#[tauri::command]
pub fn window_toggle_maximize<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let window = main_window(&app)?;
    if window.is_maximized().map_err(|error| error.to_string())? {
        window.unmaximize().map_err(|error| error.to_string())
    } else {
        window.maximize().map_err(|error| error.to_string())
    }
}

/// Fechar pelo botão da barra de título segue a mesma regra do X: quem decide é o
/// `CloseRequested` em `windows.rs` (`closeToTray` ligado fica na bandeja; desligado, sai).
#[tauri::command]
pub fn window_close<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    main_window(&app)?.close().map_err(|error| error.to_string())
}

#[tauri::command]
pub fn window_toggle_fullscreen<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    windows::toggle_fullscreen(&app)
}

#[tauri::command]
pub fn window_is_fullscreen<R: Runtime>(app: AppHandle<R>) -> Result<bool, String> {
    main_window(&app)?.is_fullscreen().map_err(|error| error.to_string())
}

#[tauri::command]
pub fn window_is_maximized<R: Runtime>(app: AppHandle<R>) -> Result<bool, String> {
    main_window(&app)?.is_maximized().map_err(|error| error.to_string())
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
    if changed.iter().any(|key| key == "startWithWindows") {
        crate::sync_autostart(app);
    }
}

/// Só `http://` e `https://` (esquema sem diferenciar maiúsculas), como o regex do Electron.
fn is_web_url(url: &str) -> bool {
    let url = url.trim_start().to_ascii_lowercase();
    url.starts_with("http://") || url.starts_with("https://")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_abre_links_http_e_https() {
        assert!(is_web_url("http://exemplo.com"));
        assert!(is_web_url("https://exemplo.com/ção"));
        assert!(is_web_url("HTTPS://EXEMPLO.COM"));
        // O que o Electron recusava continua recusado aqui.
        assert!(!is_web_url("file:///C:/Windows"));
        assert!(!is_web_url("obsidian://open?vault=x"));
        assert!(!is_web_url("javascript:alert(1)"));
        assert!(!is_web_url("httpsx://exemplo.com"));
        assert!(!is_web_url(""));
    }
}
