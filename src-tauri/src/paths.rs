// Caminhos de dados do app.
//
// A pasta é a mesma do Electron (`%APPDATA%\speaktoall`, decisão D6 do plano): notas, modelo
// e configurações precisam sobreviver à troca de casca. Por isso nada aqui usa `app_data_dir()`
// do Tauri, que apontaria para `%APPDATA%\com.lucastrombini.speaktoall`.

use std::{env, ffi::OsString, path::{Path, PathBuf}};

use tauri::{Runtime, path::BaseDirectory};

use crate::i18n::FALLBACK_LANG;

/// Variável de ambiente que troca a pasta de dados (testes e desenvolvimento).
pub const DATA_DIR_VAR: &str = "SPEAKTOALL_DATA_DIR";
/// Mesmo nome do `name` no package.json: o Electron usa `%APPDATA%\<name>`.
const DATA_DIR_NAME: &str = "speaktoall";
/// Destino de `bundle.resources` para os arquivos de idioma (no Windows, ao lado do executável).
pub const LOCALES_DIR: &str = "locales";

/// `%APPDATA%\speaktoall`, ou a pasta indicada por `SPEAKTOALL_DATA_DIR` quando a variável está definida.
/// Devolve `None` se o Windows não souber informar a pasta de dados do usuário.
pub fn data_dir() -> Option<PathBuf> {
    data_dir_from(env::var_os(DATA_DIR_VAR), dirs::config_dir())
}

fn data_dir_from(override_dir: Option<OsString>, appdata: Option<PathBuf>) -> Option<PathBuf> {
    match override_dir.filter(|dir| !dir.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => appdata.map(|base| base.join(DATA_DIR_NAME)),
    }
}

/// Destino de `bundle.resources` para o `server.py` do motor.
pub const SERVER_SCRIPT: &str = "fw/server.py";

/// `server.py` empacotado com o app (None se o recurso não estiver lá).
pub fn server_script<R: Runtime>(paths: &tauri::path::PathResolver<R>) -> Option<PathBuf> {
    let path = paths.resolve(SERVER_SCRIPT, BaseDirectory::Resource).ok()?;
    path.is_file().then(|| strip_verbatim(path))
}

/// Tira o prefixo `\\?\` do caminho: o Python e outros programas nem sempre o aceitam.
fn strip_verbatim(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(plain) if !plain.starts_with("UNC") => PathBuf::from(plain),
        _ => path,
    }
}

/// Pasta com os `<lang>.json`.
///
/// No app instalado eles vêm de `bundle.resources` (resolvido com `BaseDirectory::Resource`).
/// Em `cargo run` o tauri-build também copia os recursos para junto do executável; se ainda
/// assim o recurso não estiver lá, vale a pasta do próprio repositório.
pub fn locales_dir<R: Runtime>(paths: &tauri::path::PathResolver<R>) -> PathBuf {
    let bundled = paths.resolve(LOCALES_DIR, BaseDirectory::Resource).ok();
    pick_locales_dir(bundled.as_deref(), &repo_locales_dir())
}

/// Escolhe entre a pasta empacotada e a do repositório pela presença do idioma de reserva.
fn pick_locales_dir(bundled: Option<&Path>, repo: &Path) -> PathBuf {
    match bundled {
        Some(dir) if dir.join(format!("{FALLBACK_LANG}.json")).is_file() => dir.to_path_buf(),
        _ => repo.to_path_buf(),
    }
}

/// `src/common/locales` do repositório, embutida em tempo de compilação (`CARGO_MANIFEST_DIR`).
pub(crate) fn repo_locales_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("src").join("common").join("locales")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn sem_variavel_usa_appdata_speaktoall() {
        let appdata = tempdir();
        let dir = data_dir_from(None, Some(appdata.path().to_path_buf())).unwrap();
        assert_eq!(dir, appdata.path().join("speaktoall"));
    }

    #[test]
    fn variavel_de_ambiente_troca_a_pasta() {
        let dir = data_dir_from(Some("D:/dados de teste".into()), Some("C:/ignorar".into())).unwrap();
        assert_eq!(dir, PathBuf::from("D:/dados de teste"));
    }

    #[test]
    fn variavel_vazia_e_como_se_nao_existisse() {
        let dir = data_dir_from(Some(String::new().into()), Some("C:/AppData".into())).unwrap();
        assert_eq!(dir, PathBuf::from("C:/AppData").join("speaktoall"));
    }

    #[test]
    fn sem_appdata_nem_variavel_nao_ha_pasta() {
        assert_eq!(data_dir_from(None, None), None);
    }

    #[test]
    fn idiomas_vem_da_pasta_empacotada_quando_ela_existe() {
        let (repo, bundled) = (tempdir(), tempdir());
        std::fs::write(bundled.path().join("en.json"), "{}").unwrap();
        assert_eq!(pick_locales_dir(Some(bundled.path()), repo.path()), bundled.path());
    }

    #[test]
    fn idiomas_caem_no_repositorio_quando_falta_o_recurso() {
        let repo = tempdir();
        let sem_recurso = tempdir();
        assert_eq!(pick_locales_dir(None, repo.path()), repo.path());
        assert_eq!(pick_locales_dir(Some(sem_recurso.path()), repo.path()), repo.path());
    }

    #[test]
    fn pasta_de_idiomas_do_repositorio_existe() {
        assert!(repo_locales_dir().join(format!("{FALLBACK_LANG}.json")).is_file());
    }
}
