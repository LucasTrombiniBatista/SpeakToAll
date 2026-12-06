//! A ligação do gerenciador de plugins com o app de verdade: a janela oculta `plugins`, os eventos
//! para a janela principal e o submenu da bandeja.
//!
//! A página dos plugins não escuta eventos do Tauri (a capability dela não libera `core:event`): o
//! Rust entrega as mensagens com `eval`, chamando `window.__pluginHost.receive(...)`. Assim, o código
//! de plugin não consegue assinar eventos como `settings:changed` (que carrega a chave da IA).

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use serde_json::{json, Value};
use tauri::{webview::NewWindowResponse, AppHandle, Emitter, Manager, Runtime, Url, WebviewUrl, WebviewWindowBuilder};

use super::{
    host::{Env, PluginHost, Timeouts},
    store::Store,
    CommandInfo,
};
use crate::{config::Config, lock, tray, windows};

pub const LABEL: &str = "plugins";
/// Evento para a janela principal: a lista de plugins mudou.
pub const CHANGED_EVENT: &str = "plugins:changed";
/// Evento para a janela principal: aviso de um plugin (`{pluginId, name, message}`).
pub const NOTICE_EVENT: &str = "plugins:notice";

/// A criação da janela é uma por vez: dois carregamentos juntos não podem recriar o mesmo rótulo.
static CREATE: Mutex<()> = Mutex::new(());

pub struct AppEnv<R: Runtime> {
    app: AppHandle<R>,
}

impl<R: Runtime> Env for AppEnv<R> {
    fn settings(&self) -> Value {
        crate::settings(&self.app).get()
    }

    fn set_enabled_plugins(&self, ids: Vec<String>) -> Result<(), String> {
        let config = self.app.state::<Mutex<Config>>();
        crate::commands::apply_patch(&self.app, &config, json!({ "enabledPlugins": ids })).map(|_| ())
    }

    fn ensure_page(&self) {
        let _guard = lock(&CREATE);
        if self.app.get_webview_window(LABEL).is_some() {
            return;
        }
        // Sem janela visível, sem barra de tarefas. Os mesmos argumentos do WebView2 das outras
        // janelas: o WebView2 recusa ambientes diferentes na mesma pasta de dados.
        let built = WebviewWindowBuilder::new(&self.app, LABEL, WebviewUrl::App("plugins/plugin-host.html".into()))
            .title("SpeakToAll plugins")
            .visible(false)
            .skip_taskbar(true)
            .focusable(false)
            .additional_browser_args(windows::BROWSER_ARGS)
            // Código de plugin não pode levar a janela (que tem acesso aos comandos de plugin) para outro
            // endereço nem abrir janelas novas.
            .on_navigation(allowed_navigation)
            .on_new_window(|_url, _features| NewWindowResponse::Deny)
            .build();
        if let Err(error) = built {
            eprintln!("[plugins] não foi possível criar a janela dos plugins: {error}");
        }
    }

    fn close_page(&self) {
        if let Some(window) = self.app.get_webview_window(LABEL) {
            let _ = window.destroy();
        }
    }

    fn send(&self, message: &Value) {
        let Some(window) = self.app.get_webview_window(LABEL) else { return };
        // JSON é JavaScript válido: o texto vai como literal, sem montar código com o conteúdo.
        let script = format!("window.__pluginHost && window.__pluginHost.receive({message});");
        if let Err(error) = window.eval(script) {
            eprintln!("[plugins] não foi possível falar com a janela dos plugins: {error}");
        }
    }

    fn notice(&self, notice: Value) {
        let _ = self.app.emit_to(windows::LABEL, NOTICE_EVENT, notice);
    }

    fn changed(&self, commands: Vec<CommandInfo>) {
        let _ = self.app.emit_to(windows::LABEL, CHANGED_EVENT, ());
        let commands = commands.into_iter().map(|c| tray::PluginCommand { plugin_id: c.plugin_id, id: c.id, name: c.name, plugin_name: c.plugin_name }).collect();
        if let Err(error) = tray::set_plugin_commands(&self.app, commands) {
            eprintln!("[plugins] não foi possível atualizar a bandeja: {error}");
        }
    }
}

/// A janela dos plugins só pode estar na própria página do host: nenhum outro endereço, nem do app.
fn allowed_navigation(url: &Url) -> bool {
    let app_origin = match url.scheme() {
        "http" | "https" => url.host_str() == Some("tauri.localhost"),
        "tauri" => url.host_str() == Some("localhost"),
        _ => false,
    };
    app_origin && url.path() == "/plugins/plugin-host.html"
}

/// Cria o gerenciador e a loja e os guarda no estado do app. Lê as pastas, mas só abre a janela
/// dos plugins quando há algo para carregar (`start`).
pub fn init<R: Runtime>(app: &AppHandle<R>, data_dir: &Path) {
    let env = Arc::new(AppEnv { app: app.clone() });
    let host = PluginHost::new(env, data_dir, &app.package_info().version.to_string(), Timeouts::default());
    host.scan();
    app.manage(Arc::new(Store::official(host.clone(), data_dir)));
    app.manage(host);
}

/// Carrega os plugins ativos em segundo plano (a janela só é criada se houver algum).
pub fn start<R: Runtime>(app: &AppHandle<R>) {
    if let Some(host) = app.try_state::<Arc<PluginHost>>().map(|host| host.inner().clone()) {
        tauri::async_runtime::spawn(async move { host.load_enabled().await });
    }
}

/// Diagnóstico só de desenvolvimento (`SPEAKTOALL_PLUGINS_SELFTEST=<id>`): instala o plugin pela loja
/// (`pluginCatalogUrl` e `STA_GITHUB_API` apontando para um servidor falso), ativa, processa um texto
/// de exemplo sem microfone, roda o comando dele e mostra o submenu da bandeja. Não existe no release.
#[cfg(debug_assertions)]
pub fn selftest<R: Runtime>(app: &AppHandle<R>) {
    let Some(ids) = std::env::var("SPEAKTOALL_PLUGINS_SELFTEST").ok().filter(|id| !id.is_empty()) else { return };
    // O primeiro id é o do plugin de exemplo (com o comando); os demais só são instalados e ativados.
    let mut ids = ids.split(',').map(str::to_string).collect::<Vec<_>>();
    let id = ids.remove(0);
    let (Some(host), Some(store)) = (app.try_state::<Arc<PluginHost>>().map(|h| h.inner().clone()), app.try_state::<Arc<Store>>().map(|s| s.inner().clone())) else { return };
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        // Espera a carga dos plugins que já estavam ativos.
        host.load_enabled().await;
        eprintln!("[selftest] catálogo: {:?}", store.fetch_catalog().await.map(|c| c["plugins"].as_array().map_or(0, Vec::len)));
        eprintln!("[selftest] instalar {id}: {:?}", store.install(&id).await.map(|m| m["version"].clone()));
        eprintln!("[selftest] ativar: {:?}", host.enable(&id).await.map(|list| list.len()));
        for extra in &ids {
            eprintln!("[selftest] instalar {extra}: {:?}", store.install(extra).await.map(|m| m["version"].clone()));
            eprintln!("[selftest] ativar {extra}: {:?}", host.enable(extra).await.map(|list| list.len()));
        }
        for text in ["olá mundo. isto é um teste", "outra frase sem pontuação"] {
            let started = std::time::Instant::now();
            let out = host.process_text(text.to_string(), json!({ "source": "dictation", "language": "pt" })).await;
            eprintln!("[selftest] processText({text:?}) -> {out:?} em {} ms", started.elapsed().as_millis());
        }
        for plugin in host.list() {
            eprintln!("[selftest] plugin {} loaded={} enabled={} error={} needsUpdate={} comandos={}", plugin["id"], plugin["loaded"], plugin["enabled"], plugin["error"], plugin["needsUpdate"], plugin["commands"]);
        }
        eprintln!("[selftest] bandeja: {:?}", tray::debug_menu_labels(&handle));
        // O mesmo caminho do clique no item da bandeja.
        eprintln!("[selftest] comando: {:?}", host.run_command(&id, "toggle-period").await);
        let out = host.process_text("depois do comando".to_string(), json!({ "source": "dictation", "language": "pt" })).await;
        eprintln!("[selftest] processText depois do comando -> {out:?}");
        eprintln!("[selftest] fim");
    });
}

/// Roda um comando de plugin sem bloquear quem chamou (clique na bandeja).
pub fn run_command_detached<R: Runtime>(app: &AppHandle<R>, plugin_id: String, command_id: String) {
    if let Some(host) = app.try_state::<Arc<PluginHost>>().map(|host| host.inner().clone()) {
        tauri::async_runtime::spawn(async move {
            // O erro já ficou registrado no plugin (aba Plugins).
            let _ = host.run_command(&plugin_id, &command_id).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(url: &str) -> bool {
        allowed_navigation(&Url::parse(url).unwrap())
    }

    #[test]
    fn so_a_pagina_do_host_e_permitida() {
        assert!(allowed("http://tauri.localhost/plugins/plugin-host.html"));
        assert!(allowed("tauri://localhost/plugins/plugin-host.html"));
        assert!(allowed("https://tauri.localhost/plugins/plugin-host.html"));
        for bad in [
            "http://tauri.localhost/main/index.html",
            "http://tauri.localhost/plugins/plugin-host.html/../../main/index.html",
            "https://exemplo.com/plugins/plugin-host.html",
            "http://tauri.localhost.evil.example/plugins/plugin-host.html",
            "file:///C:/plugin-host.html",
            "data:text/html,oi",
            "javascript:alert(1)",
            "about:blank",
        ] {
            assert!(!allowed(bad), "{bad}");
        }
    }
}
