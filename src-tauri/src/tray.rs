// Ícone da bandeja, porte de `src/main/tray.js`: Abrir, Gravar/Parar, comandos de plugins,
// Verificar atualizações e Sair, com os rótulos no idioma da interface.
//
// O ícone é o mesmo PNG do Electron (assets/tray*.png e assets/tray-rec*.png, gerados dos SVG por
// scripts/gerar-icones.js), embutido no executável. Lá o Electron escolhe o tamanho pela
// escala da tela; aqui quem escolhe é a escala do monitor principal, onde fica a barra.
// Durante a gravação o ícone vira o vermelho (`set_recording`).

use std::sync::{Arc, Mutex};

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Runtime, image::Image};
use tauri_plugin_opener::OpenerExt;

use crate::{dictation::Dictation, i18n::I18n, lock, windows};

pub const ID: &str = "main";
const OPEN: &str = "open";
const RECORD: &str = "record";
const CHECK_UPDATES: &str = "check-updates";
const QUIT: &str = "quit";
/// Prefixo dos itens de comandos de plugins (`plugin:<pluginId>:<commandId>`).
const PLUGIN_PREFIX: &str = "plugin:";
/// Sem o atualizador (não existe no estado do app), "Verificar atualizações" leva à página de versões.
const RELEASES_URL: &str = "https://github.com/LucasTrombiniBatista/SpeakToAll/releases/latest";

/// Chaves do dicionário usadas no menu e no ícone (conferidas nos testes).
#[cfg(test)]
const MENU_KEYS: [&str; 5] = ["tray.open", "tray.record", "tray.check-updates", "tray.quit", "tray.recording"];

/// Comando de um plugin no menu (`setPluginCommands` do JS).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginCommand {
    pub plugin_id: String,
    pub id: String,
    pub name: String,
    pub plugin_name: String,
}

/// Comandos de plugins e se a gravação está em andamento: o menu e o ícone dependem dos dois.
#[derive(Default)]
struct Shared {
    plugin_commands: Vec<PluginCommand>,
    recording: bool,
}

fn shared() -> &'static Mutex<Shared> {
    static SHARED: std::sync::OnceLock<Mutex<Shared>> = std::sync::OnceLock::new();
    SHARED.get_or_init(|| Mutex::new(Shared::default()))
}

/// Lado, em pixels, de cada PNG. O da escala pedida é o menor que cobre 16 px × escala.
const PNGS: [(f64, &[u8]); 5] = [
    (16.0, include_bytes!("../../assets/tray.png")),
    (20.0, include_bytes!("../../assets/tray@1.25x.png")),
    (24.0, include_bytes!("../../assets/tray@1.5x.png")),
    (32.0, include_bytes!("../../assets/tray@2x.png")),
    (48.0, include_bytes!("../../assets/tray@3x.png")),
];

/// Os mesmos tamanhos, com o ícone vermelho de gravação.
const RECORDING_PNGS: [(f64, &[u8]); 5] = [
    (16.0, include_bytes!("../../assets/tray-rec.png")),
    (20.0, include_bytes!("../../assets/tray-rec@1.25x.png")),
    (24.0, include_bytes!("../../assets/tray-rec@1.5x.png")),
    (32.0, include_bytes!("../../assets/tray-rec@2x.png")),
    (48.0, include_bytes!("../../assets/tray-rec@3x.png")),
];

/// Cria o ícone na bandeja. Clique esquerdo abre a janela; o menu fica no clique direito.
pub fn create<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    // Lido antes: a trava não pode ficar presa durante a montagem do menu, que a pede de novo.
    let recording = lock(shared()).recording;
    TrayIconBuilder::with_id(ID)
        .icon(icon(app, recording)?)
        .tooltip("SpeakToAll")
        .menu(&menu(app)?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            OPEN => windows::show_main(app),
            RECORD => {
                if let Some(dictation) = app.try_state::<Arc<Dictation>>() {
                    dictation.toggle();
                }
            }
            CHECK_UPDATES => {
                // Checagem pedida pelo usuário: sempre dá retorno (aviso no app), então mostra a janela.
                windows::show_main(app);
                match app.try_state::<Arc<crate::updater::UpdateService<R>>>() {
                    Some(updates) => {
                        let updates = updates.inner().clone();
                        tauri::async_runtime::spawn(async move {
                            updates.check(true).await;
                        });
                    }
                    None => {
                        if let Err(error) = app.opener().open_url(RELEASES_URL, None::<&str>) {
                            eprintln!("[bandeja] não foi possível abrir a página de versões: {error}");
                        }
                    }
                }
            }
            QUIT => app.exit(0),
            // `plugin:<pluginId>:<commandId>` roda o comando do plugin (o id do plugin não tem `:`).
            id if id.starts_with(PLUGIN_PREFIX) => {
                if let Some((plugin_id, command_id)) = id[PLUGIN_PREFIX.len()..].split_once(':') {
                    crate::plugins::app::run_command_detached(app, plugin_id.to_string(), command_id.to_string());
                }
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                windows::show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

/// Troca os rótulos do menu quando muda o idioma da interface.
pub fn refresh<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    match app.tray_by_id(ID) {
        Some(tray) => tray.set_menu(Some(menu(app)?)),
        None => Ok(()),
    }
}

/// Comandos dos plugins no menu (`setPluginCommands` do JS).
pub fn set_plugin_commands<R: Runtime>(app: &AppHandle<R>, commands: Vec<PluginCommand>) -> tauri::Result<()> {
    lock(shared()).plugin_commands = commands;
    refresh(app)
}

/// Ícone e dica de gravação (`setRecording` do JS).
pub fn set_recording<R: Runtime>(app: &AppHandle<R>, recording: bool) -> tauri::Result<()> {
    lock(shared()).recording = recording;
    let Some(tray) = app.tray_by_id(ID) else { return Ok(()) };
    tray.set_icon(Some(icon(app, recording)?))?;
    let tooltip = if recording { lock(app.state::<Mutex<I18n>>().inner()).t("tray.recording") } else { "SpeakToAll".to_string() };
    tray.set_tooltip(Some(tooltip))
}

fn menu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let state = app.state::<Mutex<I18n>>();
    let i18n = lock(state.inner());
    let open = MenuItem::with_id(app, OPEN, i18n.t("tray.open"), true, None::<&str>)?;
    let record = MenuItem::with_id(app, RECORD, i18n.t("tray.record"), true, None::<&str>)?;
    let check_updates = MenuItem::with_id(app, CHECK_UPDATES, i18n.t("tray.check-updates"), true, None::<&str>)?;
    let quit = MenuItem::with_id(app, QUIT, i18n.t("tray.quit"), true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let plugins = {
        let commands = lock(shared()).plugin_commands.clone();
        let items = commands
            .iter()
            .map(|command| MenuItem::with_id(app, plugin_item_id(command), plugin_item_label(command), true, None::<&str>))
            .collect::<tauri::Result<Vec<_>>>()?;
        let refs: Vec<&dyn tauri::menu::IsMenuItem<R>> = items.iter().map(|item| item as &dyn tauri::menu::IsMenuItem<R>).collect();
        if refs.is_empty() { None } else { Some(Submenu::with_items(app, "Plugins", true, &refs)?) }
    };
    let mut entries: Vec<&dyn tauri::menu::IsMenuItem<R>> = vec![&open, &record];
    if let Some(plugins) = &plugins {
        entries.push(plugins);
    }
    entries.extend([&separator as &dyn tauri::menu::IsMenuItem<R>, &check_updates]);
    let second_separator = PredefinedMenuItem::separator(app)?;
    entries.extend([&second_separator as &dyn tauri::menu::IsMenuItem<R>, &quit]);
    Menu::with_items(app, &entries)
}

/// Só em desenvolvimento: os rótulos do menu atual (o submenu de plugins vem como `Plugins > item`).
#[cfg(debug_assertions)]
pub fn debug_menu_labels<R: Runtime>(app: &AppHandle<R>) -> Vec<String> {
    use tauri::menu::MenuItemKind;
    let Ok(menu) = menu(app) else { return Vec::new() };
    let mut labels = Vec::new();
    for item in menu.items().unwrap_or_default() {
        match item {
            MenuItemKind::MenuItem(item) => labels.push(item.text().unwrap_or_default()),
            MenuItemKind::Submenu(submenu) => {
                let name = submenu.text().unwrap_or_default();
                for inner in submenu.items().unwrap_or_default() {
                    if let MenuItemKind::MenuItem(inner) = inner {
                        labels.push(format!("{name} > {}", inner.text().unwrap_or_default()));
                    }
                }
            }
            _ => {}
        }
    }
    labels
}

fn plugin_item_id(command: &PluginCommand) -> String {
    format!("{PLUGIN_PREFIX}{}:{}", command.plugin_id, command.id)
}

fn plugin_item_label(command: &PluginCommand) -> String {
    format!("{}: {}", command.plugin_name, command.name)
}

fn icon<R: Runtime>(app: &AppHandle<R>, recording: bool) -> tauri::Result<Image<'static>> {
    let scale = app.primary_monitor()?.map_or(1.0, |monitor| monitor.scale_factor());
    Image::from_bytes(png_for_scale(scale, recording))
}

fn png_for_scale(scale: f64, recording: bool) -> &'static [u8] {
    let pngs = if recording { &RECORDING_PNGS } else { &PNGS };
    let wanted = 16.0 * scale;
    // Acima do maior PNG disponível (300 %), fica o maior mesmo.
    let found = pngs.iter().find(|(size, _)| *size >= wanted).or(pngs.last()).expect("há PNGs na lista");
    found.1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chaves_do_menu_existem_nos_idiomas_reais() {
        let mut i18n = I18n::new(crate::paths::repo_locales_dir());
        for lang in ["pt-BR", "en"] {
            i18n.load(lang);
            for key in MENU_KEYS {
                assert_ne!(i18n.t(key), key, "chave ausente em {lang}.json: {key}");
            }
        }
    }

    #[test]
    fn png_da_bandeja_acompanha_a_escala() {
        let png = |file: &str| std::fs::read(file).unwrap();
        let asset = |name: &str| png(&format!("{}/../assets/{name}", env!("CARGO_MANIFEST_DIR")));
        assert_eq!(png_for_scale(1.0, false), asset("tray.png"));
        assert_eq!(png_for_scale(1.25, false), asset("tray@1.25x.png"));
        assert_eq!(png_for_scale(1.5, false), asset("tray@1.5x.png"));
        // 175 % precisa de 28 px: usa o de 32 px (2x) em vez de ampliar o de 24 px.
        assert_eq!(png_for_scale(1.75, false), asset("tray@2x.png"));
        assert_eq!(png_for_scale(2.0, false), asset("tray@2x.png"));
        assert_eq!(png_for_scale(2.5, false), asset("tray@3x.png"));
        // Além do maior PNG, fica o maior mesmo.
        assert_eq!(png_for_scale(3.5, false), asset("tray@3x.png"));
    }

    #[test]
    fn icone_de_gravacao_usa_os_png_vermelhos() {
        let asset = |name: &str| std::fs::read(format!("{}/../assets/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert_eq!(png_for_scale(1.0, true), asset("tray-rec.png"));
        assert_eq!(png_for_scale(1.25, true), asset("tray-rec@1.25x.png"));
        assert_eq!(png_for_scale(2.0, true), asset("tray-rec@2x.png"));
        assert_eq!(png_for_scale(3.5, true), asset("tray-rec@3x.png"));
        assert_ne!(png_for_scale(1.0, true), png_for_scale(1.0, false));
    }

    #[test]
    fn comando_de_plugin_vira_item_com_id_e_rotulo() {
        let command = PluginCommand { plugin_id: "maiuscula-inicial".into(), id: "toggle-period".into(), name: "Ligar/desligar ponto final".into(), plugin_name: "Maiúscula inicial".into() };
        assert_eq!(plugin_item_id(&command), "plugin:maiuscula-inicial:toggle-period");
        assert_eq!(plugin_item_label(&command), "Maiúscula inicial: Ligar/desligar ponto final");
    }

    #[test]
    fn pngs_embutidos_sao_validos() {
        for (size, png) in PNGS.into_iter().chain(RECORDING_PNGS) {
            let image = Image::from_bytes(png).expect("PNG válido");
            assert_eq!((image.width(), image.height()), (size as u32, size as u32));
        }
    }
}
