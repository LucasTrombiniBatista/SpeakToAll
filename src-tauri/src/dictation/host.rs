//! O `Host` do app: liga o ditado ao áudio, ao motor, ao injetor, ao overlay e às notas de verdade.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, Runtime};

use super::{Boxed, EngineState, Host};
use crate::{
    audio::{commands::{level_emitter, saved_spec}, AudioService, DictationClip},
    config::Config,
    engine::{server::Transcription, Engine},
    hotkeys::service::HotkeyService,
    injector::{self, Mode, Options},
    notes::Notes,
    plugins::host::PluginHost,
    settings, tray, translations, windows,
};

/// Evento enviado à janela principal com o estado do ditado: `{state}`.
pub const STATE_EVENT: &str = "dictation:state";

pub struct AppHost<R: Runtime> {
    app: AppHandle<R>,
    /// `audio/` dentro da pasta de dados, onde ficam os ditados guardados com a nota.
    audio_dir: PathBuf,
}

impl<R: Runtime> AppHost<R> {
    pub fn new(app: AppHandle<R>, audio_dir: PathBuf) -> Self {
        Self { app, audio_dir }
    }

    fn audio(&self) -> Arc<AudioService> {
        self.app.state::<Arc<AudioService>>().inner().clone()
    }
}

impl<R: Runtime> Host for AppHost<R> {
    fn settings(&self) -> Value {
        settings(&self.app).get()
    }

    fn engine_state(&self) -> EngineState {
        let status = self.app.state::<Arc<Engine>>().status();
        match (status["installed"].as_bool().unwrap_or(false), status["ready"].as_bool().unwrap_or(false)) {
            (false, _) => EngineState::NotInstalled,
            (true, false) => EngineState::Starting,
            (true, true) => EngineState::Ready,
        }
    }

    fn label(&self, key: &str) -> String {
        translations(&self.app).t(key)
    }

    fn open_mic(&self) -> Result<(), String> {
        let config = self.app.state::<Mutex<Config>>();
        let spec = saved_spec(&config);
        let started = std::time::Instant::now();
        let result = self.audio().start_dictation(spec, level_emitter(&self.app, "dictation")).map(|_| ());
        // Diagnóstico: o driver do microfone às vezes leva vários segundos para abrir.
        log::debug!("[ditado] microfone: {} em {} ms", if result.is_ok() { "aberto" } else { "falhou" }, started.elapsed().as_millis());
        result
    }

    fn close_mic(&self) -> Result<DictationClip, String> {
        self.audio().stop_dictation()
    }

    fn discard_mic(&self) {
        self.audio().cancel_dictation();
    }

    fn transcribe(&self, wav: Vec<u8>, language: String) -> Boxed<Result<Transcription, String>> {
        let engine = self.app.state::<Arc<Engine>>().inner().clone();
        Box::pin(async move { engine.transcribe(wav, Some(&language)).await })
    }

    fn process_text(&self, text: String, language: String) -> Boxed<Result<String, String>> {
        let plugins = self.app.try_state::<Arc<PluginHost>>().map(|host| host.inner().clone());
        Box::pin(async move {
            match plugins {
                // Falha de plugin nunca chega aqui: o gerenciador devolve o texto intacto.
                Some(plugins) => Ok(plugins.process_text(text, json!({ "source": "dictation", "language": language })).await),
                None => Ok(text),
            }
        })
    }

    fn dictated(&self, text: &str, language: &str) {
        if let Some(plugins) = self.app.try_state::<Arc<PluginHost>>() {
            plugins.dispatch("dictation:text", json!({ "text": text, "language": language }));
        }
    }

    fn inject(&self, text: &str, mode: &str) -> Result<(), String> {
        let mode = if mode == "type" { Mode::Type } else { Mode::Paste };
        injector::inject_with(text, &Options::new(mode))
    }

    fn overlay(&self, command: Value) {
        crate::overlay::command(&self.app, command);
    }

    fn hide_overlay(&self) {
        crate::overlay::hide(&self.app);
    }

    fn state_changed(&self, state: &str) {
        let _ = self.app.emit_to(windows::LABEL, STATE_EVENT, json!({ "state": state }));
        if let Some(plugins) = self.app.try_state::<Arc<PluginHost>>() {
            plugins.dispatch("dictation:state", json!({ "state": state }));
        }
        // O ícone vermelho só vale enquanto grava; `needs-setup` não é um estado do ditado.
        if state != "needs-setup" {
            let _ = tray::set_recording(&self.app, state == "recording");
        }
    }

    fn show_main(&self) {
        windows::show_main(&self.app);
    }

    fn save_note(&self, mut note: Value, audio: Option<PathBuf>) -> Result<(), String> {
        if let Some(clip) = audio {
            std::fs::create_dir_all(&self.audio_dir).map_err(|error| error.to_string())?;
            let millis = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis());
            let file = self.audio_dir.join(format!("{millis}.wav"));
            std::fs::copy(&clip, &file).map_err(|error| error.to_string())?;
            note["audioFile"] = Value::String(file.to_string_lossy().into_owned());
        }
        let notes = self.app.state::<Arc<Notes>>();
        notes.create(note).map(|_| ())
    }

    fn reset_hotkey(&self) {
        if let Some(hotkeys) = self.app.try_state::<Arc<HotkeyService>>() {
            hotkeys.reset();
        }
    }
}

