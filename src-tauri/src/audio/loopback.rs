//! Reunião: som do sistema (loopback do dispositivo de saída padrão) mais o microfone.
//!
//! O WebView2 não entrega o áudio do sistema, então a captura é toda em Rust (decisão D3). O WAV bruto
//! é estéreo 16 kHz, L = microfone e R = sistema, gravado em streaming; ao parar, as trilhas são
//! normalizadas separadamente e somadas num mono para o Whisper (ver `dsp::mix_stereo_wav_to_mono`).
//! O mic é o relógio mestre e o loopback o segue, com a deriva corrigida por um controlador PI.

use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::Instant,
};

use anyhow::{anyhow, bail, Result};

use super::{
    capture::{now_ns, Backend, Kind, Reader, Role},
    dsp::{self, ClockMap, DualTrack, SAMPLE_RATE},
    mic::{frames_to_ms, BlockMeter, LevelFn, OpenGuard, LAG_S, TICK},
    wav::WavSink,
};

/// Limite de uma reunião: 4 horas (o mesmo `MEETING_LIMIT_MS` do renderer).
pub const MEETING_MAX_SECS: f64 = 4.0 * 3600.0;

pub struct MeetingOptions {
    /// Incluir o microfone? Sem ele só o som do sistema é gravado.
    pub mic: bool,
    /// Valor de `micDevice` já resolvido (`None` = padrão do sistema).
    pub mic_spec: Option<String>,
    pub max_secs: f64,
    /// WAV estéreo bruto que a gravação escreve.
    pub raw_path: PathBuf,
    pub on_level: LevelFn,
    /// Chamado quando a thread termina sozinha (erro ou limite de tempo), nunca depois de um `finish`:
    /// `(motivo, aviso)` com motivo `"limit"` ou `"error"`.
    pub on_end: EndFn,
}

pub type EndFn = Arc<dyn Fn(&'static str, Option<String>) + Send + Sync>;

/// O que se sabe logo depois de abrir as fontes.
#[derive(Clone, Debug)]
pub struct MeetingStarted {
    pub mic_device: Option<String>,
    pub mic_fell_back: bool,
    pub system_device: Option<String>,
}

/// Estatísticas de uma trilha: (lacunas, descartadas, overruns do ring), em amostras nativas.
pub type TrackStats = (usize, usize, u64);

pub struct MeetingOutcome {
    pub raw_path: PathBuf,
    pub frames: u64,
    pub mic: TrackStats,
    pub system: TrackStats,
    /// Erro no meio da gravação: o que foi gravado até ali foi guardado.
    pub warning: Option<String>,
}

pub struct Meeting {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Result<MeetingOutcome>>,
    started: MeetingStarted,
    raw_path: PathBuf,
    began: Instant,
}

impl Meeting {
    pub fn raw_path(&self) -> &Path {
        &self.raw_path
    }

    /// Tempo desde o início da reunião.
    pub fn elapsed(&self) -> std::time::Duration {
        self.began.elapsed()
    }

    pub fn started(&self) -> &MeetingStarted {
        &self.started
    }

    /// Para, fecha o WAV bruto e devolve o resultado.
    pub fn finish(self) -> Result<MeetingOutcome> {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.join().map_err(|_| anyhow!("a thread de gravação da reunião caiu"))?
    }

    /// Para e apaga o WAV bruto.
    pub fn cancel(self) {
        let raw = self.raw_path.clone();
        let _ = self.finish();
        let _ = std::fs::remove_file(raw);
    }

    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }
}

/// Abre as fontes (até 5 s cada) e começa a gravar. Sem mic (desligado ou com falha) a trilha esquerda
/// fica em zeros; sem loopback a direita. Sem nenhuma das duas é erro.
pub fn start(backend: Arc<dyn Backend>, options: MeetingOptions) -> Result<Meeting> {
    // O loopback abre primeiro: um microfone travado no driver não pode impedir a captura do sistema.
    let sys_open = match backend.open(Kind::Loopback, None) {
        Ok(opened) => Some(opened),
        Err(error) => {
            eprintln!("[reunião] sem som do sistema ({error}); trilha do sistema ficará em zeros");
            None
        }
    };
    let mic_open = if options.mic {
        match backend.open(Kind::Mic, options.mic_spec.as_deref()) {
            Ok(opened) => Some(opened),
            Err(error) => {
                eprintln!("[reunião] sem microfone ({error}); só o som do sistema");
                None
            }
        }
    } else {
        None
    };
    if mic_open.is_none() && sys_open.is_none() {
        bail!("Nenhuma fonte de áudio disponível");
    }
    let started = MeetingStarted {
        mic_device: mic_open.as_ref().map(|o| o.name.clone()),
        mic_fell_back: mic_open.as_ref().is_some_and(|o| o.fell_back),
        system_device: sys_open.as_ref().map(|o| o.name.clone()),
    };
    let origin = now_ns();
    let has_mic = mic_open.is_some();
    let mic_guard = mic_open.as_ref().map(|o| OpenGuard::new(&backend, o.id));
    let sys_guard = sys_open.as_ref().map(|o| OpenGuard::new(&backend, o.id));
    let mic = mic_open.map(|o| Reader::from_opened(o, Kind::Mic, Role::MicMaster, origin));
    // Sem mic não há mestre: o loopback sozinho é uma fonte comum, medida pelo relógio de parede.
    let sys = sys_open.map(|o| Reader::from_opened(o, Kind::Loopback, if has_mic { Role::SysFollower } else { Role::Single }, origin));
    let sink = WavSink::create(&options.raw_path, 2, SAMPLE_RATE)?;
    let stop = Arc::new(AtomicBool::new(false));
    let raw_path = options.raw_path.clone();
    let thread = {
        let stop = stop.clone();
        std::thread::Builder::new()
            .name("speaktoall-meeting".into())
            .spawn(move || record(options, mic, sys, sink, stop, (mic_guard, sys_guard)))?
    };
    Ok(Meeting { stop, thread, started, raw_path, began: Instant::now() })
}

fn record(
    options: MeetingOptions,
    mut mic: Option<Reader>,
    mut sys: Option<Reader>,
    mut sink: WavSink,
    stop: Arc<AtomicBool>,
    _guards: (Option<OpenGuard>, Option<OpenGuard>),
) -> Result<MeetingOutcome> {
    let raw_path = options.raw_path.clone();
    let mut clock = ClockMap::new(12000.0);
    let mut dual = DualTrack::default();
    let (mut mic_samples, mut sys_samples, mut interleaved) = (Vec::new(), Vec::new(), Vec::new());
    let (mut mic_meter, mut sys_meter) = (BlockMeter::default(), BlockMeter::default());
    let mut last_sys_level = 0f32;
    let start = Instant::now();
    let mut next = start + TICK;
    // Um erro no meio (driver, reamostrador, disco cheio) não pode perder a reunião: o laço devolve o
    // erro, o que já foi gravado é fechado e a reunião segue para a fila com um aviso.
    let looped: Result<()> = (|| {
        while !stop.load(Ordering::SeqCst) && start.elapsed().as_secs_f64() < options.max_secs {
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
            next += TICK;
            let wall = start.elapsed().as_secs_f64();
            mic_samples.clear();
            sys_samples.clear();
            if let Some(reader) = mic.as_mut() {
                reader.pump(&mut mic_samples, &mut clock)?;
            }
            if let Some(reader) = sys.as_mut() {
                reader.pump(&mut sys_samples, &mut clock)?;
                // Loopback em silêncio não entrega pacotes: a trilha acompanha o mestre com zeros.
                let target = mic.as_ref().map_or(wall, Reader::pos_secs) - LAG_S;
                reader.heartbeat(target, &mut sys_samples)?;
            }
            if mic.is_none() {
                // Sem mic a trilha esquerda é zero, do mesmo tamanho da do sistema.
                mic_samples.resize(sys_samples.len(), 0.0);
            } else if sys.is_none() {
                sys_samples.resize(mic_samples.len(), 0.0);
            }
            // Nível: o maior entre as duas trilhas, um por bloco de 128 ms da trilha mestre.
            sys_meter.push(&sys_samples, |level| last_sys_level = level);
            mic_meter.push(&mic_samples, |level| (options.on_level)(level.max(last_sys_level)));
            dual.mic.extend(mic_samples.iter());
            dual.sys.extend(sys_samples.iter());
            interleaved.clear();
            dual.drain_into(false, &mut interleaved);
            sink.write(&interleaved)?;
        }
        Ok(())
    })();
    let mut warning = looped.err().map(|error| format!("{error:#}"));
    let total = start.elapsed().as_secs_f64();
    mic_samples.clear();
    sys_samples.clear();
    let tail: Result<()> = (|| {
        // Com a captura em erro os leitores não são confiáveis: só descarrega o que já está na fila.
        if warning.is_none() {
            if let Some(reader) = mic.as_mut() {
                reader.finish(total, &mut clock, &mut mic_samples)?;
            }
            if let Some(reader) = sys.as_mut() {
                reader.finish(total, &mut clock, &mut sys_samples)?;
            }
        }
        if mic.is_none() {
            mic_samples.resize(sys_samples.len(), 0.0);
        } else if sys.is_none() {
            sys_samples.resize(mic_samples.len(), 0.0);
        }
        dual.mic.extend(mic_samples.iter());
        dual.sys.extend(sys_samples.iter());
        interleaved.clear();
        dual.drain_into(true, &mut interleaved);
        sink.write(&interleaved)?;
        Ok(())
    })();
    if let Err(error) = tail {
        warning.get_or_insert_with(|| format!("{error:#}"));
    }
    let frames = sink.finalize().map_err(|error| anyhow!("não foi possível fechar o WAV da reunião ({}): {error:#}", raw_path.display()))? / 2;
    if !stop.load(Ordering::SeqCst) {
        (options.on_end)(if warning.is_some() { "error" } else { "limit" }, warning.clone());
    }
    Ok(MeetingOutcome {
        raw_path,
        frames,
        mic: mic.as_ref().map_or((0, 0, 0), Reader::stats),
        system: sys.as_ref().map_or((0, 0, 0), Reader::stats),
        warning,
    })
}

/// Reaproveita o WAV bruto de uma gravação que terminou em erro (cabeçalho fechado, mas a thread falhou
/// ao finalizar): se houver quadros, devolve o resultado com um aviso.
pub fn recover(raw_path: &Path, reason: &str) -> Option<MeetingOutcome> {
    let reader = hound::WavReader::open(raw_path).ok()?;
    let frames = u64::from(reader.duration());
    (frames > 0).then(|| MeetingOutcome {
        raw_path: raw_path.to_path_buf(),
        frames,
        mic: (0, 0, 0),
        system: (0, 0, 0),
        warning: Some(reason.to_string()),
    })
}

/// A reunião pronta para a fila: mono 16 kHz.
pub struct MeetingClip {
    pub path: PathBuf,
    pub duration_ms: f64,
    pub frames: u64,
    pub warning: Option<String>,
}

/// Mixagem offline: normaliza cada trilha, soma, normaliza o mono e apaga o WAV bruto.
pub fn mix_down(outcome: &MeetingOutcome, final_path: &Path) -> Result<MeetingClip> {
    let mixed = final_path.with_extension("mix.tmp");
    let result = (|| {
        dsp::mix_stereo_wav_to_mono(&outcome.raw_path, &mixed, dsp::MIX_GAIN, true)?;
        dsp::normalize_wav_file(&mixed, final_path)
    })();
    let _ = std::fs::remove_file(&mixed);
    if let Err(error) = result {
        // Falhou: o WAV bruto é a única cópia da reunião e fica em disco.
        let _ = std::fs::remove_file(final_path);
        return Err(anyhow!("{error:#}. O áudio bruto da reunião foi mantido em {}", outcome.raw_path.display()));
    }
    let _ = std::fs::remove_file(&outcome.raw_path);
    Ok(MeetingClip { path: final_path.to_path_buf(), duration_ms: frames_to_ms(outcome.frames), frames: outcome.frames, warning: outcome.warning.clone() })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::audio::{capture::Synthetic, trim::rms};

    fn options(dir: &Path, mic: bool) -> (MeetingOptions, Arc<std::sync::Mutex<Vec<f32>>>) {
        let levels = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = levels.clone();
        let options = MeetingOptions {
            mic,
            mic_spec: None,
            max_secs: MEETING_MAX_SECS,
            raw_path: dir.join("raw.wav"),
            on_level: Arc::new(move |l| sink.lock().unwrap().push(l)),
            on_end: Arc::new(|_, _| {}),
        };
        (options, levels)
    }

    fn read_stereo(path: &Path) -> (Vec<f32>, Vec<f32>) {
        let mut reader = hound::WavReader::open(path).unwrap();
        assert_eq!((reader.spec().channels, reader.spec().sample_rate), (2, 16000));
        let all: Vec<f32> = reader.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect();
        (all.iter().step_by(2).copied().collect(), all.iter().skip(1).step_by(2).copied().collect())
    }

    #[test]
    fn grava_mic_e_sistema_em_duas_trilhas_e_mixa_para_mono() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(Synthetic::default());
        let (options, levels) = options(dir.path(), true);
        let meeting = start(backend.clone(), options).unwrap();
        assert_eq!(meeting.started().mic_device.as_deref(), Some("Microfone de teste"));
        assert_eq!(meeting.started().system_device.as_deref(), Some("Alto-falantes de teste"));
        std::thread::sleep(Duration::from_millis(1600));
        let outcome = meeting.finish().unwrap();
        assert_eq!(backend.open_count(), 0, "as duas fontes foram fechadas");
        let secs = outcome.frames as f64 / 16000.0;
        assert!((1.2..2.2).contains(&secs), "{secs} s");
        // Seno de amplitude 0,3 nas duas trilhas (RMS 0,212), cada uma no seu canal.
        let (left, right) = read_stereo(&outcome.raw_path);
        let mid = left.len() / 2;
        assert!((rms(&left[mid - 4000..mid + 4000]) - 0.212).abs() < 0.03, "mic {}", rms(&left[mid - 4000..mid + 4000]));
        assert!((rms(&right[mid - 4000..mid + 4000]) - 0.212).abs() < 0.03, "sistema {}", rms(&right[mid - 4000..mid + 4000]));
        assert!(!levels.lock().unwrap().is_empty());

        let clip = mix_down(&outcome, &dir.path().join("final.wav")).unwrap();
        assert!(!outcome.raw_path.exists(), "o WAV bruto não fica");
        let mut mono = hound::WavReader::open(&clip.path).unwrap();
        assert_eq!((mono.spec().channels, mono.spec().sample_rate), (1, 16000));
        let samples: Vec<f32> = mono.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect();
        assert_eq!(samples.len() as u64, clip.frames);
        // Normalizado para -20 dBFS (RMS 0,1).
        let middle = &samples[samples.len() / 4..samples.len() * 3 / 4];
        assert!((rms(middle) - 0.1).abs() < 0.03, "{}", rms(middle));
        assert!((clip.duration_ms - secs * 1000.0).abs() < 1.0);
    }

    #[test]
    fn sem_microfone_so_o_sistema_e_trilha_esquerda_zerada() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(Synthetic::default());
        let (options, _) = options(dir.path(), false);
        let meeting = start(backend.clone(), options).unwrap();
        assert!(meeting.started().mic_device.is_none());
        std::thread::sleep(Duration::from_millis(1300));
        let outcome = meeting.finish().unwrap();
        assert!(backend.opened.lock().unwrap().iter().all(|(kind, _)| *kind == Kind::Loopback), "o mic nem foi aberto");
        let (left, right) = read_stereo(&outcome.raw_path);
        assert!(left.iter().all(|s| *s == 0.0));
        let mid = right.len() / 2;
        assert!((rms(&right[mid - 3000..mid + 3000]) - 0.212).abs() < 0.03);
    }

    #[test]
    fn sem_loopback_a_trilha_do_sistema_fica_em_zeros() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(Synthetic { no_loopback: true, ..Synthetic::default() });
        let (options, _) = options(dir.path(), true);
        let meeting = start(backend, options).unwrap();
        assert!(meeting.started().system_device.is_none());
        std::thread::sleep(Duration::from_millis(1000));
        let outcome = meeting.finish().unwrap();
        let (left, right) = read_stereo(&outcome.raw_path);
        assert!(right.iter().all(|s| *s == 0.0));
        assert!(rms(&left) > 0.1);
    }

    #[test]
    fn sem_nenhuma_fonte_e_erro_claro() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(Synthetic { no_loopback: true, no_mic: true, ..Synthetic::default() });
        let (options, _) = options(dir.path(), true);
        let error = start(backend, options).err().unwrap();
        assert_eq!(error.to_string(), "Nenhuma fonte de áudio disponível");
        assert!(!dir.path().join("raw.wav").exists(), "nada é gravado em disco");
    }

    #[test]
    fn cancelar_apaga_o_wav_bruto() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(Synthetic::default());
        let (options, _) = options(dir.path(), true);
        let meeting = start(backend.clone(), options).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        meeting.cancel();
        assert!(!dir.path().join("raw.wav").exists());
        assert_eq!(backend.open_count(), 0);
    }

    #[test]
    fn respeita_o_limite_de_tempo() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(Synthetic::default());
        let (mut options, _) = options(dir.path(), true);
        options.max_secs = 0.5;
        let ended = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = ended.clone();
        options.on_end = Arc::new(move |reason, warning| sink.lock().unwrap().push((reason, warning)));
        let meeting = start(backend.clone(), options).unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        assert!(meeting.is_finished());
        assert_eq!(*ended.lock().unwrap(), vec![("limit", None)], "o fim por limite avisa a interface");
        let outcome = meeting.finish().unwrap();
        assert!(outcome.frames < 16000 * 3 / 2);
        assert_eq!(backend.open_count(), 0);
    }

    #[test]
    fn mixagem_que_falha_mantem_o_wav_bruto_e_diz_onde() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("raw.wav");
        std::fs::write(&raw, "isto não é um WAV").unwrap();
        let outcome = MeetingOutcome { raw_path: raw.clone(), frames: 10, mic: (0, 0, 0), system: (0, 0, 0), warning: None };
        let error = mix_down(&outcome, &dir.path().join("final.wav")).err().unwrap().to_string();
        assert!(error.contains("raw.wav"), "{error}");
        assert!(raw.is_file(), "o bruto é a única cópia da reunião");
        assert!(!dir.path().join("final.wav").exists());
    }

    #[test]
    fn wav_bruto_de_uma_gravacao_interrompida_e_recuperado() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("raw.wav");
        let mut sink = WavSink::create(&raw, 2, SAMPLE_RATE).unwrap();
        sink.write(&vec![0.1; 16000 * 2]).unwrap();
        sink.finalize().unwrap();
        let outcome = recover(&raw, "disco cheio").unwrap();
        assert_eq!(outcome.frames, 16000);
        assert_eq!(outcome.warning.as_deref(), Some("disco cheio"));
        // Sem áudio gravado não há o que recuperar.
        let empty = dir.path().join("vazio.wav");
        WavSink::create(&empty, 2, SAMPLE_RATE).unwrap().finalize().unwrap();
        assert!(recover(&empty, "x").is_none());
    }
}
