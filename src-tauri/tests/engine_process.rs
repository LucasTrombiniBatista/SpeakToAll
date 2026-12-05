// Processos do motor contra um `server.py` falso. O "python.exe" da pasta do runtime é uma cópia
// do próprio executável deste teste, que, ao ser chamado com um `server.py` como primeiro
// argumento, age como o servidor (modo servidor e modo `--file`). Assim o teste não depende do
// Python instalado nem da internet, e o protocolo exercitado é o mesmo do `server.py` real.
//
// Usa `harness = false` (ver Cargo.toml): o `main` abaixo escolhe entre ser o motor falso e rodar os testes.

use std::{
    env, fs,
    future::Future,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    process::{Command, ExitCode},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use speaktoall_lib::{
    engine::{server::EngineTranscriber, Cancel, Engine, Paths, Sources, BLOCKED_BY_POLICY, BLOCKED_BY_POLICY_CODE},
    jobs::{TranscribeRequest, Transcriber},
};

// ---------------------------------------------------------------------------------------------
// O motor falso

fn fake_engine(args: &[String]) {
    let flag = |name: &str| args.iter().position(|arg| arg == name).and_then(|index| args.get(index + 1)).cloned();
    let behavior = fs::read_to_string("behavior.txt").unwrap_or_default();
    let behavior = behavior.trim();
    let mode = if flag("--file").is_some() { "file" } else { "serve" };
    fs::write(format!("args-{mode}.txt"), args.join("\n")).unwrap();
    fs::write(format!("pid-{mode}.txt"), std::process::id().to_string()).unwrap();
    let mut pids = fs::OpenOptions::new().create(true).append(true).open(format!("pids-{mode}.txt")).unwrap();
    writeln!(pids, "{}", std::process::id()).unwrap();
    if let Some(code) = behavior.strip_prefix("exit:") {
        std::process::exit(code.parse::<u32>().unwrap() as i32);
    }
    if mode == "file" {
        return fake_file(&flag("--out").unwrap(), behavior);
    }
    if let Some(ms) = behavior.strip_prefix("delay:") {
        std::thread::sleep(Duration::from_millis(ms.parse().unwrap()));
    }
    let listener = TcpListener::bind(("127.0.0.1", flag("--port").unwrap().parse().unwrap())).unwrap();
    println!("listening");
    for stream in listener.incoming().flatten() {
        let mut reader = BufReader::new(stream);
        let mut head = String::new();
        let mut length = 0usize;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap_or(0);
            }
            head.push_str(&line);
        }
        let Some(request_line) = head.lines().next() else { continue };
        let mut body = vec![0u8; length];
        let _ = reader.read_exact(&mut body);
        let target = request_line.split_whitespace().nth(1).unwrap_or("/");
        let language = target.split("language=").nth(1).unwrap_or("").to_string();
        let (status, payload) = if target.starts_with("/health") {
            (200, json!({ "status": "ok" }))
        } else if behavior == "http500" {
            (500, json!({ "error": "boom" }))
        } else {
            let segments = json!([{ "start": 0.0, "end": 1.5, "text": " Olá" }, { "start": 1.5, "end": 3.2123, "text": " mundo" }]);
            let lang = if language.is_empty() { "pt".to_string() } else { language };
            if behavior == "notext" {
                (200, json!({ "language": lang, "segments": segments }))
            } else {
                (200, json!({ "text": format!("bytes={} lang={lang}", body.len()), "language": lang, "segments": segments }))
            }
        };
        let payload = payload.to_string();
        let mut stream = reader.into_inner();
        let _ = write!(stream, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len());
    }
}

fn fake_file(base: &str, behavior: &str) {
    let (first, second) = if behavior == "file-zh" { (" 軟體開發,", " 謝謝.") } else { (" Olá", " mundo") };
    println!("[00:00:00.000 --> 00:00:01.500]  {}\r\nprogress = 30%", first.trim());
    std::io::stdout().flush().unwrap();
    match behavior {
        "file-hang" => std::thread::sleep(Duration::from_secs(60)),
        "file-fail" => std::process::exit(3),
        _ => {}
    }
    std::thread::sleep(Duration::from_millis(150));
    eprintln!("[00:00:01.500 --> 00:00:03.000]  {}", second.trim());
    eprintln!("progress = 60%");
    if behavior == "file-nojson" {
        return;
    }
    let json = json!({ "transcription": [
        { "offsets": { "from": 0, "to": 1500 }, "text": first },
        { "offsets": { "from": 1500, "to": 3000 }, "text": second },
    ]});
    fs::write(format!("{base}.json"), json.to_string()).unwrap();
    println!("progress = 100%");
}

// ---------------------------------------------------------------------------------------------
// Cenário

struct Fixture {
    _dir: tempfile::TempDir,
    paths: Paths,
    engine: Arc<Engine>,
    statuses: Arc<Mutex<Vec<Value>>>,
}

/// Runtime falso pronto, com o modelo `tiny` e o comportamento pedido (`behavior.txt`).
fn setup(behavior: &str) -> Fixture {
    setup_with(behavior, |_| Sources::official())
}

fn setup_with(behavior: &str, sources: impl FnOnce(&Paths) -> Sources) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path());
    fs::create_dir_all(paths.fw.join("python")).unwrap();
    let exe = env::current_exe().unwrap();
    if fs::hard_link(&exe, paths.python()).is_err() {
        fs::copy(&exe, paths.python()).unwrap();
    }
    fs::write(paths.fw.join("VERSION"), "v1").unwrap();
    fs::write(paths.fw.join("server.py"), "# falso").unwrap();
    fs::write(paths.fw.join("behavior.txt"), behavior).unwrap();
    fs::create_dir_all(paths.model_dir("tiny")).unwrap();
    fs::write(paths.model_dir("tiny").join("model.bin"), b"x").unwrap();
    fs::write(paths.model_dir("tiny").join("config.json"), b"{}").unwrap();
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let engine = Engine::new(
        paths.clone(),
        sources(&paths),
        Some("tiny".into()),
        { let statuses = statuses.clone(); Arc::new(move |value| statuses.lock().unwrap().push(value)) },
        Arc::new(|_| {}),
    );
    Fixture { _dir: dir, paths, engine, statuses }
}

fn settings() -> Value {
    json!({ "model": "tiny", "language": "pt", "threads": 0, "transcriptionQuality": "fast", "initialPrompt": "", "chineseVariant": "traditional" })
}

fn read(fixture: &Fixture, name: &str) -> String {
    fs::read_to_string(fixture.paths.fw.join(name)).unwrap_or_default()
}

fn pid_alive(pid: &str) -> bool {
    let output = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
    String::from_utf8_lossy(&output.stdout).split_whitespace().any(|word| word == pid)
}

/// Espera o processo do motor falso (pelo `pid-*.txt`) sumir.
fn wait_gone(pid: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while pid_alive(pid) {
        assert!(Instant::now() < deadline, "o processo {pid} continuou rodando");
        std::thread::sleep(Duration::from_millis(100));
    }
}

type Collected = (Arc<Mutex<Vec<Value>>>, Arc<Mutex<Vec<f64>>>);

fn collector() -> Collected {
    (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())))
}

// ---------------------------------------------------------------------------------------------
// Testes

async fn sobe_o_servidor_e_transcreve() {
    let fixture = setup("");
    let mut config = settings();
    config["language"] = json!("pt");
    config["threads"] = json!(64);
    config["transcriptionQuality"] = json!("accurate");
    config["initialPrompt"] = json!("Olá, mundo");
    let status = fixture.engine.start(&config).await.unwrap();
    assert_eq!(status, json!({ "installed": true, "ready": true, "model": "tiny" }));

    // Linha de comando: modelo, threads limitadas aos núcleos físicos, idioma, beam 5, prompt e porta.
    let args: Vec<String> = read(&fixture, "args-serve.txt").lines().map(str::to_string).collect();
    let value = |name: &str| args[args.iter().position(|arg| arg == name).unwrap() + 1].clone();
    assert!(args[0].ends_with("server.py"));
    assert_eq!(value("--model"), fixture.paths.model_dir("tiny").to_string_lossy());
    assert_eq!(value("--threads"), speaktoall_lib::engine::hardware::default_threads(speaktoall_lib::engine::hardware::logical_cpus()).to_string());
    assert_eq!((value("--language"), value("--beam"), value("--prompt")), ("pt".into(), "5".into(), "Olá, mundo".into()));
    assert!(value("--port").parse::<u16>().unwrap() > 0);

    let result = fixture.engine.transcribe(vec![1; 1000], Some("en")).await.unwrap();
    assert_eq!(result.text, "bytes=1000 lang=en");
    assert_eq!(result.language.as_deref(), Some("en"));
    assert_eq!(
        result.segments,
        [json!({ "t0": 0, "t1": 1500, "raw": " Olá", "text": "Olá" }), json!({ "t0": 1500, "t1": 3212, "raw": " mundo", "text": "mundo" })]
    );
    // Sem idioma, o servidor decide (aqui devolve "pt").
    assert_eq!(fixture.engine.transcribe(vec![1; 10], None).await.unwrap().language.as_deref(), Some("pt"));

    // O status foi avisado: começou (ready false) e ficou pronto.
    let statuses = fixture.statuses.lock().unwrap().clone();
    assert!(statuses.contains(&json!({ "installed": true, "ready": false, "model": "tiny" })), "{statuses:?}");
    assert_eq!(statuses.last().unwrap()["ready"], true);

    let pid = read(&fixture, "pid-serve.txt");
    fixture.engine.stop();
    assert_eq!(fixture.engine.status()["ready"], false);
    wait_gone(&pid);
    assert_eq!(fixture.engine.transcribe(vec![], None).await.unwrap_err(), "Engine não está pronto");
}

async fn modo_rapido_usa_beam_1_sem_prompt_e_idioma_auto() {
    let fixture = setup("");
    let mut config = settings();
    config["language"] = json!("");
    fixture.engine.start(&config).await.unwrap();
    let args = read(&fixture, "args-serve.txt");
    let args: Vec<&str> = args.lines().collect();
    assert!(args.windows(2).any(|pair| pair == ["--beam", "1"]));
    assert!(args.windows(2).any(|pair| pair == ["--language", "auto"]));
    assert!(!args.contains(&"--prompt"));
    fixture.engine.shutdown_for_test();
}

async fn texto_ausente_vira_a_juncao_dos_segmentos() {
    let fixture = setup("notext");
    fixture.engine.start(&settings()).await.unwrap();
    assert_eq!(fixture.engine.transcribe(vec![0; 4], None).await.unwrap().text, "Olá mundo");
    fixture.engine.shutdown_for_test();
}

async fn erro_http_do_motor_e_repassado() {
    let fixture = setup("http500");
    fixture.engine.start(&settings()).await.unwrap();
    assert_eq!(fixture.engine.transcribe(vec![0; 4], None).await.unwrap_err(), "Motor HTTP 500");
    fixture.engine.shutdown_for_test();
}

async fn motor_que_sai_na_hora_e_motor_bloqueado_pelo_windows() {
    let fixture = setup("exit:5");
    let error = fixture.engine.start(&settings()).await.unwrap_err();
    assert_eq!((error.message.as_str(), error.code), ("Motor encerrou (código 5)", None));
    assert_eq!(fixture.engine.status()["ready"], false);

    fs::write(fixture.paths.fw.join("behavior.txt"), format!("exit:{BLOCKED_BY_POLICY}")).unwrap();
    let error = fixture.engine.start(&settings()).await.unwrap_err();
    assert_eq!(error.code, Some(BLOCKED_BY_POLICY_CODE));
    assert!(error.message.contains("Windows bloqueou"), "{error}");
}

async fn sem_modelo_instalado_nao_sobe() {
    let fixture = setup("");
    let mut config = settings();
    config["model"] = json!("small");
    let error = fixture.engine.start(&config).await.unwrap_err();
    assert_eq!(error.message, "Engine ou modelo não instalado");
    assert_eq!(fixture.engine.status(), json!({ "installed": false, "ready": false, "model": "small" }));
    assert!(read(&fixture, "pid-serve.txt").is_empty(), "nenhum processo foi iniciado");
}

async fn espera_o_motor_carregar_o_modelo() {
    let fixture = setup("delay:1500");
    let started = Instant::now();
    fixture.engine.start(&settings()).await.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(1400), "{:?}", started.elapsed());
    assert_eq!(fixture.engine.status()["ready"], true);
    fixture.engine.shutdown_for_test();
}

async fn reiniciar_mata_o_processo_anterior() {
    let fixture = setup("");
    fixture.engine.start(&settings()).await.unwrap();
    let first = read(&fixture, "pid-serve.txt");
    let mut config = settings();
    config["language"] = json!("en");
    fixture.engine.start(&config).await.unwrap();
    let second = read(&fixture, "pid-serve.txt");
    assert_ne!(first, second);
    wait_gone(&first);
    assert!(pid_alive(&second));
    assert!(read(&fixture, "args-serve.txt").contains("en"));
    assert_eq!(fixture.engine.status()["ready"], true);

    // Se o processo morre sozinho, o motor deixa de estar pronto e avisa.
    let killed = Command::new("taskkill").args(["/F", "/PID", &second]).output().unwrap();
    assert!(killed.status.success());
    let deadline = Instant::now() + Duration::from_secs(5);
    while fixture.engine.status()["ready"] == true {
        assert!(Instant::now() < deadline, "o status não caiu");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(fixture.statuses.lock().unwrap().last().unwrap()["ready"], false);
}

async fn sair_do_app_mata_o_servidor_e_a_transcricao_de_arquivo() {
    let fixture = setup("file-hang");
    fs::write(fixture.paths.fw.join("behavior.txt"), "").unwrap();
    fixture.engine.start(&settings()).await.unwrap();
    let serve_pid = read(&fixture, "pid-serve.txt");

    fs::write(fixture.paths.fw.join("behavior.txt"), "file-hang").unwrap();
    let wav = fixture.paths.fw.join("a.wav");
    fs::write(&wav, b"RIFF").unwrap();
    let engine = fixture.engine.clone();
    let (segments, _) = collector();
    let seen = segments.clone();
    let task = tokio::spawn(async move {
        engine.transcribe_file(&wav, &settings(), Arc::new(move |segment| seen.lock().unwrap().push(segment)), Arc::new(|_| {}), Cancel::new()).await
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while segments.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let file_pid = read(&fixture, "pid-file.txt");
    assert!(pid_alive(&serve_pid) && pid_alive(&file_pid));

    let engine = fixture.engine.clone();
    std::thread::spawn(move || engine.shutdown()).join().unwrap();
    wait_gone(&serve_pid);
    wait_gone(&file_pid);
    let _ = task.await;
}

async fn transcreve_arquivo_com_segmentos_e_progresso_em_streaming() {
    let fixture = setup("");
    let wav = fixture.paths.fw.join("audio.wav");
    fs::write(&wav, b"RIFF").unwrap();
    let (segments, progress) = collector();
    let (seen, steps) = (segments.clone(), progress.clone());
    let result = fixture
        .engine
        .transcribe_file(&wav, &settings(), Arc::new(move |s| seen.lock().unwrap().push(s)), Arc::new(move |p| steps.lock().unwrap().push(p)), Cancel::new())
        .await
        .unwrap();

    // No stdout (e no stderr) o app vê os segmentos e o progresso enquanto o processo roda.
    assert_eq!(
        *segments.lock().unwrap(),
        [json!({ "t0": 0, "t1": 1500, "text": "Olá" }), json!({ "t0": 1500, "t1": 3000, "text": "mundo" })]
    );
    // O stdout e o stderr são pipes separados: a ordem entre eles não é garantida.
    let mut steps = progress.lock().unwrap().clone();
    steps.sort_by(f64::total_cmp);
    assert_eq!(steps, [30.0, 60.0, 100.0]);
    // O resultado final vem do JSON (com o texto cru) e o arquivo é apagado.
    assert_eq!(result.text, "Olá mundo");
    assert_eq!(
        result.segments,
        [json!({ "t0": 0, "t1": 1500, "raw": " Olá", "text": "Olá" }), json!({ "t0": 1500, "t1": 3000, "raw": " mundo", "text": "mundo" })]
    );
    assert!(!fixture.paths.fw.join("audio.stt.json").exists());
    let args: Vec<String> = read(&fixture, "args-file.txt").lines().map(str::to_string).collect();
    assert!(args[0].ends_with("server.py"));
    assert!(args.windows(2).any(|pair| pair[0] == "--file" && pair[1].ends_with("audio.wav")));
    assert!(args.windows(2).any(|pair| pair[0] == "--out" && pair[1].ends_with("audio.stt")));
    wait_gone(&read(&fixture, "pid-file.txt"));
}

async fn cancelar_a_transcricao_de_arquivo_mata_o_processo() {
    let fixture = setup("file-hang");
    let wav = fixture.paths.fw.join("audio.wav");
    fs::write(&wav, b"RIFF").unwrap();
    let (segments, _) = collector();
    let seen = segments.clone();
    let cancel = Cancel::new();
    let token = cancel.clone();
    let engine = fixture.engine.clone();
    let task = tokio::spawn(async move {
        engine.transcribe_file(&wav, &settings(), Arc::new(move |s| seen.lock().unwrap().push(s)), Arc::new(|_| {}), token).await
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while segments.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let pid = read(&fixture, "pid-file.txt");
    cancel.cancel();
    let error = tokio::time::timeout(Duration::from_secs(5), task).await.expect("o cancelamento não demorou").unwrap().unwrap_err();
    assert_eq!(error, "cancelled");
    wait_gone(&pid);
}

async fn falha_do_processo_de_arquivo() {
    let fixture = setup("file-fail");
    let wav = fixture.paths.fw.join("audio.wav");
    fs::write(&wav, b"RIFF").unwrap();
    let error = fixture.engine.transcribe_file(&wav, &settings(), Arc::new(|_| {}), Arc::new(|_| {}), Cancel::new()).await.unwrap_err();
    assert_eq!(error, "Motor saiu com código 3");

    // Saiu bem mas sem o JSON: vale o que veio no stdout.
    fs::write(fixture.paths.fw.join("behavior.txt"), "file-nojson").unwrap();
    let result = fixture.engine.transcribe_file(&wav, &settings(), Arc::new(|_| {}), Arc::new(|_| {}), Cancel::new()).await.unwrap();
    assert_eq!(result.text, "Olá mundo");

    // Sem o modelo instalado não chega a iniciar processo algum.
    let mut config = settings();
    config["model"] = json!("base");
    let error = fixture.engine.transcribe_file(&wav, &config, Arc::new(|_| {}), Arc::new(|_| {}), Cancel::new()).await.unwrap_err();
    assert_eq!(error, "Engine ou modelo não instalado");
}

/// O que a fila de jobs usa: pós-processamento do chinês em cada segmento e no resultado.
async fn transcritor_da_fila_aplica_o_pos_processamento_do_chines() {
    let fixture = setup("file-zh");
    let wav = fixture.paths.fw.join("audio.wav");
    fs::write(&wav, b"RIFF").unwrap();
    let mut config = settings();
    config["language"] = json!("zh");
    config["chineseVariant"] = json!("simplified");
    let transcriber = EngineTranscriber::new(fixture.engine.clone(), Arc::new(move || config.clone()));
    let (segments, progress) = collector();
    let (seen, steps) = (segments.clone(), progress.clone());
    let handle = transcriber.transcribe(TranscribeRequest {
        wav_path: wav,
        on_segment: Arc::new(move |s| seen.lock().unwrap().push(s)),
        on_progress: Arc::new(move |p| steps.lock().unwrap().push(p)),
    });
    assert!(handle.cancel.is_some());
    let result = handle.result.await.unwrap();
    assert_eq!(segments.lock().unwrap()[0]["text"], "软件开发，");
    assert_eq!(result.segments[1]["text"], "谢谢。");
    assert_eq!(result.segments[1]["raw"], " 谢谢。");
    assert_eq!(result.text.as_deref(), Some("软件开发， 谢谢。"));
    assert_eq!(progress.lock().unwrap().len(), 3);
}

/// Dois `start` ao mesmo tempo: um deles perde, e só um servidor continua vivo.
async fn start_concorrente_deixa_um_servidor_so() {
    let fixture = setup("");
    let config = settings();
    let (a, b) = tokio::join!(fixture.engine.start(&config), fixture.engine.start(&config));
    assert!(a.is_ok() || b.is_ok(), "{a:?} {b:?}");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let pids = read(&fixture, "pids-serve.txt");
    let alive = pids.lines().filter(|pid| pid_alive(pid)).count();
    assert_eq!(alive, 1, "pids: {pids}");
    assert_eq!(fixture.engine.status()["ready"], true);
    fixture.engine.shutdown_for_test();
}

/// Instalar o runtime com o servidor e uma transcrição em andamento mata os dois antes de trocar os arquivos.
async fn instalar_o_runtime_mata_os_processos_que_seguram_os_arquivos() {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, content) in [("VERSION", &b"v1"[..]), ("python/python.exe", b"MZ"), ("server.py", b"")] {
        writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(content).unwrap();
    }
    let zip_bytes = writer.finish().unwrap().into_inner();
    let zip_file = tempfile::NamedTempFile::new().unwrap();
    fs::write(zip_file.path(), zip_bytes).unwrap();
    let zip_path = zip_file.path().to_path_buf();
    let fixture = setup_with("", |_| Sources { runtime_url: String::new(), runtime_zip: Some(zip_path), hugging_face: String::new() });
    fixture.engine.start(&settings()).await.unwrap();
    let serve_pid = read(&fixture, "pid-serve.txt");
    // Runtime de outra versão: a instalação precisa trocá-lo, o que exige o python.exe parado.
    fs::write(fixture.paths.fw.join("VERSION"), "v0").unwrap();
    fixture.engine.install(None).await.unwrap();
    wait_gone(&serve_pid);
    assert!(fixture.paths.runtime_ok());
    assert_eq!(fixture.engine.status()["ready"], false);
}

// ---------------------------------------------------------------------------------------------
// Execução

/// `Engine::shutdown` bloqueia com o `block_on` do Tauri, que não pode rodar dentro do runtime do teste.
trait ShutdownForTest {
    fn shutdown_for_test(&self);
}

impl ShutdownForTest for Arc<Engine> {
    fn shutdown_for_test(&self) {
        let engine = self.clone();
        std::thread::spawn(move || engine.shutdown()).join().unwrap();
    }
}

type TestFn = fn() -> std::pin::Pin<Box<dyn Future<Output = ()>>>;

macro_rules! tests {
    ($($name:ident),* $(,)?) => {
        vec![$((stringify!($name), (|| Box::pin($name())) as TestFn)),*]
    };
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    // Chamado como "python.exe server.py ...": é o motor falso.
    if args.get(1).is_some_and(|arg| Path::new(arg).file_name().is_some_and(|name| name == "server.py")) {
        fake_engine(&args[1..]);
        return ExitCode::SUCCESS;
    }
    let filter = args.iter().skip(1).find(|arg| !arg.starts_with('-')).cloned();
    let tests = tests![
        sobe_o_servidor_e_transcreve,
        modo_rapido_usa_beam_1_sem_prompt_e_idioma_auto,
        texto_ausente_vira_a_juncao_dos_segmentos,
        erro_http_do_motor_e_repassado,
        motor_que_sai_na_hora_e_motor_bloqueado_pelo_windows,
        sem_modelo_instalado_nao_sobe,
        espera_o_motor_carregar_o_modelo,
        reiniciar_mata_o_processo_anterior,
        sair_do_app_mata_o_servidor_e_a_transcricao_de_arquivo,
        transcreve_arquivo_com_segmentos_e_progresso_em_streaming,
        cancelar_a_transcricao_de_arquivo_mata_o_processo,
        falha_do_processo_de_arquivo,
        transcritor_da_fila_aplica_o_pos_processamento_do_chines,
        start_concorrente_deixa_um_servidor_so,
        instalar_o_runtime_mata_os_processos_que_seguram_os_arquivos,
    ];
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let (mut passed, mut failed) = (0, Vec::new());
    let selected: Vec<_> = tests.into_iter().filter(|(name, _)| filter.as_ref().is_none_or(|filter| name.contains(filter.as_str()))).collect();
    println!("\nrunning {} tests", selected.len());
    for (name, test) in selected {
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            runtime.block_on(async { tokio::time::timeout(Duration::from_secs(60), test()).await.expect("o teste passou de 60 s") })
        }));
        match outcome {
            Ok(()) => {
                passed += 1;
                println!("test {name} ... ok");
            }
            Err(_) => {
                failed.push(name);
                println!("test {name} ... FAILED");
            }
        }
    }
    let status = if failed.is_empty() { "ok" } else { "FAILED" };
    println!("\ntest result: {status}. {passed} passed; {} failed; 0 ignored", failed.len());
    if failed.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
