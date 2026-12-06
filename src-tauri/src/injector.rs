//! Injecao de texto no app em foco (Windows), equivalente a `src/main/injector.js` + `injector.ps1`,
//! mas sem PowerShell: `SendInput` e clipboard Win32 direto via crate `windows`.
//!
//! * `Mode::Paste`: snapshot de TODO o clipboard (formatos baseados em HGLOBAL) numa unica secao
//!   critica, grava o texto, espera 30 ms, solta modificadores presos, envia o atalho de colar
//!   (Ctrl+V; Shift+Insert em mintty/PuTTY) e restaura o clipboard 350 ms depois SE ninguem mexeu nele
//!   (checagem do sequence number com o clipboard aberto). O chamador e liberado assim que o atalho sai.
//! * `Mode::Type`: `SendInput` com `KEYEVENTF_UNICODE`, uma unidade UTF-16 por tecla, em lotes.
//! * Fila serial: um unico worker com message loop (necessario: ele e dono da janela do clipboard).

use std::collections::HashMap;
use std::mem::size_of;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{channel, Receiver, SendError, Sender, TryRecvError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, SetEvent, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
    VIRTUAL_KEY, VK_CONTROL, VK_INSERT, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL,
    VK_RETURN, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
    MsgWaitForMultipleObjects, PeekMessageW, SetForegroundWindow, TranslateMessage, HMENU,
    HWND_MESSAGE, MSG, PM_REMOVE, QS_ALLINPUT, WINDOW_EX_STYLE, WINDOW_STYLE,
};

/// Pausa entre gravar o clipboard e enviar o atalho de colar (igual ao Electron).
pub const PASTE_DELAY_MS: u64 = 30;
/// Espera antes de restaurar o clipboard (o app destino ainda le o clipboard depois do atalho).
pub const RESTORE_DELAY_MS: u64 = 350;
/// Unidades UTF-16 por chamada de SendInput no modo `type` (2 eventos por unidade).
pub const TYPE_CHUNK_UNITS: usize = 32;
/// Pausa entre lotes do modo `type`.
pub const TYPE_CHUNK_PAUSE_MS: u64 = 2;
/// Teto do snapshot do clipboard; acima disso cai para "so texto".
pub const SNAPSHOT_CAP_BYTES: usize = 64 * 1024 * 1024;
/// Quanto esperar (com pump) a hotkey do usuario ser solta antes de forcar o KEYUP.
pub const MODIFIER_WAIT_MS: u64 = 300;
/// Tempo maximo de um job do injector antes de dar o worker por travado (igual ao Electron).
pub const INJECT_TIMEOUT_MS: u64 = 30_000;
/// Orcamento de tempo do snapshot do clipboard; estourou => mantem o que ja leu e marca parcial.
pub const SNAPSHOT_BUDGET_MS: u64 = 150;
const OPEN_CLIPBOARD_RETRIES: u32 = 25;
const OPEN_CLIPBOARD_RETRY_MS: u64 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Paste,
    Type,
}

/// Atalho usado no modo `paste`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteCombo {
    CtrlV,
    ShiftInsert,
    CtrlShiftV,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub mode: Mode,
    /// Janela alvo capturada na hora da hotkey (HWND como inteiro). `None` = foreground na hora do envio.
    pub target: Option<isize>,
    pub type_chunk_units: usize,
    pub type_chunk_pause_ms: u64,
}

impl Options {
    pub fn new(mode: Mode) -> Self {
        Options { mode, target: None, type_chunk_units: TYPE_CHUNK_UNITS, type_chunk_pause_ms: TYPE_CHUNK_PAUSE_MS }
    }
    pub fn with_target(mut self, hwnd: isize) -> Self {
        self.target = Some(hwnd);
        self
    }
}

// ---------------------------------------------------------------- Atalho de colar por janela

static COMBOS: Mutex<Option<HashMap<String, PasteCombo>>> = Mutex::new(None);

fn default_combos() -> HashMap<String, PasteCombo> {
    [
        ("consolewindowclass", PasteCombo::ShiftInsert), // funciona no conhost legado e no novo
        ("cascadia_hosting_window_class", PasteCombo::CtrlV),
        ("mintty", PasteCombo::ShiftInsert),
        ("putty", PasteCombo::ShiftInsert),
        ("putty.exe", PasteCombo::ShiftInsert),
        ("mintty.exe", PasteCombo::ShiftInsert),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

/// Define o atalho para uma classe de janela ou nome de executavel (case-insensitive).
pub fn set_paste_combo(class_or_exe: &str, combo: PasteCombo) {
    let mut g = COMBOS.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(default_combos).insert(class_or_exe.to_lowercase(), combo);
}

/// Decide o atalho para (classe da janela, nome do exe). Padrao: Ctrl+V.
pub fn combo_for(class: &str, exe: &str) -> PasteCombo {
    let mut g = COMBOS.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(default_combos);
    m.get(&class.to_lowercase()).or_else(|| m.get(&exe.to_lowercase())).copied().unwrap_or(PasteCombo::CtrlV)
}

// ---------------------------------------------------------------- SendInput

/// `INPUT` precisa ter 40 bytes no x64 (a union tem que conter MOUSEINPUT). Foi o bug do .ps1.
pub fn assert_input_size() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(size_of::<INPUT>(), 40, "sizeof(INPUT) deveria ser 40 no x64");
    #[cfg(target_pointer_width = "32")]
    assert_eq!(size_of::<INPUT>(), 28, "sizeof(INPUT) deveria ser 28 no x86");
}

fn is_extended(vk: VIRTUAL_KEY) -> bool {
    matches!(vk, VK_INSERT | VK_RMENU | VK_RCONTROL | VK_LWIN | VK_RWIN)
}

/// Evento de teclado. Para teclas virtuais preenche wScan com MapVirtualKeyW (alguns apps usam o scan code).
fn key(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    let (scan, flags) = if flags.0 & KEYEVENTF_UNICODE.0 != 0 || vk.0 == 0 {
        (scan, flags)
    } else {
        let sc = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
        let ext = if is_extended(vk) { KEYEVENTF_EXTENDEDKEY.0 } else { 0 };
        (sc, KEYBD_EVENT_FLAGS(flags.0 | ext))
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: crate::hotkeys::keys::APP_INJECT_TAG } },
    }
}

/// Envia os eventos. Se o SendInput aceitar menos que todos, solta (KEYUP) toda tecla que estava no
/// lote como "down" antes de devolver o erro, para nao deixar Ctrl/Shift presos.
fn send(inputs: &[INPUT]) -> Result<(), String> {
    if inputs.is_empty() {
        return Ok(());
    }
    let n = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if n as usize != inputs.len() {
        let err = windows::core::Error::from_thread();
        let ups: Vec<INPUT> = inputs
            .iter()
            .filter(|i| unsafe { i.Anonymous.ki.dwFlags.0 } & KEYEVENTF_KEYUP.0 == 0)
            .map(|i| {
                let ki = unsafe { i.Anonymous.ki };
                INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT { dwFlags: KEYBD_EVENT_FLAGS(ki.dwFlags.0 | KEYEVENTF_KEYUP.0), ..ki },
                    },
                }
            })
            .collect();
        if !ups.is_empty() {
            unsafe {
                SendInput(&ups, size_of::<INPUT>() as i32);
            }
        }
        return Err(format!("SendInput enviou {n}/{} eventos ({err}); teclas soltas", inputs.len()));
    }
    Ok(())
}

/// Eventos do atalho de colar.
pub fn combo_inputs(c: PasteCombo) -> Vec<INPUT> {
    let (mods, k): (&[VIRTUAL_KEY], VIRTUAL_KEY) = match c {
        PasteCombo::CtrlV => (&[VK_CONTROL], VK_V),
        PasteCombo::CtrlShiftV => (&[VK_CONTROL, VK_SHIFT], VK_V),
        PasteCombo::ShiftInsert => (&[VK_SHIFT], VK_INSERT),
    };
    let none = KEYBD_EVENT_FLAGS(0);
    let mut v: Vec<INPUT> = mods.iter().map(|&m| key(m, 0, none)).collect();
    v.push(key(k, 0, none));
    v.push(key(k, 0, KEYEVENTF_KEYUP));
    v.extend(mods.iter().rev().map(|&m| key(m, 0, KEYEVENTF_KEYUP)));
    v
}

/// Eventos do Ctrl+V.
pub fn paste_inputs() -> Vec<INPUT> {
    combo_inputs(PasteCombo::CtrlV)
}

/// Divide o texto em lotes de eventos para o modo `type`. Cada lote tem no maximo `chunk_units`
/// unidades UTF-16 e nunca separa um par substituto (emoji). `\r` e `\0` sao descartados, `\n` vira Enter.
pub fn type_batches(text: &str, chunk_units: usize) -> Vec<Vec<INPUT>> {
    let chunk_units = chunk_units.max(2);
    let mut batches = Vec::new();
    let mut cur: Vec<INPUT> = Vec::new();
    let mut units_in_cur = 0usize;
    let mut buf = [0u16; 2];
    for ch in text.chars() {
        if ch == '\r' || ch == '\0' {
            continue;
        }
        let mut evs: Vec<INPUT> = Vec::with_capacity(4);
        let units = if ch == '\n' {
            evs.push(key(VK_RETURN, 0, KEYBD_EVENT_FLAGS(0)));
            evs.push(key(VK_RETURN, 0, KEYEVENTF_KEYUP));
            1
        } else {
            let enc = ch.encode_utf16(&mut buf);
            for &u in enc.iter() {
                evs.push(key(VIRTUAL_KEY(0), u, KEYEVENTF_UNICODE));
                evs.push(key(VIRTUAL_KEY(0), u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
            }
            enc.len()
        };
        if units_in_cur + units > chunk_units && !cur.is_empty() {
            batches.push(std::mem::take(&mut cur));
            units_in_cur = 0;
        }
        cur.extend(evs);
        units_in_cur += units;
    }
    if !cur.is_empty() {
        batches.push(cur);
    }
    batches
}

fn do_type(text: &str, opts: &Options) -> Result<(), String> {
    let batches = type_batches(text, opts.type_chunk_units);
    let last = batches.len();
    for (i, b) in batches.iter().enumerate() {
        send(b)?;
        if i + 1 < last {
            sleep_pumping(opts.type_chunk_pause_ms);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- Modificadores presos

const MODIFIERS: [VIRTUAL_KEY; 8] =
    [VK_LSHIFT, VK_RSHIFT, VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN];

fn held_modifiers() -> Vec<VIRTUAL_KEY> {
    MODIFIERS.iter().copied().filter(|vk| (unsafe { GetAsyncKeyState(vk.0 as i32) } as u16) & 0x8000 != 0).collect()
}

/// A hotkey de ditado costuma ainda estar pressionada quando o texto chega. Espera (com pump) ate
/// `MODIFIER_WAIT_MS`; se continuar presa, injeta KEYUP. Antes de soltar Alt/Win, um toque em VK_NONAME
/// (0xFC) evita que o Windows abra menu/Start ao ver Alt/Win soltos sozinhos.
pub fn release_held_modifiers() -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(MODIFIER_WAIT_MS);
    while !held_modifiers().is_empty() && Instant::now() < deadline {
        sleep_pumping(10);
    }
    let held = held_modifiers();
    if held.is_empty() {
        return Ok(());
    }
    let mut inputs = Vec::new();
    if held.iter().any(|k| matches!(*k, VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN)) {
        inputs.push(key(VIRTUAL_KEY(0xFC), 0, KEYBD_EVENT_FLAGS(0)));
        inputs.push(key(VIRTUAL_KEY(0xFC), 0, KEYEVENTF_KEYUP));
    }
    inputs.extend(held.iter().map(|&k| key(k, 0, KEYEVENTF_KEYUP)));
    send(&inputs)
}

// ---------------------------------------------------------------- Janela alvo

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

/// Integrity level (RID de `TokenIntegrityLevel`) do processo; `None` se nao foi possivel consultar.
fn integrity_level(pid: u32) -> Option<u32> {
    unsafe {
        let own = pid == GetCurrentProcessId();
        let proc = if own {
            GetCurrentProcess()
        } else {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?
        };
        let mut tok = HANDLE::default();
        let mut level = None;
        if OpenProcessToken(proc, TOKEN_QUERY, &mut tok).is_ok() {
            let mut need = 0u32;
            let _ = GetTokenInformation(tok, TokenIntegrityLevel, None, 0, &mut need);
            if need > 0 {
                let mut buf = vec![0u64; (need as usize).div_ceil(8)]; // u64: alinhamento
                if GetTokenInformation(tok, TokenIntegrityLevel, Some(buf.as_mut_ptr() as *mut _), need, &mut need).is_ok() {
                    let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
                    let sid = label.Label.Sid;
                    let n = *GetSidSubAuthorityCount(sid);
                    if n > 0 {
                        level = Some(*GetSidSubAuthority(sid, (n - 1) as u32));
                    }
                }
            }
            let _ = CloseHandle(tok);
        }
        if !own {
            let _ = CloseHandle(proc);
        }
        level
    }
}

/// Erro se a janela alvo tem integrity level MAIOR que o nosso (UIPI descartaria os eventos em silencio).
/// Se a consulta falhar, registra e tenta injetar mesmo assim.
fn check_target_reachable(h: HWND) -> Result<(), String> {
    if h.is_invalid() {
        return Err("nenhuma janela em foco".into());
    }
    let pid = pid_of(h);
    if pid == 0 {
        return Err("janela alvo sem processo".into());
    }
    let me = unsafe { GetCurrentProcessId() };
    if pid == me {
        return Ok(());
    }
    match (integrity_level(me), integrity_level(pid)) {
        (Some(mine), Some(theirs)) if theirs > mine => Err(format!(
            "janela alvo com integrity level maior ({theirs:#x} > {mine:#x}); UIPI bloquearia a injecao; clipboard intocado"
        )),
        (Some(_), Some(_)) => Ok(()),
        _ => {
            eprintln!("[injector] nao foi possivel consultar o integrity level (pid {pid}); tentando injetar mesmo assim");
            Ok(())
        }
    }
}

fn class_and_exe(h: HWND) -> (String, String) {
    unsafe {
        let mut c = [0u16; 256];
        let n = GetClassNameW(h, &mut c).max(0) as usize;
        let class = String::from_utf16_lossy(&c[..n]);
        let mut exe = String::new();
        if let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid_of(h)) {
            let mut buf = [0u16; 520];
            let mut len = buf.len() as u32;
            if QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
                let full = String::from_utf16_lossy(&buf[..len as usize]);
                exe = full.rsplit('\\').next().unwrap_or("").to_string();
            }
            let _ = CloseHandle(p);
        }
        (class, exe)
    }
}

/// Garante que `target` e o foreground antes de enviar teclas; tenta SetForegroundWindow uma vez.
fn ensure_foreground(target: Option<HWND>) -> Result<(), String> {
    let Some(t) = target else { return Ok(()) };
    if unsafe { GetForegroundWindow() } == t {
        return Ok(());
    }
    unsafe {
        let _ = SetForegroundWindow(t);
    }
    let end = Instant::now() + Duration::from_millis(150);
    while Instant::now() < end {
        sleep_pumping(10);
        if unsafe { GetForegroundWindow() } == t {
            return Ok(());
        }
    }
    Err("a janela alvo perdeu o foco e nao foi possivel recupera-lo".into())
}

// ---------------------------------------------------------------- Clipboard

/// Janela message-only invisivel: dona do clipboard (SetClipboardData falha com dono NULL).
fn clipboard_owner() -> Result<HWND, String> {
    unsafe {
        let hinst = GetModuleHandleW(None).ok().map(|h| h.into());
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("speaktoall-clip-owner"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None::<HMENU>,
            hinst,
            None,
        )
        .map_err(|e| format!("nao foi possivel criar a janela dona do clipboard: {e}"))
    }
}

struct ClipboardGuard;
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn open_clipboard(owner: HWND) -> Result<ClipboardGuard, String> {
    let mut last = None;
    for _ in 0..OPEN_CLIPBOARD_RETRIES {
        match unsafe { OpenClipboard(Some(owner)) } {
            Ok(()) => return Ok(ClipboardGuard),
            Err(e) => {
                last = Some(e);
                sleep_pumping(OPEN_CLIPBOARD_RETRY_MS);
            }
        }
    }
    Err(format!("OpenClipboard ocupado apos {OPEN_CLIPBOARD_RETRIES} tentativas ({:?})", last))
}

/// Copia os bytes do formato (clipboard ja aberto). `Ok(None)` = formato sem dados.
/// Falha em GlobalLock e erro (nunca "vazio"), para nao apagar o clipboard do usuario por engano.
fn read_format(fmt: u32) -> Result<Option<Vec<u8>>, String> {
    unsafe {
        let h = match GetClipboardData(fmt) {
            Ok(h) if !h.is_invalid() => h,
            _ => return Ok(None),
        };
        let hg = HGLOBAL(h.0);
        let size = GlobalSize(hg);
        if size == 0 {
            return Ok(None);
        }
        let p = GlobalLock(hg) as *const u8;
        if p.is_null() {
            return Err(format!("GlobalLock falhou ao ler o formato {fmt}"));
        }
        let v = std::slice::from_raw_parts(p, size).to_vec();
        let _ = GlobalUnlock(hg);
        Ok(Some(v))
    }
}

/// Texto de bytes UTF-16 com varredura do NUL limitada ao tamanho do bloco.
pub fn utf16_text_from_bytes(bytes: &[u8]) -> String {
    let units: Vec<u16> =
        bytes.chunks(2).filter(|c| c.len() == 2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
    String::from_utf16_lossy(&units)
}

fn read_text(owner: HWND) -> Result<Option<String>, String> {
    let _g = open_clipboard(owner)?;
    Ok(read_format(CF_UNICODETEXT.0 as u32)?.map(|b| utf16_text_from_bytes(&b)))
}

struct Marks {
    exclude: u32,
    history: u32,
    cloud: u32,
}
fn marks() -> Marks {
    unsafe {
        Marks {
            exclude: RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
            history: RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
            cloud: RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
        }
    }
}

/// Copia de todo o clipboard (formatos baseados em HGLOBAL).
#[derive(Debug, Default, Clone)]
pub struct Snapshot {
    pub formats: Vec<(u32, Vec<u8>)>,
    /// true se algum formato foi descartado (handle GDI, falha de lock ou teto de 64 MB).
    pub degraded: bool,
}

/// Formatos que NAO copiamos: handles GDI/metafile (nao sao HGLOBAL), formatos sintetizados pelo
/// Windows a partir de outros (CF_TEXT, CF_OEMTEXT, CF_LOCALE), variantes de exibicao e GDIOBJ.
fn skip_format(fmt: u32, m: &Marks) -> bool {
    matches!(fmt, 1 | 2 | 3 | 7 | 9 | 14 | 16)
        || (0x80..=0x8E).contains(&fmt)
        || (0x200..=0x2FF).contains(&fmt) // CF_PRIVATE*: o handle pode nao ser HGLOBAL
        || (0x300..=0x3FF).contains(&fmt)
        || fmt == m.exclude
        || fmt == m.history
        || fmt == m.cloud
}

/// Snapshot numa unica secao OpenClipboard/CloseClipboard.
fn take_snapshot(owner: HWND) -> Result<Snapshot, String> {
    let started = Instant::now();
    let _g = open_clipboard(owner)?;
    let m = marks();
    let mut fmts = Vec::new();
    unsafe {
        let mut f = EnumClipboardFormats(0);
        while f != 0 {
            fmts.push(f);
            f = EnumClipboardFormats(f);
        }
    }
    let mut snap = Snapshot::default();
    let mut total = 0usize;
    for fmt in fmts {
        if started.elapsed() > Duration::from_millis(SNAPSHOT_BUDGET_MS) {
            // Orcamento estourado: mantem o que ja leu e segue (a colagem nao pode esperar o clipboard todo).
            snap.degraded = true;
            break;
        }
        if skip_format(fmt, &m) {
            // Handles GDI/metafile nao sao copiados; se nao ha versao DIB para recria-los, e perda real.
            snap.degraded |= matches!(fmt, 3 | 9 | 14);
            continue;
        }
        let is_text = fmt == CF_UNICODETEXT.0 as u32;
        match read_format(fmt) {
            Ok(Some(b)) => {
                total += b.len();
                if total > SNAPSHOT_CAP_BYTES {
                    // Estourou o teto: so texto.
                    let text = read_format(CF_UNICODETEXT.0 as u32)?;
                    return Ok(Snapshot {
                        formats: text.map(|t| vec![(CF_UNICODETEXT.0 as u32, t)]).unwrap_or_default(),
                        degraded: true,
                    });
                }
                snap.formats.push((fmt, b));
            }
            Ok(None) => {}
            Err(e) if is_text => return Err(e),
            Err(_) => snap.degraded = true,
        }
    }
    Ok(snap)
}

/// Cache do ultimo snapshot, por sequence number do clipboard (ditados seguidos reaproveitam).
static SNAP_CACHE: Mutex<Option<(u32, Snapshot)>> = Mutex::new(None);

fn cache_put(seq: u32, snap: &Snapshot) {
    if !snap.degraded {
        *SNAP_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((seq, snap.clone()));
    }
}

/// Snapshot reutilizando o cache se o clipboard nao mudou desde o ultimo.
fn take_snapshot_cached(owner: HWND) -> Result<Snapshot, String> {
    let seq = unsafe { GetClipboardSequenceNumber() };
    if let Some((s, snap)) = SNAP_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if *s == seq {
            return Ok(snap.clone());
        }
    }
    let snap = take_snapshot(owner)?;
    if unsafe { GetClipboardSequenceNumber() } == seq {
        cache_put(seq, &snap);
    }
    Ok(snap)
}

/// Comeca o snapshot do clipboard em segundo plano (chame no aperto da hotkey, enquanto o usuario
/// ainda fala): quando o texto chegar, `paste` encontra o snapshot pronto no cache. Nao bloqueia.
pub fn prefetch_snapshot() {
    let _ = submit(Job::Call(Box::new(|o| {
        let _ = take_snapshot_cached(o);
    })));
}

/// Aloca e entrega um bloco ao clipboard (aberto). Libera o bloco em qualquer falha.
fn set_bytes(fmt: u32, bytes: &[u8]) -> Result<(), String> {
    unsafe {
        let hg = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).map_err(|e| format!("GlobalAlloc: {e}"))?;
        let p = GlobalLock(hg) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(hg));
            return Err("GlobalLock falhou ao gravar".into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(hg);
        // Em caso de sucesso o sistema passa a ser dono do HGLOBAL.
        if let Err(e) = SetClipboardData(fmt, Some(HANDLE(hg.0))) {
            let _ = GlobalFree(Some(hg));
            return Err(format!("SetClipboardData({fmt}): {e}"));
        }
        Ok(())
    }
}

/// Marca o conteudo para o Win+V (historico), a nuvem e monitores de clipboard ignorarem.
fn set_marks() -> Result<(), String> {
    let m = marks();
    set_bytes(m.exclude, &0u32.to_le_bytes())?;
    set_bytes(m.history, &0u32.to_le_bytes())?;
    set_bytes(m.cloud, &0u32.to_le_bytes())
}

fn text_bytes(t: &str) -> Vec<u8> {
    t.encode_utf16().chain(std::iter::once(0)).flat_map(|u| u.to_le_bytes()).collect()
}

/// Esvazia e grava `items`. `mark` adiciona os 3 formatos de exclusao do historico.
fn write_items(owner: HWND, items: &[(u32, &[u8])], mark: bool) -> Result<u32, String> {
    {
        let _g = open_clipboard(owner)?;
        unsafe { EmptyClipboard() }.map_err(|e| format!("EmptyClipboard: {e}"))?;
        for (f, b) in items {
            set_bytes(*f, b)?;
        }
        if mark && !items.is_empty() {
            set_marks()?;
        }
    }
    // Lido DEPOIS do CloseClipboard: o numero ainda pode subir ao fechar.
    Ok(unsafe { GetClipboardSequenceNumber() })
}

/// Restaura o snapshot numa unica secao critica: abre o clipboard, confere o sequence number COM ELE
/// ABERTO (ninguem consegue escrever entre a conferencia e a escrita) e so entao esvazia e grava.
/// `Ok(false)` = alguem mexeu no clipboard; nao restaurou.
fn restore_if_unchanged(owner: HWND, snap: &Snapshot, expected_seq: Option<u32>) -> Result<bool, String> {
    let _g = open_clipboard(owner)?;
    if let Some(e) = expected_seq {
        if unsafe { GetClipboardSequenceNumber() } != e {
            return Ok(false);
        }
    }
    unsafe { EmptyClipboard() }.map_err(|e| format!("EmptyClipboard: {e}"))?;
    for (f, b) in &snap.formats {
        set_bytes(*f, b)?;
    }
    if !snap.formats.is_empty() {
        set_marks()?;
    }
    Ok(true)
}

fn do_paste(owner: HWND, text: &str, opts: &Options, pasted: &Sender<Result<(), String>>) {
    // 1. snapshot completo (falha => aborta sem tocar no clipboard)
    let snap = match take_snapshot_cached(owner) {
        Ok(s) => s,
        Err(e) => {
            let _ = pasted.send(Err(e));
            return;
        }
    };
    if snap.degraded {
        eprintln!("[injector] snapshot parcial: formatos GDI/enormes nao serao restaurados");
    }
    // 2. grava o texto (marcado para fora do historico)
    let seq = match write_items(owner, &[(CF_UNICODETEXT.0 as u32, &text_bytes(text))], true) {
        Ok(s) => s,
        Err(e) => {
            let _ = restore_if_unchanged(owner, &snap, None); // escrita falhou no meio: devolve o que tinha
            let _ = pasted.send(Err(e));
            return;
        }
    };
    sleep_pumping(PASTE_DELAY_MS);
    // 3. foco certo, modificadores soltos, atalho; libera o chamador
    let target = opts.target.map(|t| HWND(t as *mut _));
    let r = (|| {
        ensure_foreground(target)?;
        let h = target.unwrap_or_else(|| unsafe { GetForegroundWindow() });
        let (class, exe) = class_and_exe(h);
        release_held_modifiers()?;
        send(&combo_inputs(combo_for(&class, &exe)))
    })();
    let _ = pasted.send(r);
    // 4. espera o app destino ler e restaura (mesmo se o envio falhou)
    sleep_pumping(RESTORE_DELAY_MS);
    match restore_if_unchanged(owner, &snap, Some(seq)) {
        Ok(true) => cache_put(unsafe { GetClipboardSequenceNumber() }, &snap),
        Ok(false) => eprintln!("[injector] clipboard mudou durante a colagem; restauracao ignorada"),
        Err(e) => eprintln!("[injector] falha ao restaurar clipboard: {e}"),
    }
}

// ---------------------------------------------------------------- Message loop / espera

fn pump() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Dorme `ms` bombeando mensagens (o dono do clipboard recebe WM_DESTROYCLIPBOARD de forma sincrona
/// quando outro app copia algo; sem pump, o OUTRO app trava ate ~5 s).
fn sleep_pumping(ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    loop {
        pump();
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        unsafe {
            MsgWaitForMultipleObjects(None, false, left.as_millis().max(1) as u32, QS_ALLINPUT);
        }
    }
}

// ---------------------------------------------------------------- Fila serial

enum Job {
    Inject { text: String, opts: Options, pasted: Sender<Result<(), String>> },
    Call(Box<dyn FnOnce(HWND) + Send>),
}

#[derive(Clone)]
struct Queue {
    tx: Sender<Job>,
    event: isize,
    cancel: Arc<AtomicBool>,
}

static QUEUE: Mutex<Option<Queue>> = Mutex::new(None);

fn run_inject(owner: HWND, text: &str, opts: &Options, pasted: &Sender<Result<(), String>>) {
    let target = opts.target.map(|t| HWND(t as *mut _)).unwrap_or_else(|| unsafe { GetForegroundWindow() });
    if let Err(e) = check_target_reachable(target) {
        let _ = pasted.send(Err(e));
        return;
    }
    match opts.mode {
        Mode::Paste => do_paste(owner, text, opts, pasted),
        Mode::Type => {
            let r = (|| {
                ensure_foreground(opts.target.map(|t| HWND(t as *mut _)))?;
                release_held_modifiers()?;
                do_type(text, opts)
            })();
            let _ = pasted.send(r);
        }
    }
}

fn run_job(owner: HWND, job: Job) {
    match job {
        Job::Inject { text, opts, pasted } => {
            let p2 = pasted.clone();
            if catch_unwind(AssertUnwindSafe(|| run_inject(owner, &text, &opts, &pasted))).is_err() {
                let _ = p2.send(Err("panico interno no injetor".into()));
            }
        }
        Job::Call(f) => {
            let _ = catch_unwind(AssertUnwindSafe(|| f(owner)));
        }
    }
}

fn worker_loop(owner: HWND, event: HANDLE, rx: Receiver<Job>, cancel: Arc<AtomicBool>) {
    loop {
        pump();
        loop {
            if cancel.load(Ordering::SeqCst) {
                // Worker descartado (travou e foi recriado): nao executa jobs velhos.
                unsafe {
                    let _ = CloseHandle(event);
                }
                return;
            }
            match rx.try_recv() {
                Ok(job) => run_job(owner, job),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    unsafe {
                        let _ = CloseHandle(event);
                    }
                    return;
                }
            }
        }
        // Acorda com mensagem de janela OU com o evento sinalizado por submit().
        unsafe {
            MsgWaitForMultipleObjects(Some(&[event]), false, u32::MAX, QS_ALLINPUT);
        }
    }
}

fn spawn_worker() -> Result<Queue, String> {
    assert_input_size();
    let (tx, rx) = channel::<Job>();
    let (ready_tx, ready_rx) = channel::<Result<isize, String>>();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel2 = cancel.clone();
    thread::Builder::new()
        .name("injector".into())
        .spawn(move || {
            let owner = match clipboard_owner() {
                Ok(o) => o,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let event = match unsafe { CreateEventW(None, false, false, None) } {
                Ok(h) => h,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("CreateEventW: {e}")));
                    return;
                }
            };
            let _ = ready_tx.send(Ok(event.0 as isize));
            worker_loop(owner, event, rx, cancel2);
        })
        .map_err(|e| format!("spawn do injector: {e}"))?;
    let event = ready_rx.recv().map_err(|_| "worker do injector morreu ao iniciar".to_string())??;
    Ok(Queue { tx, event, cancel })
}

/// Enfileira um job; recria o worker se ele tiver morrido.
fn submit(job: Job) -> Result<(), String> {
    let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let mut job = job;
    for _ in 0..2 {
        if g.is_none() {
            *g = Some(spawn_worker()?);
        }
        let q = g.as_ref().unwrap();
        match q.tx.send(job) {
            Ok(()) => {
                unsafe {
                    let _ = SetEvent(HANDLE(q.event as *mut _));
                }
                return Ok(());
            }
            Err(SendError(j)) => {
                job = j;
                *g = None;
            }
        }
    }
    Err("injector indisponivel".into())
}

/// Descarta o worker atual (travado): jobs pendentes dele sao ignorados e o proximo `submit` cria outro.
fn reset_worker() {
    let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(q) = g.take() {
        q.cancel.store(true, Ordering::SeqCst);
        unsafe {
            let _ = SetEvent(HANDLE(q.event as *mut _));
        }
    }
}

/// Executa `f` no worker (dono do clipboard) e devolve o resultado.
fn on_worker<T: Send + 'static>(f: impl FnOnce(HWND) -> T + Send + 'static) -> Result<T, String> {
    on_worker_timeout(f, Duration::from_millis(INJECT_TIMEOUT_MS))
}

fn on_worker_timeout<T: Send + 'static>(
    f: impl FnOnce(HWND) -> T + Send + 'static,
    timeout: Duration,
) -> Result<T, String> {
    let (tx, rx) = channel();
    submit(Job::Call(Box::new(move |o| {
        let _ = tx.send(f(o));
    })))?;
    match rx.recv_timeout(timeout) {
        Ok(v) => Ok(v),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            reset_worker();
            Err("timeout no injector; worker recriado".into())
        }
        Err(_) => Err("o job do injector falhou (panico)".to_string()),
    }
}

/// Enfileira uma injecao e devolve um receiver com o resultado assim que o texto foi entregue
/// (atalho enviado / ultima tecla enviada). A restauracao do clipboard continua em segundo plano.
pub fn inject_async_with(text: &str, opts: &Options) -> Receiver<Result<(), String>> {
    let (tx, rx) = channel();
    let clean: String = text.chars().filter(|&c| c != '\0').collect(); // NUL truncaria o CF_UNICODETEXT
    if clean.is_empty() {
        let _ = tx.send(Ok(()));
        return rx;
    }
    if let Err(e) = submit(Job::Inject { text: clean, opts: opts.clone(), pasted: tx.clone() }) {
        let _ = tx.send(Err(e));
    }
    rx
}
pub fn inject_async(text: &str, mode: Mode) -> Receiver<Result<(), String>> {
    inject_async_with(text, &Options::new(mode))
}
pub fn inject_with(text: &str, opts: &Options) -> Result<(), String> {
    match inject_async_with(text, opts).recv_timeout(Duration::from_millis(INJECT_TIMEOUT_MS)) {
        Ok(r) => r,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            reset_worker();
            Err("timeout no injector; worker recriado".into())
        }
        Err(_) => Err("injector encerrou".to_string()),
    }
}
pub fn inject(text: &str, mode: Mode) -> Result<(), String> {
    inject_with(text, &Options::new(mode))
}

/// Le o texto do clipboard (no worker).
pub fn clipboard_get() -> Result<Option<String>, String> {
    on_worker(read_text)?
}
/// Grava texto (sem marcas de exclusao). Usado pelo selftest/testes para criar o sentinela.
pub fn clipboard_set(text: &str) -> Result<(), String> {
    let t = text_bytes(text);
    on_worker(move |o| write_items(o, &[(CF_UNICODETEXT.0 as u32, &t)], false).map(|_| ()))?
}
/// Snapshot de todos os formatos (no worker).
pub fn clipboard_get_formats() -> Result<Snapshot, String> {
    on_worker(take_snapshot)?
}
/// Substitui o clipboard por formatos arbitrarios (no worker). Usado no selftest (imagem + arquivos).
pub fn clipboard_set_formats(items: Vec<(u32, Vec<u8>)>) -> Result<(), String> {
    on_worker(move |o| {
        let refs: Vec<(u32, &[u8])> = items.iter().map(|(f, b)| (*f, b.as_slice())).collect();
        write_items(o, &refs, false).map(|_| ())
    })?
}

/// Bloqueia ate a fila esvaziar (inclui restauracoes pendentes do clipboard).
pub fn flush() {
    let _ = on_worker(|_| ());
}

// ---------------------------------------------------------------- Testes unitarios

#[cfg(test)]
mod tests {
    use super::*;

    fn units_of(batch: &[INPUT]) -> Vec<u16> {
        batch
            .iter()
            .filter(|i| unsafe { i.Anonymous.ki.dwFlags } == KEYEVENTF_UNICODE)
            .map(|i| unsafe { i.Anonymous.ki.wScan })
            .collect()
    }

    #[test]
    fn input_size() {
        assert_input_size();
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<INPUT>(), 40);
    }

    #[test]
    fn emoji_vira_par_substituto() {
        let b = type_batches("😀", 32);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].len(), 4);
        assert_eq!(units_of(&b[0]), vec![0xD83D, 0xDE00]);
    }

    #[test]
    fn lote_nunca_separa_par_substituto() {
        let b = type_batches("ab😀c", 3);
        assert_eq!(b.len(), 2);
        assert_eq!(units_of(&b[0]), vec![b'a' as u16, b'b' as u16]);
        assert_eq!(units_of(&b[1]), vec![0xD83D, 0xDE00, b'c' as u16]);
    }

    #[test]
    fn texto_longo_reconstroi() {
        let t = "olá ção 你好 😀 \"aspas\" ".repeat(20);
        let b = type_batches(&t, TYPE_CHUNK_UNITS);
        assert!(b.len() > 1);
        let all: Vec<u16> = b.iter().flat_map(|x| units_of(x)).collect();
        assert_eq!(String::from_utf16(&all).unwrap(), t);
    }

    #[test]
    fn newline_cr_e_nul() {
        let b = type_batches("a\r\n\0b", 32);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].len(), 6); // a(2) + Enter(2) + b(2)
        assert_eq!(unsafe { b[0][2].Anonymous.ki.wVk }, VK_RETURN);
    }

    #[test]
    fn combos_de_colar() {
        let p = paste_inputs();
        assert_eq!(p.len(), 4);
        assert_eq!(unsafe { p[1].Anonymous.ki.wVk }, VK_V);
        assert_ne!(unsafe { p[1].Anonymous.ki.wScan }, 0, "wScan via MapVirtualKeyW");
        let si = combo_inputs(PasteCombo::ShiftInsert);
        assert_eq!(unsafe { si[1].Anonymous.ki.wVk }, VK_INSERT);
        assert_ne!(unsafe { si[1].Anonymous.ki.dwFlags.0 } & KEYEVENTF_EXTENDEDKEY.0, 0);
    }

    #[test]
    fn mapa_de_combos() {
        assert_eq!(combo_for("ConsoleWindowClass", "cmd.exe"), PasteCombo::ShiftInsert);
        assert_eq!(combo_for("CASCADIA_HOSTING_WINDOW_CLASS", "WindowsTerminal.exe"), PasteCombo::CtrlV);
        assert_eq!(combo_for("mintty", "bash.exe"), PasteCombo::ShiftInsert);
        assert_eq!(combo_for("PuTTY", "putty.exe"), PasteCombo::ShiftInsert);
        assert_eq!(combo_for("Chrome_WidgetWin_1", "chrome.exe"), PasteCombo::CtrlV);
        set_paste_combo("MeuTerminal.exe", PasteCombo::CtrlShiftV);
        assert_eq!(combo_for("Qualquer", "meuterminal.exe"), PasteCombo::CtrlShiftV);
    }

    #[test]
    fn texto_utf16_limitado_pelo_tamanho() {
        let mut b = text_bytes("olá😀");
        assert_eq!(utf16_text_from_bytes(&b), "olá😀");
        b.extend_from_slice(&[0x41, 0, 0x42, 0]); // lixo depois do NUL e ignorado
        assert_eq!(utf16_text_from_bytes(&b), "olá😀");
        assert_eq!(utf16_text_from_bytes(&[0x41, 0, 0x42]), "A"); // sem NUL e byte impar: nao estoura
    }

    #[test]
    fn skip_de_formatos() {
        let m = marks();
        for f in [1u32, 2, 3, 7, 9, 14, 16, 0x200, 0x2FF, 0x301] {
            assert!(skip_format(f, &m), "{f}");
        }
        for f in [8u32, 13, 15, 17, 0x1FF, 0x400, 0xC010] {
            assert!(!skip_format(f, &m), "{f}");
        }
    }

    #[test]
    fn integrity_level_do_proprio_processo() {
        let il = integrity_level(unsafe { GetCurrentProcessId() }).expect("token do proprio processo");
        assert!(il >= 0x1000, "RID de integridade inesperado: {il:#x}"); // Low=0x1000 Medium=0x2000 High=0x3000
    }

    #[test]
    fn worker_travado_e_recriado() {
        // Job que dorme alem do timeout: devolve Err e o proximo job roda num worker novo.
        let r = on_worker_timeout(|_| thread::sleep(Duration::from_millis(1500)), Duration::from_millis(150));
        assert!(r.is_err());
        assert_eq!(on_worker(|_| 7).unwrap(), 7);
    }

    #[test]
    fn texto_vazio_nao_faz_nada() {
        assert!(inject("\0\0", Mode::Paste).is_ok());
        assert!(inject("", Mode::Type).is_ok());
    }

    /// Toca no clipboard REAL do usuario: rode com `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn clipboard_roundtrip() {
        let s = "olá 你好 😀 teste-clipboard";
        clipboard_set(s).expect("set");
        assert_eq!(clipboard_get().expect("get").as_deref(), Some(s));
    }
}
