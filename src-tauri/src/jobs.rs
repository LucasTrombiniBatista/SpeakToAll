// Fila **serial** de transcrições (importação / reunião): um whisper por vez.
//
// Porte de `src/main/jobs.js`. A nota é criada logo no `enqueue` (e o id devolvido é o id da
// nota); os segmentos são gravados nela no fim e, se a transcrição demorar, a cada 4 s.
//
// A transcrição em si é injetável (`Transcriber`): o app registra o `EngineTranscriber`
// (`engine/server.rs`, processo Python) e os testes usam uma falsa.
//
// A fila roda numa thread própria e chama `tauri::async_runtime::block_on` em cada tarefa, para
// aceitar um `Transcriber` assíncrono.

use std::{
    collections::VecDeque,
    fs,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

use serde_json::{Map, Value};

use crate::{notes::Notes, text::join_segments};

/// Intervalo de gravação dos segmentos numa transcrição longa.
pub const SAVE_EVERY: Duration = Duration::from_millis(4000);

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;
pub type SegmentCallback = Arc<dyn Fn(Value) + Send + Sync>;
pub type ProgressCallback = Arc<dyn Fn(f64) + Send + Sync>;
pub type CancelCallback = Arc<dyn Fn() + Send + Sync>;
pub type UpdateEmitter = Arc<dyn Fn(Value) + Send + Sync>;
/// `processText` dos plugins: recebe o texto final e `{source, language}` e devolve o texto a gravar.
pub type ProcessText = Arc<dyn Fn(String, Value) -> String + Send + Sync>;

/// O que a implementação de transcrição recebe.
pub struct TranscribeRequest {
    pub wav_path: PathBuf,
    pub on_segment: SegmentCallback,
    pub on_progress: ProgressCallback,
}

/// O que a implementação de transcrição devolve: a tarefa e como cancelá-la.
pub struct TranscribeHandle {
    pub result: BoxFuture<Result<TranscribeResult, String>>,
    pub cancel: Option<CancelCallback>,
}

/// Resultado de uma transcrição, no formato do `transcribeFn` do Electron.
#[derive(Default)]
pub struct TranscribeResult {
    pub segments: Vec<Value>,
    pub text: Option<String>,
}

/// Motor de transcrição injetável.
pub trait Transcriber: Send + Sync {
    fn transcribe(&self, request: TranscribeRequest) -> TranscribeHandle;
}

/// Dados de um job novo. `duration_ms` é `f64` porque o JS manda número de ponto flutuante.
pub struct EnqueueArgs<'a> {
    pub name: String,
    pub wav: &'a [u8],
    pub duration_ms: f64,
    pub source: String,
    pub keep_audio: bool,
    pub language: Option<String>,
}

/// Dados de um job novo sem o áudio (o WAV vem de um arquivo).
pub struct JobMeta {
    pub name: String,
    pub duration_ms: f64,
    pub source: String,
    pub keep_audio: bool,
    pub language: Option<String>,
}

impl From<EnqueueArgs<'_>> for JobMeta {
    fn from(args: EnqueueArgs<'_>) -> Self {
        JobMeta { name: args.name, duration_ms: args.duration_ms, source: args.source, keep_audio: args.keep_audio, language: args.language }
    }
}

/// Move o arquivo; se origem e destino estiverem em volumes diferentes, copia e apaga a origem.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    if let Err(error) = fs::copy(from, to) {
        // Cópia pela metade (disco cheio): não deixa um destino truncado para trás.
        let _ = fs::remove_file(to);
        return Err(error);
    }
    let _ = fs::remove_file(from);
    Ok(())
}

/// O que a interface precisa ver do job (o mesmo `_public` do JS).
fn public_job(job: &Job) -> Value {
    let mut out = Map::new();
    out.insert("id".into(), Value::String(job.id.clone()));
    out.insert("name".into(), Value::String(job.name.clone()));
    out.insert("status".into(), Value::String(job.status.as_str().into()));
    out.insert("progress".into(), Value::from(job.progress));
    out.insert("segments".into(), Value::Array(job.segments.clone()));
    if let Some(error) = &job.error {
        out.insert("error".into(), Value::String(error.clone()));
    }
    Value::Object(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Queued,
    Running,
    Done,
    Error,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Queued => "queued",
            Status::Running => "running",
            Status::Done => "done",
            Status::Error => "error",
        }
    }
}

struct Job {
    id: String,
    name: String,
    /// Contexto do `processText` dos plugins.
    source: String,
    language: Option<String>,
    status: Status,
    progress: f64,
    segments: Vec<Value>,
    wav_path: PathBuf,
    keep_audio: bool,
    cancelled: bool,
    error: Option<String>,
    cancel: Option<CancelCallback>,
    last_save: Instant,
}

/// Fila serial e o estado dos jobs. Pode ser compartilhada entre comandos.
pub struct Jobs {
    inner: Arc<Inner>,
}

struct Inner {
    notes: Arc<Notes>,
    tmp_dir: PathBuf,
    audio_dir: PathBuf,
    transcriber: Arc<dyn Transcriber>,
    emitter: UpdateEmitter,
    process_text: ProcessText,
    state: Mutex<State>,
    wake: Condvar,
    /// Serializa `enqueue` para um job não começar antes do evento "queued" do anterior.
    enqueue_lock: Mutex<()>,
}

struct State {
    queue: VecDeque<String>,
    jobs: Vec<Job>,
    shutdown: bool,
}

impl Jobs {
    /// Cria a fila e a thread que processa um job de cada vez.
    pub fn new(notes: Arc<Notes>, tmp_dir: PathBuf, audio_dir: PathBuf, transcriber: Arc<dyn Transcriber>, emit: UpdateEmitter, process_text: ProcessText) -> Jobs {
        let inner = Arc::new(Inner {
            notes,
            tmp_dir,
            audio_dir,
            transcriber,
            emitter: emit,
            process_text,
            state: Mutex::new(State { queue: VecDeque::new(), jobs: Vec::new(), shutdown: false }),
            wake: Condvar::new(),
            enqueue_lock: Mutex::new(()),
        });
        remove_stale_wavs(&inner.tmp_dir);
        let worker = inner.clone();
        std::thread::Builder::new()
            .name("speaktoall-jobs".into())
            .spawn(move || worker.work())
            .expect("não foi possível criar a thread da fila de transcrição");
        Jobs { inner }
    }

    /// Cria a nota na hora, grava o WAV e põe o job no fim da fila. Devolve o id da nota.
    pub fn enqueue(&self, args: EnqueueArgs<'_>) -> Result<String, String> {
        let wav = args.wav;
        let meta = JobMeta::from(args);
        self.enqueue_with(meta, |path| fs::write(path, wav))
    }

    /// Como `enqueue`, mas o WAV já está num arquivo (gravação em Rust, importação decodificada):
    /// ele é movido para a pasta da fila, sem passar os megabytes pela memória.
    pub fn enqueue_file(&self, meta: JobMeta, wav_file: &Path) -> Result<String, String> {
        self.enqueue_with(meta, |path| move_file(wav_file, path))
    }

    fn enqueue_with(&self, args: JobMeta, place: impl FnOnce(&Path) -> std::io::Result<()>) -> Result<String, String> {
        let _enqueue = crate::lock(&self.inner.enqueue_lock);
        let title = if args.name.is_empty() { "Transcrição".to_string() } else { args.name };
        let mut partial = Map::new();
        partial.insert("title".into(), Value::String(title.clone()));
        partial.insert("text".into(), Value::String(String::new()));
        partial.insert("segments".into(), Value::Array(Vec::new()));
        partial.insert("durationMs".into(), json_number(args.duration_ms));
        partial.insert("language".into(), args.language.clone().map(Value::String).unwrap_or(Value::Null));
        partial.insert("source".into(), Value::String(args.source.clone()));
        let note = self.inner.notes.create(Value::Object(partial))?;
        let id = note.get("id").and_then(Value::as_str).ok_or("a nota criada não tem id")?.to_string();

        let keep_audio = args.keep_audio;
        let dir = if keep_audio { &self.inner.audio_dir } else { &self.inner.tmp_dir };
        fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        let wav_path = dir.join(format!("{id}.wav"));
        place(&wav_path).map_err(|error| error.to_string())?;

        let job = Job {
            id: id.clone(),
            name: title,
            source: args.source,
            language: args.language,
            status: Status::Queued,
            progress: 0.0,
            segments: Vec::new(),
            wav_path,
            keep_audio,
            cancelled: false,
            error: None,
            cancel: None,
            last_save: Instant::now(),
        };
        {
            let mut state = crate::lock(&self.inner.state);
            state.queue.push_back(id.clone());
            state.jobs.push(job);
        }
        // O evento "queued" sai antes de o worker poder pegar o job (a notificação vem depois).
        self.emit(&id);
        self.inner.wake.notify_all();
        Ok(id)
    }

    /// Cancela um job na fila ou em andamento. Devolve `false` se ele já terminou.
    /// Tudo sob uma trava só: o estado não muda entre achar o job e marcá-lo cancelado.
    pub fn cancel(&self, id: &str) -> bool {
        let (cancel, wav, queued) = {
            let mut state = crate::lock(&self.inner.state);
            let Some(index) = state.jobs.iter().position(|job| job.id == id) else {
                return false;
            };
            if matches!(state.jobs[index].status, Status::Done | Status::Error) {
                return false;
            }
            state.jobs[index].cancelled = true;
            let queued = state.jobs[index].status == Status::Queued;
            if queued {
                state.queue.retain(|item| item != id);
                state.jobs[index].status = Status::Error;
                state.jobs[index].error = Some("cancelled".into());
            }
            let job = &state.jobs[index];
            (if queued { None } else { job.cancel.clone() }, (!job.keep_audio).then(|| job.wav_path.clone()), queued)
        };
        if queued {
            if let Some(wav) = wav {
                let _ = fs::remove_file(wav);
            }
            self.emit(id);
        } else if let Some(cancel) = cancel {
            cancel();
        }
        true
    }

    /// Encerramento do app: para a thread da fila, cancela o job em andamento e apaga o WAV
    /// temporário de todo job que não terminou (o áudio guardado das reuniões fica).
    pub fn shutdown(&self) {
        let (cancels, wavs) = {
            let mut state = crate::lock(&self.inner.state);
            state.shutdown = true;
            state.queue.clear();
            let mut cancels = Vec::new();
            let mut wavs = Vec::new();
            for job in state.jobs.iter_mut().filter(|job| !matches!(job.status, Status::Done | Status::Error)) {
                job.cancelled = true;
                if let Some(cancel) = job.cancel.clone() {
                    cancels.push(cancel);
                }
                if !job.keep_audio {
                    wavs.push(job.wav_path.clone());
                }
            }
            (cancels, wavs)
        };
        self.inner.wake.notify_all();
        for cancel in cancels {
            cancel();
        }
        for wav in wavs {
            let _ = fs::remove_file(wav);
        }
    }

    /// Snapshot dos jobs, na ordem em que entraram na fila.
    pub fn list(&self) -> Vec<Value> {
        let state = crate::lock(&self.inner.state);
        state.jobs.iter().map(public_job).collect()
    }

    fn emit(&self, id: &str) {
        let payload = {
            let state = crate::lock(&self.inner.state);
            state.jobs.iter().find(|job| job.id == id).map(public_job)
        };
        if let Some(payload) = payload {
            (self.inner.emitter)(payload);
        }
    }
}

impl Inner {
    fn emit(&self, id: &str) {
        let payload = {
            let state = crate::lock(&self.state);
            state.jobs.iter().find(|job| job.id == id).map(public_job)
        };
        if let Some(payload) = payload {
            (self.emitter)(payload);
        }
    }

    /// Thread da fila: pega um job, transcreve até o fim, pega o próximo.
    fn work(self: Arc<Self>) {
        loop {
            let id = {
                let mut state = crate::lock(&self.state);
                while state.queue.is_empty() && !state.shutdown {
                    state = self.wake.wait(state).unwrap_or_else(|error| error.into_inner());
                }
                if state.shutdown {
                    return;
                }
                let Some(id) = state.queue.pop_front() else {
                    continue;
                };
                if let Some(job) = state.jobs.iter_mut().find(|job| job.id == id) {
                    job.status = Status::Running;
                    job.last_save = Instant::now();
                }
                id
            };
            self.emit(&id);
            self.run(&id);
        }
    }

    fn run(self: &Arc<Self>, id: &str) {
        let Some(wav_path) = ({
            let state = crate::lock(&self.state);
            state.jobs.iter().find(|job| job.id == id).map(|job| job.wav_path.clone())
        }) else {
            return;
        };

        let on_segment: SegmentCallback = {
            let inner = self.clone();
            let id = id.to_string();
            Arc::new(move |segment| inner.segment(&id, segment))
        };
        let on_progress: ProgressCallback = {
            let inner = self.clone();
            let id = id.to_string();
            Arc::new(move |progress| inner.progress(&id, progress))
        };
        let handle = self.transcriber.transcribe(TranscribeRequest { wav_path, on_segment, on_progress });
        // Guarda o cancelamento e, se ele pediu para cancelar antes de o handle existir, aplica agora.
        let cancel_now = if let Some(cancel) = &handle.cancel {
            let mut state = crate::lock(&self.state);
            if let Some(job) = state.jobs.iter_mut().find(|job| job.id == id) {
                job.cancel = Some(cancel.clone());
                job.cancelled.then(|| cancel.clone())
            } else {
                None
            }
        } else {
            None
        };
        if let Some(cancel) = cancel_now {
            cancel();
        }
        let result = tauri::async_runtime::block_on(handle.result);
        self.finish(id, result);
    }

    /// Um segmento novo: guarda e, de tempos em tempos, grava na nota.
    fn segment(&self, id: &str, segment: Value) {
        let (save, patch) = {
            let mut state = crate::lock(&self.state);
            let Some(job) = state.jobs.iter_mut().find(|job| job.id == id) else {
                return;
            };
            job.segments.push(segment);
            let save = job.last_save.elapsed() >= SAVE_EVERY;
            if save {
                job.last_save = Instant::now();
            }
            let patch = save.then(|| {
                let mut patch = Map::new();
                patch.insert("segments".into(), Value::Array(job.segments.clone()));
                patch.insert("text".into(), Value::String(join_segments(&job.segments)));
                Value::Object(patch)
            });
            (save, patch)
        };
        if save {
            if let Some(patch) = patch {
                let _ = self.notes.update(id, patch);
            }
        }
        self.emit(id);
    }

    fn progress(&self, id: &str, progress: f64) {
        let changed = {
            let mut state = crate::lock(&self.state);
            let Some(job) = state.jobs.iter_mut().find(|job| job.id == id) else {
                return;
            };
            let progress = clamp_progress(progress);
            if progress == job.progress {
                false
            } else {
                job.progress = progress;
                true
            }
        };
        if changed {
            self.emit(id);
        }
    }

    /// Fim do job: grava a nota (segmentos, texto e áudio quando fica) e fecha o estado.
    fn finish(&self, id: &str, result: Result<TranscribeResult, String>) {
        let (mut patch, keep_audio, to_process) = {
            let mut state = crate::lock(&self.state);
            let Some(job) = state.jobs.iter_mut().find(|job| job.id == id) else {
                return;
            };
            job.cancel = None;
            if job.cancelled {
                job.status = Status::Error;
                job.error = Some("cancelled".into());
                (persist_patch(job), job.keep_audio, None)
            } else {
                match result {
                    Ok(result) => {
                        if !result.segments.is_empty() {
                            job.segments = result.segments;
                        }
                        let joined = join_segments(&job.segments);
                        let text = if joined.is_empty() { result.text.unwrap_or_default() } else { joined };
                        job.status = Status::Done;
                        job.progress = 100.0;
                        job.error = None;
                        let context = serde_json::json!({ "source": job.source, "language": job.language });
                        (persist_patch_with_text(job, text.clone()), job.keep_audio, Some((text, context)))
                    }
                    Err(error) => {
                        job.status = Status::Error;
                        job.error = Some(error);
                        (persist_patch(job), job.keep_audio, None)
                    }
                }
            }
        };
        // Os plugins veem o texto final antes de ele ser gravado (o `await this.processText` do jobs.js),
        // fora da trava do estado: um plugin lento não prende a lista de jobs.
        if let Some((text, context)) = to_process {
            let processed = (self.process_text)(text, context);
            if let Value::Object(map) = &mut patch {
                map.insert("text".into(), Value::String(processed));
            }
        }
        // A gravação final não pode falhar o job, como o `try {} catch {}` do JS.
        let _ = self.notes.update(id, patch);
        if !keep_audio {
            let wav = {
                let state = crate::lock(&self.state);
                state.jobs.iter().find(|job| job.id == id).map(|job| job.wav_path.clone())
            };
            if let Some(wav) = wav {
                let _ = fs::remove_file(wav);
            }
        }
        self.emit(id);
    }
}

/// Idade a partir da qual um WAV esquecido em `tmp/` é lixo de uma execução que não fechou direito.
const STALE_WAV_AGE: Duration = Duration::from_secs(6 * 3600);

/// Apaga os `.wav` antigos de `tmp/`. A pasta é compartilhada com o Electron, então só a idade
/// decide: um arquivo recente pode ser de um job do outro app.
fn remove_stale_wavs(tmp_dir: &std::path::Path) {
    let Ok(entries) = fs::read_dir(tmp_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()).is_none_or(|extension| !extension.eq_ignore_ascii_case("wav")) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > STALE_WAV_AGE);
        if old {
            let _ = fs::remove_file(path);
        }
    }
}

fn persist_patch_with_text(job: &Job, text: String) -> Value {
    let mut patch = persist_patch(job);
    if let Value::Object(map) = &mut patch {
        map.insert("text".into(), Value::String(text));
    }
    patch
}

fn persist_patch(job: &Job) -> Value {
    let mut patch = Map::new();
    patch.insert("segments".into(), Value::Array(job.segments.clone()));
    patch.insert("text".into(), Value::String(join_segments(&job.segments)));
    if job.keep_audio {
        patch.insert("audioFile".into(), Value::String(job.wav_path.to_string_lossy().into_owned()));
    }
    Value::Object(patch)
}

/// `Math.max(0, Math.min(100, Math.round(Number(p) || 0)))`.
fn clamp_progress(progress: f64) -> f64 {
    if progress.is_nan() {
        return 0.0;
    }
    (progress + 0.5).floor().clamp(0.0, 100.0)
}

/// O JS só tem `f64`; grava `2000` (e não `2000.0`) quando o número é inteiro.
fn json_number(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        collections::HashMap,
        sync::{
            mpsc::{channel, Sender},
            Mutex as StdMutex,
        },
    };

    /// Transcrição falsa: avisa que começou e só termina quando o teste manda o resultado pelo
    /// canal. O `cancel` derruba o canal, que é o equivalente a abortar o motor de verdade.
    type ResultSender = tauri::async_runtime::Sender<Result<TranscribeResult, String>>;
    type FakeSenders = Arc<StdMutex<HashMap<String, ResultSender>>>;

    struct FakeTranscriber {
        started: Sender<String>,
        senders: FakeSenders,
        cancelled: Arc<StdMutex<Vec<String>>>,
    }

    impl FakeTranscriber {
        fn new(started: Sender<String>) -> FakeTranscriber {
            FakeTranscriber {
                started,
                senders: Arc::new(StdMutex::new(HashMap::new())),
                cancelled: Arc::new(StdMutex::new(Vec::new())),
            }
        }

        fn complete(&self, id: &str, result: TranscribeResult) {
            let sender = self.senders.lock().unwrap().remove(id).expect("o job não começou");
            tauri::async_runtime::block_on(sender.send(Ok(result))).unwrap();
        }

        fn fail(&self, id: &str, error: &str) {
            let sender = self.senders.lock().unwrap().remove(id).expect("o job não começou");
            tauri::async_runtime::block_on(sender.send(Err(error.to_string()))).unwrap();
        }

        fn was_cancelled(&self, id: &str) -> bool {
            self.cancelled.lock().unwrap().iter().any(|cancelled| cancelled == id)
        }
    }

    impl Transcriber for FakeTranscriber {
        fn transcribe(&self, request: TranscribeRequest) -> TranscribeHandle {
            let id = request.wav_path.file_stem().unwrap().to_string_lossy().into_owned();
            let (sender, mut receiver) = tauri::async_runtime::channel::<Result<TranscribeResult, String>>(1);
            self.senders.lock().unwrap().insert(id.clone(), sender);
            // Só avisa que começou depois de registrar o canal, senão o teste correria à frente.
            self.started.send(id.clone()).unwrap();
            (request.on_progress)(25.0);
            let result = async move {
                match receiver.recv().await {
                    Some(result) => result,
                    None => Err("cancelled".into()),
                }
            };
            let senders = self.senders.clone();
            let cancelled = self.cancelled.clone();
            let handle_id = id.clone();
            let cancel: CancelCallback = Arc::new(move || {
                cancelled.lock().unwrap().push(handle_id.clone());
                // Fecha o canal: a tarefa termina com `Err("cancelled")`.
                senders.lock().unwrap().remove(&handle_id);
            });
            TranscribeHandle { result: Box::pin(result), cancel: Some(cancel) }
        }
    }

    type Fixture = (tempfile::TempDir, Arc<Notes>, Arc<Jobs>, Arc<StdMutex<Vec<Value>>>);

    fn setup(transcriber: Arc<dyn Transcriber>) -> Fixture {
        setup_with(transcriber, Arc::new(|text, _| text))
    }

    fn setup_with(transcriber: Arc<dyn Transcriber>, process_text: ProcessText) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let notes = Arc::new(Notes::init(&dir.path().join("notes"), Some(&dir.path().join("audio"))));
        let events = Arc::new(StdMutex::new(Vec::new()));
        let captured = events.clone();
        let jobs = Arc::new(Jobs::new(
            notes.clone(),
            dir.path().join("tmp"),
            dir.path().join("audio"),
            transcriber,
            Arc::new(move |payload| captured.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(payload)),
            process_text,
        ));
        (dir, notes, jobs, events)
    }

    fn wait_for(jobs: &Jobs, id: &str, status: &str) -> Value {
        for _ in 0..300 {
            if let Some(job) = jobs.list().into_iter().find(|job| job["id"] == id) {
                if job["status"] == status {
                    return job;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("o job {id} não chegou ao status {status}: {:?}", jobs.list());
    }

    fn args(name: &str) -> EnqueueArgs<'static> {
        EnqueueArgs {
            name: name.into(),
            wav: b"RIFF....WAVE",
            duration_ms: 2000.0,
            source: "import".into(),
            keep_audio: false,
            language: Some("pt".into()),
        }
    }

    fn fake() -> (Arc<FakeTranscriber>, std::sync::mpsc::Receiver<String>) {
        let (started, receiver) = channel();
        (Arc::new(FakeTranscriber::new(started)), receiver)
    }

    #[test]
    fn fila_e_serial_e_o_segundo_espera_o_primeiro() {
        let (fake, started) = fake();
        let (_dir, notes, jobs, _events) = setup(fake.clone());
        let first = jobs.enqueue(args("primeiro")).unwrap();
        let second = jobs.enqueue(args("segundo")).unwrap();
        assert_eq!(started.recv_timeout(Duration::from_secs(2)).unwrap(), first);
        // O segundo não pode ter começado enquanto o primeiro está preso.
        assert!(started.recv_timeout(Duration::from_millis(200)).is_err());
        fake.complete(&first, TranscribeResult { segments: vec![json!({ "t0": 0, "t1": 1, "text": "a" })], text: None });
        assert_eq!(started.recv_timeout(Duration::from_secs(2)).unwrap(), second);
        fake.complete(&second, TranscribeResult { segments: vec![], text: Some("b".into()) });
        wait_for(&jobs, &first, "done");
        wait_for(&jobs, &second, "done");
        // A nota existe desde o enqueue e recebeu os segmentos no fim.
        assert_eq!(notes.get(&first).unwrap()["segments"][0]["text"], "a");
    }

    #[test]
    fn cancelar_na_fila_marca_como_erro_sem_comecar() {
        let (fake, started) = fake();
        let (_dir, _notes, jobs, _events) = setup(fake.clone());
        let first = jobs.enqueue(args("primeiro")).unwrap();
        let second = jobs.enqueue(args("segundo")).unwrap();
        assert_eq!(started.recv_timeout(Duration::from_secs(2)).unwrap(), first);
        assert!(jobs.cancel(&second));
        let job = jobs.list().into_iter().find(|job| job["id"] == second).unwrap();
        assert_eq!(job["status"], "error");
        assert_eq!(job["error"], "cancelled");
        assert_eq!(job["progress"], 0.0);
        // Não chega a iniciar.
        fake.complete(&first, TranscribeResult::default());
        wait_for(&jobs, &first, "done");
        assert!(started.recv_timeout(Duration::from_millis(300)).is_err());
        // Cancelar de novo (já em erro) devolve false.
        assert!(!jobs.cancel(&second));
        assert!(!jobs.cancel("nao-existe"));
    }

    #[test]
    fn cancelar_em_andamento_termina_como_cancelled() {
        let (fake, started) = fake();
        let (_dir, _notes, jobs, _events) = setup(fake.clone());
        let id = jobs.enqueue(args("correndo")).unwrap();
        assert_eq!(started.recv_timeout(Duration::from_secs(2)).unwrap(), id);
        assert!(jobs.cancel(&id));
        let job = wait_for(&jobs, &id, "error");
        assert_eq!(job["error"], "cancelled");
        assert!(fake.was_cancelled(&id));
    }

    #[test]
    fn erro_do_transcritor_vira_status_error() {
        let (fake, started) = fake();
        let (_dir, notes, jobs, events) = setup(fake.clone());
        let id = jobs.enqueue(args("falha")).unwrap();
        assert_eq!(started.recv_timeout(Duration::from_secs(2)).unwrap(), id);
        fake.fail(&id, "deu ruim");
        let job = wait_for(&jobs, &id, "error");
        assert_eq!(job["error"], "deu ruim");
        assert_eq!(job["name"], "falha");
        assert_eq!(job["segments"], json!([]));
        // A nota continua existindo (o job cria no início), com o texto vazio.
        assert_eq!(notes.get(&id).unwrap()["text"], "");
        // `finish` grava o status antes de emitir o evento: espera o evento sem segurar a trava no `assert`.
        let has = |status: &str, error: Option<&str>| {
            let events = events.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            events.iter().any(|event| event["status"] == status && error.is_none_or(|error| event["error"] == error))
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !has("error", Some("deu ruim")) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(has("queued", None));
        assert!(has("running", None));
        assert!(has("error", Some("deu ruim")));
    }

    #[test]
    fn done_grava_segmentos_texto_e_progresso() {
        let (fake, started) = fake();
        let (_dir, notes, jobs, _events) = setup(fake.clone());
        let id = jobs.enqueue(EnqueueArgs { name: String::new(), wav: &[1, 2, 3], keep_audio: true, ..args("") }).unwrap();
        assert_eq!(started.recv_timeout(Duration::from_secs(2)).unwrap(), id);
        fake.complete(
            &id,
            TranscribeResult {
                segments: vec![json!({ "t0": 0, "t1": 1000, "text": "olá" }), json!({ "t0": 1000, "t1": 2000, "text": "mundo" })],
                text: None,
            },
        );
        let job = wait_for(&jobs, &id, "done");
        assert_eq!(job["progress"], 100.0);
        let note = notes.get(&id).unwrap();
        assert_eq!(note["title"], "Transcrição");
        assert_eq!(note["text"], "olá mundo");
        assert_eq!(note["segments"][1]["text"], "mundo");
        assert_eq!(note["durationMs"], 2000);
        // keepAudio: o áudio fica na pasta de áudio e o caminho vai para a nota.
        let audio = note["audioFile"].as_str().unwrap();
        assert!(audio.ends_with(&format!("{id}.wav")));
        assert!(std::path::Path::new(audio).exists());
    }

    #[test]
    fn plugins_veem_o_texto_final_com_origem_e_idioma_antes_de_gravar() {
        let (fake, started) = fake();
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let recorded = seen.clone();
        let (_dir, notes, jobs, _events) = setup_with(
            fake.clone(),
            Arc::new(move |text, context| {
                recorded.lock().unwrap().push((text.clone(), context));
                text.to_uppercase()
            }),
        );
        let id = jobs.enqueue(args("com plugin")).unwrap();
        assert_eq!(started.recv_timeout(Duration::from_secs(2)).unwrap(), id);
        fake.complete(&id, TranscribeResult { segments: vec![json!({ "t0": 0, "t1": 1000, "text": "olá mundo" })], text: None });
        wait_for(&jobs, &id, "done");
        assert_eq!(notes.get(&id).unwrap()["text"], "OLÁ MUNDO");
        assert_eq!(*seen.lock().unwrap(), [("olá mundo".to_string(), json!({ "source": "import", "language": "pt" }))]);

        // Job com erro não passa pelos plugins.
        let failing = jobs.enqueue(args("erro")).unwrap();
        assert_eq!(started.recv_timeout(Duration::from_secs(2)).unwrap(), failing);
        fake.fail(&failing, "deu ruim");
        wait_for(&jobs, &failing, "error");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn audio_temporario_sai_quando_o_job_termina() {
        let (fake, started) = fake();
        let (dir, _notes, jobs, _events) = setup(fake.clone());
        let id = jobs.enqueue(args("temporário")).unwrap();
        assert_eq!(started.recv_timeout(Duration::from_secs(2)).unwrap(), id);
        let wav = dir.path().join("tmp").join(format!("{id}.wav"));
        assert!(wav.exists());
        fake.complete(&id, TranscribeResult::default());
        wait_for(&jobs, &id, "done");
        assert!(!wav.exists());
    }

    #[test]
    fn join_segments_usa_raw_quando_existe_e_limpa_espacos() {
        assert_eq!(join_segments(&[json!({ "text": " olá" }), json!({ "text": "mundo" })]), "olá mundo");
        assert_eq!(
            join_segments(&[json!({ "raw": "sem ", "text": "ignorar" }), json!({ "raw": "espaço", "text": "x" })]),
            "sem espaço"
        );
        assert_eq!(join_segments(&[]), "");
    }

    #[test]
    fn progresso_arredonda_e_limita_como_o_js() {
        assert_eq!(clamp_progress(-3.0), 0.0);
        assert_eq!(clamp_progress(12.4), 12.0);
        assert_eq!(clamp_progress(12.5), 13.0);
        assert_eq!(clamp_progress(150.0), 100.0);
        assert_eq!(clamp_progress(f64::NAN), 0.0);
    }

    #[test]
    fn lista_os_jobs_na_ordem_de_entrada() {
        let (fake, started) = fake();
        let (_dir, _notes, jobs, _events) = setup(fake.clone());
        let first = jobs.enqueue(args("um")).unwrap();
        let second = jobs.enqueue(args("dois")).unwrap();
        assert_eq!(started.recv_timeout(Duration::from_secs(2)).unwrap(), first);
        assert_eq!(jobs.list().len(), 2);
        assert_eq!(jobs.list()[0]["id"], first);
        assert_eq!(jobs.list()[1]["id"], second);
    }

    #[test]
    fn shutdown_cancela_o_job_e_apaga_os_wavs_temporarios() {
        let (fake, started) = fake();
        let (dir, _notes, jobs, _events) = setup(fake.clone());
        let running = jobs.enqueue(args("a")).unwrap();
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        let queued = jobs.enqueue(args("b")).unwrap();
        let mut keep = args("reuniao");
        keep.keep_audio = true;
        let kept = jobs.enqueue(keep).unwrap();
        let tmp = dir.path().join("tmp");
        assert!(tmp.join(format!("{running}.wav")).exists() && tmp.join(format!("{queued}.wav")).exists());

        jobs.shutdown();
        assert!(fake.was_cancelled(&running));
        assert!(!tmp.join(format!("{running}.wav")).exists());
        assert!(!tmp.join(format!("{queued}.wav")).exists());
        // O áudio guardado de uma reunião não é lixo temporário.
        assert!(dir.path().join("audio").join(format!("{kept}.wav")).exists());
        // O job em andamento termina cancelado e a fila não começa mais nada.
        wait_for(&jobs, &running, "error");
        assert!(started.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn jobs_novos_apagam_so_wavs_antigos_do_tmp() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join("tmp");
        fs::create_dir_all(&tmp).unwrap();
        let (old, recent, other) = (tmp.join("velho.wav"), tmp.join("novo.wav"), tmp.join("velho.txt"));
        for file in [&old, &recent, &other] {
            fs::write(file, b"x").unwrap();
        }
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(7 * 3600);
        for file in [&old, &other] {
            fs::File::options().write(true).open(file).unwrap().set_modified(long_ago).unwrap();
        }
        let (fake, _started) = fake();
        let notes = Arc::new(Notes::init(&dir.path().join("notes"), None));
        let _jobs = Jobs::new(notes, tmp.clone(), dir.path().join("audio"), fake, Arc::new(|_| {}), Arc::new(|text, _| text));
        assert!(!old.exists());
        assert!(recent.exists());
        assert!(other.exists());
    }
}
