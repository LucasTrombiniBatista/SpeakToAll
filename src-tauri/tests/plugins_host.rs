// Gerenciador de plugins com um `Env` falso (tests/support/plugin_env.rs): nenhuma janela nem webview de
// verdade. Os testes olham o que o gerenciador mandou, o estado da lista e o texto do ditado.

mod support;

use std::{
    fs,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use speaktoall_lib::plugins::{host::Env, CommandInfo};
use support::plugin_env::{manifest, setup, write_plugin, Behavior};

fn entry(list: &[Value], id: &str) -> Value {
    list.iter().find(|item| item["id"] == id).cloned().unwrap_or_else(|| panic!("plugin {id} não está na lista"))
}

/// Responde `load` com os processadores informados por plugin, e `process` aplicando a função.
/// (id do plugin, quantos processadores ele registra, o que o processador faz com o texto).
type Rule = (&'static str, usize, fn(&str) -> String);

fn processors(rules: Vec<Rule>) -> impl Fn(&Value) -> Behavior + Send + Sync + 'static {
    move |message| {
        let plugin = message["pluginId"].as_str().unwrap_or_default();
        let rule = rules.iter().find(|(id, _, _)| *id == plugin);
        Behavior::Reply(Ok(match (message["type"].as_str().unwrap(), rule) {
            ("load", Some((_, count, _))) => json!({ "commands": [], "processors": count }),
            ("process", Some((_, _, apply))) => json!({ "text": apply(message["text"].as_str().unwrap()) }),
            ("load", None) => json!({ "commands": [], "processors": 0 }),
            _ => json!({ "text": message["text"] }),
        }))
    }
}

#[tokio::test]
async fn scan_valida_manifests_e_separa_a_api_antiga() {
    let setup = setup(&["bom"]);
    let base = setup.dir.path();
    // id diferente do nome da pasta
    write_plugin(base, "pasta-errada", &manifest("outro-id"), "");
    // campo obrigatório faltando
    let mut incomplete = manifest("incompleto");
    incomplete.as_object_mut().unwrap().remove("author");
    write_plugin(base, "incompleto", &incomplete, "");
    // requer app mais novo
    let mut newer = manifest("futuro");
    newer["minAppVersion"] = json!("9.0.0");
    write_plugin(base, "futuro", &newer, "");
    // API 1: sem apiVersion
    let mut old = manifest("antigo");
    old.as_object_mut().unwrap().remove("apiVersion");
    write_plugin(base, "antigo", &old, "const fs = require('fs')");
    // ruído: pasta temporária e arquivo solto
    fs::create_dir_all(base.join("plugins").join("meio.tmp")).unwrap();
    fs::write(base.join("plugins").join("solto.txt"), "x").unwrap();
    setup.host.scan();

    let list = setup.host.list();
    let ids: Vec<&str> = list.iter().map(|item| item["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["antigo", "bom", "futuro", "incompleto", "pasta-errada"]);
    assert_eq!(entry(&list, "bom")["error"], Value::Null);
    assert_eq!(entry(&list, "pasta-errada")["error"], "id \"outro-id\" não confere com \"pasta-errada\"");
    assert_eq!(entry(&list, "pasta-errada")["manifest"], Value::Null);
    assert_eq!(entry(&list, "incompleto")["error"], "manifest sem \"author\"");
    assert_eq!(entry(&list, "futuro")["error"], "requer SpeakToAll 9.0.0 ou mais novo");
    let antigo = entry(&list, "antigo");
    assert_eq!(antigo["needsUpdate"], true);
    assert!(antigo["error"].as_str().unwrap().starts_with("precisa de atualização"));
    assert_eq!(antigo["manifest"]["name"], "Plugin antigo");
}

#[tokio::test]
async fn plugin_da_api_antiga_nao_carrega_nem_derruba_o_host() {
    let setup = setup(&[]);
    let mut old = manifest("antigo");
    old.as_object_mut().unwrap().remove("apiVersion");
    write_plugin(setup.dir.path(), "antigo", &old, "const fs = require('fs')");
    setup.host.scan();
    let list = setup.host.enable("antigo").await.unwrap();
    assert_eq!(entry(&list, "antigo")["loaded"], false);
    assert_eq!(entry(&list, "antigo")["enabled"], true);
    // O código nem foi enviado à página.
    assert!(setup.env.sent_of("load").is_empty());
}

#[tokio::test]
async fn ativar_cria_a_janela_e_carrega_o_plugin_com_o_codigo() {
    let setup = setup(&[]);
    write_plugin(setup.dir.path(), "um", &manifest("um"), "module.exports = () => class {}; // codigo");
    setup.host.scan();
    setup.env.respond_with(|message| {
        Behavior::Reply(Ok(match message["type"].as_str().unwrap() {
            "load" => json!({ "commands": [{ "id": "c1", "name": "Comando 1" }], "processors": 1 }),
            _ => Value::Null,
        }))
    });
    let list = setup.host.enable("um").await.unwrap();
    let item = entry(&list, "um");
    assert_eq!((item["loaded"].clone(), item["enabled"].clone(), item["error"].clone()), (json!(true), json!(true), Value::Null));
    assert_eq!(item["commands"], json!([{ "id": "c1", "name": "Comando 1" }]));
    assert_eq!(setup.env.ensures.load(Ordering::SeqCst), 1);
    let load = &setup.env.sent_of("load")[0];
    assert_eq!(load["pluginId"], "um");
    assert_eq!(load["manifest"]["name"], "Plugin um");
    assert_eq!(load["appVersion"], "0.1.12");
    assert!(load["code"].as_str().unwrap().contains("// codigo"));
    // O comando vai para a bandeja.
    let commands = setup.env.commands.lock().unwrap().clone();
    assert_eq!(commands, [CommandInfo { plugin_id: "um".into(), id: "c1".into(), name: "Comando 1".into(), plugin_name: "Plugin um".into() }]);
    // A configuração guarda o plugin como ativo.
    assert_eq!(setup.env.settings()["enabledPlugins"], json!(["um"]));
}

#[tokio::test]
async fn erro_no_onload_fica_no_plugin_e_nao_carrega() {
    let setup = setup(&["ruim"]);
    setup.env.respond_with(|_| Behavior::Reply(Err("require('fs') não existe".into())));
    let list = setup.host.enable("ruim").await.unwrap();
    let item = entry(&list, "ruim");
    assert_eq!(item["loaded"], false);
    assert_eq!(item["error"], "require('fs') não existe");
    // A página é avisada para desfazer o que o onload deixou pela metade.
    assert_eq!(setup.env.sent_of("unload").len(), 1);
}

#[tokio::test]
async fn onload_lento_estoura_o_prazo_sem_prender_o_app() {
    let setup = setup(&["lento"]);
    setup.env.respond_with(|message| if message["type"] == "ping" { Behavior::Reply(Ok(Value::Null)) } else { Behavior::Silent });
    let started = Instant::now();
    let list = setup.host.enable("lento").await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(entry(&list, "lento")["loaded"], false);
    assert!(entry(&list, "lento")["error"].as_str().unwrap().starts_with("sem resposta em"));
    assert_eq!(setup.env.closes.load(Ordering::SeqCst), 0);
}

/// Espera uma condição que depende de trabalho em segundo plano.
async fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < Duration::from_secs(3), "tempo esgotado esperando: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn onload_que_trava_a_pagina_recria_a_janela_e_deixa_o_plugin_de_fora() {
    let setup = setup(&["a-laco", "b-normal"]);
    let closes = setup.env.closes.clone();
    // Enquanto a janela não foi recriada, o onload do a-laco prende a página (nem o ping responde).
    setup.env.respond_with(move |message| match (message["type"].as_str().unwrap(), message["pluginId"].as_str().unwrap_or_default()) {
        ("load", "a-laco") | ("ping", _) if closes.load(Ordering::SeqCst) == 0 => Behavior::Silent,
        ("ping", _) => Behavior::Reply(Ok(Value::Null)),
        ("load", _) => Behavior::Reply(Ok(json!({ "commands": [], "processors": 0 }))),
        _ => Behavior::Reply(Ok(Value::Null)),
    });
    setup.env.enable_in_settings(&["a-laco", "b-normal"]);
    setup.host.load_enabled().await;
    let list = setup.host.list();
    assert_eq!(setup.env.closes.load(Ordering::SeqCst), 1);
    assert_eq!(entry(&list, "a-laco")["loaded"], false);
    assert!(entry(&list, "a-laco")["error"].as_str().unwrap().contains("travou"));
    // O que vinha depois (e o que seria perdido com a janela) carrega na janela nova.
    assert_eq!(entry(&list, "b-normal")["loaded"], true);
    // Recarregar não traz o plugin travado de volta...
    let list = setup.host.reload().await;
    assert_eq!(entry(&list, "a-laco")["loaded"], false);
    // ...mas ativá-lo de novo (o usuário decidiu) dá outra chance.
    let list = setup.host.enable("a-laco").await.unwrap();
    assert_eq!(entry(&list, "a-laco")["loaded"], true);
}

#[tokio::test]
async fn process_text_encadeia_na_ordem_dos_plugins() {
    let setup = setup(&["a-primeiro", "b-segundo", "c-sem-processador"]);
    setup.env.respond_with(processors(vec![
        ("a-primeiro", 1, |text| text.to_uppercase()),
        ("b-segundo", 2, |text| format!("{text}!")),
        ("c-sem-processador", 0, |_| unreachable!()),
    ]));
    setup.env.enable_in_settings(&["c-sem-processador", "b-segundo", "a-primeiro"]);
    setup.host.load_enabled().await;
    let out = setup.host.process_text("olá mundo".into(), json!({ "source": "dictation", "language": "pt" })).await;
    assert_eq!(out, "OLÁ MUNDO!");
    let calls = setup.env.sent_of("process");
    // Só quem tem processador é chamado, e o texto de um é a entrada do próximo.
    assert_eq!(calls.iter().map(|call| call["pluginId"].as_str().unwrap()).collect::<Vec<_>>(), ["a-primeiro", "b-segundo"]);
    assert_eq!(calls[1]["text"], "OLÁ MUNDO");
    assert_eq!(calls[0]["ctx"], json!({ "source": "dictation", "language": "pt" }));
}

#[tokio::test]
async fn plugin_que_nao_responde_em_2s_deixa_o_texto_como_estava() {
    let setup = setup(&["a-trava", "b-normal"]);
    setup.env.respond_with(|message| match (message["type"].as_str().unwrap(), message["pluginId"].as_str().unwrap_or_default()) {
        ("load", _) => Behavior::Reply(Ok(json!({ "commands": [], "processors": 1 }))),
        ("ping", _) => Behavior::Reply(Ok(Value::Null)),
        ("process", "a-trava") => Behavior::Silent,
        _ => Behavior::Reply(Ok(json!({ "text": format!("{}!", message["text"].as_str().unwrap()) }))),
    });
    setup.env.enable_in_settings(&["a-trava", "b-normal"]);
    setup.host.load_enabled().await;
    let started = Instant::now();
    let out = setup.host.process_text("oi".into(), json!({})).await;
    // O prazo de um plugin não impede o seguinte: o texto só perde o que o plugin lento faria.
    assert_eq!(out, "oi!");
    assert!(started.elapsed() >= Duration::from_millis(300) && started.elapsed() < Duration::from_secs(2));
    let list = setup.host.list();
    assert!(entry(&list, "a-trava")["error"].as_str().unwrap().starts_with("sem resposta em"));
    // O plugin continua carregado (como o erro de execução no Electron).
    assert_eq!(entry(&list, "a-trava")["loaded"], true);
    // A página respondeu ao ping: era só um plugin lento, a janela não é recriada.
    assert_eq!(setup.env.closes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn erro_de_processador_mantem_o_texto_e_registra_o_erro() {
    let setup = setup(&["quebra"]);
    setup.env.respond_with(|message| match message["type"].as_str().unwrap() {
        "load" => Behavior::Reply(Ok(json!({ "commands": [], "processors": 1 }))),
        _ => Behavior::Reply(Err("boom".into())),
    });
    setup.env.enable_in_settings(&["quebra"]);
    setup.host.load_enabled().await;
    assert_eq!(setup.host.process_text("texto".into(), json!({})).await, "texto");
    assert_eq!(entry(&setup.host.list(), "quebra")["error"], "boom");
}

#[tokio::test]
async fn resposta_que_nao_e_texto_nao_troca_o_texto() {
    let setup = setup(&["estranho"]);
    setup.env.respond_with(|message| match message["type"].as_str().unwrap() {
        "load" => Behavior::Reply(Ok(json!({ "commands": [], "processors": 1 }))),
        _ => Behavior::Reply(Ok(json!({ "text": 42 }))),
    });
    setup.env.enable_in_settings(&["estranho"]);
    setup.host.load_enabled().await;
    assert_eq!(setup.host.process_text("texto".into(), json!({})).await, "texto");
}

#[tokio::test]
async fn sem_plugins_carregados_nada_e_enviado() {
    let setup = setup(&["parado"]);
    assert_eq!(setup.host.process_text("igual".into(), json!({})).await, "igual");
    assert!(setup.env.sent.lock().unwrap().is_empty());
    assert_eq!(setup.env.ensures.load(Ordering::SeqCst), 0, "sem plugin ativo a janela nem é criada");
}

#[tokio::test]
async fn modo_restrito_nao_carrega_nada() {
    let setup = setup(&["um"]);
    setup.env.enable_in_settings(&["um"]);
    setup.env.settings.lock().unwrap()["restrictedMode"] = json!(true);
    setup.host.load_enabled().await;
    assert!(setup.env.sent_of("load").is_empty());
    let list = setup.host.enable("um").await.unwrap();
    assert_eq!(entry(&list, "um")["loaded"], false);
    assert!(setup.env.sent_of("load").is_empty());
    // Ao sair do modo restrito, recarregar traz o plugin de volta.
    setup.env.settings.lock().unwrap()["restrictedMode"] = json!(false);
    let list = setup.host.reload().await;
    assert_eq!(entry(&list, "um")["loaded"], true);
}

#[tokio::test]
async fn kill_switch_descarrega_e_impede_de_carregar() {
    let setup = setup(&["perigoso", "ok"]);
    setup.env.enable_in_settings(&["perigoso", "ok"]);
    setup.host.load_enabled().await;
    assert_eq!(entry(&setup.host.list(), "perigoso")["loaded"], true);
    setup.host.set_blocked(&["perigoso".to_string()]);
    let list = setup.host.list();
    assert_eq!(entry(&list, "perigoso")["loaded"], false);
    assert_eq!(entry(&list, "perigoso")["error"], "bloqueado pelo catálogo");
    assert_eq!(entry(&list, "ok")["loaded"], true);
    assert_eq!(setup.env.sent_of("unload")[0]["pluginId"], "perigoso");
    // Recarregar não o traz de volta.
    let list = setup.host.reload().await;
    assert_eq!(entry(&list, "perigoso")["loaded"], false);
    assert_eq!(entry(&list, "perigoso")["error"], "bloqueado pelo catálogo");
    // Tirado da lista de bloqueados, volta a carregar.
    setup.host.set_blocked(&[]);
    let list = setup.host.reload().await;
    assert_eq!(entry(&list, "perigoso")["loaded"], true);
}

#[tokio::test]
async fn desativar_descarrega_e_tira_da_configuracao() {
    let setup = setup(&["um"]);
    setup.host.enable("um").await.unwrap();
    let list = setup.host.disable("um").unwrap();
    assert_eq!((entry(&list, "um")["loaded"].clone(), entry(&list, "um")["enabled"].clone()), (json!(false), json!(false)));
    assert_eq!(setup.env.settings()["enabledPlugins"], json!([]));
    assert_eq!(setup.env.sent_of("unload").len(), 1);
}

#[tokio::test]
async fn id_invalido_nao_vai_para_a_configuracao() {
    let setup = setup(&[]);
    assert!(setup.host.enable("../fora").await.is_err());
    assert_eq!(setup.env.settings()["enabledPlugins"], json!([]));
}

#[tokio::test]
async fn eventos_so_chegam_a_quem_esta_carregado() {
    let setup = setup(&["um"]);
    setup.host.dispatch("dictation:state", json!({ "state": "recording" }));
    assert!(setup.env.sent_of("dispatch").is_empty(), "sem página nem plugin, o evento some");
    setup.host.enable("um").await.unwrap();
    setup.host.dispatch("dictation:state", json!({ "state": "recording" }));
    setup.host.dispatch("evento-inventado", json!(1));
    let sent = setup.env.sent_of("dispatch");
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0]["event"].clone(), sent[0]["payload"].clone()), (json!("dictation:state"), json!({ "state": "recording" })));
}

#[tokio::test]
async fn comandos_rodam_na_pagina_e_o_erro_fica_no_plugin() {
    let setup = setup(&["um"]);
    setup.env.respond_with(|message| match message["type"].as_str().unwrap() {
        "load" => Behavior::Reply(Ok(json!({ "commands": [{ "id": "ok", "name": "Ok" }, { "id": "falha", "name": "Falha" }], "processors": 0 }))),
        _ => {
            if message["commandId"] == "falha" { Behavior::Reply(Err("deu ruim".into())) } else { Behavior::Reply(Ok(Value::Null)) }
        }
    });
    setup.host.enable("um").await.unwrap();
    assert!(setup.host.run_command("um", "ok").await.is_ok());
    assert_eq!(setup.host.run_command("um", "nao-existe").await.unwrap_err(), "comando não encontrado");
    assert_eq!(setup.host.run_command("outro", "ok").await.unwrap_err(), "comando não encontrado");
    assert_eq!(setup.host.run_command("um", "falha").await.unwrap_err(), "deu ruim");
    assert_eq!(entry(&setup.host.list(), "um")["error"], "deu ruim");
}

#[tokio::test]
async fn pagina_atualiza_comandos_depois_do_carregamento() {
    let setup = setup(&["um"]);
    setup.host.enable("um").await.unwrap();
    setup.host.plugin_state("um", vec![("c".into(), "Comando".into())], 1);
    assert_eq!(entry(&setup.host.list(), "um")["commands"], json!([{ "id": "c", "name": "Comando" }]));
    assert_eq!(setup.env.commands.lock().unwrap().len(), 1);
    // Plugin que não está carregado não muda a lista.
    setup.host.plugin_state("fantasma", vec![("x".into(), "X".into())], 0);
    setup.host.disable("um").unwrap();
    setup.host.plugin_state("um", vec![("c".into(), "Comando".into())], 1);
    assert!(setup.env.commands.lock().unwrap().is_empty());
}

#[tokio::test]
async fn notify_leva_o_nome_do_plugin() {
    let setup = setup(&["um"]);
    setup.host.enable("um").await.unwrap();
    setup.host.notify("um", "oi");
    setup.host.notify("fantasma", "não chega");
    assert_eq!(*setup.env.notices.lock().unwrap(), [json!({ "pluginId": "um", "name": "Plugin um", "message": "oi" })]);
}

#[tokio::test]
async fn configuracoes_dos_plugins_sao_so_as_seguras() {
    let setup = setup(&[]);
    let settings = setup.host.get_settings();
    assert_eq!(settings, json!({ "language": "pt", "theme": "dark" }));
    assert!(settings.get("aiApiKey").is_none());
}

#[tokio::test]
async fn dados_do_plugin_ficam_isolados_por_id() {
    let setup = setup(&["um", "dois"]);
    setup.env.enable_in_settings(&["um", "dois"]);
    setup.host.load_enabled().await;
    assert_eq!(setup.host.load_data("um").unwrap(), Value::Null);
    setup.host.save_data("um", &json!({ "addPeriod": false, "n": [1, 2] })).unwrap();
    assert_eq!(setup.host.load_data("um").unwrap(), json!({ "addPeriod": false, "n": [1, 2] }));
    assert_eq!(setup.host.load_data("dois").unwrap(), Value::Null);
    let file = setup.dir.path().join("plugin-data").join("um.json");
    assert_eq!(serde_json::from_str::<Value>(&fs::read_to_string(file).unwrap()).unwrap()["n"], json!([1, 2]));
    // Arquivo corrompido volta como null, como no JS.
    fs::write(setup.dir.path().join("plugin-data").join("dois.json"), "{ quebrado").unwrap();
    assert_eq!(setup.host.load_data("dois").unwrap(), Value::Null);
}

#[tokio::test]
async fn dados_recusam_id_fora_do_padrao_e_plugin_desconhecido() {
    let setup = setup(&["um"]);
    setup.host.enable("um").await.unwrap();
    assert!(setup.host.save_data("../escapou", &json!(1)).is_err());
    assert!(setup.host.save_data("desconhecido", &json!(1)).is_err());
    assert!(setup.host.load_data("..\\um").is_err());
    assert!(!setup.dir.path().join("escapou.json").exists());
    let big = json!("x".repeat(6 * 1024 * 1024));
    assert!(setup.host.save_data("um", &big).unwrap_err().contains("grandes demais"));
}

#[tokio::test]
async fn processador_que_trava_a_pagina_recria_a_janela_e_o_ditado_segue() {
    let setup = setup(&["a-laco", "b-ok"]);
    let closes = setup.env.closes.clone();
    setup.env.respond_with(move |message| {
        let frozen = closes.load(Ordering::SeqCst) == 0;
        match (message["type"].as_str().unwrap(), message["pluginId"].as_str().unwrap_or_default()) {
            ("load", _) => Behavior::Reply(Ok(json!({ "commands": [], "processors": 1 }))),
            ("ping", _) | ("process", "a-laco") if frozen => Behavior::Silent,
            ("ping", _) => Behavior::Reply(Ok(Value::Null)),
            _ => Behavior::Reply(Ok(json!({ "text": format!("{}!", message["text"].as_str().unwrap()) }))),
        }
    });
    setup.env.enable_in_settings(&["a-laco", "b-ok"]);
    setup.host.load_enabled().await;
    let started = Instant::now();
    // O texto sai como entrou (os plugins que faltavam ficam para o próximo ditado), sem esperar o prazo de cada um.
    assert_eq!(setup.host.process_text("x".into(), json!({})).await, "x");
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(setup.env.closes.load(Ordering::SeqCst), 1);
    eventually("o plugin normal voltar na janela nova", || entry(&setup.host.list(), "b-ok")["loaded"] == true).await;
    let list = setup.host.list();
    assert_eq!(entry(&list, "a-laco")["loaded"], false);
    assert!(entry(&list, "a-laco")["error"].as_str().unwrap().contains("travou"));
    assert_eq!(setup.host.process_text("x".into(), json!({})).await, "x!");
}

#[tokio::test]
async fn recarregar_recria_a_pagina_se_um_pedido_ficou_sem_resposta() {
    let setup = setup(&["um"]);
    setup.env.respond_with(|message| match message["type"].as_str().unwrap() {
        "load" => Behavior::Reply(Ok(json!({ "commands": [{ "id": "c", "name": "C" }], "processors": 0 }))),
        "ping" => Behavior::Reply(Ok(Value::Null)),
        _ => Behavior::Silent,
    });
    setup.host.enable("um").await.unwrap();
    // O comando não responde, mas a página sim (ping): a janela fica, o pedido só estourou o prazo.
    assert!(setup.host.run_command("um", "c").await.unwrap_err().starts_with("sem resposta"));
    assert_eq!(setup.env.closes.load(Ordering::SeqCst), 0);
    // Recarregar mesmo assim recria a janela, porque algo ficou pendurado nela.
    let list = setup.host.reload().await;
    assert_eq!(setup.env.closes.load(Ordering::SeqCst), 1);
    assert_eq!(entry(&list, "um")["loaded"], true);
}

#[tokio::test]
async fn recarregar_sem_travamento_nao_recria_a_pagina() {
    let setup = setup(&["um"]);
    setup.host.enable("um").await.unwrap();
    setup.host.reload().await;
    assert_eq!(setup.env.closes.load(Ordering::SeqCst), 0);
    assert_eq!(setup.env.sent_of("load").len(), 2);
}

#[tokio::test]
async fn pagina_que_recarrega_zera_o_estado_e_falha_os_pedidos_em_andamento() {
    let setup = setup(&["um"]);
    setup.env.respond_with(|message| match message["type"].as_str().unwrap() {
        "load" => Behavior::Reply(Ok(json!({ "commands": [{ "id": "c", "name": "C" }], "processors": 0 }))),
        _ => Behavior::Silent,
    });
    setup.host.enable("um").await.unwrap();
    let running = tokio::spawn({
        let host = setup.host.clone();
        async move { host.run_command("um", "c").await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    // A página recarregou no meio do comando: o pedido falha na hora, sem esperar o prazo.
    let started = Instant::now();
    setup.host.page_ready();
    assert_eq!(running.await.unwrap().unwrap_err(), "a janela dos plugins foi reiniciada");
    assert!(started.elapsed() < Duration::from_millis(300));
    assert_eq!(entry(&setup.host.list(), "um")["loaded"], false);
}

#[tokio::test]
async fn resposta_atrasada_e_ignorada() {
    let setup = setup(&["um"]);
    setup.env.respond_with(|message| match message["type"].as_str().unwrap() {
        "load" => Behavior::Reply(Ok(json!({ "commands": [], "processors": 1 }))),
        _ => Behavior::After(Duration::from_millis(600), Ok(json!({ "text": "tarde demais" }))),
    });
    setup.host.enable("um").await.unwrap();
    assert_eq!(setup.host.process_text("cedo".into(), json!({})).await, "cedo");
    tokio::time::sleep(Duration::from_millis(500)).await;
    // A resposta chegou depois do prazo e não vira o texto de ninguém; um pedido novo usa outro id.
    setup.host.reply(9999, true, json!({ "text": "x" }));
    assert_eq!(setup.host.list().len(), 1);
}

#[tokio::test]
async fn pedidos_concorrentes_nao_misturam_as_respostas() {
    let setup = setup(&["um"]);
    setup.env.respond_with(|message| match message["type"].as_str().unwrap() {
        "load" => Behavior::Reply(Ok(json!({ "commands": [], "processors": 1 }))),
        _ => {
            let text = message["text"].as_str().unwrap().to_string();
            // O mais curto responde por último.
            Behavior::After(Duration::from_millis(100u64.saturating_sub(10 * text.len() as u64)), Ok(json!({ "text": format!("<{text}>") })))
        }
    });
    setup.host.enable("um").await.unwrap();
    let (a, b, c) = tokio::join!(
        setup.host.process_text("a".into(), json!({})),
        setup.host.process_text("bbbb".into(), json!({})),
        setup.host.process_text("cc".into(), json!({}))
    );
    assert_eq!((a.as_str(), b.as_str(), c.as_str()), ("<a>", "<bbbb>", "<cc>"));
}

#[tokio::test]
async fn scan_remove_o_plugin_apagado_e_descarrega_o_que_estava_carregado() {
    let setup = setup(&["um"]);
    setup.host.enable("um").await.unwrap();
    fs::remove_dir_all(setup.dir.path().join("plugins").join("um")).unwrap();
    setup.host.scan();
    assert!(setup.host.list().is_empty());
    assert_eq!(setup.env.sent_of("unload").len(), 1);
    assert!(setup.env.commands.lock().unwrap().is_empty());
}

#[tokio::test]
async fn scan_nao_derruba_um_plugin_carregado_cujo_manifest_quebrou() {
    let setup = setup(&["um"]);
    setup.host.enable("um").await.unwrap();
    fs::write(setup.dir.path().join("plugins").join("um").join("manifest.json"), "{ não é json").unwrap();
    setup.host.scan();
    let item = entry(&setup.host.list(), "um");
    assert_eq!(item["loaded"], true);
    assert!(item["error"].is_string());
    assert_eq!(item["manifest"], Value::Null);
}

#[tokio::test]
async fn lista_na_ordem_alfabetica_que_e_a_do_process_text() {
    let setup = setup(&["zeta", "alfa", "meio"]);
    let ids: Vec<String> = setup.host.list().iter().map(|item| item["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids, ["alfa", "meio", "zeta"]);
}

#[tokio::test]
async fn plugin_pode_ler_seus_dados_no_onload_mesmo_com_a_pagina_acabando_de_abrir() {
    // A página avisa que carregou (page_ready) no meio da carga: o plugin ainda conta como "carregando".
    let setup = setup(&["um"]);
    setup.env.respond_with(|message| match message["type"].as_str().unwrap() {
        "load" => Behavior::After(Duration::from_millis(300), Ok(json!({ "commands": [], "processors": 0 }))),
        _ => Behavior::Reply(Ok(Value::Null)),
    });
    let enabling = tokio::spawn({
        let host = setup.host.clone();
        async move { host.enable("um").await }
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(setup.env.sent_of("load").len() == 1, "o pedido de carga já saiu");
    assert_eq!(setup.host.load_data("um").unwrap(), Value::Null);
    assert!(setup.host.save_data("um", &json!({ "ok": true })).is_ok());
    enabling.await.unwrap().unwrap();
    assert_eq!(entry(&setup.host.list(), "um")["loaded"], true);
}

#[tokio::test]
async fn cadeia_do_process_text_tem_orcamento_total() {
    // Três plugins lentos de 300 ms cada, mas a cadeia toda só tem 800 ms: o terceiro nem é chamado.
    let setup = setup(&["a-lento", "b-lento", "c-lento", "d-lento"]);
    setup.env.respond_with(|message| match message["type"].as_str().unwrap() {
        "load" => Behavior::Reply(Ok(json!({ "commands": [], "processors": 1 }))),
        "ping" => Behavior::Reply(Ok(Value::Null)),
        _ => Behavior::Silent,
    });
    setup.env.enable_in_settings(&["a-lento", "b-lento", "c-lento", "d-lento"]);
    setup.host.load_enabled().await;
    let started = Instant::now();
    assert_eq!(setup.host.process_text("x".into(), json!({})).await, "x");
    assert!(started.elapsed() < Duration::from_millis(1200), "levou {:?}", started.elapsed());
    assert!(setup.env.sent_of("process").len() < 4);
}

#[tokio::test]
async fn kill_switch_durante_a_carga_descarrega_o_plugin_no_fim() {
    let setup = setup(&["um"]);
    setup.env.respond_with(|message| match message["type"].as_str().unwrap() {
        "load" => Behavior::After(Duration::from_millis(250), Ok(json!({ "commands": [], "processors": 0 }))),
        _ => Behavior::Reply(Ok(Value::Null)),
    });
    let enabling = tokio::spawn({
        let host = setup.host.clone();
        async move { host.enable("um").await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    // O catálogo chega com o plugin bloqueado enquanto ele ainda carrega.
    setup.host.set_blocked(&["um".to_string()]);
    enabling.await.unwrap().unwrap();
    let item = entry(&setup.host.list(), "um");
    assert_eq!(item["loaded"], false);
    assert_eq!(item["error"], "bloqueado pelo catálogo");
    assert_eq!(setup.env.sent_of("unload").len(), 1);
}

#[tokio::test]
async fn recuperacoes_simultaneas_nao_culpam_quem_so_esperava() {
    // Dois plugins esperando resposta quando a página trava: só uma recuperação recria a janela
    // e só um plugin é culpado; o outro volta na janela nova sem a marca de "travou".
    let setup = setup(&["a-laco", "b-vitima"]);
    let closes = setup.env.closes.clone();
    setup.env.respond_with(move |message| {
        let frozen = closes.load(Ordering::SeqCst) == 0;
        match message["type"].as_str().unwrap() {
            "load" => Behavior::Reply(Ok(json!({ "commands": [{ "id": "c", "name": "C" }], "processors": 0 }))),
            "ping" if frozen => Behavior::Silent,
            "ping" => Behavior::Reply(Ok(Value::Null)),
            _ if frozen => Behavior::Silent,
            _ => Behavior::Reply(Ok(Value::Null)),
        }
    });
    setup.env.enable_in_settings(&["a-laco", "b-vitima"]);
    setup.host.load_enabled().await;
    let (first, second) = tokio::join!(setup.host.run_command("a-laco", "c"), setup.host.run_command("b-vitima", "c"));
    assert!(first.is_err() && second.is_err());
    assert_eq!(setup.env.closes.load(Ordering::SeqCst), 1, "uma só janela recriada");
    eventually("a janela nova receber os plugins", || {
        let list = setup.host.list();
        list.iter().filter(|item| item["loaded"] == true).count() == 1
    })
    .await;
    let errors: Vec<bool> = setup.host.list().iter().map(|item| item["error"].as_str().is_some_and(|text| text.contains("travou"))).collect();
    assert_eq!(errors.iter().filter(|blamed| **blamed).count(), 1, "só um plugin é culpado");
}
