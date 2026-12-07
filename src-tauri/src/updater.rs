// Atualização do app, porte de `src/main/updater.js` sobre o `tauri-plugin-updater`.
//
// Mesmos estados e eventos do Electron: `update:status` com `{state, version, percent, error}`
// (`unsupported | idle | checking | latest | available | downloading | downloaded | error`) e
// `update:notice` com `{kind: 'downloaded' | 'latest' | 'error', ...status}`. Discreto: acha a
// versão nova, baixa em segundo plano (a assinatura minisign é conferida no fim do download) e
// só instala quando o usuário pede ("Reiniciar e instalar"). O instalador roda em modo silencioso
// (`/S`) e reabre o app (`/R`).
//
// O manifesto é o `latest.json` do GitHub Releases (endpoint no `tauri.conf.json`). Só em builds de
// debug a variável `SPEAKTOALL_UPDATE_URL` troca o endpoint, para testar com um servidor local.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{async_runtime::JoinHandle, AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_updater::{Update, UpdaterExt};
use url::Url;

use crate::lock;

/// Intervalo entre as checagens silenciosas (6 h, como no Electron).
pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// Estado para a tela de Configurações (`update:status`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Status {
    pub state: &'static str,
    pub version: Option<String>,
    pub percent: u8,
    pub error: Option<String>,
}

impl Status {
    fn new(state: &'static str) -> Self {
        Status { state, version: None, percent: 0, error: None }
    }
}

struct Inner {
    status: Status,
    /// A checagem em andamento foi pedida pelo usuário (sempre dá retorno, mesmo sem versão nova).
    manual: bool,
    found: Option<Update>,
    bytes: Option<Vec<u8>>,
    timer: Option<JoinHandle<()>>,
}

pub struct UpdateService<R: Runtime> {
    app: AppHandle<R>,
    endpoint: Option<Url>,
    inner: Mutex<Inner>,
}

impl<R: Runtime> UpdateService<R> {
    /// `enabled` é falso fora do app empacotado (`cargo run`), como o `app.isPackaged` do Electron.
    /// `endpoint` troca o endereço do manifesto (testes).
    pub fn new(app: AppHandle<R>, enabled: bool, endpoint: Option<Url>) -> Arc<Self> {
        let status = Status::new(if enabled { "idle" } else { "unsupported" });
        Arc::new(UpdateService { app, endpoint, inner: Mutex::new(Inner { status, manual: false, found: None, bytes: None, timer: None }) })
    }

    pub fn status(&self) -> Status {
        lock(&self.inner).status.clone()
    }

    fn enabled(&self) -> bool {
        self.status().state != "unsupported"
    }

    fn set(&self, patch: impl FnOnce(&mut Status)) {
        let status = {
            let mut inner = lock(&self.inner);
            patch(&mut inner.status);
            inner.status.clone()
        };
        let _ = self.app.emit("update:status", &status);
    }

    /// Aviso ao usuário: só para a checagem manual (e o "pronto" sempre, como no Electron).
    fn notify(&self, kind: &str) {
        let mut payload = serde_json::to_value(self.status()).unwrap_or(Value::Null);
        payload["kind"] = json!(kind);
        let _ = self.app.emit("update:notice", payload);
    }

    fn notify_manual(&self, kind: &str) {
        let manual = std::mem::take(&mut lock(&self.inner).manual);
        if manual {
            self.notify(kind);
        }
    }

    /// Checagem silenciosa no início e a cada 6 h; desligável em `autoCheckUpdates`.
    pub fn schedule(self: &Arc<Self>, on: bool) {
        if let Some(timer) = lock(&self.inner).timer.take() {
            timer.abort();
        }
        if !on || !self.enabled() {
            return;
        }
        let service = self.clone();
        let handle = tauri::async_runtime::spawn(async move {
            loop {
                service.check(false).await;
                tokio::time::sleep(CHECK_INTERVAL).await;
            }
        });
        lock(&self.inner).timer = Some(handle);
    }

    pub fn stop(&self) {
        if let Some(timer) = lock(&self.inner).timer.take() {
            timer.abort();
        }
    }

    /// Procura uma versão nova; se achar, baixa direto em segundo plano.
    pub async fn check(self: &Arc<Self>, manual: bool) -> Status {
        if !self.enabled() {
            return self.status();
        }
        let current = self.status().state;
        if ["checking", "downloading", "downloaded"].contains(&current) {
            if manual && current == "downloaded" {
                self.notify("downloaded");
            }
            return self.status();
        }
        lock(&self.inner).manual = manual;
        self.set(|s| {
            s.state = "checking";
            s.error = None;
        });
        match self.find().await {
            Ok(None) => {
                self.set(|s| s.state = "latest");
                self.notify_manual("latest");
            }
            Ok(Some(update)) => {
                let version = update.version.clone();
                lock(&self.inner).found = Some(update);
                lock(&self.inner).manual = false;
                self.set(|s| {
                    s.state = "available";
                    s.version = Some(version);
                });
                return self.download().await;
            }
            Err(error) => {
                self.set(|s| {
                    s.state = "error";
                    s.error = Some(error);
                });
                self.notify_manual("error");
            }
        }
        self.status()
    }

    async fn find(&self) -> Result<Option<Update>, String> {
        let mut builder = self.app.updater_builder();
        if let Some(url) = &self.endpoint {
            builder = builder.endpoints(vec![url.clone()]).map_err(|e| e.to_string())?;
        }
        builder.build().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())
    }

    /// Baixa a versão achada (e confere a assinatura). Não faz nada fora do estado `available`.
    pub async fn download(self: &Arc<Self>) -> Status {
        let found = {
            let inner = lock(&self.inner);
            if inner.status.state != "available" {
                return inner.status.clone();
            }
            inner.found.clone()
        };
        let Some(update) = found else { return self.status() };
        self.set(|s| {
            s.state = "downloading";
            s.percent = 0;
        });
        let mut received: u64 = 0;
        let mut last: u8 = 0;
        let this = self.clone();
        let result = update
            .download(
                move |chunk, total| {
                    received += chunk as u64;
                    if let Some(total) = total.filter(|t| *t > 0) {
                        let percent = ((received * 100) / total).min(100) as u8;
                        if percent != last {
                            last = percent;
                            this.set(|s| s.percent = percent);
                        }
                    }
                },
                || {},
            )
            .await;
        match result {
            Ok(bytes) => {
                lock(&self.inner).bytes = Some(bytes);
                self.set(|s| {
                    s.state = "downloaded";
                    s.percent = 100;
                });
                self.notify("downloaded");
            }
            Err(error) => {
                self.set(|s| {
                    s.state = "error";
                    s.error = Some(error.to_string());
                });
                self.notify("error");
            }
        }
        self.status()
    }

    /// Roda o instalador baixado em silêncio. No Windows o app sai e o instalador o reabre.
    pub fn install(&self) -> Result<(), String> {
        let (update, bytes) = {
            let inner = lock(&self.inner);
            if inner.status.state != "downloaded" {
                return Ok(());
            }
            (inner.found.clone(), inner.bytes.clone())
        };
        let (Some(update), Some(bytes)) = (update, bytes) else { return Ok(()) };
        update.install(bytes).map_err(|error| {
            let message = error.to_string();
            self.set(|s| {
                s.state = "error";
                s.error = Some(message.clone());
            });
            message
        })
    }
}

/// Endereço do manifesto trocado por `SPEAKTOALL_UPDATE_URL`: só em builds de debug.
pub fn endpoint_override() -> Option<Url> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var("SPEAKTOALL_UPDATE_URL").ok().and_then(|text| Url::parse(&text).ok())
}

/// O app instalado (release) ou o debug com o endereço trocado conseguem atualizar.
pub fn supported() -> bool {
    !cfg!(debug_assertions) || endpoint_override().is_some()
}

// Comandos IPC (`update:status`, `update:check`, `update:download`, `update:install`).

fn service<R: Runtime>(app: &AppHandle<R>) -> Arc<UpdateService<R>> {
    app.state::<Arc<UpdateService<R>>>().inner().clone()
}

#[tauri::command]
pub async fn update_status<R: Runtime>(app: AppHandle<R>) -> Result<Status, String> {
    Ok(service(&app).status())
}

/// Não espera o download terminar: o progresso chega por `update:status`.
#[tauri::command]
pub async fn update_check<R: Runtime>(app: AppHandle<R>) -> Result<Status, String> {
    let service = service(&app);
    let status = service.status();
    tauri::async_runtime::spawn(async move { service.check(true).await });
    Ok(status)
}

#[tauri::command]
pub async fn update_download<R: Runtime>(app: AppHandle<R>) -> Result<Status, String> {
    let service = service(&app);
    let status = service.status();
    tauri::async_runtime::spawn(async move { service.download().await });
    Ok(status)
}

#[tauri::command]
pub async fn update_install<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    service(&app).install()
}
