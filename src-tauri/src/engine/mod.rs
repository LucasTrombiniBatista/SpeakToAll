// Motor de reconhecimento: faster-whisper (CTranslate2) rodando num Python embutido.
//
// Porte de `test/reference/engine.js` (decisão D2: o motor continua Python e o protocolo com o
// `server.py` não muda). Instala o runtime e os modelos, mantém o servidor local "quente"
// para o ditado e transcreve arquivos longos num processo à parte.
//
// Por que não o whisper.cpp: no Windows 11 com o Controle Inteligente de Aplicativos ligado, o
// whisper-server.exe (sem assinatura) é bloqueado. O python.exe oficial é assinado e o
// ctranslate2.dll é liberado pela reputação do arquivo (ver docs/arquitetura.md).
//
// Divisão: `download` (instalação), `server` (processos e transcrição), `hardware` (CPU/RAM e
// modelo recomendado). Este módulo guarda o estado compartilhado, os caminhos e o `status`.

pub mod download;
pub mod hardware;
pub mod job;
pub mod server;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use regex::Regex;
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::lock;

/// Runtime publicado pelo workflow fw-runtime.yml; subir a versão faz o app baixá-lo de novo uma vez.
pub const RUNTIME_VERSION: &str = "v1";
pub const RUNTIME_URL: &str =
    "https://github.com/LucasTrombiniBatista/SpeakToAll/releases/download/fw-runtime-v1/sta-fw-runtime-win64.zip";
pub const RUNTIME_MB: u64 = 96;
/// Zip local no lugar do download do runtime (testar antes de publicar), como no JS.
pub const RUNTIME_ZIP_VAR: &str = "STA_FW_RUNTIME_ZIP";
const HUGGING_FACE: &str = "https://huggingface.co";

/// Código de saída do Windows quando uma política de integridade bloqueia um executável
/// (`STATUS_SYSTEM_INTEGRITY_POLICY_VIOLATION`). Não deveria acontecer com o python.exe assinado.
pub const BLOCKED_BY_POLICY: u32 = 0xC0E9_0002;
/// `EngineError::code` do bloqueio acima.
pub const BLOCKED_BY_POLICY_CODE: &str = "BLOCKED_BY_POLICY";

/// Um modelo instalável. Os ids são os de antes (ficam salvos em settings.json); os arquivos são CTranslate2.
pub struct ModelSpec {
    pub id: &'static str,
    pub repo: &'static str,
    pub size_mb: u64,
    pub recommended: bool,
}

pub const MODELS: [ModelSpec; 5] = [
    ModelSpec { id: "tiny", repo: "Systran/faster-whisper-tiny", size_mb: 75, recommended: false },
    ModelSpec { id: "base", repo: "Systran/faster-whisper-base", size_mb: 145, recommended: false },
    ModelSpec { id: "small", repo: "Systran/faster-whisper-small", size_mb: 464, recommended: true },
    ModelSpec { id: "medium-q5_0", repo: "Systran/faster-whisper-medium", size_mb: 1530, recommended: false },
    ModelSpec { id: "large-v3-turbo-q5_0", repo: "mobiuslabsgmbh/faster-whisper-large-v3-turbo", size_mb: 1620, recommended: false },
];

pub fn model_spec(id: &str) -> Option<&'static ModelSpec> {
    MODELS.iter().find(|model| model.id == id)
}

/// Erro do motor. `code` marca os casos que a interface trata à parte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineError {
    pub message: String,
    pub code: Option<&'static str>,
}

impl EngineError {
    fn new(message: impl Into<String>) -> Self {
        EngineError { message: message.into(), code: None }
    }
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl From<EngineError> for String {
    fn from(error: EngineError) -> String {
        error.message
    }
}

/// Pastas do motor dentro da pasta de dados (as mesmas do Electron).
#[derive(Clone, Debug)]
pub struct Paths {
    pub bin: PathBuf,
    pub fw: PathBuf,
    pub models: PathBuf,
    /// `server.py` empacotado com o app; quando existe, vale mais que o do runtime baixado
    /// (o protocolo viaja com a versão do app, sem baixar o runtime de novo).
    pub server_override: Option<PathBuf>,
}

impl Paths {
    pub fn new(data_dir: &Path) -> Paths {
        let bin = data_dir.join("bin");
        Paths { fw: bin.join("fw"), models: data_dir.join("models"), bin, server_override: None }
    }

    pub fn python(&self) -> PathBuf {
        self.fw.join("python").join("python.exe")
    }

    pub fn server(&self) -> PathBuf {
        match &self.server_override {
            Some(path) if path.is_file() => path.clone(),
            _ => self.fw.join("server.py"),
        }
    }

    pub fn model_dir(&self, id: &str) -> PathBuf {
        self.models.join(format!("fw-{id}"))
    }

    /// Runtime completo: versão certa, python e servidor presentes.
    pub fn runtime_ok(&self) -> bool {
        runtime_dir_ok(&self.fw)
    }

    /// Pasta de trabalho da instalação do runtime: o zip é extraído aqui e só vira `fw` inteiro.
    pub fn fw_staging(&self) -> PathBuf {
        self.bin.join("fw.tmp")
    }

    /// A pasta do modelo só conta como pronta com o `model.bin` (o último arquivo baixado) e o `config.json`.
    pub fn model_ok(&self, id: &str) -> bool {
        let dir = self.model_dir(id);
        dir.join("model.bin").exists() && dir.join("config.json").exists()
    }
}

/// `dir` tem um runtime completo: versão certa, python e servidor.
pub(crate) fn runtime_dir_ok(dir: &Path) -> bool {
    let version = fs::read_to_string(dir.join("VERSION")).map(|text| text.trim() == RUNTIME_VERSION).unwrap_or(false);
    version && dir.join("python").join("python.exe").exists() && dir.join("server.py").exists()
}

/// De onde vêm os downloads. Em produção são os endereços oficiais; os testes apontam para um servidor falso.
#[derive(Clone, Debug)]
pub struct Sources {
    pub runtime_url: String,
    pub runtime_zip: Option<PathBuf>,
    pub hugging_face: String,
}

impl Sources {
    /// Endereços oficiais, com `STA_FW_RUNTIME_ZIP` lido do ambiente.
    pub fn official() -> Sources {
        Sources {
            runtime_url: RUNTIME_URL.into(),
            runtime_zip: std::env::var_os(RUNTIME_ZIP_VAR).filter(|value| !value.is_empty()).map(PathBuf::from),
            hugging_face: HUGGING_FACE.into(),
        }
    }
}

/// Pedido de cancelamento que vale para qualquer tarefa assíncrona que o escute.
#[derive(Clone)]
pub struct Cancel(Arc<watch::Sender<bool>>);

impl Cancel {
    pub fn new() -> Cancel {
        Cancel(Arc::new(watch::channel(false).0))
    }

    pub fn cancel(&self) {
        self.0.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }

    /// Resolve quando alguém cancelar (na hora, se já foi cancelado).
    pub async fn cancelled(&self) {
        let mut receiver = self.0.subscribe();
        let _ = receiver.wait_for(|cancelled| *cancelled).await;
    }
}

impl Default for Cancel {
    fn default() -> Self {
        Cancel::new()
    }
}

/// Recebe um evento para a interface (`engine:status`, `engine:progress`).
pub type Emitter = Arc<dyn Fn(Value) + Send + Sync>;

type InstallResult = Option<Result<(), String>>;

struct Install {
    result: watch::Receiver<InstallResult>,
    cancel: Cancel,
}

struct ServerEntry {
    /// Geração do `start` que subiu este processo.
    id: u64,
    port: u16,
    process: Arc<server::Managed>,
}

#[derive(Default)]
struct State {
    model: Option<String>,
    ready: bool,
    last_status: Option<Value>,
    generation: u64,
    server: Option<ServerEntry>,
    /// Todo processo filho vivo, para matar tudo ao sair do app.
    processes: Vec<Arc<server::Managed>>,
    install: Option<Install>,
    /// O comando de instalação (instala + grava o modelo + sobe o motor) está em andamento.
    install_command: bool,
}

pub struct Engine {
    paths: Paths,
    sources: Sources,
    http: reqwest::Client,
    /// Só para o servidor local: sem proxy.
    local: reqwest::Client,
    on_status: Emitter,
    on_progress: Emitter,
    state: Mutex<State>,
    /// Mata os processos do motor se o app morrer (Windows).
    job: Option<job::Job>,
    /// Contador do adiamento de reinícios (ver `debounce_restart`).
    restart_ticket: std::sync::atomic::AtomicU64,
}

/// Marca que o comando de instalação está em andamento; solta ao ser destruída.
pub struct InstallGuard(Arc<Engine>);

impl Drop for InstallGuard {
    fn drop(&mut self) {
        lock(&self.0.state).install_command = false;
    }
}

impl Engine {
    /// Prepara as pastas, apaga o whisper.cpp antigo e devolve o motor (parado). `model` é o
    /// modelo das configurações: o `status` já o informa antes de o motor subir.
    pub fn new(paths: Paths, sources: Sources, model: Option<String>, on_status: Emitter, on_progress: Emitter) -> Arc<Engine> {
        let _ = fs::create_dir_all(&paths.models);
        remove_legacy(&paths);
        // O download usa o proxy do sistema; o servidor local (127.0.0.1) nunca passa por proxy.
        let http = reqwest::Client::builder().connect_timeout(Duration::from_secs(30)).read_timeout(Duration::from_secs(60)).build().expect("não foi possível criar o cliente HTTP");
        let local = reqwest::Client::builder().no_proxy().build().expect("não foi possível criar o cliente HTTP");
        let state = State { model: model.filter(|model| !model.is_empty()), ..State::default() };
        Arc::new(Engine { paths, sources, http, local, on_status, on_progress, state: Mutex::new(state), job: job::Job::new(), restart_ticket: std::sync::atomic::AtomicU64::new(0) })
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    /// `{installed, ready, model}`.
    pub fn status(&self) -> Value {
        let (model, ready) = {
            let state = lock(&self.state);
            (state.model.clone(), state.ready)
        };
        let installed = self.paths.runtime_ok() && model.as_deref().is_some_and(|model| self.paths.model_ok(model));
        json!({ "installed": installed, "ready": ready, "model": model })
    }

    /// Avisa a interface, mas só quando o status mudou.
    fn emit_status(&self) {
        let status = self.status();
        {
            let mut state = lock(&self.state);
            if state.last_status.as_ref() == Some(&status) {
                return;
            }
            state.last_status = Some(status.clone());
        }
        (self.on_status)(status);
    }

    fn emit_progress(&self, stage: &str, percent: u64, total_mb: Option<u64>) {
        let mut payload = json!({ "stage": stage, "percent": percent });
        if let Some(total_mb) = total_mb {
            payload["totalMb"] = json!(total_mb);
        }
        (self.on_progress)(payload);
    }

    /// Há uma instalação (de runtime ou de modelo) acontecendo agora?
    pub fn is_installing(&self) -> bool {
        lock(&self.state).install.is_some()
    }

    /// Instalação ou comando de instalação em andamento: as mudanças de configuração não
    /// reiniciam o motor nesse intervalo (quem instala sobe o motor no fim).
    pub fn is_busy(&self) -> bool {
        let state = lock(&self.state);
        state.install.is_some() || state.install_command
    }

    /// Reserva o comando de instalação; `None` se já há um em andamento.
    pub fn begin_install_command(self: &Arc<Self>) -> Option<InstallGuard> {
        let mut state = lock(&self.state);
        if state.install_command || state.install.is_some() {
            return None;
        }
        state.install_command = true;
        Some(InstallGuard(self.clone()))
    }

    /// Adia `action` por `delay`; uma nova chamada nesse intervalo cancela a anterior (quem digita o
    /// prompt inicial não deve gerar um python.exe por tecla). Não roda se houver instalação em curso.
    pub fn debounce_restart(self: &Arc<Self>, delay: std::time::Duration, action: impl FnOnce() + Send + 'static) {
        use std::sync::atomic::Ordering;
        let ticket = self.restart_ticket.fetch_add(1, Ordering::SeqCst) + 1;
        let engine = self.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(delay).await;
            if engine.restart_ticket.load(Ordering::SeqCst) == ticket && !engine.is_busy() {
                action();
            }
        });
    }

    /// Cancela o download em andamento (`engine:cancel`).
    pub fn cancel(&self) {
        if let Some(install) = &lock(&self.state).install {
            install.cancel.cancel();
        }
    }
}

/// Até a 0.1.11 o motor era o whisper.cpp: apaga o executável e os modelos ggml (centenas de MB a GB).
fn remove_legacy(paths: &Paths) {
    let remove = |path: &Path| {
        let result = if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
        if result.is_ok() {
            eprintln!("[engine] removido {}", path.display());
        }
    };
    if let Ok(entries) = fs::read_dir(&paths.bin) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == "whisper" || name.starts_with("whisper-old-") {
                remove(&entry.path());
            }
        }
    }
    let ggml = Regex::new(r"^ggml-.*\.bin(\.part)?$").expect("expressão regular fixa e válida");
    if let Ok(entries) = fs::read_dir(&paths.models) {
        for entry in entries.flatten() {
            if ggml.is_match(&entry.file_name().to_string_lossy()) {
                remove(&entry.path());
            }
        }
    }
}

/// Desliga a janela de console do processo filho (o motor roda escondido).
pub(crate) fn no_window(command: &mut tokio::process::Command) {
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    #[cfg(not(windows))]
    let _ = command;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todo_modelo_tem_repositorio_ctranslate2_e_o_small_e_o_recomendado() {
        for model in &MODELS {
            assert!(model.repo.contains("faster-whisper"), "{}", model.id);
        }
        let recommended: Vec<_> = MODELS.iter().filter(|model| model.recommended).map(|model| model.id).collect();
        assert_eq!(recommended, ["small"]);
        assert_eq!(model_spec("tiny").unwrap().size_mb, 75);
        assert!(model_spec("inexistente").is_none());
    }

    #[tokio::test]
    async fn reinicios_seguidos_viram_um_so() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(Paths::new(dir.path()), Sources::official(), None, Arc::new(|_| {}), Arc::new(|_| {}));
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for _ in 0..5 {
            let runs = runs.clone();
            engine.debounce_restart(std::time::Duration::from_millis(100), move || {
                runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            });
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
        // Durante uma instalação o reinício é descartado.
        let _guard = engine.begin_install_command().unwrap();
        let runs2 = runs.clone();
        engine.debounce_restart(std::time::Duration::from_millis(10), move || {
            runs2.fetch_add(10, std::sync::atomic::Ordering::SeqCst);
        });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn codigo_de_bloqueio_e_o_status_system_integrity_policy_violation() {
        assert_eq!(BLOCKED_BY_POLICY, 3_236_495_362);
    }

    #[test]
    fn runtime_e_modelo_so_contam_completos() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        assert!(!paths.runtime_ok());
        fs::create_dir_all(paths.fw.join("python")).unwrap();
        fs::write(paths.python(), b"").unwrap();
        fs::write(paths.fw.join("server.py"), b"").unwrap();
        assert!(!paths.runtime_ok(), "sem VERSION");
        fs::write(paths.fw.join("VERSION"), "v0\n").unwrap();
        assert!(!paths.runtime_ok(), "versão antiga");
        fs::write(paths.fw.join("VERSION"), "v1\r\n").unwrap();
        assert!(paths.runtime_ok());

        fs::create_dir_all(paths.model_dir("tiny")).unwrap();
        fs::write(paths.model_dir("tiny").join("config.json"), b"{}").unwrap();
        assert!(!paths.model_ok("tiny"), "sem model.bin");
        fs::write(paths.model_dir("tiny").join("model.bin"), b"x").unwrap();
        assert!(paths.model_ok("tiny"));
    }

    #[test]
    fn apaga_o_whisper_cpp_antigo_e_so_ele() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        fs::create_dir_all(paths.bin.join("whisper")).unwrap();
        fs::create_dir_all(paths.bin.join("whisper-old-1")).unwrap();
        fs::create_dir_all(paths.bin.join("fw")).unwrap();
        fs::create_dir_all(&paths.models).unwrap();
        for name in ["ggml-small.bin", "ggml-base.bin.part", "ggml-x.txt", "outro.bin"] {
            fs::write(paths.models.join(name), b"x").unwrap();
        }
        fs::create_dir_all(paths.model_dir("small")).unwrap();
        remove_legacy(&paths);
        assert!(!paths.bin.join("whisper").exists() && !paths.bin.join("whisper-old-1").exists());
        assert!(paths.bin.join("fw").exists());
        assert!(!paths.models.join("ggml-small.bin").exists() && !paths.models.join("ggml-base.bin.part").exists());
        assert!(paths.models.join("ggml-x.txt").exists() && paths.models.join("outro.bin").exists());
        assert!(paths.model_dir("small").exists());
    }
}
