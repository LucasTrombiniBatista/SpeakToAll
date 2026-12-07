// Atualizador sobre o plugin real do Tauri e um servidor falso de `latest.json` (sem internet).
// O payload e a assinatura de `tests/fixtures/updater` foram assinados com uma chave só de teste.

mod support;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{json, Value};
use speaktoall_lib::updater::UpdateService;
use support::{serve, Fake, Reply};
use tauri::{
    test::{mock_builder, mock_context, noop_assets, MockRuntime},
    Listener,
};

const PUBKEY: &str = include_str!("fixtures/updater/test.key.pub");
const PAYLOAD: &[u8] = include_bytes!("fixtures/updater/payload.bin");
const SIGNATURE: &str = include_str!("fixtures/updater/payload.bin.sig");

struct Harness {
    app: tauri::App<MockRuntime>,
    service: Arc<UpdateService<MockRuntime>>,
    statuses: Arc<Mutex<Vec<Value>>>,
    notices: Arc<Mutex<Vec<Value>>>,
    fake: Fake,
}

/// App na versão `current`, com o servidor respondendo `manifest` (a URL do payload é preenchida).
fn harness(current: &str, enabled: bool, manifest: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Harness {
    let fake = serve(move |path| manifest(path));
    let mut context = mock_context(noop_assets());
    context.package_info_mut().version = current.parse().unwrap();
    context.config_mut().plugins.0.insert(
        "updater".into(),
        json!({ "pubkey": PUBKEY.trim(), "endpoints": [format!("{}/latest.json", fake.url())], "dangerousInsecureTransportProtocol": true }),
    );
    let app = mock_builder().plugin(tauri_plugin_updater::Builder::new().build()).build(context).unwrap();
    let service = UpdateService::new(app.handle().clone(), enabled, None);
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let notices = Arc::new(Mutex::new(Vec::new()));
    let list = statuses.clone();
    app.listen("update:status", move |e| list.lock().unwrap().push(serde_json::from_str(e.payload()).unwrap()));
    let list = notices.clone();
    app.listen("update:notice", move |e| list.lock().unwrap().push(serde_json::from_str(e.payload()).unwrap()));
    Harness { app, service, statuses, notices, fake }
}

/// `latest.json` anunciando `version`, com o payload no mesmo servidor.
fn manifest_for(version: &'static str, base: Arc<Mutex<String>>, signature: &'static str) -> impl Fn(&str) -> Reply + Send + Sync + 'static {
    move |path| match path {
        "/latest.json" => {
            let url = format!("{}/SpeakToAll_setup.exe", base.lock().unwrap());
            Reply::json(&json!({ "version": version, "notes": "n", "platforms": { "windows-x86_64": { "signature": signature, "url": url } } }).to_string())
        }
        "/SpeakToAll_setup.exe" => Reply::file(PAYLOAD, true),
        _ => Reply::Status(404),
    }
}

fn states(list: &Arc<Mutex<Vec<Value>>>) -> Vec<String> {
    // Os eventos chegam por uma thread própria: dá um instante para o último entrar.
    std::thread::sleep(Duration::from_millis(100));
    list.lock().unwrap().iter().map(|v| v["state"].as_str().unwrap().to_string()).collect()
}

/// Servidor cujo endereço só é conhecido depois de subir: a base é preenchida em seguida.
fn with_base(current: &str, version: &'static str, signature: &'static str) -> Harness {
    let base = Arc::new(Mutex::new(String::new()));
    let h = harness(current, true, manifest_for(version, base.clone(), signature));
    *base.lock().unwrap() = h.fake.url();
    h
}

#[test]
fn detecta_versao_maior_baixa_confere_a_assinatura_e_avisa() {
    let h = with_base("0.2.0", "0.3.0", SIGNATURE.trim_end().to_string().leak());
    let status = tauri::async_runtime::block_on(h.service.check(true));
    assert_eq!((status.state, status.version.as_deref(), status.percent), ("downloaded", Some("0.3.0"), 100));
    let seen = states(&h.statuses);
    assert_eq!(seen.first().map(String::as_str), Some("checking"));
    assert!(seen.contains(&"available".to_string()) && seen.contains(&"downloading".to_string()));
    assert_eq!(seen.last().map(String::as_str), Some("downloaded"));
    {
        let notices = h.notices.lock().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!((notices[0]["kind"].as_str(), notices[0]["version"].as_str()), (Some("downloaded"), Some("0.3.0")));
    }
    assert_eq!(h.fake.hits_of("/latest.json"), 1);
    assert_eq!(h.fake.hits_of("/SpeakToAll_setup.exe"), 1);
    // Uma segunda checagem manual com a versão já baixada só repete o aviso, sem consultar o servidor.
    tauri::async_runtime::block_on(h.service.check(true));
    assert_eq!(h.fake.hits_of("/latest.json"), 1);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(h.notices.lock().unwrap().len(), 2);
    drop(h.app);
}

#[test]
fn versao_igual_ou_menor_fica_em_latest_e_so_a_checagem_manual_avisa() {
    let h = with_base("0.3.0", "0.3.0", SIGNATURE.trim_end().to_string().leak());
    let silent = tauri::async_runtime::block_on(h.service.check(false));
    assert_eq!(silent.state, "latest");
    assert!(h.notices.lock().unwrap().is_empty());
    let manual = tauri::async_runtime::block_on(h.service.check(true));
    assert_eq!(manual.state, "latest");
    assert_eq!(h.fake.hits_of("/SpeakToAll_setup.exe"), 0);
    std::thread::sleep(Duration::from_millis(100));
    let notices = h.notices.lock().unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["kind"], "latest");
}

#[test]
fn servidor_fora_do_ar_vira_erro_e_a_checagem_manual_avisa() {
    let h = harness("0.2.0", true, |_| Reply::Status(503));
    let status = tauri::async_runtime::block_on(h.service.check(true));
    assert_eq!(status.state, "error");
    assert!(status.error.is_some());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(h.notices.lock().unwrap()[0]["kind"], "error");
    // Nova tentativa depois do erro é permitida.
    assert_eq!(tauri::async_runtime::block_on(h.service.check(false)).state, "error");
    assert_eq!(h.fake.hits_of("/latest.json"), 2);
}

#[test]
fn payload_adulterado_e_recusado_pela_assinatura() {
    let base = Arc::new(Mutex::new(String::new()));
    let reply = {
        let base = base.clone();
        move |path: &str| match path {
            "/latest.json" => {
                let url = format!("{}/SpeakToAll_setup.exe", base.lock().unwrap());
                Reply::json(&json!({ "version": "0.3.0", "platforms": { "windows-x86_64": { "signature": SIGNATURE.trim_end(), "url": url } } }).to_string())
            }
            _ => Reply::file(b"instalador trocado por outra coisa", true),
        }
    };
    let h = harness("0.2.0", true, reply);
    *base.lock().unwrap() = h.fake.url();
    let status = tauri::async_runtime::block_on(h.service.check(true));
    assert_eq!(status.state, "error", "{status:?}");
    // O instalador nunca é aceito: instalar não faz nada fora do estado `downloaded`.
    assert!(h.service.install().is_ok());
}

#[test]
fn fora_do_app_instalado_nada_e_consultado() {
    let h = harness("0.2.0", false, |_| Reply::Status(500));
    assert_eq!(h.service.status().state, "unsupported");
    assert_eq!(tauri::async_runtime::block_on(h.service.check(true)).state, "unsupported");
    assert_eq!(h.fake.hits_of("/latest.json"), 0);
}
