// Máquina do ditado com fakes: nenhum microfone, nenhum motor, nenhuma tecla injetada.

use std::{
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde_json::json;

use super::*;

/// Clipe programado: caminho, duração e se o microfone estava mudo.
type ClipSpec = Result<(Option<PathBuf>, f64, bool), String>;

/// O que o ditado pediu ao app, em ordem, mais as respostas programadas.
struct Fake {
    log: Mutex<Vec<String>>,
    notes: Mutex<Vec<(Value, Option<PathBuf>)>>,
    settings: Mutex<Value>,
    engine: Mutex<EngineState>,
    open: Mutex<Result<(), String>>,
    open_delay: Duration,
    clip: Mutex<ClipSpec>,
    transcription: Mutex<Result<Transcription, String>>,
    transcribe_delay: Duration,
    inject: Mutex<Result<(), String>>,
    uppercase: bool,
}

impl Fake {
    fn new(clip: Option<PathBuf>, duration_ms: f64) -> Arc<Fake> {
        Arc::new(Fake {
            log: Mutex::default(),
            notes: Mutex::default(),
            settings: Mutex::new(json!({
                "sounds": true, "micDevice": "default", "language": "pt", "injectMode": "paste",
                "saveDictationNotes": true, "saveAudio": false, "chineseVariant": "traditional"
            })),
            engine: Mutex::new(EngineState::Ready),
            open: Mutex::new(Ok(())),
            open_delay: Duration::ZERO,
            clip: Mutex::new(Ok((clip, duration_ms, false))),
            transcription: Mutex::new(Ok(Transcription { text: "Olá mundo".into(), segments: vec![json!({ "t0": 0, "t1": 900, "text": "Olá mundo" })], language: Some("pt".into()) })),
            transcribe_delay: Duration::ZERO,
            inject: Mutex::new(Ok(())),
            uppercase: false,
        })
    }

    fn note(&self, entry: impl Into<String>) {
        self.log.lock().unwrap().push(entry.into());
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn has(&self, entry: &str) -> bool {
        self.log().iter().any(|line| line == entry)
    }

    fn position(&self, entry: &str) -> usize {
        self.log().iter().position(|line| line == entry).unwrap_or_else(|| panic!("{entry} não está em {:?}", self.log()))
    }

    fn set(&self, key: &str, value: Value) {
        self.settings.lock().unwrap()[key] = value;
    }
}

impl Host for Fake {
    fn settings(&self) -> Value {
        self.settings.lock().unwrap().clone()
    }

    fn engine_state(&self) -> EngineState {
        *self.engine.lock().unwrap()
    }

    fn label(&self, key: &str) -> String {
        format!("[{key}]")
    }

    fn open_mic(&self) -> Result<(), String> {
        std::thread::sleep(self.open_delay);
        self.note("open_mic");
        self.open.lock().unwrap().clone()
    }

    fn close_mic(&self) -> Result<DictationClip, String> {
        self.note("close_mic");
        self.clip.lock().unwrap().clone().map(|(path, duration_ms, mic_silent)| DictationClip { path, duration_ms, mic_silent })
    }

    fn discard_mic(&self) {
        self.note("discard_mic");
    }

    fn transcribe(&self, wav: Vec<u8>, language: String) -> Boxed<Result<Transcription, String>> {
        self.note(format!("transcribe:{}:{language}", wav.len()));
        let (result, delay) = (self.transcription.lock().unwrap().clone(), self.transcribe_delay);
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            result
        })
    }

    fn process_text(&self, text: String, language: String) -> Boxed<Result<String, String>> {
        self.note(format!("process_text:{language}"));
        let upper = self.uppercase;
        Box::pin(async move { Ok(if upper { text.to_uppercase() } else { text }) })
    }

    fn inject(&self, text: &str, mode: &str) -> Result<(), String> {
        self.note(format!("inject:{mode}:{text}"));
        self.inject.lock().unwrap().clone()
    }

    fn overlay(&self, command: Value) {
        let kind = command["type"].as_str().unwrap().to_string();
        match command["message"].as_str() {
            Some(message) => self.note(format!("overlay:{kind}:{message}")),
            None => self.note(format!("overlay:{kind}")),
        }
    }

    fn hide_overlay(&self) {
        self.note("hide_overlay");
    }

    fn state_changed(&self, state: &str) {
        self.note(format!("state:{state}"));
    }

    fn show_main(&self) {
        self.note("show_main");
    }

    fn save_note(&self, note: Value, audio: Option<PathBuf>) -> Result<(), String> {
        self.note("save_note");
        self.notes.lock().unwrap().push((note, audio));
        Ok(())
    }

    fn reset_hotkey(&self) {
        self.note("reset_hotkey");
    }
}

/// WAV de mentira (a transcrição é falsa): só precisa existir e ter tamanho.
fn clip_file(dir: &tempfile::TempDir) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = dir.path().join(format!("ditado-{}.wav", COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::write(&path, vec![7u8; 4410]).unwrap();
    path
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "tempo esgotado esperando: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Espera o ditado terminar: `idle` e o último aviso (`reset_hotkey`) já entregue ao app.
fn wait_idle(dictation: &Dictation, fake: &Fake) {
    wait_until("o ditado voltar a idle", || dictation.state() == State::Idle && fake.log().last().is_some_and(|line| line == "reset_hotkey"));
}

/// Aperta o atalho e espera o microfone abrir (o estado só vira `recording` depois disso).
fn record(dictation: &Arc<Dictation>, fake: &Fake) {
    let recorded = fake.log().iter().filter(|line| *line == "state:recording").count();
    dictation.start();
    // Com um microfone rápido a abertura pode terminar antes desta linha.
    assert!(matches!(dictation.state(), State::Opening | State::Recording));
    wait_until("o microfone abrir", || dictation.state() == State::Recording && fake.log().iter().filter(|line| *line == "state:recording").count() > recorded);
}

/// Segura o atalho por um instante, solta e espera o ditado terminar.
fn dictate(dictation: &Arc<Dictation>, fake: &Fake) {
    record(dictation, fake);
    dictation.stop();
    assert_eq!(dictation.state(), State::Transcribing);
    wait_idle(dictation, fake);
}

#[test]
fn fluxo_completo_grava_transcreve_injeta_e_salva_a_nota() {
    let dir = tempfile::tempdir().unwrap();
    let clip = clip_file(&dir);
    let fake = Fake::new(Some(clip.clone()), 1200.0);
    let dictation = Dictation::new(fake.clone());

    dictate(&dictation, &fake);

    assert_eq!(
        fake.log(),
        [
            "overlay:start", "open_mic", "overlay:recording", "state:recording", "state:transcribing", "overlay:stop", "close_mic", "overlay:transcribing",
            "transcribe:4410:pt", "process_text:pt", "inject:paste:Olá mundo", "overlay:done", "save_note", "state:idle", "reset_hotkey",
        ]
    );
    let notes = fake.notes.lock().unwrap();
    assert_eq!(notes.len(), 1);
    let (note, audio) = &notes[0];
    assert_eq!(note["text"], "Olá mundo");
    assert_eq!(note["source"], "dictation");
    assert_eq!(note["language"], "pt");
    assert_eq!(note["durationMs"], 1200.0);
    assert_eq!(note["segments"][0]["text"], "Olá mundo");
    // `saveAudio` desligado: a nota não guarda o clipe, e o temporário é apagado.
    assert_eq!(*audio, None);
    assert!(!clip.exists());
}

#[test]
fn modo_type_vai_para_o_injetor() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some(clip_file(&dir)), 800.0);
    fake.set("injectMode", json!("type"));
    let dictation = Dictation::new(fake.clone());
    dictate(&dictation, &fake);
    assert!(fake.has("inject:type:Olá mundo"));
}

#[test]
fn sem_salvar_notas_nada_e_gravado() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some(clip_file(&dir)), 800.0);
    fake.set("saveDictationNotes", json!(false));
    let dictation = Dictation::new(fake.clone());
    dictate(&dictation, &fake);
    assert!(fake.has("inject:paste:Olá mundo"));
    assert!(!fake.has("save_note"));
}

#[test]
fn salvar_audio_entrega_o_clipe_a_nota() {
    let dir = tempfile::tempdir().unwrap();
    let clip = clip_file(&dir);
    let fake = Fake::new(Some(clip.clone()), 800.0);
    fake.set("saveAudio", json!(true));
    let dictation = Dictation::new(fake.clone());
    dictate(&dictation, &fake);
    assert_eq!(fake.notes.lock().unwrap()[0].1.as_ref(), Some(&clip));
    // O `Host` copia o arquivo para dentro da nota; depois disso o temporário não serve mais.
    assert!(!clip.exists());
}

#[test]
fn ditado_curto_demais_e_descartado() {
    let dir = tempfile::tempdir().unwrap();
    let clip = clip_file(&dir);
    let fake = Fake::new(Some(clip.clone()), 349.0);
    let dictation = Dictation::new(fake.clone());
    dictate(&dictation, &fake);
    assert!(fake.has("hide_overlay"));
    assert!(!fake.log().iter().any(|line| line.starts_with("transcribe") || line.starts_with("inject")));
    assert!(!fake.has("save_note"));
    assert!(!clip.exists());

    // Exatamente no limite vale.
    *fake.clip.lock().unwrap() = Ok((Some(clip_file(&dir)), MIN_MS, false));
    dictate(&dictation, &fake);
    assert!(fake.has("inject:paste:Olá mundo"));
}

#[test]
fn so_silencio_sem_clipe_tambem_e_descartado() {
    let fake = Fake::new(None, 0.0);
    let dictation = Dictation::new(fake.clone());
    dictate(&dictation, &fake);
    assert!(fake.has("hide_overlay"));
    assert!(!fake.log().iter().any(|line| line.starts_with("transcribe")));
}

#[test]
fn microfone_mudo_mostra_o_erro_e_nao_transcreve() {
    let fake = Fake::new(None, 0.0);
    *fake.clip.lock().unwrap() = Ok((None, 0.0, true));
    let dictation = Dictation::new(fake.clone());
    dictate(&dictation, &fake);
    assert!(fake.has("overlay:error:[overlay.mic-silent]"));
    assert!(!fake.has("hide_overlay"));
    assert!(!fake.log().iter().any(|line| line.starts_with("transcribe")));
}

#[test]
fn motor_nao_instalado_pede_a_configuracao() {
    let fake = Fake::new(None, 0.0);
    *fake.engine.lock().unwrap() = EngineState::NotInstalled;
    let dictation = Dictation::new(fake.clone());
    dictation.start();
    assert_eq!(dictation.state(), State::Idle);
    assert_eq!(fake.log(), ["overlay:error:[overlay.setup-engine]", "show_main", "state:needs-setup", "reset_hotkey"]);
}

#[test]
fn motor_ainda_subindo_so_avisa() {
    let fake = Fake::new(None, 0.0);
    *fake.engine.lock().unwrap() = EngineState::Starting;
    let dictation = Dictation::new(fake.clone());
    dictation.start();
    assert_eq!(dictation.state(), State::Idle);
    assert_eq!(fake.log(), ["overlay:error:[overlay.engine-starting]", "reset_hotkey"]);
}

#[test]
fn transcricao_so_com_marcas_de_ruido_nao_injeta() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some(clip_file(&dir)), 900.0);
    fake.transcription.lock().unwrap().as_mut().unwrap().text = "[BLANK_AUDIO] (música) ♪".into();
    let dictation = Dictation::new(fake.clone());
    dictate(&dictation, &fake);
    assert!(fake.has("hide_overlay"));
    assert!(!fake.log().iter().any(|line| line.starts_with("inject") || line.starts_with("process_text")));
}

#[test]
fn texto_e_limpo_antes_de_injetar() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some(clip_file(&dir)), 900.0);
    fake.transcription.lock().unwrap().as_mut().unwrap().text = "[BLANK_AUDIO]  Olá   mundo (aplausos) ".into();
    let dictation = Dictation::new(fake.clone());
    dictate(&dictation, &fake);
    assert!(fake.has("inject:paste:Olá mundo"));
}

#[test]
fn chines_e_convertido_para_a_variante_escolhida() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some(clip_file(&dir)), 900.0);
    fake.set("language", json!("zh"));
    *fake.transcription.lock().unwrap() = Ok(Transcription { text: "软件开发,谢谢.".into(), segments: vec![], language: Some("zh".into()) });
    let dictation = Dictation::new(fake.clone());
    dictate(&dictation, &fake);
    assert!(fake.has("inject:paste:軟體開發，謝謝。"));
}

#[test]
fn idioma_detectado_vale_mais_que_o_configurado() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some(clip_file(&dir)), 900.0);
    fake.set("language", json!(""));
    fake.transcription.lock().unwrap().as_mut().unwrap().language = Some("en".into());
    let dictation = Dictation::new(fake.clone());
    dictate(&dictation, &fake);
    assert!(fake.has("transcribe:4410:"));
    assert_eq!(fake.notes.lock().unwrap()[0].0["language"], "en");
}

#[test]
fn ponto_de_extensao_dos_plugins_pode_trocar_o_texto() {
    let dir = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(Some(clip_file(&dir)), 900.0);
    Arc::get_mut(&mut fake).unwrap().uppercase = true;
    let dictation = Dictation::new(fake.clone());
    dictate(&dictation, &fake);
    assert!(fake.has("inject:paste:OLÁ MUNDO"));
    assert_eq!(fake.notes.lock().unwrap()[0].0["text"], "OLÁ MUNDO");
}

#[test]
fn erro_da_transcricao_aparece_no_overlay_cortado_em_60_caracteres() {
    let dir = tempfile::tempdir().unwrap();
    let clip = clip_file(&dir);
    let fake = Fake::new(Some(clip.clone()), 900.0);
    *fake.transcription.lock().unwrap() = Err("é".repeat(100));
    let dictation = Dictation::new(fake.clone());
    dictate(&dictation, &fake);
    assert!(fake.has(&format!("overlay:error:{}", "é".repeat(60))));
    assert!(!fake.log().iter().any(|line| line.starts_with("inject")));
    assert!(!fake.has("save_note"));
    assert!(!clip.exists());
    // Volta a idle e o atalho é liberado: dá para ditar de novo.
    assert!(fake.has("reset_hotkey"));
}

#[test]
fn erro_do_injetor_nao_salva_a_nota() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some(clip_file(&dir)), 900.0);
    *fake.inject.lock().unwrap() = Err("o app em foco roda como administrador".into());
    let dictation = Dictation::new(fake.clone());
    dictate(&dictation, &fake);
    assert!(fake.has("overlay:error:o app em foco roda como administrador"));
    assert!(!fake.has("overlay:done"));
    assert!(!fake.has("save_note"));
}

#[test]
fn cancelar_durante_a_gravacao_descarta_tudo() {
    let fake = Fake::new(None, 0.0);
    let dictation = Dictation::new(fake.clone());
    dictation.start();
    dictation.cancel();
    assert_eq!(dictation.state(), State::Idle);
    wait_until("o microfone ser solto", || fake.has("discard_mic"));
    let log = fake.log();
    assert!(log.contains(&"overlay:cancel".to_string()));
    assert!(!log.iter().any(|line| line == "close_mic" || line.starts_with("transcribe") || line.starts_with("inject")));
    // Cancelar sem gravar não faz nada.
    let before = fake.log().len();
    dictation.cancel();
    assert_eq!(fake.log().len(), before);
}

#[test]
fn cancelar_durante_a_transcricao_nao_injeta() {
    let dir = tempfile::tempdir().unwrap();
    let clip = clip_file(&dir);
    let mut fake = Fake::new(Some(clip.clone()), 900.0);
    Arc::get_mut(&mut fake).unwrap().transcribe_delay = Duration::from_millis(300);
    let dictation = Dictation::new(fake.clone());
    record(&dictation, &fake);
    dictation.stop();
    wait_until("a transcrição começar", || fake.log().iter().any(|line| line.starts_with("transcribe")));
    dictation.cancel();
    assert_eq!(dictation.state(), State::Idle);
    wait_until("o clipe ser apagado", || !clip.exists());
    std::thread::sleep(Duration::from_millis(100));
    assert!(!fake.log().iter().any(|line| line.starts_with("inject")));
    assert!(!fake.has("save_note"));
}

#[test]
fn soltar_antes_de_o_microfone_abrir_avisa_que_demorou_e_solta_o_microfone() {
    let dir = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(Some(clip_file(&dir)), 900.0);
    // O driver às vezes leva vários segundos para abrir.
    Arc::get_mut(&mut fake).unwrap().open_delay = Duration::from_millis(250);
    let dictation = Dictation::new(fake.clone());
    dictation.start();
    assert_eq!(dictation.state(), State::Opening);
    // Ainda abrindo: nada de bipe, onda, ícone de gravação nem estado `recording`.
    assert_eq!(fake.log(), ["overlay:start"]);
    dictation.stop();
    assert_eq!(dictation.state(), State::Idle);
    wait_until("o microfone ser solto", || fake.has("discard_mic"));
    assert!(fake.has("overlay:error:[overlay.mic-slow]"));
    assert!(fake.position("open_mic") < fake.position("discard_mic"));
    // O microfone que abriu atrasado não vira gravação.
    assert!(!fake.has("overlay:recording") && !fake.has("state:recording"));
    assert!(!fake.log().iter().any(|line| line == "close_mic" || line.starts_with("transcribe") || line.starts_with("inject")));
}

#[test]
fn microfone_que_nao_abre_encerra_o_ditado_com_erro() {
    let fake = Fake::new(None, 0.0);
    *fake.open.lock().unwrap() = Err("sem dispositivo".into());
    let dictation = Dictation::new(fake.clone());
    dictation.start();
    wait_idle(&dictation, &fake);
    assert!(fake.has("overlay:error:[overlay.mic-unavailable]"));
    assert!(!fake.has("overlay:recording") && !fake.has("state:recording"));
    // Soltar o atalho depois não faz nada.
    dictation.stop();
    assert!(!fake.has("close_mic"));
}

#[test]
fn abertura_que_termina_depois_de_um_cancelamento_e_ignorada() {
    let mut fake = Fake::new(None, 0.0);
    Arc::get_mut(&mut fake).unwrap().open_delay = Duration::from_millis(200);
    let dictation = Dictation::new(fake.clone());
    dictation.start();
    dictation.cancel();
    wait_until("o microfone ser solto", || fake.has("discard_mic"));
    assert_eq!(dictation.state(), State::Idle);
    assert!(!fake.has("overlay:recording"));
}

#[test]
fn travar_so_mostra_o_cadeado_gravando() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some(clip_file(&dir)), 900.0);
    let dictation = Dictation::new(fake.clone());
    dictation.lock();
    assert!(!fake.has("overlay:lock"));
    record(&dictation, &fake);
    dictation.lock();
    assert!(fake.has("overlay:lock"));
    dictation.stop();
    wait_idle(&dictation, &fake);
}

#[test]
fn comecar_de_novo_com_o_ditado_em_andamento_e_ignorado() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some(clip_file(&dir)), 900.0);
    let dictation = Dictation::new(fake.clone());
    record(&dictation, &fake);
    // Começar de novo é ignorado, mas o atalho volta a idle (senão ficaria "travado" sem gravação).
    let resets = fake.log().iter().filter(|line| *line == "reset_hotkey").count();
    dictation.start();
    assert_eq!(fake.log().iter().filter(|line| *line == "overlay:start").count(), 1);
    assert_eq!(fake.log().iter().filter(|line| *line == "reset_hotkey").count(), resets + 1);
    dictation.stop();
    // `stop` fora de `recording` também é ignorado.
    dictation.stop();
    wait_idle(&dictation, &fake);
    assert_eq!(fake.log().iter().filter(|line| *line == "close_mic").count(), 1);
}

#[test]
fn bandeja_comeca_e_para() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some(clip_file(&dir)), 900.0);
    let dictation = Dictation::new(fake.clone());
    dictation.toggle();
    wait_until("o microfone abrir", || dictation.state() == State::Recording);
    dictation.toggle();
    assert_eq!(dictation.state(), State::Transcribing);
    wait_idle(&dictation, &fake);
    assert!(fake.has("inject:paste:Olá mundo"));
}

#[test]
fn novo_ditado_logo_apos_cancelar_nao_e_afetado_pelo_antigo() {
    let dir = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(Some(clip_file(&dir)), 900.0);
    Arc::get_mut(&mut fake).unwrap().transcribe_delay = Duration::from_millis(250);
    let dictation = Dictation::new(fake.clone());
    record(&dictation, &fake);
    dictation.stop();
    wait_until("a transcrição começar", || fake.log().iter().any(|line| line.starts_with("transcribe")));
    dictation.cancel();
    *fake.clip.lock().unwrap() = Ok((Some(clip_file(&dir)), 900.0, false));
    record(&dictation, &fake);
    // O trabalho do ditado cancelado termina no meio do novo: não pode derrubar o estado nem injetar.
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(dictation.state(), State::Recording);
    assert!(!fake.log().iter().any(|line| line.starts_with("inject")));
    dictation.stop();
    wait_idle(&dictation, &fake);
    assert_eq!(fake.log().iter().filter(|line| line.starts_with("inject")).count(), 1);
}

#[test]
fn nomes_dos_estados_sao_os_do_evento() {
    assert_eq!(State::Idle.name(), "idle");
    // Abrindo ainda não é gravando para a interface e a bandeja.
    assert_eq!(State::Opening.name(), "idle");
    assert_eq!(State::Recording.name(), "recording");
    assert_eq!(State::Transcribing.name(), "transcribing");
}
