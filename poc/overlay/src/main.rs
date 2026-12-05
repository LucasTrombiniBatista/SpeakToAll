// Prova de conceito D4: overlay transparente que aparece sem roubar o foco.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::{thread, time::Duration};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use windows::core::{w, Interface};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

// Medidas logicas (96 dpi), iguais ao Electron: 360x110, 29 px acima da area util.
const W: i32 = 360;
const H: i32 = 110;
const MARGIN: i32 = 29;
const NOACT_BITS: u32 = WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0;
// Mesmos argumentos para todas as janelas: o WebView2 so compartilha processos com ambiente identico.
const BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection";

static VISIBLE: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

// Subclasse do HWND: o Windows nunca consegue tirar os bits nem ativar o overlay pelo mouse.
unsafe extern "system" fn overlay_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _d: usize) -> LRESULT {
    if msg == WM_STYLECHANGING && wp.0 as i32 == GWL_EXSTYLE.0 {
        let s = &mut *(lp.0 as *mut STYLESTRUCT);
        s.styleNew |= NOACT_BITS;
    } else if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    DefSubclassProc(h, msg, wp, lp)
}

fn low_memory(win: &WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    let _ = win.with_webview(|wv| unsafe {
        if let Ok(core) = wv.controller().CoreWebView2() {
            if let Ok(c) = core.cast::<ICoreWebView2_19>() {
                let _ = c.SetMemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
            }
        }
    });
}

fn overlay_builder<'a>(app: &'a AppHandle, label: &str) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
    WebviewWindowBuilder::new(app, label, WebviewUrl::App("overlay.html".into()))
        .inner_size(W as f64, H as f64)
        .transparent(true).decorations(false).always_on_top(true).skip_taskbar(true)
        .shadow(false).resizable(false).visible(false).additional_browser_args(BROWSER_ARGS)
}

fn create_overlay(app: &AppHandle) -> tauri::Result<()> {
    let win = overlay_builder(app, "overlay").focusable(false).build()?;
    win.set_ignore_cursor_events(true)?; // setters do tao primeiro...
    let hwnd = win.hwnd()?;
    unsafe {
        // ...e os estilos por ultimo, mais a subclasse que os protege.
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | NOACT_BITS as isize);
        let _ = SetWindowSubclass(hwnd, Some(overlay_proc), 1, 0);
    }
    low_memory(&win);
    Ok(())
}

// Posicao e tamanho fisicos a partir do DPI do monitor que tem o cursor. Chamada antes de mostrar.
fn position(hwnd: HWND) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let s = |v: i32| v * dx as i32 / 96;
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let wa = mi.rcWork;
            let (w, h) = (s(W), s(H));
            let (x, y) = (wa.left + (wa.right - wa.left - w) / 2, wa.bottom - h - s(MARGIN));
            let flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            // Duas vezes: a primeira pode disparar WM_DPICHANGED (o tao redimensiona), a segunda corrige.
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, flags);
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, flags);
        }
    }
}

fn show_hwnd(app: &AppHandle, label: &'static str) {
    let a = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = a.get_webview_window(label) {
            if let Ok(hwnd) = win.hwnd() {
                position(hwnd);
                VISIBLE.store(true, Ordering::Relaxed);
                unsafe { let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE); }
            }
        }
    });
}

#[tauri::command]
fn show_overlay(app: AppHandle) { show_hwnd(&app, "overlay"); }

#[tauri::command]
fn hide_overlay(app: AppHandle) {
    VISIBLE.store(false, Ordering::Relaxed);
    if let Some(Ok(hwnd)) = app.get_webview_window("overlay").map(|w| w.hwnd()) {
        unsafe { let _ = ShowWindow(hwnd, SW_HIDE); }
    }
}

// Niveis falsos a cada 50 ms, so enviados ao overlay e so enquanto ele esta visivel.
fn start_levels(app: AppHandle) {
    thread::spawn(move || {
        let (mut t, mut seed) = (0f32, 12345u32);
        while !STOP.load(Ordering::Relaxed) {
            if !VISIBLE.load(Ordering::Relaxed) { thread::sleep(Duration::from_millis(200)); continue; }
            let levels: Vec<f32> = (0..16).map(|i| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = (seed >> 16) as f32 / 65535.0;
                (0.5 + 0.35 * (t + i as f32 * 0.5).sin() + 0.15 * noise).clamp(0.0, 1.0)
            }).collect();
            let _ = app.emit_to("overlay", "level", levels);
            t += 0.3;
            thread::sleep(Duration::from_millis(50));
        }
    });
}

// Janela principal criada sob demanda e destruida ao fechar (o app fica so na bandeja).
fn open_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") { let _ = w.set_focus(); return; }
    if let Ok(w) = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("Overlay PoC").inner_size(480.0, 260.0).additional_browser_args(BROWSER_ARGS).build()
    {
        low_memory(&w);
    }
}

// ---------------------------------------------------------------- selftest

fn gui_info(thread_id: u32) -> (usize, usize) {
    let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    unsafe { let _ = GetGUIThreadInfo(thread_id, &mut gi); }
    (gi.hwndFocus.0 as usize, gi.hwndCaret.0 as usize)
}

// Janela alvo do proprio processo: um EDIT de nivel superior, com foco e cursor de texto.
fn spawn_target() -> Option<(HWND, u32)> {
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || unsafe {
        let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE | WINDOW_STYLE(0x4); // ES_MULTILINE
        let Ok(h) = CreateWindowExW(WINDOW_EX_STYLE(0), w!("EDIT"), w!("FocusTarget"), style, 100, 100, 500, 300, None, None, None, None)
        else { let _ = tx.send(None); return };
        let _ = tx.send(Some((h.0 as usize, windows::Win32::System::Threading::GetCurrentThreadId())));
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() { let _ = TranslateMessage(&m); DispatchMessageW(&m); }
    });
    rx.recv().ok().flatten().map(|(h, t)| (HWND(h as *mut _), t))
}

// Faz o processo "ser o ultimo a receber entrada" com uma tecla neutra (VK_NONAME) e traz o alvo a frente.
fn bring_to_front(w: HWND) {
    unsafe {
        let key = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0xFC), dwFlags: flags, ..Default::default() } },
        };
        SendInput(&[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)], std::mem::size_of::<INPUT>() as i32);
        let _ = SetForegroundWindow(w);
    }
}

// Um caso: alvo em primeiro plano -> mostra o overlay (`control` = janela comum com win.show()) -> confere.
fn run_case(app: &AppHandle, control: bool) -> bool {
    let Some((np, tid)) = spawn_target() else { println!("  erro: nao criei a janela alvo"); return false };
    let mut fg_ok = false;
    for _ in 0..30 {
        bring_to_front(np);
        thread::sleep(Duration::from_millis(100));
        if unsafe { GetForegroundWindow() } == np { fg_ok = true; break; }
    }
    if !fg_ok {
        let fg = unsafe { GetForegroundWindow() };
        println!("  AVISO: alvo nao ficou em primeiro plano (foreground: {:?}); caso invalido", fg.0);
        unsafe { let _ = PostMessageW(Some(np), WM_CLOSE, WPARAM(0), LPARAM(0)); let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)); }
        return false;
    }
    thread::sleep(Duration::from_millis(300));
    let base = gui_info(tid);
    println!("  alvo {:?} em primeiro plano; foco/cursor de texto iniciais: {:?}", np.0, base);
    let label = if control { "overlay_ctl" } else { "overlay" };
    if control {
        // Controle negativo: janela igual, mas SEM focusable(false), SEM estilos, SW_SHOW + SetForegroundWindow (o que um show()+focus() ingenuo faria).
        let a = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(w) = overlay_builder(&a, "overlay_ctl").build() {
                if let Ok(h) = w.hwnd() { position(h); unsafe { let _ = ShowWindow(h, SW_SHOW); let _ = SetForegroundWindow(h); } }
            }
        });
    } else {
        show_hwnd(app, "overlay");
    }
    let mut unchanged = true;
    let mut elapsed = 0;
    for ms in [500u64, 1500] {
        thread::sleep(Duration::from_millis(ms));
        elapsed += ms;
        let fg = unsafe { GetForegroundWindow() };
        let gi = gui_info(tid);
        let vis = app.get_webview_window(label).and_then(|w| w.is_visible().ok()).unwrap_or(false);
        let ex = app.get_webview_window(label).and_then(|w| w.hwnd().ok())
            .map(|h| unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 }).unwrap_or(0);
        let bits = ex & NOACT_BITS == NOACT_BITS;
        println!("  +{}ms: fg={:?} (igual={}) foco/caret={:?} (igual={}) overlay_visivel={} exstyle_tem_NOACTIVATE|TOOLWINDOW={}",
            elapsed, fg.0, fg == np, gi, gi == base, vis, bits);
        unchanged &= fg == np && gi == base && vis;
        if !control { unchanged &= bits; }
    }
    if control {
        if let Some(w) = app.get_webview_window("overlay_ctl") { let _ = w.destroy(); }
    } else {
        hide_overlay(app.clone());
    }
    unsafe { let _ = PostMessageW(Some(np), WM_CLOSE, WPARAM(0), LPARAM(0)); let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)); }
    thread::sleep(Duration::from_millis(300));
    unchanged
}

fn selftest(app: AppHandle) -> bool {
    println!("Caso positivo (overlay: focusable(false) + NOACTIVATE + SW_SHOWNOACTIVATE):");
    let pos = run_case(&app, false);
    println!("  resultado: {}", if pos { "PASS" } else { "FAIL" });
    println!("Controle negativo (janela comum + SW_SHOW + SetForegroundWindow; precisa FALHAR para o teste ser valido):");
    let neg = run_case(&app, true);
    println!("  resultado: {}", if neg { "PASS (INESPERADO: o teste nao detecta roubo de foco)" } else { "FAIL (esperado)" });
    let ok = pos && !neg;
    println!("{}", if ok { "SELFTEST OK" } else { "SELFTEST FALHOU" });
    ok
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let test = args.iter().any(|a| a == "--selftest");
    let open = args.iter().any(|a| a == "--open-main");
    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![show_overlay, hide_overlay])
        .setup(move |app| {
            let h = app.handle().clone();
            create_overlay(&h)?;
            start_levels(h.clone());
            let menu = Menu::with_items(&h, &[
                &MenuItem::with_id(&h, "open", "Abrir", true, None::<&str>)?,
                &MenuItem::with_id(&h, "quit", "Sair", true, None::<&str>)?,
            ])?;
            TrayIconBuilder::new()
                .icon(h.default_window_icon().unwrap().clone())
                .menu(&menu)
                .on_menu_event(|app, e| if e.id.as_ref() == "open" { open_main(app) } else { app.exit(0) })
                .build(&h)?;
            if open && !test { open_main(&h); }
            if test {
                // Anexa ao console do processo pai para o println aparecer (ou use redirecionamento).
                unsafe { let _ = windows::Win32::System::Console::AttachConsole(u32::MAX); }
                thread::spawn(move || {
                    thread::sleep(Duration::from_secs(3)); // deixa o webview carregar
                    let ok = selftest(h.clone());
                    h.exit(if ok { 0 } else { 1 });
                });
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("erro ao construir o app");
    app.run(|_app, event| match event {
        // Fechar a janela principal nao encerra o app: ele continua na bandeja.
        RunEvent::ExitRequested { api, code, .. } if code.is_none() => api.prevent_exit(),
        RunEvent::Exit => STOP.store(true, Ordering::Relaxed),
        _ => {}
    });
}
