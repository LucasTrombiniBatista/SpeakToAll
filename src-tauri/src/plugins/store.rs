//! Loja: catálogo (JSON num repositório) e instalador a partir da última release do GitHub de cada
//! plugin. Porte de `test/reference/plugins/store.js`, com as mesmas verificações. A loja não hospeda
//! código; o catálogo só aponta para o repositório do autor.
//!
//! Formato da release: os assets `manifest.json` e `main.js` (o mesmo do Electron). Como extra, um
//! `<id>.zip` ou `plugin.zip` com os dois arquivos na raiz também é aceito; o zip é extraído com
//! cuidado (só esses dois nomes, qualquer caminho suspeito recusa o arquivo todo, com limite de tamanho).

use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use regex::Regex;
use serde_json::{json, Map, Value};

use super::{host::PluginHost, manifest};
use crate::{commands::blocking, js, lock};

/// Endereço da API do GitHub; `STA_GITHUB_API` aponta para um servidor falso nos testes.
pub const GITHUB_API: &str = "https://api.github.com";
pub const GITHUB_API_VAR: &str = "STA_GITHUB_API";
const CACHE_FILE: &str = "plugins-catalog.json";
const FILES: [&str; 2] = ["manifest.json", "main.js"];
const TIMEOUT: Duration = Duration::from_secs(20);
/// Limite de cada arquivo baixado e de cada arquivo extraído do zip.
const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 64;
const MAX_REDIRECTS: usize = 5;

/// Hosts do GitHub onde ficam as releases e o CDN delas.
fn is_github_host(host: &str) -> bool {
    ["github.com", "githubusercontent.com"].iter().any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

fn repo_regex() -> &'static Regex {
    static REPO_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    // `\w` do JS é só ASCII; no Rust seria Unicode.
    REPO_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$").expect("regex válida"))
}

/// `v.slice(0, max)` quando `v` é texto (em unidades UTF-16); qualquer outro tipo vira "".
fn str_max(value: Option<&Value>, max: usize) -> String {
    value.and_then(Value::as_str).map(|text| js::utf16_slice(text, 0, max)).unwrap_or_default()
}

/// Catálogo já filtrado: entradas válidas e ids bloqueados.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
    pub plugins: Vec<Value>,
    pub blocked: Vec<String>,
}

/// Aceita tanto `[entradas]` quanto `{plugins: [entradas], blocked: [ids]}` (`normalize` do JS).
pub fn normalize(data: &Value) -> Catalog {
    let raw: &[Value] = match data {
        Value::Array(items) => items,
        Value::Object(map) => match map.get("plugins") {
            Some(Value::Array(items)) => items,
            _ => &[],
        },
        _ => &[],
    };
    let plugins = raw
        .iter()
        .filter(|entry| {
            entry.get("id").and_then(Value::as_str).is_some_and(manifest::valid_id)
                && entry.get("repo").and_then(Value::as_str).is_some_and(|repo| repo_regex().is_match(repo))
                && entry.get("name").is_some_and(Value::is_string)
        })
        .map(|entry| {
            let mut out = Map::new();
            out.insert("id".into(), entry["id"].clone());
            out.insert("repo".into(), entry["repo"].clone());
            out.insert("name".into(), json!(str_max(entry.get("name"), 80)));
            out.insert("author".into(), json!(str_max(entry.get("author"), 80)));
            out.insert("description".into(), json!(str_max(entry.get("description"), 500)));
            out.insert("category".into(), json!(str_max(entry.get("category"), 40)));
            let permissions: Vec<String> = match entry.get("permissions") {
                Some(Value::Array(items)) => items.iter().map(|item| str_max(Some(item), 40)).filter(|item| !item.is_empty()).collect(),
                _ => Vec::new(),
            };
            out.insert("permissions".into(), json!(permissions));
            Value::Object(out)
        })
        .collect();
    let blocked = match data.get("blocked") {
        Some(Value::Array(items)) => items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect(),
        _ => Vec::new(),
    };
    Catalog { plugins, blocked }
}

/// Erro de HTTP: `status` só existe quando o servidor respondeu.
struct HttpError {
    status: Option<u16>,
    message: String,
}

pub struct Store {
    host: Arc<PluginHost>,
    http: reqwest::Client,
    api_base: String,
    /// Origem de `api_base` (`esquema://host:porta`): é a única fora do GitHub que aceita downloads e redirecionamentos.
    api_origin: String,
    cache_file: PathBuf,
    catalog: Mutex<Option<Catalog>>,
    /// Uma instalação, atualização ou remoção por vez.
    busy: tokio::sync::Mutex<()>,
}

impl Store {
    pub fn new(host: Arc<PluginHost>, base_dir: &Path, api_base: &str) -> Store {
        let api_origin = reqwest::Url::parse(api_base).map(|url| url.origin().ascii_serialization()).unwrap_or_default();
        // Redirecionamentos só para o GitHub (e seus domínios de download), para a origem da API ou
        // para o mesmo host do pedido anterior; sempre por https, exceto na origem da API (testes).
        let redirect_origin = api_origin.clone();
        let policy = reqwest::redirect::Policy::custom(move |attempt| {
            let url = attempt.url();
            let same_host = attempt.previous().last().is_some_and(|previous| previous.host_str() == url.host_str() && url.scheme() == "https");
            let allowed = (url.scheme() == "https" && url.host_str().is_some_and(is_github_host)) || url.origin().ascii_serialization() == redirect_origin || same_host;
            if attempt.previous().len() >= MAX_REDIRECTS {
                attempt.error("redirecionamentos demais")
            } else if allowed {
                attempt.follow()
            } else {
                attempt.error("redirecionamento para fora do GitHub recusado")
            }
        });
        let http = reqwest::Client::builder().timeout(TIMEOUT).user_agent("SpeakToAll").redirect(policy).build().expect("cliente HTTP");
        let store = Store {
            host,
            http,
            api_base: api_base.trim_end_matches('/').to_string(),
            api_origin,
            cache_file: base_dir.join(CACHE_FILE),
            catalog: Mutex::new(None),
            busy: tokio::sync::Mutex::new(()),
        };
        // Kill switch sem rede na inicialização: aplica o `blocked` do último catálogo baixado.
        if let Some(cached) = store.cached() {
            store.host.set_blocked(&normalize(&cached).blocked);
        }
        store
    }

    /// Endereço oficial, ou o de `STA_GITHUB_API` quando definido.
    pub fn official(host: Arc<PluginHost>, base_dir: &Path) -> Store {
        let api = std::env::var(GITHUB_API_VAR).ok().filter(|value| !value.is_empty()).unwrap_or_else(|| GITHUB_API.to_string());
        Store::new(host, base_dir, &api)
    }

    fn cached(&self) -> Option<Value> {
        serde_json::from_str(&fs::read_to_string(&self.cache_file).ok()?).ok()
    }

    async fn get_json(&self, url: &str, github: bool) -> Result<Value, HttpError> {
        let mut request = self.http.get(url);
        if github {
            request = request.header("Accept", "application/vnd.github+json");
        }
        let response = request.send().await.map_err(|error| HttpError { status: None, message: format!("{url}: {error}") })?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            return Err(HttpError { status: Some(status), message: format!("HTTP {status} em {url}") });
        }
        // Corpo que não é JSON conta como falha de conexão, como o `res.json()` do JS.
        response.json().await.map_err(|error| HttpError { status: None, message: format!("{url}: {error}") })
    }

    /// Downloads de assets: só `https://github.com/...` (que redireciona para o CDN do GitHub) ou a origem da API configurada.
    fn check_asset_url(&self, url: &str) -> Result<(), String> {
        let parsed = reqwest::Url::parse(url).map_err(|_| format!("endereço de download inválido: {url}"))?;
        let github = parsed.scheme() == "https" && parsed.host_str() == Some("github.com");
        if github || parsed.origin().ascii_serialization() == self.api_origin {
            Ok(())
        } else {
            Err(format!("endereço de download recusado (só https://github.com): {url}"))
        }
    }

    async fn get_bytes(&self, url: &str) -> Result<Vec<u8>, String> {
        self.check_asset_url(url)?;
        let mut response = self.http.get(url).send().await.map_err(|error| format!("{url}: {error}"))?;
        if !response.status().is_success() {
            return Err(format!("HTTP {} ao baixar {url}", response.status().as_u16()));
        }
        if response.content_length().is_some_and(|length| length > MAX_FILE_BYTES) {
            return Err(format!("arquivo grande demais em {url}"));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| format!("{url}: {error}"))? {
            body.extend_from_slice(&chunk);
            if body.len() as u64 > MAX_FILE_BYTES {
                return Err(format!("arquivo grande demais em {url}"));
            }
        }
        Ok(body)
    }

    /// Baixa o catálogo; sem rede, usa o último salvo. Aplica o kill switch (`blocked`).
    pub async fn fetch_catalog(&self) -> Result<Value, String> {
        let url = js::text(self.host.settings().get("pluginCatalogUrl"));
        let (mut offline, mut unavailable) = (false, false);
        let data = match self.get_json(&url, false).await {
            Ok(data) => {
                // O cache é só uma conveniência: falhar ao gravar não impede de mostrar o catálogo.
                if let Err(error) = fs::write(&self.cache_file, data.to_string()) {
                    eprintln!("[loja] não foi possível salvar o cache do catálogo: {error}");
                }
                data
            }
            Err(error) => {
                eprintln!("[loja] {}", error.message);
                // O servidor respondeu com erro: há rede, mas não há catálogo.
                if error.status.is_some() { unavailable = true } else { offline = true }
                self.cached().unwrap_or(Value::Null)
            }
        };
        let catalog = normalize(&data);
        self.host.set_blocked(&catalog.blocked);
        let plugins = catalog.plugins.clone();
        *lock(&self.catalog) = Some(catalog);
        Ok(json!({ "plugins": plugins, "offline": offline, "unavailable": unavailable }))
    }

    async fn catalog(&self) -> Result<Catalog, String> {
        if let Some(catalog) = lock(&self.catalog).clone() {
            return Ok(catalog);
        }
        self.fetch_catalog().await?;
        Ok(lock(&self.catalog).clone().unwrap_or_default())
    }

    async fn entry(&self, id: &str) -> Result<Value, String> {
        self.catalog().await?.plugins.into_iter().find(|entry| entry["id"] == id).ok_or_else(|| format!("plugin \"{id}\" não está no catálogo"))
    }

    async fn release(&self, repo: &str) -> Result<Value, String> {
        self.get_json(&format!("{}/repos/{repo}/releases/latest", self.api_base), true).await.map_err(|error| error.message)
    }

    /// Endereço de download do asset com esse nome.
    fn asset_url(release: &Value, name: &str) -> Option<String> {
        release["assets"].as_array()?.iter().find(|asset| asset["name"] == name).map(|asset| asset["browser_download_url"].as_str().unwrap_or_default().to_string())
    }

    async fn remote_manifest(&self, repo: &str) -> Result<Value, String> {
        let release = self.release(repo).await?;
        let url = Self::asset_url(&release, "manifest.json").ok_or("release sem manifest.json")?;
        serde_json::from_slice(&self.get_bytes(&url).await?).map_err(|error| format!("manifest.json inválido: {error}"))
    }

    /// Os arquivos do plugin na release: os assets soltos ou, na falta deles, o zip.
    async fn release_files(&self, release: &Value, id: &str) -> Result<HashMap<String, Vec<u8>>, String> {
        let loose: Vec<Option<String>> = FILES.iter().map(|name| Self::asset_url(release, name)).collect();
        if loose.iter().all(Option::is_some) {
            let mut files = HashMap::new();
            for (name, url) in FILES.iter().zip(loose.into_iter().flatten()) {
                files.insert((*name).to_string(), self.get_bytes(&url).await?);
            }
            return Ok(files);
        }
        if let Some(url) = Self::asset_url(release, &format!("{id}.zip")).or_else(|| Self::asset_url(release, "plugin.zip")) {
            let bytes = self.get_bytes(&url).await?;
            return blocking(move || extract_zip(&bytes)).await;
        }
        let missing = FILES.iter().zip(&loose).find(|(_, url)| url.is_none()).map_or(FILES[0], |(name, _)| *name);
        Err(format!("release sem o arquivo obrigatório {missing}"))
    }

    /// Baixa para `<id>.tmp`, valida e só então substitui a pasta. Não ativa o plugin.
    pub async fn install(&self, id: &str) -> Result<Value, String> {
        let _busy = self.busy.lock().await;
        let entry = self.entry(id).await?;
        let release = self.release(entry["repo"].as_str().unwrap_or_default()).await?;
        let files = self.release_files(&release, id).await?;
        let manifest: Value = serde_json::from_slice(&files["manifest.json"]).map_err(|error| format!("manifest.json inválido: {error}"))?;
        manifest::validate_manifest(&manifest, Some(id), self.host.app_version())?;
        manifest::check_api_version(&manifest)?;

        let final_dir = self.host.dir().join(id);
        let temp = self.host.dir().join(format!("{id}.tmp"));
        let (to_write, final_move, temp_move) = (files, final_dir.clone(), temp.clone());
        // O plugin velho continua carregado até a pasta nova estar completa e validada.
        let staged = temp.clone();
        blocking(move || {
            let _ = fs::remove_dir_all(&staged);
            fs::create_dir_all(&staged).map_err(|error| error.to_string())?;
            for (name, bytes) in &to_write {
                fs::write(staged.join(name), bytes).map_err(|error| error.to_string())?;
            }
            Ok(())
        })
        .await?;
        self.host.unload(id);
        let swapped = blocking(move || {
            let _ = fs::remove_dir_all(&final_move);
            fs::rename(&temp_move, &final_move).map_err(|error| error.to_string())
        })
        .await;
        if let Err(error) = swapped {
            let _ = fs::remove_dir_all(&temp);
            return Err(error);
        }
        // Uma versão nova dá outra chance a um plugin que tinha travado a janela.
        self.host.clear_fault(id);
        self.host.reload().await;
        Ok(manifest)
    }

    pub async fn update(&self, id: &str) -> Result<Value, String> {
        self.install(id).await
    }

    pub async fn uninstall(&self, id: &str) -> Result<Vec<Value>, String> {
        if !manifest::valid_id(id) {
            return Err("id inválido".into());
        }
        let _busy = self.busy.lock().await;
        self.host.disable(id)?;
        let dir = self.host.dir().join(id);
        blocking(move || fs::remove_dir_all(&dir).or_else(|error| if error.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(error) }).map_err(|error| error.to_string())).await?;
        self.host.scan();
        Ok(self.host.list())
    }

    /// Plugins instalados com versão mais nova na última release.
    pub async fn check_updates(&self) -> Result<Vec<Value>, String> {
        let catalog = self.catalog().await?;
        let mut out = Vec::new();
        for plugin in self.host.list() {
            let Some(local) = plugin.get("manifest").filter(|manifest| manifest.is_object()) else { continue };
            let Some(entry) = catalog.plugins.iter().find(|entry| entry["id"] == plugin["id"]) else { continue };
            let remote = match self.remote_manifest(entry["repo"].as_str().unwrap_or_default()).await {
                Ok(remote) => remote,
                Err(error) => {
                    eprintln!("[loja] {}: {error}", plugin["id"]);
                    continue;
                }
            };
            if manifest::cmp_version(&js::string(remote.get("version")), &js::string(local.get("version"))) <= 0 {
                continue;
            }
            let min_app = js::string(remote.get("minAppVersion"));
            out.push(json!({
                "id": plugin["id"], "name": local["name"], "current": local["version"],
                "latest": str_max(remote.get("version"), 20), "minAppVersion": str_max(remote.get("minAppVersion"), 20),
                "compatible": manifest::cmp_version(&min_app, self.host.app_version()) <= 0 && manifest::check_api_version(&remote).is_ok(),
            }));
        }
        Ok(out)
    }
}

/// Extrai `manifest.json` e `main.js` do zip de uma release.
///
/// Qualquer entrada com caminho suspeito (`..`, absoluto, letra de unidade, `:`, barra invertida,
/// link simbólico) recusa o arquivo inteiro; entradas inofensivas com outros nomes são ignoradas
/// (nunca vão para o disco, de qualquer forma: quem grava é o instalador, só estes dois nomes).
pub fn extract_zip(bytes: &[u8]) -> Result<HashMap<String, Vec<u8>>, String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|error| format!("zip inválido: {error}"))?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err("zip com arquivos demais".into());
    }
    let mut files = HashMap::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|error| format!("zip inválido: {error}"))?;
        let name = entry.name().map_err(|error| format!("zip inválido: {error}"))?.into_owned();
        let safe = entry.enclosed_name().is_some() && !name.starts_with('/') && !name.contains(['\\', ':']) && !name.split('/').any(|part| part == "..");
        if !safe || entry.is_symlink() {
            return Err(format!("zip inseguro: caminho recusado ({name})"));
        }
        if entry.is_dir() || !FILES.contains(&name.as_str()) {
            continue;
        }
        if entry.size() > MAX_FILE_BYTES {
            return Err(format!("{name} grande demais no zip"));
        }
        // O tamanho declarado pode mentir: o limite vale também para o que realmente sai.
        let mut content = Vec::new();
        entry.by_ref().take(MAX_FILE_BYTES + 1).read_to_end(&mut content).map_err(|error| format!("zip inválido: {error}"))?;
        if content.len() as u64 > MAX_FILE_BYTES {
            return Err(format!("{name} grande demais no zip"));
        }
        files.insert(name, content);
    }
    for name in FILES {
        if !files.contains_key(name) {
            return Err(format!("zip sem o arquivo obrigatório {name}"));
        }
    }
    Ok(files)
}
