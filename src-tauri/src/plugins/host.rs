//! Gerenciador de plugins (porte de `test/reference/plugins/index.js` e `api.js`).
//!
//! O código dos plugins roda no webview oculto `plugins`; aqui ficam o que não pode depender dele:
//! o scan da pasta, a validação, o que está ativo, os prazos e o kill switch. Tudo o que toca o app
//! (janela, eventos, configurações, bandeja) passa pelo trait `Env`: em produção é o `app::AppEnv`,
//! nos testes um falso. Nenhum teste precisa de webview.
//!
//! Protocolo com a página (Rust -> JS por `eval`, JS -> Rust por comandos):
//! - pedidos com resposta: `{type, reqId, ...}` (`load`, `process`, `run-command`); a página responde
//!   com `plugin_host_reply(reqId, ok, value)`. Sem resposta no prazo, o pedido falha;
//! - avisos sem resposta: `unload` e `dispatch`.
//!
//! Um plugin quebrado nunca derruba o app: todo erro vira texto em `error` e o texto do ditado segue
//! como estava.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, Weak,
    },
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use tokio::sync::{oneshot, watch};

use super::{manifest, CommandInfo};
use crate::{js, lock};

/// Configurações que os plugins podem ler (`SAFE_SETTINGS` de `api.js`). Só cresce.
pub const SAFE_SETTINGS: [&str; 6] = ["uiLanguage", "language", "injectMode", "theme", "hotkey", "hotkeyMode"];
/// Eventos do app que os plugins assinam (`EVENTS` de `plugin.js`).
pub const EVENTS: [&str; 4] = ["dictation:state", "dictation:text", "note:created", "settings:changed"];

/// Rodadas extras de carga depois de a janela ser recriada por um plugin travado.
const MAX_RECOVERY_PASSES: usize = 4;
const RESTARTED: &str = "a janela dos plugins foi reiniciada";
const BLOCKED: &str = "bloqueado pelo catálogo";
const FAULTY: &str = "travou a janela dos plugins (laço infinito?): fica desativado até ser ativado de novo";

/// Tamanho máximo do `main.js` e dos dados de um plugin.
const MAX_CODE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_DATA_BYTES: usize = 5 * 1024 * 1024;

/// Prazos. O de 2 s por processador é do plano (D5); os outros só existem para nada ficar preso.
#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    /// Cada plugin no `processText`.
    pub process: Duration,
    /// A cadeia inteira do `processText` (o ditado não espera mais que isso, mesmo com vários plugins lentos).
    pub process_total: Duration,
    /// O `onload` do plugin.
    pub load: Duration,
    /// Um comando acionado pelo usuário.
    pub command: Duration,
    /// A janela dos plugins abrir e carregar a página.
    pub page: Duration,
    /// A página responder a um `ping` depois de um pedido estourar o prazo (para saber se ela travou).
    pub ping: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts { process: Duration::from_secs(2), process_total: Duration::from_secs(3), load: Duration::from_secs(10), command: Duration::from_secs(60), page: Duration::from_secs(20), ping: Duration::from_secs(1) }
    }
}

/// Tudo o que o gerenciador pede ao resto do app.
pub trait Env: Send + Sync + 'static {
    /// Configurações completas (`enabledPlugins`, `restrictedMode`, `pluginCatalogUrl`...).
    fn settings(&self) -> Value;
    /// Grava `enabledPlugins`.
    fn set_enabled_plugins(&self, ids: Vec<String>) -> Result<(), String>;
    /// Cria a janela dos plugins se ela não existir. Quando a página carregar, ela chama `page_ready`.
    fn ensure_page(&self);
    /// Destrói a janela (usado para sair de um plugin travado).
    fn close_page(&self);
    /// Entrega uma mensagem à página.
    fn send(&self, message: &Value);
    /// Aviso de um plugin (`plugins:notice`) na janela principal.
    fn notice(&self, notice: Value);
    /// A lista de plugins ou de comandos mudou (`plugins:changed` e bandeja).
    fn changed(&self, commands: Vec<CommandInfo>);
}

#[derive(Default)]
struct Entry {
    manifest: Option<Value>,
    dir: PathBuf,
    error: Option<String>,
    /// Plugin da API antiga: aparece na lista, mas não carrega.
    needs_update: bool,
    loaded: bool,
    loading: bool,
    /// `(id, name)` dos comandos registrados pelo plugin carregado.
    commands: Vec<(String, String)>,
    /// Quantos processadores de texto o plugin registrou.
    processors: usize,
}

#[derive(Default)]
struct State {
    entries: BTreeMap<String, Entry>,
    blocked: HashSet<String>,
    /// Plugins que travaram a página (laço infinito): ficam de fora até serem ativados de novo.
    faulty: HashSet<String>,
    /// Um pedido ficou sem resposta: a página pode estar presa num laço do plugin.
    stuck: bool,
}

pub struct PluginHost {
    me: Weak<PluginHost>,
    env: Arc<dyn Env>,
    dir: PathBuf,
    data_dir: PathBuf,
    app_version: String,
    timeouts: Timeouts,
    state: Mutex<State>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    next_request: AtomicU64,
    /// Quantas vezes a janela foi recriada por ter travado.
    restarts: AtomicU64,
    /// Muda a cada vez que a janela é recriada ou recarregada: quem mandou um pedido guarda o número
    /// e, se ele mudou, sabe que a janela que não respondeu já não existe.
    generation: AtomicU64,
    /// Uma recuperação por vez (a culpa de uma travada não pode cair em quem esperava na fila).
    recovering: tokio::sync::Mutex<()>,
    /// Um recarregamento por vez.
    reloading: tokio::sync::Mutex<()>,
    /// A página dos plugins carregou e escuta as mensagens.
    ready: watch::Sender<bool>,
}

impl PluginHost {
    /// `base_dir` é a pasta de dados: `plugins/` e `plugin-data/` ficam dentro dela (como no Electron).
    pub fn new(env: Arc<dyn Env>, base_dir: &Path, app_version: &str, timeouts: Timeouts) -> Arc<PluginHost> {
        let dir = base_dir.join("plugins");
        let _ = fs::create_dir_all(&dir);
        Arc::new_cyclic(|me| PluginHost {
            me: me.clone(),
            env,
            dir,
            data_dir: base_dir.join("plugin-data"),
            app_version: app_version.to_string(),
            timeouts,
            state: Mutex::new(State::default()),
            pending: Mutex::new(HashMap::new()),
            next_request: AtomicU64::new(1),
            restarts: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            recovering: tokio::sync::Mutex::new(()),
            reloading: tokio::sync::Mutex::new(()),
            ready: watch::channel(false).0,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn app_version(&self) -> &str {
        &self.app_version
    }

    pub fn settings(&self) -> Value {
        self.env.settings()
    }

    fn enabled_ids(&self) -> Vec<String> {
        match self.env.settings().get("enabledPlugins") {
            Some(Value::Array(ids)) => ids.iter().filter_map(|id| id.as_str().map(str::to_string)).collect(),
            _ => Vec::new(),
        }
    }

    pub fn restricted(&self) -> bool {
        js::is_truthy(self.env.settings().get("restrictedMode"))
    }

    /* ---------- scan ---------- */

    /// Relê as pastas. Plugins carregados continuam como estão.
    pub fn scan(&self) {
        let _ = fs::create_dir_all(&self.dir);
        let mut folders = Vec::new();
        if let Ok(read) = fs::read_dir(&self.dir) {
            for item in read.flatten() {
                let name = item.file_name().to_string_lossy().into_owned();
                if !name.ends_with(".tmp") && item.path().is_dir() {
                    folders.push((name, item.path()));
                }
            }
        }
        let mut removed = Vec::new();
        {
            let mut state = lock(&self.state);
            let found: HashSet<&String> = folders.iter().map(|(name, _)| name).collect();
            let gone: Vec<String> = state.entries.keys().filter(|id| !found.contains(id)).cloned().collect();
            for id in gone {
                if state.entries.remove(&id).is_some_and(|entry| entry.loaded) {
                    removed.push(id);
                }
            }
            for (name, dir) in &folders {
                let (manifest, error, needs_update) = read_manifest(dir, name, &self.app_version);
                let previous = state.entries.remove(name).unwrap_or_default();
                state.entries.insert(
                    name.clone(),
                    Entry { manifest, dir: dir.clone(), error, needs_update, loaded: previous.loaded, loading: previous.loading, commands: previous.commands, processors: previous.processors },
                );
            }
        }
        for id in removed {
            self.send_unload(&id);
        }
        self.changed();
    }

    /* ---------- carregar e descarregar ---------- */

    /// Carrega os plugins ativos (nada em modo restrito).
    pub async fn load_enabled(&self) {
        if self.restricted() {
            return;
        }
        // Se um plugin travou a janela e ela foi recriada, os que tinham carregado antes dele se perderam:
        // outra rodada os traz de volta (o que travou fica de fora).
        for _ in 0..=MAX_RECOVERY_PASSES {
            let before = self.restarts.load(Ordering::SeqCst);
            for id in self.enabled_ids() {
                self.load(&id).await;
            }
            if self.restarts.load(Ordering::SeqCst) == before {
                break;
            }
        }
    }

    /// Carrega um plugin. `false` se ele não existe, já está carregado, está bloqueado ou falhou
    /// (o motivo fica em `error`).
    pub async fn load(&self, id: &str) -> bool {
        let (manifest, dir) = {
            let mut state = lock(&self.state);
            let blocked = state.blocked.contains(id);
            let faulty = state.faulty.contains(id);
            let Some(entry) = state.entries.get_mut(id) else { return false };
            if entry.loaded || entry.loading || entry.needs_update {
                return false;
            }
            let Some(manifest) = entry.manifest.clone() else { return false };
            if blocked || faulty {
                entry.error = Some(if blocked { BLOCKED } else { FAULTY }.into());
                drop(state);
                self.changed();
                return false;
            }
            entry.loading = true;
            (manifest, entry.dir.clone())
        };
        let outcome = self.load_remote(id, &manifest, &dir).await;
        let loaded = {
            let mut state = lock(&self.state);
            let Some(entry) = state.entries.get_mut(id) else { return false };
            entry.loading = false;
            match outcome {
                Ok((commands, processors)) => {
                    entry.loaded = true;
                    entry.error = None;
                    entry.commands = commands;
                    entry.processors = processors;
                }
                Err(message) => entry.error = Some(message),
            }
            entry.loaded
        };
        self.changed();
        // Desativado ou bloqueado (kill switch) enquanto carregava: descarrega de novo, para o estado
        // seguir a configuração e o catálogo.
        if loaded {
            let blocked = lock(&self.state).blocked.contains(id);
            if blocked || !self.enabled_ids().iter().any(|enabled| enabled == id) {
                self.unload(id);
                if blocked {
                    if let Some(entry) = lock(&self.state).entries.get_mut(id) {
                        entry.error = Some(BLOCKED.into());
                    }
                    self.changed();
                }
                return false;
            }
        }
        loaded
    }

    async fn load_remote(&self, id: &str, manifest: &Value, dir: &Path) -> Result<(Vec<(String, String)>, usize), String> {
        let file = dir.join("main.js");
        let size = fs::metadata(&file).map_err(|error| format!("não foi possível ler main.js: {error}"))?.len();
        if size > MAX_CODE_BYTES {
            return Err("main.js grande demais (limite de 5 MB)".into());
        }
        let code = fs::read_to_string(&file).map_err(|error| format!("não foi possível ler main.js: {error}"))?;
        self.wait_ready().await?;
        let generation = self.generation.load(Ordering::SeqCst);
        let reply = self.request("load", json!({ "pluginId": id, "manifest": manifest, "code": code, "appVersion": self.app_version }), self.timeouts.load).await;
        match reply {
            Ok(value) => Ok((parse_commands(value.get("commands")), value.get("processors").and_then(Value::as_u64).unwrap_or(0) as usize)),
            Err(failure) => {
                // O `onload` pode ter deixado algo pela metade na página.
                self.send_unload(id);
                if failure.timed_out() {
                    match self.recover(id, generation).await {
                        Recovery::Alive => {}
                        Recovery::Restarted => return Err(FAULTY.into()),
                        // Outra recuperação já trocou a janela: este plugin não é culpado, só perdeu a carga.
                        Recovery::AlreadyRestarted => return Err(RESTARTED.into()),
                    }
                }
                Err(failure.into_message())
            }
        }
    }

    pub fn unload(&self, id: &str) {
        let was_loaded = {
            let mut state = lock(&self.state);
            match state.entries.get_mut(id) {
                Some(entry) => {
                    let was = entry.loaded;
                    (entry.loaded, entry.processors) = (false, 0);
                    entry.commands.clear();
                    was
                }
                None => false,
            }
        };
        if was_loaded {
            self.send_unload(id);
            self.changed();
        }
    }

    pub fn unload_all(&self) {
        let ids: Vec<String> = lock(&self.state).entries.keys().cloned().collect();
        for id in ids {
            self.unload(&id);
        }
    }

    fn send_unload(&self, id: &str) {
        if *self.ready.borrow() {
            self.env.send(&json!({ "type": "unload", "pluginId": id }));
        }
    }

    pub async fn enable(&self, id: &str) -> Result<Vec<Value>, String> {
        if !manifest::valid_id(id) {
            return Err(format!("id inválido: {id}"));
        }
        self.clear_fault(id);
        let mut ids = self.enabled_ids();
        if !ids.iter().any(|enabled| enabled == id) {
            ids.push(id.to_string());
            self.env.set_enabled_plugins(ids)?;
        }
        if !self.restricted() {
            self.load(id).await;
        }
        Ok(self.list())
    }

    /// Perdoa um plugin que travou a página (o usuário ativou de novo ou instalou outra versão).
    pub fn clear_fault(&self, id: &str) {
        lock(&self.state).faulty.remove(id);
    }

    pub fn disable(&self, id: &str) -> Result<Vec<Value>, String> {
        let ids: Vec<String> = self.enabled_ids().into_iter().filter(|enabled| enabled != id).collect();
        self.env.set_enabled_plugins(ids)?;
        self.unload(id);
        Ok(self.list())
    }

    /// Descarrega tudo e carrega de novo (após instalar/atualizar ou trocar o modo restrito).
    /// Se a página parou de responder, a janela é recriada.
    pub async fn reload(&self) -> Vec<Value> {
        let _one_at_a_time = self.reloading.lock().await;
        if lock(&self.state).stuck {
            self.close_page();
        }
        self.unload_all();
        self.scan();
        self.load_enabled().await;
        self.list()
    }

    /// Destrói a janela dos plugins: nada continua carregado e os pedidos em andamento falham.
    pub fn close_page(&self) {
        self.reset_page_state();
        self.ready.send_replace(false);
        self.env.close_page();
        self.changed();
    }

    /// A página carregou: do ponto de vista dela nenhum plugin está carregado.
    pub fn page_ready(&self) {
        self.reset_page_state();
        self.ready.send_replace(true);
        self.changed();
    }

    fn reset_page_state(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let mut state = lock(&self.state);
        state.stuck = false;
        for entry in state.entries.values_mut() {
            // `loading` fica como está: uma carga em andamento (que esperava a página) termina sozinha.
            (entry.loaded, entry.processors) = (false, 0);
            entry.commands.clear();
        }
        // Soltar os remetentes faz os pedidos em andamento falharem na hora.
        lock(&self.pending).clear();
    }

    async fn wait_ready(&self) -> Result<(), String> {
        if *self.ready.borrow() {
            return Ok(());
        }
        self.env.ensure_page();
        let mut ready = self.ready.subscribe();
        let waited = tokio::time::timeout(self.timeouts.page, ready.wait_for(|ready| *ready)).await;
        match waited {
            Ok(Ok(_)) => Ok(()),
            _ => Err("a janela dos plugins não abriu".into()),
        }
    }

    /// Kill switch: ids do catálogo que não podem rodar.
    pub fn set_blocked(&self, ids: &[String]) {
        let unloaded: Vec<String> = {
            let mut state = lock(&self.state);
            state.blocked = ids.iter().cloned().collect();
            let blocked: Vec<String> = state.blocked.iter().cloned().collect();
            blocked.into_iter().filter(|id| state.entries.get(id).is_some_and(|entry| entry.loaded)).collect()
        };
        for id in &unloaded {
            self.unload(id);
            if let Some(entry) = lock(&self.state).entries.get_mut(id) {
                entry.error = Some(BLOCKED.into());
            }
        }
        self.changed();
    }

    /* ---------- pedidos à página ---------- */

    async fn request(&self, kind: &str, mut message: Value, timeout: Duration) -> Result<Value, Failure> {
        let id = self.next_request.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        lock(&self.pending).insert(id, sender);
        message["type"] = json!(kind);
        message["reqId"] = json!(id);
        self.env.send(&message);
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => result.map_err(Failure::Error),
            Ok(Err(_)) => Err(Failure::Error("a janela dos plugins foi reiniciada".into())),
            Err(_) => {
                lock(&self.pending).remove(&id);
                lock(&self.state).stuck = true;
                Err(Failure::Timeout(format!("sem resposta em {}", describe(timeout))))
            }
        }
    }

    /// Resposta da página a um pedido (`plugin_host_reply`). Resposta tardia é ignorada.
    pub fn reply(&self, id: u64, ok: bool, value: Value) {
        if let Some(sender) = lock(&self.pending).remove(&id) {
            let result = if ok { Ok(value) } else { Err(error_text(&value)) };
            let _ = sender.send(result);
        }
    }

    /* ---------- o que os plugins fazem ---------- */

    /// Encadeia os processadores de texto na ordem de carregamento, cada plugin com prazo próprio.
    /// Falha ou prazo estourado num plugin: o texto segue intacto e o erro fica no plugin.
    pub async fn process_text(&self, text: String, ctx: Value) -> String {
        let ids: Vec<String> = {
            let state = lock(&self.state);
            state.entries.iter().filter(|(_, entry)| entry.loaded && entry.processors > 0).map(|(id, _)| id.clone()).collect()
        };
        let mut out = text;
        let started = Instant::now();
        for id in ids {
            // Além do prazo de cada plugin, a cadeia toda tem um orçamento: o que sobrar fica para o próximo ditado.
            let Some(remaining) = self.timeouts.process_total.checked_sub(started.elapsed()).filter(|left| !left.is_zero()) else { break };
            let generation = self.generation.load(Ordering::SeqCst);
            match self.request("process", json!({ "pluginId": id, "text": out, "ctx": ctx }), self.timeouts.process.min(remaining)).await {
                Ok(value) => {
                    if let Some(text) = value.get("text").and_then(Value::as_str) {
                        out = text.to_string();
                    }
                }
                Err(failure) => {
                    let timed_out = failure.timed_out();
                    self.fail(&id, &failure.into_message());
                    // Página presa: recriada em segundo plano; os plugins que faltam ficam para o próximo ditado.
                    if timed_out {
                        match self.recover(&id, generation).await {
                            Recovery::Alive => {}
                            Recovery::Restarted => {
                                self.reload_later();
                                break;
                            }
                            Recovery::AlreadyRestarted => break,
                        }
                    }
                }
            }
        }
        out
    }

    /// Um pedido ao plugin `culprit` ficou sem resposta. Se a página também não responde a um `ping`,
    /// ela está presa num laço de algum plugin (nada de JavaScript roda enquanto isso): a janela é
    /// recriada e o plugin fica de fora.
    ///
    /// A culpa é **heurística**: a página é uma só e os plugins rodam um de cada vez, então quem estava
    /// esperando resposta quando ela travou parece culpado. Por isso as recuperações são serializadas e
    /// `generation` (a geração da janela quando o pedido saiu) evita culpar quem só esperava numa janela
    /// que outra recuperação já recriou.
    async fn recover(&self, culprit: &str, generation: u64) -> Recovery {
        let _one_at_a_time = self.recovering.lock().await;
        if self.generation.load(Ordering::SeqCst) != generation {
            return Recovery::AlreadyRestarted;
        }
        if self.request("ping", json!({}), self.timeouts.ping).await.is_ok() {
            return Recovery::Alive;
        }
        eprintln!("[plugins] a janela dos plugins parou de responder; recriando e deixando {culprit} de fora");
        lock(&self.state).faulty.insert(culprit.to_string());
        self.close_page();
        if let Some(entry) = lock(&self.state).entries.get_mut(culprit) {
            entry.error = Some(FAULTY.into());
        }
        self.restarts.fetch_add(1, Ordering::SeqCst);
        self.changed();
        Recovery::Restarted
    }

    /// Recarrega os plugins ativos em segundo plano (depois de a janela ser recriada).
    fn reload_later(&self) {
        if let Some(host) = self.me.upgrade() {
            tokio::spawn(async move {
                host.reload().await;
            });
        }
    }

    /// Avisa os plugins de um evento do app.
    pub fn dispatch(&self, event: &str, payload: Value) {
        if !EVENTS.contains(&event) || !*self.ready.borrow() {
            return;
        }
        if !lock(&self.state).entries.values().any(|entry| entry.loaded) {
            return;
        }
        self.env.send(&json!({ "type": "dispatch", "event": event, "payload": payload }));
    }

    /// Roda um comando do plugin (botão da aba Plugins ou item da bandeja).
    pub async fn run_command(&self, plugin_id: &str, command_id: &str) -> Result<(), String> {
        let exists = lock(&self.state).entries.get(plugin_id).is_some_and(|entry| entry.loaded && entry.commands.iter().any(|(id, _)| id == command_id));
        if !exists {
            return Err("comando não encontrado".into());
        }
        let generation = self.generation.load(Ordering::SeqCst);
        match self.request("run-command", json!({ "pluginId": plugin_id, "commandId": command_id }), self.timeouts.command).await {
            Ok(_) => Ok(()),
            Err(failure) => {
                let timed_out = failure.timed_out();
                let message = failure.into_message();
                self.fail(plugin_id, &message);
                if timed_out {
                    match self.recover(plugin_id, generation).await {
                        Recovery::Alive => {}
                        Recovery::Restarted => {
                            self.reload_later();
                            return Err(FAULTY.into());
                        }
                        Recovery::AlreadyRestarted => return Err(RESTARTED.into()),
                    }
                }
                Err(message)
            }
        }
    }

    /// Erro em tempo de execução: registra e mostra, mas mantém o plugin carregado.
    pub fn fail(&self, plugin_id: &str, message: &str) {
        eprintln!("[plugin {plugin_id}] {message}");
        if let Some(entry) = lock(&self.state).entries.get_mut(plugin_id) {
            entry.error = Some(message.to_string());
        }
        self.changed();
    }

    /// A página informa os comandos e processadores atuais de um plugin.
    pub fn plugin_state(&self, plugin_id: &str, commands: Vec<(String, String)>, processors: usize) {
        {
            let mut state = lock(&self.state);
            let Some(entry) = state.entries.get_mut(plugin_id).filter(|entry| entry.loaded) else { return };
            if entry.commands == commands && entry.processors == processors {
                return;
            }
            (entry.commands, entry.processors) = (commands, processors);
        }
        self.changed();
    }

    /// `notify` do plugin: toast na janela principal.
    pub fn notify(&self, plugin_id: &str, message: &str) {
        let name = {
            let state = lock(&self.state);
            let Some(entry) = state.entries.get(plugin_id).filter(|entry| entry.loaded || entry.loading) else { return };
            entry.manifest.as_ref().and_then(|manifest| manifest["name"].as_str()).unwrap_or(plugin_id).to_string()
        };
        self.env.notice(json!({ "pluginId": plugin_id, "name": name, "message": message }));
    }

    /// `app.getSettings()` do plugin: só as configurações seguras.
    pub fn get_settings(&self) -> Value {
        let settings = self.env.settings();
        let mut out = serde_json::Map::new();
        for key in SAFE_SETTINGS {
            if let Some(value) = settings.get(key) {
                out.insert(key.to_string(), value.clone());
            }
        }
        Value::Object(out)
    }

    /* ---------- dados do plugin ---------- */

    fn known_plugin(&self, plugin_id: &str) -> Result<(), String> {
        let known = manifest::valid_id(plugin_id) && lock(&self.state).entries.get(plugin_id).is_some_and(|entry| entry.loaded || entry.loading);
        if known { Ok(()) } else { Err("plugin desconhecido".into()) }
    }

    fn data_file(&self, plugin_id: &str) -> PathBuf {
        self.data_dir.join(format!("{plugin_id}.json"))
    }

    /// `loadData`: `plugin-data/<id>.json`, ou `null` se não existir ou estiver corrompido.
    pub fn load_data(&self, plugin_id: &str) -> Result<Value, String> {
        self.known_plugin(plugin_id)?;
        Ok(fs::read_to_string(self.data_file(plugin_id)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or(Value::Null))
    }

    /// `saveData`: isolado por plugin e sobrevive a atualizações dele.
    pub fn save_data(&self, plugin_id: &str, data: &Value) -> Result<(), String> {
        self.known_plugin(plugin_id)?;
        let text = serde_json::to_string_pretty(data).map_err(|error| error.to_string())?;
        if text.len() > MAX_DATA_BYTES {
            return Err("dados grandes demais (limite de 5 MB)".into());
        }
        fs::create_dir_all(&self.data_dir).map_err(|error| error.to_string())?;
        let (file, temp) = (self.data_file(plugin_id), self.data_dir.join(format!("{plugin_id}.json.tmp")));
        fs::write(&temp, text).map_err(|error| error.to_string())?;
        fs::rename(&temp, &file).map_err(|error| error.to_string())
    }

    /* ---------- lista ---------- */

    pub fn list(&self) -> Vec<Value> {
        let enabled = self.enabled_ids();
        let state = lock(&self.state);
        state
            .entries
            .iter()
            .map(|(id, entry)| {
                json!({
                    "id": id,
                    "manifest": entry.manifest,
                    "enabled": enabled.contains(id),
                    "loaded": entry.loaded,
                    "error": entry.error,
                    "needsUpdate": entry.needs_update,
                    "commands": entry.commands.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect::<Vec<_>>(),
                })
            })
            .collect()
    }

    /// Comandos dos plugins carregados (submenu da bandeja).
    pub fn commands(&self) -> Vec<CommandInfo> {
        let state = lock(&self.state);
        let mut out = Vec::new();
        for (plugin_id, entry) in &state.entries {
            if !entry.loaded {
                continue;
            }
            let plugin_name = entry.manifest.as_ref().and_then(|manifest| manifest["name"].as_str()).unwrap_or(plugin_id);
            for (id, name) in &entry.commands {
                out.push(CommandInfo { plugin_id: plugin_id.clone(), id: id.clone(), name: name.clone(), plugin_name: plugin_name.to_string() });
            }
        }
        out
    }

    fn changed(&self) {
        self.env.changed(self.commands());
    }
}

/// Lê e valida o manifest de uma pasta: `(manifest, erro, precisa de atualização)`.
/// Um plugin da API antiga mantém o manifest (para aparecer com nome e versão) mas não carrega.
fn read_manifest(dir: &Path, name: &str, app_version: &str) -> (Option<Value>, Option<String>, bool) {
    let parsed = fs::read_to_string(dir.join("manifest.json"))
        .map_err(|error| error.to_string())
        .and_then(|text| serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).map_err(|error| error.to_string()))
        .and_then(|manifest| manifest::validate_manifest(&manifest, Some(name), app_version).map(|()| manifest));
    match parsed {
        Err(error) => (None, Some(error), false),
        Ok(manifest) => match manifest::check_api_version(&manifest) {
            Ok(()) => (Some(manifest), None, false),
            Err(error) => (Some(manifest), Some(error), true),
        },
    }
}

fn parse_commands(value: Option<&Value>) -> Vec<(String, String)> {
    let Some(Value::Array(items)) = value else { return Vec::new() };
    items
        .iter()
        .filter_map(|item| {
            let id = item.get("id")?.as_str()?.to_string();
            let name = item.get("name").and_then(Value::as_str).unwrap_or(&id).to_string();
            Some((id, name))
        })
        .collect()
}

/// O que a recuperação de uma janela sem resposta fez.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Recovery {
    /// A página respondeu ao ping: era só um plugin lento.
    Alive,
    /// A página estava presa: foi recriada e o culpado ficou de fora.
    Restarted,
    /// Outra recuperação já recriou a janela depois que este pedido saiu: ninguém é culpado aqui.
    AlreadyRestarted,
}

/// Por que um pedido à página falhou.
enum Failure {
    /// Sem resposta no prazo.
    Timeout(String),
    /// A página respondeu com erro (ou foi reiniciada).
    Error(String),
}

impl Failure {
    fn timed_out(&self) -> bool {
        matches!(self, Failure::Timeout(_))
    }

    fn into_message(self) -> String {
        match self {
            Failure::Timeout(message) | Failure::Error(message) => message,
        }
    }
}

fn error_text(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), str::to_string)
}

fn describe(timeout: Duration) -> String {
    if timeout.subsec_millis() == 0 { format!("{} s", timeout.as_secs()) } else { format!("{} ms", timeout.as_millis()) }
}
