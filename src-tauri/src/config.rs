// Configurações persistidas em settings.json, dentro da pasta de dados.
//
// Porte de `test/reference/config.js`: mesmos padrões, mesmas migrações e o mesmo texto no disco,
// porque o app Electron continua lendo e gravando esse arquivo durante a transição.
//
// Diferenças conhecidas e aceitas em relação ao JS:
// - A lista de chaves que mudaram compara os valores por chave, sem levar em conta a ordem
//   das chaves internas de um objeto. O JS usa `JSON.stringify`, que é sensível a essa ordem:
//   um patch que só reordene `hotkeyModifiers` pode sair como mudança lá e não sair aqui.
//   O conteúdo gravado é o mesmo; só o evento `settings:changed` diverge nesse caso raro.
// - Alguns detalhes de bytes do `JSON.stringify` do Node não têm equivalente exato no Rust
//   (por exemplo, números muito grandes ou fora do intervalo de `i64` e escapes Unicode
//   exóticos). Os testes de paridade com o Node cobrem os casos reais do app; qualquer
//   divergência fora deles é considerada aceitável nesta fase.

use std::{fs, io::Write, path::{Path, PathBuf}};

use serde_json::{Map, Number, Value};
use tempfile::NamedTempFile;

/// Nome do arquivo dentro da pasta de dados.
pub const SETTINGS_FILE: &str = "settings.json";

// A organização do catálogo antigo nunca existiu; settings.json guarda a URL, então é preciso migrar.
const OLD_CATALOG_URL: &str = "https://raw.githubusercontent.com/speaktoall/plugins/main/plugins.json";
const CATALOG_URL: &str = "https://raw.githubusercontent.com/LucasTrombiniBatista/SpeakToAll/main/plugins.json";

/// Valores padrão: linha por linha, os mesmos de `DEFAULTS` em `test/reference/config.js`.
/// A ordem é a mesma, porque ela é a ordem das chaves no arquivo gravado.
///
/// - `windowMode`: `windowed` | `maximized` | `fullscreen`
/// - `hotkeyKeys`: 1 a 3 keycodes do uIOhook (F9)
/// - `hotkeyCode` e `hotkeyModifiers`: formato antigo, só lidos na migração
/// - `threads`: 0 = automático (núcleos físicos, ver `engine.threadsFor`)
const DEFAULTS_JSON: &str = r#"{
  "uiLanguage": "pt-BR", "hotkey": "F9", "hotkeyMode": "hold", "tapToLock": true,
  "language": "pt", "model": "small", "micDevice": "default",
  "initialPrompt": "Olá, tudo bem? Vamos começar.", "injectMode": "paste",
  "sounds": true, "saveDictationNotes": true, "saveAudio": false,
  "aiBaseUrl": "http://localhost:11434/v1", "aiModel": "llama3.1", "aiApiKey": "",
  "obsidianVault": "", "obsidianFolder": "SpeakToAll", "obsidianCategories": "", "obsidianAutoDetect": true,
  "startWithWindows": true, "closeToTray": true, "autoCheckUpdates": true, "theme": "system", "onboarded": false,
  "windowMode": "windowed",
  "hotkeyKeys": [67],
  "hotkeyCode": 67,
  "hotkeyModifiers": { "ctrl": false, "alt": false, "shift": false, "meta": false },
  "threads": 0,
  "transcriptionQuality": "fast",
  "chineseVariant": "traditional",
  "enabledPlugins": [], "restrictedMode": false,
  "pluginCatalogUrl": "https://raw.githubusercontent.com/LucasTrombiniBatista/SpeakToAll/main/plugins.json"
}"#;

/// Chaves de `DEFAULTS_JSON`, na ordem (usada nos testes para conferir padrões e ordem).
#[cfg(test)]
const DEFAULT_KEYS: &[&str] = &[
    "uiLanguage", "hotkey", "hotkeyMode", "tapToLock",
    "language", "model", "micDevice",
    "initialPrompt", "injectMode",
    "sounds", "saveDictationNotes", "saveAudio",
    "aiBaseUrl", "aiModel", "aiApiKey",
    "obsidianVault", "obsidianFolder", "obsidianCategories", "obsidianAutoDetect",
    "startWithWindows", "closeToTray", "autoCheckUpdates", "theme", "onboarded",
    "windowMode",
    "hotkeyKeys",
    "hotkeyCode",
    "hotkeyModifiers",
    "threads",
    "transcriptionQuality",
    "chineseVariant",
    "enabledPlugins", "restrictedMode",
    "pluginCatalogUrl",
];

/// Cópia dos valores padrão, na ordem de `DEFAULTS_JSON`.
pub fn defaults() -> Map<String, Value> {
    serde_json::from_str(DEFAULTS_JSON).expect("DEFAULTS_JSON é JSON válido")
}

/// Configurações em memória e o arquivo onde são gravadas.
pub struct Config {
    file: PathBuf,
    settings: Map<String, Value>,
}

impl Config {
    /// Lê `settings.json` da pasta, mescla com os padrões e aplica as migrações.
    /// Arquivo ausente ou corrompido cai nos padrões, como no JS.
    pub fn init(dir: &Path) -> Config {
        let _ = fs::create_dir_all(dir);
        let file = dir.join(SETTINGS_FILE);
        let saved = read_saved(&file);
        // `{ ...DEFAULTS, ...saved }`: o valor salvo cobre o padrão e a chave continua no mesmo lugar.
        let mut settings = defaults();
        settings.extend(saved.iter().map(|(key, value)| (key.clone(), value.clone())));
        migrate_autostart(&mut settings, &saved, &file);
        migrate_hotkey(&mut settings, &saved);
        migrate_catalog_url(&mut settings);
        Config { file, settings }
    }

    /// Cópia completa das configurações.
    pub fn get(&self) -> Value {
        Value::Object(self.settings.clone())
    }

    /// Aplica um patch, grava o arquivo e devolve as chaves que mudaram de fato.
    /// A comparação é por valor JSON: repetir o valor que já está salvo não conta como mudança.
    /// Se a gravação falhar, devolve `Err` e o chamador não deve emitir `settings:changed`.
    pub fn set(&mut self, patch: Value) -> Result<Vec<String>, String> {
        let Value::Object(mut patch) = patch else {
            return Err("o patch de configurações precisa ser um objeto".into());
        };
        patch.values_mut().for_each(normalize_numbers);
        let changed: Vec<String> = patch
            .iter()
            .filter(|(key, value)| self.settings.get(key.as_str()) != Some(*value))
            .map(|(key, _)| key.to_string())
            .collect();
        // Monta o mapa novo numa cópia e só troca a memória depois que o arquivo foi gravado.
        // Se a gravação falhar, memória e disco continuam iguais ao que eram.
        let mut next = self.settings.clone();
        next.extend(patch);
        write_atomic(&self.file, to_pretty(&next)?.as_bytes()).map_err(|error| error.to_string())?;
        self.settings = next;
        Ok(changed)
    }

    /// Valor de uma chave no teste de verdade do JS (`if (config.get().closeToTray)`).
    pub fn is_truthy(&self, key: &str) -> bool {
        is_truthy(self.settings.get(key))
    }

    /// Valor de uma chave como texto; qualquer outro tipo conta como vazio.
    pub fn text(&self, key: &str) -> &str {
        self.settings.get(key).and_then(Value::as_str).unwrap_or("")
    }
}

/// Lê o arquivo salvo. Ausente, vazio ou corrompido conta como "nada salvo",
/// que é o que o `catch` em volta do `JSON.parse` faz no JS.
fn read_saved(file: &Path) -> Map<String, Value> {
    let Ok(bytes) = fs::read(file) else {
        return Map::new();
    };
    // Bytes que não são UTF-8 viram U+FFFD, como o Node faz ao ler o arquivo como utf8.
    let text = String::from_utf8_lossy(&bytes);
    match serde_json::from_str::<Value>(&text) {
        // Um arquivo que não é um objeto (número, lista…) não tem chaves a mesclar.
        Ok(Value::Object(mut map)) => {
            map.values_mut().for_each(normalize_numbers);
            map
        }
        _ => Map::new(),
    }
}

/// Teste de verdade do JS (`if (valor)`): só `false`, `0`, `""` e `null` são falsos.
fn is_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// O JS só tem números de ponto flutuante: lê `4.0` como 4 e grava `4`.
/// Normaliza o JSON recebido para o Rust tratar o arquivo do mesmo jeito.
/// Também é usado pelas notas, que têm o mesmo problema de paridade.
pub(crate) fn normalize_numbers(value: &mut Value) {
    match value {
        Value::Number(number) => {
            let integral = number.as_f64().filter(|float| float.fract() == 0.0 && float.abs() < 9_223_372_036_854_775_808.0);
            if let Some(float) = integral {
                *value = Value::Number(Number::from(float as i64));
            }
        }
        Value::Array(items) => items.iter_mut().for_each(normalize_numbers),
        Value::Object(map) => map.values_mut().for_each(normalize_numbers),
        _ => {}
    }
}

/// Até a 0.1.8 o padrão era desligado e ficava gravado no settings.json; liga uma vez para quem
/// já tinha o app. Quem desligar depois disso continua desligado.
fn migrate_autostart(settings: &mut Map<String, Value>, saved: &Map<String, Value>, file: &Path) {
    if is_truthy(settings.get("autostartMigrated")) {
        return;
    }
    settings.insert("startWithWindows".into(), Value::Bool(true));
    settings.insert("autostartMigrated".into(), Value::Bool(true));
    // Só grava quando já havia algo salvo; se a gravação falhar, segue sem interromper a abertura.
    if !saved.is_empty() {
        let _ = to_pretty(settings).and_then(|text| write_atomic(file, text.as_bytes()).map_err(|error| error.to_string()));
    }
}

/// Formato antigo (uma tecla + modificadores) → lista de teclas.
fn migrate_hotkey(settings: &mut Map<String, Value>, saved: &Map<String, Value>) {
    let code = saved.get("hotkeyCode");
    if saved.get("hotkeyKeys").is_some_and(Value::is_array) || !code.is_some_and(is_js_integer) {
        return;
    }
    // Modificador que a própria tecla já é (ex.: o atalho é só o Ctrl): não entra duas vezes.
    let own = match code.and_then(Value::as_i64) {
        Some(29 | 3613) => "ctrl",
        Some(56 | 3640) => "alt",
        Some(42 | 54) => "shift",
        Some(3675 | 3676) => "meta",
        _ => "",
    };
    let modifiers = saved.get("hotkeyModifiers");
    let held = |flag: &str| is_truthy(modifiers.and_then(|value| value.get(flag)));
    let mut keys: Vec<Value> = [("ctrl", 29), ("alt", 56), ("shift", 42), ("meta", 3675)]
        .into_iter()
        .filter(|(flag, _)| held(flag) && *flag != own)
        .map(|(_, code)| Value::from(code))
        .collect();
    keys.push(code.cloned().expect("checado acima"));
    settings.insert("hotkeyKeys".into(), Value::Array(keys));
}

/// `Number.isInteger` do JS: serve inteiro ou flutuante sem parte fracionária (`4.0` é inteiro).
fn is_js_integer(value: &Value) -> bool {
    value.as_f64().is_some_and(|number| number.fract() == 0.0)
}

fn migrate_catalog_url(settings: &mut Map<String, Value>) {
    if settings.get("pluginCatalogUrl").and_then(Value::as_str) == Some(OLD_CATALOG_URL) {
        settings.insert("pluginCatalogUrl".into(), Value::String(CATALOG_URL.into()));
    }
}

/// `JSON.stringify(settings, null, 2)`: duas casas de indentação e sem linha no final.
fn to_pretty(settings: &Map<String, Value>) -> Result<String, String> {
    serde_json::to_string_pretty(settings).map_err(|error| error.to_string())
}

/// Gravação atômica: escreve num arquivo temporário na mesma pasta e só então renomeia por cima
/// do destino. Se o processo cair no meio, o arquivo anterior continua intacto.
pub(crate) fn write_atomic(target: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = target.parent().unwrap_or(Path::new("."));
    let mut tmp = NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    // Ao falhar, o temporário é apagado ao sair daqui e o destino fica como estava.
    tmp.persist(target).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Pasta temporária com o `settings.json` pedido e a configuração já inicializada.
    fn init_on(saved: Option<&str>) -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        if let Some(text) = saved {
            fs::write(dir.path().join(SETTINGS_FILE), text).unwrap();
        }
        let config = Config::init(dir.path());
        (dir, config)
    }

    fn read_file(dir: &Path) -> String {
        fs::read_to_string(dir.join(SETTINGS_FILE)).unwrap()
    }

    fn file_names(dir: &Path) -> Vec<std::ffi::OsString> {
        let mut names = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name()).collect::<Vec<_>>();
        names.sort();
        names
    }

    #[test]
    fn sem_arquivo_usa_os_padroes_e_nao_grava() {
        let (dir, config) = init_on(None);
        let settings = config.get();
        // A migração do início automático acrescenta `autostartMigrated` ao fim, como no JS.
        let mut expected = DEFAULT_KEYS.to_vec();
        expected.push("autostartMigrated");
        assert_eq!(settings.as_object().unwrap().keys().map(String::as_str).collect::<Vec<_>>(), expected);
        assert_eq!(settings["hotkeyKeys"], json!([67]));
        assert_eq!(settings["hotkeyCode"], 67);
        assert_eq!(settings["hotkeyModifiers"], json!({ "ctrl": false, "alt": false, "shift": false, "meta": false }));
        assert_eq!(settings["initialPrompt"], "Olá, tudo bem? Vamos começar.");
        assert_eq!(settings["theme"], "system");
        assert_eq!(settings["windowMode"], "windowed");
        assert_eq!(settings["threads"], 0);
        assert_eq!(settings["onboarded"], false);
        assert_eq!(settings["startWithWindows"], true);
        // Quem nunca teve o app já nasce com o início automático marcado como migrado.
        assert_eq!(settings["autostartMigrated"], true);
        // Na primeira execução nada é gravado: o arquivo só aparece no primeiro `set`.
        assert!(!dir.path().join(SETTINGS_FILE).exists());
    }

    #[test]
    fn mescla_o_salvo_sobre_os_padroes_e_preserva_chave_desconhecida() {
        let (dir, mut config) = init_on(Some(r#"{"theme":"dark","hotkeyKeys":[29,67],"chaveDesconhecida":{"a":[1,2]}}"#));
        let settings = config.get();
        assert_eq!(settings["theme"], "dark");
        assert_eq!(settings["hotkeyKeys"], json!([29, 67]));
        assert_eq!(settings["model"], "small");
        assert_eq!(settings["chaveDesconhecida"], json!({ "a": [1, 2] }));
        // O valor salvo cobre o padrão sem mover a chave; as novas vão para o fim.
        let keys = settings.as_object().unwrap().keys().map(String::as_str).collect::<Vec<_>>();
        assert_eq!(&keys[..DEFAULT_KEYS.len()], DEFAULT_KEYS);
        assert_eq!(keys[DEFAULT_KEYS.len()..], ["chaveDesconhecida", "autostartMigrated"]);

        // Havia algo salvo, então a migração do início automático já regravou o arquivo.
        let saved: Value = serde_json::from_str(&read_file(dir.path())).unwrap();
        assert_eq!(saved["autostartMigrated"], true);
        assert_eq!(saved["startWithWindows"], true);
        assert_eq!(saved["chaveDesconhecida"], json!({ "a": [1, 2] }));

        // E a chave desconhecida continua no arquivo depois de um `set`.
        config.set(json!({ "theme": "light" })).unwrap();
        let saved: Value = serde_json::from_str(&read_file(dir.path())).unwrap();
        assert_eq!(saved["chaveDesconhecida"], json!({ "a": [1, 2] }));
    }

    #[test]
    fn arquivo_corrompido_caem_nos_padroes() {
        for corrupt in ["{ quebrado", "", "\u{feff}{\"theme\":\"dark\"}", "[]", "\"texto\"", "null", "5"] {
            let (dir, config) = init_on(Some(corrupt));
            let settings = config.get();
            assert_eq!(settings["theme"], "system", "conteúdo: {corrupt:?}");
            assert_eq!(settings["hotkeyKeys"], json!([67]), "conteúdo: {corrupt:?}");
            // O arquivo corrompido fica como estava até a próxima gravação.
            assert_eq!(read_file(dir.path()), corrupt);
        }
    }

    #[test]
    fn migracao_do_inicio_automatico_liga_uma_vez_e_regrava() {
        let (dir, config) = init_on(Some(r#"{"startWithWindows":false}"#));
        let settings = config.get();
        assert_eq!(settings["startWithWindows"], true);
        assert_eq!(settings["autostartMigrated"], true);
        let saved: Value = serde_json::from_str(&read_file(dir.path())).unwrap();
        assert_eq!(saved["startWithWindows"], true);
        assert_eq!(saved["autostartMigrated"], true);
    }

    #[test]
    fn quem_desligou_o_inicio_automatico_depois_da_migracao_continua_desligado() {
        let (dir, config) = init_on(Some(r#"{"startWithWindows":false,"autostartMigrated":true}"#));
        assert_eq!(config.get()["startWithWindows"], false);
        // Nada mudou, então o arquivo não é regravado.
        assert_eq!(read_file(dir.path()), r#"{"startWithWindows":false,"autostartMigrated":true}"#);
    }

    #[test]
    fn migracao_do_atalho_do_formato_antigo() {
        let cases: [(&str, Vec<i64>); 7] = [
            // Ctrl + Shift + F9, na ordem fixa ctrl, alt, shift, meta.
            (r#"{"hotkeyCode":67,"hotkeyModifiers":{"ctrl":true,"shift":true,"meta":false}}"#, vec![29, 42, 67]),
            // A tecla já é o modificador: ele não entra duas vezes.
            (r#"{"hotkeyCode":3613,"hotkeyModifiers":{"ctrl":true}}"#, vec![3613]),
            // Sem modificadores, só a tecla.
            (r#"{"hotkeyCode":56,"hotkeyModifiers":{}}"#, vec![56]),
            // `hotkeyModifiers` ausente ou com tipo errado conta como nenhum modificador.
            (r#"{"hotkeyCode":67}"#, vec![67]),
            (r#"{"hotkeyCode":67,"hotkeyModifiers":"ctrl"}"#, vec![67]),
            // `4.0` é inteiro para o JS.
            (r#"{"hotkeyCode":67.0,"hotkeyModifiers":{"alt":1}}"#, vec![56, 67]),
            // Já está no formato novo: não migra, mesmo com o campo antigo presente.
            (r#"{"hotkeyKeys":[29,56],"hotkeyCode":67,"hotkeyModifiers":{"ctrl":true}}"#, vec![29, 56]),
        ];
        for (saved, expected) in cases {
            let (_dir, config) = init_on(Some(saved));
            assert_eq!(config.get()["hotkeyKeys"], json!(expected), "salvo: {saved}");
        }
    }

    #[test]
    fn atalho_antigo_so_migra_com_codigo_inteiro() {
        // `hotkeyKeys` inválido e sem `hotkeyCode` inteiro: nada migra, e o valor salvo cobre o
        // padrão, exatamente como o `{ ...DEFAULTS, ...saved }` do JS.
        let (_dir, config) = init_on(Some(r#"{"hotkeyKeys":"F9","hotkeyCode":"67"}"#));
        assert_eq!(config.get()["hotkeyKeys"], "F9");
        // `hotkeyKeys` inválido com o código antigo presente: migra.
        let (_dir, config) = init_on(Some(r#"{"hotkeyKeys":"F9","hotkeyCode":67,"hotkeyModifiers":{"shift":true}}"#));
        assert_eq!(config.get()["hotkeyKeys"], json!([42, 67]));
    }

    #[test]
    fn migracao_da_url_do_catalogo() {
        let old = format!(r#"{{"pluginCatalogUrl":"{OLD_CATALOG_URL}"}}"#);
        let (_dir, config) = init_on(Some(&old));
        assert_eq!(config.get()["pluginCatalogUrl"], CATALOG_URL);

        let (_dir, config) = init_on(Some(r#"{"pluginCatalogUrl":"https://exemplo.com/outro.json"}"#));
        assert_eq!(config.get()["pluginCatalogUrl"], "https://exemplo.com/outro.json");
    }

    #[test]
    fn set_devolve_somente_as_chaves_que_mudaram() {
        let (_dir, mut config) = init_on(Some(r#"{"theme":"dark","hotkeyKeys":[67]}"#));
        assert_eq!(config.set(json!({ "theme": "dark", "hotkeyKeys": [67] })).unwrap(), Vec::<String>::new());
        assert_eq!(config.set(json!({ "theme": "dark", "model": "turbo", "novoValor": 1 })).unwrap(), ["model", "novoValor"]);
        // Comparação por valor: a ordem das chaves de dentro do objeto não conta como mudança.
        assert_eq!(
            config.set(json!({ "hotkeyModifiers": { "shift": false, "meta": false, "ctrl": false, "alt": false } })).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            config.set(json!({ "hotkeyModifiers": { "ctrl": true, "alt": false, "shift": false, "meta": false } })).unwrap(),
            ["hotkeyModifiers"]
        );
        assert_eq!(config.get()["novoValor"], 1);
    }

    #[test]
    fn set_com_patch_que_nao_e_objeto_da_erro() {
        let (dir, mut config) = init_on(None);
        assert!(config.set(json!(["theme"])).is_err());
        assert!(config.set(json!("dark")).is_err());
        assert!(!dir.path().join(SETTINGS_FILE).exists());
    }

    #[test]
    fn gravacao_atomica_deixa_um_arquivo_valido() {
        let (dir, mut config) = init_on(Some(r#"{"aiApiKey":"segredo"}"#));
        config.set(json!({ "aiApiKey": "ção 你好 \"aspas\" \\ e\nlinha", "enabledPlugins": ["a", "b"] })).unwrap();
        let text = read_file(dir.path());
        // O arquivo final é JSON válido e igual ao que está em memória.
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), config.get());
        // Mesmo texto do `JSON.stringify(..., null, 2)`: indentação de 2 espaços e sem linha no final.
        assert!(text.starts_with("{\n  \"uiLanguage\": \"pt-BR\","));
        assert!(text.contains("\n  \"enabledPlugins\": [\n    \"a\",\n    \"b\"\n  ],"));
        assert!(text.ends_with('}'));
        // E não sobra nenhum temporário na pasta.
        assert_eq!(file_names(dir.path()), [std::ffi::OsString::from(SETTINGS_FILE)]);
    }

    #[test]
    #[cfg(windows)]
    fn gravacao_que_falha_mantem_o_arquivo_anterior() {
        use std::os::windows::fs::OpenOptionsExt;
        let (dir, mut config) = init_on(Some(r#"{"theme":"dark"}"#));
        let before = read_file(dir.path());
        // Outro programa com o arquivo aberto (o Electron, por exemplo): o Windows recusa substituir o arquivo.
        let open_elsewhere = fs::OpenOptions::new().read(true).share_mode(1).open(dir.path().join(SETTINGS_FILE)).unwrap();
        assert!(config.set(json!({ "theme": "light" })).is_err());
        drop(open_elsewhere);
        // A memória também continua com o valor anterior: só troca depois de gravar.
        assert_eq!(config.get()["theme"], "dark");
        assert_eq!(read_file(dir.path()), before);
        assert_eq!(file_names(dir.path()), [std::ffi::OsString::from(SETTINGS_FILE)], "o temporário da gravação falha não pode ficar para trás");
    }

    /// O Node é obrigatório nos testes de paridade quando o CI ou o ambiente pedem.
    fn node_required() -> bool {
        std::env::var_os("CI").is_some() || std::env::var_os("SPEAKTOALL_REQUIRE_NODE").is_some()
    }

    /// Roda um trecho de JS no Node e devolve a saída. Devolve `None` se o Node não estiver
    /// instalado; nesse caso os testes de paridade com o Electron ficam sem efeito — a não ser
    /// que `CI` ou `SPEAKTOALL_REQUIRE_NODE` estejam definidos, quando a ausência falha.
    fn node(script: &str, stdin: &str) -> Option<String> {
        use std::io::Write;
        let mut child = match std::process::Command::new("node")
            .arg("-e")
            .arg(script)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(error) if node_required() => {
                panic!("o Node é obrigatório para os testes de paridade (CI/SPEAKTOALL_REQUIRE_NODE), mas não rodou: {error}")
            }
            Err(_) => return None,
        };
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        let output = child.wait_with_output().expect("falha ao esperar o Node terminar");
        assert!(output.status.success(), "node falhou: {}", String::from_utf8_lossy(&output.stderr));
        Some(String::from_utf8(output.stdout).unwrap().trim_end().to_string())
    }

    /// Caminho de um arquivo do repositório com barras normais, para usar dentro de um JS.
    fn repo_path(relative: &str) -> String {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(relative).to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn padroes_sao_os_mesmos_do_config_js() {
        let script = format!("console.log(JSON.stringify(require('{}').DEFAULTS))", repo_path("test/reference/config.js"));
        let Some(json) = node(&script, "") else {
            eprintln!("aviso: Node não encontrado; paridade dos padrões com config.js não conferida");
            return;
        };
        let js: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(Value::Object(defaults()), js);
        assert_eq!(js.as_object().unwrap().keys().map(String::as_str).collect::<Vec<_>>(), DEFAULT_KEYS);
    }

    #[test]
    fn arquivo_e_gravado_com_o_mesmo_texto_do_electron() {
        let settings = json!({
            "texto": "ção 你好 \"aspas\" \\ tab\te\nlinha \u{1f600}",
            "lista": [], "objeto": {}, "cheia": [1, 2.5, -3, true, null], "aninhado": { "a": { "b": [] } },
            "vazio": ""
        });
        let rust = serde_json::to_string_pretty(settings.as_object().unwrap()).unwrap();
        let js = "let s = ''; process.stdin.on('data', (d) => (s += d)).on('end', () => console.log(JSON.stringify(JSON.parse(s), null, 2)));";
        let Some(electron) = node(js, &settings.to_string()) else {
            eprintln!("aviso: Node não encontrado; formato do arquivo não conferido com o Electron");
            return;
        };
        assert_eq!(rust, electron);
    }
}
