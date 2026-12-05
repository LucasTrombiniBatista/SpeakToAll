// Comandos do motor (`engine_*`) sobre o runtime de teste do Tauri, com downloads de um servidor falso.

mod support;

use std::{
    io::Write,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{json, Value};
use speaktoall_lib::{
    config::Config,
    engine::{Engine, Paths, Sources},
    engine_cancel, engine_hardware, engine_install, engine_status,
};
use support::{serve, Reply};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::{Listener, Manager};

type App = tauri::App<MockRuntime>;

struct Fixture {
    _dir: tempfile::TempDir,
    app: App,
    paths: Paths,
}

fn fixture(sources: Sources) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path());
    let config = Config::init(dir.path());
    let engine = Engine::new(paths.clone(), sources, Some("small".into()), Arc::new(|_| {}), Arc::new(|_| {}));
    let app = mock_builder()
        .manage(Mutex::new(config))
        .manage(engine)
        .build(mock_context(noop_assets()))
        .unwrap();
    Fixture { _dir: dir, app, paths }
}

fn sources(base: &str) -> Sources {
    Sources { runtime_url: format!("{base}/runtime.zip"), runtime_zip: None, hugging_face: base.to_string() }
}

/// Zip cujo `python.exe` não é executável: a instalação passa, o `start` falha ao iniciar o processo.
fn broken_runtime() -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, content) in [("VERSION", &b"v1"[..]), ("python/python.exe", b"nao e um exe"), ("server.py", b"")] {
        writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn model_server(delay: Duration) -> support::Fake {
    let zip = broken_runtime();
    serve(move |path| match path {
        "/runtime.zip" => Reply::Body { body: zip.clone(), content_length: true, chunks: 2, pause: delay },
        "/api/models/Systran/faster-whisper-tiny" => Reply::json(r#"{"siblings":[{"rfilename":"config.json"},{"rfilename":"model.bin"}]}"#),
        p if p.starts_with("/Systran/faster-whisper-tiny/resolve/main/") => Reply::file(b"{}", true),
        _ => Reply::Status(404),
    })
}

#[test]
fn status_e_hardware() {
    let fixture = fixture(Sources::official());
    let status = tauri::async_runtime::block_on(engine_status(fixture.app.state())).unwrap();
    // O modelo das configurações já aparece antes de o motor subir.
    assert_eq!(status, json!({ "installed": false, "ready": false, "model": "small" }));
    let hardware = tauri::async_runtime::block_on(engine_hardware()).unwrap();
    for key in ["cpu", "ramGb", "gpu", "recommendedModel"] {
        assert!(hardware.get(key).is_some(), "falta {key}");
    }
    tauri::async_runtime::block_on(engine_cancel(fixture.app.state())).unwrap();
}

#[test]
fn instalar_grava_o_modelo_so_depois_de_baixar_e_so_entao_tenta_subir() {
    let fake = model_server(Duration::ZERO);
    let fixture = fixture(sources(&fake.url()));
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    fixture.app.listen("settings:changed", {
        let events = events.clone();
        move |event| events.lock().unwrap().push(serde_json::from_str(event.payload()).unwrap())
    });
    let result = tauri::async_runtime::block_on(engine_install(fixture.app.handle().clone(), fixture.app.state(), fixture.app.state(), "tiny".into()));
    // O runtime de teste não é executável: o motor não sobe, mas a instalação e a gravação do modelo aconteceram.
    let error = result.unwrap_err();
    assert!(error.contains("Motor encerrou") || error.contains("os error"), "{error}");
    assert!(fixture.paths.model_ok("tiny"));
    let settings = fixture.app.state::<Mutex<Config>>().lock().unwrap().get();
    assert_eq!(settings["model"], "tiny");
    assert_eq!(events.lock().unwrap().len(), 1);
    // A trava do comando foi solta: outra tentativa roda (e acha tudo pronto).
    let again = tauri::async_runtime::block_on(engine_install(fixture.app.handle().clone(), fixture.app.state(), fixture.app.state(), "tiny".into()));
    assert!(!again.unwrap_err().contains("já está em andamento"));
}

#[test]
fn segunda_instalacao_enquanto_uma_roda_e_recusada() {
    let fake = model_server(Duration::from_millis(400));
    let fixture = fixture(sources(&fake.url()));
    let handle = fixture.app.handle().clone();
    let first = {
        let handle = handle.clone();
        std::thread::spawn(move || tauri::async_runtime::block_on(engine_install(handle.clone(), handle.state(), handle.state(), "tiny".into())))
    };
    std::thread::sleep(Duration::from_millis(250));
    let second = tauri::async_runtime::block_on(engine_install(handle.clone(), handle.state(), handle.state(), "tiny".into()));
    assert_eq!(second.unwrap_err(), "Uma instalação já está em andamento");
    // Cancelar derruba a primeira com a mensagem de cancelamento.
    tauri::async_runtime::block_on(engine_cancel(handle.state())).unwrap();
    let first = first.join().unwrap();
    assert!(first.unwrap_err().contains("cancelada"));
}
