use tauri_build::{AppManifest, Attributes};

fn main() {
    // Declara os comandos próprios do app: só ganham permissão (allow-*) as janelas
    // que os listarem em capabilities/. O plugin de instância única não tem comandos.
    tauri_build::try_build(
        Attributes::new().app_manifest(AppManifest::new().commands(&[
            "settings_get",
            "settings_set",
            "i18n_get",
            "open_external",
            "window_minimize",
            "window_toggle_maximize",
            "window_close",
            "window_toggle_fullscreen",
            "window_is_fullscreen",
            "window_is_maximized",
            "notes_list",
            "notes_get",
            "notes_update",
            "notes_delete",
            "notes_export",
            "transcribe_start",
            "meeting_done",
            "ai_summarize",
            "ai_chat",
            "ai_models",
            "obsidian_pick_vault",
            "obsidian_status",
            "obsidian_suggest",
            "obsidian_write",
            "obsidian_open",
            "engine_status",
            "engine_hardware",
            "engine_install",
            "engine_cancel",
        ])),
    )
    .expect("falha no tauri-build");
}
