//! Hook global de teclado (WH_KEYBOARD_LL) e injecao de teclas (SendInput).
//! O hook e passivo: o callback so empurra o evento num canal e sempre chama CallNextHookEx.
//!
//! A thread do hook tambem hospeda uma janela oculta (de nivel superior, nao message-only:
//! mensagens de broadcast como WM_POWERBROADCAST nao chegam a message-only windows) que:
//!  * roda um watchdog (WM_TIMER, 5 s) e reinstala o hook se ele ficar mudo (ver `watchdog`);
//!  * reinstala o hook e manda `Resync` ao consumidor na retomada do PC (PBT_APMRESUMEAUTOMATIC)
//!    e no desbloqueio da sessao (WTS_SESSION_UNLOCK).
use crate::keys;
use crate::machine::Mods;
use crate::watchdog;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub use crate::keys::{APP_INJECT_TAG, SELFTEST_TAG};

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::{RegisterRawInputDevices, RAWINPUTDEVICE, RIDEV_INPUTSINK, RIDEV_REMOVE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD,
    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE,
    MAPVK_VK_TO_VSC_EX, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    KillTimer, PeekMessageW, PostThreadMessageW, RegisterClassW, SetTimer, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, UnregisterClassW, HHOOK, KBDLLHOOKSTRUCT, MSG,
    PM_NOREMOVE, WH_KEYBOARD_LL, WINDOW_EX_STYLE, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
    WNDCLASSW, WS_OVERLAPPED,
};

const WM_TIMER: u32 = 0x0113;
const WM_INPUT: u32 = 0x00FF;
const WM_POWERBROADCAST: u32 = 0x0218;
const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
const PBT_APMRESUMEAUTOMATIC: usize = 0x12;
const WTS_SESSION_UNLOCK: usize = 0x8;
const WATCHDOG_TIMER_ID: usize = 1;
const WATCHDOG_MS: u32 = 5000;

/// Evento cru do hook, ja com o codigo no formato uiohook.
#[derive(Clone, Copy, Debug)]
pub struct RawEvent {
    pub code: u16,
    pub down: bool,
    pub mods: Mods,
    pub injected: bool,
    /// `dwExtraInfo` do evento (0 para teclado fisico).
    pub extra: usize,
    pub vk: u32,
    pub scan: u32,
    pub extended: bool,
    pub at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResyncReason {
    /// Retomada de suspensao/hibernacao.
    Resume,
    /// Desbloqueio da sessao (Win+L).
    Unlock,
    /// O watchdog achou o hook mudo e o reinstalou (keyups podem ter se perdido).
    Watchdog,
}

/// O que o hook entrega ao consumidor.
#[derive(Clone, Copy, Debug)]
pub enum HookMsg {
    Key(RawEvent),
    /// Keyups podem ter se perdido: o consumidor deve chamar `Hotkeys::resync()`.
    Resync(ResyncReason),
}

/// Canal do hook em execucao. Preenchido so depois que o hook foi instalado e limpo no `stop`,
/// o que permite `start()` -> `stop()` -> `start()` no mesmo processo.
static TX: Mutex<Option<Sender<HookMsg>>> = Mutex::new(None);
/// `GetTickCount()` do ultimo evento visto pelo callback (alimenta o watchdog).
static LAST_EVENT_TICK: AtomicU32 = AtomicU32::new(0);
/// `GetTickCount()` do ultimo WM_INPUT de TECLADO (Raw Input na janela oculta). O mouse nao
/// entra aqui, diferente de `GetLastInputInfo`; e a referencia independente do watchdog.
static KEYBOARD_TICK: AtomicU32 = AtomicU32::new(0);
/// true enquanto a thread do hook existe; `start()` so passa com false -> true e a propria
/// thread libera ao sair.
static RUNNING: AtomicBool = AtomicBool::new(false);

struct RunGuard;
impl Drop for RunGuard {
    fn drop(&mut self) { RUNNING.store(false, Ordering::SeqCst); }
}

struct ThreadState {
    hook: Option<HHOOK>,
    prev_input: u32,
}

thread_local! {
    // So a thread do hook acessa isto (callback, window proc e laco de mensagens).
    static STATE: RefCell<ThreadState> = const { RefCell::new(ThreadState { hook: None, prev_input: 0 }) };
}

fn send(msg: HookMsg) {
    if let Ok(g) = TX.lock() {
        if let Some(tx) = g.as_ref() {
            let _ = tx.send(msg);
        }
    }
}

/// Estado dos modificadores no momento do callback.
///
/// PREMISSA: o Windows so atualiza o estado assincrono de teclas DEPOIS que o hook devolve, entao
/// aqui valem os eventos anteriores, nao o do evento em curso. A maquina de estados so usa
/// estas flags para podar OUTRAS teclas "presas" e nunca a do proprio evento
/// (ver o teste `flags_atrasadas_nao_removem_o_proprio_modificador`).
fn pressed(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

unsafe extern "system" fn hook_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode == 0 /* HC_ACTION */ {
        let at = Instant::now();
        LAST_EVENT_TICK.store(GetTickCount(), Ordering::Relaxed);
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if !keys::is_own_injection(kb.dwExtraInfo) {
            let down = wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN;
            let mut extended = kb.flags.0 & 0x01 != 0;
            let injected = kb.flags.0 & 0x10 != 0;
            let mut scan = kb.scanCode;
            if scan == 0 {
                // Alguns injetores (keybd_event so com VK, AutoHotkey, acesso remoto) nao enviam scan code.
                let m = MapVirtualKeyW(kb.vkCode, MAPVK_VK_TO_VSC_EX);
                scan = m & 0xFF;
                extended = extended || (m >> 8) == 0xE0;
            }
            if let Some(code) = keys::from_windows(kb.vkCode, scan, extended) {
                let mods = Mods {
                    ctrl: pressed(VK_CONTROL.0),
                    alt: pressed(VK_MENU.0),
                    shift: pressed(VK_SHIFT.0),
                    meta: pressed(VK_LWIN.0) || pressed(VK_RWIN.0),
                };
                send(HookMsg::Key(RawEvent { code, down, mods, injected, extra: kb.dwExtraInfo, vk: kb.vkCode, scan, extended, at }));
            }
        }
    }
    CallNextHookEx(None, ncode, wparam, lparam) // passivo: nunca engole a tecla
}

unsafe fn install_hook() -> Result<HHOOK, String> {
    let hmod = GetModuleHandleW(None).ok();
    let h = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), hmod.map(|h| h.into()), 0)
        .map_err(|e| format!("SetWindowsHookExW falhou: {e}"))?;
    LAST_EVENT_TICK.store(GetTickCount(), Ordering::Relaxed);
    Ok(h)
}

/// Troca o hook por um novo (o antigo pode ter sido removido pelo Windows sem aviso).
unsafe fn reinstall_hook() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(h) = s.hook.take() {
            let _ = UnhookWindowsHookEx(h);
        }
        match install_hook() {
            Ok(h) => s.hook = Some(h),
            Err(e) => log::error!("{e}"),
        }
    });
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_INPUT => {
            // So chega para o teclado (registramos usage page 1 / usage 6). Nao lemos o payload.
            KEYBOARD_TICK.store(GetTickCount(), Ordering::Relaxed);
            DefWindowProcW(hwnd, msg, wparam, lparam) // o sistema exige DefWindowProc para limpar o WM_INPUT
        }
        WM_TIMER if wparam.0 == WATCHDOG_TIMER_ID => {
            let kbd = KEYBOARD_TICK.load(Ordering::Relaxed);
            let prev = STATE.with(|s| std::mem::replace(&mut s.borrow_mut().prev_input, kbd));
            if watchdog::should_reinstall(prev, kbd, LAST_EVENT_TICK.load(Ordering::Relaxed)) {
                log::warn!("hook mudo com teclado ativo (Raw Input); reinstalando");
                reinstall_hook();
                send(HookMsg::Resync(ResyncReason::Watchdog));
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST if wparam.0 == PBT_APMRESUMEAUTOMATIC => {
            reinstall_hook();
            send(HookMsg::Resync(ResyncReason::Resume));
            LRESULT(1)
        }
        WM_WTSSESSION_CHANGE if wparam.0 == WTS_SESSION_UNLOCK => {
            reinstall_hook();
            send(HookMsg::Resync(ResyncReason::Unlock));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub struct Hook {
    /// Problemas nao fatais na partida (ex.: sem janela oculta = sem watchdog/retomada/desbloqueio).
    pub warnings: Vec<String>,
    thread_id: u32,
    join: Option<JoinHandle<()>>,
}

impl Hook {
    /// Instala o hook numa thread propria com loop de mensagens. Um hook por vez no processo;
    /// depois de `stop()` (ou drop) pode-se chamar `start()` de novo.
    pub fn start(tx: Sender<HookMsg>) -> Result<Hook, String> {
        if RUNNING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Err("hook ja instalado neste processo".to_string());
        }
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(u32, Vec<String>), String>>();
        let tx_for_thread = tx;
        let spawned = std::thread::Builder::new().name("keyboard-hook".into()).spawn(move || unsafe {
            let _running = RunGuard; // libera RUNNING quando a thread terminar, por qualquer caminho
            let hook = match install_hook() {
                Ok(h) => h,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let mut warnings: Vec<String> = Vec::new();
            let hinst = GetModuleHandleW(None).ok().map(|h| h.into());
            let class = w!("SpeakToAllHotkeysPocWnd");
            let wc = WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: hinst.unwrap_or_default(), lpszClassName: class, ..Default::default() };
            let class_ok = RegisterClassW(&wc) != 0;
            if !class_ok {
                warnings.push("RegisterClassW falhou: sem janela oculta, logo sem watchdog nem reinstalacao na retomada/desbloqueio".into());
            }
            let hwnd = if class_ok {
                match CreateWindowExW(WINDOW_EX_STYLE(0), class, w!(""), WS_OVERLAPPED, 0, 0, 0, 0, None, None, hinst, None) {
                    Ok(h) => Some(h),
                    Err(e) => {
                        warnings.push(format!("CreateWindowExW falhou ({e}): sem watchdog nem reinstalacao na retomada/desbloqueio"));
                        None
                    }
                }
            } else {
                None
            };
            let mut wts = false;
            let mut raw = false;
            if let Some(h) = hwnd {
                wts = WTSRegisterSessionNotification(h, NOTIFY_FOR_THIS_SESSION).is_ok();
                if !wts {
                    warnings.push("WTSRegisterSessionNotification falhou: sem reinstalacao no desbloqueio".into());
                }
                // Raw Input de teclado (usage page 1, usage 6) na janela oculta: referencia do watchdog.
                let rid = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_INPUTSINK, hwndTarget: h };
                raw = RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32).is_ok();
                if raw {
                    SetTimer(Some(h), WATCHDOG_TIMER_ID, WATCHDOG_MS, None);
                } else {
                    warnings.push("RegisterRawInputDevices falhou: watchdog desativado".into());
                }
            }
            KEYBOARD_TICK.store(0, Ordering::Relaxed);
            STATE.with(|s| *s.borrow_mut() = ThreadState { hook: Some(hook), prev_input: 0 });
            // Publica o canal so agora que o hook esta instalado.
            if let Ok(mut g) = TX.lock() {
                *g = Some(tx_for_thread);
            }
            // Forca a criacao da fila de mensagens antes de avisar que esta pronto; sem isso o
            // PostThreadMessageW(WM_QUIT) do stop() pode falhar.
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            let _ = ready_tx.send(Ok((GetCurrentThreadId(), warnings)));
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            // Limpeza: o canal sai de cena antes de desinstalar o hook.
            if let Ok(mut g) = TX.lock() {
                *g = None;
            }
            if let Some(h) = hwnd {
                let _ = KillTimer(Some(h), WATCHDOG_TIMER_ID);
                if raw {
                    let rid = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_REMOVE, hwndTarget: HWND::default() };
                    let _ = RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32);
                }
                if wts {
                    let _ = WTSUnRegisterSessionNotification(h);
                }
                let _ = DestroyWindow(h);
            }
            if class_ok {
                let _ = UnregisterClassW(class, hinst);
            }
            STATE.with(|s| {
                if let Some(h) = s.borrow_mut().hook.take() {
                    let _ = UnhookWindowsHookEx(h);
                }
            });
        });
        let join = match spawned {
            Ok(j) => j,
            Err(e) => {
                RUNNING.store(false, Ordering::SeqCst);
                return Err(e.to_string());
            }
        };
        let (thread_id, warnings) = ready_rx.recv().map_err(|e| e.to_string())??;
        for w in &warnings {
            log::warn!("{w}");
        }
        Ok(Hook { warnings, thread_id, join: Some(join) })
    }

    pub fn stop(&mut self) {
        let Some(j) = self.join.take() else { return };
        let mut posted = false;
        for _ in 0..20 {
            if unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok() {
                posted = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if posted {
            let _ = j.join();
        } else {
            // Nao ha como acordar a thread: nao travar o chamador esperando por ela.
            log::error!("PostThreadMessageW(WM_QUIT) falhou; thread do hook nao sera aguardada");
            if let Ok(mut g) = TX.lock() {
                *g = None;
            }
        }
    }
}

impl Drop for Hook {
    fn drop(&mut self) { self.stop(); }
}

/// Injeta uma tecla por scan code com a marca do selftest (passa pelo hook como "injected").
/// Devolve false se o Windows recusou (ex.: UIPI com janela elevada em foco).
pub fn send_key(scan: u16, extended: bool, down: bool) -> bool {
    send_key_tagged(scan, extended, down, SELFTEST_TAG)
}

/// Igual a `send_key`, com `dwExtraInfo` escolhido. O app usa `APP_INJECT_TAG` para que o
/// proprio hook ignore as teclas que ele mesmo injeta (ex.: colar com Ctrl+V).
pub fn send_key_tagged(scan: u16, extended: bool, down: bool, tag: usize) -> bool {
    let mut flags = KEYEVENTF_SCANCODE;
    if extended { flags |= KEYEVENTF_EXTENDEDKEY; }
    if !down { flags |= KEYEVENTF_KEYUP; }
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: Default::default(), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: tag },
        },
    };
    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) == 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// start -> stop -> start de novo no mesmo processo (so instala o hook; nao precisa de teclado).
    #[test]
    fn start_stop_start() {
        for round in 1..=2 {
            let (tx, rx) = mpsc::channel::<HookMsg>();
            let mut h = Hook::start(tx).unwrap_or_else(|e| panic!("rodada {round}: {e}"));
            // Com um hook ativo, um segundo start e recusado.
            let (tx2, _rx2) = mpsc::channel::<HookMsg>();
            assert!(Hook::start(tx2).is_err());
            h.stop();
            assert!(!RUNNING.load(Ordering::SeqCst), "RUNNING deve ser liberado quando a thread sai");
            assert!(h.warnings.is_empty(), "{:?}", h.warnings);
            // Depois do stop o canal foi derrubado: o receptor ve a desconexao.
            assert!(matches!(rx.recv_timeout(Duration::from_millis(500)), Err(mpsc::RecvTimeoutError::Disconnected)));
        }
    }
}
