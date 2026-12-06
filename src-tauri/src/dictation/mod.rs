//! Ditado: gravar -> transcrever -> injetar -> salvar (porte de `src/main/dictation.js`).
//!
//! Estados, como no JS: `idle` -> `recording` -> `transcribing` -> `idle`. O que o JS fazia no
//! overlay (abrir o microfone, medir o silêncio, cortar as pontas, montar o WAV) agora é do Rust: o
//! `AudioService` grava e entrega o clipe por um arquivo temporário que nunca sai daqui (nem o caminho
//! chega ao renderer). O overlay só exibe, com os níveis do evento `audio:level`.
//!
//! Tudo o que toca o sistema fica atrás do trait `Host` (microfone, motor, injetor, overlay, notas):
//! em produção é o `host::AppHost`; nos testes, um falso. Nenhum teste abre microfone nem injeta tecla.
//!
//! Microfone: abrir e fechar o dispositivo pode demorar (o driver Intel Smart Sound leva de 6 a 10 s
//! às vezes). Por isso as operações de áudio rodam numa thread própria, em ordem: um `stop` que chega
//! antes de o microfone abrir espera a abertura terminar em vez de correr contra ela.

pub mod commands;
pub mod host;

use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        mpsc::{channel, Sender},
        Arc, Mutex, Weak,
    },
};

use serde_json::{json, Value};

use crate::{audio::DictationClip, engine::server::Transcription, js, lock, text};

/// Um ditado mais curto que isso é descartado (um toque na tecla, não uma fala).
pub const MIN_MS: f64 = 350.0;
/// Tamanho máximo da mensagem de erro no overlay (o JS corta em 60 caracteres).
const ERROR_MESSAGE_CHARS: usize = 60;

pub type Boxed<T> = Pin<Box<dyn Future<Output = T> + Send>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Idle,
    /// O atalho foi apertado e o microfone ainda está abrindo (o driver às vezes leva de 6 a 10 s).
    Opening,
    Recording,
    Transcribing,
}

impl State {
    /// Valor do evento `dictation:state`.
    pub fn name(self) -> &'static str {
        match self {
            State::Idle => "idle",
            // Para a interface ainda não está gravando: o ícone e o estado só mudam quando o microfone abre.
            State::Opening => "idle",
            State::Recording => "recording",
            State::Transcribing => "transcribing",
        }
    }
}

/// O motor de reconhecimento está pronto para ditar?
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EngineState {
    NotInstalled,
    Starting,
    Ready,
}

/// Tudo o que o ditado pede ao resto do app.
pub trait Host: Send + Sync + 'static {
    fn settings(&self) -> Value;
    fn engine_state(&self) -> EngineState;
    /// Texto da interface no idioma escolhido (`overlay.*`).
    fn label(&self, key: &str) -> String;
    /// Abre o microfone (bloqueia até abrir; pode levar vários segundos).
    fn open_mic(&self) -> Result<(), String>;
    /// Fecha o microfone e entrega o clipe já normalizado e sem o silêncio das pontas.
    fn close_mic(&self) -> Result<DictationClip, String>;
    /// Solta o microfone e descarta o que foi gravado.
    fn discard_mic(&self);
    fn transcribe(&self, wav: Vec<u8>, language: String) -> Boxed<Result<Transcription, String>>;
    /// Ponto de extensão dos plugins (`processText`): sem plugins devolve o texto como veio.
    fn process_text(&self, text: String, _language: String) -> Boxed<Result<String, String>> {
        Box::pin(async move { Ok(text) })
    }
    /// O texto final do ditado está pronto (`dictation:text` dos plugins), antes de ser injetado.
    fn dictated(&self, _text: &str, _language: &str) {}
    /// Injeta o texto no app em foco. `mode` é `paste` ou `type`. Bloqueia até o texto sair.
    fn inject(&self, text: &str, mode: &str) -> Result<(), String>;
    fn overlay(&self, command: Value);
    fn hide_overlay(&self);
    /// Avisa a interface e a bandeja: `recording`, `transcribing`, `idle` ou `needs-setup`.
    fn state_changed(&self, state: &str);
    fn show_main(&self);
    /// Grava a nota do ditado; `audio` é o clipe a guardar (só quando `saveAudio` está ligado).
    fn save_note(&self, note: Value, audio: Option<PathBuf>) -> Result<(), String>;
    /// O atalho volta a `idle` (o ditado terminou ou foi recusado).
    fn reset_hotkey(&self);
}

struct Inner {
    state: State,
    /// Muda a cada início e a cada cancelamento: o trabalho de um ditado velho reconhece que não vale mais.
    session: u64,
    /// O microfone não abriu neste ditado (o overlay já mostrou o erro).
    mic_failed: bool,
}

enum AudioOp {
    Open { session: u64 },
    Close { session: u64 },
    Discard,
}

pub struct Dictation {
    host: Arc<dyn Host>,
    inner: Mutex<Inner>,
    audio: Sender<AudioOp>,
}

impl Dictation {
    pub fn new(host: Arc<dyn Host>) -> Arc<Self> {
        let (audio, operations) = channel::<AudioOp>();
        Arc::new_cyclic(|weak: &Weak<Dictation>| {
            let (worker_host, worker_dictation) = (host.clone(), weak.clone());
            std::thread::Builder::new()
                .name("dictation-audio".into())
                .spawn(move || {
                    // Termina quando o `Dictation` é solto (o canal fecha).
                    for operation in operations {
                        run_audio(worker_host.as_ref(), &worker_dictation, operation);
                    }
                })
                .expect("não foi possível criar a thread de áudio do ditado");
            Dictation { host, inner: Mutex::new(Inner { state: State::Idle, session: 0, mic_failed: false }), audio }
        })
    }

    pub fn state(&self) -> State {
        lock(&self.inner).state
    }

    /// Bandeja: começa se estiver parado, senão para.
    pub fn toggle(self: &Arc<Self>) {
        if self.state() == State::Idle {
            self.start();
        } else {
            self.stop();
        }
    }

    pub fn start(self: &Arc<Self>) {
        if self.state() != State::Idle {
            // O atalho não pode ficar "travado" sem uma gravação por trás.
            self.host.reset_hotkey();
            return;
        }
        match self.host.engine_state() {
            EngineState::Ready => {}
            engine => {
                let installed = engine != EngineState::NotInstalled;
                let key = if installed { "overlay.engine-starting" } else { "overlay.setup-engine" };
                self.host.overlay(json!({ "type": "error", "message": self.host.label(key) }));
                if !installed {
                    self.host.show_main();
                    self.host.state_changed("needs-setup");
                }
                self.host.reset_hotkey();
                return;
            }
        }
        let settings = self.host.settings();
        let session = {
            let mut inner = lock(&self.inner);
            // Outra thread pode ter começado entre a checagem acima e aqui.
            if inner.state != State::Idle {
                drop(inner);
                self.host.reset_hotkey();
                return;
            }
            inner.state = State::Opening;
            inner.session += 1;
            inner.mic_failed = false;
            inner.session
        };
        // A pílula aparece já com "Abrindo microfone…", sem bipe e sem onda.
        self.host.overlay(json!({ "type": "start", "opening": true, "sounds": settings["sounds"], "micDevice": settings["micDevice"] }));
        let _ = self.audio.send(AudioOp::Open { session });
    }

    /// O microfone abriu: só agora começa a gravar de verdade (bipe, onda, ícone vermelho).
    fn mic_opened(&self, session: u64) {
        let sounds = {
            let mut inner = lock(&self.inner);
            if inner.session != session || inner.state != State::Opening {
                return;
            }
            inner.state = State::Recording;
            self.host.settings()["sounds"].clone()
        };
        self.host.overlay(json!({ "type": "recording", "sounds": sounds }));
        self.host.state_changed(State::Recording.name());
    }

    /// O atalho travou (`tapToLock`): o overlay mostra "TRAVADO".
    pub fn lock(&self) {
        if matches!(self.state(), State::Opening | State::Recording) {
            self.host.overlay(json!({ "type": "lock" }));
        }
    }

    pub fn stop(self: &Arc<Self>) {
        let session = {
            let mut inner = lock(&self.inner);
            if inner.state == State::Opening {
                // Soltou antes de o microfone abrir: não há o que transcrever. Avisa e solta o microfone
                // assim que ele terminar de abrir (a thread de áudio executa o `Discard` depois do `Open`).
                inner.session += 1;
                inner.state = State::Idle;
                drop(inner);
                self.host.overlay(json!({ "type": "error", "message": self.host.label("overlay.mic-slow") }));
                let _ = self.audio.send(AudioOp::Discard);
                self.host.reset_hotkey();
                return;
            }
            if inner.state != State::Recording {
                return;
            }
            inner.state = State::Transcribing;
            inner.session
        };
        self.host.state_changed(State::Transcribing.name());
        self.host.overlay(json!({ "type": "stop" }));
        let _ = self.audio.send(AudioOp::Close { session });
    }

    pub fn cancel(self: &Arc<Self>) {
        {
            let mut inner = lock(&self.inner);
            if inner.state == State::Idle {
                return;
            }
            // Invalida o trabalho em andamento (transcrição, injeção) e volta a `idle` na hora.
            inner.session += 1;
            inner.state = State::Idle;
        }
        self.host.overlay(json!({ "type": "cancel" }));
        let _ = self.audio.send(AudioOp::Discard);
        self.host.state_changed(State::Idle.name());
        self.host.reset_hotkey();
    }

    /// Termina o ditado `session`. Se outro já começou depois (cancelamento seguido de novo início), não mexe.
    fn finish(&self, session: u64) {
        {
            let mut inner = lock(&self.inner);
            if inner.session != session {
                return;
            }
            inner.state = State::Idle;
        }
        self.host.state_changed(State::Idle.name());
        self.host.reset_hotkey();
    }

    fn is_current(&self, session: u64) -> bool {
        let inner = lock(&self.inner);
        inner.session == session && inner.state == State::Transcribing
    }

    /// O microfone não abriu: avisa no overlay e, se o usuário ainda está segurando, encerra o ditado.
    fn mic_failed(&self, session: u64, error: &str) {
        let recording = {
            let mut inner = lock(&self.inner);
            if inner.session != session || inner.state == State::Idle {
                return;
            }
            inner.mic_failed = true;
            matches!(inner.state, State::Opening | State::Recording)
        };
        log::warn!("[ditado] microfone indisponível: {error}");
        self.host.overlay(json!({ "type": "error", "message": self.host.label("overlay.mic-unavailable") }));
        if recording {
            self.finish(session);
        }
    }

    /// O clipe chegou (ou falhou): transcreve, injeta, salva a nota. Sempre termina no `idle`.
    async fn process(self: Arc<Self>, session: u64, clip: Result<DictationClip, String>) {
        let clip = match clip {
            Ok(clip) => clip,
            Err(error) => {
                if self.is_current(session) && !lock(&self.inner).mic_failed {
                    log::warn!("[ditado] {error}");
                    self.host.overlay(json!({ "type": "error", "message": truncate(&error) }));
                }
                return self.finish(session);
            }
        };
        let outcome = if self.is_current(session) { self.run(session, &clip).await } else { Ok(()) };
        // O clipe é temporário: depois da transcrição (e de guardá-lo na nota, se for o caso) não serve mais.
        if let Some(path) = &clip.path {
            let _ = std::fs::remove_file(path);
        }
        if let Err(error) = outcome {
            // Um cancelamento no meio do caminho já limpou o overlay: o erro não deve reaparecer.
            // O erro do microfone, se já está na tela, também não é trocado por outro.
            if self.is_current(session) && !lock(&self.inner).mic_failed {
                log::warn!("[ditado] {error}");
                self.host.overlay(json!({ "type": "error", "message": truncate(&error) }));
            }
        }
        self.finish(session);
    }

    async fn run(&self, session: u64, clip: &DictationClip) -> Result<(), String> {
        if lock(&self.inner).mic_failed {
            // O erro do microfone já está no overlay.
            return Ok(());
        }
        if clip.mic_silent {
            self.host.overlay(json!({ "type": "error", "message": self.host.label("overlay.mic-silent") }));
            return Ok(());
        }
        let Some(path) = clip.path.clone().filter(|_| clip.duration_ms >= MIN_MS) else {
            self.host.hide_overlay();
            return Ok(());
        };
        let settings = self.host.settings();
        self.host.overlay(json!({ "type": "transcribing" }));

        let wav = blocking(move || std::fs::read(&path).map_err(|error| error.to_string())).await?;
        let setting = js::text(settings.get("language"));
        let started = std::time::Instant::now();
        let transcription = self.host.transcribe(wav, setting.clone()).await?;
        log::debug!("[ditado] transcrição em {} ms", started.elapsed().as_millis());
        if !self.is_current(session) {
            return Ok(());
        }
        let language = transcription.language.clone().filter(|language| !language.is_empty()).unwrap_or(setting);
        let raw = text::post_process(&text::clean_transcript(&transcription.text), &language, &js::text(settings.get("chineseVariant")));
        let text = if raw.is_empty() { String::new() } else { js::trim(&self.host.process_text(raw, language.clone()).await?).to_string() };
        if text.is_empty() {
            self.host.hide_overlay();
            return Ok(());
        }
        if !self.is_current(session) {
            return Ok(());
        }
        self.host.dictated(&text, &language);

        let host = self.host.clone();
        let (inject_text, mode) = (text.clone(), js::text(settings.get("injectMode")));
        let started = std::time::Instant::now();
        blocking(move || host.inject(&inject_text, &mode)).await?;
        log::debug!("[ditado] injeção em {} ms", started.elapsed().as_millis());
        self.host.overlay(json!({ "type": "done" }));

        if js::is_truthy(settings.get("saveDictationNotes")) {
            let note = json!({
                "text": text,
                "segments": transcription.segments,
                "durationMs": clip.duration_ms,
                "language": language,
                "source": "dictation",
            });
            let audio = js::is_truthy(settings.get("saveAudio")).then(|| clip.path.clone()).flatten();
            self.host.save_note(note, audio)?;
        }
        Ok(())
    }
}

/// Executa uma operação de áudio na thread própria e entrega o resultado ao ditado.
fn run_audio(host: &dyn Host, dictation: &Weak<Dictation>, operation: AudioOp) {
    match operation {
        AudioOp::Open { session } => {
            let opened = host.open_mic();
            if let Some(dictation) = dictation.upgrade() {
                match opened {
                    Ok(()) => dictation.mic_opened(session),
                    Err(error) => dictation.mic_failed(session, &error),
                }
            }
        }
        AudioOp::Close { session } => {
            let clip = host.close_mic();
            match dictation.upgrade() {
                Some(dictation) => {
                    tauri::async_runtime::spawn(dictation.process(session, clip));
                }
                // O app está saindo: ninguém vai usar o clipe.
                None => {
                    if let Some(path) = clip.ok().and_then(|clip| clip.path) {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
        }
        AudioOp::Discard => host.discard_mic(),
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|error| error.to_string())?
}

/// `err.message.slice(0, 60)`: o overlay só tem espaço para uma linha.
fn truncate(message: &str) -> String {
    message.chars().take(ERROR_MESSAGE_CHARS).collect()
}

#[cfg(test)]
mod tests;
