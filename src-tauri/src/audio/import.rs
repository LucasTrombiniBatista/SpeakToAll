//! Importação de arquivos de áudio: decodifica em Rust (symphonia) para WAV 16 kHz mono numa pasta
//! temporária, sem trafegar o áudio pela ponte. Substitui o `fileToWav` do renderer.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tauri::{AppHandle, Listener, Runtime};

use super::{decode, AudioService};

/// Extensões que o diálogo de arquivo oferece (o `accept="audio/*,video/*"` do Electron). Opus e webm
/// entram na lista para o usuário ver o erro claro em vez de não achar o arquivo.
pub const EXTENSIONS: &[&str] = &["mp3", "m4a", "aac", "wav", "ogg", "oga", "flac", "opus", "webm", "mp4", "mkv", "mov", "wma"];

/// Arquivo decodificado, pronto para a fila.
pub struct Decoded {
    pub path: PathBuf,
    pub name: String,
    pub duration_ms: f64,
}

/// Nome que vira o título da nota: o nome do arquivo, com a extensão, como o `f.name` do JS.
pub fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string_lossy().into_owned())
}

impl AudioService {
    /// Decodifica `source` para um WAV temporário. Roda na thread que chamou (use `spawn_blocking`).
    pub fn decode_file(&self, source: &Path) -> Result<Decoded, String> {
        check_path(source)?;
        let out = self.temp_file("import", ".wav")?;
        match decode::decode_to_wav(source, &out) {
            Ok(info) => Ok(Decoded { path: out, name: file_name(source), duration_ms: info.seconds * 1000.0 }),
            Err(error) => {
                let _ = std::fs::remove_file(&out);
                Err(format!("{error:#}"))
            }
        }
    }
}

/// Só arquivos comuns, com extensão de áudio/vídeo conhecida, e nada de caminhos de rede (UNC) ou de
/// dispositivo (`\\?\`, `\\.\`): abrir um `\\servidor\share` faria o Windows tentar autenticar na rede.
pub fn check_path(path: &Path) -> Result<(), String> {
    let text = path.to_string_lossy();
    if text.starts_with("\\\\") || text.starts_with("//") {
        return Err("caminhos de rede ou de dispositivo não são aceitos".into());
    }
    let allowed = path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| EXTENSIONS.iter().any(|known| known.eq_ignore_ascii_case(ext)));
    if !allowed {
        return Err("tipo de arquivo não aceito. Use mp3, m4a, wav, ogg ou flac.".into());
    }
    let metadata = std::fs::metadata(path).map_err(|error| format!("não foi possível abrir o arquivo: {error}"))?;
    if !metadata.is_file() {
        return Err("o caminho não é um arquivo".into());
    }
    Ok(())
}

/// Quanto tempo um caminho entregue pelo Tauri num arraste continua valendo para `transcribe_import`.
const ALLOW_FOR: Duration = Duration::from_secs(120);

/// Caminhos que o Tauri entregou num arraste de arquivos para a janela. O renderer só pode pedir a
/// importação desses, uma vez e por pouco tempo: um webview comprometido não escolhe arquivos do disco.
#[derive(Default)]
pub struct ImportAllowlist {
    entries: Mutex<Vec<(PathBuf, Instant)>>,
}

impl ImportAllowlist {
    pub fn allow(&self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut entries = crate::lock(&self.entries);
        entries.retain(|(_, at)| at.elapsed() < ALLOW_FOR);
        entries.extend(paths.into_iter().map(|path| (path, Instant::now())));
    }

    /// Consome a permissão de `path`.
    pub fn take(&self, path: &Path) -> Result<PathBuf, String> {
        let mut entries = crate::lock(&self.entries);
        entries.retain(|(_, at)| at.elapsed() < ALLOW_FOR);
        match entries.iter().position(|(allowed, _)| allowed == path) {
            Some(index) => Ok(entries.remove(index).0),
            None => Err("arquivo não autorizado: solte-o na janela ou escolha-o pelo diálogo".into()),
        }
    }
}

/// Guarda os caminhos de cada `tauri://drag-drop` na lista de permitidos.
pub fn listen_drops<R: Runtime>(app: &AppHandle<R>, allowlist: Arc<ImportAllowlist>) {
    app.listen("tauri://drag-drop", move |event| {
        let Ok(payload) = serde_json::from_str::<serde_json::Value>(event.payload()) else { return };
        let paths = payload["paths"].as_array().into_iter().flatten().filter_map(|path| path.as_str().map(PathBuf::from));
        allowlist.allow(paths);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recusa_caminhos_de_rede_dispositivo_e_arquivos_estranhos() {
        let dir = tempfile::tempdir().unwrap();
        for bad in [r"\\servidor\share\a.mp3", "//servidor/share/a.mp3", r"\\?\C:\a.mp3", r"\\.\pipe\a.mp3"] {
            assert!(check_path(Path::new(bad)).unwrap_err().contains("rede ou de dispositivo"), "{bad}");
        }
        let text = dir.path().join("nota.txt");
        std::fs::write(&text, "x").unwrap();
        assert!(check_path(&text).unwrap_err().contains("tipo de arquivo"));
        assert!(check_path(&dir.path().join("sem-extensao")).is_err());
        let folder = dir.path().join("pasta.mp3");
        std::fs::create_dir(&folder).unwrap();
        assert!(check_path(&folder).unwrap_err().contains("não é um arquivo"));
        let ok = dir.path().join("a.MP3");
        std::fs::write(&ok, "x").unwrap();
        assert!(check_path(&ok).is_ok());
        assert!(check_path(&dir.path().join("sumiu.mp3")).unwrap_err().contains("não foi possível abrir"));
    }

    #[test]
    fn permissao_vale_uma_vez() {
        let list = ImportAllowlist::default();
        let path = PathBuf::from("C:/a.mp3");
        assert!(list.take(&path).is_err());
        list.allow([path.clone()]);
        assert_eq!(list.take(&path).unwrap(), path);
        assert!(list.take(&path).is_err());
    }
}
