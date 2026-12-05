// Semântica do JavaScript que os módulos novos (`ai.rs` e `integrations/obsidian.rs`)
// precisam reproduzir para manter paridade com o Electron: teste de verdade, `String()`,
// `trim`, espaços do `\s` e contagem de texto em unidades UTF-16.
//
// Só o necessário para esses módulos; `notes.rs` e `config.rs` já tinham as suas cópias
// históricas e não são tocados aqui para não arriscar a compatibilidade de arquivos.

use serde_json::Value;

/// Teste de verdade do JS: só `false`, `0`, `NaN`, `""`, `null` e `undefined` são falsos.
pub(crate) fn is_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// `String(valor)` do JS para os tipos que aparecem nas respostas da IA e nas notas.
pub(crate) fn string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(value)) => value.to_string(),
        Some(Value::Number(value)) => number_to_js(value),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// `valor || ''`, como texto.
pub(crate) fn text(value: Option<&Value>) -> String {
    if is_truthy(value) {
        string(value)
    } else {
        String::new()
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

/// Espaço do `\s` e do `trim` do JavaScript. Difere do `char::is_whitespace` em dois pontos:
/// inclui o BOM (U+FEFF) e não inclui o NEL (U+0085).
pub(crate) fn is_space(character: char) -> bool {
    (character.is_whitespace() && character != '\u{85}') || character == '\u{feff}'
}

pub(crate) fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// `texto.replace(/\s+/g, ' ')` do JS (sem o trim).
pub(crate) fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for character in text.chars() {
        if is_space(character) {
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

/// `texto.slice(0, n)` contado em unidades UTF-16, como o `.length` do JS.
/// Um par substituto partido ao meio é descartado em vez de virar caractere inválido.
pub(crate) fn utf16_slice(text: &str, start: usize, end: usize) -> String {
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

/// `JSON.stringify(valor)` de uma string: as mesmas aspas e escapes do `yamlStr` do JS.
pub(crate) fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verdade_do_js() {
        for falsy in [Value::Null, json!(false), json!(0), json!(0.0), json!("")] {
            assert!(!is_truthy(Some(&falsy)), "{falsy}");
        }
        assert!(!is_truthy(None));
        for truthy in [json!(true), json!(1), json!(-1), json!("a"), json!([]), json!({})] {
            assert!(is_truthy(Some(&truthy)), "{truthy}");
        }
    }

    #[test]
    fn texto_como_o_js() {
        assert_eq!(string(None), "undefined");
        assert_eq!(string(Some(&Value::Null)), "null");
        assert_eq!(string(Some(&json!(42))), "42");
        assert_eq!(string(Some(&json!([1, null, "a"]))), "1,,a");
        assert_eq!(string(Some(&json!({ "a": 1 }))), "[object Object]");
        assert_eq!(text(Some(&json!(""))), "");
        assert_eq!(text(Some(&json!("x"))), "x");
    }

    #[test]
    fn espacos_e_unidades_utf16() {
        assert_eq!(collapse_whitespace("  a \n\t b  "), " a b ");
        assert_eq!(trim("\u{feff} a \u{feff}"), "a");
        assert_eq!(trim("\u{85}a\u{85}"), "\u{85}a\u{85}");
        assert_eq!(utf16_slice("a😀b", 0, 2), "a");
        assert_eq!(utf16_slice("a😀b", 0, 3), "a😀");
    }

    #[test]
    fn string_json_escapa_como_o_js() {
        assert_eq!(json_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
        assert_eq!(json_string("ção"), "\"ção\"");
    }
}
