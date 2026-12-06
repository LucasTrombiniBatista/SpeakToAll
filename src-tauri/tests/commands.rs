// Comandos IPC sobre o runtime de teste do Tauri (nenhuma janela de verdade é aberta).

use std::{fs, sync::{mpsc::{channel, Receiver, Sender}, Arc, Mutex}, time::Duration};

use serde_json::{Value, json};
use speaktoall_lib::{
    config::{Config, SETTINGS_FILE},
    i18n::I18n,
    i18n_get,
    jobs::{Jobs, TranscribeHandle, TranscribeRequest, TranscribeResult, Transcriber},
    notes::Notes,
    settings_get, settings_set,
};
use tauri::{
    Emitter, Listener, Manager,
    test::{MockRuntime, mock_builder, mock_context, noop_assets},
};

type App = tauri::App<MockRuntime>;
type Webview = tauri::WebviewWindow<MockRuntime>;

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

/* ---------- notas e transcrição ---------- */

/// App de teste com notas e a fila de transcrição, no mesmo arranjo do `lib.rs`.
struct NotesApp {
    fixture: Fixture,
    app: App,
    /// Avisa que a transcrição falsa começou (o id da nota).
    started: Receiver<String>,
    /// Libera a transcrição falsa que está presa.
    release: Sender<()>,
    notes: Arc<Notes>,
    jobs: Arc<Jobs>,
}

/// Transcrição falsa que fica presa até o teste mandar: permite conferir o WAV em disco antes
/// de o job terminar. Devolve sempre o mesmo resultado.
struct Gate {
    started: Sender<String>,
    gate: Mutex<Option<Receiver<()>>>,
}

impl Transcriber for Gate {
    fn transcribe(&self, request: TranscribeRequest) -> TranscribeHandle {
        let id = request.wav_path.file_stem().unwrap().to_string_lossy().into_owned();
        let _ = self.started.send(id);
        if let Some(receiver) = self.gate.lock().unwrap().take() {
            let _ = receiver.recv();
        }
        TranscribeHandle {
            result: Box::pin(async { Ok(TranscribeResult { segments: vec![], text: Some("ok".into()) }) }),
            cancel: None,
        }
    }
}

fn notes_app() -> NotesApp {
    let data = tempfile::tempdir().unwrap();
    let locales = tempfile::tempdir().unwrap();
    fs::write(locales.path().join("pt-BR.json"), r#"{"tray.open":"Abrir","tray.quit":"Sair"}"#).unwrap();

    let config = Config::init(data.path());
    let mut i18n = I18n::new(locales.path());
    i18n.load(config.text("uiLanguage"));
    let app = mock_builder()
        .manage(Mutex::new(config))
        .manage(Mutex::new(i18n))
        .invoke_handler(tauri::generate_handler![
            speaktoall_lib::commands::settings_get,
            speaktoall_lib::commands::settings_set,
            speaktoall_lib::commands::i18n_get,
            speaktoall_lib::commands::notes_list,
            speaktoall_lib::commands::notes_get,
            speaktoall_lib::commands::notes_update,
            speaktoall_lib::commands::notes_delete,
            speaktoall_lib::commands::notes_export,
            speaktoall_lib::commands::transcribe_start,
            speaktoall_lib::commands::meeting_done
        ])
        .build(mock_context(noop_assets()))
        .unwrap();

    // As notas avisam `notes:changed` pelo app, como no `lib.rs`.
    let notes = Arc::new(
        Notes::init(&data.path().join("notes"), Some(&data.path().join("audio"))).with_listener({
            let handle = app.handle().clone();
            Arc::new(move |_kind: &str, _id: &str| {
                let _ = handle.emit("notes:changed", ());
            })
        }),
    );
    let (started_tx, started) = channel();
    let (release, gate) = channel();
    let jobs = Arc::new(Jobs::new(
        notes.clone(),
        data.path().join("tmp"),
        data.path().join("audio"),
        Arc::new(Gate { started: started_tx, gate: Mutex::new(Some(gate)) }),
        {
            let handle = app.handle().clone();
            Arc::new(move |payload| {
                let _ = handle.emit("jobs:update", payload);
            })
        },
        Arc::new(|text, _| text),
    ));
    app.manage(notes.clone());
    app.manage(jobs.clone());

    let data_dir = data.path().to_path_buf();
    NotesApp {
        fixture: Fixture { _data: data, _locales: locales, data_dir },
        app,
        started,
        release,
        notes,
        jobs,
    }
}

fn main_webview(app: &App) -> Webview {
    tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::App("index.html".into())).build().unwrap()
}

fn headers(pairs: &[(&str, &str)]) -> tauri::http::HeaderMap {
    let mut map = tauri::http::HeaderMap::new();
    for (name, value) in pairs {
        map.insert(
            tauri::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            tauri::http::HeaderValue::from_str(value).unwrap(),
        );
    }
    map
}

/// Chama um comando pelo caminho real do IPC e devolve o valor ou o erro.
fn invoke(webview: &Webview, cmd: &str, body: tauri::ipc::InvokeBody, headers: tauri::http::HeaderMap) -> Result<Value, Value> {
    let response = tauri::test::get_ipc_response(
        webview,
        tauri::webview::InvokeRequest {
            cmd: cmd.into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body,
            headers,
            invoke_key: tauri::test::INVOKE_KEY.to_string(),
        },
    );
    match response {
        Ok(body) => Ok(body.deserialize::<Value>().unwrap()),
        Err(error) => Err(error),
    }
}

fn invoke_json(webview: &Webview, cmd: &str, body: Value) -> Result<Value, Value> {
    invoke(webview, cmd, tauri::ipc::InvokeBody::Json(body), tauri::http::HeaderMap::new())
}

/// Registra um ouvinte Rust e devolve onde os payloads ficam guardados.
fn listen(app: &App, event: &str) -> Arc<Mutex<Vec<Value>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    app.listen(event, {
        let events = events.clone();
        move |event| {
            let payload = serde_json::from_str(event.payload()).unwrap_or(Value::Null);
            events.lock().unwrap().push(payload)
        }
    });
    events
}

fn wait_job(jobs: &Jobs, id: &str, status: &str) -> Value {
    for _ in 0..300 {
        if let Some(job) = jobs.list().into_iter().find(|job| job["id"] == id) {
            if job["status"] == status {
                return job;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("o job {id} não chegou ao status {status}: {:?}", jobs.list());
}

#[test]
fn notas_crud_pelos_comandos_ipc() {
    let fixture = notes_app();
    let webview = main_webview(&fixture.app);
    let changed = listen(&fixture.app, "notes:changed");

    assert_eq!(invoke_json(&webview, "notes_list", json!({})).unwrap(), json!([]));
    assert_eq!(invoke_json(&webview, "notes_get", json!({ "id": "nada" })).unwrap(), Value::Null);
    assert_eq!(
        invoke_json(&webview, "notes_update", json!({ "id": "nada", "patch": { "title": "x" } })).unwrap(),
        Value::Null
    );
    assert_eq!(invoke_json(&webview, "notes_delete", json!({ "id": "nada" })).unwrap(), json!(false));
    // O id inexistente falha antes de abrir o diálogo de "Salvar como".
    let error = invoke_json(&webview, "notes_export", json!({ "id": "nada", "format": "txt" })).unwrap_err();
    assert_eq!(error.as_str().unwrap(), "note not found");

    let note = fixture
        .notes
        .create(json!({ "title": "Antes", "text": "oi", "segments": [{ "t0": 0, "t1": 1, "text": "oi" }] }))
        .unwrap();
    let id = note["id"].as_str().unwrap().to_string();

    let list = invoke_json(&webview, "notes_list", json!({})).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["title"], "Antes");
    assert!(list[0].get("segments").is_none());
    assert_eq!(invoke_json(&webview, "notes_get", json!({ "id": id })).unwrap(), note);

    let updated = invoke_json(&webview, "notes_update", json!({ "id": id, "patch": { "id": "outro", "title": "Depois" } })).unwrap();
    assert_eq!(updated["id"], id);
    assert_eq!(updated["title"], "Depois");
    assert!(invoke_json(&webview, "notes_update", json!({ "id": id, "patch": ["x"] })).is_err());

    // Arquivo que não é nota é ignorado pela listagem.
    fs::write(fixture.fixture.data_dir.join("notes").join("lixo.json"), "{").unwrap();
    assert_eq!(invoke_json(&webview, "notes_list", json!({})).unwrap().as_array().unwrap().len(), 1);

    assert_eq!(invoke_json(&webview, "notes_delete", json!({ "id": id })).unwrap(), json!(true));
    assert_eq!(invoke_json(&webview, "notes_delete", json!({ "id": id })).unwrap(), json!(false));
    assert_eq!(invoke_json(&webview, "notes_list", json!({})).unwrap(), json!([]));

    // O `delete` sempre avisa, mesmo quando a nota não existe (como o `delete` do JS):
    // 1 delete inexistente + 1 create + 1 update + 2 deletes da nota criada.
    assert_eq!(changed.lock().unwrap().len(), 5);
}

/// WAV mínimo: `RIFF`, tamanho, `WAVE` e bytes de enchimento até o tamanho pedido.
fn fake_wav(len: usize) -> Vec<u8> {
    let mut wav = b"RIFF    WAVE".to_vec();
    wav.extend((0..len - wav.len()).map(|byte| byte as u8));
    wav
}

#[test]
fn transcribe_start_recebe_o_wav_cru_e_cria_a_nota() {
    let fixture = notes_app();
    let webview = main_webview(&fixture.app);
    let jobs_events = listen(&fixture.app, "jobs:update");
    let notes_events = listen(&fixture.app, "notes:changed");

    let wav = fake_wav(256);
    // encodeURIComponent('Reunião 100% + teste'), como o bridge manda. Cobre %C3%A3, %20,
    // %25 e %2B (o `+` não pode virar espaço).
    let response = invoke(
        &webview,
        "transcribe_start",
        tauri::ipc::InvokeBody::Raw(wav.clone()),
        headers(&[("x-name", "Reuni%C3%A3o%20100%25%20%2B%20teste"), ("x-duration-ms", "1500.5")]),
    );
    let id = response.unwrap().as_str().unwrap().to_string();
    assert_eq!(fixture.started.recv_timeout(Duration::from_secs(2)).unwrap(), id);

    let note = fixture.notes.get(&id).unwrap();
    assert_eq!(note["title"], "Reunião 100% + teste");
    assert_eq!(note["durationMs"], 1500.5);
    assert_eq!(note["source"], "import");
    assert_eq!(note["language"], "pt");
    assert_eq!(note["audioFile"], Value::Null);
    // saveAudio desligado: o WAV vai para `tmp/` enquanto o job roda.
    let tmp_wav = fixture.fixture.data_dir.join("tmp").join(format!("{id}.wav"));
    assert_eq!(fs::read(&tmp_wav).unwrap(), wav);
    assert!(!fixture.fixture.data_dir.join("audio").join(format!("{id}.wav")).exists());

    fixture.release.send(()).unwrap();
    let job = wait_job(&fixture.jobs, &id, "done");
    assert_eq!(job["progress"], 100.0);
    assert_eq!(fixture.notes.get(&id).unwrap()["text"], "ok");
    assert!(!tmp_wav.exists());

    let events = jobs_events.lock().unwrap();
    assert!(events.iter().any(|event| event["status"] == "queued" && event["id"] == id));
    assert!(events.iter().any(|event| event["status"] == "running" && event["id"] == id));
    assert!(events.iter().any(|event| event["status"] == "done" && event["id"] == id));
    // A nota avisou criação e a gravação do resultado.
    assert!(notes_events.lock().unwrap().len() >= 2);
}

#[test]
fn meeting_done_guarda_o_audio_e_o_titulo() {
    let fixture = notes_app();
    let webview = main_webview(&fixture.app);

    let wav = fake_wav(100);
    let response = invoke(
        &webview,
        "meeting_done",
        tauri::ipc::InvokeBody::Raw(wav.clone()),
        headers(&[("x-title", "Daily%20de%20equipe"), ("x-duration-ms", "60000")]),
    );
    let id = response.unwrap().as_str().unwrap().to_string();
    assert_eq!(fixture.started.recv_timeout(Duration::from_secs(2)).unwrap(), id);

    let note = fixture.notes.get(&id).unwrap();
    assert_eq!(note["title"], "Daily de equipe");
    assert_eq!(note["source"], "meeting");
    assert_eq!(note["durationMs"], 60000);
    // Reunião sempre guarda o áudio.
    let audio = fixture.fixture.data_dir.join("audio").join(format!("{id}.wav"));
    assert_eq!(fs::read(&audio).unwrap(), wav);

    fixture.release.send(()).unwrap();
    wait_job(&fixture.jobs, &id, "done");
    let note = fixture.notes.get(&id).unwrap();
    assert_eq!(note["audioFile"], audio.to_string_lossy().as_ref());
    assert!(audio.exists());
}

#[test]
fn transcribe_start_rejeita_corpo_que_nao_e_binario() {
    let fixture = notes_app();
    let webview = main_webview(&fixture.app);
    let error = invoke_json(&webview, "transcribe_start", json!({ "name": "x" })).unwrap_err();
    assert!(error.as_str().unwrap().contains("corpo binário"), "erro: {error}");
    assert!(fixture.jobs.list().is_empty());
}

#[test]
fn upload_rejeita_wav_invalido_e_nao_cria_nota() {
    let fixture = notes_app();
    let webview = main_webview(&fixture.app);
    let mut not_riff = fake_wav(100);
    not_riff[0] = b'X';
    let mut not_wave = fake_wav(100);
    not_wave[8] = b'X';
    for (cmd, header, body, expected) in [
        ("transcribe_start", "x-name", fake_wav(100)[..43].to_vec(), "pequeno demais"),
        ("transcribe_start", "x-name", Vec::new(), "pequeno demais"),
        ("transcribe_start", "x-name", not_riff, "não é um WAV"),
        ("meeting_done", "x-title", not_wave, "não é um WAV"),
    ] {
        let error = invoke(&webview, cmd, tauri::ipc::InvokeBody::Raw(body), headers(&[(header, "x")])).unwrap_err();
        assert!(error.as_str().unwrap().contains(expected), "{cmd}: {error}");
    }
    assert!(fixture.jobs.list().is_empty());
    assert!(fixture.notes.list().unwrap().is_empty());
}

#[test]
fn idioma_vazio_e_duracao_invalida_nao_sujam_a_nota() {
    let fixture = notes_app();
    let webview = main_webview(&fixture.app);
    invoke_json(&webview, "settings_set", json!({ "patch": { "language": "" } })).unwrap();
    for duration in ["NaN", "-5", "inf", "abc"] {
        let id = invoke(
            &webview,
            "meeting_done",
            tauri::ipc::InvokeBody::Raw(fake_wav(64)),
            headers(&[("x-title", "t"), ("x-duration-ms", duration)]),
        )
        .unwrap();
        let note = fixture.notes.get(id.as_str().unwrap()).unwrap();
        assert!(note.get("language").is_none_or(|language| language.is_null()), "language: {note}");
        assert_eq!(note["durationMs"], 0, "duração {duration}");
    }
}
