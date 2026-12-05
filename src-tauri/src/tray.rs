// Ícone da bandeja: Abrir / Sair, com os rótulos no idioma da interface.
//
// O ícone é o mesmo PNG do Electron (assets/tray*.png, gerados de assets/tray.svg por
// scripts/gerar-icones.js), embutido no executável. Lá o Electron escolhe o tamanho pela
// escala da tela; aqui quem escolhe é a escala do monitor principal, onde fica a barra.

use std::sync::Mutex;

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Runtime, image::Image};

use crate::{i18n::I18n, lock, windows};

pub const ID: &str = "main";
const OPEN: &str = "open";
const QUIT: &str = "quit";

/// Chaves do dicionário usadas no menu (conferidas nos testes).
#[cfg(test)]
const MENU_KEYS: [&str; 2] = ["tray.open", "tray.quit"];

/// Lado, em pixels, de cada PNG. O da escala pedida é o menor que cobre 16 px × escala.
const PNGS: [(f64, &[u8]); 5] = [
    (16.0, include_bytes!("../../assets/tray.png")),
    (20.0, include_bytes!("../../assets/tray@1.25x.png")),
    (24.0, include_bytes!("../../assets/tray@1.5x.png")),
    (32.0, include_bytes!("../../assets/tray@2x.png")),
    (48.0, include_bytes!("../../assets/tray@3x.png")),
];

/// Cria o ícone na bandeira. Clique esquerdo abre a janela; o menu fica no clique direito.
pub fn create<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    TrayIconBuilder::with_id(ID)
        .icon(icon(app)?)
        .tooltip("SpeakToAll")
        .menu(&menu(app)?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            OPEN => windows::show_main(app),
            QUIT => app.exit(0),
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

fn menu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let state = app.state::<Mutex<I18n>>();
    let i18n = lock(state.inner());
    let open = MenuItem::with_id(app, OPEN, i18n.t("tray.open"), true, None::<&str>)?;
    let quit = MenuItem::with_id(app, QUIT, i18n.t("tray.quit"), true, None::<&str>)?;
    Menu::with_items(app, &[&open, &quit])
}

fn icon<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Image<'static>> {
    let scale = app.primary_monitor()?.map_or(1.0, |monitor| monitor.scale_factor());
    Image::from_bytes(png_for_scale(scale))
}

fn png_for_scale(scale: f64) -> &'static [u8] {
    let wanted = 16.0 * scale;
    // Acima do maior PNG disponível (300 %), fica o maior mesmo.
    let found = PNGS.iter().find(|(size, _)| *size >= wanted).or(PNGS.last()).expect("há PNGs na lista");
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
    fn png_da_bandeira_acompanha_a_escala() {
        let png = |file: &str| std::fs::read(file).unwrap();
        let asset = |name: &str| png(&format!("{}/../assets/{name}", env!("CARGO_MANIFEST_DIR")));
        assert_eq!(png_for_scale(1.0), asset("tray.png"));
        assert_eq!(png_for_scale(1.25), asset("tray@1.25x.png"));
        assert_eq!(png_for_scale(1.5), asset("tray@1.5x.png"));
        // 175 % precisa de 28 px: usa o de 32 px (2x) em vez de ampliar o de 24 px.
        assert_eq!(png_for_scale(1.75), asset("tray@2x.png"));
        assert_eq!(png_for_scale(2.0), asset("tray@2x.png"));
        assert_eq!(png_for_scale(2.5), asset("tray@3x.png"));
        // Além do maior PNG, fica o maior mesmo.
        assert_eq!(png_for_scale(3.5), asset("tray@3x.png"));
    }

    #[test]
    fn pngs_embutidos_sao_validos() {
        for (size, png) in PNGS {
            let image = Image::from_bytes(png).expect("PNG válido");
            assert_eq!((image.width(), image.height()), (size as u32, size as u32));
        }
    }
}
