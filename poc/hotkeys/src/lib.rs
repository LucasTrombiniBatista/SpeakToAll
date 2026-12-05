//! PoC de hotkeys globais (Fase 0 da migracao para Tauri).
//! `keys` e `machine` sao puros (sem Win32) e testaveis; `win` instala o hook.
pub mod keys;
pub mod machine;
pub mod watchdog;
#[cfg(windows)]
pub mod win;
