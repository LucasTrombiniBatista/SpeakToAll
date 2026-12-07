// Bootstrap do app: instância única, estado compartilhado, comandos IPC, janela e bandeja.
// Porte de `src/main/main.js` no que já existe nesta fase.

pub mod ai;
pub mod autostart;
pub mod audio;
pub mod commands;
pub mod config;
pub mod dictation;
pub mod engine;
pub mod hotkeys;
pub mod injector;
pub mod i18n;
pub mod integrations;
pub mod jobs;
mod js;
pub mod notes;
pub mod overlay;
pub mod paths;
pub mod plugins;
pub mod text;
pub mod tray;
pub mod updater;
pub mod windows;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tauri::{AppHandle, Emitter, Manager, RunEvent, Runtime, WindowEvent};
use tauri_plugin_autostart::ManagerExt as AutostartExt;

// Os comandos também ficam acessíveis na raiz do crate (os testes os chamam por lá).
pub use audio::commands::{
    meeting_cancel, meeting_start, meeting_status, meeting_stop, mic_list, mic_test_start, mic_test_stop, transcribe_import,
    transcribe_pick_files,
};
pub use dictation::commands::{hotkey_cancel_capture, hotkey_capture, overlay_hide, overlay_preview};
pub use commands::{
    ai_chat, ai_models, ai_summarize, engine_cancel, engine_hardware, engine_install, engine_status, i18n_get, meeting_done, notes_delete, notes_export, notes_get, notes_list, notes_update,
    obsidian_open, obsidian_pick_vault, obsidian_status, obsidian_suggest, obsidian_write, settings_get, settings_set,
    transcribe_start,
};

use crate::{
    ai::Ai,
    audio::AudioService,
    config::Config,
    dictation::{host::AppHost, Dictation},
    engine::{server::EngineTranscriber, Engine, Paths as EnginePaths, Sources},
    hotkeys::{machine::Event as HotkeyEvent, service::HotkeyService},
    i18n::I18n,
    jobs::Jobs,
    notes::Notes,
};

/// Aberto pelo login do Windows: começa só na bandeja.
const HIDDEN_ARG: &str = "--hidden";

pub fn run() {
    // Nunca é o app_data_dir() do Tauri: a pasta de dados é a mesma do Electron (ver paths.rs).
    let data_dir = paths::data_dir().expect("o Windows não informou a pasta de dados do usuário");
    let config = Config::init(&data_dir);

    tauri::Builder::default()
        // Tem de ser o primeiro plugin: a segunda instância precisa ser reconhecida antes de
        // qualquer estado existir. Ela entrega os argumentos à primeira e sai; a primeira mostra a janela.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| windows::show_main(app)))
        // Argumento do login: o app abre escondido na bandeja e só mostra a janela quando chamado.
        .plugin(tauri_plugin_autostart::Builder::new().args([HIDDEN_ARG]).build())
        // Links externos (`open-external`) passam pelo navegador padrão do sistema.
        .plugin(tauri_plugin_opener::init())
        // Atualização pelo `latest.json` do GitHub Releases (endpoint e chave pública no tauri.conf.json).
        // As funções JS do plugin não são liberadas a nenhuma janela: tudo passa por `updater.rs`.
        .plugin(tauri_plugin_updater::Builder::new().build())
        // Colar pelo menu do botão direito: o WebView2 bloqueia `execCommand('paste')` e a API
        // `navigator.clipboard` pede permissão ao usuário. O plugin lê o texto pelo Rust.
        .plugin(tauri_plugin_clipboard_manager::init())
        // Diálogo nativo de "Salvar como" da exportação de notas (chamado do Rust, não do JS).
        .plugin(tauri_plugin_dialog::init())
        .manage(Mutex::new(config))
        .invoke_handler(tauri::generate_handler![
            commands::settings_get,
            commands::settings_set,
            commands::i18n_get,
            commands::open_external,
            commands::window_minimize,
            commands::window_toggle_maximize,
            commands::window_close,
            commands::window_toggle_fullscreen,
            commands::window_is_fullscreen,
            commands::window_is_maximized,
            commands::notes_list,
            commands::notes_get,
            commands::notes_update,
            commands::notes_delete,
            commands::notes_export,
            commands::transcribe_start,
            commands::meeting_done,
            commands::ai_summarize,
            commands::ai_chat,
            commands::ai_models,
            commands::obsidian_pick_vault,
            commands::obsidian_status,
            commands::obsidian_suggest,
            commands::obsidian_write,
            commands::obsidian_open,
            updater::update_status,
            updater::update_check,
            updater::update_download,
            updater::update_install,
            commands::engine_status,
            commands::engine_hardware,
            commands::engine_install,
            commands::engine_cancel,
            audio::commands::mic_list,
            audio::commands::mic_test_start,
            audio::commands::mic_test_stop,
            audio::commands::meeting_start,
            audio::commands::meeting_status,
            audio::commands::meeting_stop,
            audio::commands::meeting_cancel,
            audio::commands::transcribe_pick_files,
            audio::commands::transcribe_import,
            dictation::commands::hotkey_capture,
            dictation::commands::hotkey_cancel_capture,
            dictation::commands::overlay_preview,
            dictation::commands::overlay_hide,
            plugins::commands::plugins_list,
            plugins::commands::plugins_enable,
            plugins::commands::plugins_disable,
            plugins::commands::plugins_reload,
            plugins::commands::plugins_run_command,
            plugins::commands::plugins_open_folder,
            plugins::commands::store_catalog,
            plugins::commands::store_install,
            plugins::commands::store_uninstall,
            plugins::commands::store_updates,
            plugins::commands::store_update,
            plugins::commands::plugin_host_ready,
            plugins::commands::plugin_host_reply,
            plugins::commands::plugin_host_state,
            plugins::commands::plugin_host_fail,
            plugins::commands::plugin_notify,
            plugins::commands::plugin_settings_get,
            plugins::commands::plugin_data_load,
            plugins::commands::plugin_data_save,
            plugins::commands::plugin_notes_list,
            plugins::commands::plugin_notes_get,
            plugins::commands::plugin_notes_create,
            plugins::commands::plugin_notes_update
        ])
        .setup(move |app| {
            let language = settings(app.handle()).text("uiLanguage").to_string();
            let mut i18n = I18n::new(paths::locales_dir(app.path()));
            i18n.load(&language);
            app.manage(Mutex::new(i18n));

            // Notas e fila de transcrição usam as pastas do Electron dentro da pasta de dados:
            // `notes/`, `audio/` e `tmp/` (D6). As notas são as mesmas dos dois apps.
            let notes = Arc::new(
                Notes::init(&data_dir.join("notes"), Some(&data_dir.join("audio"))).with_listener({
                    let handle = app.handle().clone();
                    Arc::new(move |kind, id| {
                        let _ = handle.emit("notes:changed", ());
                        // Os plugins assinam `note:created` (a nota completa).
                        if kind == "create" {
                            notify_plugins_of_note(&handle, id);
                        }
                    })
                }),
            );
            // Motor de reconhecimento: instalação, servidor do ditado e transcrição de arquivos.
            let engine = {
                let mut engine_paths = EnginePaths::new(&data_dir);
                engine_paths.server_override = paths::server_script(app.path());
                let (status, progress) = (app.handle().clone(), app.handle().clone());
                Engine::new(
                    engine_paths,
                    Sources::official(),
                    Some(settings(app.handle()).text("model").to_string()),
                    Arc::new(move |payload| {
                        let _ = status.emit("engine:status", payload);
                    }),
                    Arc::new(move |payload| {
                        let _ = progress.emit("engine:progress", payload);
                    }),
                )
            };
            let jobs = Arc::new(Jobs::new(
                notes.clone(),
                data_dir.join("tmp"),
                data_dir.join("audio"),
                Arc::new(EngineTranscriber::new(engine.clone(), {
                    let handle = app.handle().clone();
                    Arc::new(move || settings(&handle).get())
                })),
                {
                    let handle = app.handle().clone();
                    Arc::new(move |payload| {
                        let _ = handle.emit("jobs:update", payload);
                    })
                },
                // Os plugins veem o texto final de importações e reuniões, como no Electron. A fila roda
                // numa thread própria, então esperar o gerenciador aqui não prende o runtime.
                {
                    let handle = app.handle().clone();
                    Arc::new(move |text, context| match handle.try_state::<Arc<plugins::host::PluginHost>>() {
                        Some(plugins) => tauri::async_runtime::block_on(plugins.process_text(text, context)),
                        None => text,
                    })
                },
            ));
            // Captura de áudio em Rust: os dispositivos só são abertos quando uma gravação começa.
            app.manage(Arc::new(AudioService::system(data_dir.join("tmp"))));
            // Arquivos soltos na janela: só esses caminhos podem ser importados pelo renderer.
            let allowlist = Arc::new(audio::import::ImportAllowlist::default());
            audio::import::listen_drops(app.handle(), allowlist.clone());
            app.manage(allowlist);
            app.manage(notes);
            app.manage(jobs);
            app.manage(engine);
            app.manage(Arc::new(Ai::new()));

            // Sobe o motor em segundo plano se já estiver instalado; o app abre sem esperar o modelo carregar.
            commands::start_engine(app.handle());

            // Ditado (Fase 5): o atalho global liga a máquina do ditado, que usa o áudio, o motor, o
            // injetor, o overlay e as notas. O hook só é instalado aqui, nunca nos testes.
            let dictation = Dictation::new(Arc::new(AppHost::new(app.handle().clone(), data_dir.join("audio"))));
            let hotkeys = HotkeyService::new({
                let dictation = dictation.clone();
                Arc::new(move |event| match event {
                    HotkeyEvent::Start => dictation.start(),
                    HotkeyEvent::Stop => dictation.stop(),
                    HotkeyEvent::Lock => dictation.lock(),
                    HotkeyEvent::Cancel => dictation.cancel(),
                })
            });
            let current = settings(app.handle()).get();
            hotkeys.configure(&current);
            app.manage(dictation);
            app.manage(hotkeys.clone());
            overlay::create(app.handle())?;
            if let Err(error) = hotkeys.start() {
                eprintln!("[atalho] não foi possível instalar o atalho global: {error}");
            }

            // Atualizador (Fase 7): só no app instalado; a checagem silenciosa segue o `autoCheckUpdates`.
            let update_service = updater::UpdateService::new(app.handle().clone(), updater::supported(), updater::endpoint_override());
            update_service.schedule(settings(app.handle()).is_truthy("autoCheckUpdates"));
            app.manage(update_service);

            // Plugins (Fase 6): lê a pasta agora; a janela oculta só nasce se houver plugin ativo.
            plugins::app::init(app.handle(), &data_dir);
            tray::create(app.handle())?;
            // Mantém o registro do Windows igual ao `startWithWindows` salvo (só no app empacotado).
            sync_autostart(app.handle());
            // Aberto pelo login do Windows, já configurado: começa só na bandeja, e a janela
            // nasce na primeira vez que for aberta. Na primeira execução a janela aparece,
            // para o usuário fazer a configuração inicial.
            let start_hidden = std::env::args_os().any(|arg| arg == HIDDEN_ARG) && settings(app.handle()).is_truthy("onboarded");
            if !start_hidden {
                windows::show_main(app.handle());
            }
            plugins::app::start(app.handle());
            #[cfg(debug_assertions)]
            plugins::app::selftest(app.handle());
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => windows::on_close_requested(window.app_handle(), api),
            WindowEvent::ThemeChanged(_) => windows::theme_changed(window.app_handle()),
            // Não existe evento próprio de tela cheia: o `Resized` serve para os dois sentidos.
            WindowEvent::Resized(_) => {
                if let Some(window) = window.app_handle().get_webview_window(window.label()) {
                    windows::sync_fullscreen(&window);
                }
            }
            _ => {}
        })
        .build(tauri::generate_context!())
        .expect("erro ao construir o app")
        .run(|app, event| {
            // Ao sair: cancela a transcrição em andamento, apaga os WAVs temporários que sobraram e para o motor.
            if let RunEvent::Exit = event {
                // Reunião em andamento: guarda o que foi gravado (vira nota) antes de soltar os dispositivos.
                audio::commands::save_meeting_on_exit(app);
                if let Some(hotkeys) = app.try_state::<Arc<HotkeyService>>() {
                    hotkeys.stop();
                }
                // Solta o microfone e o som do sistema antes de qualquer outra coisa.
                if let Some(audio) = app.try_state::<Arc<AudioService>>() {
                    audio.shutdown();
                }
                if let Some(jobs) = app.try_state::<Arc<Jobs>>() {
                    jobs.shutdown();
                }
                if let Some(updates) = app.try_state::<Arc<updater::UpdateService<tauri::Wry>>>() {
                    updates.stop();
                }
                // Mata o servidor do motor e as transcrições de arquivo: nenhum python.exe fica para trás.
                if let Some(engine) = app.try_state::<Arc<Engine>>() {
                    engine.shutdown();
                }
                return;
            }
            if let RunEvent::ExitRequested { api, code, .. } = event {
                // Fechar a última janela chega aqui sem código de saída. Com `closeToTray` ligado
                // o app continua na bandeja; "Sair" chama `app.exit(0)`, que tem código e passa.
                if code.is_none() && settings(app).is_truthy("closeToTray") {
                    api.prevent_exit();
                }
            }
        });
}

/// Avisa os plugins de uma nota nova, sem travar quem a criou (a nota é lida do disco).
fn notify_plugins_of_note<R: Runtime>(app: &AppHandle<R>, id: &str) {
    let (Some(host), Some(notes)) = (app.try_state::<Arc<plugins::host::PluginHost>>(), app.try_state::<Arc<Notes>>()) else { return };
    let (host, notes, id) = (host.inner().clone(), notes.inner().clone(), id.to_string());
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(note) = notes.get(&id) {
            host.dispatch("note:created", note);
        }
    });
}

/// Sincroniza o início automático com o Windows. Só no app empacotado: em `cargo run` (debug)
/// não mexe no registro da máquina de desenvolvimento.
pub(crate) fn sync_autostart<R: Runtime>(app: &AppHandle<R>) {
    if cfg!(debug_assertions) {
        return;
    }
    let enabled = settings(app).is_truthy("startWithWindows");
    // A entrada do Electron (outro nome e caminho) sai antes: nunca ficam duas, nem uma apontando para um app removido.
    if let Ok(exe) = std::env::current_exe() {
        let removed = autostart::remove_legacy(autostart::RUN_KEY, &app.package_info().name, &exe, &app.config().identifier);
        if !removed.is_empty() {
            eprintln!("[autostart] entrada antiga removida: {}", removed.join(", "));
        }
    }
    let manager = app.autolaunch();
    let result = if enabled { manager.enable() } else { manager.disable() };
    if let Err(error) = result {
        eprintln!("[autostart] não foi possível {} o início com o Windows: {error}", if enabled { "ativar" } else { "desativar" });
    }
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
