// Paridade real com o Electron: o `engine.js` (rodado no Node, com o `opencc-js` do projeto) e o
// `text.rs` / `hardware.rs` recebem as mesmas entradas e têm de devolver exatamente o mesmo.
// O Node é opcional; sem ele estes testes ficam sem efeito, a não ser que `CI` ou
// `SPEAKTOALL_REQUIRE_NODE` estejam definidos (aí a ausência falha).

use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{json, Value};
use speaktoall_lib::{engine::hardware, text};

/// Roda `engine.js` sobre as entradas e devolve `{clean, join, post, threads, cpus}`.
fn electron(inputs: &Value) -> Option<Value> {
    let script = r"
const engine = require(process.argv[1]);
const os = require('os');
let raw = '';
process.stdin.on('data', (c) => { raw += c; });
process.stdin.on('end', () => {
  const i = JSON.parse(raw);
  const out = {
    clean: (i.clean || []).map((t) => engine.cleanTranscript(t)),
    join: (i.join || []).map((s) => engine.joinSegments(s)),
    post: (i.post || []).map(([t, l, v]) => engine.postProcess(t, l, v)),
    threads: (i.threads || []).map((t) => { try { return engine.threadsFor(t); } catch (e) { return 'erro'; } }),
    cpus: os.cpus().length,
  };
  process.stdout.write(JSON.stringify(out));
});
";
    let engine_js = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test/reference/engine.js").to_string_lossy().replace('\\', "/");
    let mut child = match Command::new("node").arg("-e").arg(script).arg(engine_js).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(child) => child,
        Err(error) if node_required() => panic!("o Node é obrigatório para os testes de paridade, mas não rodou: {error}"),
        Err(_) => return None,
    };
    child.stdin.take().unwrap().write_all(inputs.to_string().as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "o engine.js falhou no Node: {}", String::from_utf8_lossy(&output.stderr));
    Some(serde_json::from_slice(&output.stdout).unwrap())
}

fn node_required() -> bool {
    std::env::var_os("CI").is_some() || std::env::var_os("SPEAKTOALL_REQUIRE_NODE").is_some()
}

#[test]
fn clean_transcript_igual_ao_js() {
    let cases = [
        "", "   ", "Olá mundo", "[BLANK_AUDIO] Olá", "a [x] b [y z] c", "[multi\nlinha] texto", "[sem fecho",
        "(música) oi", "(Música) oi", "(MÚSICA DE FUNDO) oi", "( music ) oi", "*Applause* thanks", "(applause)", "（掌声）好", "(笑声)", "*risos*",
        "(música de fundo longa demais para casar com o limite)", "(música e mais um texto qualquer aqui)", "(música", "música)",
        "(silence) (Noise) (INAUDIBLE) (inaudível) (ruído) (silêncio) (speaking in foreign language)", "(speaking in foreign language) hi",
        "♪ la la ♫", "a♪b♫c", "a\u{a0}b\u{2003}c\u{3000}d", "a\u{85}b", "\u{feff}a\u{feff}", "x\u{2028}y\u{2029}z", "(\u{a0}music\u{a0})",
        "(muſic)", "(MUSIC)", "(mUsIc)", "(SİLENCE)", "(音乐)好(掌声)", "((música))", "(música))", "*música*", "[a](música)[b]", "tab\there\r\nnew",
        "(música) (música) (música)", "texto (laughter) fim", "texto (LAUGHTER)", "(noise: 2s)", "(noise )", "(Music playing)", "*Music*",
        "\u{1f600} (música) \u{1f600}", "(música\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600})",
    ];
    let Some(expected) = electron(&json!({ "clean": cases.to_vec() })) else { return };
    for (case, expected) in cases.iter().zip(expected["clean"].as_array().unwrap()) {
        assert_eq!(text::clean_transcript(case), expected.as_str().unwrap(), "entrada: {case:?}");
    }
}

#[test]
fn join_segments_igual_ao_js() {
    let cases = json!([
        [],
        [{ "raw": " Olá", "text": "Olá" }, { "raw": " tudo", "text": "tudo" }, { "raw": " be", "text": "be" }, { "raw": "m?", "text": "m?" }],
        [{ "text": "Olá" }, { "text": "mundo" }],
        [{ "raw": null, "text": "a" }, { "text": "b" }],
        [{ "raw": "", "text": "ignorado" }, { "raw": " fim" }],
        [{ "raw": 42, "text": "x" }, { "text": 7 }, { "raw": true }, {}],
        [{ "text": null }, { "text": "a" }, { "text": "" }],
        [{ "raw": "  muitos   espaços  ", "text": "x" }, { "raw": "\t\n a\u{a0}b\u{feff}", "text": "y" }],
        [{ "raw": "a\u{85}b", "text": "x" }],
        [{ "raw": ["a", null, "b"] }, { "text": { "x": 1 } }],
        [{ "raw": " 你好", "text": "你好" }, { "raw": "，世界", "text": "，世界" }],
    ]);
    let Some(expected) = electron(&json!({ "join": cases })) else { return };
    for (case, expected) in cases.as_array().unwrap().iter().zip(expected["join"].as_array().unwrap()) {
        assert_eq!(text::join_segments(case.as_array().unwrap()), expected.as_str().unwrap(), "entrada: {case}");
    }
}

const PUNCTUATION_CASES: [&str; 14] = [
    "你好,世界.", "你好 ,世界 .", "你好!谢谢?好:行;", "ok, 你好, ok.", "A,B", "你好 \n , 吗", "你好\u{a0},", "你好\u{85},", "日本語,です.", "한국어,입니다.",
    "㐀,龥.", "\u{f900},\u{faff}.", "你好,,世界..", "1,2.3",
];

#[test]
fn pos_processamento_sem_conversao_igual_ao_js() {
    let mut cases = Vec::new();
    for text in PUNCTUATION_CASES {
        for language in ["zh", "zh-TW", "zh-CN", "pt", "en", "", "ZH"] {
            for variant in ["", "none", "x"] {
                cases.push(json!([text, language, variant]));
            }
        }
    }
    cases.push(json!(["", "zh", "traditional"]));
    let Some(expected) = electron(&json!({ "post": cases })) else { return };
    for (case, expected) in cases.iter().zip(expected["post"].as_array().unwrap()) {
        let [text, language, variant] = [0, 1, 2].map(|index| case[index].as_str().unwrap());
        assert_eq!(text::post_process(text, language, variant), expected.as_str().unwrap(), "entrada: {case}");
    }
}

/// Frases de referência para a conversão OpenCC (`cn`<->`twp` do opencc-js contra s2twp/tw2sp do
/// ferrous-opencc). As diferenças conhecidas estão fixadas em `KNOWN_OPENCC_DIFFERENCES` (e em docs/migracao-tauri.md).
const OPENCC_CASES: &[&str] = &[
    "软件开发", "我喜欢用鼠标和键盘。", "这个程序的内存占用很高,需要优化.", "请把文件保存到硬盘里!", "信息技术与网络服务", "视频通话质量很好",
    "计算机科学是一门有趣的学科。", "他在公共汽车上看见了出租车。", "服务器的默认设置需要修改", "我们的软件支持多种语言和字体",
    "打印机没有墨水了", "里面有一个后面的面包", "头发发现了发展的机会", "干净的干部在干活", "台湾的鼠标比较便宜吗?", "中国人民大学的学生",
    "这里的“引号”和‘单引号’是弯引号", "数据库和操作系统", "上海的人工智能公司", "转换为繁体或简体中文", "你好,世界.谢谢!", "语音识别转写成文字",
    "軟體開發", "我喜歡用滑鼠和鍵盤。", "這個程式的記憶體佔用很高,需要最佳化.", "請把檔案儲存到硬碟裡!", "資訊技術與網路服務", "影片通話品質很好",
    "電腦科學是一門有趣的學科。", "他在公車上看見了計程車。", "伺服器的預設設定需要修改", "列印機沒有墨水了", "裡面有一個後面的麵包", "頭髮發現了發展的機會",
    "乾淨的幹部在幹活", "中國人民大學的學生", "資料庫和作業系統", "語音辨識轉寫成文字",
    "明天下午三点开会,请准备好演示文稿.", "我想预订一张去北京的机票", "这台笔记本电脑的屏幕分辨率很高", "网络连接断开了,请重新登录账号",
    "用户名和密码不正确", "下载安装包之后运行安装程序", "程序员每天都在调试代码", "这是一个开源项目,欢迎贡献代码",
    "手机应用商店里有很多软件", "她的发言得到了大家的认可", "我们需要升级操作系统的版本", "麦克风的音量太小了",
    "會議明天下午三點開始,請準備好簡報.", "我想訂一張去北京的機票", "這台筆記型電腦的螢幕解析度很高", "網路連線中斷了,請重新登入帳號",
    "使用者名稱和密碼不正確", "下載安裝包之後執行安裝程式", "程式設計師每天都在除錯程式碼", "這是一個開源專案,歡迎貢獻程式碼",
    "手機應用程式商店裡有很多軟體", "麥克風的音量太小了", "雲端儲存空間不足", "人工智慧正在改變世界",
];

/// Diferenças conhecidas entre o opencc-js e o ferrous-opencc: os dicionários são de versões
/// diferentes do OpenCC (o opencc-js 1.x é anterior ao que o ferrous-opencc 0.4 embute). O teste
/// as fixa: qualquer outra frase que passe a divergir, ou uma destas que mude, falha.
/// Cada item: variante, entrada, saída do opencc-js, saída do ferrous-opencc.
const KNOWN_OPENCC_DIFFERENCES: &[[&str; 4]] = &[
    ["traditional", "请把文件保存到硬盘里!", "請把檔案儲存到硬盤裡！", "請把檔案儲存到硬碟裡！"],
    ["simplified", "伺服器的預設設定需要修改", "服务器的预设设置需要修改", "服务器的缺省设置需要修改"],
    ["traditional", "这台笔记本电脑的屏幕分辨率很高", "這檯筆記本電腦的螢幕解析度很高", "這檯筆記型電腦的螢幕解析度很高"],
];

#[test]
fn conversao_opencc_igual_ao_opencc_js() {
    let mut cases = Vec::new();
    for text in OPENCC_CASES {
        for variant in ["traditional", "simplified"] {
            cases.push(json!([text, "zh", variant]));
        }
    }
    let Some(expected) = electron(&json!({ "post": cases })) else { return };
    let mut differences = Vec::new();
    for (case, expected) in cases.iter().zip(expected["post"].as_array().unwrap()) {
        let [text, language, variant] = [0, 1, 2].map(|index| case[index].as_str().unwrap());
        let actual = text::post_process(text, language, variant);
        if actual != expected.as_str().unwrap() {
            differences.push(vec![variant.to_string(), text.to_string(), expected.as_str().unwrap().to_string(), actual]);
        }
    }
    let known: Vec<Vec<String>> = KNOWN_OPENCC_DIFFERENCES.iter().map(|item| item.iter().map(|part| part.to_string()).collect()).collect();
    assert_eq!(differences, known, "{} de {} frases diferem do opencc-js", differences.len(), cases.len());
}

#[test]
fn threads_iguais_ao_js() {
    let cases = [json!({}), json!({ "threads": 0 }), json!({ "threads": 1 }), json!({ "threads": 2 }), json!({ "threads": 3 }), json!({ "threads": 6 }),
        json!({ "threads": 8 }), json!({ "threads": 64 }), json!({ "threads": -1 }), json!({ "threads": 2.5 }), json!({ "threads": null }), json!({ "threads": "4" }), json!({ "threads": "2" }), json!({ "threads": "64" }), json!({ "threads": "0" }), json!({ "threads": true })];
    let Some(expected) = electron(&json!({ "threads": cases })) else { return };
    let cpus = expected["cpus"].as_u64().unwrap() as usize;
    for (case, expected) in cases.iter().zip(expected["threads"].as_array().unwrap()) {
        let actual = hardware::threads_for(case.get("threads"), cpus);
        assert_eq!(actual, expected.as_f64().unwrap(), "entrada: {case}, cpus: {cpus}");
    }
    // A regra do padrão vale para qualquer quantidade de núcleos, não só a desta máquina.
    for logical in [1, 2, 3, 4, 8, 12, 16, 20, 32, 64, 128] {
        assert_eq!(hardware::default_threads(logical), (logical / 2).clamp(1, 8), "{logical}");
    }
}
