// Instalação do motor: runtime Python (zip do Release `fw-runtime-v1`) e modelos CTranslate2 do
// Hugging Face. Download com `.part`, progresso a cada 150 ms (mesmo sem `content-length`),
// cancelamento e uma instalação por vez: a segunda chamada recebe o resultado da primeira.

use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use serde_json::Value;
use tokio::{io::AsyncWriteExt, sync::watch};

use super::{model_spec, Cancel, Engine, Install, RUNTIME_MB};

/// Intervalo mínimo entre dois eventos de progresso.
const PROGRESS_EVERY: Duration = Duration::from_millis(150);
const CANCELLED: &str = "Instalação cancelada";

/// Baixa `url` para `dest` (passando por `dest.part`). `expected_mb` é o tamanho conhecido, usado
/// quando o servidor não manda `content-length`, para a barra não ficar parada em 0%.
async fn download(
    engine: &Engine,
    url: &str,
    dest: &Path,
    stage: &str,
    report: bool,
    cancel: &Cancel,
    expected_mb: u64,
) -> Result<(), String> {
    let part = PathBuf::from(format!("{}.part", dest.display()));
    let result = download_to(engine, url, dest, &part, stage, report, cancel, expected_mb).await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&part).await;
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn download_to(
    engine: &Engine,
    url: &str,
    dest: &Path,
    part: &Path,
    stage: &str,
    report: bool,
    cancel: &Cancel,
    expected_mb: u64,
) -> Result<(), String> {
    let mut response = tokio::select! {
        response = engine.http.get(url).send() => response.map_err(|error| format!("{url}: {error}"))?,
        () = cancel.cancelled() => return Err(CANCELLED.into()),
    };
    if !response.status().is_success() {
        return Err(format!("HTTP {} em {url}", response.status().as_u16()));
    }
    let total = response.content_length().filter(|length| *length > 0).unwrap_or(expected_mb * 1_048_576);
    let total_mb = (total as f64 / 1_048_576.0).round() as u64;
    let mut file = tokio::fs::File::create(part).await.map_err(|error| error.to_string())?;
    let (mut received, mut last) = (0u64, None::<Instant>);
    loop {
        let chunk = tokio::select! {
            chunk = response.chunk() => chunk.map_err(|error| format!("{url}: {error}"))?,
            () = cancel.cancelled() => return Err(CANCELLED.into()),
        };
        let Some(chunk) = chunk else { break };
        file.write_all(&chunk).await.map_err(|error| error.to_string())?;
        received += chunk.len() as u64;
        if report && last.is_none_or(|last| last.elapsed() >= PROGRESS_EVERY) {
            last = Some(Instant::now());
            let percent = (received * 100).checked_div(total).map_or(0, |percent| percent.min(99));
            engine.emit_progress(stage, percent, Some(total_mb));
        }
    }
    file.flush().await.map_err(|error| error.to_string())?;
    drop(file);
    if report {
        engine.emit_progress(stage, 100, Some(total_mb));
    }
    tokio::fs::rename(part, dest).await.map_err(|error| error.to_string())
}

/// Descompacta o zip do runtime em `dest`, recusando entradas que escapem da pasta.
fn expand(zip_path: &Path, dest: &Path) -> Result<(), String> {
    let file = fs::File::open(zip_path).map_err(|error| error.to_string())?;
    let mut archive = zip::ZipArchive::new(io::BufReader::new(file)).map_err(|error| format!("zip inválido: {error}"))?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|error| error.to_string())?;
        let Some(relative) = entry.enclosed_name() else {
            return Err("entrada insegura no zip do motor".to_string());
        };
        let target = dest.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|error| error.to_string())?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let mut out = fs::File::create(&target).map_err(|error| error.to_string())?;
        let mut buffer = vec![0u8; 256 * 1024];
        loop {
            let read = entry.read(&mut buffer).map_err(|error| error.to_string())?;
            if read == 0 {
                break;
            }
            io::Write::write_all(&mut out, &buffer[..read]).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

impl Engine {
    /// Instala o runtime e, se houver, o modelo. Uma instalação por vez: quem chamar durante
    /// outra recebe o resultado da que já está rodando (o onboarding podia disparar duas, e a
    /// segunda apagava os arquivos que a primeira estava usando). Ao fim o motor passa a usar
    /// `model`, mas quem sobe o servidor é o chamador (`start`).
    pub async fn install(self: &Arc<Self>, model: Option<String>) -> Result<(), String> {
        let mut result = {
            let mut state = crate::lock(&self.state);
            match &state.install {
                Some(install) => install.result.clone(),
                None => {
                    let (sender, receiver) = watch::channel(None);
                    let cancel = Cancel::new();
                    state.install = Some(Install { result: receiver.clone(), cancel: cancel.clone() });
                    let engine = self.clone();
                    // Tarefa própria: se quem chamou desistir, a instalação continua e libera a trava.
                    tokio::spawn(async move {
                        let result = engine.do_install(model, cancel).await;
                        crate::lock(&engine.state).install = None;
                        let _ = sender.send(Some(result));
                    });
                    receiver
                }
            }
        };
        let finished = result.wait_for(Option::is_some).await.map_err(|_| "a instalação foi interrompida".to_string())?;
        finished.clone().unwrap_or(Ok(()))
    }

    async fn do_install(&self, model: Option<String>, cancel: Cancel) -> Result<(), String> {
        eprintln!("[engine] install {}", model.as_deref().unwrap_or("-"));
        let result = async {
            self.install_runtime(&cancel).await?;
            if let Some(model) = model.as_deref().filter(|model| !model.is_empty()) {
                self.install_model(model, &cancel).await?;
            }
            Ok::<(), String>(())
        }
        .await;
        match &result {
            Ok(()) => {
                crate::lock(&self.state).model = model.filter(|model| !model.is_empty());
                self.emit_progress("starting", 100, None);
                self.emit_status();
                eprintln!("[engine] install ok");
            }
            Err(error) => eprintln!("[engine] install falhou: {error}"),
        }
        result
    }

    /// Runtime: zip do Release (ou o zip local de `Sources::runtime_zip`). A extração é atômica:
    /// vai para `bin/fw.tmp` e só vira `bin/fw` depois de conferida, então um runtime pela metade
    /// nunca passa no `runtime_ok`.
    async fn install_runtime(&self, cancel: &Cancel) -> Result<(), String> {
        if self.paths.runtime_ok() {
            return Ok(());
        }
        // O Windows trava o python.exe em uso: para o servidor e qualquer transcrição de arquivo.
        self.kill_all_and_wait(Duration::from_secs(5)).await;
        let staging = self.paths.fw_staging();
        let result = self.extract_runtime(&staging, cancel).await;
        if result.is_err() {
            let _ = remove_dir_retrying(&staging).await;
        }
        result
    }

    async fn extract_runtime(&self, staging: &Path, cancel: &Cancel) -> Result<(), String> {
        remove_dir_retrying(staging).await?;
        tokio::fs::create_dir_all(staging).await.map_err(|error| error.to_string())?;
        let zip_path = staging.join("runtime.zip");
        match &self.sources.runtime_zip {
            Some(local) => {
                tokio::fs::copy(local, &zip_path).await.map_err(|error| format!("{}: {error}", local.display()))?;
                self.emit_progress("engine", 100, Some(RUNTIME_MB));
            }
            None => download(self, &self.sources.runtime_url, &zip_path, "engine", true, cancel, RUNTIME_MB).await?,
        }
        let (from, to) = (zip_path.clone(), staging.to_path_buf());
        tokio::task::spawn_blocking(move || expand(&from, &to)).await.map_err(|error| error.to_string())??;
        let _ = tokio::fs::remove_file(&zip_path).await;
        if !super::runtime_dir_ok(staging) {
            return Err("Pacote do motor incompleto".into());
        }
        // Só agora o runtime antigo (incompleto ou de outra versão) sai do caminho.
        remove_dir_retrying(&self.paths.fw).await?;
        tokio::fs::rename(staging, &self.paths.fw).await.map_err(|error| error.to_string())
    }

    /// Modelo CTranslate2: lista os arquivos do repositório e baixa os pequenos primeiro; o
    /// `model.bin` (quase todo o tamanho) por último, com progresso. A pasta só conta como
    /// pronta com o `model.bin`.
    async fn install_model(&self, model: &str, cancel: &Cancel) -> Result<(), String> {
        if self.paths.model_ok(model) {
            return Ok(());
        }
        let spec = model_spec(model).ok_or_else(|| format!("Modelo desconhecido: {model}"))?;
        let listing_url = format!("{}/api/models/{}", self.sources.hugging_face, spec.repo);
        let listing = tokio::select! {
            response = self.http.get(&listing_url).send() => response.map_err(|error| format!("{listing_url}: {error}"))?,
            () = cancel.cancelled() => return Err(CANCELLED.into()),
        };
        if !listing.status().is_success() {
            return Err(format!("HTTP {} ao listar {}", listing.status().as_u16(), spec.repo));
        }
        let listing: Value = listing.json().await.map_err(|error| error.to_string())?;
        let files: Vec<String> = listing
            .get("siblings")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|file| file.get("rfilename").and_then(Value::as_str))
            .filter(|name| !is_ignored_file(name) && !name.contains('/'))
            .map(str::to_string)
            .collect();
        if !files.iter().any(|name| name == "model.bin") {
            return Err(format!("model.bin não encontrado em {}", spec.repo));
        }
        let dir = self.paths.model_dir(model);
        tokio::fs::create_dir_all(&dir).await.map_err(|error| error.to_string())?;
        let url = |name: &str| format!("{}/{}/resolve/main/{name}", self.sources.hugging_face, spec.repo);
        for name in files.iter().filter(|name| *name != "model.bin") {
            download(self, &url(name), &dir.join(name), "aux", false, cancel, 0).await?;
        }
        download(self, &url("model.bin"), &dir.join("model.bin"), "model", true, cancel, spec.size_mb).await
    }
}

/// `/\.(md|gitattributes)$/i`: arquivos do repositório que o motor não usa.
fn is_ignored_file(name: &str) -> bool {
    let name = name.to_lowercase();
    name.ends_with(".md") || name.ends_with(".gitattributes")
}

/// Apaga a pasta com novas tentativas: o Windows demora a soltar o python.exe que acabou de sair.
async fn remove_dir_retrying(dir: &Path) -> Result<(), String> {
    let mut last = None;
    for _ in 0..10 {
        match tokio::fs::remove_dir_all(dir).await {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                last = Some(error);
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }
    Err(format!("não foi possível apagar {}: {}", dir.display(), last.map(|error| error.to_string()).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zip_with(names: &[&str]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        for name in names {
            writer.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            io::Write::write_all(&mut writer, b"x").unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn descompacta_com_subpastas() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("a.zip");
        fs::write(&zip_path, zip_with(&["VERSION", "python/Lib/site-packages/x.py"])).unwrap();
        let out = dir.path().join("out");
        expand(&zip_path, &out).unwrap();
        assert!(out.join("VERSION").is_file() && out.join("python/Lib/site-packages/x.py").is_file());
    }

    #[test]
    fn recusa_entrada_que_foge_da_pasta() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("a.zip");
        fs::write(&zip_path, zip_with(&["../fora.txt"])).unwrap();
        let out = dir.path().join("out");
        assert!(expand(&zip_path, &out).unwrap_err().contains("insegura"));
        assert!(!dir.path().join("fora.txt").exists());
    }

    #[test]
    fn ignora_so_markdown_e_gitattributes() {
        assert!(is_ignored_file("README.md") && is_ignored_file(".gitattributes") && is_ignored_file("LEIAME.MD"));
        assert!(!is_ignored_file("model.bin") && !is_ignored_file("config.json") && !is_ignored_file("vocabulary.txt"));
    }
}
