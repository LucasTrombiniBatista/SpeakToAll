// O `plugin-host.js` e o `plugin-sandbox.js` de verdade, no Node (`tests/plugin_host_vm.js`), com os tipos
// de mensagem que o gerenciador Rust realmente envia. Sem Node, o teste fica sem efeito, a não ser que
// `CI` ou `SPEAKTOALL_REQUIRE_NODE` estejam definidos (aí a ausência falha).

mod support;

use std::{
    collections::BTreeSet,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{json, Value};
use support::plugin_env::{setup, write_plugin, Behavior};

fn node_required() -> bool {
    std::env::var_os("CI").is_some() || std::env::var_os("SPEAKTOALL_REQUIRE_NODE").is_some()
}

#[tokio::test]
async fn host_em_js_trata_todo_tipo_de_mensagem_que_o_rust_envia() {
    // O que o gerenciador manda numa vida completa de plugin: carregar, processar, comando, evento, ping, descarregar.
    let setup = setup(&[]);
    let manifest = support::plugin_env::manifest("um");
    write_plugin(setup.dir.path(), "um", &manifest, "module.exports = () => class {}");
    setup.host.scan();
    setup.env.respond_with(|message| match message["type"].as_str().unwrap() {
        "load" => Behavior::Reply(Ok(json!({ "commands": [{ "id": "c", "name": "C" }], "processors": 1 }))),
        "process" => Behavior::Silent,
        "ping" => Behavior::Reply(Ok(Value::Null)),
        _ => Behavior::Reply(Ok(Value::Null)),
    });
    setup.host.enable("um").await.unwrap();
    setup.host.dispatch("dictation:state", json!({ "state": "idle" }));
    setup.host.run_command("um", "c").await.unwrap();
    // O processador não responde: estoura o prazo e o gerenciador manda o ping.
    setup.host.process_text("x".into(), json!({})).await;
    setup.host.disable("um").unwrap();
    let types: BTreeSet<String> = setup.env.sent.lock().unwrap().iter().map(|message| message["type"].as_str().unwrap().to_string()).collect();
    assert_eq!(types.iter().map(String::as_str).collect::<Vec<_>>(), ["dispatch", "load", "ping", "process", "run-command", "unload"]);

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let input = json!({ "types": types, "example": root.join("examples/plugins/maiuscula-inicial/main.js").to_string_lossy() });
    let mut child = match Command::new("node")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/plugin_host_vm.js"))
        .arg(root.join("src/renderer/plugins"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) if node_required() => panic!("o Node é obrigatório para este teste, mas não rodou: {error}"),
        Err(_) => {
            eprintln!("aviso: Node não encontrado; plugin-host.js não conferido");
            return;
        }
    };
    child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "plugin-host.js falhou no Node:\n{}", String::from_utf8_lossy(&output.stderr));
}
