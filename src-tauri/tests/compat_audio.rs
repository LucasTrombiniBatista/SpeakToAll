// Paridade real com o Electron: o `test/reference/audio.js` (rodado no Node) e o `trim.rs` / `wav.rs` recebem os mesmos
// sinais e têm de devolver exatamente o mesmo corte de silêncio e os mesmos bytes de WAV.
// O Node é opcional; sem ele estes testes ficam sem efeito, a não ser que `CI` ou
// `SPEAKTOALL_REQUIRE_NODE` estejam definidos (aí a ausência falha).

use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{json, Value};
use speaktoall_lib::audio::{trim, wav};

/// Carrega `test/reference/audio.js` num contexto isolado (com um `window` vazio) e expõe o `trimSilence`, que o
/// arquivo não exporta. Recebe `{ trims: [[amostras]], wavs: [{ samples, rate }] }` e devolve, para cada
/// corte, as amostras que sobraram e o WAV delas; para cada `wavs`, o WAV (em base64).
fn electron(inputs: &Value) -> Option<Value> {
    let script = r"
const fs = require('fs');
const vm = require('vm');
const source = fs.readFileSync(process.argv[1], 'utf8').replace('window.staAudio = {', 'window.staAudio = { trimSilence,');
const window = {};
vm.runInNewContext(source, { window });
const { trimSilence, concat, encodeWav } = window.staAudio;
const b64 = (buf) => Buffer.from(buf).toString('base64');
let raw = '';
process.stdin.on('data', (c) => { raw += c; });
process.stdin.on('end', () => {
  const input = JSON.parse(raw);
  const trims = input.trims.map((samples) => {
    const all = Float32Array.from(samples);
    // O worklet entrega blocos de 2048 amostras; o último (do flush) pode ser menor.
    const chunks = [];
    for (let i = 0; i < all.length; i += 2048) chunks.push(all.slice(i, i + 2048));
    const kept = concat(trimSilence(chunks));
    return { samples: Array.from(kept), wav: b64(encodeWav(kept)) };
  });
  const wavs = input.wavs.map(({ samples, rate }) => b64(encodeWav(Float32Array.from(samples), rate)));
  process.stdout.write(JSON.stringify({ trims, wavs }));
});
";
    let audio_js = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test/reference/audio.js").to_string_lossy().replace('\\', "/");
    let mut child = match Command::new("node").arg("-e").arg(script).arg(audio_js).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(child) => child,
        Err(error) if node_required() => panic!("o Node é obrigatório para os testes de paridade, mas não rodou: {error}"),
        Err(_) => return None,
    };
    child.stdin.take().unwrap().write_all(inputs.to_string().as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "o audio.js falhou no Node: {}", String::from_utf8_lossy(&output.stderr));
    Some(serde_json::from_slice(&output.stdout).unwrap())
}

fn node_required() -> bool {
    std::env::var_os("CI").is_some() || std::env::var_os("SPEAKTOALL_REQUIRE_NODE").is_some()
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, byte)| acc | (u32::from(*byte) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Seno de amplitude `amp` por `blocks` blocos de 2048 amostras (RMS = amp / raiz de 2).
fn tone(amp: f32, blocks: usize) -> Vec<f32> {
    (0..blocks * trim::BLOCK).map(|i| amp * (i as f32 * 0.1).sin()).collect()
}

/// Gerador congruencial: amostras repetíveis sem depender de uma crate de números aleatórios.
fn noise(seed: u32, amp: f32, len: usize) -> Vec<f32> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            amp * ((state >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0)
        })
        .collect()
}

fn concat(parts: &[Vec<f32>]) -> Vec<f32> {
    parts.concat()
}

fn trim_cases() -> Vec<Vec<f32>> {
    // Limiar do JS: RMS 0,006. Seno de pico 0,0095 tem RMS 0,0067 (acima); de pico 0,008, 0,0057 (abaixo).
    vec![
        vec![],
        vec![0.0; 100],
        vec![0.0; trim::BLOCK * 6],
        tone(0.3, 1),
        tone(0.3, 4),
        concat(&[tone(0.0, 5), tone(0.3, 3), tone(0.0, 5)]),
        concat(&[tone(0.3, 3), tone(0.0, 9)]),
        concat(&[tone(0.0, 9), tone(0.3, 3)]),
        concat(&[tone(0.0, 2), tone(0.3, 1), tone(0.0, 2)]),
        concat(&[tone(0.0, 4), tone(0.0095, 2), tone(0.0, 4)]),
        concat(&[tone(0.0, 4), tone(0.008, 2), tone(0.0, 4)]),
        // Um bloco acima do limiar no meio de pausas, depois outro bem mais adiante.
        concat(&[tone(0.0, 6), tone(0.05, 1), tone(0.0, 7), tone(0.05, 1), tone(0.0, 6)]),
        // Último bloco parcial (o flush do worklet), com e sem som.
        concat(&[tone(0.0, 4), tone(0.2, 2), noise(1, 0.3, 700)]),
        concat(&[tone(0.0, 4), tone(0.2, 2), vec![0.0; 700]]),
        concat(&[vec![0.0; 300], tone(0.2, 1)]),
        // Ruído de fundo abaixo do limiar com fala no meio.
        concat(&[noise(2, 0.004, trim::BLOCK * 5), noise(3, 0.5, trim::BLOCK * 3), noise(4, 0.004, trim::BLOCK * 5 + 123)]),
        noise(5, 0.02, trim::BLOCK * 8 + 1),
    ]
}

#[test]
fn corte_de_silencio_e_wav_iguais_ao_js() {
    let cases = trim_cases();
    // WAV: valores fora de [-1, 1], zeros, extremos, taxas diferentes e os negativos/positivos do ruído.
    let wavs: Vec<(Vec<f32>, u32)> = vec![
        (vec![], 16000),
        (vec![0.0, 1.0, -1.0, 0.5, -0.5, 2.0, -2.0, 1e-9, -1e-9, 0.999999, -0.999999], 16000),
        (noise(7, 1.3, 5000), 16000),
        (noise(8, 0.01, 3001), 44100),
        (tone(0.7, 2), 8000),
    ];
    let Some(expected) = electron(&json!({ "trims": cases, "wavs": wavs.iter().map(|(s, r)| json!({ "samples": s, "rate": r })).collect::<Vec<_>>() })) else { return };

    for (index, (case, expected)) in cases.iter().zip(expected["trims"].as_array().unwrap()).enumerate() {
        let trimmed = trim::trim_silence(case);
        let js: Vec<f32> = expected["samples"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
        assert_eq!(trimmed.len(), js.len(), "caso {index}: tamanho do corte");
        assert_eq!(trimmed, js, "caso {index}: amostras do corte");
        let bytes = wav::encode_wav_bytes(&trimmed, 16000).unwrap();
        assert_eq!(base64(&bytes), expected["wav"].as_str().unwrap(), "caso {index}: WAV do corte");
    }
    for (index, ((samples, rate), expected)) in wavs.iter().zip(expected["wavs"].as_array().unwrap()).enumerate() {
        let bytes = wav::encode_wav_bytes(samples, *rate).unwrap();
        assert_eq!(base64(&bytes), expected.as_str().unwrap(), "WAV {index} (taxa {rate})");
    }
}

#[test]
fn rms_por_bloco_igual_ao_js_nos_casos_de_limite() {
    // O RMS dos blocos de teste fica longe do limiar de 0,006, mas confere o próprio cálculo.
    let block = tone(0.0095, 1);
    assert!((trim::rms(&block) - 0.0095 / 2f32.sqrt()).abs() < 5e-5);
    assert!(trim::rms(&block) > trim::SILENCE_RMS);
    assert!(trim::rms(&tone(0.008, 1)) < trim::SILENCE_RMS);
}
