//! Liga o hook de teclado à máquina de estados e entrega o resultado ao app.
//!
//! A máquina (`machine::Hotkeys`) é pura: o tempo entra por parâmetro. Aqui ela fica atrás de um
//! `Mutex`, recebe os eventos do hook numa thread consumidora (ou, nos testes, eventos sintéticos) e
//! despacha as saídas: `start/stop/lock/cancel` para quem escuta o atalho e o resultado da captura
//! de atalho (Configurações) para quem a pediu. Os testes nunca instalam o hook global.

use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

use serde_json::Value;
use tokio::sync::oneshot;

use super::{
    keys,
    machine::{CaptureResult, Event, Hotkeys, KeyEvent, Mode, Mods, Output},
};
use crate::lock;

/// Quem escuta `start/stop/lock/cancel`. Roda na thread do consumidor: não pode bloquear.
pub type EventFn = Arc<dyn Fn(Event) + Send + Sync>;

pub struct HotkeyService {
    machine: Mutex<Hotkeys>,
    on_event: EventFn,
    /// Quem espera o resultado da captura em andamento.
    capture: Mutex<Option<oneshot::Sender<CaptureResult>>>,
    epoch: Instant,
    #[cfg(windows)]
    hook: Mutex<Option<super::win::Hook>>,
}

impl HotkeyService {
    pub fn new(on_event: EventFn) -> Arc<Self> {
        Arc::new(Self {
            machine: Mutex::new(Hotkeys::new()),
            on_event,
            capture: Mutex::new(None),
            epoch: Instant::now(),
            #[cfg(windows)]
            hook: Mutex::new(None),
        })
    }

    /// Milissegundos desde a criação do serviço (a máquina só conhece o tempo por inteiros).
    pub fn now_ms(&self) -> u64 {
        Instant::now().saturating_duration_since(self.epoch).as_millis() as u64
    }

    fn dispatch(&self, outputs: Vec<Output>) {
        for output in outputs {
            match output {
                Output::Hotkey(event) => (self.on_event)(event),
                Output::Capture(result) => {
                    if let Some(sender) = lock(&self.capture).take() {
                        let _ = sender.send(result);
                    }
                }
            }
        }
    }

    /// Roda uma operação na máquina e despacha o que ela devolveu já sem a trava.
    fn with_machine<T>(&self, run: impl FnOnce(&mut Hotkeys) -> (T, Vec<Output>)) -> T {
        let (value, outputs) = run(&mut lock(&self.machine));
        self.dispatch(outputs);
        value
    }

    /// Aplica `hotkeyKeys`, `hotkeyMode` e `tapToLock` das configurações. Valor inválido não é erro:
    /// a configuração anterior continua valendo (como o `configure` do JS). Um ditado em andamento é cancelado.
    pub fn configure(&self, settings: &Value) {
        let codes: Option<Vec<i64>> = settings.get("hotkeyKeys").and_then(Value::as_array).map(|list| list.iter().filter_map(Value::as_i64).collect());
        let parsed = codes.as_deref().and_then(|codes| keys::keys_from_config(Some(codes), None, [false; 4]));
        let mode = match settings.get("hotkeyMode").and_then(Value::as_str) {
            Some("hold") => Some(Mode::Hold),
            Some("toggle") => Some(Mode::Toggle),
            _ => None,
        };
        let tap_to_lock = settings.get("tapToLock").and_then(Value::as_bool);
        self.with_machine(|machine| ((), machine.configure(parsed.as_deref(), mode, tap_to_lock)));
    }

    /// Rótulo do atalho atual (ex.: `Ctrl+Shift+Space`).
    pub fn label(&self) -> String {
        lock(&self.machine).label()
    }

    /// Desligar durante um ditado o cancela (o evento `Cancel` chega a quem escuta o atalho).
    pub fn set_enabled(&self, enabled: bool) {
        self.with_machine(|machine| ((), machine.set_enabled(enabled)));
    }

    /// Volta a `idle` sem avisar ninguém (o ditado terminou ou foi recusado).
    pub fn reset(&self) {
        lock(&self.machine).reset();
    }

    /// Começa a capturar a próxima combinação. O resultado chega por `Receiver`; uma captura anterior
    /// ainda pendente termina com `Cancelled`.
    pub fn capture_next(&self) -> oneshot::Receiver<CaptureResult> {
        let (sender, receiver) = oneshot::channel();
        let now = self.now_ms();
        self.with_machine(|machine| {
            // A captura anterior (se houver) recebe o `Cancelled` que a máquina devolve ao começar outra.
            let outputs = machine.begin_capture(now);
            if let Some(previous) = lock(&self.capture).replace(sender) {
                let _ = previous.send(CaptureResult::Cancelled);
            }
            ((), outputs.into_iter().filter(|output| !matches!(output, Output::Capture(_))).collect())
        });
        receiver
    }

    /// Cancela a captura em andamento (clicar de novo no botão, tempo esgotado).
    pub fn cancel_capture(&self) {
        self.with_machine(|machine| ((), machine.cancel_capture()));
    }

    /// Um evento de tecla do hook (ou sintético, nos testes).
    pub fn feed(&self, code: u16, down: bool, mods: Option<Mods>, t_ms: u64) {
        self.with_machine(|machine| ((), machine.on_key(KeyEvent { code, down, mods, t_ms })));
    }

    /// Chamado a cada ~50 ms: encerra a captura que passou de 15 s.
    pub fn tick(&self, now_ms: u64) {
        self.with_machine(|machine| ((), machine.tick(now_ms)));
    }

    /// Retomada do PC, desbloqueio da sessão ou hook reinstalado: keyups podem ter se perdido.
    pub fn resync(&self) {
        self.with_machine(|machine| ((), machine.resync()));
    }

    /// Instala o hook global de teclado e a thread que consome os eventos. Chamar de novo é inofensivo.
    #[cfg(windows)]
    pub fn start(self: &Arc<Self>) -> Result<(), String> {
        use std::{sync::mpsc, time::Duration};

        use super::win::{Hook, HookMsg};

        let mut slot = lock(&self.hook);
        if slot.is_some() {
            return Ok(());
        }
        let (sender, receiver) = mpsc::channel::<HookMsg>();
        let hook = Hook::start(sender)?;
        for warning in &hook.warnings {
            eprintln!("[atalho] {warning}");
        }
        *slot = Some(hook);
        let service = self.clone();
        std::thread::Builder::new()
            .name("hotkeys".into())
            .spawn(move || loop {
                match receiver.recv_timeout(Duration::from_millis(50)) {
                    Ok(HookMsg::Key(event)) => {
                        let t_ms = event.at.saturating_duration_since(service.epoch).as_millis() as u64;
                        service.feed(event.code, event.down, Some(event.mods), t_ms);
                    }
                    Ok(HookMsg::Resync(_)) => service.resync(),
                    Err(mpsc::RecvTimeoutError::Timeout) => service.tick(service.now_ms()),
                    // O hook parou (`stop`): o canal foi derrubado.
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    /// Remove o hook. A thread consumidora termina sozinha quando o canal cai.
    #[cfg(windows)]
    pub fn stop(&self) {
        if let Some(mut hook) = lock(&self.hook).take() {
            hook.stop();
        }
    }
}

/// Resultado da captura no formato do IPC (`hotkey:capture`): `{label, typing}`, `{error: "typing", label}` ou `null`.
pub fn capture_json(result: &CaptureResult) -> Value {
    match result {
        CaptureResult::Cancelled => Value::Null,
        CaptureResult::Typing { label } => serde_json::json!({ "error": "typing", "label": label }),
        CaptureResult::Done { label, typing, .. } => serde_json::json!({ "label": label, "typing": typing }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkeys::keys::{CTRL, ESCAPE, F9, SHIFT, SPACE};
    use serde_json::json;

    fn service() -> (Arc<HotkeyService>, Arc<Mutex<Vec<Event>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        (HotkeyService::new(Arc::new(move |event| sink.lock().unwrap().push(event))), events)
    }

    fn taken(events: &Mutex<Vec<Event>>) -> Vec<Event> {
        std::mem::take(&mut *events.lock().unwrap())
    }

    fn press(service: &HotkeyService, code: u16, t: u64) {
        service.feed(code, true, None, t);
    }

    fn release(service: &HotkeyService, code: u16, t: u64) {
        service.feed(code, false, None, t);
    }

    #[test]
    fn segurar_e_soltar_o_atalho_entrega_start_e_stop() {
        let (service, events) = service();
        press(&service, F9, 0);
        assert_eq!(taken(&events), vec![Event::Start]);
        release(&service, F9, 600);
        assert_eq!(taken(&events), vec![Event::Stop]);
    }

    #[test]
    fn toque_rapido_trava_e_o_proximo_toque_para() {
        let (service, events) = service();
        press(&service, F9, 0);
        release(&service, F9, 100);
        assert_eq!(taken(&events), vec![Event::Start, Event::Lock]);
        press(&service, F9, 900);
        assert_eq!(taken(&events), vec![Event::Stop]);
    }

    #[test]
    fn esc_cancela_a_gravacao() {
        let (service, events) = service();
        press(&service, F9, 0);
        press(&service, ESCAPE, 200);
        assert_eq!(taken(&events), vec![Event::Start, Event::Cancel]);
        // Soltar o atalho depois do cancelamento não gera `stop`.
        release(&service, F9, 400);
        assert_eq!(taken(&events), vec![]);
    }

    #[test]
    fn configurar_le_o_formato_das_configuracoes() {
        let (service, events) = service();
        service.configure(&json!({ "hotkeyKeys": [29, 42, 57], "hotkeyMode": "toggle", "tapToLock": false }));
        assert_eq!(service.label(), "Ctrl+Shift+Space");
        for code in [CTRL, SHIFT, SPACE] {
            press(&service, code, 0);
        }
        // No modo `toggle` o acorde liga; soltar não encerra.
        assert_eq!(taken(&events), vec![Event::Start]);
        release(&service, SPACE, 500);
        assert_eq!(taken(&events), vec![]);
    }

    #[test]
    fn configuracao_invalida_mantem_o_atalho() {
        let (service, _) = service();
        service.configure(&json!({ "hotkeyKeys": [70000], "hotkeyMode": "voz" }));
        assert_eq!(service.label(), "F9");
        service.configure(&json!({ "hotkeyKeys": [], "hotkeyMode": 3 }));
        assert_eq!(service.label(), "F9");
    }

    #[test]
    fn reconfigurar_durante_a_gravacao_cancela() {
        let (service, events) = service();
        press(&service, F9, 0);
        service.configure(&json!({ "hotkeyKeys": [68] }));
        assert_eq!(taken(&events), vec![Event::Start, Event::Cancel]);
    }

    #[tokio::test]
    async fn captura_devolve_a_combinacao() {
        let (service, events) = service();
        let pending = service.capture_next();
        press(&service, CTRL, 0);
        press(&service, SHIFT, 10);
        press(&service, 0x20, 20); // D
        release(&service, 0x20, 100);
        release(&service, SHIFT, 110);
        release(&service, CTRL, 120);
        let result = pending.await.unwrap();
        assert_eq!(capture_json(&result), json!({ "label": "Ctrl+Shift+D", "typing": true }));
        // Capturar não dispara o ditado.
        assert_eq!(taken(&events), vec![]);
    }

    #[tokio::test]
    async fn captura_de_tecla_que_digita_sozinha_e_erro_typing() {
        let (service, _) = service();
        let pending = service.capture_next();
        press(&service, SPACE, 0);
        release(&service, SPACE, 50);
        assert_eq!(capture_json(&pending.await.unwrap()), json!({ "error": "typing", "label": "Space" }));
    }

    #[tokio::test]
    async fn captura_esc_e_timeout_devolvem_null() {
        let (service, _) = service();
        let pending = service.capture_next();
        press(&service, ESCAPE, 0);
        assert_eq!(capture_json(&pending.await.unwrap()), Value::Null);

        // 15 s sem nenhuma tecla: a captura desiste sozinha (o tick roda a cada 50 ms).
        let start = service.now_ms();
        let pending = service.capture_next();
        service.tick(start + 14_000);
        service.tick(start + 15_100);
        assert_eq!(capture_json(&pending.await.unwrap()), Value::Null);
    }

    #[tokio::test]
    async fn nova_captura_cancela_a_pendente_e_cancel_capture_encerra() {
        let (service, _) = service();
        let first = service.capture_next();
        let second = service.capture_next();
        assert_eq!(first.await.unwrap(), CaptureResult::Cancelled);
        service.cancel_capture();
        assert_eq!(second.await.unwrap(), CaptureResult::Cancelled);
    }

    #[test]
    fn resync_cancela_a_gravacao_e_esquece_as_teclas() {
        let (service, events) = service();
        press(&service, F9, 0);
        service.resync();
        assert_eq!(taken(&events), vec![Event::Start, Event::Cancel]);
        // Depois do resync um novo aperto começa de novo (nada ficou "preso").
        press(&service, F9, 100);
        assert_eq!(taken(&events), vec![Event::Start]);
    }

    #[test]
    fn desligar_o_atalho_durante_o_ditado_cancela() {
        let (service, events) = service();
        press(&service, F9, 0);
        release(&service, F9, 100);
        assert_eq!(taken(&events), vec![Event::Start, Event::Lock]);
        service.set_enabled(false);
        assert_eq!(taken(&events), vec![Event::Cancel]);
        // Desligado, apertar não começa nada; religar volta ao normal. Parado, desligar não emite nada.
        press(&service, F9, 900);
        assert_eq!(taken(&events), vec![]);
        release(&service, F9, 1000);
        service.set_enabled(true);
        service.set_enabled(false);
        assert_eq!(taken(&events), vec![]);
    }

    #[test]
    fn tecla_comum_esquecida_ha_mais_de_5s_nao_bloqueia_o_atalho() {
        let (service, events) = service();
        press(&service, 0x1E, 0); // A, cujo keyup se perdeu
        press(&service, F9, 1000);
        assert_eq!(taken(&events), vec![]);
        release(&service, F9, 1100);
        press(&service, F9, 6500);
        assert_eq!(taken(&events), vec![Event::Start]);
    }

    #[test]
    fn reset_volta_a_idle_sem_avisar() {
        let (service, events) = service();
        press(&service, F9, 0);
        service.reset();
        release(&service, F9, 100);
        assert_eq!(taken(&events), vec![Event::Start]);
    }
}
