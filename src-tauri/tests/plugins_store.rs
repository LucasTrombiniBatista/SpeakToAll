// Loja de plugins contra um servidor HTTP falso (catálogo e GitHub Releases): nenhum teste acessa a
// internet. Instalar, atualizar, remover, catálogo offline, kill switch e zips maliciosos.

mod support;

use std::{
    collections::HashMap,
    fs,
    io::Write,
    sync::{Arc, Mutex},
};

use serde_json::{json, Value};
use speaktoall_lib::plugins::{
    host::{Env, PluginHost},
    store::{extract_zip, Store},
};
use support::{
    plugin_env::{manifest, setup, FakeEnv},
    serve, Fake, Reply,
};

struct Harness {
    dir: tempfile::TempDir,
    env: Arc<FakeEnv>,
    host: Arc<PluginHost>,
    store: Store,
    fake: Fake,
    routes: Arc<Mutex<HashMap<String, Reply>>>,
}

fn harness() -> Harness {
    let routes: Arc<Mutex<HashMap<String, Reply>>> = Arc::default();
    let fake = serve({
        let routes = routes.clone();
        move |path| routes.lock().unwrap().get(path).cloned().unwrap_or(Reply::Status(404))
    });
    let setup = setup(&[]);
    setup.env.settings.lock().unwrap()["pluginCatalogUrl"] = json!(format!("{}/plugins.json", fake.url()));
    let store = Store::new(setup.host.clone(), setup.dir.path(), &fake.url());
    Harness { dir: setup.dir, env: setup.env, host: setup.host, store, fake, routes }
}

impl Harness {
    fn route(&self, path: &str, reply: Reply) {
        self.routes.lock().unwrap().insert(path.to_string(), reply);
    }

    fn catalog(&self, plugins: Value, blocked: Value) {
        self.route("/plugins.json", Reply::json(&json!({ "plugins": plugins, "blocked": blocked }).to_string()));
    }

    /// Publica a "última release" de `repo` com os assets dados (nome → conteúdo).
    fn release(&self, repo: &str, assets: &[(&str, &[u8])]) {
        let base = self.fake.url();
        let list: Vec<Value> = assets.iter().map(|(name, _)| json!({ "name": name, "browser_download_url": format!("{base}/dl/{repo}/{name}") })).collect();
        self.route(&format!("/repos/{repo}/releases/latest"), Reply::json(&json!({ "assets": list }).to_string()));
        for (name, content) in assets {
            self.route(&format!("/dl/{repo}/{name}"), Reply::file(content, true));
        }
    }

    /// Um plugin completo: entrada no catálogo e release com `manifest.json` e `main.js`.
    fn publish(&self, id: &str, manifest: &Value, code: &str) {
        let repo = format!("autor/{id}");
        self.catalog(json!([{ "id": id, "repo": repo, "name": "Nome", "author": "a", "description": "d", "category": "Texto", "permissions": ["text"] }]), json!([]));
        self.release(&repo, &[("manifest.json", manifest.to_string().as_bytes()), ("main.js", code.as_bytes())]);
    }

    fn plugin_dir(&self, id: &str) -> std::path::PathBuf {
        self.dir.path().join("plugins").join(id)
    }
}

fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, content) in files {
        writer.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/* ---------- catálogo ---------- */

#[tokio::test]
async fn catalogo_baixado_filtra_entradas_invalidas_e_grava_o_cache() {
    let h = harness();
    h.catalog(
        json!([
            { "id": "bom", "repo": "autor/bom", "name": "Bom", "author": "x", "description": "d", "category": "Texto", "permissions": ["text", "", 5] },
            { "id": "Ruim-Maiuscula", "repo": "autor/ruim", "name": "x" },
            { "id": "sem-repo", "name": "x" },
            { "id": "repo-torto", "repo": "so-um-nome", "name": "x" },
            { "id": "sem-nome", "repo": "a/b" },
            "texto solto"
        ]),
        json!(["perigoso", 7]),
    );
    let catalog = h.store.fetch_catalog().await.unwrap();
    assert_eq!((catalog["offline"].clone(), catalog["unavailable"].clone()), (json!(false), json!(false)));
    let plugins = catalog["plugins"].as_array().unwrap();
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0], json!({ "id": "bom", "repo": "autor/bom", "name": "Bom", "author": "x", "description": "d", "category": "Texto", "permissions": ["text"] }));
    let cache: Value = serde_json::from_str(&fs::read_to_string(h.dir.path().join("plugins-catalog.json")).unwrap()).unwrap();
    assert_eq!(cache["blocked"], json!(["perigoso", 7]));
}

#[tokio::test]
async fn catalogo_sem_rede_usa_o_ultimo_salvo() {
    let h = harness();
    h.catalog(json!([{ "id": "bom", "repo": "autor/bom", "name": "Bom" }]), json!([]));
    h.store.fetch_catalog().await.unwrap();
    // Porta fechada: falha de conexão, não resposta de servidor.
    h.env.settings.lock().unwrap()["pluginCatalogUrl"] = json!("http://127.0.0.1:1/plugins.json");
    let offline = h.store.fetch_catalog().await.unwrap();
    assert_eq!((offline["offline"].clone(), offline["unavailable"].clone()), (json!(true), json!(false)));
    assert_eq!(offline["plugins"][0]["id"], "bom");
}

#[tokio::test]
async fn catalogo_sem_rede_e_sem_cache_vem_vazio() {
    let h = harness();
    h.env.settings.lock().unwrap()["pluginCatalogUrl"] = json!("http://127.0.0.1:1/plugins.json");
    let catalog = h.store.fetch_catalog().await.unwrap();
    assert_eq!((catalog["offline"].clone(), catalog["plugins"].clone()), (json!(true), json!([])));
}

#[tokio::test]
async fn http_404_e_catalogo_indisponivel_nao_falta_de_conexao() {
    let h = harness();
    let catalog = h.store.fetch_catalog().await.unwrap();
    assert_eq!((catalog["offline"].clone(), catalog["unavailable"].clone()), (json!(false), json!(true)));
}

#[tokio::test]
async fn corpo_que_nao_e_json_conta_como_offline() {
    // Igual ao `res.json()` do JS: a falha não traz status.
    let h = harness();
    h.route("/plugins.json", Reply::json("isto não é json"));
    let catalog = h.store.fetch_catalog().await.unwrap();
    assert_eq!(catalog["offline"], true);
}

#[tokio::test]
async fn kill_switch_do_cache_vale_na_inicializacao_sem_rede() {
    let h = harness();
    // Plugin instalado e ativo, e um catálogo salvo que o bloqueia.
    let base = h.dir.path().to_path_buf();
    support::plugin_env::write_plugin(&base, "perigoso", &manifest("perigoso"), "module.exports = () => class {}");
    h.host.scan();
    h.env.enable_in_settings(&["perigoso"]);
    fs::write(base.join("plugins-catalog.json"), json!({ "plugins": [], "blocked": ["perigoso"] }).to_string()).unwrap();
    let _store = Store::new(h.host.clone(), &base, "http://127.0.0.1:1");
    h.host.load_enabled().await;
    let list = h.host.list();
    assert_eq!(list[0]["loaded"], false);
    assert_eq!(list[0]["error"], "bloqueado pelo catálogo");
    assert!(h.env.sent_of("load").is_empty(), "o código de um plugin bloqueado nem chega à página");
}

#[tokio::test]
async fn kill_switch_do_catalogo_baixado_descarrega_o_plugin_ativo() {
    let h = harness();
    support::plugin_env::write_plugin(h.dir.path(), "perigoso", &manifest("perigoso"), "module.exports = () => class {}");
    h.host.scan();
    h.host.enable("perigoso").await.unwrap();
    assert_eq!(h.host.list()[0]["loaded"], true);
    h.catalog(json!([]), json!(["perigoso"]));
    h.store.fetch_catalog().await.unwrap();
    assert_eq!(h.host.list()[0]["loaded"], false);
    assert_eq!(h.host.list()[0]["error"], "bloqueado pelo catálogo");
}

/* ---------- instalar, atualizar, remover ---------- */

#[tokio::test]
async fn instalar_baixa_valida_e_deixa_o_plugin_desativado() {
    let h = harness();
    h.publish("meu-plugin", &manifest("meu-plugin"), "module.exports = () => class {}; // v1");
    let installed = h.store.install("meu-plugin").await.unwrap();
    assert_eq!(installed["id"], "meu-plugin");
    let dir = h.plugin_dir("meu-plugin");
    assert_eq!(fs::read_to_string(dir.join("main.js")).unwrap(), "module.exports = () => class {}; // v1");
    assert_eq!(serde_json::from_str::<Value>(&fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap()["version"], "1.0.0");
    assert!(!h.plugin_dir("meu-plugin.tmp").exists());
    let list = h.host.list();
    assert_eq!((list[0]["id"].clone(), list[0]["enabled"].clone(), list[0]["loaded"].clone()), (json!("meu-plugin"), json!(false), json!(false)));
    assert_eq!(h.fake.hits_of("/repos/autor/meu-plugin/releases/latest"), 1);
}

#[tokio::test]
async fn instalar_recusa_o_que_nao_passa_nas_verificacoes_e_nao_deixa_rastro() {
    let h = harness();
    let mut wrong_id = manifest("outro-nome");
    wrong_id["id"] = json!("outro-nome");
    let mut newer = manifest("meu-plugin");
    newer["minAppVersion"] = json!("9.0.0");
    let mut old_api = manifest("meu-plugin");
    old_api.as_object_mut().unwrap().remove("apiVersion");
    let mut bad_permissions = manifest("meu-plugin");
    bad_permissions["permissions"] = json!("text");

    for (bad, message) in [
        (wrong_id, "id \"outro-nome\" não confere com \"meu-plugin\""),
        (newer, "requer SpeakToAll 9.0.0 ou mais novo"),
        (old_api, "precisa de atualização"),
        (bad_permissions, "\"permissions\" deve ser uma lista"),
    ] {
        h.publish("meu-plugin", &bad, "x");
        let error = h.store.install("meu-plugin").await.unwrap_err();
        assert!(error.contains(message), "{error} deveria conter {message}");
        assert!(!h.plugin_dir("meu-plugin").exists());
        assert!(!h.plugin_dir("meu-plugin.tmp").exists());
    }

    // manifest que nem é JSON
    h.publish("meu-plugin", &json!(null), "x");
    h.release("autor/meu-plugin", &[("manifest.json", b"{ quebrado"), ("main.js", b"x")]);
    assert!(h.store.install("meu-plugin").await.unwrap_err().contains("manifest.json inválido"));
    // asset obrigatório faltando
    h.release("autor/meu-plugin", &[("manifest.json", manifest("meu-plugin").to_string().as_bytes())]);
    assert_eq!(h.store.install("meu-plugin").await.unwrap_err(), "release sem o arquivo obrigatório main.js");
    h.release("autor/meu-plugin", &[("main.js", b"x")]);
    assert_eq!(h.store.install("meu-plugin").await.unwrap_err(), "release sem o arquivo obrigatório manifest.json");
    // sem release
    h.routes.lock().unwrap().remove("/repos/autor/meu-plugin/releases/latest");
    assert!(h.store.install("meu-plugin").await.unwrap_err().starts_with("HTTP 404"));
    // plugin fora do catálogo
    assert_eq!(h.store.install("desconhecido").await.unwrap_err(), "plugin \"desconhecido\" não está no catálogo");
    assert!(h.host.list().is_empty());
}

#[tokio::test]
async fn falha_na_instalacao_preserva_a_versao_anterior() {
    let h = harness();
    h.publish("meu-plugin", &manifest("meu-plugin"), "// antiga");
    h.store.install("meu-plugin").await.unwrap();
    // A nova release vem com o main.js que dá erro no download.
    let base = h.fake.url();
    h.route("/repos/autor/meu-plugin/releases/latest", Reply::json(&json!({ "assets": [
        { "name": "manifest.json", "browser_download_url": format!("{base}/dl/ok/manifest.json") },
        { "name": "main.js", "browser_download_url": format!("{base}/dl/ok/sumiu.js") },
    ] }).to_string()));
    h.route("/dl/ok/manifest.json", Reply::file(manifest("meu-plugin").to_string().as_bytes(), true));
    assert!(h.store.install("meu-plugin").await.is_err());
    assert_eq!(fs::read_to_string(h.plugin_dir("meu-plugin").join("main.js")).unwrap(), "// antiga");
    assert!(!h.plugin_dir("meu-plugin.tmp").exists());
}

#[tokio::test]
async fn atualizar_troca_os_arquivos_e_mantem_os_dados_do_plugin() {
    let h = harness();
    h.publish("meu-plugin", &manifest("meu-plugin"), "// v1");
    h.store.install("meu-plugin").await.unwrap();
    h.host.enable("meu-plugin").await.unwrap();
    h.host.save_data("meu-plugin", &json!({ "guardado": true })).unwrap();

    let mut v2 = manifest("meu-plugin");
    v2["version"] = json!("1.1.0");
    h.publish("meu-plugin", &v2, "// v2");
    let updates = h.store.check_updates().await.unwrap();
    assert_eq!(updates, [json!({ "id": "meu-plugin", "name": "Plugin meu-plugin", "current": "1.0.0", "latest": "1.1.0", "minAppVersion": "0.1.0", "compatible": true })]);

    h.store.update("meu-plugin").await.unwrap();
    assert_eq!(fs::read_to_string(h.plugin_dir("meu-plugin").join("main.js")).unwrap(), "// v2");
    let list = h.host.list();
    assert_eq!(list[0]["manifest"]["version"], "1.1.0");
    // Continuou ativo e voltou a carregar, com os dados de antes.
    assert_eq!((list[0]["enabled"].clone(), list[0]["loaded"].clone()), (json!(true), json!(true)));
    assert_eq!(h.host.load_data("meu-plugin").unwrap(), json!({ "guardado": true }));
    assert!(h.store.check_updates().await.unwrap().is_empty());
}

#[tokio::test]
async fn atualizacao_incompativel_aparece_como_bloqueada() {
    let h = harness();
    h.publish("meu-plugin", &manifest("meu-plugin"), "// v1");
    h.store.install("meu-plugin").await.unwrap();
    let mut needs_newer_app = manifest("meu-plugin");
    needs_newer_app["version"] = json!("2.0.0");
    needs_newer_app["minAppVersion"] = json!("9.0.0");
    h.publish("meu-plugin", &needs_newer_app, "// v2");
    let updates = h.store.check_updates().await.unwrap();
    assert_eq!((updates[0]["latest"].clone(), updates[0]["compatible"].clone()), (json!("2.0.0"), json!(false)));

    let mut old_api = manifest("meu-plugin");
    old_api["version"] = json!("2.0.0");
    old_api.as_object_mut().unwrap().remove("apiVersion");
    h.publish("meu-plugin", &old_api, "// v2");
    assert_eq!(h.store.check_updates().await.unwrap()[0]["compatible"], false);
}

#[tokio::test]
async fn verificar_atualizacoes_ignora_o_plugin_cuja_release_falhou() {
    let h = harness();
    h.publish("meu-plugin", &manifest("meu-plugin"), "// v1");
    h.store.install("meu-plugin").await.unwrap();
    h.routes.lock().unwrap().remove("/repos/autor/meu-plugin/releases/latest");
    assert!(h.store.check_updates().await.unwrap().is_empty());
    // Plugin copiado à mão (fora do catálogo) também não entra.
    support::plugin_env::write_plugin(h.dir.path(), "manual", &manifest("manual"), "x");
    h.host.scan();
    assert!(h.store.check_updates().await.unwrap().is_empty());
}

#[tokio::test]
async fn desinstalar_apaga_a_pasta_e_tira_o_plugin_da_configuracao() {
    let h = harness();
    h.publish("meu-plugin", &manifest("meu-plugin"), "// v1");
    h.store.install("meu-plugin").await.unwrap();
    h.host.enable("meu-plugin").await.unwrap();
    let list = h.store.uninstall("meu-plugin").await.unwrap();
    assert!(list.is_empty());
    assert!(!h.plugin_dir("meu-plugin").exists());
    assert_eq!(h.env.settings()["enabledPlugins"], json!([]));
    assert_eq!(h.store.uninstall("../fora").await.unwrap_err(), "id inválido");
    // Desinstalar de novo não quebra.
    assert!(h.store.uninstall("meu-plugin").await.unwrap().is_empty());
}

/* ---------- zip ---------- */

#[tokio::test]
async fn release_com_zip_instala_so_os_dois_arquivos() {
    let h = harness();
    let id = "zipado";
    let manifest_text = manifest(id).to_string();
    let zip = zip_of(&[("manifest.json", manifest_text.as_bytes()), ("main.js", b"// do zip"), ("LEIAME.md", b"ignorado")]);
    h.catalog(json!([{ "id": id, "repo": "autor/zipado", "name": "Z" }]), json!([]));
    h.release("autor/zipado", &[("zipado.zip", &zip)]);
    h.store.install(id).await.unwrap();
    assert_eq!(fs::read_to_string(h.plugin_dir(id).join("main.js")).unwrap(), "// do zip");
    assert!(!h.plugin_dir(id).join("LEIAME.md").exists());
}

#[tokio::test]
async fn zip_malicioso_e_recusado_inteiro_e_nada_e_gravado() {
    let h = harness();
    let id = "zipado";
    let manifest_text = manifest(id).to_string();
    h.catalog(json!([{ "id": id, "repo": "autor/zipado", "name": "Z" }]), json!([]));
    for evil in ["../evil.js", "..\\evil.js", "/etc/evil.js", "C:\\Windows\\evil.js", "C:/evil.js", "main.js:stream", "sub/../../evil.js", "\\\\servidor\\x"] {
        let zip = zip_of(&[("manifest.json", manifest_text.as_bytes()), ("main.js", b"ok"), (evil, b"mal")]);
        h.release("autor/zipado", &[("plugin.zip", &zip)]);
        let error = h.store.install(id).await.unwrap_err();
        assert!(error.contains("zip inseguro"), "{evil}: {error}");
        assert!(!h.plugin_dir(id).exists() && !h.plugin_dir("zipado.tmp").exists(), "{evil}");
        assert!(!h.dir.path().join("evil.js").exists() && !h.dir.path().join("plugins").join("evil.js").exists(), "{evil}");
    }
}

#[test]
fn zip_com_arquivo_obrigatorio_faltando_ou_grande_demais() {
    assert_eq!(extract_zip(&zip_of(&[("main.js", b"x")])).unwrap_err(), "zip sem o arquivo obrigatório manifest.json");
    assert!(extract_zip(b"isto nao e um zip").unwrap_err().starts_with("zip inválido"));
    // 6 MiB de zeros comprimem para quase nada: o limite vale para o que sai, não para o que entra.
    let bomb = vec![0u8; 6 * 1024 * 1024];
    let zip = zip_of(&[("manifest.json", b"{}"), ("main.js", &bomb)]);
    assert!(zip.len() < 100 * 1024);
    assert_eq!(extract_zip(&zip).unwrap_err(), "main.js grande demais no zip");
    let many: Vec<(String, Vec<u8>)> = (0..70).map(|index| (format!("f{index}.txt"), vec![1])).collect();
    let refs: Vec<(&str, &[u8])> = many.iter().map(|(name, content)| (name.as_str(), content.as_slice())).collect();
    assert_eq!(extract_zip(&zip_of(&refs)).unwrap_err(), "zip com arquivos demais");
    // Caminho com ".." só dentro do nome do arquivo não é traversal.
    let ok = extract_zip(&zip_of(&[("manifest.json", b"{}"), ("main.js", b"a"), ("v1..2.txt", b"b")])).unwrap();
    assert_eq!(ok.len(), 2);
}

#[tokio::test]
async fn arquivo_baixado_grande_demais_e_recusado() {
    let h = harness();
    h.publish("meu-plugin", &manifest("meu-plugin"), "x");
    let big = vec![b'x'; 6 * 1024 * 1024];
    h.release("autor/meu-plugin", &[("manifest.json", manifest("meu-plugin").to_string().as_bytes()), ("main.js", &big)]);
    assert!(h.store.install("meu-plugin").await.unwrap_err().contains("grande demais"));
    assert!(!h.plugin_dir("meu-plugin").exists());
}

/* ---------- origem dos downloads ---------- */

#[tokio::test]
async fn download_so_de_github_https_ou_da_origem_da_api() {
    let h = harness();
    h.publish("meu-plugin", &manifest("meu-plugin"), "x");
    for bad in ["http://github.com/a/b/main.js", "https://exemplo.com/main.js", "https://github.com.evil.example/main.js", "file:///C:/main.js", "não é url"] {
        let base = h.fake.url();
        h.route("/repos/autor/meu-plugin/releases/latest", Reply::json(&json!({ "assets": [
            { "name": "manifest.json", "browser_download_url": format!("{base}/dl/autor/meu-plugin/manifest.json") },
            { "name": "main.js", "browser_download_url": bad },
        ] }).to_string()));
        let error = h.store.install("meu-plugin").await.unwrap_err();
        assert!(error.contains("recusado") || error.contains("inválido"), "{bad}: {error}");
        assert!(!h.plugin_dir("meu-plugin").exists());
    }
}

#[tokio::test]
async fn redirecionamento_para_fora_do_github_e_recusado() {
    let h = harness();
    h.publish("meu-plugin", &manifest("meu-plugin"), "x");
    // Outro servidor (outra porta = outra origem) que serviria um main.js diferente.
    let other = serve(|_| Reply::file(b"// do atacante", true));
    h.route("/dl/autor/meu-plugin/main.js", Reply::Redirect(format!("{}/main.js", other.url())));
    assert!(h.store.install("meu-plugin").await.is_err());
    assert_eq!(other.hits.lock().unwrap().len(), 0, "o destino nem foi acessado");
    assert!(!h.plugin_dir("meu-plugin").exists());
    // Redirecionar dentro da própria origem da API continua valendo.
    h.route("/dl/autor/meu-plugin/main.js", Reply::Redirect("/dl/autor/meu-plugin/main-real.js".into()));
    h.route("/dl/autor/meu-plugin/main-real.js", Reply::file(b"// real", true));
    h.store.install("meu-plugin").await.unwrap();
    assert_eq!(fs::read_to_string(h.plugin_dir("meu-plugin").join("main.js")).unwrap(), "// real");
}
