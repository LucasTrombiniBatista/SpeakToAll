//! Captura e preparo de áudio em Rust (Fase 4, decisão D3: o WebView2 não entrega o áudio do
//! sistema). Os módulos de DSP, captura e decodificação vêm do PoC aprovado em `poc/audio`.
//!
//! - `mic`: lista de microfones, migração de `micDevice`, gravação de uma fonte e níveis (ditado e teste de mic);
//! - `loopback`: reunião com som do sistema e microfone em duas trilhas;
//! - `trim` e `wav`: corte de silêncio e WAV PCM16, com paridade com o `audio.js`;
//! - `decode`: arquivos mp3, m4a, wav, ogg e flac para WAV 16 kHz mono;
//! - `commands`: comandos IPC. Nenhum áudio passa pela ponte: o WAV vai direto para a fila.

pub mod capture;
pub mod commands;
pub mod decode;
pub mod dsp;
pub mod import;
pub mod loopback;
pub mod mic;
mod notify;
pub mod trim;
pub mod wav;

use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use capture::Backend;
use loopback::{EndFn, Meeting, MeetingClip, MeetingOptions, MeetingStarted};
use mic::{LevelFn, MicDevice, RecordOptions, Recording, Started};

/// Resultado do ditado: o WAV (já normalizado e sem o silêncio das pontas) fica numa pasta
/// temporária; só o caminho sobe para quem chamou. `path` é `None` quando só havia silêncio.
pub struct DictationClip {
    pub path: Option<PathBuf>,
    pub duration_ms: f64,
    pub mic_silent: bool,
}

#[derive(Default)]
struct Slots {
    dictation: Option<Recording>,
    mic_test: Option<Recording>,
    meeting: Option<Meeting>,
    /// Último clipe do ditado entregue por `stop_dictation`; é apagado quando o próximo chega e ao sair.
    last_clip: Option<PathBuf>,
}

/// Estado compartilhado do áudio: o backend (dispositivos reais ou sintéticos) e as gravações em andamento.
pub struct AudioService {
    backend: Arc<dyn Backend>,
    tmp_dir: PathBuf,
    slots: Mutex<Slots>,
    counter: AtomicU64,
}

fn text<E: std::fmt::Display>(error: E) -> String {
    format!("{error:#}")
}

impl AudioService {
    pub fn new(backend: Arc<dyn Backend>, tmp_dir: PathBuf) -> Self {
        Self { backend, tmp_dir, slots: Mutex::new(Slots::default()), counter: AtomicU64::new(0) }
    }

    /// Dispositivos reais (WASAPI). A thread de áudio só nasce na primeira gravação ou listagem.
    pub fn system(tmp_dir: PathBuf) -> Self {
        Self::new(Arc::new(capture::System::default()), tmp_dir)
    }

    pub fn tmp_dir(&self) -> &std::path::Path {
        &self.tmp_dir
    }

    /// Nome de arquivo temporário único.
    pub(crate) fn temp_file(&self, prefix: &str, suffix: &str) -> Result<PathBuf, String> {
        std::fs::create_dir_all(&self.tmp_dir).map_err(text)?;
        let millis = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
        Ok(self.tmp_dir.join(format!("{prefix}-{millis}-{}{suffix}", self.counter.fetch_add(1, Ordering::Relaxed))))
    }

    pub fn mics(&self) -> Result<Vec<MicDevice>, String> {
        mic::list_mics(self.backend.as_ref()).map_err(text)
    }

    fn start_recording(&self, spec: Option<String>, keep_samples: bool, max_secs: f64, on_level: LevelFn) -> Result<Recording, String> {
        mic::start(self.backend.clone(), RecordOptions { spec, keep_samples, max_secs, on_level }).map_err(text)
    }

    /// Abre o microfone para o ditado. Um ditado já em andamento é descartado.
    pub fn start_dictation(&self, spec: Option<String>, on_level: LevelFn) -> Result<Started, String> {
        let old = crate::lock(&self.slots).dictation.take();
        if let Some(old) = old {
            old.cancel();
        }
        let recording = self.start_recording(spec, true, mic::MAX_DICTATION_SECS, on_level)?;
        let started = recording.started().clone();
        let leftover = crate::lock(&self.slots).dictation.replace(recording);
        if let Some(leftover) = leftover {
            leftover.cancel();
        }
        Ok(started)
    }

    /// Para o ditado: normaliza, corta o silêncio das pontas e grava o WAV 16 kHz mono.
    /// Sem ditado em andamento devolve um clipe vazio, como o overlay que manda um WAV vazio.
    pub fn stop_dictation(&self) -> Result<DictationClip, String> {
        let Some(recording) = crate::lock(&self.slots).dictation.take() else {
            return Ok(DictationClip { path: None, duration_ms: 0.0, mic_silent: false });
        };
        let outcome = recording.finish().map_err(text)?;
        // Normaliza ANTES de cortar o silêncio: o mic cru é mais baixo que o áudio do Chromium.
        let (samples, _gain) = dsp::prepare_dictation(&outcome.samples, true);
        if samples.is_empty() {
            return Ok(DictationClip { path: None, duration_ms: 0.0, mic_silent: outcome.mic_silent });
        }
        let path = self.temp_file("dictation", ".wav")?;
        wav::write_wav_file(&path, &samples).map_err(text)?;
        // Só o clipe mais recente existe. Fase 5: o ditado deve consumir este clipe dentro do Rust (por um
        // id opaco guardado aqui), nunca por um caminho vindo do renderer.
        if let Some(previous) = crate::lock(&self.slots).last_clip.replace(path.clone()) {
            let _ = std::fs::remove_file(previous);
        }
        Ok(DictationClip { path: Some(path), duration_ms: mic::frames_to_ms(samples.len() as u64), mic_silent: outcome.mic_silent })
    }

    pub fn cancel_dictation(&self) {
        let old = crate::lock(&self.slots).dictation.take();
        if let Some(old) = old {
            old.cancel();
        }
    }

    /// Teste de microfone do onboarding: só os níveis, nada é guardado.
    pub fn start_mic_test(&self, spec: Option<String>, on_level: LevelFn) -> Result<Started, String> {
        let old = crate::lock(&self.slots).mic_test.take();
        if let Some(old) = old {
            old.cancel();
        }
        let recording = self.start_recording(spec, false, f64::MAX, on_level)?;
        let started = recording.started().clone();
        let leftover = crate::lock(&self.slots).mic_test.replace(recording);
        if let Some(leftover) = leftover {
            leftover.cancel();
        }
        Ok(started)
    }

    pub fn stop_mic_test(&self) {
        let old = crate::lock(&self.slots).mic_test.take();
        if let Some(old) = old {
            old.cancel();
        }
    }

    /// Começa a reunião. Uma reunião já em andamento é um erro (a interface só tem um botão).
    pub fn start_meeting(&self, mic: bool, mic_spec: Option<String>, on_level: LevelFn, on_end: EndFn) -> Result<MeetingStarted, String> {
        // Mesmo uma reunião que parou sozinha no limite de 4 h continua aqui até alguém chamar
        // `stop_meeting`: o áudio gravado não pode se perder por um clique em "Iniciar".
        if crate::lock(&self.slots).meeting.is_some() {
            return Err("Já existe uma reunião em andamento".into());
        }
        let raw_path = self.temp_file("meeting", ".raw.wav")?;
        let meeting = loopback::start(self.backend.clone(), MeetingOptions { mic, mic_spec, max_secs: loopback::MEETING_MAX_SECS, raw_path, on_level, on_end }).map_err(text)?;
        let started = meeting.started().clone();
        let leftover = crate::lock(&self.slots).meeting.replace(meeting);
        if let Some(leftover) = leftover {
            leftover.cancel();
        }
        Ok(started)
    }

    /// Termina a reunião e a deixa pronta para a fila (mono 16 kHz). `None` se não havia reunião
    /// ou se nada foi gravado.
    pub fn stop_meeting(&self) -> Result<Option<MeetingClip>, String> {
        let Some(meeting) = crate::lock(&self.slots).meeting.take() else {
            return Ok(None);
        };
        let raw_path = meeting.raw_path().to_path_buf();
        let outcome = match meeting.finish() {
            Ok(outcome) => outcome,
            // A thread falhou ao fechar: se o WAV bruto tem áudio, a reunião segue para a fila com um aviso.
            Err(error) => match loopback::recover(&raw_path, &text(&error)) {
                Some(outcome) => outcome,
                None => {
                    let _ = std::fs::remove_file(&raw_path);
                    return Err(text(error));
                }
            },
        };
        if outcome.frames == 0 {
            let _ = std::fs::remove_file(&outcome.raw_path);
            return Ok(None);
        }
        let path = self.temp_file("meeting", ".wav")?;
        loopback::mix_down(&outcome, &path).map(Some).map_err(text)
    }

    /// Tempo da reunião em andamento (`None` se não há).
    pub fn meeting_elapsed(&self) -> Option<std::time::Duration> {
        crate::lock(&self.slots).meeting.as_ref().map(Meeting::elapsed)
    }

    pub fn cancel_meeting(&self) {
        let old = crate::lock(&self.slots).meeting.take();
        if let Some(old) = old {
            old.cancel();
        }
    }

    pub fn meeting_active(&self) -> bool {
        crate::lock(&self.slots).meeting.is_some()
    }

    /// Fim do app: solta todas as fontes abertas e apaga o que ficou pela metade.
    pub fn shutdown(&self) {
        if let Some(clip) = crate::lock(&self.slots).last_clip.take() {
            let _ = std::fs::remove_file(clip);
        }
        self.cancel_dictation();
        self.stop_mic_test();
        self.cancel_meeting();
    }
}
