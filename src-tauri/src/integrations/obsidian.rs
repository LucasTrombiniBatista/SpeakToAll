// Integração com o Obsidian: um vault é só uma pasta de arquivos `.md`, então basta ler e gravar
// no disco. Porte de `test/reference/integrations/obsidian.js`.
//
// Regras de segurança mantidas (e testadas): o caminho nunca sai da pasta escolhida, um arquivo
// existente nunca é sobrescrito e nomes proibidos no Windows (inclusive CON, PRN, AUX…) são
// limpos. A diferença intencional em relação ao JS é essa última: o Electron escreveria em um
// nome de dispositivo reservado; aqui ele vira `_CON`, por exemplo. Também por segurança, nomes
// que terminam em ponto ou espaço (o Windows os descarta em silêncio) perdem esse final: `...`
// vira `Nota`, e não uma pasta que o Windows resolveria para outro lugar.

use std::{
    fs::{self, OpenOptions},
    io,
    path::{Component, Path, PathBuf},
};

use serde_json::Value;

use crate::js;

const MAX_DEPTH: usize = 3;
const MAX_FILES_SCANNED: usize = 2000;
const HEAD_BYTES: usize = 4096;
const IGNORED: &[&str] = &[".obsidian", ".trash", ".git", "node_modules"];

/// Pasta existe e é um diretório (`isFolder` do JS).
pub fn is_folder(dir: &Path) -> bool {
    fs::metadata(dir).map(|metadata| metadata.is_dir()).unwrap_or(false)
}

/// Tem uma subpasta `.obsidian/` (só informativo: habilita o link `obsidian://`).
pub fn is_vault(dir: &Path) -> bool {
    is_folder(&dir.join(".obsidian"))
}

/// Nome de arquivo/pasta limpo. Mesmo regex do JS, mais os nomes reservados do Windows.
pub fn safe_name(value: &str) -> String {
    let mut replaced = String::with_capacity(value.len());
    let mut in_forbidden = false;
    for character in value.chars() {
        if is_forbidden_in_name(character) {
            // `[\\/:*?"<>|#^[\]\r\n\t]+` vira um único espaço.
            if !in_forbidden {
                replaced.push(' ');
            }
            in_forbidden = true;
        } else {
            in_forbidden = false;
            replaced.push(character);
        }
    }
    let collapsed = js::collapse_whitespace(&replaced);
    let trimmed = js::trim(&collapsed).trim_end_matches(['.', ' ']);
    let sliced = js::utf16_slice(trimmed, 0, 100);
    // O corte em 100 pode deixar um espaço ou ponto no fim: o Windows os descartaria.
    let sliced = sliced.trim_end_matches(['.', ' ']).to_string();
    let name = if sliced.is_empty() { "Nota".to_string() } else { sliced };
    if is_reserved_windows_name(&name) {
        format!("_{name}")
    } else {
        name
    }
}

fn is_forbidden_in_name(character: char) -> bool {
    matches!(
        character,
        '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '#' | '^' | '[' | ']' | '\r' | '\n' | '\t'
    )
}

/// `CON`, `PRN`, `AUX`, `NUL`, `COM1`…`COM9` e `LPT1`…`LPT9`, com ou sem extensão.
fn is_reserved_windows_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(['.', ' ']).to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = stem.as_bytes();
    bytes.len() == 4
        && matches!(&stem[..3], "COM" | "LPT")
        && bytes[3].is_ascii_digit()
        && bytes[3] != b'0'
}

/// Caminho relativo seguro: sem `..`, sem raiz absoluta, cada parte limpa (`safeFolder` do JS).
pub fn safe_folder(folder: &str) -> String {
    folder
        .replace('\\', "/")
        .split('/')
        .map(js::trim)
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .map(safe_name)
        .collect::<Vec<_>>()
        .join("/")
}

fn read_head(file: &Path) -> String {
    use std::io::Read;
    let Ok(mut handle) = fs::File::open(file) else {
        return String::new();
    };
    let mut buffer = vec![0u8; HEAD_BYTES];
    let read = handle.read(&mut buffer).unwrap_or(0);
    buffer.truncate(read);
    String::from_utf8_lossy(&buffer).into_owned()
}

/// Tags do frontmatter YAML (lista inline `[a, b]`, lista em bloco `- a` ou string `a, b`).
pub fn frontmatter_tags(text: &str) -> Vec<String> {
    let body = if let Some(body) = text.strip_prefix("---\r\n") {
        body
    } else if let Some(body) = text.strip_prefix("---\n") {
        body
    } else {
        return Vec::new();
    };
    let Some(close) = body.find("\n---") else {
        return Vec::new();
    };
    let content = body[..close].strip_suffix('\r').unwrap_or(&body[..close]);
    let lines: Vec<&str> = content.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect();
    let mut out = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let Some(value) = tag_line_value(lines[index]) else {
            index += 1;
            continue;
        };
        let value = js::trim(value);
        if !value.is_empty() {
            let value = value.strip_prefix('[').unwrap_or(value);
            let value = value.strip_suffix(']').unwrap_or(value);
            out.extend(value.split(',').map(str::to_string));
        } else {
            let mut next = index + 1;
            while next < lines.len() {
                let Some(item) = strip_list_item(lines[next]) else {
                    break;
                };
                out.push(item.to_string());
                next += 1;
            }
            index = next.saturating_sub(1);
        }
        index += 1;
    }
    out.into_iter()
        .map(|tag| {
            let trimmed = js::trim(&tag);
            let trimmed = trimmed.strip_prefix(|character: char| character == '"' || character == '\'').unwrap_or(trimmed);
            let trimmed = trimmed.strip_suffix(|character: char| character == '"' || character == '\'').unwrap_or(trimmed);
            trimmed.strip_prefix('#').unwrap_or(trimmed).to_string()
        })
        .filter(|tag| !tag.is_empty())
        .collect()
}

/// `^tags?\s*:\s*(.*)$` (sem diferenciar maiúsculas); devolve a parte depois dos dois-pontos.
fn tag_line_value(line: &str) -> Option<&str> {
    if line.len() < 3 || !line.is_char_boundary(3) || !line[..3].eq_ignore_ascii_case("tag") {
        return None;
    }
    let rest = &line[3..];
    let rest = match rest.chars().next() {
        Some(character) if character == 's' || character == 'S' => &rest[character.len_utf8()..],
        _ => rest,
    };
    let rest = rest.trim_start_matches(js::is_space);
    rest.strip_prefix(':')
}

/// `^\s*-\s+(.*)$`.
fn strip_list_item(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(js::is_space);
    let rest = rest.strip_prefix('-')?;
    if !rest.starts_with(js::is_space) {
        return None;
    }
    let rest = rest.trim_start_matches(js::is_space);
    Some(rest)
}

/// Pastas (até 3 níveis) e tags já usadas, para a IA reaproveitar.
pub fn scan_vault(vault: &Path) -> Result<Value, String> {
    if vault.as_os_str().is_empty() || !is_folder(vault) {
        return Err("Pasta de destino não configurada ou inexistente".into());
    }
    let mut folders: Vec<String> = Vec::new();
    let mut tags: Vec<(String, usize)> = Vec::new();
    let mut files = 0usize;

    fn walk(dir: &Path, rel: &str, depth: usize, folders: &mut Vec<String>, tags: &mut Vec<(String, usize)>, files: &mut usize) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || IGNORED.contains(&name.as_str()) {
                continue;
            }
            let path = entry.path();
            let relative = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                if depth < MAX_DEPTH {
                    folders.push(relative.clone());
                    walk(&path, &relative, depth + 1, folders, tags, files);
                }
            } else if file_type.is_file() && name.ends_with(".md") && *files < MAX_FILES_SCANNED {
                *files += 1;
                for tag in frontmatter_tags(&read_head(&path)) {
                    if let Some(found) = tags.iter_mut().find(|(known, _)| known == &tag) {
                        found.1 += 1;
                    } else {
                        tags.push((tag, 1));
                    }
                }
            }
        }
    }

    walk(vault, "", 0, &mut folders, &mut tags, &mut files);

    folders.sort_by(|a, b| locale_compare(a, b));
    // `sort((a, b) => b[1] - a[1])`, estável em caso de empate.
    tags.sort_by_key(|tag| std::cmp::Reverse(tag.1));
    Ok(serde_json::json!({
        "folders": folders,
        "tags": tags.into_iter().map(|(tag, _)| tag).collect::<Vec<_>>(),
    }))
}

/// `localeCompare` aproximado: aqui não há ICU no binário; para nomes reais a ordem
/// alfabética sem diferenciar maiúsculas é a mesma, e acentos podem divergir do Node.
fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
}

/// `yyyy-mm-ddThh:mm:ss.sssZ`, como `Date#toISOString`. Sem dependência de data: aritmética
/// de dias desde 1970 (algoritmo civil de Howard Hinnant).
pub fn iso_timestamp(ms: f64) -> String {
    // `TimeClip` do JS: trunca e limita a ±8,64e15 ms (fora disso o Date é inválido).
    let clamped = if ms.is_nan() {
        0.0
    } else {
        ms.trunc().clamp(-8_640_000_000_000_000.0, 8_640_000_000_000_000.0)
    };
    let total = clamped as i64;
    let days = total.div_euclid(86_400_000);
    let millis = total.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let hour = millis / 3_600_000;
    let minute = (millis / 60_000) % 60;
    let second = (millis / 1000) % 60;
    let milli = millis % 1000;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{milli:03}Z")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn number_of(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64().filter(|number| !number.is_nan()),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// `new Date(note.createdAt || Date.now())`: zero/ausente vira agora.
fn created_ms(note: &Value) -> f64 {
    match note.get("createdAt") {
        Some(value) if js::is_truthy(Some(value)) => number_of(Some(value)).unwrap_or_else(now_ms),
        _ => now_ms(),
    }
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as f64)
        .unwrap_or(0.0)
}

/// `JSON.stringify` de string, usado no frontmatter (`yamlStr`).
fn yaml_string(value: &Value) -> String {
    js::json_string(&js::string(Some(value)))
}

/// `buildMarkdown({title, tags, body}, note)`.
pub fn build_markdown(data: &Value, note: &Value) -> String {
    let title = js::string(data.get("title"));
    let tags: Vec<String> = data
        .get("tags")
        .and_then(Value::as_array)
        .map(|tags| {
            let mut out: Vec<String> = Vec::new();
            for tag in tags {
                let text = js::string(Some(tag));
                let normalized = js::trim(&text).trim_start_matches('#');
                let normalized = js::collapse_whitespace(normalized).replace(' ', "-");
                if !normalized.is_empty() && !out.contains(&normalized) {
                    out.push(normalized);
                }
            }
            out
        })
        .unwrap_or_default();
    // `body = ''` do JS: só o `undefined` cai no padrão (um `null` viraria "null").
    let body = data.get("body").map(|body| js::string(Some(body))).unwrap_or_default();

    let mut frontmatter = vec!["---".to_string()];
    if !tags.is_empty() {
        frontmatter.push("tags:".into());
        for tag in &tags {
            frontmatter.push(format!("  - {}", js::json_string(tag)));
        }
    }
    frontmatter.push(format!("created: {}", iso_timestamp(created_ms(note))));
    frontmatter.push("source: speaktoall".into());
    if js::is_truthy(note.get("source")) {
        frontmatter.push(format!("origin: {}", yaml_string(note.get("source").unwrap())));
    }
    if js::is_truthy(note.get("durationMs")) {
        let seconds = number_of(note.get("durationMs")).unwrap_or(0.0) / 1000.0;
        frontmatter.push(format!("duration: {}", js_round(seconds)));
    }
    if js::is_truthy(note.get("language")) {
        frontmatter.push(format!("language: {}", yaml_string(note.get("language").unwrap())));
    }
    frontmatter.push("---".into());
    frontmatter.push(String::new());

    let collapsed = js::collapse_whitespace(&title);
    let heading = js::trim(&collapsed);
    let mut markdown = format!("{}# {heading}\n\n", frontmatter.join("\n"));
    if js::is_truthy(note.get("summary")) {
        let summary = js::string(note.get("summary"));
        let quoted = summary.split('\n').map(|line| format!("> {line}")).collect::<Vec<_>>().join("\n");
        markdown.push_str(&format!("> [!summary] Resumo\n{quoted}\n\n"));
    }
    markdown.push_str(&format!("{}\n", js::trim(&body)));
    markdown
}

/// `Math.round` do JS (metade para cima; para números negativos, `-0.5` arredonda para `-0`).
fn js_round(value: f64) -> f64 {
    if value.is_nan() || value.is_infinite() {
        return value;
    }
    (value + 0.5).floor()
}

/// Grava `<vault>/<folder>/<title>.md` sem nunca sobrescrever (acrescenta " 2", " 3"…).
/// Devolve o caminho relativo ao vault, com barras normais.
pub fn write_note(vault: &Path, data: &Value, note: &Value) -> Result<String, String> {
    if vault.as_os_str().is_empty() || !is_folder(vault) {
        return Err("Pasta de destino não configurada ou inexistente".into());
    }
    let folder = js::text(data.get("folder"));
    let rel_dir = safe_folder(&folder);
    let dir = if rel_dir.is_empty() { vault.to_path_buf() } else { vault.join(rel_dir.replace('/', std::path::MAIN_SEPARATOR_STR)) };

    // Antes de criar qualquer coisa: o destino tem de estar dentro do vault.
    if !inside(vault, &dir) {
        return Err("Pasta fora do vault".into());
    }
    // Link/junction dentro do vault que aponta para fora: confere o ancestral existente mais
    // fundo (com caminho canônico) ANTES de criar pastas, senão elas nasceriam fora do vault.
    let root = fs::canonicalize(vault).map_err(|error| error.to_string())?;
    let existing = dir.ancestors().find(|ancestor| ancestor.exists()).unwrap_or(vault);
    let existing = fs::canonicalize(existing).map_err(|error| error.to_string())?;
    if existing != root && !existing.starts_with(&root) {
        return Err("Pasta fora do vault".into());
    }
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    // Depois de criar, confere de novo com caminhos canônicos (pega link/junction que escapa).
    let canonical = fs::canonicalize(&dir).map_err(|error| error.to_string())?;
    if canonical != root && !canonical.starts_with(&root) {
        return Err("Pasta fora do vault".into());
    }

    let title = match data.get("title") {
        Some(value) if js::is_truthy(Some(value)) => js::string(Some(value)),
        _ => String::new(),
    };
    let base = safe_name(&title);
    let content = build_markdown(
        &serde_json::json!({
            // `title || base`: sem título, o H1 usa o nome do arquivo.
            "title": if title.is_empty() { base.clone() } else { title },
            "tags": data.get("tags").cloned().unwrap_or(Value::Array(Vec::new())),
            "body": js::text(data.get("body")),
        }),
        note,
    );
    let mut index = 1u32;
    let (mut handle, name) = loop {
        let name = if index == 1 { format!("{base}.md") } else { format!("{base} {index}.md") };
        let file = dir.join(&name);
        match OpenOptions::new().write(true).create_new(true).open(&file) {
            Ok(handle) => break (handle, name),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => index += 1,
            Err(error) => return Err(error.to_string()),
        }
    };
    if let Err(error) = std::io::Write::write_all(&mut handle, content.as_bytes()) {
        drop(handle);
        let _ = fs::remove_file(dir.join(&name));
        return Err(error.to_string());
    }
    drop(handle);

    Ok(if rel_dir.is_empty() { name } else { format!("{rel_dir}/{name}") })
}

/// Normalização lexical (sem acessar o disco): absoluto e sem `.`/`..`.
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.is_relative() {
        if let Ok(current) = std::env::current_dir() {
            return normalize_lexical(&current.join(out));
        }
    }
    out
}

fn inside(root: &Path, target: &Path) -> bool {
    let root = normalize_lexical(root);
    let target = normalize_lexical(target);
    target == root || target.starts_with(&root)
}

/// `obsidian://open?vault=<pasta>&file=<caminho sem .md>`.
pub fn open_uri(vault: &Path, rel_path: &str) -> String {
    let name = vault.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let file = rel_path.strip_suffix(".md").unwrap_or(rel_path);
    format!("obsidian://open?vault={}&file={}", encode_uri_component(&name), encode_uri_component(file))
}

/// `encodeURIComponent` do JS.
fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let character = *byte as char;
        if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')') {
            out.push(character);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tempdir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn pastas_e_vault() {
        let dir = tempdir();
        assert!(is_folder(dir.path()));
        assert!(!is_folder(&dir.path().join("nao-existe")));
        assert!(!is_vault(dir.path()));
        fs::create_dir(dir.path().join(".obsidian")).unwrap();
        assert!(is_vault(dir.path()));
    }

    #[test]
    fn nomes_seguros() {
        assert_eq!(safe_name("a\\b/c:d*e?f\"g<h>i|j#k^l[m]n\r\n\t"), "a b c d e f g h i j k l m n");
        assert_eq!(safe_name("   "), "Nota");
        assert_eq!(safe_name(""), "Nota");
        assert_eq!(safe_name(&"x".repeat(101)), "x".repeat(100));
        // Nomes reservados do Windows não viram dispositivos.
        assert_eq!(safe_name("CON"), "_CON");
        assert_eq!(safe_name("con.txt"), "_con.txt");
        assert_eq!(safe_name("COM1"), "_COM1");
        assert_eq!(safe_name("LPT9.log"), "_LPT9.log");
        assert_eq!(safe_name("COM0"), "COM0");
    }

    #[test]
    fn pastas_relativas_seguras() {
        assert_eq!(safe_folder("../../x/./y"), "x/y");
        assert_eq!(safe_folder("\\Trabalho\\..\\Reuniões"), "Trabalho/Reuniões");
        assert_eq!(safe_folder("/a//b/"), "a/b");
        assert_eq!(safe_folder("..."), "Nota");
    }

    #[test]
    fn tags_do_frontmatter() {
        assert_eq!(
            frontmatter_tags("---\ntags: [a, \"b\", '#c']\n---\ncorpo"),
            ["a", "b", "c"]
        );
        assert_eq!(
            frontmatter_tags("---\r\ntag: um,\r\n---\r\n"),
            ["um"]
        );
        assert_eq!(
            frontmatter_tags("---\nTAGS:\n  - um\n  - \"dois\"\n---\n"),
            ["um", "dois"]
        );
        assert_eq!(frontmatter_tags("sem frontmatter"), Vec::<String>::new());
        assert_eq!(frontmatter_tags("---\noutra: x\n---"), Vec::<String>::new());
    }

    #[test]
    fn data_iso_como_o_js() {
        assert_eq!(iso_timestamp(0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_timestamp(1_700_000_000_000.0), "2023-11-14T22:13:20.000Z");
        assert_eq!(iso_timestamp(951_782_400_000.0), "2000-02-29T00:00:00.000Z");
        assert_eq!(iso_timestamp(1_700_000_000_123.0), "2023-11-14T22:13:20.123Z");
    }

    #[test]
    fn markdown_tem_o_formato_documentado() {
        let note = json!({ "createdAt": 1_700_000_000_000i64, "source": "dictation", "durationMs": 8000, "language": "pt", "summary": "• a\n• b" });
        let md = build_markdown(&json!({ "title": "Título", "tags": ["#Cliente", "Cliente", "a b"], "body": "corpo" }), &note);
        assert!(md.starts_with("---\ntags:\n  - \"Cliente\"\n  - \"a-b\"\ncreated: 2023-11-14T22:13:20.000Z\nsource: speaktoall\norigin: \"dictation\"\nduration: 8\nlanguage: \"pt\"\n---\n# Título\n\n"));
        assert!(md.contains("> [!summary] Resumo\n> • a\n> • b\n\ncorpo\n"));
    }

    #[test]
    fn markdown_titulo_em_uma_linha_e_json_no_frontmatter() {
        let md = build_markdown(&json!({ "title": "T\n# x", "body": "b" }), &json!({ "createdAt": 1i64 }));
        assert!(md.contains("\n# T # x\n"));
        assert!(!md.contains("\n# x\n"));
        let md = build_markdown(&json!({ "title": "T" }), &json!({ "createdAt": 1i64, "source": "a\nevil: 1", "language": "pt" }));
        assert!(md.contains("origin: \"a\\nevil: 1\""));
        assert!(!md.contains("\nevil: 1"));
    }

    #[test]
    fn grava_sem_sobrescrever() {
        let dir = tempdir();
        let data = json!({ "title": "Nota", "folder": "Pasta", "tags": ["x"], "body": "corpo" });
        let note = json!({ "createdAt": 1i64 });
        assert_eq!(write_note(dir.path(), &data, &note).unwrap(), "Pasta/Nota.md");
        assert_eq!(write_note(dir.path(), &data, &note).unwrap(), "Pasta/Nota 2.md");
        assert_eq!(write_note(dir.path(), &data, &note).unwrap(), "Pasta/Nota 3.md");
        assert_eq!(fs::read_to_string(dir.path().join("Pasta/Nota.md")).unwrap().matches("# Nota").count(), 1);
    }

    #[test]
    fn nunca_grava_fora_do_vault() {
        let temp = tempdir();
        let vault = temp.path().join("vault");
        fs::create_dir(&vault).unwrap();
        let note = json!({ "createdAt": 1i64 });
        for folder in ["../../fora", "/fora", "..\\..\\fora", "C:\\fora"] {
            let rel = write_note(&vault, &json!({ "title": "x", "folder": folder, "body": "b" }), &note).unwrap();
            assert!(!rel.starts_with(".."), "pasta: {folder} → {rel}");
            assert!(!Path::new(&rel).is_absolute());
            assert!(vault.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR)).exists());
        }
        assert!(!temp.path().join("fora").exists());
    }

    #[test]
    fn corte_em_100_nao_deixa_espaco_no_fim() {
        let name = format!("{} resto", "a".repeat(99));
        assert_eq!(safe_name(&name), "a".repeat(99));
        assert_eq!(safe_name(&format!("{}.  x", ".".repeat(5) + &"b".repeat(94))), format!("{}{}", ".....", "b".repeat(94)));
    }

    /// Junction (`mklink /J`, sem admin) ou link simbólico dentro do vault apontando para fora.
    #[test]
    fn link_dentro_do_vault_nao_deixa_criar_pastas_fora() {
        let temp = tempdir();
        let vault = temp.path().join("vault");
        let outside = temp.path().join("fora");
        fs::create_dir(&vault).unwrap();
        fs::create_dir(&outside).unwrap();
        let link = vault.join("Link");
        #[cfg(windows)]
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false);
        #[cfg(not(windows))]
        let made = std::os::unix::fs::symlink(&outside, &link).is_ok();
        assert!(made, "não foi possível criar o link para o teste");
        let error = write_note(&vault, &json!({ "title": "x", "folder": "Link/Nova/Sub", "body": "b" }), &json!({})).unwrap_err();
        assert!(error.contains("fora do vault"), "{error}");
        assert!(fs::read_dir(&outside).unwrap().next().is_none(), "nada pode ser criado fora do vault");
    }

    #[test]
    fn nome_reservado_vira_arquivo_normal() {
        let dir = tempdir();
        let rel = write_note(dir.path(), &json!({ "title": "CON", "folder": "", "body": "x" }), &json!({ "createdAt": 1i64 })).unwrap();
        assert_eq!(rel, "_CON.md");
        assert!(dir.path().join("_CON.md").exists());
    }

    #[test]
    fn uri_do_obsidian() {
        let vault = Path::new("C:\\Users\\eu\\Meu Vault");
        assert_eq!(
            open_uri(vault, "Pasta/Nota legal.md"),
            "obsidian://open?vault=Meu%20Vault&file=Pasta%2FNota%20legal"
        );
        assert_eq!(open_uri(vault, "Nota.md"), "obsidian://open?vault=Meu%20Vault&file=Nota");
    }

    #[test]
    fn scan_limita_profundidade_e_conta_tags() {
        let dir = tempdir();
        let vault = dir.path();
        fs::create_dir_all(vault.join("A/B/C/D")).unwrap();
        fs::create_dir_all(vault.join(".oculta/X")).unwrap();
        fs::create_dir_all(vault.join("node_modules/Y")).unwrap();
        fs::write(vault.join("A/nota.md"), "---\ntags: [x, y]\n---\n").unwrap();
        fs::write(vault.join("A/B/outra.md"), "---\ntags: [x]\n---\n").unwrap();
        fs::write(vault.join("A/B/C/terceira.md"), "---\ntags: [x, z]\n---\n").unwrap();
        fs::write(vault.join("A/B/C/D/funda.md"), "---\ntags: [x, w]\n---\n").unwrap();
        fs::write(vault.join("texto.txt"), "ignorar").unwrap();
        fs::write(vault.join("A/sem.md"), "sem frontmatter").unwrap();

        let scan = scan_vault(vault).unwrap();
        let folders: Vec<&str> = scan["folders"].as_array().unwrap().iter().map(|f| f.as_str().unwrap()).collect();
        // Até 3 níveis: A, A/B, A/B/C; A/B/C/D não entra.
        assert_eq!(folders, ["A", "A/B", "A/B/C"]);
        let tags: Vec<&str> = scan["tags"].as_array().unwrap().iter().map(|t| t.as_str().unwrap()).collect();
        assert_eq!(tags.first(), Some(&"x"));
        for tag in ["y", "z"] {
            assert!(tags.contains(&tag), "tag {tag} faltando em {tags:?}");
        }
        // "funda" está no quarto nível e não é lida.
        assert!(!tags.contains(&"w"));
    }
}
