// Tratamento do texto transcrito: `cleanTranscript`, `joinSegments` e `postProcess` de
// `test/reference/engine.js`, com a mesma saída (a paridade é testada contra o JS em tests/compat_text.rs).

use std::sync::OnceLock;

use ferrous_opencc::{config::BuiltinConfig, OpenCC};
use regex::Regex;
use serde_json::Value;

use crate::js;

/// O `\s` do JavaScript. O do Rust inclui o NEL (U+0085) e não inclui o BOM (U+FEFF).
const JS_SPACE: &str = r"[\t\n\x0B\f\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}]";

fn regex(cell: &'static OnceLock<Regex>, pattern: impl FnOnce() -> String) -> &'static Regex {
    cell.get_or_init(|| Regex::new(&pattern()).expect("expressão regular fixa e válida"))
}

/// Tira do texto do whisper o que não é fala: `[BLANK_AUDIO]`, `(música)`, `*aplausos*`, `♪`.
pub fn clean_transcript(text: &str) -> String {
    static BRACKETS: OnceLock<Regex> = OnceLock::new();
    static NOISE: OnceLock<Regex> = OnceLock::new();
    let brackets = regex(&BRACKETS, || r"\[[^\]]*\]".into());
    let noise = regex(&NOISE, || {
        format!(
            "(?i)[(（*]{JS_SPACE}*(music|música|musica|música de fundo|applause|aplausos|laughter|risos|silence|silêncio|noise|ruído|inaudible|inaudível|speaking in foreign language|音乐|掌声|笑声)[^)）*]{{0,20}}[)）*]"
        )
    });
    let text = brackets.replace_all(text, " ");
    let text = noise.replace_all(&text, " ");
    let text = text.replace(['♪', '♫'], " ");
    js::trim(&js::collapse_whitespace(&text)).to_string()
}

/// Junta os segmentos num texto só. O whisper pode fechar um segmento no meio de uma palavra;
/// a continuação vem sem espaço inicial, então se junta o texto cru (`raw`, sem aparar) para
/// não virar "be m" no lugar de "bem". Sem `raw`, assume fronteira de palavra.
pub fn join_segments(segments: &[Value]) -> String {
    let joined: String = segments
        .iter()
        .map(|segment| match segment.get("raw") {
            Some(raw) if !raw.is_null() => js::string(Some(raw)),
            _ => match segment.get("text") {
                Some(text) if !text.is_null() => format!(" {}", js::string(Some(text))),
                _ => " ".to_string(),
            },
        })
        .collect();
    js::trim(&js::collapse_whitespace(&joined)).to_string()
}

/// Conversores do OpenCC, criados sob demanda (carregar os dicionários leva alguns ms).
struct Converters {
    traditional: Option<OpenCC>,
    simplified: Option<OpenCC>,
}

fn converters() -> &'static Converters {
    static CELL: OnceLock<Converters> = OnceLock::new();
    CELL.get_or_init(|| Converters {
        // `cn` -> `twp` e `twp` -> `cn` do opencc-js correspondem a s2twp e tw2sp do OpenCC.
        traditional: OpenCC::from_config(BuiltinConfig::S2twp).ok(),
        simplified: OpenCC::from_config(BuiltinConfig::Tw2sp).ok(),
    })
}

/// Pós-processamento do chinês: converte para a variante escolhida (`traditional` ou `simplified`)
/// e troca a pontuação ASCII logo depois de um ideograma pela de largura total.
pub fn post_process(text: &str, language: &str, chinese_variant: &str) -> String {
    if text.is_empty() || !language.starts_with("zh") {
        return text.to_string();
    }
    let mut text = text.to_string();
    let converter = match chinese_variant {
        "traditional" => converters().traditional.as_ref(),
        "simplified" => converters().simplified.as_ref(),
        _ => None,
    };
    if let Some(converter) = converter {
        text = converter.convert(&text);
    }
    // O JS escreve `[㐀-鿿豈-﫿]`, mas o "豈" do arquivo é U+8C48 (e não o U+F900 que a intenção sugere):
    // o intervalo real é U+3400-9FFF e U+8C48-FAFF, e inclui, por acidente, o hangul. Mantido por paridade.
    static PUNCTUATION: OnceLock<Regex> = OnceLock::new();
    let punctuation = regex(&PUNCTUATION, || format!(r"([\x{{3400}}-\x{{9fff}}\x{{8c48}}-\x{{faff}}]){JS_SPACE}*([,.?!:;])"));
    punctuation
        .replace_all(&text, |captures: &regex::Captures| {
            let full = match &captures[2] {
                "," => '，',
                "." => '。',
                "?" => '？',
                "!" => '！',
                ":" => '：',
                _ => '；',
            };
            format!("{}{full}", &captures[1])
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn limpa_marcacoes_que_nao_sao_fala() {
        assert_eq!(clean_transcript("[BLANK_AUDIO] Olá  mundo"), "Olá mundo");
        assert_eq!(clean_transcript("(música) Oi *aplausos* tchau ♪"), "Oi tchau");
        assert_eq!(clean_transcript("(Applause) thanks"), "thanks");
        assert_eq!(clean_transcript("（音乐）你好"), "你好");
        // O que não é marcação conhecida fica.
        assert_eq!(clean_transcript("(oi) tudo bem"), "(oi) tudo bem");
        assert_eq!(clean_transcript(""), "");
    }

    #[test]
    fn junta_segmentos_sem_separar_palavra_cortada() {
        let segments: Vec<Value> = [" Olá", " tudo", " be", "m?"].iter().map(|raw| json!({ "raw": raw, "text": raw.trim() })).collect();
        assert_eq!(join_segments(&segments), "Olá tudo bem?");
        assert_eq!(join_segments(&[json!({ "text": "Olá" }), json!({ "text": "mundo" })]), "Olá mundo");
        assert_eq!(join_segments(&[json!({ "raw": null, "text": "a" }), json!({})]), "a");
    }

    #[test]
    fn so_o_chines_e_processado() {
        assert_eq!(post_process("hello, world.", "en", "traditional"), "hello, world.");
        assert_eq!(post_process("", "zh", "traditional"), "");
        assert_eq!(post_process("你好,世界.", "zh", ""), "你好，世界。");
        assert_eq!(post_process("你好 ,谢谢 !", "zh-CN", "other"), "你好，谢谢！");
        // A pontuação depois de letras latinas não muda.
        assert_eq!(post_process("ok, 你好", "zh", ""), "ok, 你好");
    }

    #[test]
    fn converte_entre_as_variantes() {
        assert_eq!(post_process("软件开发", "zh", "traditional"), "軟體開發");
        assert_eq!(post_process("軟體開發", "zh", "simplified"), "软件开发");
    }
}
