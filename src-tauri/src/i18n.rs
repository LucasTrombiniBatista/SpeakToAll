// Traduções do processo principal (bandeira, notificações).
//
// Porte de `src/main/i18n.js`: lê os mesmos `<lang>.json` da interface. O idioma pedido
// não existe ou está corrompido? Cai no inglês. Se nem esse existir, o dicionário fica vazio
// e cada chave devolve o próprio nome.

use std::{fs, path::{Path, PathBuf}};

use serde_json::{Map, Value};

/// Idioma de reserva quando o pedido não pode ser lido.
pub const FALLBACK_LANG: &str = "en";

/// Dicionário do idioma ativo.
pub struct I18n {
    dir: PathBuf,
    lang: String,
    dict: Value,
}

impl I18n {
    /// Cria ainda sem dicionário; chame [`I18n::load`] para escolher o idioma.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into(), lang: FALLBACK_LANG.to_string(), dict: Value::Object(Map::new()) }
    }

    /// Carrega `<lang>.json` da pasta e devolve o dicionário que ficou ativo.
    /// Como no JS, o idioma passado é lembrado mesmo quando a reserva é que acabou sendo usada.
    pub fn load(&mut self, lang: &str) -> &Value {
        self.dict = read(&self.dir, lang).or_else(|| read(&self.dir, FALLBACK_LANG)).unwrap_or_else(|| Value::Object(Map::new()));
        self.lang = lang.to_string();
        &self.dict
    }

    /// Idioma pedido na última carga.
    pub fn lang(&self) -> &str {
        &self.lang
    }

    /// Dicionário ativo, para enviar à interface (`i18n:get`).
    pub fn dict(&self) -> &Value {
        &self.dict
    }

    /// Traduz uma chave. Chave ausente ou com valor `null` devolve o próprio nome.
    pub fn t(&self, key: &str) -> String {
        self.t_vars(key, &[])
    }

    /// Traduz uma chave trocando cada `{nome}` pelo valor correspondente, como `t(key, vars)` do JS.
    pub fn t_vars(&self, key: &str, vars: &[(&str, &str)]) -> String {
        let mut text = match self.dict.get(key) {
            Some(value) if !value.is_null() => value.as_str().map(str::to_string).unwrap_or_else(|| value.to_string()),
            _ => key.to_string(),
        };
        for (name, value) in vars {
            text = text.replace(&format!("{{{name}}}"), value);
        }
        text
    }
}

/// Lê `<lang>.json`. Qualquer problema (arquivo ausente, JSON inválido, conteúdo que não é um
/// objeto) devolve `None`, para o chamador tentar a reserva.
fn read(dir: &Path, lang: &str) -> Option<Value> {
    let text = fs::read_to_string(dir.join(format!("{lang}.json"))).ok()?;
    match serde_json::from_str::<Value>(&text) {
        Ok(value) if value.is_object() => Some(value),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locales() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let files = [
            ("en.json", r#"{"tray.open":"Open SpeakToAll","tray.quit":"Quit","js.mic-n":"Microphone {n}","js.upd-ai":"AI ({msg})","js.x":"{a} {a}","nula":null,"numero":5}"#),
            ("pt-BR.json", r#"{"tray.open":"Abrir SpeakToAll","js.mic-n":"Microfone {n}"}"#),
            ("quebrado.json", "{ não é JSON"),
            ("lista.json", "[1, 2]"),
        ];
        for (name, text) in files {
            fs::write(dir.path().join(name), text).unwrap();
        }
        dir
    }

    #[test]
    fn idioma_pedido_e_carregado_quando_existe() {
        let locales = locales();
        let mut i18n = I18n::new(locales.path());
        assert_eq!(i18n.load("pt-BR")["tray.open"], "Abrir SpeakToAll");
        assert_eq!(i18n.lang(), "pt-BR");
        assert_eq!(i18n.t("tray.open"), "Abrir SpeakToAll");
    }

    #[test]
    fn idioma_ausente_ou_corrompido_caem_no_ingles() {
        let locales = locales();
        let mut i18n = I18n::new(locales.path());
        for missing in ["zz", "quebrado", "lista"] {
            i18n.load(missing);
            assert_eq!(i18n.t("tray.quit"), "Quit", "idioma: {missing}");
            // O idioma pedido continua sendo o lembrado, como no JS.
            assert_eq!(i18n.lang(), missing);
        }
    }

    #[test]
    fn sem_idioma_nem_ingles_o_dicionario_fica_vazio() {
        let mut i18n = I18n::new(tempfile::tempdir().unwrap().path());
        assert_eq!(i18n.load("pt-BR"), &Value::Object(Map::new()));
        assert_eq!(i18n.dict(), &Value::Object(Map::new()));
    }

    #[test]
    fn chave_ausente_ou_nula_devolve_a_propria_chave() {
        let locales = locales();
        let mut i18n = I18n::new(locales.path());
        i18n.load("en");
        assert_eq!(i18n.t("nao.existe"), "nao.existe");
        assert_eq!(i18n.t("nula"), "nula");
        // Valor que não é texto é convertido, como `String(valor)` faria.
        assert_eq!(i18n.t("numero"), "5");
    }

    #[test]
    fn variaveis_sao_trocadas_no_texto() {
        let locales = locales();
        let mut i18n = I18n::new(locales.path());
        i18n.load("en");
        assert_eq!(i18n.t_vars("js.mic-n", &[("n", "2")]), "Microphone 2");
        // Todas as ocorrências são trocadas, e mais de uma variável pode entrar.
        assert_eq!(i18n.t_vars("js.x", &[("a", "7")]), "7 7");
        assert_eq!(i18n.t_vars("js.upd-ai", &[("msg", "fora do ar")]), "AI (fora do ar)");
        // Variável que o texto não usa não altera nada.
        assert_eq!(i18n.t_vars("tray.quit", &[("n", "2")]), "Quit");
    }

    #[test]
    fn dicionario_real_do_repositorio_e_carregado() {
        let mut i18n = I18n::new(crate::paths::repo_locales_dir());
        let mut keys = Vec::new();
        for (lang, quit) in [("pt-BR", "Sair"), ("en", "Quit")] {
            let dict = i18n.load(lang).as_object().expect("o arquivo de idioma é um objeto");
            // Os dois idiomas têm as mesmas chaves e só usam texto, como o teste i18n.test.js do Node confere.
            assert!(dict.values().all(Value::is_string), "todo valor de {lang}.json é texto");
            let mut these = dict.keys().cloned().collect::<Vec<_>>();
            these.sort();
            keys.push(these);
            assert_eq!(i18n.t("tray.quit"), quit);
        }
        assert_eq!(keys[0], keys[1], "pt-BR e en têm as mesmas chaves");
    }
}
