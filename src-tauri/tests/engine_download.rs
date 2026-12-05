// Instalação do motor contra um servidor HTTP falso (nada de internet): runtime e modelo, com e
// sem `content-length`, cancelamento e instalação concorrente.

mod support;

use std::{
    fs,
    io::Write,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use serde_json::{json, Value};
use speaktoall_lib::engine::{Engine, Paths, Sources};
use support::{serve, Fake, Reply};

const LISTING: &str = r#"{"siblings":[{"rfilename":"README.md"},{"rfilename":".gitattributes"},{"rfilename":"config.json"},
    {"rfilename":"model.bin"},{"rfilename":"tokenizer.json"},{"rfilename":"sub/ignorado.bin"},{"rfilename":"vocabulary.txt"}]}"#;
const MODEL_BIN: &[u8] = b"0123456789abcdef0123456789abcdef0123456789abcdef";

/// Zip do runtime: VERSION, python/python.exe e server.py.
fn runtime_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, content) in files {
        writer.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn good_zip() -> Vec<u8> {
    runtime_zip(&[("VERSION", b"v1\r\n"), ("python/python.exe", b"MZ"), ("server.py", b"# fake")])
}

struct Env {
    _dir: tempfile::TempDir,
    paths: Paths,
    engine: Arc<Engine>,
    statuses: Arc<Mutex<Vec<Value>>>,
    progress: Arc<Mutex<Vec<Value>>>,
}

fn env(sources: impl FnOnce(&str) -> Sources, base: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path());
    let (statuses, progress) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
    let engine = Engine::new(
        paths.clone(),
        sources(base),
        None,
        { let statuses = statuses.clone(); Arc::new(move |value| statuses.lock().unwrap().push(value)) },
        { let progress = progress.clone(); Arc::new(move |value| progress.lock().unwrap().push(value)) },
    );
    Env { _dir: dir, paths, engine, statuses, progress }
}

fn fake_sources(base: &str) -> Sources {
    Sources { runtime_url: format!("{base}/runtime.zip"), runtime_zip: None, hugging_face: base.to_string() }
}

/// Servidor com tudo o que a instalação do `tiny` pede.
fn full_fake(content_length: bool) -> Fake {
    let zip = good_zip();
    serve(move |path| match path {
        "/runtime.zip" => Reply::file(&zip, content_length),
        "/api/models/Systran/faster-whisper-tiny" => Reply::json(LISTING),
        "/Systran/faster-whisper-tiny/resolve/main/model.bin" => Reply::file(MODEL_BIN, content_length),
        p if p.starts_with("/Systran/faster-whisper-tiny/resolve/main/") => Reply::file(b"{}", content_length),
        _ => Reply::Status(404),
    })
}

fn stages(env: &Env, stage: &str) -> Vec<Value> {
    env.progress.lock().unwrap().iter().filter(|event| event["stage"] == stage).cloned().collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn instala_runtime_e_modelo_com_content_length() {
    let fake = full_fake(true);
    let env = env(fake_sources, &fake.url());
    env.engine.install(Some("tiny".into())).await.unwrap();

    assert!(env.paths.runtime_ok());
    assert!(env.paths.model_ok("tiny"));
    assert_eq!(fs::read(env.paths.model_dir("tiny").join("model.bin")).unwrap(), MODEL_BIN);
    assert!(env.paths.model_dir("tiny").join("vocabulary.txt").exists());
    assert!(!env.paths.model_dir("tiny").join("README.md").exists());
    assert!(!env.paths.model_dir("tiny").join(".gitattributes").exists());
    assert!(!env.paths.model_dir("tiny").join("sub").exists());
    assert!(!env.paths.fw.join("runtime.zip").exists(), "o zip é apagado depois de descompactado");
    assert!(!env.paths.model_dir("tiny").join("model.bin.part").exists());

    // O model.bin é o último arquivo pedido (a pasta só conta como pronta com ele).
    let hits = fake.hits.lock().unwrap().clone();
    assert_eq!(hits.last().unwrap(), "/Systran/faster-whisper-tiny/resolve/main/model.bin");

    // Progresso: runtime e modelo vão a 100%, os arquivos auxiliares não aparecem, e termina em "starting".
    for stage in ["engine", "model"] {
        let events = stages(&env, stage);
        assert_eq!(events.last().unwrap()["percent"], 100, "{stage}");
        let percents: Vec<u64> = events.iter().map(|event| event["percent"].as_u64().unwrap()).collect();
        assert!(percents.windows(2).all(|pair| pair[0] <= pair[1]), "{stage}: {percents:?}");
    }
    assert!(stages(&env, "aux").is_empty());
    assert_eq!(env.progress.lock().unwrap().last().unwrap(), &json!({ "stage": "starting", "percent": 100 }));

    // O status mudou para instalado, e o app foi avisado.
    assert_eq!(env.engine.status(), json!({ "installed": true, "ready": false, "model": "tiny" }));
    assert_eq!(env.statuses.lock().unwrap().last().unwrap(), &json!({ "installed": true, "ready": false, "model": "tiny" }));
    assert!(!env.engine.is_installing());
}

#[tokio::test(flavor = "multi_thread")]
async fn sem_content_length_o_progresso_usa_o_tamanho_conhecido() {
    let fake = full_fake(false);
    let env = env(fake_sources, &fake.url());
    env.engine.install(Some("tiny".into())).await.unwrap();
    assert!(env.paths.model_ok("tiny"));

    let model = stages(&env, "model");
    // Sem o tamanho do servidor, vale o do catálogo (tiny = 75 MB) e a barra não passa de 99% antes do fim.
    assert!(model.iter().all(|event| event["totalMb"] == 75), "{model:?}");
    assert!(model[..model.len() - 1].iter().all(|event| event["percent"].as_u64().unwrap() < 100));
    assert_eq!(model.last().unwrap()["percent"], 100);
    let runtime = stages(&env, "engine");
    assert!(runtime.iter().all(|event| event["totalMb"] == 96), "{runtime:?}");
    assert_eq!(runtime.last().unwrap()["percent"], 100);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelar_apaga_o_parcial_e_libera_uma_nova_instalacao() {
    let zip = good_zip();
    let hang = Arc::new(AtomicBool::new(true));
    let fake = serve({
        let hang = hang.clone();
        move |path| match path {
            "/runtime.zip" => Reply::file(&zip, true),
            "/api/models/Systran/faster-whisper-tiny" => Reply::json(LISTING),
            "/Systran/faster-whisper-tiny/resolve/main/model.bin" if hang.load(Ordering::SeqCst) => {
                Reply::Hang { announced: 10_000_000, partial: vec![7; 4096] }
            }
            "/Systran/faster-whisper-tiny/resolve/main/model.bin" => Reply::file(MODEL_BIN, true),
            p if p.starts_with("/Systran/faster-whisper-tiny/resolve/main/") => Reply::file(b"{}", true),
            _ => Reply::Status(404),
        }
    });
    let env = env(fake_sources, &fake.url());
    let engine = env.engine.clone();
    let installing = tokio::spawn(async move { engine.install(Some("tiny".into())).await });
    // Espera o model.bin começar (o servidor falso já recebeu o pedido) e cancela.
    for _ in 0..200 {
        if fake.hits_of("/Systran/faster-whisper-tiny/resolve/main/model.bin") > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    env.engine.cancel();
    let error = tokio::time::timeout(Duration::from_secs(10), installing).await.expect("o cancelamento não demorou").unwrap().unwrap_err();
    assert!(error.contains("cancelada"), "{error}");
    assert!(!env.paths.model_dir("tiny").join("model.bin.part").exists());
    assert!(!env.paths.model_ok("tiny"));
    assert!(!env.engine.is_installing());
    assert_eq!(env.engine.status()["installed"], false);

    // Depois do cancelamento dá para instalar de novo (o runtime já estava pronto: só o modelo é baixado).
    hang.store(false, Ordering::SeqCst);
    env.engine.install(Some("tiny".into())).await.unwrap();
    assert!(env.paths.model_ok("tiny"));
    assert_eq!(fake.hits_of("/runtime.zip"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn instalacao_concorrente_reaproveita_a_mesma_e_o_start_recusa() {
    let zip = good_zip();
    let fake = serve(move |path| match path {
        "/runtime.zip" => Reply::Body { body: zip.clone(), content_length: true, chunks: 4, pause: Duration::from_millis(150) },
        "/api/models/Systran/faster-whisper-tiny" => Reply::json(LISTING),
        p if p.starts_with("/Systran/faster-whisper-tiny/resolve/main/") => Reply::file(MODEL_BIN, true),
        _ => Reply::Status(404),
    });
    let env = env(fake_sources, &fake.url());
    let (first, second) = (env.engine.clone(), env.engine.clone());
    let a = tokio::spawn(async move { first.install(Some("tiny".into())).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(env.engine.is_installing());
    let b = tokio::spawn(async move { second.install(Some("base".into())).await });
    let refused = env.engine.start(&json!({ "model": "tiny" })).await.unwrap_err();
    assert!(refused.message.contains("andamento"), "{refused}");
    a.await.unwrap().unwrap();
    b.await.unwrap().unwrap();
    // Uma instalação só: a segunda chamada (modelo "base") reaproveitou a primeira ("tiny").
    assert_eq!(fake.hits_of("/runtime.zip"), 1);
    assert_eq!(fake.hits_of("/api/models/Systran/faster-whisper-tiny"), 1);
    assert_eq!(fake.hits_of("/api/models/Systran/faster-whisper-base"), 0);
    assert!(env.paths.model_ok("tiny"));
    assert!(!env.engine.is_installing());
}

#[tokio::test(flavor = "multi_thread")]
async fn erro_http_falha_com_a_mensagem_e_libera_a_trava() {
    let fake = serve(|_| Reply::Status(503));
    let env = env(fake_sources, &fake.url());
    let error = env.engine.install(Some("tiny".into())).await.unwrap_err();
    assert!(error.contains("HTTP 503"), "{error}");
    assert!(!env.engine.is_installing());
    assert!(!env.paths.fw.join("runtime.zip.part").exists());
    // Outra tentativa roda de novo (e falha de novo), em vez de ficar presa na primeira.
    assert!(env.engine.install(Some("tiny".into())).await.is_err());
    assert_eq!(fake.hits_of("/runtime.zip"), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn zip_local_substitui_o_download_do_runtime() {
    let fake = full_fake(true);
    let local = tempfile::tempdir().unwrap();
    let zip_path = local.path().join("runtime.zip");
    fs::write(&zip_path, good_zip()).unwrap();
    let env = env(|base| Sources { runtime_zip: Some(zip_path.clone()), ..fake_sources(base) }, &fake.url());
    env.engine.install(Some("tiny".into())).await.unwrap();
    assert_eq!(fake.hits_of("/runtime.zip"), 0);
    assert!(env.paths.runtime_ok());
    assert_eq!(stages(&env, "engine"), [json!({ "stage": "engine", "percent": 100, "totalMb": 96 })]);
}

#[tokio::test(flavor = "multi_thread")]
async fn runtime_e_modelo_prontos_nao_baixam_de_novo() {
    let fake = full_fake(true);
    let env = env(fake_sources, &fake.url());
    env.engine.install(Some("tiny".into())).await.unwrap();
    let before = fake.hits.lock().unwrap().len();
    env.engine.install(Some("tiny".into())).await.unwrap();
    assert_eq!(fake.hits.lock().unwrap().len(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn pacote_incompleto_e_modelo_desconhecido_sao_recusados() {
    let incomplete = runtime_zip(&[("VERSION", b"v1"), ("server.py", b"")]);
    let fake = serve(move |path| if path == "/runtime.zip" { Reply::file(&incomplete, true) } else { Reply::Status(404) });
    let env1 = env(fake_sources, &fake.url());
    assert_eq!(env1.engine.install(None).await.unwrap_err(), "Pacote do motor incompleto");

    let fake = full_fake(true);
    let env2 = env(fake_sources, &fake.url());
    assert_eq!(env2.engine.install(Some("gigante".into())).await.unwrap_err(), "Modelo desconhecido: gigante");
}

#[tokio::test(flavor = "multi_thread")]
async fn comando_de_instalacao_so_roda_um_por_vez() {
    let env = env(fake_sources, "http://127.0.0.1:9");
    let guard = env.engine.begin_install_command().expect("livre");
    assert!(env.engine.is_busy());
    assert!(env.engine.begin_install_command().is_none());
    drop(guard);
    assert!(!env.engine.is_busy());
    assert!(env.engine.begin_install_command().is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn extracao_do_runtime_e_atomica() {
    // Zip truncado: a extração falha no meio. Nada de `fw` pela metade nem de `fw.tmp` esquecido.
    let zip = good_zip();
    let truncated = zip[..zip.len() / 2].to_vec();
    let fake = serve(move |path| if path == "/runtime.zip" { Reply::file(&truncated, true) } else { Reply::Status(404) });
    let env1 = env(fake_sources, &fake.url());
    assert!(env1.engine.install(None).await.is_err());
    assert!(!env1.paths.fw.exists() && !env1.paths.fw_staging().exists());
    assert!(!env1.paths.runtime_ok());

    // Um runtime antigo (outra versão) continua no lugar enquanto o novo não estiver completo.
    let fake = serve(|_| Reply::Status(503));
    let env2 = env(fake_sources, &fake.url());
    fs::create_dir_all(&env2.paths.fw).unwrap();
    fs::write(env2.paths.fw.join("VERSION"), "v0").unwrap();
    assert!(env2.engine.install(None).await.is_err());
    assert_eq!(fs::read_to_string(env2.paths.fw.join("VERSION")).unwrap(), "v0");
    assert!(!env2.paths.fw_staging().exists());

    // Com o zip bom, o antigo é trocado de uma vez e a pasta de trabalho some.
    let fake = full_fake(true);
    let env3 = env(fake_sources, &fake.url());
    fs::create_dir_all(env3.paths.fw.join("lixo")).unwrap();
    env3.engine.install(None).await.unwrap();
    assert!(env3.paths.runtime_ok() && !env3.paths.fw.join("lixo").exists() && !env3.paths.fw_staging().exists());
}
