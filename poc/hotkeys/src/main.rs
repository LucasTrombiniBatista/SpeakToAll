//! CLI da PoC de hotkeys.
//!   cargo run -- --keys Ctrl+Shift+Space --mode hold [--no-tap-lock] [--duration SEG]
//!   cargo run -- --capture
//!   cargo run -- --selftest
use hotkeys_poc::keys;
use hotkeys_poc::machine::*;
use hotkeys_poc::win::{self, Hook, HookMsg};
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

struct Args {
    keys: Vec<u16>,
    mode: Mode,
    tap_to_lock: bool,
    capture: bool,
    selftest: bool,
    verbose: bool,
    duration: Option<f64>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args { keys: vec![keys::F9], mode: Mode::Hold, tap_to_lock: true, capture: false, selftest: false, verbose: false, duration: None };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--keys" => a.keys = keys::parse_chord(&it.next().ok_or("--keys precisa de valor")?)?,
            "--mode" => {
                a.mode = match it.next().ok_or("--mode precisa de valor")?.as_str() {
                    "hold" => Mode::Hold,
                    "toggle" => Mode::Toggle,
                    o => return Err(format!("modo invalido: {o} (use hold ou toggle)")),
                }
            }
            "--no-tap-lock" => a.tap_to_lock = false,
            "--capture" => a.capture = true,
            "--selftest" => a.selftest = true,
            "--verbose" | "-v" => a.verbose = true,
            "--duration" => a.duration = Some(it.next().ok_or("--duration precisa de valor")?.parse::<f64>().map_err(|e| e.to_string())?),
            "-h" | "--help" => {
                println!("uso: hotkeys-poc [--keys Ctrl+Shift+Space] [--mode hold|toggle] [--no-tap-lock] [--capture] [--selftest] [--verbose] [--duration SEG]");
                std::process::exit(0);
            }
            o => return Err(format!("argumento desconhecido: {o}")),
        }
    }
    Ok(a)
}

fn name_of(o: &Output) -> String {
    match o {
        Output::Hotkey(e) => format!("{e:?}").to_lowercase(),
        Output::Capture(CaptureResult::Cancelled) => "capture: null".into(),
        Output::Capture(CaptureResult::Typing { label }) => format!("capture: error=typing label={label}"),
        Output::Capture(CaptureResult::Done { label, keys, typing }) => {
            format!("capture: label=\"{label}\" keys={keys:?} typing={typing}")
        }
    }
}

/// Logger minimo em stderr (a PoC nao precisa de env_logger).
struct StderrLogger;
impl log::Log for StderrLogger {
    fn enabled(&self, _: &log::Metadata) -> bool { true }
    fn log(&self, r: &log::Record) { eprintln!("[{}] hotkeys: {}", r.level(), r.args()); }
    fn flush(&self) {}
}
static LOGGER: StderrLogger = StderrLogger;

fn main() {
    let _ = log::set_logger(&LOGGER).map(|()| log::set_max_level(log::LevelFilter::Info));
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => { eprintln!("erro: {e}"); std::process::exit(2); }
    };
    let (tx, rx) = mpsc::channel::<HookMsg>();
    let mut hook = match Hook::start(tx) {
        Ok(h) => h,
        Err(e) => { eprintln!("erro: {e}"); std::process::exit(2); }
    };
    let code = if args.selftest { selftest(&rx) } else { run(&args, &rx) };
    hook.stop();
    std::process::exit(code);
}

fn run(args: &Args, rx: &Receiver<HookMsg>) -> i32 {
    let epoch = Instant::now();
    let ms = |t: Instant| t.duration_since(epoch).as_millis() as u64;
    let mut m = Hotkeys::new();
    m.configure(Some(&args.keys), Some(args.mode), Some(args.tap_to_lock));
    if args.capture {
        println!("captura: aperte a combinacao (ate 3 teclas) e solte; Esc cancela; 15 s de limite");
        m.begin_capture(0);
    } else {
        println!("atalho: {} | modo: {:?} | tap-to-lock: {} | Ctrl+C para sair", m.label(), args.mode, args.tap_to_lock);
    }
    loop {
        if let Some(d) = args.duration {
            if epoch.elapsed().as_secs_f64() >= d { return 0; }
        }
        let outs = match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(HookMsg::Resync(why)) => {
                println!("[{:>9.3}s] resync ({why:?}): teclas esquecidas", epoch.elapsed().as_secs_f64());
                m.resync()
            }
            Ok(HookMsg::Key(ev)) => {
                if args.verbose {
                    println!("  tecla {} {} (uiohook {} | vk {:#04x} scan {:#04x} ext {} injetada {})", keys::label(ev.code), if ev.down { "down" } else { "up" }, ev.code, ev.vk, ev.scan, ev.extended, ev.injected);
                }
                let o = m.on_key(KeyEvent { code: ev.code, down: ev.down, mods: Some(ev.mods), t_ms: ms(ev.at) });
                let lat = Instant::now().saturating_duration_since(ev.at).as_secs_f64() * 1000.0;
                for x in &o {
                    println!("[{:>9.3}s] {}   (hook->processado {:.3} ms)", ev.at.duration_since(epoch).as_secs_f64(), name_of(x), lat);
                }
                o
            }
            Err(RecvTimeoutError::Timeout) => m.tick(ms(Instant::now())),
            Err(RecvTimeoutError::Disconnected) => return 1,
        };
        if args.capture && outs.iter().any(|o| matches!(o, Output::Capture(_))) { return 0; }
        for x in m.tick(ms(Instant::now())) {
            println!("{}", name_of(&x));
            if args.capture { return 0; }
        }
    }
}

// ------------------------------------------------------------------ selftest

struct Harness<'a> {
    rx: &'a Receiver<HookMsg>,
    m: Hotkeys,
    epoch: Instant,
    out: Vec<Output>,
    inj: VecDeque<Instant>,
    hook_lat: Vec<Duration>,
    chan_lat: Vec<Duration>,
    send_failed: bool,
    raw_total: usize,
    raw_physical: usize,
    raw_foreign: usize,
}

const CTRL: u16 = 0x1D;
const SHIFT: u16 = 0x2A;
const SPACE: u16 = 0x39;
const ESC: u16 = 0x01;
const KEY_A: u16 = 0x1E;

impl Harness<'_> {
    fn key(&mut self, scan: u16, ext: bool, down: bool) {
        self.inj.push_back(Instant::now());
        if !win::send_key(scan, ext, down) {
            self.send_failed = true;
        }
        self.pump(12);
    }
    fn press(&mut self, scans: &[u16]) { for s in scans { self.key(*s, false, true); } }
    fn release(&mut self, scans: &[u16]) { for s in scans { self.key(*s, false, false); } }
    fn pump(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() { break; }
            if let Ok(msg) = self.rx.recv_timeout(left) {
                let ev = match msg {
                    HookMsg::Key(ev) => ev,
                    HookMsg::Resync(_) => continue,
                };
                self.raw_total += 1;
                if !ev.injected { self.raw_physical += 1; continue; }
                if ev.extra != win::SELFTEST_TAG { self.raw_foreign += 1; continue; }
                if let Some(t0) = self.inj.pop_front() {
                    self.hook_lat.push(ev.at.saturating_duration_since(t0));
                }
                if std::env::var_os("HOTKEYS_DEBUG").is_some() { eprintln!("  raw vk={:#04x} scan={:#04x} ext={} down={} -> {}", ev.vk, ev.scan, ev.extended, ev.down, ev.code); }
                self.chan_lat.push(ev.at.elapsed());
                let o = self.m.on_key(KeyEvent { code: ev.code, down: ev.down, mods: Some(ev.mods), t_ms: ev.at.duration_since(self.epoch).as_millis() as u64 });
                self.out.extend(o);
            }
        }
    }
    /// Injeta F15 (inofensiva) ate o hook enxergar; o Windows as vezes nao entrega entrada
    /// injetada (tela bloqueada/desligada, outro programa bloqueando entrada).
    fn preflight(&mut self) -> bool {
        let (nh, nc) = (self.hook_lat.len(), self.chan_lat.len());
        let ok = self.preflight_inner();
        self.hook_lat.truncate(nh);
        self.chan_lat.truncate(nc);
        self.inj.clear();
        ok
    }

    fn preflight_inner(&mut self) -> bool {
        for _ in 0..40 {
            let before = self.raw_total;
            self.key(0x6E, false, true); // F15 (scan 0x6E no Windows)
            self.key(0x6E, false, false);
            self.pump(100);
            if self.raw_total > before { return true; }
            std::thread::sleep(Duration::from_millis(500));
        }
        false
    }

    fn scenario(&mut self, name: &str, keys: &[u16], mode: Mode, tap: bool, want: Vec<Output>, body: impl Fn(&mut Self)) -> bool {
        let mut ok = false;
        for attempt in 1..=3 {
            if !self.preflight() { println!("        (entrada injetada indisponivel; abortando cenario)"); break; }
            self.m.set_enabled(true);
            self.m.reset();
            self.m.clear_pressed();
            self.m.configure(Some(keys), Some(mode), Some(tap));
            self.out.clear();
            self.inj.clear();
            body(self);
            self.pump(60);
            ok = self.out == want;
            if ok {
                println!("[ok]   {name}{}", if attempt > 1 { format!("  (na tentativa {attempt})") } else { String::new() });
                break;
            }
            println!("[falhou na tentativa {attempt}] {name}
        obtido: {}", self.out.iter().map(name_of).collect::<Vec<_>>().join(", "));
            self.pump(300);
        }
        println!("        esperado: {}", want.iter().map(name_of).collect::<Vec<_>>().join(", "));
        if !ok { println!("[FALHOU] {name}"); }
        ok
    }
}

fn selftest(rx: &Receiver<HookMsg>) -> i32 {
    let chord = keys::parse_chord("Ctrl+Shift+Space").unwrap();
    let mut h = Harness { rx, m: Hotkeys::new(), epoch: Instant::now(), out: vec![], inj: VecDeque::new(), hook_lat: vec![], chan_lat: vec![], send_failed: false, raw_total: 0, raw_physical: 0, raw_foreign: 0 };
    let hk = |e: Event| Output::Hotkey(e);
    let all = [CTRL, SHIFT, SPACE];
    println!("selftest: injetando teclas com SendInput (vao para a janela em foco; nao digite durante o teste)");
    h.pump(150);
    if !h.preflight() {
        println!("RESULTADO: FALHOU (o Windows nao entregou nenhuma tecla injetada ao hook em 20 s; sessao bloqueada/sem entrada?)");
        return 1;
    }
    let mut results = vec![];

    results.push(h.scenario("hold: Ctrl+Shift+Space segura -> start, solta space -> stop", &chord, Mode::Hold, false,
        vec![hk(Event::Start), hk(Event::Stop)], |h| {
            h.press(&all); h.pump(400); h.release(&[SPACE, SHIFT, CTRL]);
        }));
    results.push(h.scenario("hold: soltar qualquer tecla (Ctrl primeiro) encerra uma unica vez", &chord, Mode::Hold, false,
        vec![hk(Event::Start), hk(Event::Stop)], |h| {
            h.press(&all); h.pump(200); h.release(&[CTRL, SHIFT, SPACE]);
        }));
    results.push(h.scenario("Esc durante a gravacao -> cancel (soltar depois nao gera stop)", &chord, Mode::Hold, false,
        vec![hk(Event::Start), hk(Event::Cancel)], |h| {
            h.press(&all); h.pump(150); h.press(&[ESC]); h.release(&[ESC]); h.pump(100); h.release(&[SPACE, SHIFT, CTRL]);
        }));
    results.push(h.scenario("tap-to-lock: toque de 100 ms trava, novo acorde apos 400 ms para", &chord, Mode::Hold, true,
        vec![hk(Event::Start), hk(Event::Lock), hk(Event::Stop)], |h| {
            h.press(&all); h.pump(100); h.release(&[SPACE, SHIFT, CTRL]);
            h.pump(400);
            h.press(&all); h.pump(50); h.release(&[SPACE, SHIFT, CTRL]);
        }));
    results.push(h.scenario("tap-to-lock: Esc cancela a gravacao travada", &chord, Mode::Hold, true,
        vec![hk(Event::Start), hk(Event::Lock), hk(Event::Cancel)], |h| {
            h.press(&all); h.pump(80); h.release(&[SPACE, SHIFT, CTRL]);
            h.pump(100); h.press(&[ESC]); h.release(&[ESC]);
        }));
    results.push(h.scenario("toggle: primeiro acorde liga, segundo desliga", &chord, Mode::Toggle, true,
        vec![hk(Event::Start), hk(Event::Stop)], |h| {
            h.press(&all); h.release(&[SPACE, SHIFT, CTRL]);
            h.pump(100);
            h.press(&all); h.release(&[SPACE, SHIFT, CTRL]);
        }));
    results.push(h.scenario("Ctrl direito (extended) vale como Ctrl", &chord, Mode::Hold, false,
        vec![hk(Event::Start), hk(Event::Stop)], |h| {
            h.key(CTRL, true, true); h.press(&[SHIFT, SPACE]); h.pump(150);
            h.release(&[SPACE, SHIFT]); h.key(CTRL, true, false);
        }));
    results.push(h.scenario("tecla extra (A) antes do acorde impede o start", &chord, Mode::Hold, false,
        vec![], |h| {
            h.press(&[KEY_A]); h.press(&all); h.pump(100); h.release(&[SPACE, SHIFT, CTRL]); h.release(&[KEY_A]);
        }));
    results.push(h.scenario("captura: Ctrl+Shift+Space -> rotulo, 3 teclas, typing=true", &chord, Mode::Hold, false,
        vec![Output::Capture(CaptureResult::Done { label: "Ctrl+Shift+Space".into(), keys: vec![keys::CTRL, keys::SHIFT, keys::SPACE], typing: true })], |h| {
            h.m.begin_capture(0);
            h.press(&[SPACE, CTRL, SHIFT]); h.pump(50); h.release(&[SPACE, SHIFT, CTRL]);
        }));
    results.push(h.scenario("captura: Space sozinho -> error typing", &chord, Mode::Hold, false,
        vec![Output::Capture(CaptureResult::Typing { label: "Space".into() })], |h| {
            h.m.begin_capture(0);
            h.press(&[SPACE]); h.release(&[SPACE]);
        }));
    results.push(h.scenario("captura: Esc -> null", &chord, Mode::Hold, false,
        vec![Output::Capture(CaptureResult::Cancelled)], |h| {
            h.m.begin_capture(0);
            h.press(&[CTRL, ESC]); h.release(&[ESC, CTRL]);
        }));

    let stats = |name: &str, v: &[Duration]| {
        if v.is_empty() { println!("{name}: sem amostras"); return; }
        let ms: Vec<f64> = v.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
        let avg = ms.iter().sum::<f64>() / ms.len() as f64;
        let max = ms.iter().cloned().fold(0.0, f64::max);
        let min = ms.iter().cloned().fold(f64::MAX, f64::min);
        println!("{name}: n={} min={min:.3} ms media={avg:.3} ms max={max:.3} ms", ms.len());
    };
    println!();
    stats("latencia SendInput -> callback do hook", &h.hook_lat);
    stats("latencia callback -> consumidor (canal)", &h.chan_lat);

    println!("eventos crus recebidos pelo hook: {} (fisicos: {}, injetados por outros programas: {}, ignorados)", h.raw_total, h.raw_physical, h.raw_foreign);
    if h.send_failed { println!("AVISO: SendInput foi recusado (janela elevada em foco? UIPI)"); }
    let total = results.len();
    let passed = results.iter().filter(|r| **r).count();
    println!("\nselftest: {passed}/{total} cenarios ok");
    if passed == total && !h.hook_lat.is_empty() { println!("RESULTADO: OK"); 0 } else { println!("RESULTADO: FALHOU"); 1 }
}
