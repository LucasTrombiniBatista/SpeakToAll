// Comandos IPC do áudio (Fase 4). Nenhum áudio passa pela ponte: o Rust grava, decodifica e entrega o
// WAV à fila de transcrição; o renderer só recebe níveis (`audio:level`) e ids de nota.
//
// Contrato (além de `docs/ipc.md`, que só tinha `transcribe:start` e `meeting:done`):
// - `mic_list` -> `{ devices: [{id, name, default}], selected }`; migra `micDevice` se for um id antigo;
// - `mic_test_start` / `mic_test_stop`: níveis do mic no onboarding;
// - `dictation_start` / `dictation_stop` / `dictation_cancel`: NÃO são mais comandos do app (Fase 5: o ditado
//   roda inteiro no Rust, em `dictation/`); as funções ficam só para os testes de áudio pelo IPC;
// - `meeting_start` / `meeting_stop` / `meeting_cancel`: reunião com som do sistema e mic;
// - `transcribe_pick_files` / `transcribe_import`: importação por caminho, com o diálogo nativo ou os
//   caminhos dos arquivos soltos na janela.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tauri_plugin_dialog::DialogExt;

use super::{
    loopback::{EndFn, MeetingClip},
    import::{self, Decoded, ImportAllowlist},
    mic::{self, LevelFn, MicDevice, Started},
    AudioService,
};
use crate::{
    commands::{apply_patch, blocking, language_of},
    config::Config,
    jobs::{JobMeta, Jobs},
    lock, windows,
};

/// Nível RMS de um bloco de 128 ms: `{ source: "dictation" | "meeting" | "test", level }`.
pub const LEVEL_EVENT: &str = "audio:level";
/// A reunião terminou sozinha (erro ou limite de 4 h): `{ reason: "limit" | "error", message }`. A interface
/// chama `meeting_stop` para guardar o que foi gravado.
pub const MEETING_ENDED_EVENT: &str = "meeting:ended";

pub(crate) fn level_emitter<R: Runtime>(app: &AppHandle<R>, source: &'static str) -> LevelFn {
    let app = app.clone();
    Arc::new(move |level| {
        let _ = app.emit(LEVEL_EVENT, json!({ "source": source, "level": level }));
    })
}

fn device_json(device: &MicDevice) -> Value {
    json!({ "id": device.id, "name": device.name, "default": device.default })
}

fn started_json(started: &Started) -> Value {
    json!({ "device": started.device, "fellBack": started.fell_back })
}

/// `micDevice` salvo, como o backend o entende (`None` = padrão do sistema).
pub(crate) fn saved_spec(config: &Mutex<Config>) -> Option<String> {
    mic::spec_of(lock(config).text("micDevice"))
}

/// Microfones do sistema. Se o `micDevice` salvo for um id antigo do Chromium, migra pelo nome ou volta
/// para o padrão e grava o valor novo (ver `mic::migrate_setting`).
#[tauri::command]
pub async fn mic_list<R: Runtime>(app: AppHandle<R>, config: State<'_, Mutex<Config>>, audio: State<'_, Arc<AudioService>>) -> Result<Value, String> {
    let service = audio.inner().clone();
    let devices = blocking(move || service.mics()).await?;
    let saved = lock(&config).text("micDevice").to_string();
    let selected = match mic::migrate_setting(&saved, &devices) {
        Some(migrated) => {
            apply_patch(&app, &config, json!({ "micDevice": migrated }))?;
            migrated
        }
        None => saved,
    };
    Ok(json!({ "devices": devices.iter().map(device_json).collect::<Vec<_>>(), "selected": selected }))
}

/// Abre o microfone só para medir níveis (`audio:level`, origem `test`). `device` troca o salvo.
#[tauri::command]
pub async fn mic_test_start<R: Runtime>(
    app: AppHandle<R>,
    config: State<'_, Mutex<Config>>,
    audio: State<'_, Arc<AudioService>>,
    device: Option<String>,
) -> Result<Value, String> {
    let spec = device.map_or_else(|| saved_spec(&config), |device| mic::spec_of(&device));
    let (service, on_level) = (audio.inner().clone(), level_emitter(&app, "test"));
    let started = blocking(move || service.start_mic_test(spec, on_level)).await?;
    Ok(started_json(&started))
}

#[tauri::command]
pub async fn mic_test_stop(audio: State<'_, Arc<AudioService>>) -> Result<(), String> {
    let service = audio.inner().clone();
    blocking(move || {
        service.stop_mic_test();
        Ok(())
    })
    .await
}

/// Começa a gravar o ditado (níveis com origem `dictation`).
#[tauri::command]
pub async fn dictation_start<R: Runtime>(app: AppHandle<R>, config: State<'_, Mutex<Config>>, audio: State<'_, Arc<AudioService>>) -> Result<Value, String> {
    let spec = saved_spec(&config);
    let (service, on_level) = (audio.inner().clone(), level_emitter(&app, "dictation"));
    let started = blocking(move || service.start_dictation(spec, on_level)).await?;
    Ok(started_json(&started))
}

/// Para o ditado. `wav` é o caminho do WAV 16 kHz mono já sem o silêncio das pontas (ou `null` se só
/// havia silêncio); quem chamou apaga o arquivo depois de usá-lo.
#[tauri::command]
pub async fn dictation_stop(audio: State<'_, Arc<AudioService>>) -> Result<Value, String> {
    let service = audio.inner().clone();
    let clip = blocking(move || service.stop_dictation()).await?;
    Ok(json!({ "wav": clip.path.map(|path| path.to_string_lossy().into_owned()), "durationMs": clip.duration_ms, "micSilent": clip.mic_silent }))
}

#[tauri::command]
pub async fn dictation_cancel(audio: State<'_, Arc<AudioService>>) -> Result<(), String> {
    let service = audio.inner().clone();
    blocking(move || {
        service.cancel_dictation();
        Ok(())
    })
    .await
}

/// Começa a reunião: som do sistema e, se `mic`, o microfone salvo. Se já há uma reunião (a interface
/// recarregou no meio dela), não abre nada e devolve `{ alreadyRunning: true, elapsedMs }`.
#[tauri::command]
pub async fn meeting_start<R: Runtime>(
    app: AppHandle<R>,
    config: State<'_, Mutex<Config>>,
    audio: State<'_, Arc<AudioService>>,
    mic: bool,
) -> Result<Value, String> {
    if let Some(elapsed) = audio.meeting_elapsed() {
        return Ok(json!({ "alreadyRunning": true, "elapsedMs": elapsed.as_millis() as u64 }));
    }
    let spec = saved_spec(&config);
    let (service, on_level) = (audio.inner().clone(), level_emitter(&app, "meeting"));
    let on_end: EndFn = {
        let app = app.clone();
        Arc::new(move |reason, message| {
            let _ = app.emit(MEETING_ENDED_EVENT, json!({ "reason": reason, "message": message }));
        })
    };
    let started = blocking(move || service.start_meeting(mic, spec, on_level, on_end)).await?;
    Ok(json!({ "alreadyRunning": false, "micDevice": started.mic_device, "micFellBack": started.mic_fell_back, "systemDevice": started.system_device }))
}

/// Há reunião em andamento? `{ active, elapsedMs }`; a interface usa ao recarregar para voltar ao modo ao vivo.
#[tauri::command]
pub async fn meeting_status(audio: State<'_, Arc<AudioService>>) -> Result<Value, String> {
    Ok(match audio.meeting_elapsed() {
        Some(elapsed) => json!({ "active": true, "elapsedMs": elapsed.as_millis() as u64 }),
        None => json!({ "active": false, "elapsedMs": 0 }),
    })
}

/// Para a reunião e a põe na fila (`source: meeting`, áudio guardado, como o `meeting:done`).
/// Devolve `{ id, warning }` (`warning` não é nulo se a captura falhou no meio e só parte foi guardada)
/// ou `null` se nada foi gravado.
#[tauri::command]
pub async fn meeting_stop(
    config: State<'_, Mutex<Config>>,
    jobs: State<'_, Arc<Jobs>>,
    audio: State<'_, Arc<AudioService>>,
    title: String,
) -> Result<Value, String> {
    let service = audio.inner().clone();
    let Some(clip) = blocking(move || service.stop_meeting()).await? else {
        return Ok(Value::Null);
    };
    enqueue_clip(&jobs, clip, title, language_of(&config)).await
}

async fn enqueue_clip(jobs: &Arc<Jobs>, clip: MeetingClip, title: String, language: Option<String>) -> Result<Value, String> {
    let meta = JobMeta { name: title, duration_ms: clip.duration_ms, source: "meeting".into(), keep_audio: true, language };
    let (jobs, path, warning) = (jobs.clone(), clip.path, clip.warning);
    blocking(move || {
        let result = jobs.enqueue_file(meta, &path);
        if result.is_err() {
            let _ = std::fs::remove_file(&path);
        }
        result.map(|id| json!({ "id": id, "warning": warning }))
    })
    .await
}

/// Saída do app no meio de uma reunião: em vez de descartá-la, para a gravação e a põe na fila
/// (o áudio fica guardado em `audio/`, mesmo que a transcrição seja cancelada pelo encerramento).
pub fn save_meeting_on_exit<R: Runtime>(app: &AppHandle<R>) {
    let (Some(audio), Some(jobs), Some(config)) =
        (app.try_state::<Arc<AudioService>>(), app.try_state::<Arc<Jobs>>(), app.try_state::<Mutex<Config>>())
    else {
        return;
    };
    if audio.meeting_elapsed().is_none() {
        return;
    }
    match audio.stop_meeting() {
        Ok(Some(clip)) => {
            let language = language_of(&config);
            let meta = JobMeta { name: "Reunião (interrompida ao sair)".into(), duration_ms: clip.duration_ms, source: "meeting".into(), keep_audio: true, language };
            if let Err(error) = jobs.enqueue_file(meta, &clip.path) {
                eprintln!("[áudio] não foi possível guardar a reunião ao sair: {error}");
                let _ = std::fs::remove_file(&clip.path);
            }
        }
        Ok(None) => {}
        Err(error) => eprintln!("[áudio] não foi possível guardar a reunião ao sair: {error}"),
    }
}

#[tauri::command]
pub async fn meeting_cancel(audio: State<'_, Arc<AudioService>>) -> Result<(), String> {
    let service = audio.inner().clone();
    blocking(move || {
        service.cancel_meeting();
        Ok(())
    })
    .await
}

/// Diálogo nativo de arquivos de áudio, depois importa o que foi escolhido (ver `transcribe_import`).
/// `null` se o usuário cancelou.
#[tauri::command]
pub async fn transcribe_pick_files<R: Runtime>(
    app: AppHandle<R>,
    config: State<'_, Mutex<Config>>,
    jobs: State<'_, Arc<Jobs>>,
    audio: State<'_, Arc<AudioService>>,
) -> Result<Value, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file().add_filter("Áudio", import::EXTENSIONS);
    if let Some(window) = app.get_webview_window(windows::LABEL) {
        dialog = dialog.set_parent(&window);
    }
    dialog.pick_files(move |chosen| {
        let _ = sender.send(chosen);
    });
    let Some(chosen) = receiver.await.map_err(|error| error.to_string())? else {
        return Ok(Value::Null);
    };
    let paths = chosen.into_iter().map(|path| path.into_path().map_err(|error| error.to_string())).collect::<Result<Vec<_>, _>>()?;
    import_paths(&config, &jobs, &audio, paths).await
}

/// Importa arquivos pelo caminho (arrastados para a janela). Cada arquivo é decodificado em Rust e
/// entra na fila um de cada vez; devolve `[{name, id}]` ou `{name, error}` para os que falharam.
#[tauri::command]
pub async fn transcribe_import(
    config: State<'_, Mutex<Config>>,
    jobs: State<'_, Arc<Jobs>>,
    audio: State<'_, Arc<AudioService>>,
    allowed: State<'_, Arc<ImportAllowlist>>,
    paths: Vec<String>,
) -> Result<Value, String> {
    // Só entram caminhos que o próprio Tauri entregou num arraste recente: o renderer não escolhe arquivos.
    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    for path in paths {
        match allowed.take(&PathBuf::from(&path)) {
            Ok(path) => accepted.push(path),
            Err(error) => rejected.push(json!({ "name": import::file_name(&PathBuf::from(&path)), "error": error })),
        }
    }
    let mut results = import_paths(&config, &jobs, &audio, accepted).await?;
    if let Value::Array(list) = &mut results {
        list.extend(rejected);
    }
    Ok(results)
}

async fn import_paths(config: &Mutex<Config>, jobs: &Arc<Jobs>, audio: &Arc<AudioService>, paths: Vec<PathBuf>) -> Result<Value, String> {
    let keep_audio = lock(config).is_truthy("saveAudio");
    let language = language_of(config);
    let mut results = Vec::new();
    for path in paths {
        let name = import::file_name(&path);
        let (service, jobs) = (audio.clone(), jobs.clone());
        let language = language.clone();
        let outcome = blocking(move || {
            let Decoded { path: wav, name, duration_ms } = service.decode_file(&path)?;
            let meta = JobMeta { name, duration_ms, source: "import".into(), keep_audio, language };
            let result = jobs.enqueue_file(meta, &wav);
            let _ = std::fs::remove_file(&wav);
            result
        })
        .await;
        results.push(match outcome {
            Ok(id) => json!({ "name": name, "id": id }),
            Err(error) => json!({ "name": name, "error": error }),
        });
    }
    Ok(Value::Array(results))
}
