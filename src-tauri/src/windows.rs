// Janela principal, criada sob demanda e destruída ao fechar (o app continua na bandeja).
// Porte das partes de `src/main/windows.js` que já existem nesta fase.

use std::sync::{Mutex, atomic::{AtomicBool, Ordering}};

use tauri::{AppHandle, Emitter, Manager, Runtime, Theme, WebviewUrl, WebviewWindow, WebviewWindowBuilder, window::Color};

use crate::{config::Config, lock};

pub const LABEL: &str = "main";
/// Evento enviado à janela quando ela é reaberta pela bandeja ou por uma segunda instância.
pub const SHOWN_EVENT: &str = "window:shown";
/// Evento com o estado de tela cheia (`boolean`), para a interface esconder a barra de título.
pub const FULLSCREEN_EVENT: &str = "window:fullscreen";

/// Último estado de tela cheia emitido. O `Resized` chega também ao maximizar/restaurar, e
/// não queremos repetir o evento por qualquer mudança de tamanho.
static FULLSCREEN: AtomicBool = AtomicBool::new(false);

/// Argumentos do WebView2 de TODAS as janelas (principal e overlay): o WebView2 só aceita janelas com
/// o mesmo ambiente na mesma pasta de dados. As três primeiras opções são as padrão do Tauri; a última
/// libera sons sem clique (o jingle da abertura e os bipes do overlay), como o `autoplayPolicy` do Electron.
pub const BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required";

// Medidas lógicas (96 dpi), iguais às do Electron.
const WIDTH: f64 = 1180.0;
const HEIGHT: f64 = 760.0;
const MIN_WIDTH: f64 = 900.0;
const MIN_HEIGHT: f64 = 600.0;

// Cores de fundo por tema (`THEME_COLORS` em windows.js).
const LIGHT_BACKGROUND: Color = Color(0xFF, 0xFF, 0xFF, 0xFF);
const DARK_BACKGROUND: Color = Color(0x0E, 0x0F, 0x13, 0xFF);

/// Mostra a janela principal, criando-a de novo se ela não existir (bandeja, segunda instância).
pub fn show_main<R: Runtime>(app: &AppHandle<R>) {
    let existing = app.get_webview_window(LABEL);
    // Só avisa a interface quando a janela já estava aberta: ao criar, o renderer começa do zero
    // e não precisa (nem conseguiria) receber o evento antes de carregar.
    let was_open = existing.is_some();
    let window = match existing {
        Some(window) => window,
        None => match create(app) {
            Ok(window) => window,
            Err(error) => {
                eprintln!("[janela] não foi possível criar a janela principal: {error}");
                return;
            }
        },
    };
    if window.is_minimized().unwrap_or(false) {
        let _ = window.unminimize();
    }
    let _ = window.show();
    let _ = window.set_focus();
    if was_open {
        // Ao voltar do segundo plano a interface volta para a aba principal.
        let _ = app.emit_to(LABEL, SHOWN_EVENT, ());
    }
}

/// Cria a janela, ainda invisível, com o tema e o modo de janela das configurações.
/// Quem chama é quem mostra: assim a cor de fundo entra antes do primeiro quadro.
fn create<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<WebviewWindow<R>> {
    let state = app.state::<Mutex<Config>>();
    let config = lock(state.inner());
    let (theme, window_mode) = (config.text("theme").to_string(), config.text("windowMode").to_string());
    drop(config);

    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("main/index.html".into()))
        .title("SpeakToAll")
        .inner_size(WIDTH, HEIGHT)
        .min_inner_size(MIN_WIDTH, MIN_HEIGHT)
        .center()
        .theme(theme_setting(&theme))
        .decorations(false)
        .additional_browser_args(BROWSER_ARGS)
        .maximized(window_mode == "maximized")
        .fullscreen(window_mode == "fullscreen")
        .visible(false)
        .build()?;
    // O estado inicial não tem evento (a interface ainda não carregou); ela pergunta ao abrir.
    FULLSCREEN.store(window.is_fullscreen().unwrap_or(false), Ordering::Relaxed);
    // Com o tema do sistema, o efetivo (claro ou escuro) é o do Windows; a cor acompanha,
    // como o `backgroundColor` do Electron.
    window.set_background_color(Some(background_color(window.theme()?)))?;
    Ok(window)
}

/// Aplica a preferência de tema (`theme` das configurações) à janela aberta.
pub fn set_theme<R: Runtime>(app: &AppHandle<R>, theme: &str) {
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.set_theme(theme_setting(theme));
        paint_background(&window);
    }
}

/// Repinta o fundo com a cor do tema em uso. Serve para quando o próprio Windows muda de tema
/// e a preferência é `system` (o `nativeTheme.on('updated')` do Electron).
pub fn theme_changed<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window(LABEL) {
        paint_background(&window);
    }
}

/// Aplica `windowMode` (`windowed` | `maximized` | `fullscreen`) à janela aberta.
pub fn set_window_mode<R: Runtime>(app: &AppHandle<R>, window_mode: &str) {
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.set_fullscreen(window_mode == "fullscreen");
        if window_mode == "maximized" {
            let _ = window.maximize();
        } else if window_mode == "windowed" && window.is_maximized().unwrap_or(false) {
            let _ = window.unmaximize();
        }
        sync_fullscreen(&window);
    }
}

/// Alterna tela cheia sem mexer na preferência salva (o F11 do Electron fazia assim).
pub fn toggle_fullscreen<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let window = app.get_webview_window(LABEL).ok_or("a janela principal não está aberta")?;
    let fullscreen = window.is_fullscreen().map_err(|error| error.to_string())?;
    window.set_fullscreen(!fullscreen).map_err(|error| error.to_string())?;
    sync_fullscreen(&window);
    Ok(())
}

/// Emite `window:fullscreen` quando o estado realmente mudou. Chamado no `Resized`, que também
/// chega ao maximizar/restaurar, e logo depois de mudar a tela cheia por comando.
pub fn sync_fullscreen<R: Runtime>(window: &WebviewWindow<R>) {
    if window.label() != LABEL {
        return;
    }
    let fullscreen = window.is_fullscreen().unwrap_or(false);
    if FULLSCREEN.swap(fullscreen, Ordering::Relaxed) != fullscreen {
        let _ = window.app_handle().emit_to(LABEL, FULLSCREEN_EVENT, fullscreen);
    }
}

/// Fechar a janela: com `closeToTray` ligado ela é destruída e o app segue na bandeja
/// (quem mantém o app vivo é o `RunEvent::ExitRequested` em `lib.rs`); desligado, o app sai.
pub fn on_close_requested<R: Runtime>(app: &AppHandle<R>, api: &tauri::CloseRequestApi) {
    if !lock(&app.state::<Mutex<Config>>()).is_truthy("closeToTray") {
        api.prevent_close();
        app.exit(0);
    }
}

/// `light` e `dark` ficam fixos; qualquer outro valor (o padrão é `system`) segue o sistema.
fn theme_setting(theme: &str) -> Option<Theme> {
    match theme {
        "light" => Some(Theme::Light),
        "dark" => Some(Theme::Dark),
        _ => None,
    }
}

fn paint_background<R: Runtime>(window: &WebviewWindow<R>) {
    if let Ok(theme) = window.theme() {
        let _ = window.set_background_color(Some(background_color(theme)));
    }
}

fn background_color(theme: Theme) -> Color {
    match theme {
        Theme::Dark => DARK_BACKGROUND,
        _ => LIGHT_BACKGROUND,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tema_das_configuracoes_vira_preferencia_da_janela() {
        assert_eq!(theme_setting("light"), Some(Theme::Light));
        assert_eq!(theme_setting("dark"), Some(Theme::Dark));
        // Qualquer valor desconhecido (o padrão é `system`) segue o sistema.
        assert_eq!(theme_setting("system"), None);
        assert_eq!(theme_setting(""), None);
    }

    #[test]
    fn cores_de_fundo_sao_as_do_tema() {
        assert_eq!(background_color(Theme::Light), Color(0xFF, 0xFF, 0xFF, 0xFF));
        assert_eq!(background_color(Theme::Dark), Color(0x0E, 0x0F, 0x13, 0xFF));
    }
}
