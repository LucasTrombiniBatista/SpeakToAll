// Notas: um `<id>.json` por nota, sem banco de dados.
//
// Porte de `test/reference/notes.js`: mesmas chaves, mesma ordem, mesmo texto no disco (duas casas de
// indentação, sem linha no final) e mesmo `id` (`<milissegundos em base 36>-<6 caracteres>`).
// O Electron continua lendo e gravando estas notas durante a transição, então qualquer mudança
// no formato quebra a compatibilidade — há testes de paridade com o JS em `tests/compat_notes.rs`.
//
// Diferenças conhecidas e aceitas em relação ao JS:
// - `id` é gerado com outro gerador aleatório (o `Math.random` não existe no Rust); o formato é
//   o mesmo e a unicidade é garantida pelo relógio + contador.
// - `defaultTitle` conta o tamanho em unidades UTF-16 como o JS; no caso extremo de um corte no
//   meio de um par substituto (emoji), o Rust não mantém o par quebrado: ele o descarta.
// - Números: depois de ler, inteiros com parte fracionária zero (`2000.0`) viram inteiros
//   (`2000`), como o `JSON.parse` do Node faz, e o texto gravado fica igual ao do Electron.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Map, Value};

use crate::config::{normalize_numbers, write_atomic};

/// Título quando a nota não tem texto.
pub const UNTITLED: &str = "Nota sem título";

/// Limite do título gerado a partir do texto.
const TITLE_MAX: usize = 60;
/// Limite do nome do arquivo exportado (antes da extensão).
const NAME_MAX: usize = 80;

/// Aviso de mudança: `tipo` (`create`/`update`/`delete`) e `id` da nota.
pub type ChangeListener = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Arquivo exportado: nome sugerido e conteúdo.
pub struct Export {
    pub filename: String,
    pub content: String,
}

/// Notas de uma pasta. Os métodos são `&self`; a serialização das operações de arquivo fica num
/// `Mutex` interno, porque a fila de transcrição grava nas notas enquanto a interface lê.
pub struct Notes {
    dir: PathBuf,
    audio_dir: Option<PathBuf>,
    io: Mutex<()>,
    listener: Option<ChangeListener>,
}

impl Notes {
    /// Cria a pasta se faltar (como o `init` do JS) e prepara as notas.
    pub fn init(dir: &Path, audio_dir: Option<&Path>) -> Notes {
        let _ = fs::create_dir_all(dir);
        Notes {
            dir: dir.to_path_buf(),
            audio_dir: audio_dir.map(Path::to_path_buf),
            io: Mutex::new(()),
            listener: None,
        }
    }

    /// Quem avisar quando uma nota for criada, atualizada ou excluída.
    pub fn with_listener(mut self, listener: ChangeListener) -> Notes {
        self.listener = Some(listener);
        self
    }

    fn notify(&self, kind: &str, id: &str) {
        if let Some(listener) = &self.listener {
            listener(kind, id);
        }
    }

    /// `<pasta>/<id>.json`, ou `None` para um id fora do padrão `[\w-]` (o `_file` do JS).
    fn file(&self, id: &str) -> Option<PathBuf> {
        valid_id(id).then(|| self.dir.join(format!("{id}.json")))
    }

    /// Cria uma nota com os campos padrão e devolve a nota salva.
    pub fn create(&self, partial: Value) -> Result<Value, String> {
        let id = new_id();
        let created_at = now_ms();
        let partial = match partial {
            Value::Null => Map::new(),
            Value::Object(map) => map,
            _ => return Err("as propriedades da nota precisam ser um objeto".into()),
        };

        let mut note = base_note(&id, created_at);
        for (key, mut value) in partial {
            normalize_numbers(&mut value);
            note.insert(key, value);
        }
        // O id pedido pelo chamador nunca vale: o `create` do JS sempre reassina o gerado.
        note.insert("id".into(), Value::String(id.clone()));
        if !is_truthy(note.get("title")) {
            let title = default_title(&js_text(note.get("text")));
            note.insert("title".into(), Value::String(title));
        }

        {
            let _guard = crate::lock(&self.io);
            write_note(&self.dir, &note)?;
        }
        self.notify("create", &id);
        Ok(Value::Object(note))
    }

    /// Nota completa, ou `None` se ela não existir (ou o arquivo estiver corrompido).
    pub fn get(&self, id: &str) -> Option<Value> {
        let file = self.file(id)?;
        let _guard = crate::lock(&self.io);
        read_note(&file)
    }

    /// Notas sem `segments` (podem ser grandes), da mais recente para a mais antiga.
    /// Arquivos fora do formato de nota são ignorados, como o `catch {}` do JS.
    pub fn list(&self) -> Result<Vec<Value>, String> {
        let _guard = crate::lock(&self.io);
        let entries = fs::read_dir(&self.dir).map_err(|error| error.to_string())?;
        let mut notes = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Some(Value::Object(mut note)) = read_note(&path) else {
                continue;
            };
            // O `const { segments, ...n }` do JS.
            note.remove("segments");
            notes.push(Value::Object(note));
        }
        drop(_guard);
        // `b.createdAt - a.createdAt`; sem `createdAt` (ou com tipo estranho) conta como 0.
        notes.sort_by(|a, b| {
            let a = a.get("createdAt").and_then(Value::as_f64).unwrap_or(0.0);
            let b = b.get("createdAt").and_then(Value::as_f64).unwrap_or(0.0);
            b.partial_cmp(&a).unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(notes)
    }

    /// Aplica um patch na nota e devolve a nota atualizada, ou `None` se ela não existir.
    pub fn update(&self, id: &str, patch: Value) -> Result<Option<Value>, String> {
        let Value::Object(patch) = patch else {
            return Err("o patch da nota precisa ser um objeto".into());
        };
        let Some(file) = self.file(id) else {
            return Ok(None);
        };
        let updated = {
            let _guard = crate::lock(&self.io);
            let Some(Value::Object(mut note)) = read_note(&file) else {
                return Ok(None);
            };
            for (key, mut value) in patch {
                // `const { id: _ignored, ...rest } = patch`: o id não muda.
                if key == "id" {
                    continue;
                }
                normalize_numbers(&mut value);
                note.insert(key, value);
            }
            write_note(&self.dir, &note)?;
            Value::Object(note)
        };
        self.notify("update", id);
        Ok(Some(updated))
    }

    /// Exclui a nota e o áudio dela (só dentro da pasta de áudio). Devolve se a nota existia.
    pub fn delete(&self, id: &str) -> bool {
        // O `_file` do JS lança para id inválido; aqui só não acontece nada.
        let Some(file) = self.file(id) else {
            return false;
        };
        let existed = {
            let _guard = crate::lock(&self.io);
            let note = read_note(&file);
            let _ = fs::remove_file(&file);
            if let Some(Value::Object(note)) = &note {
                if let Some(audio) = note.get("audioFile").and_then(Value::as_str) {
                    if let Some(dir) = &self.audio_dir {
                        delete_audio_inside(dir, Path::new(audio));
                    }
                }
            }
            note.is_some()
        };
        self.finish_delete(id, existed)
    }

    fn finish_delete(&self, id: &str, existed: bool) -> bool {
        self.notify("delete", id);
        existed
    }

    /// Conteúdo exportado em `txt`, `md` ou `srt` (qualquer outro formato cai em `txt`).
    pub fn export(&self, id: &str, format: &str) -> Result<Export, String> {
        let note = self.get(id).ok_or_else(|| "note not found".to_string())?;
        let title = note.get("title");
        let base = safe_name(title);
        if format == "md" {
            let mut content = format!("# {}\n\n", js_string(title));
            if is_truthy(note.get("summary")) {
                content.push_str(&format!("## Resumo\n\n{}\n\n", js_string(note.get("summary"))));
            }
            content.push_str(&js_text(note.get("text")));
            content.push('\n');
            return Ok(Export { filename: format!("{base}.md"), content });
        }
        if format == "srt" {
            let fallback_text = js_text(note.get("text"));
            let mut segments: Vec<(f64, f64, String)> = note
                .get("segments")
                .and_then(Value::as_array)
                .map(|segments| {
                    segments
                        .iter()
                        .filter_map(|segment| {
                            // `String(s.text || '').trim()` precisa sobrar algo.
                            let text = js_text(segment.get("text"));
                            let trimmed = js_trim(&text).to_string();
                            (!trimmed.is_empty()).then(|| {
                                (
                                    number_of(segment.get("t0")),
                                    number_of(segment.get("t1")),
                                    trimmed,
                                )
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            if segments.is_empty() {
                segments.push((0.0, number_of(note.get("durationMs")), fallback_text));
            }
            let content = segments
                .iter()
                .enumerate()
                .map(|(index, (t0, t1, text))| {
                    format!("{}\n{} --> {}\n{}\n", index + 1, srt_time(*t0), srt_time(*t1), text)
                })
                .collect::<Vec<_>>()
                .join("\n");
            return Ok(Export { filename: format!("{base}.srt"), content });
        }
        Ok(Export { filename: format!("{base}.txt"), content: js_text(note.get("text")) })
    }
}

/// Campos padrão, na mesma ordem do objeto literal do `create` do JS.
fn base_note(id: &str, created_at: i64) -> Map<String, Value> {
    let mut note = Map::new();
    note.insert("id".into(), Value::String(id.into()));
    note.insert("createdAt".into(), Value::from(created_at));
    note.insert("title".into(), Value::String(String::new()));
    note.insert("text".into(), Value::String(String::new()));
    note.insert("segments".into(), Value::Array(Vec::new()));
    note.insert("durationMs".into(), Value::from(0));
    note.insert("language".into(), Value::Null);
    note.insert("source".into(), Value::String("dictation".into()));
    note.insert("audioFile".into(), Value::Null);
    note.insert("summary".into(), Value::Null);
    note
}

/// Lê e normaliza uma nota. Arquivo ausente, JSON inválido ou número não finito viram `None`.
fn read_note(file: &Path) -> Option<Value> {
    let bytes = fs::read(file).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut value: Value = serde_json::from_str(&text).ok()?;
    normalize_numbers(&mut value);
    Some(value)
}

/// `JSON.stringify(note, null, 2)`.
///
/// Limitação conhecida: números de ponto flutuante extremos (muito grandes, muito pequenos ou
/// com muitos dígitos) saem formatados de outro jeito que no `JSON.stringify` do JS. Os campos
/// reais (`createdAt` inteiro, `durationMs`, tempos dos segmentos) não chegam lá, então a
/// diferença é irrelevante na prática.
fn write_note(dir: &Path, note: &Map<String, Value>) -> Result<(), String> {
    let id = note.get("id").and_then(Value::as_str).ok_or("nota sem id")?;
    if !valid_id(id) {
        return Err("invalid note id".into());
    }
    let text = serde_json::to_string_pretty(note).map_err(|error| error.to_string())?;
    write_atomic(&dir.join(format!("{id}.json")), text.as_bytes()).map_err(|error| error.to_string())
}

/// Título padrão: texto numa linha, no máximo 60 colunas, cortando na palavra.
pub fn default_title(text: &str) -> String {
    let normalized = collapse_whitespace(text);
    let trimmed = js_trim(&normalized);
    if trimmed.is_empty() {
        return UNTITLED.into();
    }
    if utf16_len(trimmed) <= TITLE_MAX {
        return trimmed.to_string();
    }
    let cut = utf16_slice(trimmed, 0, TITLE_MAX);
    let cut = strip_last_word(&cut);
    let base = if cut.is_empty() { utf16_slice(trimmed, 0, TITLE_MAX) } else { cut };
    format!("{base}…")
}

/// `hh:mm:ss,mmm`. Negativo vira zero; arredonda como o `Math.round` do JS (metade para cima).
pub fn srt_time(ms: f64) -> String {
    let rounded = if ms.is_nan() { 0.0 } else { (ms + 0.5).floor() };
    let total = if rounded > 0.0 { rounded as u64 } else { 0 };
    let pad = |value: u64, width: usize| format!("{value:0width$}");
    format!(
        "{}:{}:{},{}",
        pad(total / 3_600_000, 2),
        pad((total / 60_000) % 60, 2),
        pad((total / 1000) % 60, 2),
        pad(total % 1000, 3)
    )
}

/// Nome de arquivo sem os caracteres proibidos no Windows, cortado em 80 colunas.
pub fn safe_name(value: Option<&Value>) -> String {
    let text = if is_truthy(value) { js_string(value) } else { "nota".into() };
    let mut replaced = String::with_capacity(text.len());
    let mut in_forbidden = false;
    for character in text.chars() {
        if is_forbidden_in_name(character) {
            // `[...]+` vira um único espaço.
            if !in_forbidden {
                replaced.push(' ');
            }
            in_forbidden = true;
        } else {
            in_forbidden = false;
            replaced.push(character);
        }
    }
    let trimmed = js_trim(&replaced);
    let sliced = utf16_slice(trimmed, 0, NAME_MAX);
    if sliced.is_empty() {
        "nota".into()
    } else {
        sliced
    }
}

/// `^[\w-]+$` do JS: letras e números ASCII, `_` e `-`.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|character| character.is_ascii_alphanumeric() || character == '_' || character == '-')
}

/// Apaga o áudio quando ele existe de verdade e está dentro da pasta de áudio.
/// Resolve os dois caminhos antes: assim uma nota com `audioFile` fora da pasta não apaga nada.
fn delete_audio_inside(dir: &Path, file: &Path) {
    let Ok(base) = fs::canonicalize(dir) else {
        return;
    };
    let Ok(target) = fs::canonicalize(file) else {
        return;
    };
    let Ok(relative) = target.strip_prefix(&base) else {
        return;
    };
    // O próprio diretório nunca é um áudio.
    if relative.as_os_str().is_empty() {
        return;
    }
    let _ = fs::remove_file(target);
}

/// Id no formato do JS: `Date.now().toString(36)` + `-` + 6 caracteres base 36.
fn new_id() -> String {
    let mut state = random_seed();
    let suffix: String = (0..6)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
            ALPHABET[(state % 36) as usize] as char
        })
        .collect();
    format!("{}-{suffix}", base36(now_ms() as u64))
}

fn base36(mut value: u64) -> String {
    if value == 0 {
        return "0".into();
    }
    let mut digits = Vec::new();
    while value > 0 {
        digits.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(value % 36) as usize]);
        value /= 36;
    }
    digits.reverse();
    String::from_utf8(digits).expect("dígitos base 36 são ASCII")
}

static RANDOM_COUNTER: AtomicU64 = AtomicU64::new(0);

fn random_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let counter = RANDOM_COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    // O xorshift nunca pode cair em zero.
    (nanos ^ counter.rotate_left(17) ^ (pid << 32)) | 1
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// Teste de verdade do JS.
fn is_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// `String(valor)` do JS para os tipos que aparecem numa nota.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(value)) => value.to_string(),
        Some(Value::Number(value)) => number_to_js(value),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| if matches!(item, Value::Null) { String::new() } else { js_string(Some(item)) })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

fn number_to_js(number: &serde_json::Number) -> String {
    if let Some(integer) = number.as_i64() {
        return integer.to_string();
    }
    if let Some(integer) = number.as_u64() {
        return integer.to_string();
    }
    number.as_f64().map(|value| value.to_string()).unwrap_or_else(|| number.to_string())
}

/// `n || ''` do JS, como texto.
fn js_text(value: Option<&Value>) -> String {
    if is_truthy(value) {
        js_string(value)
    } else {
        String::new()
    }
}

/// `Number(valor) || 0` (aproximado: só números e strings numéricas contam).
fn number_of(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(number)) => number.as_f64().filter(|number| !number.is_nan()).unwrap_or(0.0),
        Some(Value::String(text)) => text.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Espaço do `\s` e do `trim` do JavaScript (inclui o BOM, que o `char::is_whitespace` do Rust não cobre).
fn is_js_space(character: char) -> bool {
    character.is_whitespace() || character == '\u{feff}'
}

fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for character in text.chars() {
        if is_js_space(character) {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            in_space = false;
            out.push(character);
        }
    }
    out
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// `s.slice(0, n)` contado em unidades UTF-16, como o `.length` do JS.
/// Um par substituto partido ao meio é descartado em vez de virar um caractere inválido.
fn utf16_slice(text: &str, start: usize, end: usize) -> String {
    let mut out = String::new();
    let mut unit = 0;
    for character in text.chars() {
        let width = character.len_utf16();
        if unit >= start && unit + width <= end {
            out.push(character);
        }
        unit += width;
        if unit >= end {
            break;
        }
    }
    out
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `cut.replace(/\s+\S*$/, '')`: remove a última palavra parcial (e o espaço antes dela).
fn strip_last_word(text: &str) -> String {
    let mut last_space_start = None;
    let mut in_space = false;
    for (index, character) in text.char_indices() {
        if is_js_space(character) {
            if !in_space {
                last_space_start = Some(index);
            }
            in_space = true;
        } else {
            in_space = false;
        }
    }
    match last_space_start {
        Some(index) => text[..index].to_string(),
        None => text.to_string(),
    }
}

fn is_forbidden_in_name(character: char) -> bool {
    matches!(character, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\r' | '\n' | '\t')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tempdir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn notes(dir: &Path) -> Notes {
        Notes::init(&dir.join("notes"), Some(&dir.join("audio")))
    }

    #[test]
    fn cria_com_os_campos_padrao_na_ordem_do_electron() {
        let dir = tempdir();
        let note = notes(dir.path()).create(json!({})).unwrap();
        let keys = note.as_object().unwrap().keys().map(String::as_str).collect::<Vec<_>>();
        assert_eq!(
            keys,
            ["id", "createdAt", "title", "text", "segments", "durationMs", "language", "source", "audioFile", "summary"]
        );
        assert_eq!(note["title"], UNTITLED);
        assert_eq!(note["text"], "");
        assert_eq!(note["segments"], json!([]));
        assert_eq!(note["language"], Value::Null);
        assert_eq!(note["source"], "dictation");
        assert!(valid_id(note["id"].as_str().unwrap()));
        // O id não pode repetir.
        let other = notes(dir.path()).create(json!({})).unwrap();
        assert_ne!(note["id"], other["id"]);
    }

    #[test]
    fn id_tem_o_formato_do_js() {
        for _ in 0..50 {
            let id = new_id();
            let (time, suffix) = id.split_once('-').unwrap();
            assert!(time.chars().all(|c| c.is_ascii_alphanumeric()));
            assert_eq!(suffix.len(), 6);
            assert!(suffix.chars().all(|c| c.is_ascii_alphanumeric()));
        }
    }

    #[test]
    fn partial_cobre_os_padroes_e_sortudo_mantem_o_lugar_da_chave() {
        let dir = tempdir();
        let note = notes(dir.path())
            .create(json!({
                "title": "Título", "text": "texto", "durationMs": 1500.0,
                "language": "pt", "source": "import", "obsidianPath": "Notas/x.md"
            }))
            .unwrap();
        assert_eq!(note["title"], "Título");
        assert_eq!(note["durationMs"], 1500);
        let keys = note.as_object().unwrap().keys().map(String::as_str).collect::<Vec<_>>();
        assert_eq!(
            keys,
            ["id", "createdAt", "title", "text", "segments", "durationMs", "language", "source", "audioFile", "summary", "obsidianPath"]
        );
    }

    #[test]
    fn arquivo_gravado_e_json_de_dois_espacos_sem_linha_final() {
        let dir = tempdir();
        let note = notes(dir.path()).create(json!({ "title": "Nota", "text": "ção \"aspas\"\nlinha" })).unwrap();
        let file = dir.path().join("notes").join(format!("{}.json", note["id"].as_str().unwrap()));
        let text = fs::read_to_string(file).unwrap();
        assert_eq!(text, serde_json::to_string_pretty(note.as_object().unwrap()).unwrap());
        assert!(text.starts_with("{\n  \"id\": "));
        assert!(text.contains("\n  \"segments\": [],"));
        assert!(text.ends_with('}'));
    }

    #[test]
    fn get_devolve_a_nota_e_none_para_id_ou_arquivo_invalido() {
        let dir = tempdir();
        let notes = notes(dir.path());
        let note = notes.create(json!({ "title": "A" })).unwrap();
        let id = note["id"].as_str().unwrap();
        assert_eq!(notes.get(id).unwrap(), note);
        assert_eq!(notes.get("nao-existe"), None);
        assert_eq!(notes.get("../fora"), None);
        fs::write(dir.path().join("notes").join("quebrada.json"), "{ quebrado").unwrap();
        assert_eq!(notes.get("quebrada"), None);
    }

    #[test]
    fn list_sem_segments_e_da_mais_recente_para_a_mais_antiga() {
        let dir = tempdir();
        let notes = notes(dir.path());
        let old = notes.create(json!({ "title": "antiga", "createdAt": 1000, "segments": [{ "t0": 0, "t1": 1, "text": "x" }] })).unwrap();
        let new = notes.create(json!({ "title": "nova", "createdAt": 3000, "segments": [{ "t0": 0, "t1": 1, "text": "y" }] })).unwrap();
        let middle = notes.create(json!({ "title": "meio", "createdAt": 2000 })).unwrap();
        let list = notes.list().unwrap();
        assert_eq!(list.iter().map(|n| n["title"].as_str().unwrap()).collect::<Vec<_>>(), ["nova", "meio", "antiga"]);
        assert!(list.iter().all(|note| note.get("segments").is_none()));
        assert_eq!(list[0]["id"], new["id"]);
        assert_eq!(list[2]["id"], old["id"]);
        assert_eq!(list[1]["id"], middle["id"]);
    }

    #[test]
    fn list_ignora_arquivos_que_nao_sao_nota() {
        let dir = tempdir();
        let notes = notes(dir.path());
        notes.create(json!({ "title": "válida" })).unwrap();
        let notes_dir = dir.path().join("notes");
        fs::write(notes_dir.join("corrompida.json"), "{ nao é json").unwrap();
        fs::write(notes_dir.join("lista.json"), "[1,2,3]").unwrap();
        fs::write(notes_dir.join("texto.json"), "\"texto\"").unwrap();
        fs::write(notes_dir.join("outro.txt"), "ignorar").unwrap();
        let list = notes.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["title"], "válida");
    }

    #[test]
    fn update_mescla_o_patch_e_ignora_o_id() {
        let dir = tempdir();
        let notes = notes(dir.path());
        let note = notes.create(json!({ "title": "Antes", "text": "a" })).unwrap();
        let id = note["id"].as_str().unwrap();
        let updated = notes
            .update(id, json!({ "id": "outro", "title": "Depois", "summary": "resumo", "obsidianPath": "x.md" }))
            .unwrap()
            .unwrap();
        assert_eq!(updated["id"], id);
        assert_eq!(updated["title"], "Depois");
        assert_eq!(updated["summary"], "resumo");
        assert_eq!(notes.get(id).unwrap(), updated);
        assert_eq!(notes.update(id, json!({ "text": "b" })).unwrap().unwrap()["title"], "Depois");
        assert_eq!(notes.update("nao-existe", json!({ "title": "x" })).unwrap(), None);
        assert!(notes.update(id, json!(["x"])).is_err());
    }

    #[test]
    fn delete_apaga_a_nota_e_o_audio_dentro_da_pasta() {
        let dir = tempdir();
        let audio_dir = dir.path().join("audio");
        fs::create_dir_all(&audio_dir).unwrap();
        let notes = notes(dir.path());
        let note = notes.create(json!({ "title": "com áudio" })).unwrap();
        let id = note["id"].as_str().unwrap();
        let audio = audio_dir.join(format!("{id}.wav"));
        fs::write(&audio, b"RIFF").unwrap();
        notes.update(id, json!({ "audioFile": audio.to_string_lossy() })).unwrap();
        assert!(notes.delete(id));
        assert!(!audio.exists());
        assert_eq!(notes.get(id), None);
        assert!(!notes.delete(id));
    }

    #[test]
    fn delete_nao_apaga_audio_fora_da_pasta() {
        let dir = tempdir();
        let notes = notes(dir.path());
        let outside = dir.path().join("fora.wav");
        fs::write(&outside, b"RIFF").unwrap();
        let note = notes.create(json!({ "title": "x", "audioFile": outside.to_string_lossy() })).unwrap();
        assert!(notes.delete(note["id"].as_str().unwrap()));
        assert!(outside.exists());
    }

    #[test]
    fn exporta_txt_como_o_electron() {
        let dir = tempdir();
        let notes = notes(dir.path());
        let note = notes.create(json!({ "title": "Minha: nota?", "text": "linha 1\nlinha 2" })).unwrap();
        let export = notes.export(note["id"].as_str().unwrap(), "txt").unwrap();
        // O `:` vira espaço e o espaço original continua: o regex do JS não junta os dois.
        assert_eq!(export.filename, "Minha  nota.txt");
        assert_eq!(export.content, "linha 1\nlinha 2");
        // Formato desconhecido cai em txt.
        let other = notes.export(note["id"].as_str().unwrap(), "pdf").unwrap();
        assert_eq!(other.filename, "Minha  nota.txt");
        assert!(notes.export("nao-existe", "txt").is_err());
    }

    #[test]
    fn exporta_md_com_resumo() {
        let dir = tempdir();
        let notes = notes(dir.path());
        let note = notes
            .create(json!({ "title": "Título", "text": "corpo", "summary": "resumo" }))
            .unwrap();
        let export = notes.export(note["id"].as_str().unwrap(), "md").unwrap();
        assert_eq!(export.filename, "Título.md");
        assert_eq!(export.content, "# Título\n\n## Resumo\n\nresumo\n\ncorpo\n");
        let note = notes.create(json!({ "title": "Sem resumo", "text": "corpo" })).unwrap();
        let export = notes.export(note["id"].as_str().unwrap(), "md").unwrap();
        assert_eq!(export.content, "# Sem resumo\n\ncorpo\n");
    }

    #[test]
    fn exporta_srt_com_segmentos() {
        let dir = tempdir();
        let notes = notes(dir.path());
        let note = notes
            .create(json!({
                "title": "SRT", "text": "texto completo", "durationMs": 9156,
                "segments": [
                    { "t0": 0, "t1": 4200, "text": " olá " },
                    { "t0": 4200, "t1": 9156, "text": "mundo" },
                    { "t0": 9156, "t1": 10000, "text": "   " }
                ]
            }))
            .unwrap();
        let export = notes.export(note["id"].as_str().unwrap(), "srt").unwrap();
        assert_eq!(export.filename, "SRT.srt");
        assert_eq!(
            export.content,
            "1\n00:00:00,000 --> 00:00:04,200\nolá\n\n2\n00:00:04,200 --> 00:00:09,156\nmundo\n"
        );
        // Sem segmentos: um único bloco com a duração e o texto da nota.
        let note = notes.create(json!({ "title": "Vazia", "text": "tudo", "durationMs": 2000 })).unwrap();
        let export = notes.export(note["id"].as_str().unwrap(), "srt").unwrap();
        assert_eq!(export.content, "1\n00:00:00,000 --> 00:00:02,000\ntudo\n");
    }

    #[test]
    fn default_title_corta_em_sessenta_colunas_na_palavra() {
        assert_eq!(default_title(""), UNTITLED);
        assert_eq!(default_title("   \n\t  "), UNTITLED);
        assert_eq!(default_title("  Olá   mundo  "), "Olá mundo");
        let short = "a".repeat(60);
        assert_eq!(default_title(&short), short);
        let long = format!("{} fim", "a".repeat(60));
        let title = default_title(&long);
        assert!(title.ends_with('…'));
        assert_eq!(title, format!("{}…", "a".repeat(60)));
        assert_eq!(default_title(&"palavra ".repeat(20)), format!("{}…", "palavra ".repeat(7).trim_end()));
        // Sem espaço no meio: corta no limite mesmo.
        assert_eq!(default_title(&"x".repeat(61)), format!("{}…", "x".repeat(60)));
        // Acentos não incham a contagem.
        assert_eq!(default_title(&"é".repeat(60)), "é".repeat(60));
    }

    #[test]
    fn srt_time_com_casos_de_borda() {
        assert_eq!(srt_time(0.0), "00:00:00,000");
        assert_eq!(srt_time(-10.0), "00:00:00,000");
        assert_eq!(srt_time(1.4), "00:00:00,001");
        assert_eq!(srt_time(1.5), "00:00:00,002");
        assert_eq!(srt_time(999.5), "00:00:01,000");
        assert_eq!(srt_time(1000.0), "00:00:01,000");
        assert_eq!(srt_time(59_999.4), "00:00:59,999");
        // 59,9999 s arredonda para 60 s, como o Math.round do JS.
        assert_eq!(srt_time(59_999.9), "00:01:00,000");
        assert_eq!(srt_time(60_000.0), "00:01:00,000");
        assert_eq!(srt_time(3_599_999.0), "00:59:59,999");
        assert_eq!(srt_time(3_600_000.0), "01:00:00,000");
        assert_eq!(srt_time(36_000_000.0), "10:00:00,000");
        assert_eq!(srt_time(360_000_000.0), "100:00:00,000");
        assert_eq!(srt_time(f64::NAN), "00:00:00,000");
    }

    #[test]
    fn safe_name_limpa_os_caracteres_proibidos() {
        assert_eq!(safe_name(Some(&json!("a\\b/c:d*e?f\"g<h>i|j\r\n\tk"))), "a b c d e f g h i j k");
        assert_eq!(safe_name(Some(&json!("   "))), "nota");
        assert_eq!(safe_name(None), "nota");
        assert_eq!(safe_name(Some(&json!(null))), "nota");
        assert_eq!(safe_name(Some(&json!("x".repeat(81)))), "x".repeat(80));
        assert_eq!(safe_name(Some(&json!("Nota: título"))), "Nota  título");
    }

    #[test]
    fn avisa_cada_mudanca() {
        let dir = tempdir();
        let changed = Arc::new(Mutex::new(Vec::new()));
        let listener = changed.clone();
        let notes = notes(dir.path()).with_listener(Arc::new(move |kind, id| {
            listener.lock().unwrap().push((kind.to_string(), id.to_string()));
        }));
        let note = notes.create(json!({ "title": "x" })).unwrap();
        let id = note["id"].as_str().unwrap();
        notes.update(id, json!({ "text": "y" })).unwrap();
        notes.delete(id);
        assert_eq!(
            *changed.lock().unwrap(),
            [("create".to_string(), id.to_string()), ("update".to_string(), id.to_string()), ("delete".to_string(), id.to_string())]
        );
    }
}
