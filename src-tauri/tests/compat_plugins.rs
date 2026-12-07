// Paridade real com o Electron: `validateManifest`, `cmpVersion` (plugins/index.js) e `normalize`
// do catálogo (plugins/store.js) rodam no Node com as mesmas entradas dos equivalentes em Rust, e
// os resultados têm de ser iguais. O Node é opcional; sem ele estes testes ficam sem efeito, a não
// ser que `CI` ou `SPEAKTOALL_REQUIRE_NODE` estejam definidos (aí a ausência falha).
//
// Fora do que é comparado: o catálogo do JS aceita `id` numérico (`ID_RE.test(12)` converte para
// texto); o Rust exige texto, que é o único formato que existe nos catálogos reais.

use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{json, Value};
use speaktoall_lib::plugins::{
    manifest::{cmp_version, validate_manifest},
    store::normalize,
};

fn electron(inputs: &Value) -> Option<Value> {
    let script = r"
const index = require(process.argv[1]);
const store = require(process.argv[2]);
let raw = '';
process.stdin.on('data', (c) => { raw += c; });
process.stdin.on('end', () => {
  const i = JSON.parse(raw);
  const out = {
    cmp: i.cmp.map(([a, b]) => index.cmpVersion(a, b)),
    validate: i.validate.map(([manifest, expectedId, appVersion]) => {
      try { index.validateManifest(manifest, { expectedId, appVersion }); return null; } catch (e) { return e.message; }
    }),
    normalize: i.normalize.map((data) => store.normalize(data)),
  };
  process.stdout.write(JSON.stringify(out));
});
";
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let path = |file: &str| root.join(file).to_string_lossy().replace('\\', "/");
    let mut child = match Command::new("node")
        .arg("-e")
        .arg(script)
        .arg(path("test/reference/plugins/index.js"))
        .arg(path("test/reference/plugins/store.js"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) if node_required() => panic!("o Node é obrigatório para os testes de paridade, mas não rodou: {error}"),
        Err(_) => return None,
    };
    child.stdin.take().unwrap().write_all(inputs.to_string().as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "o plugins/index.js falhou no Node: {}", String::from_utf8_lossy(&output.stderr));
    Some(serde_json::from_slice(&output.stdout).unwrap())
}

fn node_required() -> bool {
    std::env::var_os("CI").is_some() || std::env::var_os("SPEAKTOALL_REQUIRE_NODE").is_some()
}

fn good() -> Value {
    json!({ "id": "meu-plugin", "name": "Meu", "version": "1.0.0", "minAppVersion": "0.1.0", "author": "eu", "description": "d", "permissions": ["text"] })
}

fn with(patch: Value) -> Value {
    let mut manifest = good();
    for (key, value) in patch.as_object().unwrap() {
        if value == "__remove__" { manifest.as_object_mut().unwrap().remove(key); } else { manifest[key] = value.clone(); }
    }
    manifest
}

fn cases() -> Value {
    let long_name = "n".repeat(100);
    let long_description = format!("{}{}", "é".repeat(300), "x".repeat(300));
    json!({
        "cmp": [
            ["1.2.3", "1.10.0"], ["1.10.0", "1.2.3"], ["1.0", "1.0.0"], ["2", "1.9.9"], ["x", "0"], ["1.2a", "1.2"], ["", "0"],
            ["1.-1", "1.0"], ["  3.1", "3"], ["01.2", "1.2"], ["1..2", "1.0.2"], ["+2", "2"], ["0.1.12", "0.1.12"], ["0.2.0", "0.1.99"],
            ["10", "9"], ["1.0.0.1", "1.0.0"]
        ],
        "validate": [
            [good(), "meu-plugin", "0.1.12"],
            [good(), null, "0.1.12"],
            [good(), "outro", "0.1.12"],
            [with(json!({ "name": "__remove__" })), null, "0.1.12"],
            [with(json!({ "author": "   " })), null, "0.1.12"],
            [with(json!({ "version": 1 })), null, "0.1.12"],
            [with(json!({ "id": "Ab" })), null, "0.1.12"],
            [with(json!({ "id": "a" })), null, "0.1.12"],
            [with(json!({ "id": "../x" })), null, "0.1.12"],
            [with(json!({ "id": "com espaço" })), null, "0.1.12"],
            [with(json!({ "minAppVersion": "9.0.0" })), null, "0.1.12"],
            [with(json!({ "minAppVersion": "0.1.12" })), null, "0.1.12"],
            [with(json!({ "permissions": "text" })), null, "0.1.12"],
            [with(json!({ "permissions": null })), null, "0.1.12"],
            [with(json!({ "permissions": [] })), null, "0.1.12"],
            [with(json!({ "permissions": "__remove__" })), null, "0.1.12"],
            [json!([]), null, "0.1.12"],
            [json!("texto"), null, "0.1.12"],
            [json!(null), null, "0.1.12"],
            [with(json!({ "extra": { "qualquer": 1 } })), "meu-plugin", "0.1.12"]
        ],
        "normalize": [
            [{ "id": "bom", "repo": "autor/bom", "name": "Bom", "author": "x", "description": "d", "category": "Texto", "permissions": ["text", "", 5, "notes"] }],
            { "plugins": [{ "id": "bom", "repo": "a.b/c_d-e", "name": "Bom" }], "blocked": ["x", 1, "y"] },
            { "plugins": [
                { "id": "Ruim", "repo": "a/b", "name": "x" }, { "id": "sem-repo", "name": "x" }, { "id": "repo-torto", "repo": "umnome", "name": "x" },
                { "id": "repo-torto", "repo": "a/b/c", "name": "x" }, { "id": "sem-nome", "repo": "a/b" }, { "id": "nome-num", "repo": "a/b", "name": 3 },
                { "id": "repo-acento", "repo": "autor/plugíns", "name": "x" }, null, "texto", 7, [], { "id": "x", "repo": "a/b", "name": "curto" }
            ] },
            { "plugins": [{ "id": "longo", "repo": "a/b", "name": long_name, "author": long_name, "description": long_description, "category": long_name, "permissions": [long_name, "ok", null] }] },
            { "plugins": "nao-e-lista", "blocked": "nao-e-lista" },
            { "blocked": ["a"] },
            [], {}, null, "texto", 5,
            { "plugins": [{ "id": "perm-num", "repo": "a/b", "name": "x", "permissions": "text", "author": 5, "description": null }] }
        ]
    })
}

#[test]
fn versoes_manifest_e_catalogo_batem_com_o_electron() {
    let inputs = cases();
    let Some(electron) = electron(&inputs) else {
        eprintln!("aviso: Node não encontrado; paridade de plugins não conferida");
        return;
    };

    let rust_cmp: Vec<Value> = inputs["cmp"].as_array().unwrap().iter().map(|pair| json!(cmp_version(pair[0].as_str().unwrap(), pair[1].as_str().unwrap()))).collect();
    assert_eq!(Value::Array(rust_cmp), electron["cmp"], "cmpVersion");

    for (index, case) in inputs["validate"].as_array().unwrap().iter().enumerate() {
        let (manifest, expected, app) = (&case[0], case[1].as_str(), case[2].as_str().unwrap());
        let rust = validate_manifest(manifest, expected, app).err().map_or(Value::Null, Value::String);
        assert_eq!(rust, electron["validate"][index], "validateManifest #{index}: {manifest}");
    }

    for (index, data) in inputs["normalize"].as_array().unwrap().iter().enumerate() {
        let catalog = normalize(data);
        let rust = json!({ "plugins": catalog.plugins, "blocked": catalog.blocked });
        assert_eq!(rust, electron["normalize"][index], "normalize #{index}: {data}");
    }
}
