// Comandos de áudio (`mic_*`, `dictation_*`, `meeting_*`, `transcribe_import`) pelo caminho real do IPC,
// sobre o runtime de teste do Tauri. Nenhum dispositivo de áudio de verdade é aberto: a captura vem de
// `Synthetic` (seno gerado em tempo real) e a transcrição é falsa.

use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{json, Value};
use speaktoall_lib::{
    audio::{
        capture::{Backend, Synthetic},
        import::{listen_drops, ImportAllowlist},
        AudioService,
    },
    config::{Config, SETTINGS_FILE},
    jobs::{Jobs, TranscribeHandle, TranscribeRequest, TranscribeResult, Transcriber},
    notes::Notes,
};
use tauri::{
    test::{mock_builder, mock_context, noop_assets, MockRuntime},
    Emitter, Listener, Manager,
};

type App = tauri::App<MockRuntime>;
type Webview = tauri::WebviewWindow<MockRuntime>;

/// Transcrição falsa que devolve um texto fixo na hora.
struct Instant;

impl Transcriber for Instant {
    fn transcribe(&self, _request: TranscribeRequest) -> TranscribeHandle {
        TranscribeHandle { result: Box::pin(async { Ok(TranscribeResult { segments: vec![], text: Some("texto transcrito".into()) }) }), cancel: None }
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    app: App,
    webview: Webview,
    backend: Arc<Synthetic>,
    notes: Arc<Notes>,
    jobs: Arc<Jobs>,
}

fn fixture(saved: Option<&str>, backend: Synthetic) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    if let Some(text) = saved {
        fs::write(dir.path().join(SETTINGS_FILE), text).unwrap();
    }
    let backend = Arc::new(backend);
    let app = mock_builder()
        .manage(Mutex::new(Config::init(dir.path())))
        .invoke_handler(tauri::generate_handler![
            speaktoall_lib::audio::commands::mic_list,
            speaktoall_lib::audio::commands::mic_test_start,
            speaktoall_lib::audio::commands::mic_test_stop,
            speaktoall_lib::audio::commands::dictation_start,
            speaktoall_lib::audio::commands::dictation_stop,
            speaktoall_lib::audio::commands::dictation_cancel,
            speaktoall_lib::audio::commands::meeting_start,
            speaktoall_lib::audio::commands::meeting_status,
            speaktoall_lib::audio::commands::meeting_stop,
            speaktoall_lib::audio::commands::meeting_cancel,
            speaktoall_lib::audio::commands::transcribe_import
        ])
        .build(mock_context(noop_assets()))
        .unwrap();
    let notes = Arc::new(Notes::init(&dir.path().join("notes"), Some(&dir.path().join("audio"))));
    let jobs = Arc::new(Jobs::new(notes.clone(), dir.path().join("tmp"), dir.path().join("audio"), Arc::new(Instant), Arc::new(|_| {}), Arc::new(|text, _| text)));
    app.manage(Arc::new(AudioService::new(backend.clone() as Arc<dyn Backend>, dir.path().join("tmp"))));
    let allowlist = Arc::new(ImportAllowlist::default());
    listen_drops(app.handle(), allowlist.clone());
    app.manage(allowlist);
    app.manage(notes.clone());
    app.manage(jobs.clone());
    let webview = tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::App("index.html".into())).build().unwrap();
    Fixture { dir, app, webview, backend, notes, jobs }
}

fn invoke(fixture: &Fixture, cmd: &str, body: Value) -> Result<Value, Value> {
    let response = tauri::test::get_ipc_response(
        &fixture.webview,
        tauri::webview::InvokeRequest {
            cmd: cmd.into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.to_string(),
        },
    );
    match response {
        Ok(body) => Ok(body.deserialize::<Value>().unwrap()),
        Err(error) => Err(error),
    }
}

fn listen(app: &App, event: &str) -> Arc<Mutex<Vec<Value>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    app.listen(event, {
        let events = events.clone();
        move |event| events.lock().unwrap().push(serde_json::from_str(event.payload()).unwrap_or(Value::Null))
    });
    events
}

fn saved_settings(fixture: &Fixture) -> Value {
    serde_json::from_str(&fs::read_to_string(fixture.dir.path().join(SETTINGS_FILE)).unwrap()).unwrap()
}

fn wait_done(jobs: &Jobs, id: &str) -> Value {
    for _ in 0..300 {
        if let Some(job) = jobs.list().into_iter().find(|job| job["id"] == id) {
            if job["status"] == "done" || job["status"] == "error" {
                return job;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("o job {id} não terminou: {:?}", jobs.list());
}

fn write_wav(path: &Path, rate: u32, secs: f32) {
    let spec = hound::WavSpec { channels: 1, sample_rate: rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..(rate as f32 * secs) as usize {
        writer.write_sample(((2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin() * 12000.0) as i16).unwrap();
    }
    writer.finalize().unwrap();
}

#[test]
fn mic_list_devolve_os_microfones_e_o_selecionado() {
    let fixture = fixture(None, Synthetic::default());
    let result = invoke(&fixture, "mic_list", json!({})).unwrap();
    assert_eq!(result["selected"], "default");
    let devices = result["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[0], json!({ "id": "wasapi:mic-1", "name": "Microfone de teste", "default": true }));
    assert_eq!(devices[1]["default"], false);
    assert_eq!(fixture.backend.open_count(), 0, "listar não abre dispositivo");
}

#[test]
fn mic_list_migra_o_device_id_antigo_do_chromium() {
    let hash = "5f1c0b0d7e8a9b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4";
    let fixture = fixture(Some(&format!(r#"{{"micDevice":"{hash}"}}"#)), Synthetic::default());
    let changed = listen(&fixture.app, "settings:changed");
    let result = invoke(&fixture, "mic_list", json!({})).unwrap();
    // O hash do Chromium não tem tradução: volta para o padrão, grava e avisa a interface.
    assert_eq!(result["selected"], "default");
    assert_eq!(saved_settings(&fixture)["micDevice"], "default");
    assert_eq!(changed.lock().unwrap().len(), 1);
}

#[test]
fn mic_list_migra_pelo_nome_do_dispositivo() {
    let fixture = fixture(Some(r#"{"micDevice":"Padrão - Headset USB (Teste)"}"#), Synthetic::default());
    let result = invoke(&fixture, "mic_list", json!({})).unwrap();
    assert_eq!(result["selected"], "wasapi:mic-2");
    assert_eq!(saved_settings(&fixture)["micDevice"], "wasapi:mic-2");
    // Já migrado: a segunda chamada não grava de novo.
    let changed = listen(&fixture.app, "settings:changed");
    invoke(&fixture, "mic_list", json!({})).unwrap();
    assert!(changed.lock().unwrap().is_empty());
}

#[test]
fn teste_de_mic_emite_niveis_e_fecha_o_dispositivo() {
    let fixture = fixture(None, Synthetic::default());
    let levels = listen(&fixture.app, "audio:level");
    let started = invoke(&fixture, "mic_test_start", json!({ "device": null })).unwrap();
    assert_eq!(started, json!({ "device": "Microfone de teste", "fellBack": false }));
    std::thread::sleep(Duration::from_millis(900));
    invoke(&fixture, "mic_test_stop", json!({})).unwrap();
    assert_eq!(fixture.backend.open_count(), 0);
    let levels = levels.lock().unwrap();
    assert!(!levels.is_empty());
    assert!(levels.iter().all(|event| event["source"] == "test" && (event["level"].as_f64().unwrap() - 0.212).abs() < 0.03), "{levels:?}");
    // O teste usa o dispositivo do seletor quando a interface o informa.
    drop(levels);
    invoke(&fixture, "mic_test_start", json!({ "device": "wasapi:mic-2" })).unwrap();
    invoke(&fixture, "mic_test_stop", json!({})).unwrap();
    assert_eq!(fixture.backend.opened.lock().unwrap().last().unwrap().1.as_deref(), Some("wasapi:mic-2"));
}

#[test]
fn ditado_entrega_o_wav_por_caminho_normalizado() {
    let fixture = fixture(Some(r#"{"micDevice":"wasapi:mic-2"}"#), Synthetic::default());
    let levels = listen(&fixture.app, "audio:level");
    invoke(&fixture, "dictation_start", json!({})).unwrap();
    // Usa o `micDevice` salvo.
    assert_eq!(fixture.backend.opened.lock().unwrap()[0].1.as_deref(), Some("wasapi:mic-2"));
    std::thread::sleep(Duration::from_millis(1300));
    let result = invoke(&fixture, "dictation_stop", json!({})).unwrap();
    assert_eq!(fixture.backend.open_count(), 0);
    assert_eq!(result["micSilent"], false);
    let wav = result["wav"].as_str().expect("caminho do WAV");
    let duration = result["durationMs"].as_f64().unwrap();
    assert!((900.0..1800.0).contains(&duration), "{duration} ms");
    let mut reader = hound::WavReader::open(wav).unwrap();
    assert_eq!((reader.spec().channels, reader.spec().sample_rate, reader.spec().bits_per_sample), (1, 16000, 16));
    let samples: Vec<f32> = reader.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect();
    // Normalizado para -20 dBFS (RMS 0,1).
    let mid = &samples[samples.len() / 4..samples.len() * 3 / 4];
    let rms = (mid.iter().map(|s| s * s).sum::<f32>() / mid.len() as f32).sqrt();
    assert!((rms - 0.1).abs() < 0.02, "{rms}");
    assert!(levels.lock().unwrap().iter().any(|event| event["source"] == "dictation"));
    // Parar de novo (sem gravação) devolve um clipe vazio, em vez de erro.
    let again = invoke(&fixture, "dictation_stop", json!({})).unwrap();
    assert_eq!(again, json!({ "wav": null, "durationMs": 0.0, "micSilent": false }));
}

#[test]
fn ditado_so_com_silencio_nao_gera_wav_e_avisa_mic_mudo() {
    let fixture = fixture(None, Synthetic { mic_tone: (300.0, 0.0), ..Synthetic::default() });
    invoke(&fixture, "dictation_start", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(1700));
    let result = invoke(&fixture, "dictation_stop", json!({})).unwrap();
    assert_eq!(result["wav"], Value::Null);
    assert_eq!(result["micSilent"], true);
    assert_eq!(fixture.backend.open_count(), 0);
}

#[test]
fn ditado_cancelado_nao_deixa_nada_aberto() {
    let fixture = fixture(None, Synthetic::default());
    invoke(&fixture, "dictation_start", json!({})).unwrap();
    invoke(&fixture, "dictation_cancel", json!({})).unwrap();
    assert_eq!(fixture.backend.open_count(), 0);
    assert!(!fixture.dir.path().join("tmp").exists() || fs::read_dir(fixture.dir.path().join("tmp")).unwrap().count() == 0);
}

#[test]
fn reuniao_vira_nota_com_audio_guardado() {
    let fixture = fixture(Some(r#"{"language":"pt"}"#), Synthetic::default());
    let started = invoke(&fixture, "meeting_start", json!({ "mic": true })).unwrap();
    assert_eq!(started, json!({ "alreadyRunning": false, "micDevice": "Microfone de teste", "micFellBack": false, "systemDevice": "Alto-falantes de teste" }));
    // Só uma reunião por vez; chamar de novo (a interface recarregou) não abre nada e informa o andamento.
    let again = invoke(&fixture, "meeting_start", json!({ "mic": true })).unwrap();
    assert_eq!(again["alreadyRunning"], true);
    assert!(again["elapsedMs"].as_u64().is_some());
    let status = invoke(&fixture, "meeting_status", json!({})).unwrap();
    assert_eq!(status["active"], true);
    assert_eq!(fixture.backend.opened.lock().unwrap().len(), 2, "só as duas aberturas da primeira chamada");
    std::thread::sleep(Duration::from_millis(1500));
    let stopped = invoke(&fixture, "meeting_stop", json!({ "title": "Planejamento" })).unwrap();
    assert_eq!(stopped["warning"], Value::Null);
    let id = stopped["id"].as_str().expect("id da nota").to_string();
    assert_eq!(invoke(&fixture, "meeting_status", json!({})).unwrap()["active"], false);
    assert_eq!(fixture.backend.open_count(), 0);

    let job = wait_done(&fixture.jobs, &id);
    assert_eq!(job["status"], "done");
    let note = fixture.notes.get(&id).unwrap();
    assert_eq!(note["title"], "Planejamento");
    assert_eq!(note["source"], "meeting");
    assert_eq!(note["language"], "pt");
    assert_eq!(note["text"], "texto transcrito");
    let duration = note["durationMs"].as_f64().unwrap();
    assert!((1000.0..2400.0).contains(&duration), "{duration} ms");
    // Reunião guarda o áudio (como o `meeting:done` do Electron) e não sobra nada pela metade em tmp/.
    let audio = fixture.dir.path().join("audio").join(format!("{id}.wav"));
    assert!(audio.is_file());
    assert_eq!(hound::WavReader::open(&audio).unwrap().spec().channels, 1);
    let leftovers: Vec<_> = fs::read_dir(fixture.dir.path().join("tmp")).map(|dir| dir.flatten().collect()).unwrap_or_default();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn reuniao_sem_fonte_de_audio_devolve_erro_claro() {
    let fixture = fixture(None, Synthetic { no_mic: true, no_loopback: true, ..Synthetic::default() });
    let error = invoke(&fixture, "meeting_start", json!({ "mic": true })).unwrap_err();
    assert_eq!(error, json!("Nenhuma fonte de áudio disponível"));
    // Parar sem reunião não é erro e não cria nota.
    assert_eq!(invoke(&fixture, "meeting_stop", json!({ "title": "x" })).unwrap(), Value::Null);
    assert!(fixture.notes.list().unwrap().is_empty());
}

#[test]
fn reuniao_cancelada_nao_vira_nota() {
    let fixture = fixture(None, Synthetic::default());
    invoke(&fixture, "meeting_start", json!({ "mic": false })).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    invoke(&fixture, "meeting_cancel", json!({})).unwrap();
    assert_eq!(fixture.backend.open_count(), 0);
    assert!(fixture.notes.list().unwrap().is_empty());
    let leftovers: Vec<_> = fs::read_dir(fixture.dir.path().join("tmp")).map(|dir| dir.flatten().collect()).unwrap_or_default();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn importar_por_caminho_decodifica_em_rust_e_enfileira() {
    let fixture = fixture(Some(r#"{"language":"en","saveAudio":true}"#), Synthetic::default());
    let source = fixture.dir.path().join("minha aula.wav");
    write_wav(&source, 44100, 2.0);
    let ruim = fixture.dir.path().join("lixo.mp3");
    fs::write(&ruim, "não é áudio ".repeat(300)).unwrap();
    let sumiu = fixture.dir.path().join("sumiu.m4a");
    // Sem um arraste anterior o renderer não importa nada.
    let negado = invoke(&fixture, "transcribe_import", json!({ "paths": [source] })).unwrap();
    assert!(negado[0]["error"].as_str().unwrap().contains("não autorizado"));
    fixture.app.emit("tauri://drag-drop", json!({ "paths": [source, ruim, sumiu], "position": { "x": 0, "y": 0 } })).unwrap();
    let results = invoke(&fixture, "transcribe_import", json!({ "paths": [source, ruim, sumiu] })).unwrap();
    let results = results.as_array().unwrap();
    assert_eq!(results.len(), 3);
    // O primeiro virou nota; os outros dois voltam com o erro, sem derrubar o lote.
    let id = results[0]["id"].as_str().unwrap().to_string();
    assert_eq!(results[0]["name"], "minha aula.wav");
    assert!(results[1]["error"].as_str().unwrap().contains("não reconhecido") || results[1]["error"].as_str().unwrap().contains("suportado"));
    assert!(results[2]["error"].as_str().unwrap().contains("não foi possível abrir"));
    assert!(results[1].get("id").is_none());

    wait_done(&fixture.jobs, &id);
    let note = fixture.notes.get(&id).unwrap();
    assert_eq!(note["title"], "minha aula.wav");
    assert_eq!(note["source"], "import");
    assert_eq!(note["language"], "en");
    assert!((note["durationMs"].as_f64().unwrap() - 2000.0).abs() < 20.0);
    // `saveAudio` ligado guarda o áudio decodificado (16 kHz mono); o arquivo original não é tocado.
    let kept = fixture.dir.path().join("audio").join(format!("{id}.wav"));
    let spec = hound::WavReader::open(&kept).unwrap().spec();
    assert_eq!((spec.channels, spec.sample_rate), (1, 16000));
    assert!(source.is_file());
    let leftovers: Vec<_> = fs::read_dir(fixture.dir.path().join("tmp")).map(|dir| dir.flatten().collect()).unwrap_or_default();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn importar_sem_save_audio_nao_guarda_o_wav() {
    let fixture = fixture(None, Synthetic::default());
    let source = fixture.dir.path().join("a.wav");
    write_wav(&source, 16000, 1.0);
    fixture.app.emit("tauri://drag-drop", json!({ "paths": [source] })).unwrap();
    let results = invoke(&fixture, "transcribe_import", json!({ "paths": [source] })).unwrap();
    let id = results[0]["id"].as_str().unwrap().to_string();
    wait_done(&fixture.jobs, &id);
    for _ in 0..100 {
        if !fixture.dir.path().join("tmp").join(format!("{id}.wav")).exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!fixture.dir.path().join("tmp").join(format!("{id}.wav")).exists());
    assert!(!fixture.dir.path().join("audio").join(format!("{id}.wav")).exists());
}
