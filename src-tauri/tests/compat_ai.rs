// Paridade com o Electron para o que dá para comparar sem rede: a extração de JSON de
// `ai.js` e o Markdown, a varredura, os nomes e a gravação de `obsidian.js`, rodados no Node
// e no Rust com as mesmas entradas. O Node é opcional, a não ser que `CI` ou
// `SPEAKTOALL_REQUIRE_NODE` estejam definidos (aí a ausência falha).

use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{json, Value};
use speaktoall_lib::{
    ai::extract_json,
    integrations::obsidian::{build_markdown, frontmatter_tags, open_uri, safe_folder, scan_vault, write_note},
};

fn node_required() -> bool {
    std::env::var_os("CI").is_some() || std::env::var_os("SPEAKTOALL_REQUIRE_NODE").is_some()
}

fn repo(path: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(path).to_string_lossy().replace('\\', "/")
}

/// Roda um script no Node com `ai.js` e `obsidian.js` e devolve o JSON impresso.
fn node(script: &str, args: &[&str]) -> Option<Value> {
    let prelude = format!("const ai = require('{}'); const obsidian = require('{}');\n", repo("test/reference/ai.js"), repo("test/reference/integrations/obsidian.js"));
    let output = match Command::new("node").arg("-e").arg(prelude + script).args(args).stdin(Stdio::null()).output() {
        Ok(output) => output,
        Err(error) if node_required() => panic!("o Node é obrigatório (CI/SPEAKTOALL_REQUIRE_NODE), mas não rodou: {error}"),
        Err(_) => return None,
    };
    assert!(output.status.success(), "o script falhou no Node: {}", String::from_utf8_lossy(&output.stderr));
    Some(serde_json::from_slice(&output.stdout).expect("o Node devolveu JSON"))
}

#[test]
fn extract_json_igual_ao_do_electron() {
    let inputs = [
        "```json\n{\"a\":\"}\"}\n```",
        "{nota} {\"a\":1}",
        "nada aqui",
        "",
        "{quebrado",
        "texto {\"a\": {\"b\": [1, 2, {\"c\": \"}\"}]}} sobra",
        "{\"a\":\"\\\"}\"} {\"b\":2}",
        "[1,2] {\"ok\":true}",
        "{} {\"x\":1}",
        "{\"título\": \"ção 😀\", \"n\": -3}",
        "{a} {b} {\"c\": null}",
        "{\"a\": 1,}",
        "{\"a\": 1} {\"a\": 2}",
        "{ \"s\": \"linha\\nnova\\u00e9\" }",
    ];
    let Some(expected) = node("const inputs = JSON.parse(process.argv[1]); console.log(JSON.stringify(inputs.map((s) => ai.extractJson(s))));", &[&json!(inputs).to_string()]) else {
        return;
    };
    let ours: Vec<Value> = inputs.iter().map(|input| extract_json(input).unwrap_or(Value::Null)).collect();
    assert_eq!(Value::Array(ours), expected);
}

fn markdown_cases() -> Vec<(Value, Value)> {
    vec![
        (json!({ "title": "Título", "tags": ["#Cliente", "Cliente", "a  b", " ", "##x"], "body": "  corpo  " }), json!({ "createdAt": 1_700_000_000_123i64, "source": "dictation", "durationMs": 8500, "language": "pt", "summary": "• a\n• b" })),
        (json!({ "title": "T\n# x\t y", "body": "b" }), json!({ "createdAt": 1i64, "source": "a\nevil: 1", "language": "p\"t" })),
        (json!({ "title": "Sem nada" }), json!({ "createdAt": 951_782_400_000i64 })),
        (json!({ "title": "Só tags", "tags": ["x"], "body": "" }), json!({ "createdAt": 1_000_000_000_000i64, "durationMs": 1499 })),
        (json!({ "title": "Duração arredonda", "body": "b" }), json!({ "createdAt": 5i64, "durationMs": 1500, "summary": "linha única" })),
        (json!({ "title": "Aspas \"e\" barras \\", "tags": ["çã o"], "body": "x\r\ny" }), json!({ "createdAt": 253_402_300_799_000i64, "source": "meeting" })),
    ]
}

#[test]
fn build_markdown_igual_ao_do_electron() {
    let cases = markdown_cases();
    let script = "const cases = JSON.parse(process.argv[1]); console.log(JSON.stringify(cases.map(([d, n]) => obsidian.buildMarkdown(d, n))));";
    let Some(expected) = node(script, &[&json!(cases).to_string()]) else {
        return;
    };
    let ours: Vec<Value> = cases.iter().map(|(data, note)| Value::String(build_markdown(data, note))).collect();
    assert_eq!(Value::Array(ours), expected);
}

#[test]
fn nomes_pastas_e_tags_iguais_aos_do_electron() {
    let folders = ["../../x/./y", "\\Trabalho\\..\\Reuniões", "/a//b/", "  ", "a:b/c*d", "x/" , "con/aux", "Pasta com espaço/ Sub "];
    let heads = [
        "---\ntags: [a, \"b\", '#c']\n---\ncorpo",
        "---\r\ntag: um, dois\r\n---\r\n",
        "---\nTAGS:\n  - um\n  - \"dois\"\n---\n",
        "---\ntags:\n---\n",
        "sem frontmatter",
        "---\noutra: x\n---",
        "---\ntags: sozinha\nx: y\n---",
    ];
    let script = "const [folders, heads] = JSON.parse(process.argv[1]); console.log(JSON.stringify({ folders: folders.map(obsidian.safeFolder), tags: heads.map(obsidian.frontmatterTags), uri: obsidian.openUri('C:\\\\v\\\\Meu Vault', 'Pasta/Nota ç#1.md') }));";
    let Some(expected) = node(script, &[&json!([folders, heads]).to_string()]) else {
        return;
    };
    // `con/aux` só é limpo no Rust (nomes reservados do Windows): é a diferença intencional.
    let ours: Vec<Value> = folders.iter().map(|folder| json!(safe_folder(folder))).collect();
    let mut expected_folders = expected["folders"].as_array().unwrap().clone();
    expected_folders[6] = json!("_con/_aux");
    assert_eq!(Value::Array(ours), Value::Array(expected_folders));
    // Diferença intencional: o Windows descarta pontos finais, então `...` não vira nome de pasta.
    assert_eq!(safe_folder("..."), "Nota");
    let tags: Vec<Value> = heads.iter().map(|head| json!(frontmatter_tags(head))).collect();
    assert_eq!(Value::Array(tags), expected["tags"]);
    assert_eq!(json!(open_uri(Path::new("C:\\v\\Meu Vault"), "Pasta/Nota ç#1.md")), expected["uri"]);
}

/// Cria o mesmo vault de teste numa pasta.
fn seed_vault(vault: &Path) {
    fs::create_dir_all(vault.join("A/B/C/D")).unwrap();
    fs::create_dir_all(vault.join("Zeta")).unwrap();
    fs::create_dir_all(vault.join("beta")).unwrap();
    fs::create_dir_all(vault.join(".obsidian")).unwrap();
    fs::create_dir_all(vault.join("node_modules/Y")).unwrap();
    fs::write(vault.join("A/nota.md"), "---\ntags: [x, y]\n---\n").unwrap();
    fs::write(vault.join("A/B/outra.md"), "---\ntags: [x]\n---\n").unwrap();
    fs::write(vault.join("A/B/C/terceira.md"), "---\ntags: [x, z]\n---\n").unwrap();
    fs::write(vault.join("A/B/C/D/funda.md"), "---\ntags: [w]\n---\n").unwrap();
    fs::write(vault.join("Zeta/z.md"), "---\ntags:\n  - z\n  - q\n---\n").unwrap();
    fs::write(vault.join("beta/b.md"), "---\ntags: q\n---\n").unwrap();
}

#[test]
fn scan_vault_igual_ao_do_electron() {
    let dir = tempfile::tempdir().unwrap();
    seed_vault(dir.path());
    let script = "console.log(JSON.stringify(obsidian.scanVault(process.argv[1])));";
    let Some(expected) = node(script, &[&dir.path().to_string_lossy()]) else {
        return;
    };
    let ours = scan_vault(dir.path()).unwrap();
    assert_eq!(ours["folders"], expected["folders"]);
    // Empates de contagem mantêm a ordem de varredura, que depende do sistema de arquivos:
    // compara as tags de cada contagem como conjuntos.
    let sorted = |value: &Value| -> Vec<String> {
        let mut tags: Vec<String> = value["tags"].as_array().unwrap().iter().map(|tag| tag.as_str().unwrap().to_string()).collect();
        tags.sort();
        tags
    };
    assert_eq!(sorted(&ours), sorted(&expected));
    assert_eq!(ours["tags"][0], expected["tags"][0]);
}

#[test]
fn write_note_grava_o_mesmo_arquivo_que_o_electron() {
    let theirs = tempfile::tempdir().unwrap();
    let ours = tempfile::tempdir().unwrap();
    let note = json!({ "createdAt": 1_700_000_000_000i64, "source": "import", "durationMs": 3000, "language": "pt", "summary": "• x" });
    let writes = [
        json!({ "title": "Reunião: vendas/2026?", "folder": "Trabalho/../Clientes", "tags": ["a", "b c"], "body": "corpo" }),
        json!({ "title": "Reunião: vendas/2026?", "folder": "Trabalho/../Clientes", "tags": ["a"], "body": "outro" }),
        json!({ "title": "", "folder": "", "tags": [], "body": "sem título" }),
        json!({ "title": "x".repeat(150), "folder": "../../fora", "body": "longo" }),
    ];
    let script = "const [dir, writes, note] = JSON.parse(process.argv[1]); console.log(JSON.stringify(writes.map((w) => obsidian.writeNote(dir, w, note))));";
    let args = json!([theirs.path().to_string_lossy(), writes, note]).to_string();
    let Some(expected) = node(script, &[&args]) else {
        return;
    };
    let paths: Vec<Value> = writes.iter().map(|data| json!(write_note(ours.path(), data, &note).unwrap())).collect();
    assert_eq!(Value::Array(paths), expected);
    for path in expected.as_array().unwrap() {
        let relative = path.as_str().unwrap();
        assert_eq!(fs::read_to_string(ours.path().join(relative)).unwrap(), fs::read_to_string(theirs.path().join(relative)).unwrap(), "{relative}");
    }
}
