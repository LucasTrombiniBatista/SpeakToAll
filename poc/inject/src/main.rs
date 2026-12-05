//! CLI do PoC. `inject-poc --selftest` roda o teste automatizado contra uma janela Win32 propria
//! (controle EDIT). `inject-poc --text "..." [--mode paste|type] [--delay-ms N]` injeta no app em foco.

use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

use inject_poc::{
    clipboard_get, clipboard_get_formats, clipboard_set, clipboard_set_formats, flush, inject, inject_async_with,
    inject_with, Mode, Options,
};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, INPUT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const EXPECTED: &str = "olá ção 你好 😀 \"aspas\"";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--selftest") {
        std::process::exit(selftest());
    }
    let get = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let Some(text) = get("--text") else {
        eprintln!("uso: inject-poc --selftest | --text \"...\" [--mode paste|type] [--delay-ms N]");
        std::process::exit(2);
    };
    let mode = if get("--mode").as_deref() == Some("type") { Mode::Type } else { Mode::Paste };
    let delay: u64 = get("--delay-ms").and_then(|s| s.parse().ok()).unwrap_or(3000);
    eprintln!("injetando em {delay} ms no app em foco (modo {mode:?})...");
    thread::sleep(Duration::from_millis(delay));
    let t = Instant::now();
    match inject(&text, mode) {
        Ok(()) => {
            flush();
            eprintln!("ok ({} ms)", t.elapsed().as_millis());
        }
        Err(e) => {
            eprintln!("ERRO: {e}");
            std::process::exit(1);
        }
    }
}

// ------------------------------------------------------------ janela de teste

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_DESTROY {
        PostQuitMessage(0);
        return LRESULT(0);
    }
    DefWindowProcW(h, m, w, l)
}

struct TestWindow {
    top: isize,
    edit: isize,
    thread_id: u32,
}

impl TestWindow {
    fn top(&self) -> HWND { HWND(self.top as *mut _) }
    fn edit(&self) -> HWND { HWND(self.edit as *mut _) }

    fn spawn() -> TestWindow {
        let (tx, rx) = channel();
        thread::spawn(move || unsafe {
            let hinst = GetModuleHandleW(None).unwrap();
            let class = w!("SpeakToAllInjectTest");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                lpszClassName: class,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                ..Default::default()
            };
            RegisterClassW(&wc);
            let top = CreateWindowExW(
                WS_EX_TOPMOST,
                class,
                w!("SpeakToAll inject selftest"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                200, 200, 700, 300,
                None, None, Some(hinst.into()), None,
            )
            .unwrap();
            // ES_MULTILINE (0x4) | ES_AUTOVSCROLL (0x40)
            let edit = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(0x44),
                0, 0, 680, 250,
                Some(top), None, Some(hinst.into()), None,
            )
            .unwrap();
            let _ = ShowWindow(top, SW_SHOW);
            let _ = SetForegroundWindow(top);
            let _ = SetFocus(Some(edit));
            tx.send((top.0 as isize, edit.0 as isize, GetCurrentThreadId())).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
        let (top, edit, thread_id) = rx.recv().unwrap();
        TestWindow { top, edit, thread_id }
    }

    fn text(&self) -> String {
        unsafe {
            let n = SendMessageW(self.edit(), WM_GETTEXTLENGTH, None, None).0 as usize;
            let mut buf = vec![0u16; n + 2];
            let got = SendMessageW(self.edit(), WM_GETTEXT, Some(WPARAM(buf.len())), Some(LPARAM(buf.as_mut_ptr() as isize))).0 as usize;
            String::from_utf16_lossy(&buf[..got])
        }
    }

    fn clear(&self) {
        unsafe {
            SendMessageW(self.edit(), WM_SETTEXT, None, Some(LPARAM(w!("").as_ptr() as isize)));
        }
    }

    /// Garante que a janela de teste e a foreground e o EDIT tem o foco de teclado.
    fn focus(&self) -> bool {
        for n in 0..100 {
            unsafe {
                if GetForegroundWindow() == self.top() && GetFocus_of(self.thread_id) == self.edit() {
                    return true;
                }
                // Trava de foreground: anexar a thread do foreground atual libera o SetForegroundWindow.
                let fg = GetForegroundWindow();
                let fg_tid = GetWindowThreadProcessId(fg, None);
                let me0 = GetCurrentThreadId();
                if fg_tid != 0 && fg_tid != me0 {
                    let _ = windows::Win32::System::Threading::AttachThreadInput(me0, fg_tid, true);
                    let _ = BringWindowToTop(self.top());
                    let _ = SetForegroundWindow(self.top());
                    let _ = windows::Win32::System::Threading::AttachThreadInput(me0, fg_tid, false);
                } else {
                    let _ = SetForegroundWindow(self.top());
                }
                if n % 5 == 4 {
                    SwitchToThisWindow(self.top(), true);
                }
                if n % 10 == 9 {
                    // Ultimo recurso (foreground preso em app elevado, ex.: Gerenciador de Tarefas):
                    // um clique real do mouse na NOSSA janela a ativa de forma legitima (mesma integridade,
                    // entao o UIPI nao bloqueia). Move o cursor do usuario; so acontece no teste.
                    use windows::Win32::UI::Input::KeyboardAndMouse as km;
                    let _ = SetWindowPos(self.top(), Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                    let mut r = windows::Win32::Foundation::RECT::default();
                    let _ = GetWindowRect(self.top(), &mut r);
                    let _ = SetCursorPos((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                    let m = |f: km::MOUSE_EVENT_FLAGS| km::INPUT {
                        r#type: km::INPUT_MOUSE,
                        Anonymous: km::INPUT_0 { mi: km::MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: f, time: 0, dwExtraInfo: 0 } },
                    };
                    km::SendInput(&[m(km::MOUSEEVENTF_LEFTDOWN), m(km::MOUSEEVENTF_LEFTUP)], std::mem::size_of::<INPUT>() as i32);
                    let _ = SetForegroundWindow(self.top());
                }
                // SetFocus so vale para a thread dona; AttachThreadInput resolve de fora.
                let me = GetCurrentThreadId();
                let _ = windows::Win32::System::Threading::AttachThreadInput(me, self.thread_id, true);
                let _ = SetFocus(Some(self.edit()));
                let _ = windows::Win32::System::Threading::AttachThreadInput(me, self.thread_id, false);
            }
            thread::sleep(Duration::from_millis(50));
        }
        false
    }

    fn close(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.top()), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

#[allow(non_snake_case)]
unsafe fn GetFocus_of(thread_id: u32) -> HWND {
    let mut gti = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    if GetGUIThreadInfo(thread_id, &mut gti).is_ok() { gti.hwndFocus } else { HWND::default() }
}

// ------------------------------------------------------------ selftest

fn wait_text(win: &TestWindow, expected: &str, timeout_ms: u64) -> (bool, u128) {
    let t = Instant::now();
    while t.elapsed().as_millis() < timeout_ms as u128 {
        if win.text() == expected {
            return (true, t.elapsed().as_millis());
        }
        thread::sleep(Duration::from_millis(2));
    }
    (false, t.elapsed().as_millis())
}

fn selftest() -> i32 {
    inject_poc::assert_input_size();
    println!("sizeof(INPUT) = {} (ok)", std::mem::size_of::<INPUT>());
    let win = TestWindow::spawn();
    let mut failures = 0;
    let mut check = |name: &str, ok: bool, detail: String| {
        println!("[{}] {name}{}", if ok { "PASS" } else { "FAIL" }, if detail.is_empty() { String::new() } else { format!(" - {detail}") });
        if !ok { failures += 1; }
    };

    let sentinel = format!("SENTINEL-{}-clipboard \u{2713}", std::process::id());
    for (name, mode) in [("paste", Mode::Paste), ("type", Mode::Type)] {
        win.clear();
        let focused = win.focus();
        let dbg = unsafe {
            let fg = GetForegroundWindow();
            let mut t = [0u16; 128];
            let n = GetWindowTextW(fg, &mut t) as usize;
            format!("foreground={:?} no_cursor={:?} top={:?} titulo={:?} focus_ok={}", fg.0, { let mut pt = windows::Win32::Foundation::POINT::default(); let _ = GetCursorPos(&mut pt); WindowFromPoint(pt).0 }, win.top, String::from_utf16_lossy(&t[..n]), GetFocus_of(win.thread_id) == win.edit())
        };
        check(&format!("{name}: janela de teste em foco"), focused, if focused { String::new() } else { dbg });
        if !focused { continue; }
        clipboard_set(&sentinel).expect("set sentinel");
        thread::sleep(Duration::from_millis(100));
        let t0 = Instant::now();
        let r = inject_with(EXPECTED, &Options::new(mode).with_target(win.top));
        let t_inject = t0.elapsed().as_millis();
        check(&format!("{name}: inject retornou Ok"), r.is_ok(), format!("{r:?}"));
        let (matched, t_wait) = wait_text(&win, EXPECTED, 3000);
        let got = win.text();
        check(&format!("{name}: texto no controle"), matched,
            format!("inject()={t_inject} ms, +{t_wait} ms ate o texto aparecer; lido={got:?} ({} unid. UTF-16)", got.encode_utf16().count()));
        flush();
        let t_flush = t0.elapsed().as_millis();
        let clip = clipboard_get().ok().flatten();
        check(&format!("{name}: clipboard restaurado ao sentinel"), clip.as_deref() == Some(sentinel.as_str()),
            format!("total ate fila vazia={t_flush} ms; clipboard={clip:?}"));
    }

    // Clipboard so com imagem (DIB) + arquivos (HDROP), sem texto: tem que voltar depois da colagem.
    win.clear();
    if win.focus() {
        let mut dib = Vec::new();
        for v in [40u32, 2, 2] { dib.extend_from_slice(&v.to_le_bytes()); } // biSize, w, h
        dib.extend_from_slice(&1u16.to_le_bytes()); // planes
        dib.extend_from_slice(&32u16.to_le_bytes()); // bpp
        for v in [0u32, 16, 0, 0, 0, 0] { dib.extend_from_slice(&v.to_le_bytes()); }
        dib.extend((0..16u8).map(|b| b.wrapping_mul(17)));
        let mut drop = Vec::new();
        for v in [20u32, 0, 0, 0, 1] { drop.extend_from_slice(&v.to_le_bytes()); }
        for u in "C:/Windows/notepad.exe  ".encode_utf16() { drop.extend_from_slice(&u.to_le_bytes()); }
        clipboard_set_formats(vec![(8, dib.clone()), (15, drop.clone())]).expect("set formats");
        thread::sleep(Duration::from_millis(100));
        let r = inject_with(EXPECTED, &Options::new(Mode::Paste).with_target(win.top));
        let (matched, _) = wait_text(&win, EXPECTED, 3000);
        flush();
        let snap = clipboard_get_formats().expect("get formats");
        let find = |f: u32| snap.formats.iter().find(|(k, _)| *k == f).map(|(_, b)| b.clone());
        // GlobalSize pode arredondar para cima: o conteudo original tem que ser prefixo, e o resto zeros.
        let same = |orig: &Vec<u8>, got: Option<Vec<u8>>| got.is_some_and(|g| g.starts_with(orig) && g[orig.len()..].iter().all(|&b| b == 0));
        let has_text = find(13).is_some();
        check("formatos: paste com clipboard = imagem DIB + arquivos HDROP", r.is_ok() && matched,
            format!("inject={r:?}; texto colado={matched}"));
        check("formatos: DIB restaurado", same(&dib, find(8)), format!("{} bytes", find(8).map_or(0, |b| b.len())));
        check("formatos: HDROP restaurado", same(&drop, find(15)), format!("{} bytes", find(15).map_or(0, |b| b.len())));
        check("formatos: texto colado nao ficou no clipboard", !has_text, String::new());
    } else {
        check("formatos: janela em foco", false, String::new());
    }

    // Fila serial: 6 injecoes simultaneas (modos misturados) nao podem se intercalar.
    // Se outro app roubar o foco no meio (SendInput vai para a janela em foco), o resultado nao diz
    // nada sobre o injetor: repete ate 3 vezes, so nesse caso.
    let tokens: Vec<String> = (0..6).map(|i| format!("[T{i}:{}]", "abcdefghij".repeat(4))).collect();
    let total: usize = tokens.iter().map(|t| t.len()).sum();
    let top = win.top;
    for attempt in 1..=3 {
        win.clear();
        if !win.focus() {
            check("fila: janela em foco", false, String::new());
            break;
        }
        clipboard_set(&sentinel).expect("set sentinel");
        let t0 = Instant::now();
        let handles: Vec<_> = tokens.iter().enumerate().map(|(i, t)| {
            let t = t.clone();
            let o = Options::new(if i % 2 == 0 { Mode::Type } else { Mode::Paste }).with_target(top);
            thread::spawn(move || inject_async_with(&t, &o).recv().unwrap())
        }).collect();
        let all_ok = handles.into_iter().map(|h| h.join().unwrap()).all(|r| r.is_ok());
        let t_end = Instant::now();
        while win.text().len() < total && t_end.elapsed().as_millis() < 2000 { thread::sleep(Duration::from_millis(5)); }
        flush();
        let got = win.text();
        let still_focused = unsafe { GetForegroundWindow() == win.top() };
        let intact = tokens.iter().all(|t| got.contains(t.as_str()));
        let ok = all_ok && intact && got.len() == total;
        if !ok && !still_focused && attempt < 3 {
            println!("[....] fila: foco roubado por outro app na tentativa {attempt}; repetindo");
            continue;
        }
        check("fila: 6 injecoes concorrentes sem intercalar", ok,
            format!("tentativa {attempt}; {} ms; len={}/{total}; em foco ao final={still_focused}; texto={got:?}", t0.elapsed().as_millis(), got.len()));
        let clip = clipboard_get().ok().flatten();
        check("fila: clipboard restaurado ao sentinel", clip.as_deref() == Some(sentinel.as_str()), format!("clipboard={clip:?}"));
        break;
    }

    win.close();
    if failures == 0 { println!("PASS"); 0 } else { println!("FAIL ({failures} verificacoes falharam)"); 1 }
}
