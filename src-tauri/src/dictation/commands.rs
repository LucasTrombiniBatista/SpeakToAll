// Comandos IPC do ditado (Fase 5): captura do atalho e overlay. O ditado em si é movido pelo atalho
// global e pela bandeja, dentro do Rust: o renderer não inicia nem para gravações.
//
// Contrato (mesmos canais de `docs/ipc.md`, com a convenção `canal:nome` -> `canal_nome`):
// - `hotkey_capture` -> `{label, typing}`, `{error: "typing", label}` ou `null` (já salva `hotkey` e `hotkeyKeys`);
// - `hotkey_cancel_capture`: cancela a captura em andamento;
// - `overlay_preview(type)`: mostra a pílula no estado pedido (Configurações -> Pré-visualizar);
// - `overlay_hide`: só a janela do overlay, quando a animação de saída termina.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{json, Value};
use tauri::{AppHandle, Runtime, State};

use crate::{
    commands::apply_patch,
    config::Config,
    hotkeys::{machine::CaptureResult, service::{capture_json, HotkeyService}},
    lock, overlay,
};

/// A máquina encerra a captura sozinha em 15 s (no `tick`); esta margem só vale se o hook nem estiver instalado.
const CAPTURE_GIVE_UP: Duration = Duration::from_secs(16);

/// Captura a próxima combinação de 1 a 3 teclas e a salva como atalho. Enquanto captura, o atalho de
/// ditado fica desligado (apertá-lo não pode começar a gravar).
#[tauri::command]
pub async fn hotkey_capture<R: Runtime>(app: AppHandle<R>, config: State<'_, Mutex<Config>>, hotkeys: State<'_, Arc<HotkeyService>>) -> Result<Value, String> {
    hotkeys.set_enabled(false);
    let result = match tokio::time::timeout(CAPTURE_GIVE_UP, hotkeys.capture_next()).await {
        Ok(Ok(result)) => result,
        _ => {
            hotkeys.cancel_capture();
            CaptureResult::Cancelled
        }
    };
    // Salva antes de religar: `settings_set` reconfigura o atalho com a combinação nova.
    let saved = match &result {
        CaptureResult::Done { label, keys, .. } => apply_patch(&app, &config, json!({ "hotkey": label, "hotkeyKeys": keys })).map(|_| ()),
        _ => Ok(()),
    };
    hotkeys.set_enabled(true);
    saved?;
    Ok(capture_json(&result))
}

#[tauri::command]
pub async fn hotkey_cancel_capture(hotkeys: State<'_, Arc<HotkeyService>>) -> Result<(), String> {
    hotkeys.cancel_capture();
    Ok(())
}

/// Mostra a pílula num estado fixo: `recording`, `transcribing`, `done` ou `error`.
#[tauri::command]
pub async fn overlay_preview<R: Runtime>(app: AppHandle<R>, config: State<'_, Mutex<Config>>, state: String) -> Result<(), String> {
    let command = match state.as_str() {
        // Sem microfone: a pílula inventa os níveis (`preview`) e se esconde sozinha.
        "recording" => json!({ "type": "start", "preview": true, "sounds": lock(&config).get()["sounds"] }),
        "transcribing" | "done" | "error" => json!({ "type": state }),
        _ => return Err(format!("estado de overlay desconhecido: {state}")),
    };
    overlay::command(&app, command);
    Ok(())
}

/// A pílula terminou a animação de saída: some da tela.
#[tauri::command]
pub async fn overlay_hide<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    overlay::hide(&app);
    Ok(())
}
