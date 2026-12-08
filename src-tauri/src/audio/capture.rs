//! Captura WASAPI via cpal. Arquitetura:
//!  - Uma THREAD DE ÁUDIO dona de todos os streams (e do cache de dispositivos), comandada por canal.
//!  - O callback de tempo real só converte o formato para f32 e escreve num ring buffer SPSC (rtrb)
//!    junto com um pacote de metadados (timestamp de captura, nº de quadros). Sem alocação nem lock.
//!  - Downmix, posicionamento por timestamp, reamostragem e mixagem rodam na thread consumidora.
use super::dsp::{ClockMap, Downmixer, Follow, FollowerSync, StreamResampler, TrackPlacer, SAMPLE_RATE};
use anyhow::{anyhow, bail, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, FromSample, InputCallbackInfo, Sample, SizedSample, StreamInstant};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// 15 s: o array de mics da Intel Smart Sound às vezes leva de 6 a 10 s para abrir.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(15);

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
        d.description().map(|d| display_name(d.name(), d.extended())).unwrap_or_else(|_| "?".into()),
    )
}

/// Nome que o Windows mostra ao usuário. O `name()` do cpal é o `DeviceDesc` do endpoint, genérico
/// ("Microfone", "Microphone"), igual para todos os mics; o `FriendlyName` completo ("Microfone (USB
/// Headset)") vem em `extended()` quando é diferente. Usa o mais completo que contém o genérico.
fn display_name(name: &str, extended: &[String]) -> String {
    extended
        .iter()
        .map(|line| line.trim())
        .find(|line| !line.is_empty() && line.len() > name.len() && line.to_lowercase().starts_with(&name.trim().to_lowercase()))
        .or_else(|| extended.iter().map(|line| line.trim()).find(|line| !line.is_empty()))
        .unwrap_or(name)
        .to_string()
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
    /// Vira `true` quando a thread de áudio termina (inclusive depois de uma chamada de driver que demorou).
    exited: Arc<AtomicBool>,
}

/// Erro de uma abertura que estourou `OPEN_TIMEOUT`: a thread desse handle pode estar presa no driver.
#[derive(Debug)]
pub struct OpenTimeout;
impl std::fmt::Display for OpenTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "timeout de {} s abrindo o dispositivo (driver travado?)", OPEN_TIMEOUT.as_secs())
    }
}
impl std::error::Error for OpenTimeout {}

impl AudioHandle {
    /// `first_id` é o primeiro id de fonte desta thread: handles diferentes do mesmo tipo nunca repetem ids.
    pub fn spawn(first_id: usize) -> Self {
        now_ns();
        let (tx, rx) = channel();
        let busy = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        let (b, e) = (busy.clone(), exited.clone());
        std::thread::Builder::new().name("audio".into()).spawn(move || audio_thread(rx, b, e, first_id)).expect("thread de áudio");
        Self { tx, busy, exited }
    }

    /// Pede à thread que termine assim que a chamada atual voltar. Nunca a mata: se o driver devolver, ela
    /// descarta a abertura tardia (fechando o stream) e sai sozinha.
    pub fn retire(&self) {
        let _ = self.tx.send(Cmd::Shutdown);
    }

    pub fn finished(&self) -> bool {
        self.exited.load(Ordering::SeqCst)
    }

    /// Abre com timeout de 15 s (`OPEN_TIMEOUT`). Em timeout a thread NUNCA é morta: quem chama (`Supervisor`)
    /// a abandona e usa outro handle (o resultado tardio é descartado e o stream fechado).
    pub fn open(&self, kind: Kind, spec: Option<&str>) -> Result<Opened> {
        if self.busy.swap(true, Ordering::SeqCst) {
            bail!("uma abertura anterior ainda está pendente na thread de áudio (driver travado?)");
        }
        let (reply, rx) = channel();
        self.tx.send(Cmd::Open { kind, spec: spec.map(String::from), reply }).map_err(|_| anyhow!("thread de áudio encerrada"))?;
        match rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(r) => r.map_err(|e| anyhow!(e)),
            Err(_) => Err(anyhow::Error::new(OpenTimeout)),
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

/// Marca a thread como terminada ao sair do escopo, inclusive por pânico.
struct ExitGuard(Arc<AtomicBool>);
impl Drop for ExitGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Slot aberto sem dispositivo específico segue o padrão do Windows.
pub fn spec_is_default(spec: Option<&str>) -> bool {
    spec.is_none_or(|s| s.is_empty() || s == "default")
}

fn audio_thread(rx: Receiver<Cmd>, busy: Arc<AtomicBool>, exited: Arc<AtomicBool>, first_id: usize) {
    let mut cache = Cache::default();
    let mut slots: Vec<Slot> = Vec::new();
    let mut next_id = first_id;
    let _thread_guard = BusyGuard(busy.clone());
    let _exit_guard = ExitGuard(exited);
    let (ntx, nrx) = channel();
    let _watcher = super::notify::Watcher::start(ntx).map_err(|e| eprintln!("[aviso] sem notificação de dispositivo padrão: {e}")).ok();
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
                if super::dsp::follows_default_change(s.kind == Kind::Mic, spec_is_default(s.spec.as_deref()), ch.capture, ch.console) {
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

// ------------------------------------------------------------------ backend injetável

/// O que as gravações precisam da captura. O app usa `System` (cpal/WASAPI); os testes usam uma
/// fonte sintética (`Synthetic`), então nenhum teste automatizado abre um dispositivo de verdade.
pub trait Backend: Send + Sync {
    fn list(&self) -> Result<Vec<ListEntry>>;
    fn open(&self, kind: Kind, spec: Option<&str>) -> Result<Opened>;
    fn close(&self, id: usize);
}

/// Máximo de threads de áudio abandonadas (presas no driver) vivas ao mesmo tempo, por tipo de fonte.
pub const MAX_ABANDONED: usize = 3;
/// Intervalo entre os ids de fontes de threads diferentes do mesmo tipo.
const ID_STRIDE: usize = 1_000_000;

/// O que o `Supervisor` precisa de uma thread de áudio (o `AudioHandle` real, ou um falso nos testes).
pub trait Worker: Send + Sync {
    fn open(&self, kind: Kind, spec: Option<&str>) -> Result<Opened>;
    fn close(&self, id: usize);
    fn list(&self) -> Result<Vec<ListEntry>>;
    /// Pede que a thread termine quando a chamada em curso voltar (nunca a mata).
    fn retire(&self);
    fn finished(&self) -> bool;
}

impl Worker for AudioHandle {
    fn open(&self, kind: Kind, spec: Option<&str>) -> Result<Opened> {
        AudioHandle::open(self, kind, spec)
    }
    fn close(&self, id: usize) {
        AudioHandle::close(self, id)
    }
    fn list(&self) -> Result<Vec<ListEntry>> {
        AudioHandle::list(self)
    }
    fn retire(&self) {
        AudioHandle::retire(self)
    }
    fn finished(&self) -> bool {
        AudioHandle::finished(self)
    }
}

struct Pool<W> {
    current: Option<Arc<W>>,
    abandoned: Vec<Arc<W>>,
    generation: usize,
}

/// Dono da thread de áudio de um tipo de fonte. Se uma abertura estoura o timeout, a thread é ABANDONADA
/// (nunca morta: se o driver voltar, ela fecha o que abriu e sai sozinha) e a próxima abertura usa uma thread
/// nova. No máximo `MAX_ABANDONED` ficam vivas; além disso as aberturas são recusadas com uma mensagem clara.
pub struct Supervisor<W: Worker> {
    pool: std::sync::Mutex<Pool<W>>,
    factory: Box<dyn Fn(usize) -> W + Send + Sync>,
}

impl<W: Worker> Supervisor<W> {
    pub fn new(factory: impl Fn(usize) -> W + Send + Sync + 'static) -> Self {
        Self { pool: std::sync::Mutex::new(Pool { current: None, abandoned: Vec::new(), generation: 0 }), factory: Box::new(factory) }
    }

    fn pool(&self) -> std::sync::MutexGuard<'_, Pool<W>> {
        self.pool.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Thread atual (criada no primeiro uso). Recusa se há threads demais presas.
    fn current(&self) -> Result<Arc<W>> {
        let mut pool = self.pool();
        pool.abandoned.retain(|w| !w.finished());
        if let Some(w) = &pool.current {
            return Ok(w.clone());
        }
        if pool.abandoned.len() >= MAX_ABANDONED {
            bail!("o driver do microfone travou {} vezes e continua preso; feche os apps que usam o microfone ou reinicie o computador", pool.abandoned.len());
        }
        let w = Arc::new((self.factory)(pool.generation * ID_STRIDE));
        pool.generation += 1;
        pool.current = Some(w.clone());
        Ok(w)
    }

    pub fn open(&self, kind: Kind, spec: Option<&str>) -> Result<Opened> {
        let worker = self.current()?;
        let result = worker.open(kind, spec);
        if matches!(&result, Err(e) if e.downcast_ref::<OpenTimeout>().is_some()) {
            let mut pool = self.pool();
            // Só abandona se ninguém já o fez (duas aberturas simultâneas do mesmo tipo).
            if pool.current.as_ref().is_some_and(|c| Arc::ptr_eq(c, &worker)) {
                pool.current = None;
                worker.retire();
                pool.abandoned.push(worker);
            }
        }
        result
    }

    pub fn close(&self, id: usize) {
        if let Ok(worker) = self.current() {
            worker.close(id);
        } else {
            // Sem thread nova possível, o fechamento vai para as abandonadas (elas o enfileiram).
            for w in &self.pool().abandoned {
                w.close(id);
            }
        }
    }

    pub fn list(&self) -> Result<Vec<ListEntry>> {
        self.current()?.list()
    }

    /// Quantas threads abandonadas ainda não terminaram.
    pub fn abandoned(&self) -> usize {
        let mut pool = self.pool();
        pool.abandoned.retain(|w| !w.finished());
        pool.abandoned.len()
    }
}

impl<W: Worker> Drop for Supervisor<W> {
    fn drop(&mut self) {
        for w in &self.pool().abandoned {
            w.retire();
        }
    }
}

/// Dispositivos reais. Cada tipo de fonte tem a sua própria thread de áudio, criada só no primeiro uso:
/// um driver de microfone travado não bloqueia o loopback, a listagem nem o fechamento. Os ids de
/// fonte levam o tipo no bit mais baixo (`id * 2 + 1` para loopback), porque cada thread numera os seus.
pub struct System {
    mic: Supervisor<AudioHandle>,
    loopback: Supervisor<AudioHandle>,
}

impl Default for System {
    fn default() -> Self {
        Self { mic: Supervisor::new(AudioHandle::spawn), loopback: Supervisor::new(AudioHandle::spawn) }
    }
}

impl System {
    fn supervisor(&self, kind: Kind) -> &Supervisor<AudioHandle> {
        if kind == Kind::Mic { &self.mic } else { &self.loopback }
    }
}

impl Backend for System {
    fn list(&self) -> Result<Vec<ListEntry>> {
        // A thread do loopback atende a listagem (a do microfone é a que costuma travar).
        self.loopback.list()
    }
    fn open(&self, kind: Kind, spec: Option<&str>) -> Result<Opened> {
        let mut opened = self.supervisor(kind).open(kind, spec)?;
        opened.id = opened.id * 2 + usize::from(kind == Kind::Loopback);
        Ok(opened)
    }
    fn close(&self, id: usize) {
        let kind = if id % 2 == 1 { Kind::Loopback } else { Kind::Mic };
        self.supervisor(kind).close(id / 2);
    }
}

/// Lado produtor de uma fonte sintética: o teste empurra áudio como o callback do cpal faria.
pub struct Feeder {
    prod: rtrb::Producer<f32>,
    meta: rtrb::Producer<Packet>,
    channels: usize,
}

impl Feeder {
    /// Entrega `frames` quadros (intercalados) com a hora de captura `t_ns` (relógio de `now_ns`).
    pub fn push(&mut self, t_ns: i64, interleaved: &[f32]) {
        if self.prod.slots() < interleaved.len() || self.meta.slots() < 1 {
            return;
        }
        if let Ok(chunk) = self.prod.write_chunk_uninit(interleaved.len()) {
            chunk.fill_from_iter(interleaved.iter().copied());
            let _ = self.meta.push(Packet { t_ns, frames: (interleaved.len() / self.channels) as u32 });
        }
    }
}

/// Fonte de teste: devolve o `Opened` que o `Backend` entregaria e o `Feeder` que a alimenta.
pub fn synthetic_source(id: usize, name: &str, rate: u32, channels: usize) -> (Opened, Feeder) {
    let (prod, cons) = rtrb::RingBuffer::<f32>::new(rate as usize * channels * 8);
    let (meta_prod, meta_cons) = rtrb::RingBuffer::<Packet>::new(4096);
    let link = Link { cons, meta: meta_cons, rate, channels, overruns: Arc::new(AtomicU64::new(0)) };
    let (link_tx, links) = channel();
    let _ = link_tx.send(link);
    let opened = Opened { links, id, name: name.to_string(), dev_id: format!("synthetic:{name}"), fell_back: false };
    (opened, Feeder { prod, meta: meta_prod, channels })
}

// ------------------------------------------------------------------ fonte sintética para testes

/// Backend de teste: nenhum dispositivo real é aberto. Cada fonte aberta ganha uma thread que
/// entrega um seno em pacotes de 10 ms no ritmo do relógio de parede, como o callback do cpal.
pub struct Synthetic {
    /// Microfones que `list` informa: (id, nome, padrão).
    pub mics: Vec<(String, String, bool)>,
    /// Frequência e amplitude do seno do mic e do sistema (loopback).
    pub mic_tone: (f32, f32),
    pub sys_tone: (f32, f32),
    /// Taxa nativa simulada para cada fonte.
    pub mic_rate: u32,
    pub sys_rate: u32,
    /// Se `true`, abrir o loopback falha (máquina sem saída de áudio).
    pub no_loopback: bool,
    /// Se `true`, abrir o mic falha.
    pub no_mic: bool,
    /// Pedidos recebidos por `open`: (tipo, spec).
    pub opened: std::sync::Mutex<Vec<(Kind, Option<String>)>>,
    pub state: SyntheticState,
}

/// Controle interno das fontes sintéticas abertas (público só para a sintaxe `..Default::default()`).
#[derive(Default)]
pub struct SyntheticState {
    next: std::sync::atomic::AtomicUsize,
    stops: std::sync::Mutex<std::collections::HashMap<usize, Arc<AtomicBool>>>,
}

impl Default for Synthetic {
    fn default() -> Self {
        Self {
            mics: vec![("wasapi:mic-1".into(), "Microfone de teste".into(), true), ("wasapi:mic-2".into(), "Headset USB (Teste)".into(), false)],
            mic_tone: (300.0, 0.3),
            sys_tone: (500.0, 0.3),
            mic_rate: 48_000,
            sys_rate: 44_100,
            no_loopback: false,
            no_mic: false,
            opened: Default::default(),
            state: Default::default(),
        }
    }
}

impl Synthetic {
    /// Quantas fontes ainda estão abertas (todas devem ser fechadas ao fim de uma gravação).
    pub fn open_count(&self) -> usize {
        self.state.stops.lock().unwrap().len()
    }
}

impl Backend for Synthetic {
    fn list(&self) -> Result<Vec<ListEntry>> {
        let mut out: Vec<ListEntry> = self.mics.iter().map(|(id, name, default)| ListEntry { input: true, id: id.clone(), name: name.clone(), default: *default }).collect();
        out.push(ListEntry { input: false, id: "wasapi:out-1".into(), name: "Alto-falantes de teste".into(), default: true });
        Ok(out)
    }

    fn open(&self, kind: Kind, spec: Option<&str>) -> Result<Opened> {
        self.opened.lock().unwrap().push((kind, spec.map(String::from)));
        let (channels, rate, (freq, amp)) = match kind {
            Kind::Mic if self.no_mic => bail!("sem microfone"),
            Kind::Loopback if self.no_loopback => bail!("sem saída padrão"),
            Kind::Mic => (1usize, self.mic_rate, self.mic_tone),
            Kind::Loopback => (2usize, self.sys_rate, self.sys_tone),
        };
        // Pedido que não existe na lista cai no padrão, como o dispositivo real.
        let known = spec.is_none_or(|s| spec_is_default(Some(s)) || kind == Kind::Loopback || self.mics.iter().any(|(id, name, _)| id == s || name == s));
        let id = self.state.next.fetch_add(1, Ordering::SeqCst);
        let (opened, mut feeder) = synthetic_source(id, if kind == Kind::Mic { "Microfone de teste" } else { "Alto-falantes de teste" }, rate, channels);
        let opened = Opened { fell_back: !known, ..opened };
        let stop = Arc::new(AtomicBool::new(false));
        self.state.stops.lock().unwrap().insert(id, stop.clone());
        std::thread::spawn(move || {
            let step = rate as usize / 100;
            let t0 = Instant::now();
            let mut n = 0usize;
            while !stop.load(Ordering::SeqCst) {
                let due = t0 + Duration::from_millis(10 * n as u64);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                let mut block = Vec::with_capacity(step * channels);
                for k in 0..step {
                    let s = amp * (2.0 * std::f32::consts::PI * freq * (n * step + k) as f32 / rate as f32).sin();
                    block.extend(std::iter::repeat_n(s, channels));
                }
                feeder.push(now_ns(), &block);
                n += 1;
            }
        });
        Ok(opened)
    }

    fn close(&self, id: usize) {
        if let Some(stop) = self.state.stops.lock().unwrap().remove(&id) {
            stop.store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn nome_do_mic_e_o_completo_do_windows() {
        let ext = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(display_name("Microfone", &ext(&["Microfone (USB Headset)"])), "Microfone (USB Headset)");
        assert_eq!(display_name("Microphone", &ext(&["Microphone (Realtek(R) Audio)"])), "Microphone (Realtek(R) Audio)");
        assert_eq!(display_name("Grupo de microfones", &ext(&[])), "Grupo de microfones");
        assert_eq!(display_name("Microfone", &ext(&["  "])), "Microfone");
        assert_eq!(display_name("Headset", &ext(&["Fone Bluetooth"])), "Fone Bluetooth");
    }
    use std::sync::Mutex;

    /// Thread de áudio falsa: a primeira `hang` aberturas só voltam quando o teste libera (driver preso).
    struct Fake {
        id: usize,
        hang: bool,
        gate: Gate,
        finished: Arc<AtomicBool>,
        retired: AtomicBool,
        opens: AtomicUsize,
    }
    impl Worker for Fake {
        fn open(&self, _kind: Kind, _spec: Option<&str>) -> Result<Opened> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            if self.hang {
                // Simula o driver preso e o timeout do `AudioHandle`.
                let (lock, cv) = &*self.gate;
                let released = cv.wait_timeout_while(lock.lock().unwrap(), Duration::from_millis(60), |r| !*r).unwrap().0;
                if !*released {
                    return Err(anyhow::Error::new(OpenTimeout));
                }
            }
            let (opened, _feeder) = synthetic_source(self.id, "falso", 48_000, 1);
            Ok(opened)
        }
        fn close(&self, _id: usize) {}
        fn list(&self) -> Result<Vec<ListEntry>> {
            Ok(vec![])
        }
        fn retire(&self) {
            self.retired.store(true, Ordering::SeqCst);
        }
        fn finished(&self) -> bool {
            self.finished.load(Ordering::SeqCst)
        }
    }

    type Gate = Arc<(Mutex<bool>, std::sync::Condvar)>;
    type Made = Arc<Mutex<Vec<(usize, Arc<AtomicBool>)>>>;

    /// Supervisor cujos `hangs` primeiros workers prendem na abertura.
    fn supervisor(hangs: usize) -> (Supervisor<Fake>, Made, Gate) {
        let made: Made = Default::default();
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let (m, g) = (made.clone(), gate.clone());
        let sup = Supervisor::new(move |first_id| {
            let finished = Arc::new(AtomicBool::new(false));
            let mut made = m.lock().unwrap();
            let hang = made.len() < hangs;
            made.push((first_id, finished.clone()));
            Fake { id: first_id, hang, gate: g.clone(), finished, retired: AtomicBool::new(false), opens: AtomicUsize::new(0) }
        });
        (sup, made, gate)
    }

    #[test]
    fn abertura_presa_abandona_a_thread_e_a_proxima_usa_outra() {
        let (sup, made, _gate) = supervisor(1);
        let erro = sup.open(Kind::Mic, None).err().expect("a primeira abertura prende");
        assert!(erro.downcast_ref::<OpenTimeout>().is_some());
        assert_eq!(sup.abandoned(), 1);
        // A seguinte não falha com "pendente": roda numa thread nova, com ids que não colidem.
        let opened = sup.open(Kind::Mic, None).expect("segunda abertura");
        assert_eq!(made.lock().unwrap().len(), 2);
        assert_eq!(opened.id, ID_STRIDE);
        // Terminando a thread presa (o driver voltou), ela deixa de contar.
        made.lock().unwrap()[0].1.store(true, Ordering::SeqCst);
        assert_eq!(sup.abandoned(), 0);
    }

    #[test]
    fn thread_abandonada_e_aposentada_mas_nunca_morta() {
        let (sup, _made, _gate) = supervisor(1);
        let _ = sup.open(Kind::Mic, None);
        let pool = sup.pool();
        assert!(pool.abandoned[0].retired.load(Ordering::SeqCst));
        assert!(pool.current.is_none());
    }

    #[test]
    fn limite_de_threads_abandonadas_recusa_com_mensagem_clara() {
        let (sup, made, _gate) = supervisor(MAX_ABANDONED);
        for _ in 0..MAX_ABANDONED {
            assert!(sup.open(Kind::Mic, None).is_err());
        }
        assert_eq!(sup.abandoned(), MAX_ABANDONED);
        let erro = sup.open(Kind::Mic, None).err().unwrap().to_string();
        assert!(erro.contains("travou"), "{erro}");
        // Recusou sem criar mais uma thread.
        assert_eq!(made.lock().unwrap().len(), MAX_ABANDONED);
        // Quando uma das presas termina, volta a abrir.
        made.lock().unwrap()[0].1.store(true, Ordering::SeqCst);
        assert!(sup.open(Kind::Mic, None).is_ok());
    }

    #[test]
    fn erro_comum_de_abertura_nao_abandona_a_thread() {
        let (sup, made, _gate) = supervisor(0);
        sup.open(Kind::Mic, None).unwrap();
        sup.open(Kind::Mic, None).unwrap();
        assert_eq!(made.lock().unwrap().len(), 1);
        assert_eq!(sup.abandoned(), 0);
    }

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
