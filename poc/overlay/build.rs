use tauri_build::{AppManifest, Attributes};

fn main() {
    // Declara os comandos do app: so ganham permissao (allow-*) as janelas que as listarem em capabilities/.
    tauri_build::try_build(
        Attributes::new().app_manifest(AppManifest::new().commands(&["show_overlay", "hide_overlay"])),
    )
    .expect("falha no tauri-build");
}
