//! Captura WASAPI via cpal. Arquitetura:
//!  - Uma THREAD DE ÁUDIO dona de todos os streams (e do cache de dispositivos), comandada por canal.
//!  - O callback de tempo real só converte o formato para f32 e escreve num ring buffer SPSC (rtrb)
//!    junto com um pacote de metadados (timestamp de captura, nº de quadros). Sem alocação nem lock.
//!  - Downmix, posicionamento por timestamp, reamostragem e mixagem rodam na thread consumidora.
use crate::dsp::{self, ClockMap, DualTrack, Downmixer, Follow, FollowerSync, StreamResampler, TrackPlacer, WavSink, SAMPLE_RATE};
use anyhow::{anyhow, bail, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, FromSample, InputCallbackInfo, Sample, SizedSample, StreamInstant};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Mic,
    Loopback,
}

static EPOCH: OnceLock<Instant> = OnceLock::new();
/// Relógio comum (ns desde a primeira chamada) para alinhar fontes diferentes.
pub fn now_ns() -> i64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as i64
}

#[derive(Clone, Copy)]
pub struct Packet {
    pub t_ns: i64,
    pub frames: u32,
}

/// Lado consumidor de um stream aberto.
pub struct Link {
    cons: rtrb::Consumer<f32>,
    meta: rtrb::Consumer<Packet>,
    pub rate: u32,
    pub channels: usize,
    overruns: Arc<AtomicU64>,
}

// ------------------------------------------------------------------ dispositivos

pub struct DevEntry {
    pub id: String,
    pub name: String,
    pub dev: Device,
}

fn describe(d: &Device) -> (String, String) {
    (
        d.id().map(|i| i.to_string()).unwrap_or_else(|_| "?".into()),
        d.description().map(|d| d.name().to_string()).unwrap_or_else(|_| "?".into()),
    )
}

/// Casamento: id exato, nome exato, nome contendo (sem diferenciar caixa ASCII).
pub fn match_device(entries: &[(String, String)], spec: &str) -> Option<usize> {
    let low = spec.to_lowercase();
    entries
        .iter()
        .position(|(id, _)| id.eq_ignore_ascii_case(spec))
        .or_else(|| entries.iter().position(|(_, n)| n.to_lowercase() == low))
        .or_else(|| entries.iter().position(|(_, n)| n.to_lowercase().contains(&low)))
}

#[derive(Default)]
struct Cache {
    inputs: Vec<DevEntry>,
    outputs: Vec<DevEntry>,
    default_in: Option<String>,
    default_out: Option<String>,
    loaded: bool,
}

impl Cache {
    fn refresh(&mut self) {
        let host = cpal::default_host();
        let conv = |it: Result<Vec<Device>, _>| -> Vec<DevEntry> {
            it.unwrap_or_default()
                .into_iter()
                .map(|dev| {
                    let (id, name) = describe(&dev);
                    DevEntry { id, name, dev }
                })
                .collect()
        };
        self.inputs = conv(host.input_devices().map(|i| i.collect::<Vec<_>>()));
        self.outputs = conv(host.output_devices().map(|i| i.collect::<Vec<_>>()));
        self.default_in = host.default_input_device().map(|d| describe(&d).0);
        self.default_out = host.default_output_device().map(|d| describe(&d).0);
        self.loaded = true;
    }

    fn find(list: &[DevEntry], spec: &str) -> Option<Device> {
        let keys: Vec<(String, String)> = list.iter().map(|e| (e.id.clone(), e.name.clone())).collect();
        match_device(&keys, spec).map(|i| list[i].dev.clone())
    }

    /// Resolve o dispositivo; `bool` = caiu no padrão porque o pedido sumiu.
    fn resolve(&mut self, kind: Kind, spec: Option<&str>) -> Result<(Device, bool)> {
        if !self.loaded {
            self.refresh();
        }
        let host = cpal::default_host();
        let spec = spec.filter(|s| !s.is_empty() && *s != "default");
        match kind {
            Kind::Mic => {
                if let Some(s) = spec {
                    if let Some(d) = Self::find(&self.inputs, s) {
                        return Ok((d, false));
                    }
                    self.refresh(); // pode ter sido plugado depois do cache
                    if let Some(d) = Self::find(&self.inputs, s) {
                        return Ok((d, false));
                    }
                }
                let d = host.default_input_device().ok_or_else(|| anyhow!("sem microfone padrão"))?;
                Ok((d, spec.is_some()))
            }
            Kind::Loopback => {
                if let Some(s) = spec {
                    if let Some(d) = Self::find(&self.outputs, s) {
                        return Ok((d, false));
                    }
                }
                let d = host.default_output_device().ok_or_else(|| anyhow!("sem saída padrão"))?;
                Ok((d, spec.is_some()))
            }
        }
    }
}

// ------------------------------------------------------------------ stream

#[allow(clippy::too_many_arguments)]
fn build<T>(
    dev: &Device,
    cfg: &cpal::StreamConfig,
    mut prod: rtrb::Producer<f32>,
    mut meta: rtrb::Producer<Packet>,
    dead: Arc<AtomicBool>,
    overruns: Arc<AtomicU64>,
) -> Result<cpal::Stream>
where
    T: SizedSample + 'static,
    f32: FromSample<T>,
{
    let ch = cfg.channels as usize;
    let mut first: Option<(StreamInstant, i64)> = None;
    let stream = dev.build_input_stream(
        cfg,
        move |data: &[T], info: &InputCallbackInfo| {
            // RT-safe: sem alocação, sem lock; só timestamp, conversão de formato e cópia para o ring.
            let ts = info.timestamp();
            let (c0, wall0) = first
                .get_or_insert_with(|| {
                    let lat = ts.callback.duration_since(&ts.capture).unwrap_or_default();
                    (ts.capture, now_ns() - lat.as_nanos() as i64)
                })
                .to_owned();
            let t_ns = wall0 + ts.capture.duration_since(&c0).unwrap_or_default().as_nanos() as i64;
            if prod.slots() < data.len() || meta.slots() < 1 {
                overruns.fetch_add(1, Ordering::Relaxed); // pacote inteiro descartado; o timestamp mostra a lacuna
                return;
            }
            if let Ok(chunk) = prod.write_chunk_uninit(data.len()) {
                chunk.fill_from_iter(data.iter().map(|s| f32::from_sample(*s)));
            }
            let _ = meta.push(Packet { t_ns, frames: (data.len() / ch) as u32 });
        },
        move |e| {
            eprintln!("[erro de stream] {e}");
            dead.store(true, Ordering::SeqCst);
        },
        None,
    )?;
    Ok(stream)
}

fn open_stream(dev: &Device, kind: Kind) -> Result<(cpal::Stream, Link, Arc<AtomicBool>)> {
    let sc = match kind {
        Kind::Mic => dev.default_input_config()?,
        Kind::Loopback => dev.default_output_config()?, // saída aberta como entrada = loopback
    };
    let cfg = sc.config();
    let ch = cfg.channels as usize;
    let (prod, cons) = rtrb::RingBuffer::<f32>::new(cfg.sample_rate as usize * ch * 4);
    let (mprod, mcons) = rtrb::RingBuffer::<Packet>::new(2048);
    let dead = Arc::new(AtomicBool::new(false));
    let overruns = Arc::new(AtomicU64::new(0));
    let (d, o) = (dead.clone(), overruns.clone());
    let stream = match sc.sample_format() {
        cpal::SampleFormat::F32 => build::<f32>(dev, &cfg, prod, mprod, d, o)?,
        cpal::SampleFormat::I16 => build::<i16>(dev, &cfg, prod, mprod, d, o)?,
        cpal::SampleFormat::I32 => build::<i32>(dev, &cfg, prod, mprod, d, o)?,
        cpal::SampleFormat::U16 => build::<u16>(dev, &cfg, prod, mprod, d, o)?,
        f => bail!("formato de amostra não suportado: {f:?}"),
    };
    stream.play()?;
    Ok((stream, Link { cons, meta: mcons, rate: cfg.sample_rate, channels: ch, overruns }, dead))
}

// ------------------------------------------------------------------ thread de áudio

pub struct Opened {
    pub links: Receiver<Link>,
    pub id: usize,
    pub name: String,
    pub dev_id: String,
    pub fell_back: bool,
}

pub struct ListEntry {
    pub input: bool,
    pub id: String,
    pub name: String,
    pub default: bool,
}

enum Cmd {
    Open { kind: Kind, spec: Option<String>, reply: Sender<Result<Opened, String>> },
    Close(usize),
    List(Sender<Vec<ListEntry>>),
    Shutdown,
}

struct Slot {
    id: usize,
    kind: Kind,
    spec: Option<String>,
    stream: Option<cpal::Stream>,
    dead: Arc<AtomicBool>,
    link_tx: Sender<Link>,
    backoff: Duration,
    next_try: Instant,
}

pub struct AudioHandle {
    tx: Sender<Cmd>,
    busy: Arc<AtomicBool>,
}

impl AudioHandle {
    pub fn spawn() -> Self {
        now_ns();
        let (tx, rx) = channel();
        let busy = Arc::new(AtomicBool::new(false));
        let b = busy.clone();
        std::thread::Builder::new().name("audio".into()).spawn(move || audio_thread(rx, b)).expect("thread de áudio");
        Self { tx, busy }
    }

    /// Abre com timeout de 5 s. Em timeout a thread NUNCA é morta: novas aberturas são recusadas
    /// até a anterior terminar (o resultado tardio é descartado e o stream fechado).
    pub fn open(&self, kind: Kind, spec: Option<&str>) -> Result<Opened> {
        if self.busy.swap(true, Ordering::SeqCst) {
            bail!("uma abertura anterior ainda está pendente na thread de áudio (driver travado?)");
        }
        let (reply, rx) = channel();
        self.tx.send(Cmd::Open { kind, spec: spec.map(String::from), reply }).map_err(|_| anyhow!("thread de áudio encerrada"))?;
        match rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(r) => r.map_err(|e| anyhow!(e)),
            Err(_) => bail!("timeout de {} s abrindo o dispositivo; novas aberturas recusadas até a pendente terminar", OPEN_TIMEOUT.as_secs()),
        }
    }

    pub fn close(&self, id: usize) {
        let _ = self.tx.send(Cmd::Close(id));
    }

    pub fn list(&self) -> Result<Vec<ListEntry>> {
        let (r, rx) = channel();
        self.tx.send(Cmd::List(r)).map_err(|_| anyhow!("thread de áudio encerrada"))?;
        rx.recv_timeout(OPEN_TIMEOUT).map_err(|_| anyhow!("timeout listando dispositivos"))
    }
}

impl Drop for AudioHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Shutdown);
    }
}

fn open_slot(cache: &mut Cache, kind: Kind, spec: Option<String>, id: usize) -> Result<(Slot, Opened), String> {
    let (dev, fell_back) = cache.resolve(kind, spec.as_deref()).map_err(|e| e.to_string())?;
    let (stream, link, dead) = open_stream(&dev, kind).map_err(|e| e.to_string())?;
    let (dev_id, name) = describe(&dev);
    let (link_tx, links) = channel();
    let _ = link_tx.send(link);
    let slot = Slot {
        id,
        kind,
        spec,
        stream: Some(stream),
        dead,
        link_tx,
        backoff: Duration::from_millis(200),
        next_try: Instant::now(),
    };
    Ok((slot, Opened { links, id, name, dev_id, fell_back }))
}

/// Limpa `busy` ao sair do escopo, inclusive por pânico (unwinding), para não travar aberturas futuras.
struct BusyGuard(Arc<AtomicBool>);
impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Slot aberto sem dispositivo específico segue o padrão do Windows.
pub fn spec_is_default(spec: Option<&str>) -> bool {
    spec.is_none_or(|s| s.is_empty() || s == "default")
}

fn audio_thread(rx: Receiver<Cmd>, busy: Arc<AtomicBool>) {
    let mut cache = Cache::default();
    let mut slots: Vec<Slot> = Vec::new();
    let mut next_id = 0;
    let _thread_guard = BusyGuard(busy.clone());
    let (ntx, nrx) = channel();
    let _watcher = crate::notify::Watcher::start(ntx).map_err(|e| eprintln!("[aviso] sem notificação de dispositivo padrão: {e}")).ok();
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Cmd::Shutdown) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Cmd::List(reply)) => {
                cache.refresh();
                let mut v = Vec::new();
                for (input, list, def) in [(true, &cache.inputs, &cache.default_in), (false, &cache.outputs, &cache.default_out)] {
                    for e in list {
                        v.push(ListEntry { input, id: e.id.clone(), name: e.name.clone(), default: def.as_ref() == Some(&e.id) });
                    }
                }
                let _ = reply.send(v);
            }
            Ok(Cmd::Close(id)) => slots.retain(|s| s.id != id),
            Ok(Cmd::Open { kind, spec, reply }) => {
                let guard = BusyGuard(busy.clone());
                let r = open_slot(&mut cache, kind, spec, next_id);
                drop(guard);
                match r {
                    Ok((slot, opened)) => {
                        next_id += 1;
                        let sid = slot.id;
                        if reply.send(Ok(opened)).is_ok() {
                            slots.push(slot);
                        } else {
                            eprintln!("[aviso] abertura tardia #{sid} descartada (o chamador já havia desistido)");
                        }
                    }
                    Err(e) => {
                        let _ = reply.send(Err(e));
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        // Mudança do dispositivo padrão do Windows: slots "padrão" são marcados como mortos e reabrem.
        while let Ok(ch) = nrx.try_recv() {
            for s in slots.iter_mut() {
                if dsp::follows_default_change(s.kind == Kind::Mic, spec_is_default(s.spec.as_deref()), ch.capture, ch.console) {
                    eprintln!("[aviso] padrão do Windows mudou; reabrindo fonte #{}", s.id);
                    s.dead.store(true, Ordering::SeqCst);
                    s.next_try = Instant::now();
                    s.backoff = Duration::from_millis(200);
                    cache.refresh();
                }
            }
        }
        // Reabertura com backoff, fora do laço de mixagem (que nunca espera por isto).
        for s in slots.iter_mut().filter(|s| s.dead.load(Ordering::SeqCst) && Instant::now() >= s.next_try) {
            s.stream = None; // libera o dispositivo antes de reabrir
            let r = cache.resolve(s.kind, s.spec.as_deref()).and_then(|(d, _)| open_stream(&d, s.kind));
            match r {
                Ok((stream, link, dead)) => {
                    eprintln!("[aviso] fonte #{} reaberta", s.id);
                    s.stream = Some(stream);
                    s.dead = dead;
                    s.backoff = Duration::from_millis(200);
                    let _ = s.link_tx.send(link);
                }
                Err(e) => {
                    cache.refresh();
                    s.backoff = (s.backoff * 2).min(Duration::from_secs(5));
                    s.next_try = Instant::now() + s.backoff;
                    eprintln!("[aviso] reabertura da fonte #{} falhou ({e}); nova tentativa em {:?}", s.id, s.backoff);
                }
            }
        }
    }
}

// ------------------------------------------------------------------ consumidor

/// Papel da fonte na gravação.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Role {
    /// Fonte única (mic ditado ou loopback sozinho).
    Single,
    /// Mic da reunião: trilha CONTÍGUA (o timestamp só detecta descontinuidades reais > 100 ms)
    /// e alimenta o `ClockMap` (QPC -> posição do mic).
    MicMaster,
    /// Loopback da reunião: posicionado no domínio do mic via `ClockMap`; a deriva residual é
    /// corrigida suavemente na razão do reamostrador (PI), sem descartar nem inserir amostras
    /// exceto em saltos > 100 ms.
    SysFollower,
}

struct Cur {
    link: Link,
    placer: TrackPlacer,
    rs: StreamResampler,
    dm: Downmixer,
    raw: Vec<f32>,
    mono: Vec<f32>,
    native: Vec<f32>,
    sync: FollowerSync,
}

/// Lê pacotes do ring, posiciona por timestamp, reamostra para 16 kHz mono.
pub struct Reader {
    links: Receiver<Link>,
    cur: Option<Cur>,
    role: Role,
    kind: Kind,
    origin_ns: i64,
    pub desyncs: u64,
}

impl Reader {
    pub fn from_opened(o: Opened, kind: Kind, role: Role, origin_ns: i64) -> Self {
        Self { links: o.links, cur: None, role, kind, origin_ns, desyncs: 0 }
    }

    fn swap(&mut self, link: Link, out: &mut Vec<f32>) -> Result<()> {
        // Single/loopback sozinho: tolerância de 10 ms (lacunas pequenas viram zeros);
        // mic e follower: 100 ms (só descontinuidades reais).
        let tol_ms = if self.role == Role::Single && self.kind == Kind::Loopback { 10 } else { 100 };
        let mut placer = TrackPlacer::with_tol_ms(link.rate, tol_ms);
        let mut sync = FollowerSync::default();
        if let Some(mut old) = self.cur.take() {
            old.rs.finish(out)?;
            placer = old.placer;
            placer.set_rate(old.link.rate, link.rate);
            sync = old.sync;
        }
        let rs = if self.role == Role::SysFollower {
            StreamResampler::new_adjustable(link.rate, SAMPLE_RATE)?
        } else {
            StreamResampler::new(link.rate, SAMPLE_RATE)?
        };
        let dm = Downmixer::new(link.channels, self.kind == Kind::Mic);
        self.cur = Some(Cur { link, placer, rs, dm, raw: Vec::new(), mono: Vec::new(), native: Vec::new(), sync });
        Ok(())
    }

    /// Consome tudo que chegou e acrescenta amostras 16 kHz em `out`.
    pub fn pump(&mut self, out: &mut Vec<f32>, clock: &mut ClockMap) -> Result<()> {
        while let Ok(link) = self.links.try_recv() {
            self.swap(link, out)?;
        }
        let (role, origin) = (self.role, self.origin_ns);
        let Some(c) = self.cur.as_mut() else { return Ok(()) };
        let rate = c.link.rate as f64;
        while let Ok(pk) = c.link.meta.pop() {
            let n = pk.frames as usize * c.link.channels;
            c.raw.clear();
            // Ordem garantida pelo produtor: amostras primeiro, metadado depois (Release/Acquire do rtrb).
            debug_assert!(c.link.cons.slots() >= n, "metadado visível antes das amostras");
            let Ok(chunk) = c.link.cons.read_chunk(n) else {
                // Dessincronização (não deveria ocorrer): esvazia o ring de amostras e segue.
                self.desyncs += 1;
                let k = c.link.cons.slots();
                if let Ok(ch) = c.link.cons.read_chunk(k) {
                    ch.commit_all();
                }
                continue;
            };
            let (a, b) = chunk.as_slices();
            c.raw.extend_from_slice(a);
            c.raw.extend_from_slice(b);
            chunk.commit_all();
            c.mono.clear();
            c.dm.process_into(&c.raw, &mut c.mono);
            let t_s = (pk.t_ns - origin) as f64 / 1e9;
            c.native.clear();
            match role {
                Role::Single | Role::MicMaster => {
                    let start = (t_s * rate).round() as i64;
                    let (first, skip) = c.placer.place(start, &c.mono, &mut c.native);
                    if role == Role::MicMaster {
                        clock.observe(t_s + skip as f64 / rate, first as f64 / rate);
                    }
                }
                Role::SysFollower => {
                    // Mapeia o QPC para o domínio do mic; sem mapa ainda, usa o relógio de parede.
                    let pred = clock.predict(t_s).unwrap_or(t_s);
                    let mut samples: &[f32] = &c.mono;
                    match c.sync.step(pred, c.rs.out_position() / SAMPLE_RATE as f64, samples.len(), c.link.rate) {
                        Follow::Zeros(z) => c.native.resize(z, 0.0),
                        Follow::Drop(d) => samples = &samples[d..],
                        Follow::Rel(r) => c.rs.set_ratio_relative(r)?,
                    }
                    c.native.extend_from_slice(samples);
                }
            }
            c.rs.process_into(&c.native, out)?;
        }
        Ok(())
    }

    /// Posição da trilha em segundos (domínio do próprio dispositivo; para o mic, o domínio mestre).
    pub fn pos_secs(&self) -> f64 {
        self.cur.as_ref().map_or(0.0, |c| match self.role {
            Role::SysFollower => c.rs.out_position() / SAMPLE_RATE as f64,
            _ => c.placer.pos as f64 / c.link.rate as f64,
        })
    }

    /// Fonte sem pacotes (loopback em silêncio) vira zeros até `target_secs`, no MESMO domínio da posição.
    pub fn heartbeat(&mut self, target_secs: f64, out: &mut Vec<f32>) -> Result<()> {
        let role = self.role;
        if let Some(c) = self.cur.as_mut() {
            c.native.clear();
            let rate = c.link.rate as f64;
            if role == Role::SysFollower {
                let missing = target_secs - c.rs.out_position() / SAMPLE_RATE as f64;
                if missing > 0.0 {
                    c.native.resize((missing * rate) as usize, 0.0);
                }
            } else {
                c.placer.pad_to((target_secs.max(0.0) * rate) as usize, &mut c.native);
            }
            c.rs.process_into(&c.native, out)?;
        }
        Ok(())
    }

    pub fn finish(&mut self, total_secs: f64, clock: &mut ClockMap, out: &mut Vec<f32>) -> Result<()> {
        self.pump(out, clock)?;
        self.heartbeat(total_secs, out)?;
        if let Some(c) = self.cur.as_mut() {
            c.rs.finish(out)?;
        }
        Ok(())
    }

    /// (lacunas, descartadas, overruns do ring) em amostras nativas.
    pub fn stats(&self) -> (usize, usize, u64) {
        self.cur.as_ref().map_or((0, 0, 0), |c| {
            let (g, d) = if self.role == Role::SysFollower { (c.sync.gap, c.sync.dropped) } else { (c.placer.gap, c.placer.dropped) };
            (g, d, c.link.overruns.load(Ordering::Relaxed))
        })
    }
}

fn bar(level: f32) -> String {
    // mesma curva do drawBars: sqrt((rms-ruído)/cheio)
    let g = ((level - 0.004).max(0.0) / 0.13).sqrt().min(1.0);
    let n = (g * 30.0).round() as usize;
    format!("{}{}", "#".repeat(n), ".".repeat(30 - n))
}

pub fn list(h: &AudioHandle) -> Result<()> {
    let v = h.list()?;
    for (input, title) in [(true, "Dispositivos de ENTRADA:"), (false, "Dispositivos de SAÍDA (usáveis em loopback):")] {
        println!("{title}");
        for e in v.iter().filter(|e| e.input == input) {
            println!("  id={}\n    nome={}{}", e.id, e.name, if e.default { " [padrão]" } else { "" });
        }
    }
    Ok(())
}

pub struct Outcome {
    pub samples: Vec<f32>,
    pub mic_silent: bool,
    pub gap: usize,
    pub dropped: usize,
    pub overruns: u64,
}

const TICK: Duration = Duration::from_millis(50);
const LAG_S: f64 = 0.15;

/// Uma fonte (mic ou loopback) por `secs`. Lacunas viram zeros na posição certa (pelo timestamp).
pub fn record_single(h: &AudioHandle, kind: Kind, spec: Option<&str>, secs: f64) -> Result<Outcome> {
    let open = |h: &AudioHandle| -> Result<(Reader, usize, Instant)> {
        let o = h.open(kind, spec)?;
        if o.fell_back {
            eprintln!("[aviso] dispositivo '{}' não encontrado, usando o padrão", spec.unwrap_or(""));
        }
        println!("[{kind:?}] '{}' id={}", o.name, o.dev_id);
        let id = o.id;
        let origin = now_ns();
        Ok((Reader::from_opened(o, kind, Role::Single, origin), id, Instant::now()))
    };
    let secs = if kind == Kind::Mic && secs > dsp::MAX_DICTATION_SECS {
        eprintln!("[aviso] ditado limitado a {} s", dsp::MAX_DICTATION_SECS);
        dsp::MAX_DICTATION_SECS
    } else {
        secs
    };
    let mut clock = ClockMap::new(12000.0);
    let (mut reader, mut sid, mut start) = open(h)?;
    let mut all: Vec<f32> = Vec::new();
    let mut tmp: Vec<f32> = Vec::new();
    let (mut retried, mut check_done, mut mic_silent) = (false, kind != Kind::Mic, false);
    let mut check_from = 0usize;
    let mut next = start + TICK;
    while start.elapsed().as_secs_f64() < secs {
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        next += TICK;
        tmp.clear();
        reader.pump(&mut tmp, &mut clock)?;
        if kind == Kind::Loopback {
            reader.heartbeat(start.elapsed().as_secs_f64() - LAG_S, &mut tmp)?; // mic: sem heartbeat (contíguo)
        }
        if !tmp.is_empty() {
            let r = dsp::rms(&tmp);
            println!("{:5.2}s |{}| rms={:.4}", start.elapsed().as_secs_f64(), bar(r), r);
            all.extend_from_slice(&tmp);
        }
        // ~700 ms de silêncio digital no mic -> reabre uma vez; depois "sem sinal".
        if !check_done && start.elapsed() >= Duration::from_millis(dsp::SILENT_CHECK_MS) {
            if dsp::is_all_zero(&all[check_from..]) {
                if !retried {
                    eprintln!("[aviso] mic só entregou zeros em {} ms, reabrindo uma vez", dsp::SILENT_CHECK_MS);
                    retried = true;
                    h.close(sid);
                    (reader, sid, start) = open(h)?;
                    all.clear();
                    next = start + TICK;
                    check_from = 0;
                } else {
                    mic_silent = true;
                    check_done = true;
                    eprintln!("[aviso] mic sem sinal");
                }
            } else {
                check_done = true;
            }
        }
    }
    tmp.clear();
    reader.finish(secs, &mut clock, &mut tmp)?;
    all.extend_from_slice(&tmp);
    let (gap, dropped, overruns) = reader.stats();
    h.close(sid);
    Ok(Outcome { samples: all, mic_silent, gap, dropped, overruns })
}

pub struct MeetingStats {
    pub frames: u64,
    pub mic: (usize, usize, u64),
    pub sys: (usize, usize, u64),
}

/// Reunião: DUAS trilhas num WAV estéreo 16 kHz (L = mic, R = sistema), gravado em streaming.
/// O mic é o relógio mestre; o loopback é posicionado pelo timestamp de captura do cpal.
pub fn record_meeting(h: &AudioHandle, mic_spec: Option<&str>, secs: f64, out_path: &str) -> Result<MeetingStats> {
    let mo = h.open(Kind::Mic, mic_spec)?;
    println!("[Mic] '{}' id={}", mo.name, mo.dev_id);
    let so = h.open(Kind::Loopback, None);
    let so = match so {
        Ok(o) => Some(o),
        Err(e) => {
            eprintln!("[aviso] sem loopback ({e}); trilha do sistema ficará em zeros");
            None
        }
    };
    if let Some(o) = &so {
        println!("[Loopback] '{}' id={}", o.name, o.dev_id);
    }
    let (mid, sid) = (mo.id, so.as_ref().map(|o| o.id));
    let origin = now_ns();
    let start = Instant::now();
    let mut mic = Reader::from_opened(mo, Kind::Mic, Role::MicMaster, origin);
    let mut sys = so.map(|o| Reader::from_opened(o, Kind::Loopback, Role::SysFollower, origin));
    let mut dual = DualTrack::default();
    let mut clock = ClockMap::new(12000.0);
    let mut sink = WavSink::create(out_path, 2, SAMPLE_RATE)?;
    let (mut mt, mut st, mut inter) = (Vec::new(), Vec::new(), Vec::new());
    let mut next = start + TICK;
    while start.elapsed().as_secs_f64() < secs {
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        next += TICK;
        let wall = start.elapsed().as_secs_f64();
        mt.clear();
        st.clear();
        mic.pump(&mut mt, &mut clock)?;
        if let Some(s) = sys.as_mut() {
            s.pump(&mut st, &mut clock)?;
            s.heartbeat(mic.pos_secs() - LAG_S, &mut st)?; // loopback mudo acompanha o mestre
        }
        println!(
            "{:5.2}s mic |{}| {:.4}  sys |{}| {:.4}",
            wall,
            bar(dsp::rms(&mt)),
            dsp::rms(&mt),
            bar(dsp::rms(&st)),
            dsp::rms(&st)
        );
        dual.mic.extend(mt.iter());
        dual.sys.extend(st.iter());
        inter.clear();
        dual.drain_into(false, &mut inter);
        sink.write(&inter)?;
    }
    mt.clear();
    st.clear();
    mic.finish(secs, &mut clock, &mut mt)?;
    match sys.as_mut() {
        Some(s) => s.finish(secs, &mut clock, &mut st)?,
        None => st.resize(mt.len(), 0.0),
    }
    dual.mic.extend(mt.iter());
    dual.sys.extend(st.iter());
    inter.clear();
    dual.drain_into(true, &mut inter);
    sink.write(&inter)?;
    let frames = sink.finalize()? / 2;
    h.close(mid);
    if let Some(i) = sid {
        h.close(i);
    }
    Ok(MeetingStats { frames, mic: mic.stats(), sys: sys.as_ref().map_or((0, 0, 0), |s| s.stats()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_match_is_case_insensitive_on_id_and_name() {
        let e = vec![
            ("wasapi:{0.0.1.00000000}.{ABC-123}".to_string(), "Grupo de microfones".to_string()),
            ("wasapi:{0.0.1.00000000}.{def}".to_string(), "Headset USB (Logitech)".to_string()),
        ];
        assert_eq!(match_device(&e, "WASAPI:{0.0.1.00000000}.{abc-123}"), Some(0));
        assert_eq!(match_device(&e, "headset usb (logitech)"), Some(1));
        assert_eq!(match_device(&e, "logitech"), Some(1));
        assert_eq!(match_device(&e, "inexistente"), None);
    }
}

#[cfg(test)]
mod default_tests {
    use super::spec_is_default;
    #[test]
    fn default_spec_detection() {
        assert!(spec_is_default(None));
        assert!(spec_is_default(Some("")));
        assert!(spec_is_default(Some("default")));
        assert!(!spec_is_default(Some("wasapi:{0.0.1.00000000}.{abc}")));
    }
}
