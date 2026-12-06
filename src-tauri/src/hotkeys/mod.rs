//! Atalho global de ditado (Fase 5). Porte de `src/main/hotkeys.js` (uiohook-napi) sobre o PoC
//! aprovado em `poc/hotkeys`: um hook `WH_KEYBOARD_LL` passivo.
//!
//! - `keys`: códigos no formato do uiohook (o mesmo de `hotkeyKeys` nas configurações), rótulos e o
//!   mapeamento VK/scan code do Windows -> código. Puro;
//! - `machine`: máquina de estados `idle/held/locked`, `tapToLock`, Esc e captura. Puro, o tempo entra por parâmetro;
//! - `watchdog`: decisão pura de reinstalar o hook;
//! - `win`: a thread do hook, a janela oculta do watchdog e o `SendInput` de teclas (só Windows);
//! - `service`: liga o hook à máquina e entrega `start/stop/lock/cancel` e a captura de atalho ao app.

pub mod keys;
pub mod machine;
pub mod service;
pub mod watchdog;
#[cfg(windows)]
pub mod win;
