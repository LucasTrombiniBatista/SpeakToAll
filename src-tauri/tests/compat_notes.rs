// Paridade real com o Electron: as mesmas notas passam pelo `notes.js` (no Node) e pelo
// `notes.rs`, e exportação, listagem e texto gravado têm de ser iguais. O Node é opcional; sem
// ele estes testes ficam sem efeito, a não ser que `CI` ou `SPEAKTOALL_REQUIRE_NODE` estejam
// definidos (aí a ausência falha).

use std::{collections::BTreeMap, fs, path::Path, process::{Command, Stdio}};

use serde_json::{json, Value};
use speaktoall_lib::notes::{default_title, srt_time, Notes};

/// Roda o `notes.js` numa pasta e devolve o resultado em JSON.
fn electron(dir: &Path) -> Option<Value> {
    let script = r#"
const fs = require('fs');
const path = require('path');
const notes = require(process.argv[1]);
const dir = process.argv[2];
const notesDir = path.join(dir, 'notes');
const audioDir = path.join(dir, 'audio');
notes.init(notesDir, audioDir);

let clock = 1700000000000;
const realNow = Date.now;
const realRandom = Math.random;
Date.now = () => (clock += 1000);
Math.random = () => 0.123456789;

const a = notes.create({
  text: '  Olá   mundo!  ', durationMs: 1234.5, language: 'pt', source: 'dictation',
  segments: [{ t0: 0, t1: 1000, text: ' Olá mundo! ' }],
});
const b = notes.create({
  title: 'Reunião: vendas/2026? *"x"*', text: 'linha 1\nlinha 2\tfim', durationMs: 2000,
  language: 'pt', source: 'meeting', audioFile: path.join(audioDir, 'nao-existe.wav'),
  segments: [{ t0: 0, t1: 2000, text: ' linha 1 ' }], summary: null,
});
const c = notes.create({ title: '', text: '', source: 'import' });

Date.now = realNow;
Math.random = realRandom;

const snapshot = () => {
  const out = {};
  for (const f of fs.readdirSync(notesDir)) if (f.endsWith('.json')) out[f] = fs.readFileSync(path.join(notesDir, f), 'utf8');
  return out;
};

const initial = snapshot();
const exported = {};
for (const n of [a, b, c]) for (const fmt of ['txt', 'md', 'srt']) exported[n.id + '/' + fmt] = notes.export(n.id, fmt);
const list = notes.list();

notes.update(b.id, { title: 'Novo título', summary: 'Resumo\ncom duas linhas' });
const afterUpdate = snapshot();
const afterUpdateExport = notes.export(b.id, 'md');

const srtCases = [0, 1.4, 1.5, 59999.4, 59999.9, 60000, 3599999, 3600000, 360000000, -10, null];
const srt = srtCases.map((ms) => notes.srtTime(ms));
const texts = ['', '   \n\t ', '  Olá   mundo  ', 'a'.repeat(60), 'a'.repeat(60) + ' fim', 'palavra '.repeat(20), 'x'.repeat(61), 'é'.repeat(60)];
const titles = texts.map((text) => notes.create({ text }).title);

console.log(JSON.stringify({ ids: { a: a.id, b: b.id, c: c.id }, initial, exported, list, afterUpdate, afterUpdateExport, srt, titles }));
"#;
    let notes_js = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test/reference/notes.js").to_string_lossy().replace('\\', "/");
    let output = match Command::new("node").arg("-e").arg(script).arg(notes_js).arg(dir).stdin(Stdio::null()).output() {
        Ok(output) => output,
        Err(error) if node_required() => {
            panic!("o Node é obrigatório para os testes de paridade (CI/SPEAKTOALL_REQUIRE_NODE), mas não rodou: {error}")
        }
        Err(_) => return None,
    };
    assert!(output.status.success(), "o notes.js falhou no Node: {}", String::from_utf8_lossy(&output.stderr));
    Some(serde_json::from_slice(&output.stdout).expect("o notes.js devolveu JSON"))
}

fn node_required() -> bool {
    std::env::var_os("CI").is_some() || std::env::var_os("SPEAKTOALL_REQUIRE_NODE").is_some()
}

/// `JSON.stringify(JSON.parse(texto), null, 2)` rodado no Node.
fn stringify(text: &str) -> Option<String> {
    let script = "let s = ''; process.stdin.on('data', (d) => (s += d)).on('end', () => console.log(JSON.stringify(JSON.parse(s), null, 2)));";
    use std::io::Write;
    let mut child = match Command::new("node").arg("-e").arg(script).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(child) => child,
        Err(error) if node_required() => panic!("o Node é obrigatório para os testes de paridade, mas não rodou: {error}"),
        Err(_) => return None,
    };
    child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "node falhou: {}", String::from_utf8_lossy(&output.stderr));
    Some(String::from_utf8(output.stdout).unwrap().trim_end().to_string())
}

fn keys(value: &Value) -> Vec<&str> {
    value.as_object().expect("nota é objeto").keys().map(String::as_str).collect()
}

#[test]
fn paridade_com_o_notes_js() {
    let temp = tempfile::tempdir().unwrap();
    let Some(electron) = electron(&temp.path().join("electron")) else {
        eprintln!("aviso: Node não encontrado; paridade com notes.js não conferida");
        return;
    };

    // Mesmo conjunto inicial de arquivos, agora no lado Rust.
    let rust_dir = temp.path().join("rust");
    let notes_dir = rust_dir.join("notes");
    fs::create_dir_all(&notes_dir).unwrap();
    let initial = electron["initial"].as_object().unwrap();
    for (name, text) in initial {
        fs::write(notes_dir.join(name), text.as_str().unwrap()).unwrap();
    }
    let notes = Notes::init(&notes_dir, Some(&rust_dir.join("audio")));

    // Listagem: mesmas notas, mesma ordem, sem `segments`.
    assert_eq!(Value::Array(notes.list().unwrap()), electron["list"]);

    // Exportação nos três formatos: conteúdo e nome do arquivo idênticos.
    let ids = electron["ids"].as_object().unwrap();
    let exported = electron["exported"].as_object().unwrap();
    for note in ["a", "b", "c"] {
        let id = ids[note].as_str().unwrap();
        for format in ["txt", "md", "srt"] {
            let key = format!("{id}/{format}");
            let expected = exported.get(&key).unwrap();
            let actual = notes.export(id, format).unwrap();
            assert_eq!(actual.filename, expected["filename"].as_str().unwrap(), "nome do export {note}/{format}");
            assert_eq!(actual.content, expected["content"].as_str().unwrap(), "conteúdo do export {note}/{format}");
        }
    }

    // Update: o texto final do arquivo é o mesmo do Electron (bytes e ordem das chaves).
    let id = ids["b"].as_str().unwrap();
    notes.update(id, json!({ "title": "Novo título", "summary": "Resumo\ncom duas linhas" })).unwrap();
    let after_update = electron["afterUpdate"].as_object().unwrap();
    for (name, text) in after_update {
        let rust = fs::read_to_string(notes_dir.join(name)).unwrap();
        assert_eq!(&rust, text.as_str().unwrap(), "arquivo depois do update: {name}");
    }
    let export = notes.export(id, "md").unwrap();
    assert_eq!(export.filename, electron["afterUpdateExport"]["filename"].as_str().unwrap());
    assert_eq!(export.content, electron["afterUpdateExport"]["content"].as_str().unwrap());

    // `srtTime` e `defaultTitle` campo a campo.
    let srt_cases = [0.0, 1.4, 1.5, 59_999.4, 59_999.9, 60_000.0, 3_599_999.0, 3_600_000.0, 360_000_000.0, -10.0, f64::NAN];
    let srt: Vec<String> = electron["srt"].as_array().unwrap().iter().map(|value| value.as_str().unwrap().to_string()).collect();
    assert_eq!(srt_cases.iter().map(|ms| srt_time(*ms)).collect::<Vec<_>>(), srt);

    let texts = ["", "   \n\t ", "  Olá   mundo  ", &"a".repeat(60), &format!("{} fim", "a".repeat(60)), &"palavra ".repeat(20), &"x".repeat(61), &"é".repeat(60)];
    let titles: Vec<String> = electron["titles"].as_array().unwrap().iter().map(|value| value.as_str().unwrap().to_string()).collect();
    assert_eq!(texts.iter().map(|text| default_title(text)).collect::<Vec<_>>(), titles);

    // Uma nota criada pelo Rust é lida e regravada pelo `JSON.stringify` do Node sem mudar um byte,
    // e as chaves saem na mesma ordem da nota criada pelo Electron.
    let created = notes
        .create(json!({
            "title": "Reunião: vendas/2026? *\"x\"*", "text": "linha 1\nlinha 2\tfim", "durationMs": 2000.0,
            "language": "pt", "source": "meeting", "audioFile": "C:\\audio\\nao-existe.wav",
            "segments": [{ "t0": 0, "t1": 2000, "text": " linha 1 " }], "summary": null
        }))
        .unwrap();
    let id = created["id"].as_str().unwrap();
    let rust_text = fs::read_to_string(notes_dir.join(format!("{id}.json"))).unwrap();
    if let Some(electron_text) = stringify(&rust_text) {
        assert_eq!(rust_text, electron_text, "o JSON gravado pelo Rust não é o do JSON.stringify");
    }
    let created_value: Value = serde_json::from_str(&rust_text).unwrap();
    let expected_keys = ["id", "createdAt", "title", "text", "segments", "durationMs", "language", "source", "audioFile", "summary"];
    assert_eq!(keys(&created_value), expected_keys);
}

/// Sanidade básica do formato, mesmo sem Node.
#[test]
fn nota_gravada_tem_o_formato_documentado() {
    let dir = tempfile::tempdir().unwrap();
    let notes = Notes::init(&dir.path().join("notes"), None);
    let note = notes.create(json!({ "text": "olá" })).unwrap();
    let id = note["id"].as_str().unwrap();
    let text = fs::read_to_string(dir.path().join("notes").join(format!("{id}.json"))).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    let object = value.as_object().unwrap();
    let keys: Vec<&str> = object.keys().map(String::as_str).collect();
    assert_eq!(keys, ["id", "createdAt", "title", "text", "segments", "durationMs", "language", "source", "audioFile", "summary"]);
    assert_eq!(object["id"], id);
    assert!(text.starts_with("{\n  \"id\": "));
    assert!(text.ends_with('}'));
    let _: BTreeMap<String, Value> = serde_json::from_str(&text).unwrap();
}
