//! Funções puras de DSP: RMS, reamostragem, corte de silêncio, mixagem, WAV, detecção de zeros,
//! normalização e posicionamento de pacotes por timestamp. Port de `src/renderer/common/audio.js`.

use anyhow::{anyhow, Result};
use rubato::{FftFixedIn, SincFixedIn, SincInterpolationParameters, SincInterpolationType, VecResampler, WindowFunction};
use std::collections::VecDeque;
use std::io::BufWriter;

pub const SAMPLE_RATE: u32 = 16_000;
/// Mesmos valores do audio.js. Calibrados para o áudio PROCESSADO do Chromium; sem AEC/NS/AGC o mic
/// cru é mais baixo, então o corte de silêncio deve rodar DEPOIS da normalização (ver README).
pub const SILENCE_RMS: f32 = 0.006;
/// Bloco do worklet = 2048 amostras (128 ms a 16 kHz); folga de 2 blocos = ~256 ms.
pub const BLOCK: usize = 2048;
pub const TRIM_PAD: usize = 2;
/// overlay.js: SILENT_RMS / SILENT_CHECK_MS.
pub const SILENT_RMS: f32 = 1e-4;
pub const SILENT_CHECK_MS: u64 = 700;
/// Normalização antes do Whisper.
pub const TARGET_DBFS: f32 = -20.0;
pub const MAX_GAIN_DB: f32 = 20.0;
pub const MIN_GAIN: f32 = 0.25;
/// Ganho por fonte na mixagem offline (soma, não saturação).
pub const MIX_GAIN: f32 = 0.6;

pub fn rms(block: &[f32]) -> f32 {
    if block.is_empty() {
        return 0.0;
    }
    (block.iter().map(|x| x * x).sum::<f32>() / block.len() as f32).sqrt()
}

/// Igual ao `isSilent` do overlay.js: nenhum BLOCO (2048) com RMS acima de 1e-4.
/// (Antes usava pico por amostra; agora é RMS por bloco, como no overlay.)
pub fn is_all_zero(samples: &[f32]) -> bool {
    !samples.chunks(BLOCK).any(|b| rms(b) > SILENT_RMS)
}

/// Mesmo algoritmo de `trimSilence` (limiar padrão `SILENCE_RMS`).
pub fn trim_silence(samples: &[f32]) -> Vec<f32> {
    trim_silence_with(samples, SILENCE_RMS)
}

pub fn trim_silence_with(samples: &[f32], thr: f32) -> Vec<f32> {
    let chunks: Vec<&[f32]> = samples.chunks(BLOCK).collect();
    let Some(first) = chunks.iter().position(|c| rms(c) > thr) else {
        return Vec::new();
    };
    let mut last = chunks.len() - 1;
    while rms(chunks[last]) <= thr {
        last -= 1;
    }
    let from = first.saturating_sub(TRIM_PAD);
    let to = (last + TRIM_PAD + 1).min(chunks.len());
    chunks[from..to].concat()
}

// ---------------------------------------------------------------- reamostragem

const RS_CHUNK: usize = 1024;
/// Faixa do ajuste fino de razão do reamostrador adaptativo (±1000 ppm).
const MAX_REL: f64 = 1.001;

/// Reamostrador mono em streaming com buffers pré-alocados.
/// Modo fixo (`new`, FFT): descarta o atraso inicial (`output_delay`), descarrega a cauda e trunca o
/// TOTAL para `round(entrada * to/from)`.
/// Modo adaptativo (`new_adjustable`, sinc): aceita `set_ratio_relative` (controle de deriva); como a razão
/// muda, não há comprimento nominal para truncar: `finish` só descarrega o que sobrou.
pub struct StreamResampler {
    inner: Option<Box<dyn VecResampler<f32>>>,
    adjustable: bool,
    in_buf: Vec<Vec<f32>>,
    out_buf: Vec<Vec<f32>>,
    pending: Vec<f32>,
    skip: usize,
    total_in: u64,
    emitted: u64,
    from: u32,
    to: u32,
    rel: f64,
}

impl StreamResampler {
    pub fn new(from: u32, to: u32) -> Result<Self> {
        Self::build(from, to, false)
    }

    pub fn new_adjustable(from: u32, to: u32) -> Result<Self> {
        Self::build(from, to, true)
    }

    fn build(from: u32, to: u32, adjustable: bool) -> Result<Self> {
        let mut s = Self {
            inner: None,
            adjustable,
            in_buf: vec![],
            out_buf: vec![],
            pending: Vec::with_capacity(RS_CHUNK * 4),
            skip: 0,
            total_in: 0,
            emitted: 0,
            from,
            to,
            rel: 1.0,
        };
        let ratio = to as f64 / from as f64;
        let r: Box<dyn VecResampler<f32>> = if adjustable {
            let p = SincInterpolationParameters {
                sinc_len: 128,
                f_cutoff: 0.95,
                oversampling_factor: 128,
                interpolation: SincInterpolationType::Linear,
                window: WindowFunction::BlackmanHarris2,
            };
            Box::new(SincFixedIn::<f32>::new(ratio, MAX_REL, p, RS_CHUNK, 1)?)
        } else if from == to {
            return Ok(s);
        } else {
            Box::new(FftFixedIn::<f32>::new(from as usize, to as usize, RS_CHUNK, 2, 1)?)
        };
        s.skip = r.output_delay();
        s.in_buf = vec![Vec::with_capacity(RS_CHUNK)];
        s.out_buf = r.output_buffer_allocate(true);
        s.inner = Some(r);
        Ok(s)
    }

    /// Ajuste fino da razão (1.0 = nominal). Só no modo adaptativo; limitado a ±1000 ppm.
    pub fn set_ratio_relative(&mut self, rel: f64) -> Result<()> {
        if !self.adjustable {
            return Ok(());
        }
        let rel = rel.clamp(1.0 / MAX_REL + 1e-9, MAX_REL - 1e-9);
        if let Some(r) = self.inner.as_mut() {
            r.set_resample_ratio_relative(rel, true)?;
        }
        self.rel = rel;
        Ok(())
    }

    /// Posição de saída em quadros (emitidos + o que já está na fila de entrada), na taxa de saída.
    pub fn out_position(&self) -> f64 {
        let ratio = self.to as f64 / self.from as f64 * if self.adjustable { self.rel } else { 1.0 };
        self.emitted as f64 + self.pending.len() as f64 * ratio
    }

    fn target(&self) -> u64 {
        (self.total_in as f64 * self.to as f64 / self.from as f64).round() as u64
    }

    fn push_out(&mut self, n: usize, out: &mut Vec<f32>) {
        let s = self.skip.min(n);
        self.skip -= s;
        out.extend_from_slice(&self.out_buf[0][s..n]);
        self.emitted += (n - s) as u64;
    }

    /// Acrescenta a saída em `out` (sem alocar quando a capacidade basta).
    pub fn process_into(&mut self, input: &[f32], out: &mut Vec<f32>) -> Result<()> {
        if self.inner.is_none() {
            out.extend_from_slice(input);
            self.total_in += input.len() as u64;
            self.emitted += input.len() as u64;
            return Ok(());
        }
        self.total_in += input.len() as u64;
        self.pending.extend_from_slice(input);
        loop {
            let need = self.inner.as_ref().unwrap().input_frames_next();
            if self.pending.len() < need {
                break;
            }
            self.in_buf[0].clear();
            self.in_buf[0].extend_from_slice(&self.pending[..need]);
            self.pending.drain(..need);
            let (_, n) = self.inner.as_mut().unwrap().process_into_buffer(&self.in_buf, &mut self.out_buf, None)?;
            self.push_out(n, out);
        }
        Ok(())
    }

    /// Descarrega o resto até cobrir o atraso e (modo fixo) trunca o total ao tamanho exato.
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<()> {
        if self.inner.is_none() || self.total_in == 0 {
            return Ok(());
        }
        let target = self.target();
        let before = out.len();
        if !self.pending.is_empty() {
            self.in_buf[0].clear();
            self.in_buf[0].extend_from_slice(&self.pending);
            self.pending.clear();
            let (_, n) = self.inner.as_mut().unwrap().process_partial_into_buffer(Some(&self.in_buf), &mut self.out_buf, None)?;
            self.push_out(n, out);
        }
        if self.adjustable {
            return Ok(());
        }
        for _ in 0..8 {
            if self.emitted >= target {
                break;
            }
            let (_, n) = self.inner.as_mut().unwrap().process_partial_into_buffer(None, &mut self.out_buf, None)?;
            self.push_out(n, out);
        }
        if self.emitted > target {
            let excess = ((self.emitted - target) as usize).min(out.len() - before);
            out.truncate(out.len() - excess);
            self.emitted = target;
        }
        Ok(())
    }
}

/// Reamostragem offline completa.
#[cfg(test)]
pub fn resample_mono(input: &[f32], from: u32, to: u32) -> Result<Vec<f32>> {
    let mut r = StreamResampler::new(from, to)?;
    let mut out = Vec::new();
    r.process_into(input, &mut out)?;
    r.finish(&mut out)?;
    Ok(out)
}

// ---------------------------------------------------------------- downmix

/// Média dos canais intercalados -> mono (loopback e arquivos).
#[cfg(test)]
pub fn downmix(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    interleaved.chunks_exact(channels).map(|f| f.iter().sum::<f32>() / channels as f32).collect()
}

/// Downmix para o microfone: usa o canal de maior energia (alguns arrays/headsets só preenchem
/// um canal e a média perderia 6 dB). Com histerese (2x) para não alternar de canal a cada bloco.
pub struct Downmixer {
    channels: usize,
    best: bool,
    cur: usize,
}

impl Downmixer {
    pub fn new(channels: usize, best: bool) -> Self {
        Self { channels: channels.max(1), best, cur: 0 }
    }
    pub fn process_into(&mut self, interleaved: &[f32], out: &mut Vec<f32>) {
        let ch = self.channels;
        if ch == 1 {
            out.extend_from_slice(interleaved);
            return;
        }
        if !self.best {
            out.extend(interleaved.chunks_exact(ch).map(|f| f.iter().sum::<f32>() / ch as f32));
            return;
        }
        let mut best = self.cur;
        let mut best_e = -1.0f32;
        let mut cur_e = 0.0f32;
        for c in 0..ch {
            let e: f32 = interleaved.iter().skip(c).step_by(ch).map(|x| x * x).sum();
            if c == self.cur {
                cur_e = e;
            }
            if e > best_e {
                best_e = e;
                best = c;
            }
        }
        if best != self.cur && best_e > 2.0 * cur_e {
            self.cur = best;
        }
        out.extend(interleaved.iter().skip(self.cur).step_by(ch));
    }
}

// ---------------------------------------------------------------- mixagem e normalização

/// Soma de duas amostras com ganho fixo (0,5–0,7): evita clipping sem saturar.
pub fn mix_frame(l: f32, r: f32, gain: f32) -> f32 {
    ((l + r) * gain).clamp(-1.0, 1.0)
}

/// Mixagem offline de duas trilhas (mic, sistema) em mono para a transcrição.
#[cfg(test)]
pub fn mix_tracks(mic: &[f32], sys: &[f32], gain: f32) -> Vec<f32> {
    let n = mic.len().max(sys.len());
    (0..n).map(|i| mix_frame(*mic.get(i).unwrap_or(&0.0), *sys.get(i).unwrap_or(&0.0), gain)).collect()
}

/// Piso absoluto de atividade (-60 dBFS): abaixo disso o bloco nunca conta como fala.
pub const ACTIVITY_FLOOR: f32 = 1e-3;

/// Mede o nível por bloco de 2048. "Ativo" = bloco acima de `max(ACTIVITY_FLOOR, 10% do bloco mais alto)`,
/// ou seja, relativo ao próprio sinal: fala baixa do mic cru (RMS < 0,006) ainda é medida e normalizada.
#[derive(Default)]
pub struct LevelMeter {
    blocks: Vec<(f32, f64, usize)>, // (rms, soma dos quadrados, tamanho)
    pub peak: f32,
}

impl LevelMeter {
    pub fn update(&mut self, block: &[f32]) {
        self.peak = block.iter().fold(self.peak, |m, x| m.max(x.abs()));
        let ss: f64 = block.iter().map(|x| (*x as f64) * (*x as f64)).sum();
        self.blocks.push((rms(block), ss, block.len()));
    }
    pub fn active_rms(&self) -> f32 {
        let loudest = self.blocks.iter().fold(0f32, |m, b| m.max(b.0));
        let thr = ACTIVITY_FLOOR.max(loudest * 0.1);
        let (mut ss, mut n) = (0f64, 0usize);
        for b in self.blocks.iter().filter(|b| b.0 > thr || (b.0 > ACTIVITY_FLOOR && b.0 >= loudest)) {
            ss += b.1;
            n += b.2;
        }
        if n == 0 {
            0.0
        } else {
            (ss / n as f64).sqrt() as f32
        }
    }
    pub fn gain(&self) -> f32 {
        agc_gain(self.active_rms(), self.peak)
    }
}

/// Ganho para levar o RMS ativo a -20 dBFS, com teto de +20 dB, piso 0,25 e sem estourar o pico.
pub fn agc_gain(active_rms: f32, peak: f32) -> f32 {
    if active_rms < ACTIVITY_FLOOR {
        return 1.0;
    }
    let target = 10f32.powf(TARGET_DBFS / 20.0);
    let mut g = (target / active_rms).clamp(MIN_GAIN, 10f32.powf(MAX_GAIN_DB / 20.0));
    if peak * g > 0.98 {
        g = 0.98 / peak;
    }
    g
}

pub fn normalize(samples: &mut [f32]) -> f32 {
    let mut m = LevelMeter::default();
    for b in samples.chunks(BLOCK) {
        m.update(b);
    }
    let g = m.gain();
    for s in samples.iter_mut() {
        *s = (*s * g).clamp(-1.0, 1.0);
    }
    g
}

/// Ditado: normaliza ANTES de cortar o silêncio, para que fala baixa do mic cru (RMS < 0,006)
/// não seja confundida com silêncio. Limite de duração: `MAX_DICTATION_SECS`.
pub fn prepare_dictation(samples: &[f32], do_normalize: bool) -> (Vec<f32>, f32) {
    let mut v = samples.to_vec();
    let g = if do_normalize { normalize(&mut v) } else { 1.0 };
    (trim_silence(&v), g)
}

pub const MAX_DICTATION_SECS: f64 = 600.0;

// ---------------------------------------------------------------- posicionamento por timestamp

/// Posiciona pacotes pela hora de captura (em amostras da taxa nativa). Lacuna maior que `tol`
/// vira zeros na posição certa; sobreposição maior que `tol` descarta o começo do pacote.
/// Dentro da tolerância (jitter) o pacote é só anexado.
pub struct TrackPlacer {
    pub pos: usize,
    pub tol: usize,
    pub gap: usize,
    pub dropped: usize,
}

impl TrackPlacer {
    /// `tol_ms`: descontinuidade mínima (lacuna/sobreposição) para agir; abaixo disso só anexa.
    pub fn with_tol_ms(rate: u32, tol_ms: u32) -> Self {
        Self { pos: 0, tol: (rate as u64 * tol_ms as u64 / 1000) as usize, gap: 0, dropped: 0 }
    }
    /// Retorna (posição da primeira amostra mantida, amostras descartadas do começo).
    pub fn place(&mut self, start: i64, samples: &[f32], out: &mut Vec<f32>) -> (usize, usize) {
        let diff = start - self.pos as i64;
        let mut skip = 0;
        if diff > self.tol as i64 {
            let z = diff as usize;
            out.resize(out.len() + z, 0.0);
            self.gap += z;
            self.pos += z;
        } else if diff < -(self.tol as i64) {
            skip = ((-diff) as usize).min(samples.len());
            self.dropped += skip;
        }
        let first = self.pos;
        out.extend_from_slice(&samples[skip..]);
        self.pos += samples.len() - skip;
        (first, skip)
    }
    pub fn pad_to(&mut self, target: usize, out: &mut Vec<f32>) {
        if target > self.pos {
            out.resize(out.len() + target - self.pos, 0.0);
            self.pos = target;
        }
    }
    pub fn set_rate(&mut self, old: u32, new: u32) {
        self.pos = (self.pos as f64 * new as f64 / old as f64).round() as usize;
        self.tol = (self.tol as f64 * new as f64 / old as f64) as usize;
    }
}

/// Duas trilhas 16 kHz alinhadas; saída intercalada L=mic, R=sistema.
#[derive(Default)]
pub struct DualTrack {
    pub mic: VecDeque<f32>,
    pub sys: VecDeque<f32>,
}

impl DualTrack {
    /// Emite os quadros disponíveis em ambas as trilhas; com `flush`, completa a menor com zeros.
    pub fn drain_into(&mut self, flush: bool, out: &mut Vec<f32>) -> usize {
        let n = if flush { self.mic.len().max(self.sys.len()) } else { self.mic.len().min(self.sys.len()) };
        for _ in 0..n {
            out.push(self.mic.pop_front().unwrap_or(0.0));
            out.push(self.sys.pop_front().unwrap_or(0.0));
        }
        n
    }
}


// ---------------------------------------------------------------- relógio mestre e deriva

/// Limite de descontinuidade real (reabertura, overrun): acima disso zeros/descarte; abaixo, só deriva.
pub const JUMP_TOL_S: f64 = 0.100;

/// Regressão linear com esquecimento exponencial: hora de captura (s) -> posição na trilha do mic (s).
/// A inclinação (1 ± ppm) é a razão entre o relógio do mic e o QPC.
pub struct ClockMap {
    lambda: f64,
    x0: Option<f64>,
    sw: f64,
    sx: f64,
    sy: f64,
    sxx: f64,
    sxy: f64,
}

impl ClockMap {
    /// `window_obs`: nº de observações da janela efetiva (pacotes de 10 ms: 12000 = 2 min).
    pub fn new(window_obs: f64) -> Self {
        Self { lambda: 1.0 - 1.0 / window_obs, x0: None, sw: 0.0, sx: 0.0, sy: 0.0, sxx: 0.0, sxy: 0.0 }
    }
    pub fn observe(&mut self, t_s: f64, pos_s: f64) {
        let x = t_s - *self.x0.get_or_insert(t_s);
        let l = self.lambda;
        self.sw = l * self.sw + 1.0;
        self.sx = l * self.sx + x;
        self.sy = l * self.sy + pos_s;
        self.sxx = l * self.sxx + x * x;
        self.sxy = l * self.sxy + x * pos_s;
    }
    /// Posição prevista na trilha do mic para o instante `t_s`. `None` até haver observações.
    pub fn predict(&self, t_s: f64) -> Option<f64> {
        let x0 = self.x0?;
        if self.sw < 1.0 {
            return None;
        }
        let (xm, ym) = (self.sx / self.sw, self.sy / self.sw);
        let var = self.sxx / self.sw - xm * xm;
        let mut a = 1.0;
        if var > 1.0 {
            a = ((self.sxy / self.sw - xm * ym) / var).clamp(1.0 - 1e-3, 1.0 + 1e-3);
        }
        Some(ym + a * ((t_s - x0) - xm))
    }
}

/// Controlador PI da razão do reamostrador (erro em segundos -> ajuste relativo, limitado em ±`max`).
pub struct PiCtl {
    i: f64,
    pub kp: f64,
    pub ki: f64,
    pub max: f64,
}

impl Default for PiCtl {
    fn default() -> Self {
        Self { i: 0.0, kp: 0.05, ki: 0.0005, max: 600e-6 }
    }
}

impl PiCtl {
    /// `e_s` > 0: o loopback está ATRASADO em relação ao mic -> razão sobe (produz mais saída por entrada).
    pub fn update(&mut self, e_s: f64, dt_s: f64) -> f64 {
        self.i = (self.i + self.ki * e_s * dt_s).clamp(-self.max, self.max);
        1.0 + (self.kp * e_s + self.i).clamp(-self.max, self.max)
    }
}

/// Decisão por pacote do loopback seguindo o mic.
#[derive(Debug, PartialEq)]
pub enum Follow {
    /// Dentro da tolerância: só ajusta a razão.
    Rel(f64),
    /// Salto real: insere N amostras (taxa nativa) de zeros antes do pacote.
    Zeros(usize),
    /// Salto real: descarta N amostras (taxa nativa) do começo do pacote.
    Drop(usize),
}

pub struct FollowerSync {
    pub ctl: PiCtl,
    pub gap: usize,
    pub dropped: usize,
}

#[allow(clippy::derivable_impls)]
impl Default for FollowerSync {
    fn default() -> Self {
        Self { ctl: PiCtl::default(), gap: 0, dropped: 0 }
    }
}

impl FollowerSync {
    /// `pred_s`: posição desejada (domínio do mic) do começo do pacote; `out_pos_s`: onde a saída do
    /// loopback está agora; `len`: amostras nativas do pacote; `rate`: taxa nativa.
    pub fn step(&mut self, pred_s: f64, out_pos_s: f64, len: usize, rate: u32) -> Follow {
        let e = pred_s - out_pos_s;
        if e > JUMP_TOL_S {
            let n = (e * rate as f64) as usize;
            self.gap += n;
            return Follow::Zeros(n);
        }
        if e < -JUMP_TOL_S {
            let n = ((-e * rate as f64) as usize).min(len);
            self.dropped += n;
            return Follow::Drop(n);
        }
        Follow::Rel(self.ctl.update(e, len as f64 / rate as f64))
    }
}

/// Decide se um slot deve reabrir quando o Windows troca o dispositivo padrão.
/// `flow_capture`: o fluxo que mudou é captura (senão, renderização); `console`: papel eConsole
/// (os outros papéis disparam o mesmo evento e seriam reaberturas redundantes).
pub fn follows_default_change(kind_is_mic: bool, spec_is_default: bool, flow_capture: bool, console: bool) -> bool {
    console && spec_is_default && kind_is_mic == flow_capture
}
// ---------------------------------------------------------------- WAV

pub fn to_i16(s: f32) -> i16 {
    let s = s.clamp(-1.0, 1.0);
    // Igual ao encodeWav do JS: negativo * 0x8000, positivo * 0x7fff.
    (if s < 0.0 { s * 32768.0 } else { s * 32767.0 }) as i16
}

/// Gravador WAV PCM16 incremental (nada fica na RAM).
pub struct WavSink {
    w: hound::WavWriter<BufWriter<std::fs::File>>,
    pub samples: u64,
}

impl WavSink {
    pub fn create(path: &str, channels: u16, rate: u32) -> Result<Self> {
        let spec = hound::WavSpec { channels, sample_rate: rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        Ok(Self { w: hound::WavWriter::create(path, spec)?, samples: 0 })
    }
    pub fn write(&mut self, samples: &[f32]) -> Result<()> {
        for &s in samples {
            self.w.write_sample(to_i16(s))?;
        }
        self.samples += samples.len() as u64;
        Ok(())
    }
    pub fn finalize(self) -> Result<u64> {
        self.w.finalize()?;
        Ok(self.samples)
    }
}

/// Sempre escreve o arquivo, mesmo vazio.
pub fn write_wav_file(path: &str, samples: &[f32]) -> Result<()> {
    let mut s = WavSink::create(path, 1, SAMPLE_RATE)?;
    s.write(samples)?;
    s.finalize()?;
    Ok(())
}

fn read_f32_chunk(it: &mut impl Iterator<Item = hound::Result<i16>>, n: usize, buf: &mut Vec<f32>) -> Result<()> {
    buf.clear();
    for s in it.by_ref().take(n) {
        buf.push(s? as f32 / 32768.0);
    }
    Ok(())
}

fn measure(inp: &str, channels: u16) -> Result<Vec<LevelMeter>> {
    let mut rd = hound::WavReader::open(inp)?;
    if rd.spec().channels != channels {
        return Err(anyhow!("esperava {channels} canal(is)"));
    }
    let ch = channels as usize;
    let mut meters: Vec<LevelMeter> = (0..ch).map(|_| LevelMeter::default()).collect();
    let mut it = rd.samples::<i16>();
    let (mut buf, mut lane) = (Vec::with_capacity(BLOCK * ch), Vec::with_capacity(BLOCK));
    loop {
        read_f32_chunk(&mut it, BLOCK * ch, &mut buf)?;
        if buf.is_empty() {
            break;
        }
        for (c, m) in meters.iter_mut().enumerate() {
            lane.clear();
            lane.extend(buf.iter().skip(c).step_by(ch));
            m.update(&lane);
        }
    }
    Ok(meters)
}

/// Normaliza um WAV mono em duas passadas em streaming. Retorna o ganho aplicado.
pub fn normalize_wav_file(inp: &str, out: &str) -> Result<f32> {
    let g = measure(inp, 1)?[0].gain();
    let mut rd = hound::WavReader::open(inp)?;
    let rate = rd.spec().sample_rate;
    let mut it = rd.samples::<i16>();
    let mut sink = WavSink::create(out, 1, rate)?;
    let mut buf = Vec::with_capacity(BLOCK);
    loop {
        read_f32_chunk(&mut it, BLOCK, &mut buf)?;
        if buf.is_empty() {
            break;
        }
        buf.iter_mut().for_each(|s| *s *= g);
        sink.write(&buf)?;
    }
    sink.finalize()?;
    Ok(g)
}

/// Mixa um WAV estéreo (L=mic, R=sistema) em mono em streaming. Com `per_track`, cada trilha é normalizada
/// separadamente (ganho próprio) ANTES da soma, para que um lado muito mais baixo não suma na mixagem.
/// Retorna os ganhos (L, R).
pub fn mix_stereo_wav_to_mono(inp: &str, out: &str, gain: f32, per_track: bool) -> Result<(f32, f32)> {
    let (gl, gr) = if per_track {
        let m = measure(inp, 2)?;
        (m[0].gain(), m[1].gain())
    } else {
        (1.0, 1.0)
    };
    let mut rd = hound::WavReader::open(inp)?;
    let mut sink = WavSink::create(out, 1, rd.spec().sample_rate)?;
    let mut it = rd.samples::<i16>();
    let mut buf = Vec::with_capacity(BLOCK * 2);
    let mut mono = Vec::with_capacity(BLOCK);
    loop {
        read_f32_chunk(&mut it, BLOCK * 2, &mut buf)?;
        if buf.is_empty() {
            break;
        }
        mono.clear();
        mono.extend(buf.as_chunks::<2>().0.iter().map(|[l, r]| mix_frame(*l * gl, *r * gr, gain)));
        sink.write(&mono)?;
    }
    sink.finalize()?;
    Ok((gl, gr))
}

#[cfg(test)]
pub fn encode_wav_bytes(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>> {
    let mut cur = std::io::Cursor::new(Vec::new());
    let spec = hound::WavSpec { channels: 1, sample_rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut wr = hound::WavWriter::new(&mut cur, spec)?;
    for &s in samples {
        wr.write_sample(to_i16(s))?;
    }
    wr.finalize()?;
    Ok(cur.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, sr: u32, secs: f32, amp: f32) -> Vec<f32> {
        (0..(sr as f32 * secs) as usize)
            .map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / sr as f32).sin())
            .collect()
    }

    fn tmp(name: &str) -> String {
        std::env::temp_dir().join(format!("stoa_poc_{}_{name}", std::process::id())).to_string_lossy().into_owned()
    }

    #[test]
    fn rms_of_sine() {
        let s = sine(440.0, 16000, 1.0, 0.5);
        assert!((rms(&s) - 0.5 / 2f32.sqrt()).abs() < 1e-3);
        assert_eq!(rms(&[]), 0.0);
    }

    #[test]
    fn resample_exact_length_many_rates() {
        for &(from, n) in &[(48000u32, 100_000usize), (44100, 132_517), (8000, 12_345), (22050, 7_777), (96000, 50_001), (48000, 100)] {
            let s = sine(300.0, from, n as f32 / from as f32, 0.5);
            let o = resample_mono(&s, from, 16000).unwrap();
            let want = (s.len() as f64 * 16000.0 / from as f64).round() as i64;
            assert!((o.len() as i64 - want).abs() <= 1, "{from}: {} vs {want}", o.len());
        }
    }

    #[test]
    fn resample_phase_alignment() {
        // seno de 1 kHz: um atraso de 1 amostra daria erro rms ~0,39
        let s = sine(1000.0, 44100, 1.0, 0.5);
        let o = resample_mono(&s, 44100, 16000).unwrap();
        let err: f32 = (1000..o.len() - 1000)
            .map(|i| {
                let ideal = 0.5 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 16000.0).sin();
                (o[i] - ideal).powi(2)
            })
            .sum::<f32>()
            / (o.len() - 2000) as f32;
        assert!(err.sqrt() < 0.02, "erro rms {}", err.sqrt());
    }

    #[test]
    fn resample_impulse_position() {
        let mut s = vec![0.0f32; 48000];
        s[4800] = 1.0;
        let o = resample_mono(&s, 48000, 16000).unwrap();
        let (idx, _) = o.iter().enumerate().max_by(|a, b| a.1.abs().partial_cmp(&b.1.abs()).unwrap()).unwrap();
        assert!((idx as i64 - 1600).abs() <= 1, "pico em {idx}");
    }

    #[test]
    fn resample_streaming_irregular_chunks_matches_offline() {
        let s = sine(500.0, 44100, 2.0, 0.4);
        let off = resample_mono(&s, 44100, 16000).unwrap();
        let mut r = StreamResampler::new(44100, 16000).unwrap();
        let mut o = Vec::new();
        let mut i = 0;
        let mut k = 1;
        while i < s.len() {
            let n = (k * 37 % 900 + 1).min(s.len() - i);
            r.process_into(&s[i..i + n], &mut o).unwrap();
            i += n;
            k += 1;
        }
        r.finish(&mut o).unwrap();
        assert_eq!(o.len(), off.len());
        let d = o.iter().zip(&off).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(d < 1e-3, "{d}");
    }

    #[test]
    fn resample_same_rate_is_identity() {
        let s = sine(300.0, 16000, 0.1, 0.3);
        assert_eq!(resample_mono(&s, 16000, 16000).unwrap(), s);
    }

    #[test]
    fn trim_silence_only_silence_is_empty() {
        assert!(trim_silence(&vec![0.0; 40000]).is_empty());
        assert!(trim_silence(&[]).is_empty());
    }

    #[test]
    fn trim_silence_keeps_margin() {
        let mut v = vec![0.0; BLOCK * 10];
        v.extend(sine(440.0, 16000, 1.0, 0.5)[..BLOCK * 3].to_vec());
        v.extend(vec![0.0; BLOCK * 10]);
        let t = trim_silence(&v);
        assert_eq!(t.len(), BLOCK * (3 + 2 * TRIM_PAD));
        assert!(rms(&t[..BLOCK]) <= SILENCE_RMS);
    }

    #[test]
    fn trim_silence_margin_clamped_at_edges() {
        let mut v = sine(440.0, 16000, 1.0, 0.5)[..BLOCK].to_vec();
        v.extend(vec![0.0; BLOCK * 5]);
        assert_eq!(trim_silence(&v).len(), BLOCK * (1 + TRIM_PAD));
    }

    #[test]
    fn zero_detection_matches_overlay_block_rms() {
        assert!(is_all_zero(&vec![0.0; 11200]));
        assert!(is_all_zero(&[]));
        // um clique isolado de pico 0,01 num bloco de 2048 tem RMS ~2e-4 > 1e-4: não é "zero"
        let mut v = vec![0.0; 11200];
        v[5000] = 0.01;
        assert!(!is_all_zero(&v));
        // ruído abaixo de 1e-4 de RMS ainda conta como mudo (o pico por amostra diria o contrário)
        let w = vec![5e-5f32; 11200];
        assert!(is_all_zero(&w));
    }

    #[test]
    fn mix_gain_no_saturation() {
        assert!((mix_frame(0.2, 0.3, 0.6) - 0.3).abs() < 1e-6);
        assert!(mix_frame(1.0, 1.0, 0.6) <= 1.0);
        assert!((mix_frame(0.5, 0.5, 0.5) - 0.5).abs() < 1e-6);
        let m = mix_tracks(&[0.1; 4], &[0.2; 2], 0.5);
        assert_eq!(m.len(), 4);
        assert!((m[0] - 0.15).abs() < 1e-6 && (m[3] - 0.05).abs() < 1e-6);
    }

    #[test]
    fn downmix_average_and_best_channel() {
        assert_eq!(downmix(&[1.0, 0.0, 0.5, 0.5], 2), vec![0.5, 0.5]);
        // canal esquerdo mudo, direito com sinal: usa o direito (nível cheio, não pela metade)
        let inter: Vec<f32> = (0..400).flat_map(|i| [0.0, if i % 2 == 0 { 0.4 } else { -0.4 }]).collect();
        let mut d = Downmixer::new(2, true);
        let mut o = Vec::new();
        d.process_into(&inter, &mut o);
        assert!((rms(&o) - 0.4).abs() < 1e-5);
        // histerese: canal 0 só ganha com mais de 2x a energia do atual
        let mut d = Downmixer::new(2, true);
        let mut o = Vec::new();
        d.process_into(&[0.5, 0.4, 0.5, 0.4], &mut o);
        assert_eq!(o, vec![0.5, 0.5]);
        d.process_into(&[0.4, 0.5, 0.4, 0.5], &mut o); // 1,56x: mantém o canal 0
        assert_eq!(&o[2..], &[0.4, 0.4]);
        let mut avg = Downmixer::new(2, false);
        let mut o = Vec::new();
        avg.process_into(&[1.0, 0.0], &mut o);
        assert_eq!(o, vec![0.5]);
    }

    #[test]
    fn agc_targets_minus_20_dbfs_with_ceiling() {
        let mut s = sine(300.0, 16000, 1.0, 0.05); // ~-31 dBFS
        let g = normalize(&mut s);
        assert!(g > 1.0 && g <= 10.0);
        assert!((rms(&s) - 0.1).abs() < 0.01, "{}", rms(&s));
        // sinal muito baixo: respeita o teto de +20 dB
        let mut q = sine(300.0, 16000, 1.0, 0.01);
        let g = normalize(&mut q);
        assert!((g - 10.0).abs() < 1e-3, "{g}");
        // silêncio: sem ganho
        let mut z = vec![0.0f32; 4096];
        assert_eq!(normalize(&mut z), 1.0);
        // pico protegido
        assert!(agc_gain(0.05, 0.9) * 0.9 <= 0.98 + 1e-6);
    }

    #[test]
    fn placer_gap_becomes_zeros_at_right_place() {
        let mut p = TrackPlacer::with_tol_ms(48000, 10);
        let mut o = Vec::new();
        p.place(0, &[1.0; 480], &mut o);
        p.place(480 + 4800, &[1.0; 480], &mut o); // 100 ms de lacuna
        assert_eq!(o.len(), 480 + 4800 + 480);
        assert_eq!(o[480], 0.0);
        assert_eq!(o[480 + 4800], 1.0);
        assert_eq!(p.gap, 4800);
    }

    #[test]
    fn placer_overlap_dropped_and_jitter_tolerated() {
        let mut p = TrackPlacer::with_tol_ms(48000, 10);
        let mut o = Vec::new();
        p.place(0, &[1.0; 480], &mut o);
        p.place(480 - 100, &[1.0; 480], &mut o); // 100 < tol(480): anexa
        assert_eq!(o.len(), 960);
        p.place(960 - 1000, &[1.0; 480], &mut o); // sobreposição de 1000: descarta o pacote inteiro
        assert_eq!(o.len(), 960);
        assert_eq!(p.dropped, 480);
        p.pad_to(2000, &mut o);
        assert_eq!(o.len(), 2000);
    }

    #[test]
    fn placer_drift_fast_clock_stays_aligned() {
        // relógio do dispositivo 0,5% rápido: cada pacote de 480 amostras cobre 9,95 ms reais
        let mut p = TrackPlacer::with_tol_ms(48000, 10);
        let mut o = Vec::new();
        let real_per_pkt = 480.0 / 1.005;
        for k in 0..2000 {
            let start = (k as f64 * real_per_pkt).round() as i64;
            p.place(start, &[0.1; 480], &mut o);
        }
        let real_total = (2000.0 * real_per_pkt) as i64;
        assert!((o.len() as i64 - real_total).abs() < 480 + 480, "len {} real {}", o.len(), real_total);
        assert!(p.dropped > 0);
    }

    #[test]
    fn placer_drift_slow_clock_and_gaps_stay_aligned() {
        // relógio 0,5% lento + lacuna de 1 s (loopback em silêncio) no meio
        let mut p = TrackPlacer::with_tol_ms(48000, 10);
        let mut o = Vec::new();
        let real_per_pkt = 480.0 / 0.995;
        for k in 0..1000 {
            let mut t = k as f64 * real_per_pkt;
            if k >= 500 {
                t += 48000.0; // 1 s sem pacotes
            }
            p.place(t.round() as i64, &[0.1; 480], &mut o);
        }
        let real_total = (1000.0 * real_per_pkt + 48000.0) as i64;
        assert!((o.len() as i64 - real_total).abs() < 1000, "len {} real {}", o.len(), real_total);
        assert!(p.gap >= 48000);
    }

    #[test]
    fn dual_track_interleaves_and_flushes() {
        let mut d = DualTrack::default();
        d.mic.extend([0.1, 0.2, 0.3]);
        d.sys.extend([0.9]);
        let mut out = Vec::new();
        assert_eq!(d.drain_into(false, &mut out), 1);
        assert_eq!(out, vec![0.1, 0.9]);
        assert_eq!(d.drain_into(true, &mut out), 2);
        assert_eq!(out, vec![0.1, 0.9, 0.2, 0.0, 0.3, 0.0]);
    }

    #[test]
    fn wav_roundtrip_and_empty_and_clamp() {
        let s = sine(440.0, 16000, 0.5, 0.5);
        let bytes = encode_wav_bytes(&s, 16000).unwrap();
        assert_eq!(bytes.len(), 44 + s.len() * 2);
        let mut rd = hound::WavReader::new(std::io::Cursor::new(bytes)).unwrap();
        let sp = rd.spec();
        assert_eq!((sp.channels, sp.sample_rate, sp.bits_per_sample), (1, 16000, 16));
        let back: Vec<i16> = rd.samples::<i16>().map(|x| x.unwrap()).collect();
        assert!((back[10] as f32 / 32767.0 - s[10]).abs() < 1e-3);
        assert_eq!(encode_wav_bytes(&[], 16000).unwrap().len(), 44);
        assert_eq!((to_i16(2.0), to_i16(-2.0)), (32767, -32768));
    }

    #[test]
    fn streaming_files_mix_and_normalize() {
        let st = tmp("st.wav");
        let mix = tmp("mix.wav");
        let nrm = tmp("nrm.wav");
        let mic = sine(300.0, 16000, 1.0, 0.1);
        let sys = sine(500.0, 16000, 1.0, 0.1);
        let mut s = WavSink::create(&st, 2, 16000).unwrap();
        let inter: Vec<f32> = mic.iter().zip(&sys).flat_map(|(a, b)| [*a, *b]).collect();
        s.write(&inter).unwrap();
        s.finalize().unwrap();
        mix_stereo_wav_to_mono(&st, &mix, MIX_GAIN, true).unwrap();
        let g = normalize_wav_file(&mix, &nrm).unwrap();
        let rd = hound::WavReader::open(&nrm).unwrap();
        assert_eq!(rd.spec().channels, 1);
        assert_eq!(rd.len() as usize, 16000);
        let v: Vec<f32> = hound::WavReader::open(&nrm).unwrap().samples::<i16>().map(|x| x.unwrap() as f32 / 32768.0).collect();
        assert!((rms(&v) - 0.1).abs() < 0.015, "rms {} ganho {g}", rms(&v));
        for p in [st, mix, nrm] {
            let _ = std::fs::remove_file(p);
        }
    }

    // ------------------------------------------------ deriva, ditado baixo, trilhas, padrão

    /// Simula `hours` de reunião: mic contíguo (relógio +dm), loopback (relógio +dl), timestamps QPC
    /// com jitter de ±0,5 ms e âncora do loopback 3 ms errada. Retorna (lacunas, descartes, erro máx
    /// depois de 10 min, erro final), em amostras nativas / segundos.
    fn simulate_drift(dm: f64, dl: f64, hours: f64) -> (usize, usize, f64, f64) {
        let (rate, pkt) = (48000u32, 480usize);
        let dur = 0.01; // s de áudio por pacote
        let total_pk = (hours * 3600.0 / dur) as usize;
        let mut seed = 12345u64;
        let mut jit = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as f64 / (1u64 << 31) as f64 - 0.5) * 1e-3
        };
        let mut map = ClockMap::new(12000.0);
        let mut fs = FollowerSync::default();
        let (mut k, mut j) = (0usize, 0usize);
        let mut out_pos = 0.0f64;
        let mut max_e = 0.0f64;
        let mut last_e = 0.0f64;
        while k < total_pk || j < total_pk {
            let t_mic = k as f64 * dur / (1.0 + dm);
            let t_sys = j as f64 * dur / (1.0 + dl);
            if k < total_pk && (j >= total_pk || t_mic <= t_sys) {
                map.observe(t_mic + jit(), k as f64 * dur); // mic contíguo: posição = nº de pacotes
                k += 1;
            } else if j < total_pk {
                let t = t_sys + 0.003 + jit();
                let pred = map.predict(t).unwrap_or(t);
                last_e = pred - out_pos; // erro ANTES de avançar o pacote (o de regime é ~0)
                match fs.step(pred, out_pos, pkt, rate) {
                    Follow::Rel(r) => out_pos += dur * r,
                    Follow::Zeros(n) => out_pos += n as f64 / rate as f64 + dur,
                    Follow::Drop(n) => out_pos += dur - n as f64 / rate as f64,
                }
                if t_sys > 600.0 {
                    max_e = max_e.max(last_e.abs());
                }
                j += 1;
            }
        }
        (fs.gap, fs.dropped, max_e, last_e)
    }

    #[test]
    fn drift_4h_plus_minus_200ppm_needs_no_drop_or_pad() {
        for &(dm, dl) in &[(200e-6, -200e-6), (-200e-6, 200e-6), (200e-6, 200e-6), (0.0, -200e-6), (-200e-6, 0.0)] {
            let (gap, dropped, max_e, last_e) = simulate_drift(dm, dl, 4.0);
            assert_eq!((gap, dropped), (0, 0), "mic {dm} sys {dl}: lacunas/descartes inesperados");
            assert!(max_e < 0.02, "mic {dm} sys {dl}: erro máx {max_e}");
            assert!(last_e.abs() < 0.01, "mic {dm} sys {dl}: erro final {last_e}");
        }
    }

    #[test]
    fn follower_real_jumps_still_gap_or_drop() {
        let mut f = FollowerSync::default();
        assert_eq!(f.step(10.5, 10.0, 480, 48000), Follow::Zeros(24000)); // 0,5 s de lacuna
        assert_eq!(f.step(10.0, 10.5, 480, 48000), Follow::Drop(480));
        assert!(matches!(f.step(10.01, 10.0, 480, 48000), Follow::Rel(r) if r > 1.0)); // atrasado: acelera
        assert!(matches!(f.step(10.0, 10.01, 480, 48000), Follow::Rel(r) if r < 1.0));
        assert_eq!((f.gap, f.dropped), (24000, 480));
    }

    #[test]
    fn clock_map_estimates_slope_and_offset() {
        let mut m = ClockMap::new(12000.0);
        for k in 0..60_000 {
            let t = k as f64 * 0.01;
            m.observe(t + ((k * 7919) % 100) as f64 * 1e-5 - 5e-4, 5.0 + t * 1.0002);
        }
        let t = 700.0;
        let want = 5.0 + t * 1.0002;
        assert!((m.predict(t).unwrap() - want).abs() < 0.002, "{} vs {want}", m.predict(t).unwrap());
        assert!(ClockMap::new(100.0).predict(1.0).is_none());
    }

    #[test]
    fn quiet_dictation_is_not_trimmed_away() {
        // fala baixa do mic cru: RMS 0,0042 < SILENCE_RMS (0,006) -> o corte antigo apagaria tudo
        let mut v = vec![0.0f32; BLOCK * 4];
        v.extend(sine(300.0, 16000, 1.0, 0.006));
        v.extend(vec![0.0f32; BLOCK * 4]);
        assert!(rms(&sine(300.0, 16000, 1.0, 0.006)) < SILENCE_RMS);
        assert!(trim_silence(&v).is_empty(), "o corte sem normalizar remove a fala (comportamento antigo)");
        let (s, g) = prepare_dictation(&v, true);
        assert!(g > 5.0, "ganho {g}");
        assert!(s.len() >= 16000 && s.len() < v.len());
        assert!(rms(&s[BLOCK..s.len() - BLOCK]) > 0.03);
        // só ruído muito baixo continua sendo silêncio
        let noise: Vec<f32> = (0..32000).map(|i| 3e-4 * ((i * 7919 % 200) as f32 / 100.0 - 1.0)).collect();
        assert!(prepare_dictation(&noise, true).0.is_empty());
    }

    #[test]
    fn meeting_tracks_normalized_separately() {
        let (st, mix) = (tmp("st2.wav"), tmp("mix2.wav"));
        let l = sine(300.0, 16000, 1.0, 0.005); // mic baixo
        let r = sine(500.0, 16000, 1.0, 0.4); // sistema alto
        let mut s = WavSink::create(&st, 2, 16000).unwrap();
        let inter: Vec<f32> = l.iter().zip(&r).flat_map(|(a, b)| [*a, *b]).collect();
        s.write(&inter).unwrap();
        s.finalize().unwrap();
        let (gl, gr) = mix_stereo_wav_to_mono(&st, &mix, MIX_GAIN, true).unwrap();
        assert!(gl > 8.0 && gr < 0.5, "gl {gl} gr {gr}");
        // sem normalizar por trilha o mic ficaria ~80x abaixo do sistema na mixagem
        let (g1, g2) = mix_stereo_wav_to_mono(&st, &mix, MIX_GAIN, false).unwrap();
        assert_eq!((g1, g2), (1.0, 1.0));
        for p in [st, mix] {
            let _ = std::fs::remove_file(p);
        }
    }

    #[test]
    fn default_device_change_decision() {
        // (mic?, spec padrão?, fluxo captura?, console?)
        assert!(follows_default_change(true, true, true, true));
        assert!(follows_default_change(false, true, false, true)); // loopback segue a renderização
        assert!(!follows_default_change(true, true, false, true)); // mic ignora mudança de saída
        assert!(!follows_default_change(false, true, true, true)); // loopback ignora mudança de captura
        assert!(!follows_default_change(true, false, true, true)); // mic fixado não segue
        assert!(!follows_default_change(true, true, true, false)); // outros papéis: redundantes
    }
}
