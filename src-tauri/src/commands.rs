// Comandos IPC próprios do app. Um por canal de `docs/ipc.md` já migrado:
// `settings:get` vira `settings_get` e assim por diante.
//
// Ficam num módulo próprio, e não no raiz do crate, porque o `#[tauri::command]` exporta os
// macros auxiliares para o raiz e os reimporta no módulo atual: no raiz, os dois nomes colidem.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::{
    ai::{self, Ai},
    config::Config,
    engine::{self, Engine},
    hotkeys::service::HotkeyService,
    i18n::I18n,
    integrations::obsidian,
    jobs::{EnqueueArgs, Jobs},
    js, lock,
    notes::Notes,
    settings, translations, tray, windows,
};

/// Configurações completas (`settings:get`).
#[tauri::command]
pub async fn settings_get(config: State<'_, Mutex<Config>>) -> Result<Value, String> {
    Ok(lock(&config).get())
}

/// Aplica um patch (`settings:set`) e devolve as configurações atualizadas.
/// Emite `settings:changed` com as configurações completas só se alguma chave mudou de fato.
#[tauri::command]
pub async fn settings_set<R: Runtime>(app: AppHandle<R>, config: State<'_, Mutex<Config>>, patch: Value) -> Result<Value, String> {
    apply_patch(&app, &config, patch)
}

/// Grava o patch, avisa a interface e reage às chaves que mudaram. Usado por `settings_set`
/// e por quem altera uma configuração por conta própria (ex.: escolher a pasta do Obsidian).
pub(crate) fn apply_patch<R: Runtime>(app: &AppHandle<R>, config: &Mutex<Config>, patch: Value) -> Result<Value, String> {
    // `set` e `get` sob a mesma trava: outra chamada não pode entrar entre a gravação e a
    // leitura, senão a resposta poderia não ser o que acabou de ser salvo.
    let (changed, settings) = {
        let mut config = lock(config);
        let changed = config.set(patch)?;
        let settings = config.get();
        (changed, settings)
    };
    if !changed.is_empty() {
        // Nesta fase só existe a janela principal; o evento sai para todos os ouvintes
        // (inclusive o ouvinte do próprio app usado nos testes).
        let _ = app.emit(SETTINGS_CHANGED_EVENT, &settings);
        apply_changes(app, &changed);
    }
    Ok(settings)
}

/// Abre um link no navegador padrão (`open-external`). O renderer já filtra, mas o Rust
/// valida de novo: nada além de `http`/`https` chega ao `tauri-plugin-opener`.
#[tauri::command]
pub async fn open_external<R: Runtime>(app: AppHandle<R>, url: String) -> Result<(), String> {
    if !is_web_url(&url) {
        return Err("só links http:// ou https:// podem ser abertos".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(|error| error.to_string())
}

/// Minha janela principal. Os comandos de barra de título só existem para ela.
fn main_window<R: Runtime>(app: &AppHandle<R>) -> Result<tauri::WebviewWindow<R>, String> {
    app.get_webview_window(windows::LABEL).ok_or_else(|| "a janela principal não está aberta".into())
}

#[tauri::command]
pub fn window_minimize<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    main_window(&app)?.minimize().map_err(|error| error.to_string())
}

#[tauri::command]
pub fn window_toggle_maximize<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let window = main_window(&app)?;
    if window.is_maximized().map_err(|error| error.to_string())? {
        window.unmaximize().map_err(|error| error.to_string())
    } else {
        window.maximize().map_err(|error| error.to_string())
    }
}

/// Fechar pelo botão da barra de título segue a mesma regra do X: quem decide é o
/// `CloseRequested` em `windows.rs` (`closeToTray` ligado fica na bandeja; desligado, sai).
#[tauri::command]
pub fn window_close<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    main_window(&app)?.close().map_err(|error| error.to_string())
}

#[tauri::command]
pub fn window_toggle_fullscreen<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    windows::toggle_fullscreen(&app)
}

#[tauri::command]
pub fn window_is_fullscreen<R: Runtime>(app: AppHandle<R>) -> Result<bool, String> {
    main_window(&app)?.is_fullscreen().map_err(|error| error.to_string())
}

#[tauri::command]
pub fn window_is_maximized<R: Runtime>(app: AppHandle<R>) -> Result<bool, String> {
    main_window(&app)?.is_maximized().map_err(|error| error.to_string())
}

/// Estado do motor (`engine:status`).
#[tauri::command]
pub async fn engine_status(engine: State<'_, Arc<Engine>>) -> Result<Value, String> {
    Ok(engine.status())
}

/// CPU, RAM, GPU e o modelo recomendado (`engine:hardware`).
#[tauri::command]
pub async fn engine_hardware() -> Result<Value, String> {
    Ok(engine::hardware::detect().await)
}

/// Instala o runtime e o modelo, grava o modelo nas configurações e sobe o motor (`engine:install`).
/// O progresso sai pelo evento `engine:progress`. Uma instalação por vez.
#[tauri::command]
pub async fn engine_install<R: Runtime>(
    app: AppHandle<R>,
    engine: State<'_, Arc<Engine>>,
    config: State<'_, Mutex<Config>>,
    model: String,
) -> Result<Value, String> {
    let Some(_guard) = engine.begin_install_command() else {
        return Err("Uma instalação já está em andamento".into());
    };
    engine.install(Some(model.clone())).await?;
    // Gravar o modelo só agora: antes disso reiniciaria o motor no meio da instalação.
    apply_patch(&app, &config, json!({ "model": model }))?;
    let settings = lock(&config).get();
    engine.start(&settings).await?;
    Ok(engine.status())
}

/// Cancela o download em andamento (`engine:cancel`).
#[tauri::command]
pub async fn engine_cancel(engine: State<'_, Arc<Engine>>) -> Result<(), String> {
    engine.cancel();
    Ok(())
}

/// Chaves que mudam a linha de comando do servidor: precisam reiniciar o motor.
const ENGINE_RESTART_KEYS: [&str; 5] = ["model", "language", "initialPrompt", "threads", "transcriptionQuality"];

/// Chaves que mudam o atalho global de ditado.
const HOTKEY_KEYS: [&str; 3] = ["hotkeyKeys", "hotkeyMode", "tapToLock"];

/// Espera sem novas mudanças antes de reiniciar o motor.
const ENGINE_RESTART_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

/// Sobe (ou reinicia) o motor com as configurações atuais, sem bloquear quem chamou.
/// Falhas só vão para o log, como no Electron: o status mostra que o motor não está pronto.
pub(crate) fn start_engine<R: Runtime>(app: &AppHandle<R>) {
    let Some(engine) = app.try_state::<Arc<Engine>>().map(|engine| engine.inner().clone()) else {
        return;
    };
    let settings = settings(app).get();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = engine.start(&settings).await {
            eprintln!("[engine] {error}");
        }
    });
}

/// Dicionário do idioma da interface (`i18n:get`). As traduções da bandeja passam a usar o mesmo idioma.
#[tauri::command]
pub async fn i18n_get(config: State<'_, Mutex<Config>>, i18n: State<'_, Mutex<I18n>>) -> Result<Value, String> {
    let language = lock(&config).text("uiLanguage").to_string();
    let mut i18n = lock(&i18n);
    i18n.load(&language);
    Ok(i18n.dict().clone())
}

/// Evento com as configurações completas quando alguma chave muda.
const SETTINGS_CHANGED_EVENT: &str = "settings:changed";

/* ---------- notas ---------- */

// Os comandos de nota são `async` e fazem o disco em `spawn_blocking`: os comandos síncronos
// rodam na thread principal e travariam a janela enquanto o arquivo é lido ou gravado.

#[tauri::command]
pub async fn notes_list(notes: State<'_, Arc<Notes>>) -> Result<Value, String> {
    let notes = notes.inner().clone();
    Ok(Value::Array(blocking(move || notes.list()).await?))
}

#[tauri::command]
pub async fn notes_get(notes: State<'_, Arc<Notes>>, id: String) -> Result<Value, String> {
    let notes = notes.inner().clone();
    blocking(move || Ok(notes.get(&id).unwrap_or(Value::Null))).await
}

#[tauri::command]
pub async fn notes_update(notes: State<'_, Arc<Notes>>, id: String, patch: Value) -> Result<Value, String> {
    let notes = notes.inner().clone();
    blocking(move || Ok(notes.update(&id, patch)?.unwrap_or(Value::Null))).await
}

#[tauri::command]
pub async fn notes_delete(notes: State<'_, Arc<Notes>>, id: String) -> Result<bool, String> {
    let notes = notes.inner().clone();
    blocking(move || Ok(notes.delete(&id))).await
}

/// Exporta no formato pedido depois do diálogo "Salvar como". `true` se o usuário salvou.
/// Igual ao Electron: o nome sugerido já vem com a extensão e o filtro usa o formato em maiúsculas.
#[tauri::command]
pub async fn notes_export<R: Runtime>(
    app: AppHandle<R>,
    notes: State<'_, Arc<Notes>>,
    id: String,
    format: String,
) -> Result<bool, String> {
    let export = {
        let notes = notes.inner().clone();
        let format = format.clone();
        blocking(move || notes.export(&id, &format)).await?
    };
    let extension = format.to_ascii_uppercase();
    // Diálogo com a janela principal como dona (fica à frente dela) e sem prender a thread:
    // o resultado volta por um canal.
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file().set_file_name(export.filename.clone()).add_filter(extension, &[format.as_str()]);
    if let Some(window) = app.get_webview_window(windows::LABEL) {
        dialog = dialog.set_parent(&window);
    }
    dialog.save_file(move |chosen| {
        let _ = sender.send(chosen);
    });
    let Some(path) = receiver.await.map_err(|error| error.to_string())? else {
        return Ok(false);
    };
    let path = path.into_path().map_err(|error| error.to_string())?;
    blocking(move || std::fs::write(path, export.content.as_bytes()).map_err(|error| error.to_string())).await?;
    Ok(true)
}

/* ---------- IA ---------- */

/// Roda trabalho de disco fora da thread principal.
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|error| error.to_string())?
}

const NOTE_NOT_FOUND: &str = "Nota não encontrada";

async fn note_by_id(notes: &Arc<Notes>, id: &str) -> Result<Value, String> {
    let (notes, id) = (notes.clone(), id.to_string());
    blocking(move || notes.get(&id).ok_or_else(|| NOTE_NOT_FOUND.to_string())).await
}

/// Resume a nota com a IA e grava título e resumo nela (`ai:summarize`).
#[tauri::command]
pub async fn ai_summarize(config: State<'_, Mutex<Config>>, notes: State<'_, Arc<Notes>>, id: String) -> Result<Value, String> {
    let note = note_by_id(&notes, &id).await?;
    let settings = lock(&config).get();
    let result = ai::summarize(&note, &settings).await?;
    let (notes, patch) = (notes.inner().clone(), json!({ "title": result["title"], "summary": result["summary"] }));
    blocking(move || notes.update(&id, patch)).await?;
    Ok(result)
}

/// Começa uma conversa sobre a nota (`ai:chat`). Volta na hora; a resposta chega aos poucos
/// pelo evento `ai:chunk` (`{delta}`, `{error}` e por fim `{done:true}`). Um chat novo
/// cancela o anterior.
#[tauri::command]
pub async fn ai_chat<R: Runtime>(
    app: AppHandle<R>,
    config: State<'_, Mutex<Config>>,
    notes: State<'_, Arc<Notes>>,
    chats: State<'_, Arc<Ai>>,
    id: String,
    messages: Value,
) -> Result<(), String> {
    let note = note_by_id(&notes, &id).await?;
    let settings = lock(&config).get();
    chats.start_chat(
        note,
        messages,
        settings,
        Arc::new(move |chunk| {
            let _ = app.emit(AI_CHUNK_EVENT, chunk);
        }),
    );
    Ok(())
}

/// Ids dos modelos do endpoint configurado (`ai:models`).
#[tauri::command]
pub async fn ai_models(config: State<'_, Mutex<Config>>) -> Result<Vec<String>, String> {
    let settings = lock(&config).get();
    ai::list_models(&settings).await
}

const AI_CHUNK_EVENT: &str = "ai:chunk";

/* ---------- Obsidian ---------- */

fn vault_path(config: &Mutex<Config>) -> PathBuf {
    PathBuf::from(lock(config).text("obsidianVault"))
}

/// Escolhe a pasta do vault e grava em `obsidianVault` (`obsidian:pick-vault`).
/// `null` se o usuário cancelar.
#[tauri::command]
pub async fn obsidian_pick_vault<R: Runtime>(app: AppHandle<R>, config: State<'_, Mutex<Config>>) -> Result<Value, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file();
    if let Some(window) = app.get_webview_window(windows::LABEL) {
        dialog = dialog.set_parent(&window);
    }
    dialog.pick_folder(move |chosen| {
        let _ = sender.send(chosen);
    });
    let Some(chosen) = receiver.await.map_err(|error| error.to_string())? else {
        return Ok(Value::Null);
    };
    let path = chosen.into_path().map_err(|error| error.to_string())?;
    let text = path.to_string_lossy().into_owned();
    apply_patch(&app, &config, json!({ "obsidianVault": text }))?;
    let is_vault = blocking(move || Ok(obsidian::is_vault(&path))).await?;
    Ok(json!({ "path": text, "isVault": is_vault }))
}

/// A pasta existe? Tem `.obsidian/`? (`obsidian:status`)
#[tauri::command]
pub async fn obsidian_status(config: State<'_, Mutex<Config>>) -> Result<Value, String> {
    let vault = vault_path(&config);
    blocking(move || {
        let present = !vault.as_os_str().is_empty();
        Ok(json!({ "exists": present && obsidian::is_folder(&vault), "isVault": present && obsidian::is_vault(&vault) }))
    })
    .await
}

/// Sugestão para a tela de revisão. Com a IA fora do ar devolve os padrões e o erro em
/// `aiError`, para o usuário preencher à mão (`obsidian:suggest`).
#[tauri::command]
pub async fn obsidian_suggest(config: State<'_, Mutex<Config>>, notes: State<'_, Arc<Notes>>, id: String) -> Result<Value, String> {
    let settings = lock(&config).get();
    let note = note_by_id(&notes, &id).await?;
    let vault = vault_path(&config);
    let scan = blocking(move || obsidian::scan_vault(&vault)).await?;
    let (folders, tags) = (scan["folders"].clone(), scan["tags"].clone());
    let presets: Vec<String> = js::text(settings.get("obsidianCategories"))
        .split(['\n', ','])
        .map(|item| js::trim(item).to_string())
        .filter(|item| !item.is_empty())
        .collect();
    let default_folder = js::text(settings.get("obsidianFolder"));
    let fallback = json!({ "title": note["title"], "folder": default_folder, "tags": [], "body": js::text(note.get("text")) });
    let ctx = json!({
        "folders": folders, "tags": tags, "presets": presets,
        "autoDetect": settings.get("obsidianAutoDetect"), "defaultFolder": settings.get("obsidianFolder"),
    });
    let (suggestion, ai_error) = match ai::categorize(&note, &ctx, &settings).await {
        Ok(suggestion) => (suggestion, Value::Null),
        Err(error) => (fallback, Value::String(error)),
    };
    Ok(json!({ "folders": folders, "tags": tags, "presets": presets, "suggestion": suggestion, "aiError": ai_error }))
}

/// Grava a nota no vault e guarda o caminho em `obsidianPath` (`obsidian:write`).
#[tauri::command]
pub async fn obsidian_write(
    config: State<'_, Mutex<Config>>,
    notes: State<'_, Arc<Notes>>,
    id: String,
    data: Value,
) -> Result<Value, String> {
    let vault = vault_path(&config);
    let note = note_by_id(&notes, &id).await?;
    let notes = notes.inner().clone();
    blocking(move || {
        let rel = obsidian::write_note(&vault, &data, &note)?;
        notes.update(&id, json!({ "obsidianPath": rel }))?;
        let uri = obsidian::is_vault(&vault).then(|| obsidian::open_uri(&vault, &rel));
        Ok(json!({ "path": rel, "uri": uri }))
    })
    .await
}

/// Abre a nota no Obsidian pelo link `obsidian://` (`obsidian:open`).
#[tauri::command]
pub async fn obsidian_open<R: Runtime>(app: AppHandle<R>, config: State<'_, Mutex<Config>>, rel: String) -> Result<(), String> {
    let vault = vault_path(&config);
    if vault.as_os_str().is_empty() || rel.is_empty() {
        return Ok(());
    }
    app.opener().open_url(obsidian::open_uri(&vault, &rel), None::<&str>).map_err(|error| error.to_string())
}

/* ---------- transcrição (importação / reunião) ---------- */

/// Nome e duração vêm em cabeçalhos porque o corpo do `invoke` é o WAV cru (megabytes não
/// podem virar um array JSON de números). O nome é percent-encoded para caber num header ASCII.
const NAME_HEADER: &str = "x-name";
const TITLE_HEADER: &str = "x-title";
const DURATION_HEADER: &str = "x-duration-ms";

/// Menor WAV possível: o cabeçalho PCM canônico tem 44 bytes.
const WAV_HEADER_LEN: usize = 44;
/// Teto do WAV: o cabeçalho RIFF guarda o tamanho em 32 bits.
const WAV_MAX_LEN: u64 = 2 * 1024 * 1024 * 1024;

/// Confere o essencial de um WAV antes de gravá-lo em disco.
fn validate_wav(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() as u64 > WAV_MAX_LEN {
        return Err("o áudio passa de 2 GiB, o limite do formato WAV".into());
    }
    if bytes.len() < WAV_HEADER_LEN {
        return Err("o áudio é pequeno demais para ser um WAV".into());
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("o arquivo de áudio não é um WAV (falta o cabeçalho RIFF/WAVE)".into());
    }
    Ok(())
}

/// Nome, duração e o WAV (emprestado do pedido, sem copiar os megabytes).
fn upload<'a>(request: &'a tauri::ipc::Request<'_>, name_header: &str) -> Result<(String, f64, &'a [u8]), String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("o WAV precisa chegar como corpo binário do invoke".into());
    };
    validate_wav(bytes)?;
    let header = |name: &str| request.headers().get(name).and_then(|value| value.to_str().ok());
    let name = percent_decode(header(name_header).unwrap_or(""))?;
    let duration = header(DURATION_HEADER)
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|duration| duration.is_finite() && *duration >= 0.0)
        .unwrap_or(0.0);
    Ok((name, duration, bytes))
}

/// Idioma da transcrição: vazio (detecção automática) não vira `"language": ""` na nota.
pub(crate) fn language_of(config: &Mutex<Config>) -> Option<String> {
    let language = lock(config).text("language").to_string();
    (!language.is_empty()).then_some(language)
}

#[tauri::command]
pub async fn transcribe_start(
    config: State<'_, Mutex<Config>>,
    jobs: State<'_, Arc<Jobs>>,
    request: tauri::ipc::Request<'_>,
) -> Result<String, String> {
    let (name, duration_ms, wav) = upload(&request, NAME_HEADER)?;
    let keep_audio = lock(&config).is_truthy("saveAudio");
    let language = language_of(&config);
    // Grava o WAV (pode ter centenas de MB) sem prender a thread do runtime.
    tokio::task::block_in_place(|| {
        jobs.enqueue(EnqueueArgs { name, wav, duration_ms, source: "import".into(), keep_audio, language })
    })
}

#[tauri::command]
pub async fn meeting_done(
    config: State<'_, Mutex<Config>>,
    jobs: State<'_, Arc<Jobs>>,
    request: tauri::ipc::Request<'_>,
) -> Result<String, String> {
    let (title, duration_ms, wav) = upload(&request, TITLE_HEADER)?;
    let language = language_of(&config);
    tokio::task::block_in_place(|| {
        jobs.enqueue(EnqueueArgs { name: title, wav, duration_ms, source: "meeting".into(), keep_audio: true, language })
    })
}

/// Decodifica o `encodeURIComponent` do JS (só o que ele gera: `%XX` e UTF-8).
fn percent_decode(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3).ok_or("cabeçalho percent-encoded incompleto")?;
            let hex = std::str::from_utf8(hex).map_err(|error| error.to_string())?;
            let byte = u8::from_str_radix(hex, 16).map_err(|error| error.to_string())?;
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|error| error.to_string())
}

/// Reage às chaves que mudaram, como o `config.on('changed')` de main.js
/// (aqui só o que já tem equivalente nesta fase).
fn apply_changes<R: Runtime>(app: &AppHandle<R>, changed: &[String]) {
    let (language, theme, window_mode) = {
        let config = settings(app);
        let changed_to = |key: &str| changed.iter().any(|k| k == key).then(|| config.text(key).to_string());
        (changed_to("uiLanguage"), changed_to("theme"), changed_to("windowMode"))
    };
    if let Some(language) = language {
        translations(app).load(&language);
        let _ = tray::refresh(app);
    }
    if let Some(theme) = theme {
        windows::set_theme(app, &theme);
    }
    if let Some(window_mode) = window_mode {
        windows::set_window_mode(app, &window_mode);
    }
    if changed.iter().any(|key| key == "autoCheckUpdates") {
        if let Some(updates) = app.try_state::<Arc<crate::updater::UpdateService<R>>>() {
            updates.inner().schedule(settings(app).is_truthy("autoCheckUpdates"));
        }
    }
    if changed.iter().any(|key| key == "startWithWindows") {
        crate::sync_autostart(app);
    }
    // Como o HOTKEY_KEYS do main.js. Sem a trava das configurações: reconfigurar pode cancelar um ditado.
    if changed.iter().any(|key| HOTKEY_KEYS.contains(&key.as_str())) {
        if let Some(hotkeys) = app.try_state::<Arc<HotkeyService>>() {
            let current = settings(app).get();
            hotkeys.configure(&current);
        }
    }
    // Plugins: `settings:changed` com as configurações seguras, e o modo restrito recarrega tudo.
    if let Some(plugins) = app.try_state::<Arc<crate::plugins::host::PluginHost>>().map(|host| host.inner().clone()) {
        plugins.dispatch("settings:changed", plugins.get_settings());
        if changed.iter().any(|key| key == "restrictedMode") {
            tauri::async_runtime::spawn(async move {
                plugins.reload().await;
            });
        }
    }
    // Como o RESTART_KEYS do main.js: nunca no meio de uma instalação (quem instala sobe o motor no fim).
    if changed.iter().any(|key| ENGINE_RESTART_KEYS.contains(&key.as_str())) {
        // Adiado: quem digita o prompt inicial não deve gerar um python.exe por tecla.
        if let Some(engine) = app.try_state::<Arc<Engine>>().map(|engine| engine.inner().clone()) {
            let handle = app.clone();
            engine.debounce_restart(ENGINE_RESTART_DELAY, move || start_engine(&handle));
        }
    }
}

/// Só `http://` e `https://` (esquema sem diferenciar maiúsculas), como o regex do Electron.
fn is_web_url(url: &str) -> bool {
    let url = url.trim_start().to_ascii_lowercase();
    url.starts_with("http://") || url.starts_with("https://")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_abre_links_http_e_https() {
        assert!(is_web_url("http://exemplo.com"));
        assert!(is_web_url("https://exemplo.com/ção"));
        assert!(is_web_url("HTTPS://EXEMPLO.COM"));
        // O que o Electron recusava continua recusado aqui.
        assert!(!is_web_url("file:///C:/Windows"));
        assert!(!is_web_url("obsidian://open?vault=x"));
        assert!(!is_web_url("javascript:alert(1)"));
        assert!(!is_web_url("httpsx://exemplo.com"));
        assert!(!is_web_url(""));
    }
}
