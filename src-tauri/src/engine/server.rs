// Processos do motor: o servidor `server.py` mantido quente para o ditado (POST /inference) e o
// `server.py --file` sob demanda para arquivos longos (segmentos e progresso no stdout).
//
// Todo processo filho é dono de uma tarefa que espera a saída e atende o pedido de encerramento;
// `Engine::shutdown` mata todos ao sair do app.

use std::{
    ffi::OsString,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use regex::Regex;
use serde_json::{json, Map, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader},
    process::{ChildStderr, ChildStdout, Command},
    sync::watch,
};

use super::{hardware, job::Job, no_window, Cancel, Engine, EngineError, ServerEntry, BLOCKED_BY_POLICY, BLOCKED_BY_POLICY_CODE};
use crate::{js, lock, text};

/// Quanto o servidor pode levar para aceitar conexões (carregar o modelo na memória).
const START_TIMEOUT: Duration = Duration::from_secs(120);
/// Tempo máximo de uma transcrição curta no servidor.
const INFERENCE_TIMEOUT: Duration = Duration::from_secs(120);
const POLL_EVERY: Duration = Duration::from_millis(300);

/// Como o processo terminou.
#[derive(Clone, Debug)]
pub struct Exit {
    pub code: Option<u32>,
}

/// Processo filho com tarefa dona: `kill` pede o encerramento e `wait_exit` espera a saída.
pub struct Managed {
    kill: watch::Sender<bool>,
    exit: watch::Receiver<Option<Exit>>,
}

impl Managed {
    pub fn kill(&self) {
        self.kill.send_replace(true);
    }

    pub fn exit(&self) -> Option<Exit> {
        self.exit.borrow().clone()
    }

    pub async fn wait_exit(&self) -> Exit {
        let mut exit = self.exit.clone();
        let done = exit.wait_for(Option::is_some).await.map(|done| done.clone());
        done.ok().flatten().unwrap_or(Exit { code: None })
    }
}

/// Resolve quando pedirem para matar o processo.
async fn killed(signal: &mut watch::Receiver<bool>) {
    let _ = signal.wait_for(|killed| *killed).await;
}

type Spawned = (Arc<Managed>, Option<ChildStdout>, Option<ChildStderr>);

/// Sobe o processo (sem janela) e entrega a tarefa que o vigia. Precisa de um runtime do Tokio ativo.
fn spawn_managed(mut command: Command, pipes: bool, job: Option<&Job>) -> Result<Spawned, String> {
    let stdio = || if pipes { Stdio::piped() } else { Stdio::null() };
    command.stdin(Stdio::null()).stdout(stdio()).stderr(stdio()).kill_on_drop(true);
    no_window(&mut command);
    let mut child = command.spawn().map_err(|error| spawn_error_code(&error))?;
    // Dentro do job, o processo morre junto com o app, mesmo se o app for morto à força.
    #[cfg(windows)]
    if let (Some(job), Some(handle)) = (job, child.raw_handle()) {
        if !job.assign(handle) {
            eprintln!("[engine] não foi possível pôr o processo no job do Windows");
        }
    }
    #[cfg(not(windows))]
    let _ = job;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let (kill, mut kill_signal) = watch::channel(false);
    let (exit_sender, exit) = watch::channel(None);
    tokio::spawn(async move {
        let status = tokio::select! {
            status = child.wait() => status,
            () = killed(&mut kill_signal) => {
                let _ = child.kill().await;
                child.wait().await
            }
        };
        let code = status.ok().and_then(|status| status.code()).map(|code| code as u32);
        let _ = exit_sender.send(Some(Exit { code }));
    });
    Ok((Arc::new(Managed { kill, exit }), stdout, stderr))
}

/// Código curto do erro ao iniciar o processo (`ENOENT`, `EACCES`...), como o `err.code` do Node.
fn spawn_error_code(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::NotFound => "ENOENT".into(),
        std::io::ErrorKind::PermissionDenied => "EACCES".into(),
        _ => error.raw_os_error().map_or_else(|| format!("{:?}", error.kind()), |code| format!("os error {code}")),
    }
}

/// Uma porta livre em 127.0.0.1.
fn free_port() -> std::io::Result<u16> {
    std::net::TcpListener::bind(("127.0.0.1", 0))?.local_addr().map(|address| address.port())
}

async fn can_connect(port: u16) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_secs(2), tokio::net::TcpStream::connect(("127.0.0.1", port))).await,
        Ok(Ok(_))
    )
}

/// Texto de uma configuração (vazio quando falta), como `s.chave || ''`.
fn setting(settings: &Value, key: &str) -> String {
    js::text(settings.get(key))
}

/// Modelo de uma configuração, se houver.
fn model_of(settings: &Value) -> Option<String> {
    Some(setting(settings, "model")).filter(|model| !model.is_empty())
}

/// Texto e segmentos de uma transcrição (`/inference`).
#[derive(Debug, Clone)]
pub struct Transcription {
    pub text: String,
    pub segments: Vec<Value>,
    pub language: Option<String>,
}

/// O que sai de uma transcrição de arquivo.
#[derive(Debug, Clone, Default)]
pub struct FileTranscription {
    pub text: String,
    pub segments: Vec<Value>,
}

pub type SegmentFn = Arc<dyn Fn(Value) + Send + Sync>;
pub type ProgressFn = Arc<dyn Fn(f64) + Send + Sync>;

impl Engine {
    /// Argumentos do `server.py`. `fast` = greedy; `accurate` = beam search 5 (~3-5x mais lento).
    fn server_args(&self, settings: &Value, model: &str, extra: &[OsString]) -> Vec<OsString> {
        let threads = hardware::threads_for(settings.get("threads"), hardware::logical_cpus());
        let language = Some(setting(settings, "language")).filter(|language| !language.is_empty()).unwrap_or_else(|| "auto".into());
        let beam = if setting(settings, "transcriptionQuality") == "accurate" { "5" } else { "1" };
        let mut args: Vec<OsString> = vec![
            self.paths.server().into(),
            "--model".into(),
            self.paths.model_dir(model).into(),
            "--threads".into(),
            js::string(Some(&json!(threads))).into(),
            "--language".into(),
            language.into(),
            "--beam".into(),
            beam.into(),
        ];
        let prompt = setting(settings, "initialPrompt");
        if !prompt.is_empty() {
            args.extend(["--prompt".into(), prompt.into()]);
        }
        args.extend(extra.iter().cloned());
        args
    }

    fn python_command(&self, args: Vec<OsString>) -> Command {
        let mut command = Command::new(self.paths.python());
        command.args(args).current_dir(&self.paths.fw);
        command
    }

    /// Põe o processo na lista dos vivos (para matar tudo ao sair ou reinstalar). Com a trava já em mãos.
    fn register_locked(state: &mut super::State, process: &Arc<Managed>) {
        state.processes.retain(|process| process.exit().is_none());
        state.processes.push(process.clone());
    }

    /// Mata todo processo do motor (servidor e transcrições de arquivo) e espera saírem.
    pub(super) async fn kill_all_and_wait(&self, timeout: Duration) {
        let processes = {
            let mut state = lock(&self.state);
            state.ready = false;
            state.server = None;
            std::mem::take(&mut state.processes)
        };
        for process in &processes {
            process.kill();
        }
        let _ = tokio::time::timeout(timeout, async {
            for process in &processes {
                process.wait_exit().await;
            }
        })
        .await;
        self.emit_status();
    }

    /// Sobe o servidor com as configurações dadas e espera ele aceitar conexões (até 120 s).
    /// Durante a instalação os arquivos são apagados e trocados: quem instala sobe o motor no fim.
    pub async fn start(self: &Arc<Self>, settings: &Value) -> Result<Value, EngineError> {
        let model = model_of(settings);
        // Tudo sob a mesma trava: instalação, nova geração e retirada do servidor antigo. Outro
        // `start` concorrente vê a geração nova e desiste, sem deixar dois servidores vivos.
        let (generation, previous, was_ready) = {
            let mut state = lock(&self.state);
            if state.install.is_some() {
                return Err(EngineError::new("Instalação do motor em andamento"));
            }
            state.generation += 1;
            state.model = model.clone();
            let was_ready = std::mem::take(&mut state.ready);
            (state.generation, state.server.take(), was_ready)
        };
        if let Some(previous) = previous {
            previous.process.kill();
        }
        if was_ready {
            self.emit_status();
        }
        let installed = model.as_deref().filter(|model| self.paths.runtime_ok() && self.paths.model_ok(model));
        let Some(model) = installed else {
            self.emit_status();
            return Err(EngineError::new("Engine ou modelo não instalado"));
        };
        let port = free_port().map_err(|error| EngineError::new(error.to_string()))?;
        let args = self.server_args(settings, model, &["--port".into(), port.to_string().into()]);
        // Confere a instalação e a geração, sobe o processo e o registra sob a mesma trava: uma
        // instalação que comece no meio não encontra um python.exe novo que ela não conhece.
        let process = {
            let mut state = lock(&self.state);
            if state.install.is_some() {
                return Err(EngineError::new("Instalação do motor em andamento"));
            }
            if state.generation != generation {
                // Outro `start` ou um `stop` chegou no meio.
                return Err(EngineError::new("Motor encerrou"));
            }
            let (process, ..) = spawn_managed(self.python_command(args), false, self.job.as_ref())
                .map_err(|code| EngineError::new(format!("Motor encerrou (código {code})")))?;
            Self::register_locked(&mut state, &process);
            state.server = Some(ServerEntry { id: generation, port, process: process.clone() });
            process
        };
        // Quando o processo sai (por conta própria ou morto), o motor deixa de estar pronto.
        let engine = self.clone();
        let watched = process.clone();
        tokio::spawn(async move {
            watched.wait_exit().await;
            {
                let mut state = lock(&engine.state);
                if state.server.as_ref().is_some_and(|server| server.id == generation) {
                    state.server = None;
                    state.ready = false;
                }
            }
            engine.emit_status();
        });
        self.emit_status();

        let deadline = Instant::now() + START_TIMEOUT;
        while Instant::now() < deadline {
            let current = lock(&self.state).server.as_ref().is_some_and(|server| server.id == generation);
            if !current {
                return Err(match process.exit().and_then(|exit| exit.code) {
                    Some(BLOCKED_BY_POLICY) => EngineError {
                        message: "O Windows bloqueou o motor (Controle Inteligente de Aplicativos). Veja a solução de problemas na documentação.".into(),
                        code: Some(BLOCKED_BY_POLICY_CODE),
                    },
                    Some(code) => EngineError::new(format!("Motor encerrou (código {code})")),
                    None => EngineError::new("Motor encerrou"),
                });
            }
            if can_connect(port).await {
                {
                    let mut state = lock(&self.state);
                    if state.server.as_ref().is_some_and(|server| server.id == generation) {
                        state.ready = true;
                    }
                }
                self.emit_status();
                return Ok(self.status());
            }
            tokio::time::sleep(POLL_EVERY).await;
        }
        self.stop();
        Err(EngineError::new("Timeout aguardando o motor"))
    }

    /// Para o servidor (o `ready` cai na hora).
    pub fn stop(&self) {
        let (server, was_ready) = {
            let mut state = lock(&self.state);
            let was_ready = std::mem::take(&mut state.ready);
            (state.server.take(), was_ready)
        };
        if let Some(server) = server {
            server.process.kill();
        }
        if was_ready {
            self.emit_status();
        }
    }

    /// Como `stop`, mas só volta quando o processo realmente saiu (libera os arquivos no Windows).
    pub async fn stop_and_wait(&self, timeout: Duration) {
        let process = lock(&self.state).server.as_ref().map(|server| server.process.clone());
        self.stop();
        if let Some(process) = process {
            let _ = tokio::time::timeout(timeout, process.wait_exit()).await;
        }
    }

    /// Saída do app: mata o servidor e as transcrições de arquivo em andamento e espera (pouco)
    /// os processos saírem, para não deixar python.exe órfão.
    pub fn shutdown(&self) {
        let processes = {
            let mut state = lock(&self.state);
            state.generation += 1;
            state.ready = false;
            state.server = None;
            std::mem::take(&mut state.processes)
        };
        for process in &processes {
            process.kill();
        }
        tauri::async_runtime::block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(3), async {
                for process in &processes {
                    process.wait_exit().await;
                }
            })
            .await;
        });
    }

    /// Transcreve um WAV curto no servidor (`POST /inference`). Precisa do motor pronto.
    pub async fn transcribe(&self, wav: Vec<u8>, language: Option<&str>) -> Result<Transcription, String> {
        let port = {
            let state = lock(&self.state);
            match (&state.server, state.ready) {
                (Some(server), true) => server.port,
                _ => return Err("Engine não está pronto".into()),
            }
        };
        let url = format!("http://127.0.0.1:{port}/inference");
        let response = self
            .local
            .post(url)
            .query(&[("language", language.unwrap_or(""))])
            .timeout(INFERENCE_TIMEOUT)
            .body(wav)
            .send()
            .await
            .map_err(|error| if error.is_timeout() { "Motor sem resposta (120 s)".to_string() } else { error.to_string() })?;
        if !response.status().is_success() {
            return Err(format!("Motor HTTP {}", response.status().as_u16()));
        }
        let body: Value = response.json().await.map_err(|error| error.to_string())?;
        let segments: Vec<Value> = body
            .get("segments")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|segment| {
                let seconds = |key: &str| segment.get(key).and_then(Value::as_f64).unwrap_or(0.0);
                let raw = js::text(segment.get("text"));
                json!({ "t0": (seconds("start") * 1000.0).round() as i64, "t1": (seconds("end") * 1000.0).round() as i64, "text": js::trim(&raw), "raw": raw })
            })
            .collect();
        let text = match body.get("text") {
            Some(value) if !value.is_null() => js::string(Some(value)),
            _ => text::join_segments(&segments),
        };
        let detected = body.get("language").filter(|value| js::is_truthy(Some(value))).map(|value| js::string(Some(value)));
        Ok(Transcription {
            text: js::trim(&text).to_string(),
            segments,
            language: detected.or_else(|| language.filter(|language| !language.is_empty()).map(str::to_string)),
        })
    }

    /// Arquivo longo num processo à parte (`server.py --file`): segmentos e progresso no stdout,
    /// resultado final num JSON ao lado do WAV. Cancelável por `cancel`.
    pub async fn transcribe_file(
        &self,
        wav_path: &Path,
        settings: &Value,
        on_segment: SegmentFn,
        on_progress: ProgressFn,
        cancel: Cancel,
    ) -> Result<FileTranscription, String> {
        let model = model_of(settings).or_else(|| lock(&self.state).model.clone());
        let model = match model {
            Some(model) if self.paths.runtime_ok() && self.paths.model_ok(&model) => model,
            _ => return Err("Engine ou modelo não instalado".into()),
        };
        let base = stt_base(wav_path);
        let extra: Vec<OsString> = vec!["--file".into(), wav_path.into(), "--out".into(), base.clone().into()];
        let args = self.server_args(settings, &model, &extra);
        let (process, stdout, stderr) = spawn_managed(self.python_command(args), true, self.job.as_ref())?;
        Self::register_locked(&mut lock(&self.state), &process);

        let segments = Arc::new(Mutex::new(Vec::<Value>::new()));
        let handler = {
            let (segments, on_segment, on_progress) = (segments.clone(), on_segment, on_progress);
            Arc::new(move |line: &str| {
                if let Some(segment) = parse_segment(line.trim()) {
                    lock(&segments).push(segment.clone());
                    on_segment(segment);
                }
                if let Some(percent) = parse_progress(line) {
                    on_progress(percent);
                }
            })
        };
        let readers: Vec<_> = [stdout.map(|pipe| tokio::spawn(read_lines(pipe, handler.clone()))), stderr.map(|pipe| tokio::spawn(read_lines(pipe, handler.clone())))]
            .into_iter()
            .flatten()
            .collect();

        let exit = tokio::select! {
            exit = process.wait_exit() => exit,
            () = cancel.cancelled() => {
                process.kill();
                process.wait_exit().await
            }
        };
        for reader in readers {
            let _ = reader.await;
        }
        let json_file = format!("{base}.json");
        let parsed = std::fs::read_to_string(&json_file).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
        let _ = std::fs::remove_file(&json_file);
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let result = parsed.map(|json| {
            let segments: Vec<Value> = json
                .get("transcription")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|segment| {
                    let offset = |key: &str| segment.get("offsets").and_then(|offsets| offsets.get(key)).filter(|value| !value.is_null()).cloned().unwrap_or(json!(0));
                    let raw = js::text(segment.get("text"));
                    let mut out = Map::new();
                    out.insert("t0".into(), offset("from"));
                    out.insert("t1".into(), offset("to"));
                    out.insert("raw".into(), Value::String(raw.clone()));
                    out.insert("text".into(), Value::String(js::trim(&raw).to_string()));
                    Value::Object(out)
                })
                .collect();
            FileTranscription { text: text::join_segments(&segments), segments }
        });
        match (result, exit.code) {
            (Some(result), _) => Ok(result),
            (None, Some(code)) if code != 0 => Err(format!("Motor saiu com código {code}")),
            (None, None) => Err("Motor saiu sem código".into()),
            (None, _) => {
                let streamed = lock(&segments).clone();
                Ok(FileTranscription { text: text::join_segments(&streamed), segments: streamed })
            }
        }
    }
}

/// `wav` sem a extensão + `.stt` (`replace(/\.[^.\\/]+$/, '') + '.stt'`).
fn stt_base(wav_path: &Path) -> String {
    let path = wav_path.to_string_lossy();
    let end = match path.rfind('.') {
        Some(dot) if !path[dot + 1..].is_empty() && !path[dot + 1..].contains(['\\', '/']) => dot,
        _ => path.len(),
    };
    format!("{}.stt", &path[..end])
}

/// `[hh:mm:ss.mmm --> hh:mm:ss.mmm]  texto` -> `{t0, t1, text}` (em milissegundos).
fn parse_segment(line: &str) -> Option<Value> {
    static SEGMENT: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let pattern = SEGMENT.get_or_init(|| {
        Regex::new(r"^\[(\d+):(\d+):(\d+)\.(\d+)\s*-->\s*(\d+):(\d+):(\d+)\.(\d+)\]\s*(.*)$").expect("expressão regular fixa e válida")
    });
    let captures = pattern.captures(line)?;
    let number = |index: usize| captures[index].parse::<f64>().unwrap_or(0.0);
    let millis = |from: usize| ((number(from) * 60.0 + number(from + 1)) * 60.0 + number(from + 2)) * 1000.0 + number(from + 3);
    Some(json!({ "t0": millis(1) as i64, "t1": millis(5) as i64, "text": js::trim(&captures[9]) }))
}

/// `progress = N%`, em qualquer ponto da linha.
fn parse_progress(line: &str) -> Option<f64> {
    static PROGRESS: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let pattern = PROGRESS.get_or_init(|| Regex::new(r"progress\s*=\s*(\d+)%").expect("expressão regular fixa e válida"));
    pattern.captures(line)?[1].parse().ok()
}

/// Lê um pipe até o fim, entregando cada linha terminada em `\n` (UTF-8 com perdas, como o Node).
/// Precisa drenar tudo: um pipe cheio travaria o Python.
async fn read_lines<R: AsyncRead + Unpin>(pipe: R, on_line: Arc<dyn Fn(&str) + Send + Sync>) {
    let mut reader = BufReader::new(pipe);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(_) if buffer.last() == Some(&b'\n') => {
                buffer.pop();
                if buffer.last() == Some(&b'\r') {
                    buffer.pop();
                }
                on_line(&String::from_utf8_lossy(&buffer));
            }
            Ok(_) => {}
        }
    }
}

/// Liga o motor à fila de transcrição (`jobs.rs`), como o `transcribeFn` do main.js.
pub struct EngineTranscriber {
    engine: Arc<Engine>,
    settings: Arc<dyn Fn() -> Value + Send + Sync>,
}

impl EngineTranscriber {
    /// `settings` devolve as configurações do momento (idioma, variante do chinês, modelo...).
    pub fn new(engine: Arc<Engine>, settings: Arc<dyn Fn() -> Value + Send + Sync>) -> Self {
        EngineTranscriber { engine, settings }
    }
}

impl crate::jobs::Transcriber for EngineTranscriber {
    fn transcribe(&self, request: crate::jobs::TranscribeRequest) -> crate::jobs::TranscribeHandle {
        let settings = (self.settings)();
        let language = setting(&settings, "language");
        let variant = setting(&settings, "chineseVariant");
        let cancel = Cancel::new();
        // O pós-processamento (chinês) vale para cada segmento e para o resultado final.
        let process = {
            let (language, variant) = (language.clone(), variant.clone());
            Arc::new(move |segment: &mut Value| {
                for key in ["text", "raw"] {
                    if let Some(Value::String(value)) = segment.get(key).cloned() {
                        segment[key] = Value::String(text::post_process(&value, &language, &variant));
                    }
                }
            })
        };
        let on_segment: SegmentFn = {
            let (process, forward) = (process.clone(), request.on_segment);
            Arc::new(move |mut segment| {
                process(&mut segment);
                forward(segment);
            })
        };
        let engine = self.engine.clone();
        let (wav_path, on_progress, token) = (request.wav_path, request.on_progress, cancel.clone());
        let result = Box::pin(async move {
            let mut done = engine.transcribe_file(&wav_path, &settings, on_segment, on_progress, token).await?;
            done.segments.iter_mut().for_each(|segment| process(segment));
            Ok(crate::jobs::TranscribeResult { segments: done.segments, text: Some(text::post_process(&done.text, &language, &variant)) })
        });
        crate::jobs::TranscribeHandle { result, cancel: Some(Arc::new(move || cancel.cancel())) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_o_segmento_e_o_progresso_do_stdout() {
        let segment = parse_segment("[00:01:02.500 --> 00:01:04.000]  Olá, mundo ").unwrap();
        assert_eq!(segment, json!({ "t0": 62_500, "t1": 64_000, "text": "Olá, mundo" }));
        assert!(parse_segment("listening on 127.0.0.1:5").is_none());
        assert_eq!(parse_progress("progress = 42%"), Some(42.0));
        assert_eq!(parse_progress("x progress=7% y"), Some(7.0));
        assert_eq!(parse_progress("progress = abc"), None);
    }

    #[test]
    fn base_do_json_troca_a_extensao() {
        assert_eq!(stt_base(Path::new(r"C:\tmp\a.wav")), r"C:\tmp\a.stt");
        assert_eq!(stt_base(Path::new(r"C:\tmp.d\a")), r"C:\tmp.d\a.stt");
        assert_eq!(stt_base(Path::new("a.b.wav")), "a.b.stt");
    }
}
