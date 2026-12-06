// Overlay do ditado: a pílula de gravação, uma janela que aparece SEM roubar o foco (decisão D4).
// Porte de `createOverlay`/`showOverlay`/`overlayCommand` de `src/main/windows.js`, sobre o PoC `poc/overlay`.
//
// Por que o foco não se perde: o texto do ditado vai para a janela que está em foco quando a
// transcrição termina. Se o overlay ativasse, o `Ctrl+V` cairia nele.
//
// - a janela nasce `focusable(false)` e ignora o mouse;
// - `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` entram POR ÚLTIMO (depois dos setters do tao, que podem
//   reescrever o estilo) e uma subclasse do HWND os reinsere em `WM_STYLECHANGING` e devolve
//   `MA_NOACTIVATE` em `WM_MOUSEACTIVATE`;
// - mostrar é `SetWindowPos(SWP_NOACTIVATE)` + `ShowWindow(SW_SHOWNOACTIVATE)`;
// - NUNCA chamar `show()` ou `set_focus()` do Tauri nesta janela: a garantia depende disso.
//
// O overlay só exibe. Quem grava é o Rust; os níveis chegam pelo evento `audio:level`.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

use serde_json::{json, Value};
use tauri::{webview::PageLoadEvent, AppHandle, Emitter, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL};
use windows::{
    core::Interface,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST},
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                GetCursorPos, GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_EXSTYLE, HWND_TOPMOST, MA_NOACTIVATE, STYLESTRUCT, SWP_NOACTIVATE, SWP_NOOWNERZORDER,
                SW_HIDE, SW_SHOWNOACTIVATE, WM_DPICHANGED, WM_MOUSEACTIVATE, WM_NCDESTROY, WM_STYLECHANGING, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
            },
        },
    },
};

use crate::{lock, windows as app_windows};

pub const LABEL: &str = "overlay";
/// Comando para a pílula: `{type: start | stop | cancel | lock | transcribing | done | error, labels, ...}`.
pub const COMMAND_EVENT: &str = "overlay:command";

// Medidas lógicas (96 dpi), iguais às do Electron: 360x110, com 29 px entre a pílula e a base da área útil.
// A janela é maior que a pílula para a sombra não ser cortada.
const WIDTH: i32 = 360;
const HEIGHT: i32 = 110;
const MARGIN: i32 = 29;
const NOACTIVATE_BITS: u32 = WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0;
/// Comandos que mostram a pílula (os outros só mexem no que já está na tela).
const SHOWING: [&str; 4] = ["start", "transcribing", "done", "error"];
/// Comandos guardados enquanto a página do overlay ainda carrega (só os primeiros ficam).
const MAX_PENDING: usize = 8;

/// A página do overlay já carregou e escuta `overlay:command`. Só muda com `PENDING` travado, junto
/// com a fila: assim um comando nunca é guardado depois de a fila ter sido esvaziada nem passa na frente dela.
static READY: AtomicBool = AtomicBool::new(false);
static PENDING: Mutex<Vec<Value>> = Mutex::new(Vec::new());

/// Cria a janela, oculta. A página carrega agora e fica pronta para o primeiro ditado.
pub fn create<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("overlay/overlay.html".into()))
        .inner_size(WIDTH as f64, HEIGHT as f64)
        .transparent(true)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .shadow(false)
        .resizable(false)
        .visible(false)
        .focusable(false)
        // O mesmo ambiente do WebView2 da janela principal: com argumentos diferentes ele recusa a segunda.
        .additional_browser_args(app_windows::BROWSER_ARGS)
        .on_page_load(|webview, payload| {
            let mut pending = lock(&PENDING);
            match payload.event() {
                // Recarregou: até terminar, os comandos voltam a esperar.
                PageLoadEvent::Started => READY.store(false, Ordering::SeqCst),
                PageLoadEvent::Finished => {
                    READY.store(true, Ordering::SeqCst);
                    for command in std::mem::take(&mut *pending) {
                        let _ = webview.app_handle().emit_to(LABEL, COMMAND_EVENT, command);
                    }
                }
            }
        })
        .build()?;
    // Os setters do tao primeiro...
    window.set_ignore_cursor_events(true)?;
    // ...e os estilos por último, com a subclasse que os protege.
    protect(window.hwnd()?);
    low_memory(&window, true);
    Ok(())
}

/// Manda um comando à pílula. `start`, `transcribing`, `done` e `error` também a mostram.
/// Os rótulos no idioma da interface vão junto com cada comando.
pub fn command<R: Runtime>(app: &AppHandle<R>, mut command: Value) {
    if command["type"].as_str().is_some_and(|kind| SHOWING.contains(&kind)) {
        show(app);
    }
    command["labels"] = labels(app);
    let mut pending = lock(&PENDING);
    if READY.load(Ordering::SeqCst) {
        let _ = app.emit_to(LABEL, COMMAND_EVENT, command);
    } else if pending.len() < MAX_PENDING {
        pending.push(command);
    }
}

/// Esconde a pílula (sem ativar nada).
pub fn hide<R: Runtime>(app: &AppHandle<R>) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(window) = handle.get_webview_window(LABEL) {
            if let Ok(hwnd) = window.hwnd() {
                // SAFETY: o HWND é desta janela, viva enquanto o `WebviewWindow` existe.
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            low_memory(&window, true);
        }
    });
}

fn labels<R: Runtime>(app: &AppHandle<R>) -> Value {
    let i18n = crate::translations(app);
    json!({
        "transcribing": i18n.t("overlay.transcribing"),
        "done": i18n.t("overlay.done"),
        "error": i18n.t("overlay.error"),
        "locked": i18n.t("overlay.locked"),
        "micUnavailable": i18n.t("overlay.mic-unavailable"),
        "micSilent": i18n.t("overlay.mic-silent"),
        "opening": i18n.t("overlay.opening"),
    })
}

/// Posiciona no monitor do cursor e mostra sem ativar. Roda na thread da interface.
fn show<R: Runtime>(app: &AppHandle<R>) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(window) = handle.get_webview_window(LABEL) else { return };
        let Ok(hwnd) = window.hwnd() else { return };
        low_memory(&window, false);
        place(hwnd);
        // SAFETY: o HWND é desta janela; `SW_SHOWNOACTIVATE` mostra sem tirar o foco de quem o tem.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    });
}

/// Estilos que impedem a ativação, mais a subclasse que os mantém.
fn protect(hwnd: HWND) {
    // SAFETY: o HWND acabou de ser criado por esta janela; a subclasse se remove em `WM_NCDESTROY`.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | NOACTIVATE_BITS as isize);
        let _ = SetWindowSubclass(hwnd, Some(subclass), 1, 0);
    }
}

unsafe extern "system" fn subclass(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, id: usize, _data: usize) -> LRESULT {
    match message {
        // Nenhum setter posterior (do tao ou do Windows) consegue tirar os bits.
        WM_STYLECHANGING if wparam.0 as i32 == GWL_EXSTYLE.0 => {
            let style = &mut *(lparam.0 as *mut STYLESTRUCT);
            style.styleNew |= NOACTIVATE_BITS;
        }
        // Clicar na janela (o mouse a atravessa, mas por garantia) nunca a ativa.
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        // Mudou o DPI (a janela foi para outro monitor): o tao redimensiona pelo retângulo sugerido do Windows,
        // que parte do tamanho antigo. Depois dele, recoloca no tamanho e na posição certos.
        WM_DPICHANGED => {
            let result = DefSubclassProc(hwnd, message, wparam, lparam);
            place(hwnd);
            return result;
        }
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(subclass), id);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, message, wparam, lparam)
}

/// Tamanho e posição físicos: centro inferior da área útil do monitor com o cursor, escalados pelo DPI dele.
fn place(hwnd: HWND) {
    // SAFETY: chamadas Win32 sobre valores locais e o HWND desta janela.
    unsafe {
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let (x, y, width, height) = placement(info.rcWork, dpi_x);
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, width, height, SWP_NOACTIVATE | SWP_NOOWNERZORDER);
        }
    }
}

/// `(x, y, largura, altura)` físicos da janela para uma área útil e um DPI.
fn placement(work: RECT, dpi: u32) -> (i32, i32, i32, i32) {
    let scale = |value: i32| (value as i64 * dpi as i64 / 96) as i32;
    let (width, height) = (scale(WIDTH), scale(HEIGHT));
    (work.left + (work.right - work.left - width) / 2, work.bottom - height - scale(MARGIN), width, height)
}

/// O WebView2 devolve memória ao sistema quando a janela está escondida (`LOW`) e volta ao normal ao mostrar.
fn low_memory<R: Runtime>(window: &WebviewWindow<R>, low: bool) {
    let level: COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL = if low { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL };
    let _ = window.with_webview(move |webview| {
        // SAFETY: o controlador pertence ao webview que o Tauri acabou de nos emprestar.
        unsafe {
            if let Ok(core) = webview.controller().CoreWebView2() {
                if let Ok(core) = core.cast::<ICoreWebView2_19>() {
                    let _ = core.SetMemoryUsageTargetLevel(level);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centro_inferior_a_100_por_cento() {
        // Tela 1920x1080 com barra de tarefas de 48 px: área útil até y = 1032.
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1032 };
        assert_eq!(placement(work, 96), ((1920 - 360) / 2, 1032 - 110 - 29, 360, 110));
    }

    #[test]
    fn tamanho_e_margem_acompanham_o_dpi() {
        let work = RECT { left: 0, top: 0, right: 2880, bottom: 1548 };
        // 150 %: 540x165 físicos e margem de 43 px (29 x 1,5 arredondado para baixo).
        assert_eq!(placement(work, 144), ((2880 - 540) / 2, 1548 - 165 - 43, 540, 165));
    }

    #[test]
    fn segundo_monitor_a_esquerda_do_principal() {
        // Coordenadas negativas: monitor à esquerda, DPI 125 %.
        let work = RECT { left: -1920, top: 0, right: 0, bottom: 1032 };
        let (x, y, width, height) = placement(work, 120);
        assert_eq!((width, height), (450, 137));
        assert_eq!(x, -1920 + (1920 - 450) / 2);
        assert_eq!(y, 1032 - 137 - 36);
    }

    #[test]
    fn os_bits_que_impedem_a_ativacao_sao_os_dois_esperados() {
        assert_eq!(NOACTIVATE_BITS & WS_EX_NOACTIVATE.0, WS_EX_NOACTIVATE.0);
        assert_eq!(NOACTIVATE_BITS & WS_EX_TOOLWINDOW.0, WS_EX_TOOLWINDOW.0);
    }

    #[test]
    fn so_estes_comandos_mostram_a_pilula() {
        for kind in ["start", "transcribing", "done", "error"] {
            assert!(SHOWING.contains(&kind));
        }
        for kind in ["stop", "cancel", "lock"] {
            assert!(!SHOWING.contains(&kind));
        }
    }
}
