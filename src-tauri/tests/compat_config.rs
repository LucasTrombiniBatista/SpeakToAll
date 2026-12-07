// Paridade real com o Electron: o mesmo arquivo inicial passa pelo `config.js` (rodado no Node)
// e pelo `config.rs`, e tudo o que sai tem de ser igual — as configurações em memória e o texto
// final do settings.json. O Node é opcional; sem ele estes testes ficam sem efeito, a não ser
// que `CI` ou `SPEAKTOALL_REQUIRE_NODE` estejam definidos (aí a ausência falha).

use std::{fs, path::Path, process::{Command, Stdio}};

use serde_json::{Value, json};
use speaktoall_lib::config::{Config, SETTINGS_FILE};

const OLD_CATALOG_URL: &str = "https://raw.githubusercontent.com/speaktoall/plugins/main/plugins.json";

/// Roda o `config.js` do Electron sobre uma pasta: inicializa, aplica o patch opcional e
/// devolve as configurações em memória e o texto final do arquivo (`None` se não houver arquivo).
fn electron(dir: &Path, patch: Option<&str>) -> Option<(Value, Option<String>)> {
    let script = r"
const fs = require('fs');
const config = require(process.argv[1]);
let settings = config.init(process.argv[2]);
if (process.argv[3]) settings = config.set(JSON.parse(process.argv[3]));
const file = process.argv[2] + '/settings.json';
console.log(JSON.stringify({ settings, text: fs.existsSync(file) ? fs.readFileSync(file, 'utf8') : null }));
";
    let config_js = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test/reference/config.js").to_string_lossy().replace('\\', "/");
    let mut command = Command::new("node");
    command.arg("-e").arg(script).arg(config_js).arg(dir).stdin(Stdio::null());
    if let Some(patch) = patch {
        command.arg(patch);
    }
    let output = match command.output() {
        Ok(output) => output,
        Err(error) if node_required() => {
            panic!("o Node é obrigatório para os testes de paridade (CI/SPEAKTOALL_REQUIRE_NODE), mas não rodou: {error}")
        }
        Err(_) => return None,
    };
    assert!(output.status.success(), "o config.js falhou no Node: {}", String::from_utf8_lossy(&output.stderr));
    let output: Value = serde_json::from_slice(&output.stdout).unwrap();
    Some((output["settings"].clone(), output["text"].as_str().map(str::to_string)))
}

/// O Node é obrigatório nos testes de paridade quando o CI ou o ambiente pedem.
fn node_required() -> bool {
    std::env::var_os("CI").is_some() || std::env::var_os("SPEAKTOALL_REQUIRE_NODE").is_some()
}

/// O mesmo, com o `config.rs`.
fn rust(dir: &Path, patch: Option<Value>) -> (Value, Option<String>) {
    let mut config = Config::init(dir);
    if let Some(patch) = patch {
        config.set(patch).expect("o patch é válido");
    }
    let text = fs::read_to_string(dir.join(SETTINGS_FILE)).ok();
    (config.get(), text)
}

/// Coloca o mesmo arquivo inicial (ou nenhum) em duas pastas e exige que as duas implementações
/// produzam exatamente o mesmo resultado.
fn compare(saved: Option<&str>, patch: Option<Value>) {
    let temp = tempfile::tempdir().unwrap();
    let (electron_dir, rust_dir) = (temp.path().join("electron"), temp.path().join("rust"));
    for dir in [&electron_dir, &rust_dir] {
        fs::create_dir_all(dir).unwrap();
        if let Some(saved) = saved {
            fs::write(dir.join(SETTINGS_FILE), saved).unwrap();
        }
    }
    let patch_text = patch.as_ref().map(Value::to_string);
    let Some((electron_settings, electron_text)) = electron(&electron_dir, patch_text.as_deref()) else {
        eprintln!("aviso: Node não encontrado; paridade com config.js não conferida");
        return;
    };
    let (rust_settings, rust_text) = rust(&rust_dir, patch);
    assert_eq!(rust_settings, electron_settings, "configurações em memória diferentes do Electron; arquivo inicial: {saved:?}");
    assert_eq!(rust_text, electron_text, "texto do settings.json diferente do Electron; arquivo inicial: {saved:?}");
}

#[test]
fn sem_arquivo_salvo() {
    compare(None, None);
    // Primeira gravação: o arquivo inteiro sai com o mesmo texto.
    compare(None, Some(json!({ "theme": "dark", "hotkey": "Ctrl+Shift+F9" })));
}

#[test]
fn arquivo_salvo_e_mesclado() {
    let saved = r#"{"theme":"dark","hotkeyKeys":[29,67],"chaveDesconhecida":{"a":[1,2]},"enabledPlugins":["x"],"aiApiKey":"ção \"aspas\" \\ fim"}"#;
    compare(Some(saved), None);
    compare(Some(saved), Some(json!({ "theme": "system", "enabledPlugins": ["x", "y"] })));
}

#[test]
fn arquivo_corrompido_ou_vazio() {
    for corrupt in ["{ quebrado", "", "[]", "null", "5"] {
        compare(Some(corrupt), None);
        // Depois de uma gravação o arquivo volta a ser o mesmo nos dois apps.
        compare(Some(corrupt), Some(json!({ "onboarded": true })));
    }
}

#[test]
fn migracao_do_inicio_automatico() {
    // Quem tinha o app antes da 0.1.9 ganha o início automático ligado.
    compare(Some(r#"{"startWithWindows":false}"#), None);
    // Quem desligou depois da migração continua desligado.
    compare(Some(r#"{"startWithWindows":false,"autostartMigrated":true}"#), None);
    compare(Some(r#"{"startWithWindows":true}"#), None);
}

#[test]
fn migracao_do_atalho_do_formato_antigo() {
    for saved in [
        r#"{"hotkeyCode":67,"hotkeyModifiers":{"ctrl":true,"shift":true,"meta":false}}"#,
        r#"{"hotkeyCode":3613,"hotkeyModifiers":{"ctrl":true}}"#,
        r#"{"hotkeyCode":56,"hotkeyModifiers":{}}"#,
        r#"{"hotkeyCode":67}"#,
        r#"{"hotkeyCode":67.0,"hotkeyModifiers":{"alt":true}}"#,
        r#"{"hotkeyCode":"67"}"#,
        r#"{"hotkeyKeys":[29,56],"hotkeyCode":67,"hotkeyModifiers":{"ctrl":true}}"#,
        r#"{"hotkeyKeys":"F9","hotkeyCode":67,"hotkeyModifiers":{"shift":true}}"#,
    ] {
        // A migração do atalho só vai para o arquivo na próxima gravação: confere também com uma.
        compare(Some(saved), None);
        compare(Some(saved), Some(json!({ "sounds": false })));
    }
}

#[test]
fn migracao_da_url_do_catalogo() {
    let old = format!(r#"{{"pluginCatalogUrl":"{OLD_CATALOG_URL}"}}"#);
    compare(Some(&old), None);
    compare(Some(r#"{"pluginCatalogUrl":"https://exemplo.com/outro.json"}"#), None);
}

#[test]
fn todas_as_migracoes_de_uma_vez() {
    let saved = format!(
        r#"{{"startWithWindows":false,"hotkeyCode":3613,"hotkeyModifiers":{{"ctrl":true}},"pluginCatalogUrl":"{OLD_CATALOG_URL}","theme":"dark"}}"#
    );
    compare(Some(&saved), None);
    compare(Some(&saved), Some(json!({ "autostartMigrated": true })));
}

#[test]
fn valores_repetidos_nao_contam_como_mudanca() {
    // Nada aqui muda em relação ao que já está salvo: os dois apps regravam o mesmo arquivo.
    let saved = r#"{"theme":"dark","hotkeyKeys":[29,67],"autostartMigrated":true,"startWithWindows":false}"#;
    compare(Some(saved), Some(json!({ "theme": "dark", "hotkeyKeys": [29, 67] })));
}
