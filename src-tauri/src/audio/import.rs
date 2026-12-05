//! Importação de arquivos de áudio: decodifica em Rust (symphonia) para WAV 16 kHz mono numa pasta
//! temporária, sem trafegar o áudio pela ponte. Substitui o `fileToWav` do renderer.

use std::path::{Path, PathBuf};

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
