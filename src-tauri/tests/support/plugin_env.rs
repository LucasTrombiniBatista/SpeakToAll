// Gerenciador de plugins com um `Env` falso (usado por plugins_host.rs e plugins_store.rs): nenhuma
// janela nem webview de verdade. O falso responde aos pedidos como a página responderia (ou demora, ou
// nem responde).
#![allow(dead_code)]

use std::{
    fs,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, OnceLock, Weak,
    },
    time::Duration,
};

use serde_json::{json, Value};
use speaktoall_lib::plugins::{
    host::{Env, PluginHost, Timeouts},
    CommandInfo,
};

/// O que a "página" faz com um pedido.
#[derive(Clone)]
pub enum Behavior {
    Reply(Result<Value, String>),
    After(Duration, Result<Value, String>),
    Silent,
}

pub type Responder = Box<dyn Fn(&Value) -> Behavior + Send + Sync>;

pub struct FakeEnv {
    pub settings: Mutex<Value>,
    pub sent: Mutex<Vec<Value>>,
    pub notices: Mutex<Vec<Value>>,
    pub commands: Mutex<Vec<CommandInfo>>,
    pub changes: AtomicUsize,
    pub ensures: AtomicUsize,
    pub closes: Arc<AtomicUsize>,
    pub host: OnceLock<Weak<PluginHost>>,
    pub responder: Mutex<Responder>,
    /// `ensure_page` faz a página "carregar" sozinha.
    pub auto_ready: bool,
}

pub fn default_responder() -> Responder {
    Box::new(|message| {
        Behavior::Reply(Ok(match message["type"].as_str().unwrap() {
            "load" => json!({ "commands": [], "processors": 0 }),
            "process" => json!({ "text": message["text"] }),
            _ => Value::Null,
        }))
    })
}

impl FakeEnv {
    pub fn new() -> Arc<FakeEnv> {
        Arc::new(FakeEnv {
            settings: Mutex::new(json!({ "enabledPlugins": [], "restrictedMode": false, "language": "pt", "aiApiKey": "segredo", "theme": "dark" })),
            sent: Mutex::default(),
            notices: Mutex::default(),
            commands: Mutex::default(),
            changes: AtomicUsize::new(0),
            ensures: AtomicUsize::new(0),
            closes: Arc::new(AtomicUsize::new(0)),
            host: OnceLock::new(),
            responder: Mutex::new(default_responder()),
            auto_ready: true,
        })
    }

    pub fn respond_with(&self, responder: impl Fn(&Value) -> Behavior + Send + Sync + 'static) {
        *self.responder.lock().unwrap() = Box::new(responder);
    }

    pub fn sent_of(&self, kind: &str) -> Vec<Value> {
        self.sent.lock().unwrap().iter().filter(|message| message["type"] == kind).cloned().collect()
    }

    pub fn enable_in_settings(&self, ids: &[&str]) {
        self.settings.lock().unwrap()["enabledPlugins"] = json!(ids);
    }
}

impl Env for FakeEnv {
    fn settings(&self) -> Value {
        self.settings.lock().unwrap().clone()
    }

    fn set_enabled_plugins(&self, ids: Vec<String>) -> Result<(), String> {
        self.settings.lock().unwrap()["enabledPlugins"] = json!(ids);
        Ok(())
    }

    fn ensure_page(&self) {
        self.ensures.fetch_add(1, Ordering::SeqCst);
        if self.auto_ready {
            let host = self.host.get().unwrap().clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                if let Some(host) = host.upgrade() {
                    host.page_ready();
                }
            });
        }
    }

    fn close_page(&self) {
        self.closes.fetch_add(1, Ordering::SeqCst);
    }

    fn send(&self, message: &Value) {
        self.sent.lock().unwrap().push(message.clone());
        let Some(id) = message["reqId"].as_u64() else { return };
        let behavior = (self.responder.lock().unwrap())(message);
        let host = self.host.get().unwrap().clone();
        std::thread::spawn(move || {
            let (delay, result) = match behavior {
                Behavior::Silent => return,
                Behavior::Reply(result) => (Duration::ZERO, result),
                Behavior::After(delay, result) => (delay, result),
            };
            std::thread::sleep(delay);
            if let Some(host) = host.upgrade() {
                match result {
                    Ok(value) => host.reply(id, true, value),
                    Err(message) => host.reply(id, false, json!(message)),
                }
            }
        });
    }

    fn notice(&self, notice: Value) {
        self.notices.lock().unwrap().push(notice);
    }

    fn changed(&self, commands: Vec<CommandInfo>) {
        self.changes.fetch_add(1, Ordering::SeqCst);
        *self.commands.lock().unwrap() = commands;
    }
}

pub struct Setup {
    pub dir: tempfile::TempDir,
    pub env: Arc<FakeEnv>,
    pub host: Arc<PluginHost>,
}

pub fn manifest(id: &str) -> Value {
    json!({ "id": id, "name": format!("Plugin {id}"), "version": "1.0.0", "minAppVersion": "0.1.0", "author": "t", "description": "d", "apiVersion": 2 })
}

pub fn write_plugin(dir: &std::path::Path, id: &str, manifest: &Value, code: &str) {
    let folder = dir.join("plugins").join(id);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("manifest.json"), serde_json::to_string(manifest).unwrap()).unwrap();
    fs::write(folder.join("main.js"), code).unwrap();
}

pub fn timeouts() -> Timeouts {
    Timeouts { process: Duration::from_millis(300), process_total: Duration::from_millis(800), load: Duration::from_millis(500), command: Duration::from_millis(500), page: Duration::from_secs(2), ping: Duration::from_millis(150) }
}

/// Pasta de dados com os plugins pedidos (todos válidos e da API 2) e o gerenciador já com o scan feito.
pub fn setup(ids: &[&str]) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    for id in ids {
        write_plugin(dir.path(), id, &manifest(id), "module.exports = () => class {}");
    }
    let env = FakeEnv::new();
    let host = PluginHost::new(env.clone(), dir.path(), "0.1.12", timeouts());
    env.host.set(Arc::downgrade(&host)).ok();
    host.scan();
    Setup { dir, env, host }
}

