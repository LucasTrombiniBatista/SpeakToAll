//! Manifest de plugin: validação e versões. Porte de `validateManifest` e `cmpVersion` de
//! `test/reference/plugins/index.js`, com as mesmas mensagens (a paridade é testada via Node).

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::js;

/// Versão da API de plugins que este app entende (`apiVersion` do manifest).
pub const API_VERSION: i64 = 2;

const REQUIRED: [&str; 6] = ["id", "name", "version", "minAppVersion", "author", "description"];

/// `^[a-z0-9][a-z0-9-]{1,63}$`: o id do plugin é também o nome da pasta.
pub fn id_regex() -> &'static Regex {
    static ID_RE: OnceLock<Regex> = OnceLock::new();
    ID_RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9-]{1,63}$").expect("regex válida"))
}

pub fn valid_id(id: &str) -> bool {
    id_regex().is_match(id)
}

/// `parseInt(n, 10) || 0`: lê o prefixo numérico e vira 0 se não houver.
fn parse_int(text: &str) -> i64 {
    let text = text.trim_start_matches(js::is_space);
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let end = digits.find(|character: char| !character.is_ascii_digit()).unwrap_or(digits.len());
    let value = digits[..end].chars().fold(0i64, |total, digit| total.saturating_mul(10).saturating_add(i64::from(digit as u8 - b'0')));
    if negative { -value } else { value }
}

/// Compara "1.2.3" com "1.10.0" numericamente (sem pré-release). Devolve -1, 0 ou 1.
pub fn cmp_version(a: &str, b: &str) -> i32 {
    let parts = |text: &str| text.split('.').map(parse_int).collect::<Vec<_>>();
    let (pa, pb) = (parts(a), parts(b));
    for index in 0..pa.len().max(pb.len()) {
        let difference = pa.get(index).copied().unwrap_or(0) - pb.get(index).copied().unwrap_or(0);
        if difference != 0 {
            return difference.signum() as i32;
        }
    }
    0
}

/// Erro legível se o manifest não servir para esta versão do app.
pub fn validate_manifest(manifest: &Value, expected_id: Option<&str>, app_version: &str) -> Result<(), String> {
    // O `typeof m !== 'object'` do JS também deixa passar uma lista: ela cai em "manifest sem id".
    if !manifest.is_object() && !manifest.is_array() {
        return Err("manifest.json inválido".into());
    }
    for key in REQUIRED {
        if !manifest.get(key).and_then(Value::as_str).is_some_and(|value| !js::trim(value).is_empty()) {
            return Err(format!("manifest sem \"{key}\""));
        }
    }
    let id = manifest["id"].as_str().unwrap_or_default();
    if !valid_id(id) {
        return Err(format!("id inválido: {id}"));
    }
    if let Some(expected) = expected_id.filter(|expected| !expected.is_empty()) {
        if id != expected {
            return Err(format!("id \"{id}\" não confere com \"{expected}\""));
        }
    }
    let min_app = manifest["minAppVersion"].as_str().unwrap_or_default();
    if cmp_version(min_app, app_version) > 0 {
        return Err(format!("requer SpeakToAll {min_app} ou mais novo"));
    }
    if manifest.get("permissions").is_some_and(|permissions| !permissions.is_array()) {
        return Err("\"permissions\" deve ser uma lista".into());
    }
    Ok(())
}

/// A API 2 (webview) é a única que o app carrega. Manifest sem `apiVersion` é de um plugin da API 1
/// (Node), que precisa de uma versão nova do autor.
pub fn check_api_version(manifest: &Value) -> Result<(), String> {
    match manifest.get("apiVersion").and_then(Value::as_i64) {
        Some(API_VERSION) => Ok(()),
        Some(other) => Err(format!("precisa de atualização: o plugin pede a API {other}, e este app só roda a API {API_VERSION}")),
        None => Err(format!(
            "precisa de atualização: plugin da API 1 (sem \"apiVersion\": {API_VERSION} no manifest). Os plugins agora rodam num webview, sem módulos do Node; peça ao autor uma versão nova (docs/plugins.md)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn good() -> Value {
        json!({ "id": "meu-plugin", "name": "Meu", "version": "1.0.0", "minAppVersion": "0.1.0", "author": "eu", "description": "d", "apiVersion": 2 })
    }

    #[test]
    fn versoes_sao_comparadas_numericamente() {
        assert_eq!(cmp_version("1.2.3", "1.10.0"), -1);
        assert_eq!(cmp_version("1.10.0", "1.2.3"), 1);
        assert_eq!(cmp_version("1.0", "1.0.0"), 0);
        assert_eq!(cmp_version("2", "1.9.9"), 1);
        assert_eq!(cmp_version("x", "0"), 0);
        assert_eq!(cmp_version("1.2a", "1.2"), 0);
    }

    #[test]
    fn manifest_valido_passa() {
        assert!(validate_manifest(&good(), Some("meu-plugin"), "0.1.12").is_ok());
        assert!(check_api_version(&good()).is_ok());
    }

    #[test]
    fn manifest_com_problemas_da_mensagem_certa() {
        let case = |patch: Value, expected: Option<&str>| {
            let mut manifest = good();
            for (key, value) in patch.as_object().unwrap() {
                if value.is_null() { manifest.as_object_mut().unwrap().remove(key); } else { manifest[key] = value.clone(); }
            }
            validate_manifest(&manifest, expected, "0.1.12").unwrap_err()
        };
        assert_eq!(case(json!({ "name": null }), None), "manifest sem \"name\"");
        assert_eq!(case(json!({ "author": "  " }), None), "manifest sem \"author\"");
        assert_eq!(case(json!({ "id": "Ab" }), None), "id inválido: Ab");
        assert_eq!(case(json!({}), Some("outro")), "id \"meu-plugin\" não confere com \"outro\"");
        assert_eq!(case(json!({ "minAppVersion": "9.0.0" }), None), "requer SpeakToAll 9.0.0 ou mais novo");
        assert_eq!(case(json!({ "permissions": "text" }), None), "\"permissions\" deve ser uma lista");
        assert_eq!(validate_manifest(&json!("texto"), None, "1.0.0").unwrap_err(), "manifest.json inválido");
        // Como o JS: uma lista passa da primeira checagem e cai na falta de campos.
        assert_eq!(validate_manifest(&json!([]), None, "1.0.0").unwrap_err(), "manifest sem \"id\"");
    }

    #[test]
    fn plugin_da_api_antiga_precisa_de_atualizacao() {
        let mut manifest = good();
        manifest.as_object_mut().unwrap().remove("apiVersion");
        assert!(check_api_version(&manifest).unwrap_err().starts_with("precisa de atualização"));
        manifest["apiVersion"] = json!(3);
        assert!(check_api_version(&manifest).unwrap_err().contains("API 3"));
    }
}
