// Bootstrap do app: instância única, estado compartilhado, comandos IPC, janela e bandeira.
// Porte de `src/main/main.js` no que já existe nesta fase.

pub mod commands;
pub mod config;
pub mod i18n;
pub mod paths;
pub mod tray;
pub mod windows;

use std::sync::{Mutex, MutexGuard, PoisonError};

use tauri::{AppHandle, Manager, RunEvent, Runtime, WindowEvent};

// Os comandos também ficam acessíveis na raiz do crate (os testes os chamam por lá).
pub use commands::{i18n_get, settings_get, settings_set};

use crate::{config::Config, i18n::I18n};

/// Aberto pelo login do Windows: começa só na bandeira.
const HIDDEN_ARG: &str = "--hidden";

pub fn run() {
    // Nunca é o app_data_dir() do Tauri: a pasta de dados é a mesma do Electron (ver paths.rs).
    let data_dir = paths::data_dir().expect("o Windows não informou a pasta de dados do usuário");
    let config = Config::init(&data_dir);

    tauri::Builder::default()
        // Tem de ser o primeiro plugin: a segunda instância precisa ser reconhecida antes de
        // qualquer estado existir. Ela entrega os argumentos à primeira e sai; a primeira mostra a janela.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| windows::show_main(app)))
        .manage(Mutex::new(config))
        .invoke_handler(tauri::generate_handler![
            commands::settings_get,
            commands::settings_set,
            commands::i18n_get
        ])
        .setup(|app| {
            let language = settings(app.handle()).text("uiLanguage").to_string();
            let mut i18n = I18n::new(paths::locales_dir(app.path()));
            i18n.load(&language);
            app.manage(Mutex::new(i18n));

            tray::create(app.handle())?;
            // Aberto pelo login do Windows, já configurado: começa só na bandeja, e a janela
            // nasce na primeira vez que for aberta. Na primeira execução a janela aparece,
            // para o usuário fazer a configuração inicial.
            let start_hidden = std::env::args_os().any(|arg| arg == HIDDEN_ARG) && settings(app.handle()).is_truthy("onboarded");
            if !start_hidden {
                windows::show_main(app.handle());
            }
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => windows::on_close_requested(window.app_handle(), api),
            WindowEvent::ThemeChanged(_) => windows::theme_changed(window.app_handle()),
            _ => {}
        })
        .build(tauri::generate_context!())
        .expect("erro ao construir o app")
        .run(|app, event| {
            if let RunEvent::ExitRequested { api, code, .. } = event {
                // Fechar a última janela chega aqui sem código de saída. Com `closeToTray` ligado
                // o app continua na bandeja; "Sair" chama `app.exit(0)`, que tem código e passa.
                if code.is_none() && settings(app).is_truthy("closeToTray") {
                    api.prevent_exit();
                }
            }
        });
}

/// Configurações travadas para leitura ou escrita.
pub(crate) fn settings<R: Runtime>(app: &AppHandle<R>) -> MutexGuard<'_, Config> {
    lock(app.state::<Mutex<Config>>().inner())
}

/// Traduções travadas para leitura ou escrita.
pub(crate) fn translations<R: Runtime>(app: &AppHandle<R>) -> MutexGuard<'_, I18n> {
    lock(app.state::<Mutex<I18n>>().inner())
}

/// Trava um `Mutex` do estado compartilhado. Um pânico enquanto ele estava travado não corrompe
/// nada (há só dados simples dentro), então o envenenamento é ignorado em vez de derrubar o app.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
