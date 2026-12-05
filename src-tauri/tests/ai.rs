// IA e Obsidian contra um servidor HTTP falso (nada de APIs reais): `/chat/completions` com e
// sem streaming SSE e `/models`. Cobre os comandos pelo caminho real do IPC e o `ai.rs` direto.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use speaktoall_lib::{
    ai::{self, Ai, ChatCanceller, ChunkEmitter},
    config::Config,
    notes::Notes,
};
use tauri::{
    test::{mock_builder, mock_context, noop_assets, MockRuntime},
    Listener, Manager,
};

/// O que o servidor falso responde a um pedido.
#[derive(Clone)]
enum Reply {
    /// Corpo JSON com o status dado.
    Json(u16, String),
    /// SSE: cada pedaço é enviado e descarregado separadamente; depois, `hold` antes de fechar.
    Sse(Vec<Vec<u8>>, Duration),
    /// Erro HTTP cujo corpo nunca termina (anuncia 100 bytes e manda 3).
    StalledError(u16),
}

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    authorization: Option<String>,
    accept: Option<String>,
    body: Value,
}

struct Fake {
    base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Fake {
    /// `route` decide a resposta a partir do pedido; roda numa thread por conexão.
    fn start(route: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let route = Arc::new(route);
        let log = seen.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (route, log) = (route.clone(), log.clone());
                thread::spawn(move || {
                    let _ = serve(stream, &*route, &log);
                });
            }
        });
        Fake { base, seen }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

fn serve(mut stream: TcpStream, route: &dyn Fn(&Seen) -> Reply, log: &Mutex<Vec<Seen>>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
    let (mut length, mut authorization, mut accept) = (0usize, None, None);
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let value = value.trim().to_string();
            match name.to_ascii_lowercase().as_str() {
                "content-length" => length = value.parse().unwrap_or(0),
                "authorization" => authorization = Some(value),
                "accept" => accept = Some(value),
                _ => {}
            }
        }
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    let seen = Seen { method, path, authorization, accept, body: serde_json::from_slice(&body).unwrap_or(Value::Null) };
    log.lock().unwrap().push(seen.clone());
    match route(&seen) {
        Reply::Json(status, text) => {
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                text.len()
            );
            stream.write_all(head.as_bytes())?;
            stream.write_all(text.as_bytes())?;
        }
        Reply::StalledError(status) => {
            stream.write_all(format!("HTTP/1.1 {status} X
Content-Length: 100

abc").as_bytes())?;
            stream.flush()?;
            thread::sleep(Duration::from_secs(20));
        }
        Reply::Sse(pieces, hold) => {
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n")?;
            stream.flush()?;
            for piece in pieces {
                stream.write_all(&piece)?;
                stream.flush()?;
                thread::sleep(Duration::from_millis(40));
            }
            thread::sleep(hold);
        }
    }
    Ok(())
}

fn completion(content: &str) -> Reply {
    Reply::Json(200, json!({ "choices": [{ "message": { "content": content } }] }).to_string())
}

fn settings(base: &str) -> Value {
    json!({ "aiBaseUrl": format!("{base}/"), "aiModel": "modelo-x", "aiApiKey": "" })
}

fn run<T>(future: impl std::future::Future<Output = T>) -> T {
    tauri::async_runtime::block_on(future)
}

fn emitter() -> (ChunkEmitter, Arc<Mutex<Vec<Value>>>) {
    let chunks = Arc::new(Mutex::new(Vec::new()));
    let sink = chunks.clone();
    (Arc::new(move |chunk| sink.lock().unwrap().push(chunk)), chunks)
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(10), "tempo esgotado esperando: {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/* ---------- resumo ---------- */

#[test]
fn resume_com_json_dentro_de_cerca_e_normaliza_o_resumo() {
    let fake = Fake::start(|_| completion("Claro!\n```json\n{\"title\": \" Título novo \", \"summary\": \"a\\n- b\\n2) c\"}\n```"));
    let note = json!({ "title": "Velho", "text": "texto da nota", "language": "pt" });
    let result = run(ai::summarize(&note, &settings(&fake.base))).unwrap();
    assert_eq!(result, json!({ "title": "Título novo", "summary": "• a\n• b\n• c" }));

    let seen = fake.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!((seen[0].method.as_str(), seen[0].path.as_str()), ("POST", "/v1/chat/completions"));
    // Mesmos parâmetros do JS: modelo, sem streaming, temperatura 0.2, sistema + usuário.
    assert_eq!(seen[0].body["model"], "modelo-x");
    assert_eq!(seen[0].body["stream"], false);
    assert_eq!(seen[0].body["temperature"], 0.2);
    assert_eq!(seen[0].body["messages"][1], json!({ "role": "user", "content": "texto da nota" }));
    assert!(seen[0].body["messages"][0]["content"].as_str().unwrap().contains("idioma da nota: pt."));
}

#[test]
fn bearer_so_vai_quando_ha_chave() {
    let fake = Fake::start(|_| completion("{\"title\":\"t\",\"summary\":\"s\"}"));
    let note = json!({ "text": "x" });
    run(ai::summarize(&note, &settings(&fake.base))).unwrap();
    let mut with_key = settings(&fake.base);
    with_key["aiApiKey"] = json!("  sk-segredo ");
    run(ai::summarize(&note, &with_key)).unwrap();
    let seen = fake.seen();
    assert_eq!(seen[0].authorization, None);
    assert_eq!(seen[1].authorization.as_deref(), Some("Bearer sk-segredo"));
}

#[test]
fn resumo_corta_o_texto_em_60000_caracteres() {
    let fake = Fake::start(|_| completion("{\"title\":\"t\",\"summary\":\"s\"}"));
    let text = "é".repeat(70_000);
    run(ai::summarize(&json!({ "text": text }), &settings(&fake.base))).unwrap();
    let sent = fake.seen()[0].body["messages"][1]["content"].as_str().unwrap().chars().count();
    assert_eq!(sent, 60_000);
}

#[test]
fn erro_http_do_resumo_traz_status_e_corpo() {
    let fake = Fake::start(|_| Reply::Json(500, "falhou feio".into()));
    let error = run(ai::summarize(&json!({ "text": "x" }), &settings(&fake.base))).unwrap_err();
    assert_eq!(error, "HTTP 500: falhou feio");
}

#[test]
fn resposta_sem_json_vira_erro_claro() {
    let fake = Fake::start(|_| completion("não sei resumir isso"));
    let error = run(ai::summarize(&json!({ "text": "x" }), &settings(&fake.base))).unwrap_err();
    assert_eq!(error, "Resposta da IA não contém JSON válido");
}

#[test]
fn servidor_fora_do_ar_devolve_erro_e_nao_trava() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let result = run(ai::summarize(&json!({ "text": "x" }), &settings(&format!("http://127.0.0.1:{port}/v1"))));
    assert!(result.is_err());
}

/* ---------- categorizar e modelos ---------- */

#[test]
fn categoriza_normalizando_tags_e_pasta() {
    let reply = json!({
        "title": " Reunião ", "folder": "\\Trabalho\\Clientes/", "tags": ["#Venda  Grande", "venda-grande", "B", "c", "d", "e", "f"],
        "body": " corpo limpo "
    });
    let fake = Fake::start(move |_| completion(&reply.to_string()));
    let ctx = json!({ "folders": ["A"], "tags": ["t"], "presets": ["Trabalho", ""], "autoDetect": false, "defaultFolder": "Padrão" });
    let result = run(ai::categorize(&json!({ "title": "t", "text": "bruto" }), &ctx, &settings(&fake.base))).unwrap();
    assert_eq!(
        result,
        json!({ "title": "Reunião", "folder": "Trabalho/Clientes", "tags": ["venda-grande", "b", "c", "d", "e"], "body": "corpo limpo" })
    );
    let prompt = fake.seen()[0].body["messages"][0]["content"].as_str().unwrap().to_string();
    assert!(prompt.contains("Use SOMENTE estas categorias (como pasta ou tag): Trabalho."));
    assert!(prompt.contains("Pastas existentes: A\nTags existentes: t\n"));
}

#[test]
fn categoriza_com_padroes_quando_a_ia_omite_campos() {
    let fake = Fake::start(|_| completion("{\"tags\": \"x, Y z\"}"));
    let ctx = json!({ "folders": [], "tags": [], "presets": [], "autoDetect": true, "defaultFolder": "SpeakToAll" });
    let result = run(ai::categorize(&json!({ "title": "Meu título", "text": "texto" }), &ctx, &settings(&fake.base))).unwrap();
    assert_eq!(result, json!({ "title": "Meu título", "folder": "SpeakToAll", "tags": ["x", "y-z"], "body": "texto" }));
    let prompt = fake.seen()[0].body["messages"][0]["content"].as_str().unwrap().to_string();
    assert!(prompt.contains("Prefira pastas e tags que já existem"));
    assert!(prompt.contains("Pastas existentes: (nenhuma)"));
}

#[test]
fn lista_modelos_ordenados_e_sem_ids_vazios() {
    let fake = Fake::start(|seen| {
        assert_eq!((seen.method.as_str(), seen.path.as_str()), ("GET", "/v1/models"));
        Reply::Json(200, json!({ "data": [{ "id": "b" }, { "id": "" }, { "id": "a" }, { "id": 3 }] }).to_string())
    });
    assert_eq!(run(ai::list_models(&settings(&fake.base))).unwrap(), ["3", "a", "b"]);
}

#[test]
fn erro_http_dos_modelos() {
    let fake = Fake::start(|_| Reply::Json(401, "sem chave".into()));
    assert_eq!(run(ai::list_models(&settings(&fake.base))).unwrap_err(), "HTTP 401: sem chave");
}

/* ---------- chat em streaming ---------- */

fn sse(pieces: &[&str]) -> Reply {
    Reply::Sse(pieces.iter().map(|piece| piece.as_bytes().to_vec()).collect(), Duration::ZERO)
}

#[test]
fn chat_junta_linhas_sse_quebradas_no_meio() {
    // Quebras no meio da palavra "data:", no meio do JSON e no meio de um caractere UTF-8 ("ã").
    let line1 = "data: {\"choices\":[{\"delta\":{\"content\":\"Olá \"}}]}\n\n";
    let line2 = "data: {\"choices\":[{\"delta\":{\"content\":\"mãe\"}}]}\r\n\r\n: comentario\n";
    let line3 = "data: {\"choices\":[{\"delta\":{}}]}\ndata: não é json\ndata: {\"choices\":[{\"delta\":{\"content\":\"!\"}}]}\n";
    let bytes = [line1, line2, line3, "data: [DONE]\n", "data: {\"choices\":[{\"delta\":{\"content\":\"depois\"}}]}\n"].concat().into_bytes();
    let cut = |text: &str, from: usize| bytes.windows(text.len()).position(|window| window == text.as_bytes()).unwrap() + from;
    let marks = [cut("data: {\"choices\":[{\"delta\":{\"content\":\"Olá", 3), cut("mãe", 2), cut("\"content\":\"!\"", 5), cut("[DONE]", 2)];
    let mut pieces = Vec::new();
    let mut last = 0;
    for mark in marks {
        pieces.push(bytes[last..mark].to_vec());
        last = mark;
    }
    pieces.push(bytes[last..].to_vec());
    let fake = Fake::start(move |_| Reply::Sse(pieces.clone(), Duration::ZERO));

    let (emit, chunks) = emitter();
    let note = json!({ "title": "Nota", "text": "contexto" });
    let messages = json!([{ "role": "user", "content": "oi", "extra": 1 }]);
    run(ai::chat_stream(&note, &messages, &settings(&fake.base), &emit, &ChatCanceller::new()));
    // Nada depois do [DONE] e o fim sempre sinalizado.
    assert_eq!(
        *chunks.lock().unwrap(),
        [json!({ "delta": "Olá " }), json!({ "delta": "mãe" }), json!({ "delta": "!" }), json!({ "done": true })]
    );

    let seen = fake.seen();
    assert_eq!(seen[0].accept.as_deref(), Some("text/event-stream"));
    assert_eq!(seen[0].body["stream"], true);
    assert!(seen[0].body.get("temperature").is_none());
    assert_eq!(seen[0].body["messages"][1], json!({ "role": "user", "content": "oi" }));
    assert!(seen[0].body["messages"][0]["content"].as_str().unwrap().ends_with("Texto:\ncontexto"));
}

#[test]
fn chat_com_erro_http_emite_error_e_done() {
    let fake = Fake::start(|_| Reply::Json(429, "devagar".into()));
    let (emit, chunks) = emitter();
    run(ai::chat_stream(&json!({ "text": "x" }), &json!([]), &settings(&fake.base), &emit, &ChatCanceller::new()));
    assert_eq!(*chunks.lock().unwrap(), [json!({ "error": "HTTP 429: devagar" }), json!({ "done": true })]);
}

#[test]
fn chat_novo_cancela_o_anterior() {
    let calls = Arc::new(Mutex::new(0));
    let fake = Fake::start(move |_| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        if *calls == 1 {
            // O primeiro chat manda um pedaço e fica pendurado.
            Reply::Sse(vec![b"data: {\"choices\":[{\"delta\":{\"content\":\"lento\"}}]}\n".to_vec()], Duration::from_secs(20))
        } else {
            sse(&["data: {\"choices\":[{\"delta\":{\"content\":\"rápido\"}}]}\n", "data: [DONE]\n"])
        }
    });
    let ai = Arc::new(Ai::new());
    let (first_emit, first) = emitter();
    let (second_emit, second) = emitter();
    ai.start_chat(json!({ "text": "x" }), json!([]), settings(&fake.base), first_emit);
    wait_for("primeiro pedaço do chat 1", || first.lock().unwrap().iter().any(|chunk| chunk["delta"] == "lento"));
    ai.start_chat(json!({ "text": "x" }), json!([]), settings(&fake.base), second_emit);
    wait_for("fim do chat 2", || second.lock().unwrap().iter().any(|chunk| chunk["done"] == true));
    wait_for("fim do chat 1", || first.lock().unwrap().iter().any(|chunk| chunk["done"] == true));
    assert_eq!(*first.lock().unwrap(), [json!({ "delta": "lento" }), json!({ "error": "cancelado" }), json!({ "done": true })]);
    assert_eq!(*second.lock().unwrap(), [json!({ "delta": "rápido" }), json!({ "done": true })]);
}

#[test]
fn corpo_de_erro_parado_ainda_pode_ser_cancelado() {
    let fake = Fake::start(|_| Reply::StalledError(500));
    let (emit, chunks) = emitter();
    let cancel = Arc::new(ChatCanceller::new());
    let later = cancel.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(500));
        later.cancel();
    });
    let start = Instant::now();
    run(ai::chat_stream(&json!({ "text": "x" }), &json!([]), &settings(&fake.base), &emit, &cancel));
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(*chunks.lock().unwrap(), [json!({ "error": "cancelado" }), json!({ "done": true })]);
}

/* ---------- comandos pelo IPC ---------- */

struct World {
    _data: tempfile::TempDir,
    vault: tempfile::TempDir,
    app: tauri::App<MockRuntime>,
    notes: Arc<Notes>,
}

fn world(saved: Value) -> World {
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let mut saved = saved;
    if saved.get("obsidianVault").is_none() {
        saved["obsidianVault"] = json!(vault.path().to_string_lossy());
    }
    fs::write(data.path().join("settings.json"), saved.to_string()).unwrap();
    let app = mock_builder()
        .manage(Mutex::new(Config::init(data.path())))
        .invoke_handler(tauri::generate_handler![
            speaktoall_lib::commands::ai_summarize,
            speaktoall_lib::commands::ai_chat,
            speaktoall_lib::commands::ai_models,
            speaktoall_lib::commands::obsidian_status,
            speaktoall_lib::commands::obsidian_suggest,
            speaktoall_lib::commands::obsidian_write,
            speaktoall_lib::commands::obsidian_open
        ])
        .build(mock_context(noop_assets()))
        .unwrap();
    let notes = Arc::new(Notes::init(&data.path().join("notes"), Some(&data.path().join("audio"))));
    app.manage(notes.clone());
    app.manage(Arc::new(Ai::new()));
    World { _data: data, vault, app, notes }
}

fn invoke(world: &World, cmd: &str, body: Value) -> Result<Value, Value> {
    let webview = match world.app.get_webview_window("main") {
        Some(webview) => webview,
        None => tauri::WebviewWindowBuilder::new(&world.app, "main", tauri::WebviewUrl::App("index.html".into())).build().unwrap(),
    };
    let response = tauri::test::get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: cmd.into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(body),
            headers: tauri::http::HeaderMap::new(),
            invoke_key: tauri::test::INVOKE_KEY.to_string(),
        },
    );
    response.map(|body| body.deserialize::<Value>().unwrap())
}

#[test]
fn ai_summarize_grava_titulo_e_resumo_na_nota() {
    let fake = Fake::start(|_| completion("{\"title\":\"Título da IA\",\"summary\":\"um\\ndois\"}"));
    let world = world(json!({ "aiBaseUrl": fake.base, "aiModel": "m" }));
    let note = world.notes.create(json!({ "title": "Antigo", "text": "conteúdo" })).unwrap();
    let id = note["id"].as_str().unwrap();

    let result = invoke(&world, "ai_summarize", json!({ "id": id })).unwrap();
    assert_eq!(result, json!({ "title": "Título da IA", "summary": "• um\n• dois" }));
    let saved = world.notes.get(id).unwrap();
    assert_eq!((saved["title"].as_str(), saved["summary"].as_str()), (Some("Título da IA"), Some("• um\n• dois")));

    assert!(invoke(&world, "ai_summarize", json!({ "id": "inexistente" })).is_err());
}

#[test]
fn ai_chat_emite_ai_chunk_aos_poucos() {
    let fake = Fake::start(|_| sse(&["data: {\"choices\":[{\"delta\":{\"content\":\"Oi\"}}]}\n", "data: {\"choices\":[{\"delta\":{\"content\":\" você\"}}]}\n", "data: [DONE]\n"]));
    let world = world(json!({ "aiBaseUrl": fake.base }));
    let note = world.notes.create(json!({ "text": "conteúdo" })).unwrap();
    let chunks = Arc::new(Mutex::new(Vec::new()));
    world.app.listen("ai:chunk", {
        let chunks = chunks.clone();
        move |event| chunks.lock().unwrap().push(serde_json::from_str::<Value>(event.payload()).unwrap())
    });

    // Volta na hora, sem esperar a resposta.
    let result = invoke(&world, "ai_chat", json!({ "id": note["id"], "messages": [{ "role": "user", "content": "oi" }] }));
    assert_eq!(result.unwrap(), Value::Null);
    wait_for("done do chat", || chunks.lock().unwrap().iter().any(|chunk| chunk["done"] == true));
    assert_eq!(*chunks.lock().unwrap(), [json!({ "delta": "Oi" }), json!({ "delta": " você" }), json!({ "done": true })]);
}

#[test]
fn ai_models_lista_os_ids() {
    let fake = Fake::start(|_| Reply::Json(200, json!({ "data": [{ "id": "z" }, { "id": "a" }] }).to_string()));
    let world = world(json!({ "aiBaseUrl": fake.base }));
    assert_eq!(invoke(&world, "ai_models", json!({})).unwrap(), json!(["a", "z"]));
}

#[test]
fn obsidian_status_e_sugestao_com_ia() {
    let fake = Fake::start(|_| completion("{\"title\":\"Sugerido\",\"folder\":\"Ideias\",\"tags\":[\"x\"],\"body\":\"corpo\"}"));
    let world = world(json!({ "aiBaseUrl": fake.base, "obsidianCategories": "Trabalho, Casa\nIdeias" }));
    fs::create_dir_all(world.vault.path().join("Ideias")).unwrap();
    fs::write(world.vault.path().join("Ideias/a.md"), "---\ntags: [velha]\n---\n").unwrap();
    assert_eq!(invoke(&world, "obsidian_status", json!({})).unwrap(), json!({ "exists": true, "isVault": false }));
    fs::create_dir(world.vault.path().join(".obsidian")).unwrap();
    assert_eq!(invoke(&world, "obsidian_status", json!({})).unwrap(), json!({ "exists": true, "isVault": true }));

    let note = world.notes.create(json!({ "title": "Original", "text": "bruto" })).unwrap();
    let suggestion = invoke(&world, "obsidian_suggest", json!({ "id": note["id"] })).unwrap();
    assert_eq!(suggestion["aiError"], Value::Null);
    assert_eq!(suggestion["folders"], json!(["Ideias"]));
    assert_eq!(suggestion["tags"], json!(["velha"]));
    assert_eq!(suggestion["presets"], json!(["Trabalho", "Casa", "Ideias"]));
    assert_eq!(suggestion["suggestion"]["title"], "Sugerido");
}

#[test]
fn obsidian_suggest_com_ia_fora_do_ar_devolve_os_padroes_e_o_erro() {
    let fake = Fake::start(|_| Reply::Json(503, "indisponível".into()));
    let world = world(json!({ "aiBaseUrl": fake.base, "obsidianFolder": "SpeakToAll" }));
    let note = world.notes.create(json!({ "title": "Original", "text": "bruto" })).unwrap();
    let suggestion = invoke(&world, "obsidian_suggest", json!({ "id": note["id"] })).unwrap();
    assert_eq!(suggestion["aiError"], "HTTP 503: indisponível");
    assert_eq!(
        suggestion["suggestion"],
        json!({ "title": "Original", "folder": "SpeakToAll", "tags": [], "body": "bruto" })
    );
}

#[test]
fn obsidian_write_grava_no_vault_e_guarda_obsidian_path() {
    let world = world(json!({}));
    let note = world.notes.create(json!({ "title": "Nota", "text": "bruto", "source": "import", "durationMs": 4000 })).unwrap();
    let id = note["id"].as_str().unwrap();
    let data = json!({ "title": "Minha Nota", "folder": "../Fora/Dentro", "tags": ["a"], "body": "corpo" });

    let first = invoke(&world, "obsidian_write", json!({ "id": id, "data": data })).unwrap();
    assert_eq!(first["path"], "Fora/Dentro/Minha Nota.md");
    // Sem a pasta `.obsidian` não há link para abrir.
    assert_eq!(first["uri"], Value::Null);
    let written = fs::read_to_string(world.vault.path().join("Fora/Dentro/Minha Nota.md")).unwrap();
    assert!(written.contains("# Minha Nota\n\ncorpo\n") && written.contains("origin: \"import\"") && written.contains("duration: 4"));
    assert_eq!(world.notes.get(id).unwrap()["obsidianPath"], "Fora/Dentro/Minha Nota.md");

    // Com `.obsidian/` o link vem junto; e nunca sobrescreve.
    fs::create_dir(world.vault.path().join(".obsidian")).unwrap();
    let second = invoke(&world, "obsidian_write", json!({ "id": id, "data": data })).unwrap();
    assert_eq!(second["path"], "Fora/Dentro/Minha Nota 2.md");
    assert!(second["uri"].as_str().unwrap().starts_with("obsidian://open?vault="));
    assert!(second["uri"].as_str().unwrap().ends_with("&file=Fora%2FDentro%2FMinha%20Nota%202"));

    assert!(invoke(&world, "obsidian_write", json!({ "id": "inexistente", "data": data })).is_err());
}

#[test]
fn obsidian_write_sem_pasta_valida_falha() {
    let temp = tempfile::tempdir().unwrap();
    for vault in [String::new(), temp.path().join("nao-existe").to_string_lossy().into_owned()] {
        let world = world(json!({ "obsidianVault": vault }));
        let note = world.notes.create(json!({ "text": "x" })).unwrap();
        let error = invoke(&world, "obsidian_write", json!({ "id": note["id"], "data": { "title": "x" } })).unwrap_err();
        assert!(error.as_str().unwrap().contains("Pasta de destino"), "{error}");
        assert!(invoke(&world, "obsidian_suggest", json!({ "id": note["id"] })).is_err());
    }
}

#[test]
fn obsidian_open_sem_caminho_nao_faz_nada() {
    let world = world(json!({}));
    assert_eq!(invoke(&world, "obsidian_open", json!({ "rel": "" })).unwrap(), Value::Null);
}
