// IA opcional via endpoint compatível com OpenAI (padrão: Ollama em localhost:11434/v1).
//
// Porte de `test/reference/ai.js`: mesmos prompts, mesmos parâmetros e as mesmas mensagens de erro.
// O streaming é lido como SSE e cada pedaço vira o evento `ai:chunk` (`{delta}`, `{error}` ou
// `{done:true}`). Um chat novo cancela o anterior, como o `AbortController` do Electron.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Map, Value};

use crate::js;

const SUMMARY_TIMEOUT: Duration = Duration::from_secs(180);
const CHAT_CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
const CHAT_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const MODELS_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CONTEXT_CHARS: usize = 60000;
const DEFAULT_BASE_URL: &str = "http://localhost:11434/v1";

/// Quem recebe os pedaços do chat (o comando emite `ai:chunk`).
pub type ChunkEmitter = Arc<dyn Fn(Value) + Send + Sync>;

/// Base do endpoint sem as barras do fim (`String(s.aiBaseUrl || padrão).replace(/\/+$/, '')`).
pub fn base_url(settings: &Value) -> String {
    let raw = match settings.get("aiBaseUrl") {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        Some(value) if js::is_truthy(Some(value)) => js::string(Some(value)),
        _ => DEFAULT_BASE_URL.to_string(),
    };
    raw.trim_end_matches('/').to_string()
}

/// Cabeçalhos da chamada; a chave só entra quando existe (servidores locais a ignoram).
fn headers(settings: &Value, accept_event_stream: bool) -> Result<HeaderMap, String> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if accept_event_stream {
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
    }
    let key = js::trim(&js::text(settings.get("aiApiKey"))).to_string();
    if !key.is_empty() {
        let value = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|error| error.to_string())?;
        headers.insert(AUTHORIZATION, value);
    }
    Ok(headers)
}

/// Objeto com `model`, `stream`, `temperature` e `messages`, na ordem do JS.
fn completion_body(settings: &Value, messages: Vec<Value>, stream: bool, temperature: Option<f64>) -> Value {
    let mut body = Map::new();
    if let Some(model) = settings.get("aiModel") {
        body.insert("model".into(), model.clone());
    }
    body.insert("stream".into(), Value::Bool(stream));
    if let Some(temperature) = temperature {
        body.insert("temperature".into(), Value::from(temperature));
    }
    body.insert("messages".into(), Value::Array(messages));
    Value::Object(body)
}

/// Extrai o primeiro objeto `{...}` balanceado de uma resposta (tolera ```json e texto extra).
/// Porte literal de `extractJson` do `ai.js`.
pub fn extract_json(text: &str) -> Option<Value> {
    let bytes = text.as_bytes();
    let mut search = 0;
    while let Some(offset) = text[search..].find('{') {
        let start = search + offset;
        let mut depth = 0i32;
        let mut in_string = false;
        let mut escaped = false;
        for index in start..bytes.len() {
            let character = bytes[index];
            if in_string {
                if escaped {
                    escaped = false;
                } else if character == b'\\' {
                    escaped = true;
                } else if character == b'"' {
                    in_string = false;
                }
                continue;
            }
            match character {
                b'"' => in_string = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        if let Ok(value) = serde_json::from_slice::<Value>(&bytes[start..=index]) {
                            return Some(value);
                        }
                        // Não é JSON válido: tenta o próximo "{".
                        break;
                    }
                }
                _ => {}
            }
        }
        search = start + 1;
    }
    None
}

/// `normalizeSummary` do JS: uma linha por item, cada uma começando com "• ".
pub fn normalize_summary(summary: Option<&Value>) -> String {
    let summary = match summary {
        Some(Value::Array(items)) => Value::String(
            items
                .iter()
                .map(|item| if matches!(item, Value::Null) { String::new() } else { js::string(Some(item)) })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        Some(value) => value.clone(),
        None => Value::Null,
    };
    js::text(Some(&summary))
        .split('\n')
        .map(|line| js::trim(line.strip_suffix('\r').unwrap_or(line)))
        .filter(|line| !line.is_empty())
        .map(|line| {
            if line.starts_with("• ") {
                line.to_string()
            } else {
                format!("• {}", strip_bullet(line))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `l.replace(/^([-*•]|\d+[.)])\s*/, '')`.
fn strip_bullet(line: &str) -> &str {
    let mut rest = line;
    let mut stripped = false;
    if let Some(after) = rest.strip_prefix(|character: char| matches!(character, '-' | '*' | '•')) {
        rest = after;
        stripped = true;
    } else {
        let digits = rest.chars().take_while(|character| character.is_ascii_digit()).count();
        if digits > 0 {
            let after_digits = &rest[digits..];
            if after_digits.starts_with('.') || after_digits.starts_with(')') {
                rest = &after_digits[1..];
                stripped = true;
            }
        }
    }
    if stripped {
        rest.trim_start_matches(js::is_space)
    } else {
        line
    }
}

/// `String(valor).trim().replace(/^#+/, '').replace(/\s+/g, '-').toLowerCase()`.
pub fn normalize_tag(tag: &Value) -> String {
    let text = js::string(Some(tag));
    let trimmed = js::trim(&text).trim_start_matches('#');
    let mut out = String::with_capacity(trimmed.len());
    let mut in_space = false;
    for character in trimmed.chars() {
        if js::is_space(character) {
            if !in_space {
                out.push('-');
            }
            in_space = true;
        } else {
            in_space = false;
            out.extend(character.to_lowercase());
        }
    }
    out
}

/// `String(f || '').trim().replace(/\\/g, '/').replace(/^\/+|\/+$/g, '')`.
pub fn normalize_folder(folder: Option<&Value>) -> String {
    let text = js::trim(&js::text(folder)).replace('\\', "/");
    text.trim_matches('/').to_string()
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder().build().map_err(|error| error.to_string())
}

fn chat_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(CHAT_CONNECT_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())
}

/// `HTTP <status>[: <até 300 caracteres do corpo>]`.
async fn http_error(response: reqwest::Response) -> String {
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    let body: String = body.chars().take(300).collect();
    if body.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {body}")
    }
}

fn request_error(error: reqwest::Error) -> String {
    if error.is_timeout() {
        "Tempo esgotado aguardando a IA".into()
    } else {
        error.to_string()
    }
}

/// Uma chamada sem streaming que deve devolver um objeto JSON (`completeJson` do JS).
async fn complete_json(system: &str, text: &str, settings: &Value) -> Result<Value, String> {
    let url = format!("{}/chat/completions", base_url(settings));
    let user = js::utf16_slice(text, 0, MAX_CONTEXT_CHARS);
    let messages = vec![
        json!({ "role": "system", "content": system }),
        json!({ "role": "user", "content": user }),
    ];
    let body = completion_body(settings, messages, false, Some(0.2));
    let response = client()?
        .post(url)
        .headers(headers(settings, false)?)
        .timeout(SUMMARY_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(request_error)?;
    if !response.status().is_success() {
        return Err(http_error(response).await);
    }
    let data: Value = response.json().await.map_err(|error| error.to_string())?;
    let content = data
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"));
    extract_json(&js::text(content)).ok_or_else(|| "Resposta da IA não contém JSON válido".into())
}

fn system_summary(note: &Value) -> String {
    let lang = if js::is_truthy(note.get("language")) {
        js::string(note.get("language"))
    } else {
        "o mesmo idioma do texto".into()
    };
    format!(
        "Você é um assistente que resume transcrições. Responda APENAS com JSON estrito, sem texto extra, no formato \
         {{\"title\": \"...\", \"summary\": \"...\"}}. \"title\" é um título curto (até 8 palavras). \"summary\" tem de 3 a 5 linhas, \
         separadas por \\n, cada uma começando com \"• \". Escreva o título e o resumo no idioma da nota: {lang}."
    )
}

/// `summarize(note, settings)` → `{title, summary}`. Não grava na nota (isso é do comando).
pub async fn summarize(note: &Value, settings: &Value) -> Result<Value, String> {
    let obj = complete_json(&system_summary(note), &js::text(note.get("text")), settings).await?;
    let title = if js::is_truthy(obj.get("title")) {
        js::string(obj.get("title"))
    } else if js::is_truthy(note.get("title")) {
        js::string(note.get("title"))
    } else {
        String::new()
    };
    Ok(json!({
        "title": js::trim(&title).to_string(),
        "summary": normalize_summary(obj.get("summary")),
    }))
}

fn preset_list(ctx: &Value) -> Vec<String> {
    ctx.get("presets")
        .and_then(Value::as_array)
        .map(|presets| {
            presets
                .iter()
                .filter(|preset| js::is_truthy(Some(preset)))
                .map(|preset| js::string(Some(preset)))
                .collect()
        })
        .unwrap_or_default()
}

fn context_list(ctx: &Value, key: &str) -> String {
    let items = ctx.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    let items: Vec<String> = items.iter().take(200).map(|item| js::string(Some(item))).collect();
    if items.is_empty() {
        "(nenhuma)".into()
    } else {
        items.join(", ")
    }
}

/// `categorize(note, ctx, settings)` → `{title, folder, tags, body}`.
pub async fn categorize(note: &Value, ctx: &Value, settings: &Value) -> Result<Value, String> {
    let lang = if js::is_truthy(note.get("language")) {
        js::string(note.get("language"))
    } else {
        "o mesmo idioma do texto".into()
    };
    let presets = preset_list(ctx);
    // `ctx.autoDetect === false`: só o `false` de verdade, não qualquer valor falso.
    let use_only_presets = ctx.get("autoDetect") == Some(&Value::Bool(false)) && !presets.is_empty();
    let rules = if use_only_presets {
        format!("Use SOMENTE estas categorias (como pasta ou tag): {}.", presets.join(", "))
    } else {
        let mut rules = "Prefira pastas e tags que já existem; crie uma nova só se nenhuma servir.".to_string();
        if !presets.is_empty() {
            rules.push_str(&format!(" Categorias preferidas do usuário: {}.", presets.join(", ")));
        }
        rules
    };
    let folders = context_list(ctx, "folders");
    let tags_known = context_list(ctx, "tags");
    let system = format!(
        "Você organiza transcrições de voz em notas do Obsidian. Responda APENAS com JSON estrito, sem texto extra, no formato \
         {{\"title\": \"...\", \"folder\": \"...\", \"tags\": [\"...\"], \"body\": \"...\"}}. \
         \"title\": até 8 palavras, sem os caracteres \\\\ / : * ? \" < > |. \
         \"folder\": caminho relativo dentro do vault, separado por \"/\" (vazio = raiz). \
         \"tags\": de 1 a 5 tags em minúsculas, sem \"#\", com \"-\" no lugar de espaços. \
         \"body\": a transcrição em Markdown limpo (parágrafos, listas e subtítulos quando fizer sentido), \
         corrigindo a pontuação mas SEM inventar nem remover informações. {rules}\n\n\
         Pastas existentes: {folders}\n\
         Tags existentes: {tags_known}\n\
         Escreva no idioma da nota: {lang}."
    );

    let obj = complete_json(&system, &js::text(note.get("text")), settings).await?;

    let mut tags = Vec::new();
    match obj.get("tags") {
        Some(Value::Array(items)) => {
            for item in items {
                let tag = normalize_tag(item);
                if !tag.is_empty() && !tags.contains(&tag) {
                    tags.push(tag);
                }
            }
        }
        other => {
            let raw = js::text(other);
            for part in raw.split(',') {
                let tag = normalize_tag(&Value::String(part.into()));
                if !tag.is_empty() && !tags.contains(&tag) {
                    tags.push(tag);
                }
            }
        }
    }
    tags.truncate(5);

    let folder_value = match obj.get("folder") {
        Some(Value::Null) | None => ctx.get("defaultFolder"),
        Some(value) => Some(value),
    };
    let title = match obj.get("title") {
        Some(value) if js::is_truthy(Some(value)) => js::string(Some(value)),
        _ => js::text(note.get("title")),
    };
    let body = match obj.get("body") {
        Some(value) if js::is_truthy(Some(value)) => js::string(Some(value)),
        _ => js::text(note.get("text")),
    };

    Ok(json!({
        "title": js::trim(&title).to_string(),
        "folder": normalize_folder(folder_value),
        "tags": tags,
        "body": js::trim(&body).to_string(),
    }))
}

/// `listModels(settings)` → ids de `GET /models`, ordenados como o `Array.sort()` do JS.
pub async fn list_models(settings: &Value) -> Result<Vec<String>, String> {
    let url = format!("{}/models", base_url(settings));
    let response = client()?
        .get(url)
        .headers(headers(settings, false)?)
        .timeout(MODELS_TIMEOUT)
        .send()
        .await
        .map_err(request_error)?;
    if !response.status().is_success() {
        return Err(http_error(response).await);
    }
    let data: Value = response.json().await.map_err(|error| error.to_string())?;
    let mut models: Vec<String> = data
        .get("data")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| js::string(item.get("id")))
                .filter(|id| !id.is_empty())
                .collect()
        })
        .unwrap_or_default();
    models.sort();
    Ok(models)
}

/// Cancelamento de um chat em andamento (o equivalente ao `AbortController` por chat).
pub struct ChatCanceller {
    cancelled: AtomicBool,
    notify: tokio::sync::Notify,
}

impl Default for ChatCanceller {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatCanceller {
    pub fn new() -> ChatCanceller {
        ChatCanceller { cancelled: AtomicBool::new(false), notify: tokio::sync::Notify::new() }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        // `notify_one` guarda um aviso se ninguém estiver esperando: não existe janela
        // entre marcar o cancelamento e o `select!` começar a esperar.
        self.notify.notify_one();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    async fn wait(&self) {
        if self.is_cancelled() {
            return;
        }
        self.notify.notified().await;
    }
}

/// Estado global de um chat por app: guarda o cancelamento do chat atual.
pub struct Ai {
    current: Mutex<Option<Arc<ChatCanceller>>>,
}

impl Default for Ai {
    fn default() -> Self {
        Self::new()
    }
}

impl Ai {
    pub fn new() -> Ai {
        Ai { current: Mutex::new(None) }
    }

    /// Começa um chat: cancela o anterior, se houver, e roda o streaming numa tarefa.
    pub fn start_chat(self: &Arc<Self>, note: Value, messages: Value, settings: Value, emit: ChunkEmitter) {
        let cancel = Arc::new(ChatCanceller::new());
        let previous = {
            let mut current = crate::lock(&self.current);
            current.replace(cancel.clone())
        };
        if let Some(previous) = previous {
            previous.cancel();
        }
        let ai = self.clone();
        let task_cancel = cancel.clone();
        tauri::async_runtime::spawn(async move {
            chat_stream(&note, &messages, &settings, &emit, &task_cancel).await;
            let mut current = crate::lock(&ai.current);
            if current.as_ref().is_some_and(|stored| Arc::ptr_eq(stored, &task_cancel)) {
                *current = None;
            }
        });
    }
}

enum ChatError {
    Cancelled,
    Timeout,
    Message(String),
}

/// Lê a resposta SSE e chama `emit` com cada pedaço. Sempre termina com `{done:true}`,
/// inclusive depois de um erro (como o `finally` do `ai.chat` no Electron).
pub async fn chat_stream(note: &Value, messages: &Value, settings: &Value, emit: &ChunkEmitter, cancel: &ChatCanceller) {
    match chat_inner(note, messages, settings, emit, cancel).await {
        Ok(()) => {}
        Err(ChatError::Cancelled) => emit(json!({ "error": "cancelado" })),
        Err(ChatError::Timeout) => emit(json!({ "error": "Tempo esgotado aguardando a IA" })),
        Err(ChatError::Message(message)) => emit(json!({ "error": message })),
    }
    emit(json!({ "done": true }));
}

fn chat_messages(note: &Value, messages: &Value) -> Vec<Value> {
    let text = js::utf16_slice(&js::text(note.get("text")), 0, MAX_CONTEXT_CHARS);
    let title = js::text(note.get("title"));
    let system = format!(
        "Você é um assistente que responde perguntas sobre a nota abaixo. Responda no idioma do usuário, \
         de forma objetiva, usando a nota como contexto.\n\nTítulo: {title}\n\nTexto:\n{text}"
    );
    let mut all = vec![json!({ "role": "system", "content": system })];
    if let Some(items) = messages.as_array() {
        for item in items {
            let mut message = Map::new();
            if let Some(role) = item.get("role") {
                message.insert("role".into(), role.clone());
            }
            if let Some(content) = item.get("content") {
                message.insert("content".into(), content.clone());
            }
            all.push(Value::Object(message));
        }
    }
    all
}

async fn chat_inner(
    note: &Value,
    messages: &Value,
    settings: &Value,
    emit: &ChunkEmitter,
    cancel: &ChatCanceller,
) -> Result<(), ChatError> {
    let url = format!("{}/chat/completions", base_url(settings));
    let body = completion_body(settings, chat_messages(note, messages), true, None);
    let request = chat_client()
        .map_err(ChatError::Message)?
        .post(url)
        .headers(headers(settings, true).map_err(ChatError::Message)?)
        .json(&body);

    let response = tokio::select! {
        _ = cancel.wait() => return Err(ChatError::Cancelled),
        result = tokio::time::timeout(CHAT_CONNECT_TIMEOUT, request.send()) => match result {
            Err(_) => return Err(ChatError::Timeout),
            Ok(Err(error)) => return Err(ChatError::Message(request_error(error))),
            Ok(Ok(response)) => response,
        },
    };
    if !response.status().is_success() {
        // O corpo do erro também pode travar: cancelamento e tempo ocioso valem aqui.
        return tokio::select! {
            _ = cancel.wait() => Err(ChatError::Cancelled),
            result = tokio::time::timeout(CHAT_IDLE_TIMEOUT, http_error(response)) => match result {
                Err(_) => Err(ChatError::Timeout),
                Ok(message) => Err(ChatError::Message(message)),
            },
        };
    }

    let mut response = response;
    let mut pending = Vec::new();
    let mut buffer = String::new();
    loop {
        let chunk = tokio::select! {
            _ = cancel.wait() => return Err(ChatError::Cancelled),
            result = tokio::time::timeout(CHAT_IDLE_TIMEOUT, response.chunk()) => match result {
                Err(_) => return Err(ChatError::Timeout),
                Ok(Err(error)) => return Err(ChatError::Message(request_error(error))),
                Ok(Ok(None)) => break,
                Ok(Ok(Some(chunk))) => chunk,
            },
        };
        buffer.push_str(&decode_utf8(&mut pending, &chunk));
        let mut finished = false;
        while let Some(newline) = buffer.find('\n') {
            let line: String = buffer.drain(..=newline).collect();
            let line = js::trim(&line);
            let Some(payload) = line.strip_prefix("data:") else {
                continue;
            };
            let payload = js::trim(payload);
            if payload == "[DONE]" {
                finished = true;
                break;
            }
            let Ok(parsed) = serde_json::from_str::<Value>(payload) else {
                continue;
            };
            let delta = parsed
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|choices| choices.first())
                .and_then(|choice| choice.get("delta"))
                .and_then(|delta| delta.get("content"));
            if js::is_truthy(delta) {
                emit(json!({ "delta": js::string(delta) }));
            }
        }
        if finished {
            break;
        }
    }
    Ok(())
}

/// Decodifica UTF-8 aos poucos, guardando um caractere partido entre dois pedaços da rede.
/// Bytes inválidos viram U+FFFD, como o `TextDecoder` do JS.
fn decode_utf8(pending: &mut Vec<u8>, chunk: &[u8]) -> String {
    pending.extend_from_slice(chunk);
    let mut out = String::new();
    loop {
        match std::str::from_utf8(pending) {
            Ok(text) => {
                out.push_str(text);
                pending.clear();
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                if let Ok(text) = std::str::from_utf8(&pending[..valid]) {
                    out.push_str(text);
                }
                match error.error_len() {
                    Some(length) => {
                        out.push('\u{fffd}');
                        pending.drain(..valid + length);
                    }
                    None => {
                        pending.drain(..valid);
                        break;
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extract_json_le_json_dentro_de_cerca_de_codigo() {
        assert_eq!(extract_json("```json\n{\"a\":\"}\"}\n```"), Some(json!({ "a": "}" })));
    }

    #[test]
    fn extract_json_pula_um_objeto_invalido_antes_do_json() {
        assert_eq!(extract_json("{nota} {\"a\":1}"), Some(json!({ "a": 1 })));
    }

    #[test]
    fn extract_json_devolve_none_sem_json() {
        assert_eq!(extract_json("nada aqui"), None);
        assert_eq!(extract_json(""), None);
        assert_eq!(extract_json("{quebrado"), None);
    }

    #[test]
    fn extract_json_respeita_chaves_e_escapes_dentro_de_string() {
        assert_eq!(extract_json("{\"a\":\"{x}\\\"}\"}"), Some(json!({ "a": "{x}\"}" })));
        assert_eq!(extract_json("[1,2] {\"ok\":true}"), Some(json!({ "ok": true })));
    }

    #[test]
    fn resumo_normalizado_como_o_js() {
        assert_eq!(normalize_summary(None), "");
        assert_eq!(normalize_summary(Some(&json!(""))), "");
        assert_eq!(
            normalize_summary(Some(&json!("a\n  - b\r\n3) c\n• d"))),
            "• a\n• b\n• c\n• d"
        );
        assert_eq!(normalize_summary(Some(&json!(["um", null, "dois"]))), "• um\n• dois");
        assert_eq!(normalize_summary(Some(&json!(["• já"]))), "• já");
        // Lista vazia vira string vazia.
        assert_eq!(normalize_summary(Some(&json!([]))), "");
    }

    #[test]
    fn tags_e_pastas_normalizadas() {
        assert_eq!(normalize_tag(&json!(" #Trabalho  Urgente ")), "trabalho-urgente");
        assert_eq!(normalize_tag(&json!("##a\tb")), "a-b");
        assert_eq!(normalize_tag(&json!("ção")), "ção");
        assert_eq!(normalize_folder(Some(&json!("\\Trabalho\\Reuniões/ "))), "Trabalho/Reuniões");
        assert_eq!(normalize_folder(None), "");
        assert_eq!(normalize_folder(Some(&json!("/a/b/"))), "a/b");
    }

    #[test]
    fn base_url_remove_barras_do_fim() {
        assert_eq!(base_url(&json!({ "aiBaseUrl": "http://x/v1///" })), "http://x/v1");
        assert_eq!(base_url(&json!({ "aiBaseUrl": "" })), DEFAULT_BASE_URL);
        assert_eq!(base_url(&json!({})), DEFAULT_BASE_URL);
    }

    #[test]
    fn cabecalhos_so_tem_bearer_quando_ha_chave() {
        let without = headers(&json!({ "aiApiKey": "   " }), false).unwrap();
        assert!(without.get(AUTHORIZATION).is_none());
        assert_eq!(without.get(CONTENT_TYPE).unwrap(), "application/json");
        let with = headers(&json!({ "aiApiKey": "  segredo " }), true).unwrap();
        assert_eq!(with.get(AUTHORIZATION).unwrap(), "Bearer segredo");
        assert_eq!(with.get(ACCEPT).unwrap(), "text/event-stream");
    }

    #[test]
    fn decoder_guarda_caractere_partido() {
        let mut pending = Vec::new();
        let bytes = "ação".as_bytes();
        let split = bytes.len() - 1;
        assert_eq!(decode_utf8(&mut pending, &bytes[..split]), "açã");
        assert_eq!(decode_utf8(&mut pending, &bytes[split..]), "o");
        assert!(pending.is_empty());
        // Byte inválido vira U+FFFD.
        assert_eq!(decode_utf8(&mut pending, &[0xff]), "\u{fffd}");
    }

    #[test]
    fn prompts_do_resumo_e_do_chat_sao_os_do_js() {
        let note = json!({ "title": "T", "text": "corpo", "language": "pt" });
        let prompt = system_summary(&note);
        assert!(prompt.contains("Responda APENAS com JSON estrito"));
        assert!(prompt.contains("no idioma da nota: pt."));
        let messages = chat_messages(&note, &json!([{ "role": "user", "content": "?" }]));
        assert_eq!(messages[0]["role"], "system");
        assert!(messages[0]["content"].as_str().unwrap().contains("Título: T\n\nTexto:\ncorpo"));
        assert_eq!(messages[1], json!({ "role": "user", "content": "?" }));
    }
}
