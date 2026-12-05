// Comandos IPC sobre o runtime de teste do Tauri (nenhuma janela de verdade é aberta).

use std::{fs, sync::{Arc, Mutex}};

use serde_json::{Value, json};
use speaktoall_lib::{config::{Config, SETTINGS_FILE}, i18n::I18n, i18n_get, settings_get, settings_set};
use tauri::{Listener, Manager, test::{MockRuntime, mock_builder, mock_context, noop_assets}};

type App = tauri::App<MockRuntime>;

/// Pastas temporárias que precisam existir enquanto o app de teste viver.
struct Fixture {
    _data: tempfile::TempDir,
    _locales: tempfile::TempDir,
    data_dir: std::path::PathBuf,
}

/// App de teste com as configurações inicializadas sobre o arquivo inicial pedido.
fn test_app(saved: Option<&str>) -> (Fixture, App) {
    let data = tempfile::tempdir().unwrap();
    if let Some(text) = saved {
        fs::write(data.path().join(SETTINGS_FILE), text).unwrap();
    }
    let locales = tempfile::tempdir().unwrap();
    fs::write(locales.path().join("en.json"), r#"{"tray.open":"Open SpeakToAll","tray.quit":"Quit"}"#).unwrap();
    fs::write(locales.path().join("pt-BR.json"), r#"{"tray.open":"Abrir SpeakToAll","tray.quit":"Sair"}"#).unwrap();

    let config = Config::init(data.path());
    let mut i18n = I18n::new(locales.path());
    i18n.load(config.text("uiLanguage"));
    let app = mock_builder()
        .manage(Mutex::new(config))
        .manage(Mutex::new(i18n))
        .invoke_handler(tauri::generate_handler![
            speaktoall_lib::commands::settings_get,
            speaktoall_lib::commands::settings_set,
            speaktoall_lib::commands::i18n_get
        ])
        .build(mock_context(noop_assets()))
        .unwrap();
    let data_dir = data.path().to_path_buf();
    (Fixture { _data: data, _locales: locales, data_dir }, app)
}

/// Registra um ouvinte Rust para `settings:changed` e devolve onde os payloads ficam guardados.
fn listen_settings_changed(app: &App) -> Arc<Mutex<Vec<Value>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    app.listen("settings:changed", {
        let events = events.clone();
        move |event| events.lock().unwrap().push(serde_json::from_str(event.payload()).unwrap())
    });
    events
}

fn saved_settings(fixture: &Fixture) -> Value {
    serde_json::from_str(&fs::read_to_string(fixture.data_dir.join(SETTINGS_FILE)).unwrap()).unwrap()
}

#[test]
fn settings_get_devolve_as_configuracoes_atuais() {
    let (_fixture, app) = test_app(Some(r#"{"theme":"dark","chaveDesconhecida":1}"#));
    let settings = tauri::async_runtime::block_on(settings_get(app.state())).unwrap();
    assert_eq!(settings["theme"], "dark");
    assert_eq!(settings["chaveDesconhecida"], 1);
    assert_eq!(settings["model"], "small");
}

#[test]
fn settings_set_grava_e_devolve_as_configuracoes_atualizadas() {
    let (fixture, app) = test_app(None);
    let settings = tauri::async_runtime::block_on(settings_set(app.handle().clone(), app.state(), json!({ "theme": "dark", "onboarded": true }))).unwrap();
    assert_eq!(settings["theme"], "dark");
    assert_eq!(settings["onboarded"], true);
    // O arquivo gravado é o mesmo que foi devolvido.
    assert_eq!(saved_settings(&fixture), settings);
}

#[test]
fn settings_set_emite_settings_changed_com_as_configuracoes_completas() {
    let (_fixture, app) = test_app(Some(r#"{"theme":"dark"}"#));
    let events = listen_settings_changed(&app);
    tauri::async_runtime::block_on(settings_set(app.handle().clone(), app.state(), json!({ "theme": "light" }))).unwrap();
    let events = events.lock().unwrap();
    // Um evento por chamada que muda algo, sempre com as configurações completas.
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["theme"], "light");
    assert_eq!(events[0]["model"], "small");
}

#[test]
fn settings_set_sem_mudanca_nao_emite() {
    let (fixture, app) = test_app(Some(r#"{"theme":"dark"}"#));
    let events = listen_settings_changed(&app);
    tauri::async_runtime::block_on(settings_set(app.handle().clone(), app.state(), json!({ "theme": "dark" }))).unwrap();
    assert!(events.lock().unwrap().is_empty());
    // O arquivo continua sendo regravado, como no Electron.
    assert_eq!(saved_settings(&fixture)["theme"], "dark");
}

#[test]
fn settings_set_com_patch_invalido_devolve_erro_e_nao_emite() {
    let (_fixture, app) = test_app(None);
    let events = listen_settings_changed(&app);
    for patch in [json!("dark"), json!(["theme"])] {
        assert!(tauri::async_runtime::block_on(settings_set(app.handle().clone(), app.state(), patch.clone())).is_err(), "patch: {patch}");
    }
    assert!(events.lock().unwrap().is_empty());
}

#[test]
fn i18n_get_devolve_o_dicionario_do_idioma_da_interface() {
    let (_fixture, app) = test_app(None);
    let dict = tauri::async_runtime::block_on(i18n_get(app.state(), app.state())).unwrap();
    assert_eq!(dict["tray.open"], "Abrir SpeakToAll");

    // Trocar o idioma da interface troca o dicionário da próxima chamada.
    tauri::async_runtime::block_on(settings_set(app.handle().clone(), app.state(), json!({ "uiLanguage": "en" }))).unwrap();
    let dict = tauri::async_runtime::block_on(i18n_get(app.state(), app.state())).unwrap();
    assert_eq!(dict["tray.open"], "Open SpeakToAll");
}

#[test]
fn comandos_atendem_chamadas_ipc_reais() {
    let (_fixture, app) = test_app(None);
    let webview = tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::App("index.html".into())).build().unwrap();
    let invoke = |cmd: &str, body: Value| {
        let response = tauri::test::get_ipc_response(
            &webview,
            tauri::webview::InvokeRequest {
                cmd: cmd.into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: "http://tauri.localhost".parse().unwrap(),
                body: tauri::ipc::InvokeBody::Json(body),
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.to_string(),
            },
        )
        .unwrap();
        response.deserialize::<Value>().unwrap()
    };

    let settings = invoke("settings_set", json!({ "patch": { "theme": "light" } }));
    assert_eq!(settings["theme"], "light");
    assert_eq!(invoke("settings_get", json!({})), settings);
    assert_eq!(invoke("i18n_get", json!({}))["tray.quit"], "Sair");
}
