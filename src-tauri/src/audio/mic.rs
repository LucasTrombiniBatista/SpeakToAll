//! Microfone: lista de dispositivos, escolha pelo valor salvo em `micDevice` (com a migração do id
//! do Chromium), gravação de uma fonte só (ditado) e níveis RMS para o overlay e o teste de mic.
//!
//! Porte do que `overlay.js` e `main.js` faziam com `getUserMedia`: mic mudo (700 ms só de zeros
//! reabre o dispositivo uma vez; se continuar mudo, avisa), níveis por bloco de 2048 amostras
//! (128 ms) e fallback para o padrão do sistema quando o dispositivo salvo não existe mais.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::{anyhow, Result};

use super::{
    capture::{match_device, now_ns, spec_is_default, Backend, Kind, Reader, Role},
    dsp::{ClockMap, SAMPLE_RATE},
    trim::{is_all_zero, rms, BLOCK, SILENT_CHECK_MS},
};

/// Quem recebe os níveis RMS (um por bloco de 128 ms, na escala do `rms` do audio.js).
pub type LevelFn = Arc<dyn Fn(f32) + Send + Sync>;

/// Ditado limitado a 10 minutos, como o `MAX_DICTATION_SECS` do PoC.
pub const MAX_DICTATION_SECS: f64 = super::dsp::MAX_DICTATION_SECS;

/// Passo do laço consumidor: esvazia o ring e emite níveis a cada 50 ms.
pub(crate) const TICK: Duration = Duration::from_millis(50);
/// O loopback entrega pacotes só quando há som; a trilha é completada até `agora - LAG`.
pub(crate) const LAG_S: f64 = 0.15;

/// Um microfone da lista.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicDevice {
    pub id: String,
    pub name: String,
    pub default: bool,
}

/// Microfones (entradas) do sistema.
pub fn list_mics(backend: &dyn Backend) -> Result<Vec<MicDevice>> {
    Ok(backend.list()?.into_iter().filter(|entry| entry.input).map(|entry| MicDevice { id: entry.id, name: entry.name, default: entry.default }).collect())
}

/// O valor salvo em `micDevice` como pedido ao backend: `None` é o padrão do sistema.
pub fn spec_of(saved: &str) -> Option<String> {
    let saved = saved.trim();
    (!saved.is_empty() && !matches!(saved, "default" | "communications") && !spec_is_default(Some(saved))).then(|| saved.to_string())
}

/// Tira o prefixo que o Chromium põe nos rótulos ("Padrão - ", "Comunicações - ") e a caixa.
fn plain_label(label: &str) -> String {
    let lower = label.trim().to_lowercase();
    for prefix in ["padrão - ", "padrao - ", "default - ", "comunicações - ", "comunicacoes - ", "communications - "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return rest.trim().to_string();
        }
    }
    lower
}

/// Migra o `micDevice` salvo para o formato novo (id do endpoint do Windows). O Electron guardava o
/// `deviceId` do Chromium, um hash opaco por origem que não dá para traduzir. Devolve o valor que deve
/// ser gravado, ou `None` quando nada muda:
/// - `default` (ou vazio) continua como está;
/// - id que o sistema lista, mas com outra caixa, vira o id canônico; um id nosso (`wasapi:...`) que
///   não está plugado agora é mantido, porque o dispositivo pode voltar;
/// - o que casar com um nome da lista (rótulo, com ou sem o prefixo do Chromium) vira o id desse mic;
/// - o resto (hash antigo do Chromium, `communications`) vira `default`, em vez de falhar toda vez.
pub fn migrate_setting(saved: &str, mics: &[MicDevice]) -> Option<String> {
    let trimmed = saved.trim();
    if trimmed.is_empty() || trimmed == "default" {
        return None;
    }
    if let Some(mic) = mics.iter().find(|mic| mic.id.eq_ignore_ascii_case(trimmed)) {
        return (mic.id != saved).then(|| mic.id.clone());
    }
    if trimmed.to_ascii_lowercase().starts_with("wasapi:") {
        return None;
    }
    let keys: Vec<(String, String)> = mics.iter().map(|mic| (mic.id.clone(), plain_label(&mic.name))).collect();
    match match_device(&keys, &plain_label(trimmed)) {
        Some(index) => Some(mics[index].id.clone()),
        None => Some("default".to_string()),
    }
}

/// Acumula amostras e avisa o RMS de cada bloco cheio de 2048 (o bloco do worklet).
#[derive(Default)]
pub struct BlockMeter {
    pending: Vec<f32>,
}

impl BlockMeter {
    pub fn push(&mut self, samples: &[f32], mut emit: impl FnMut(f32)) {
        self.pending.extend_from_slice(samples);
        let full = self.pending.len() / BLOCK * BLOCK;
        for block in self.pending[..full].as_chunks::<BLOCK>().0 {
            emit(rms(block));
        }
        self.pending.drain(..full);
    }
}

/// Fecha a fonte ao sair do escopo, também em erro ou pânico.
pub(crate) struct OpenGuard {
    backend: Arc<dyn Backend>,
    id: usize,
}

impl OpenGuard {
    pub(crate) fn new(backend: &Arc<dyn Backend>, id: usize) -> Self {
        Self { backend: backend.clone(), id }
    }
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.backend.close(self.id);
    }
}

pub struct RecordOptions {
    /// Valor de `micDevice` já resolvido (`None` = padrão do sistema).
    pub spec: Option<String>,
    /// `false` no teste de mic: os níveis saem, mas as amostras não ficam na memória.
    pub keep_samples: bool,
    pub max_secs: f64,
    pub on_level: LevelFn,
}

/// O que se sabe logo depois de abrir o dispositivo.
#[derive(Clone, Debug)]
pub struct Started {
    pub device: String,
    /// O dispositivo pedido não existe mais e o padrão do sistema foi usado.
    pub fell_back: bool,
}

/// Fim de uma gravação.
pub struct Outcome {
    /// 16 kHz mono (vazio se `keep_samples` era `false`).
    pub samples: Vec<f32>,
    pub frames: u64,
    pub mic_silent: bool,
    pub gap: usize,
    pub dropped: usize,
    pub overruns: u64,
}

/// Gravação em andamento numa thread própria.
pub struct Recording {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Result<Outcome>>,
    started: Started,
}

impl Recording {
    pub fn started(&self) -> &Started {
        &self.started
    }

    /// Para, completa o fim da trilha e devolve o resultado.
    pub fn finish(self) -> Result<Outcome> {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.join().map_err(|_| anyhow!("a thread de gravação do microfone caiu"))?
    }

    /// Para e descarta o que foi gravado.
    pub fn cancel(self) {
        let _ = self.finish();
    }

    /// A thread já terminou sozinha (limite de tempo ou erro).
    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }
}

fn open_reader(backend: &Arc<dyn Backend>, spec: Option<&str>) -> Result<(Reader, OpenGuard, Started)> {
    let opened = backend.open(Kind::Mic, spec)?;
    let started = Started { device: opened.name.clone(), fell_back: opened.fell_back };
    let guard = OpenGuard::new(backend, opened.id);
    let reader = Reader::from_opened(opened, Kind::Mic, Role::Single, now_ns());
    Ok((reader, guard, started))
}

/// Abre o microfone (espera até 5 s pelo driver) e começa a gravar numa thread. Não deve ser chamada
/// de uma thread da interface.
pub fn start(backend: Arc<dyn Backend>, options: RecordOptions) -> Result<Recording> {
    let (reader, guard, started) = open_reader(&backend, options.spec.as_deref())?;
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = stop.clone();
        std::thread::Builder::new().name("speaktoall-mic".into()).spawn(move || record(backend, options, reader, guard, stop))?
    };
    Ok(Recording { stop, thread, started })
}

/// Laço da gravação: lê o ring a cada 50 ms, emite níveis e, nos primeiros 700 ms, confere se o mic
/// entrega só zeros (reabre uma vez; se continuar mudo, marca `mic_silent`).
fn record(backend: Arc<dyn Backend>, options: RecordOptions, mut reader: Reader, mut guard: OpenGuard, stop: Arc<AtomicBool>) -> Result<Outcome> {
    let mut clock = ClockMap::new(12000.0);
    let mut meter = BlockMeter::default();
    let (mut all, mut tmp): (Vec<f32>, Vec<f32>) = (Vec::new(), Vec::new());
    let mut frames = 0u64;
    let (mut retried, mut check_done, mut mic_silent) = (false, false, false);
    let mut start = Instant::now();
    let mut next = start + TICK;
    while !stop.load(Ordering::SeqCst) && start.elapsed().as_secs_f64() < options.max_secs {
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        next += TICK;
        tmp.clear();
        reader.pump(&mut tmp, &mut clock)?;
        // Mic: sem heartbeat por relógio de parede (a trilha é contígua; a lacuna aparece no timestamp).
        meter.push(&tmp, |level| (options.on_level)(level));
        frames += tmp.len() as u64;
        if options.keep_samples || !check_done {
            all.extend_from_slice(&tmp);
        }
        if !check_done && start.elapsed() >= Duration::from_millis(SILENT_CHECK_MS) {
            if is_all_zero(&all) {
                if retried {
                    mic_silent = true;
                    check_done = true;
                    eprintln!("[áudio] mic sem sinal");
                } else {
                    eprintln!("[áudio] mic só entregou zeros em {SILENT_CHECK_MS} ms, reabrindo uma vez");
                    retried = true;
                    drop(guard);
                    let reopened = open_reader(&backend, options.spec.as_deref())?;
                    (reader, guard) = (reopened.0, reopened.1);
                    all.clear();
                    frames = 0;
                    start = Instant::now();
                    next = start + TICK;
                }
            } else {
                check_done = true;
            }
            if check_done && !options.keep_samples {
                all = Vec::new();
            }
        }
    }
    tmp.clear();
    reader.finish(start.elapsed().as_secs_f64(), &mut clock, &mut tmp)?;
    frames += tmp.len() as u64;
    if options.keep_samples {
        all.extend_from_slice(&tmp);
    }
    let (gap, dropped, overruns) = reader.stats();
    Ok(Outcome { samples: all, frames, mic_silent, gap, dropped, overruns })
}

/// Duração em milissegundos de `frames` amostras de 16 kHz.
pub fn frames_to_ms(frames: u64) -> f64 {
    frames as f64 / SAMPLE_RATE as f64 * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::capture::Synthetic;

    fn mics() -> Vec<MicDevice> {
        vec![
            MicDevice { id: "wasapi:{0.0.1.00000000}.{ABC}".into(), name: "Grupo de microfones".into(), default: true },
            MicDevice { id: "wasapi:{0.0.1.00000000}.{DEF}".into(), name: "Headset USB (Logitech)".into(), default: false },
        ]
    }

    #[test]
    fn migracao_do_mic_device() {
        let mics = mics();
        // Padrão e vazio não mudam.
        assert_eq!(migrate_setting("default", &mics), None);
        assert_eq!(migrate_setting("", &mics), None);
        // Id já no formato novo continua; com outra caixa vira o canônico.
        assert_eq!(migrate_setting("wasapi:{0.0.1.00000000}.{ABC}", &mics), None);
        assert_eq!(migrate_setting("wasapi:{0.0.1.00000000}.{abc}", &mics), Some("wasapi:{0.0.1.00000000}.{ABC}".into()));
        // Dispositivo nosso que não está plugado agora: mantém, ele pode voltar.
        assert_eq!(migrate_setting("wasapi:{0.0.1.00000000}.{SUMIU}", &mics), None);
        // Rótulo (com o prefixo do Chromium, sem caixa, ou só um pedaço) casa pelo nome.
        assert_eq!(migrate_setting("Padrão - Headset USB (Logitech)", &mics), Some(mics[1].id.clone()));
        assert_eq!(migrate_setting("headset usb", &mics), Some(mics[1].id.clone()));
        assert_eq!(migrate_setting("Comunicações - Grupo de microfones", &mics), Some(mics[0].id.clone()));
        // Hash opaco do Chromium não tem tradução: volta para o padrão.
        let hash = "5f1c0b0d7e8a9b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4";
        assert_eq!(migrate_setting(hash, &mics), Some("default".into()));
        assert_eq!(migrate_setting("communications", &mics), Some("default".into()));
        // Sem nenhum microfone listado, o hash antigo também vira padrão.
        assert_eq!(migrate_setting(hash, &[]), Some("default".into()));
    }

    #[test]
    fn spec_do_valor_salvo() {
        assert_eq!(spec_of("default"), None);
        assert_eq!(spec_of(""), None);
        assert_eq!(spec_of("communications"), None);
        assert_eq!(spec_of(" wasapi:x "), Some("wasapi:x".into()));
    }

    #[test]
    fn medidor_emite_um_nivel_por_bloco_de_2048() {
        let mut meter = BlockMeter::default();
        let mut levels = Vec::new();
        meter.push(&vec![0.5; 1000], |l| levels.push(l));
        assert!(levels.is_empty());
        meter.push(&vec![0.5; 1048 + 2048 + 100], |l| levels.push(l));
        assert_eq!(levels.len(), 2);
        assert!(levels.iter().all(|l| (l - 0.5).abs() < 1e-6));
    }

    #[test]
    fn lista_so_os_microfones() {
        let backend = Synthetic::default();
        let mics = list_mics(&backend).unwrap();
        assert_eq!(mics.len(), 2);
        assert!(mics[0].default);
    }

    fn record_for(backend: Arc<Synthetic>, spec: Option<&str>, keep: bool, secs: f64) -> (Started, Outcome, Vec<f32>) {
        let levels = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = levels.clone();
        let recording = start(
            backend,
            RecordOptions { spec: spec.map(String::from), keep_samples: keep, max_secs: 600.0, on_level: Arc::new(move |l| sink.lock().unwrap().push(l)) },
        )
        .unwrap();
        let started = recording.started().clone();
        std::thread::sleep(Duration::from_secs_f64(secs));
        let outcome = recording.finish().unwrap();
        let levels = levels.lock().unwrap().clone();
        (started, outcome, levels)
    }

    #[test]
    fn grava_uma_fonte_sintetica_e_emite_niveis() {
        let backend = Arc::new(Synthetic::default());
        let (started, outcome, levels) = record_for(backend.clone(), None, true, 1.3);
        assert_eq!(started.device, "Microfone de teste");
        assert!(!started.fell_back);
        // Cerca de 1,3 s em 16 kHz (tolerância larga: o relógio é o de parede).
        let secs = outcome.samples.len() as f64 / 16000.0;
        assert!((1.0..1.7).contains(&secs), "{secs} s");
        assert_eq!(outcome.frames as usize, outcome.samples.len());
        // Seno de amplitude 0,3: RMS 0,212.
        assert!((rms(&outcome.samples[4000..16000]) - 0.212).abs() < 0.02);
        assert!(!levels.is_empty() && levels.iter().all(|l| (l - 0.212).abs() < 0.03), "{levels:?}");
        assert!(!outcome.mic_silent);
        // A fonte foi fechada.
        assert_eq!(backend.open_count(), 0);
    }

    #[test]
    fn teste_de_mic_nao_guarda_amostras() {
        let backend = Arc::new(Synthetic::default());
        let (_, outcome, levels) = record_for(backend, None, false, 0.9);
        assert!(outcome.samples.is_empty());
        assert!(outcome.frames > 8000);
        assert!(!levels.is_empty());
    }

    #[test]
    fn mic_sem_sinal_reabre_uma_vez_e_avisa() {
        let backend = Arc::new(Synthetic { mic_tone: (300.0, 0.0), ..Synthetic::default() });
        let (_, outcome, _) = record_for(backend.clone(), None, true, 1.6);
        assert!(outcome.mic_silent);
        assert_eq!(backend.opened.lock().unwrap().iter().filter(|(kind, _)| *kind == Kind::Mic).count(), 2, "abre, reabre uma vez e não insiste");
        assert_eq!(backend.open_count(), 0);
    }

    #[test]
    fn dispositivo_inexistente_cai_no_padrao_com_aviso() {
        let backend = Arc::new(Synthetic::default());
        let (started, _, _) = record_for(backend, Some("wasapi:que-sumiu"), false, 0.2);
        assert!(started.fell_back);
    }

    #[test]
    fn falha_ao_abrir_vira_erro() {
        let backend = Arc::new(Synthetic { no_mic: true, ..Synthetic::default() });
        let options = RecordOptions { spec: None, keep_samples: true, max_secs: 1.0, on_level: Arc::new(|_| {}) };
        assert!(start(backend, options).is_err());
    }

    #[test]
    fn para_sozinho_no_limite_de_tempo() {
        let backend = Arc::new(Synthetic::default());
        let options = RecordOptions { spec: None, keep_samples: true, max_secs: 0.4, on_level: Arc::new(|_| {}) };
        let recording = start(backend.clone(), options).unwrap();
        std::thread::sleep(Duration::from_millis(900));
        assert!(recording.is_finished());
        let outcome = recording.finish().unwrap();
        assert!(outcome.samples.len() < 16000);
        assert_eq!(backend.open_count(), 0);
    }
}
