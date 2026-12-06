//! Maquina de estados do atalho (porta de src/main/hotkeys.js, sem Win32).
//! Tempo vem de fora (`t_ms`), o que deixa tudo deterministico nos testes.
use super::keys::{self, norm, CTRL, ALT, SHIFT, META};
use std::collections::BTreeMap;

pub const TAP_MS: u64 = 350; // soltar antes disso = toque rapido -> locked
pub const RELOCK_GUARD_MS: u64 = 300; // em locked, so aceita novo toque apos isso
pub const MAX_KEYS: usize = 3;
pub const CAPTURE_TIMEOUT_MS: u64 = 15_000;
/// Um keydown de tecla ja "pressionada" sem nenhum evento dela ha mais que isso e um novo
/// aperto (o keyup se perdeu), nao auto-repeat. O maior atraso de repeticao do Windows e 1 s.
pub const STALE_PRESS_MS: u64 = 1500;
/// Tecla comum (que não é do atalho nem modificador) "pressionada" há mais que isso sem nenhum evento,
/// nem de auto-repeat, é um keyup perdido: sem esta poda ela bloquearia o acorde para sempre.
pub const STUCK_KEY_MS: u64 = 5000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode { Hold, Toggle }
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State { Idle, Held, Locked }
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event { Start, Stop, Lock, Cancel }

/// Flags de modificador no momento do evento (ctrl, alt, shift, meta).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Mods { pub ctrl: bool, pub alt: bool, pub shift: bool, pub meta: bool }

#[derive(Clone, Copy, Debug)]
pub struct KeyEvent {
    pub code: u16,
    pub down: bool,
    /// `None` = desconhecido (nao poda teclas "presas").
    pub mods: Option<Mods>,
    pub t_ms: u64,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum CaptureResult {
    /// Esc, nova captura, cancelamento ou tempo esgotado (null no JS).
    Cancelled,
    /// Uma unica tecla que digita texto (`{ error: 'typing' }`).
    Typing { label: String },
    Done { label: String, keys: Vec<u16>, typing: bool },
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Output { Hotkey(Event), Capture(CaptureResult) }

#[derive(Default)]
struct Capture { held: Vec<u16>, best: Vec<u16>, started_ms: u64 }

pub struct Hotkeys {
    pub keys: Vec<u16>,
    pub mode: Mode,
    pub tap_to_lock: bool,
    pub enabled: bool,
    pub state: State,
    /// tecla fisica pressionada -> instante (ms) do ultimo evento dela (filtra auto-repeat).
    pressed: BTreeMap<u16, u64>,
    pressed_at: u64,
    locked_at: u64,
    capture: Option<Capture>,
}

impl Default for Hotkeys {
    fn default() -> Self { Self::new() }
}

impl Hotkeys {
    pub fn new() -> Self {
        Self {
            keys: vec![keys::F9], mode: Mode::Hold, tap_to_lock: true, enabled: true,
            state: State::Idle, pressed: BTreeMap::new(), pressed_at: 0, locked_at: 0, capture: None,
        }
    }

    /// Aplica a configuracao; se havia gravacao em andamento emite `Cancel`.
    pub fn configure(&mut self, keys: Option<&[u16]>, mode: Option<Mode>, tap_to_lock: Option<bool>) -> Vec<Output> {
        if let Some(ks) = keys {
            if !ks.is_empty() {
                let mut v: Vec<u16> = Vec::new();
                for k in ks.iter().map(|k| norm(*k)) {
                    if !v.contains(&k) { v.push(k); }
                }
                v.truncate(MAX_KEYS);
                self.keys = v;
            }
        }
        if let Some(m) = mode { self.mode = m; }
        if let Some(t) = tap_to_lock { self.tap_to_lock = t; }
        self.abort()
    }

    /// Desligar com uma gravação em andamento emite `Cancel` (senão ela ficaria órfã: o ditado nunca saberia).
    pub fn set_enabled(&mut self, on: bool) -> Vec<Output> {
        self.enabled = on;
        if on { vec![] } else { self.abort() }
    }

    pub fn reset(&mut self) {
        self.state = State::Idle;
        self.pressed_at = 0;
        self.locked_at = 0;
    }

    pub fn clear_pressed(&mut self) { self.pressed.clear(); }
    pub fn label(&self) -> String { keys::keys_label(&self.keys) }
    pub fn capturing(&self) -> bool { self.capture.is_some() }

    /// Retomada do PC, desbloqueio de sessao ou hook reinstalado: keyups podem ter se perdido.
    /// Esquece as teclas pressionadas e cancela a gravacao em andamento.
    pub fn resync(&mut self) -> Vec<Output> {
        self.pressed.clear();
        if let Some(c) = self.capture.as_mut() {
            c.held.clear();
        }
        self.abort()
    }

    fn abort(&mut self) -> Vec<Output> {
        if self.state != State::Idle {
            self.reset();
            return vec![Output::Hotkey(Event::Cancel)];
        }
        vec![]
    }

    pub fn on_key(&mut self, e: KeyEvent) -> Vec<Output> {
        if e.down { self.handle_down(e) } else { self.handle_up(e) }
    }

    // keyups perdidos (ex.: Win+L) deixariam teclas "presas"; as flags do evento corrigem.
    fn prune(&mut self, m: Mods) {
        for (code, on) in [(CTRL, m.ctrl), (ALT, m.alt), (SHIFT, m.shift), (META, m.meta)] {
            if !on { self.pressed.remove(&code); }
        }
    }

    fn chord_down(&self) -> bool {
        self.pressed.len() == self.keys.len() && self.keys.iter().all(|k| self.pressed.contains_key(k))
    }

    fn handle_down(&mut self, e: KeyEvent) -> Vec<Output> {
        let k = norm(e.code);
        if self.capture.is_some() { return self.capture_down(k); }
        if let Some(&last) = self.pressed.get(&k) {
            if e.t_ms.saturating_sub(last) <= STALE_PRESS_MS {
                self.pressed.insert(k, e.t_ms);
                return vec![]; // auto-repeat
            }
            self.pressed.remove(&k); // keyup perdido: e um novo aperto
        }
        // As flags vem de GetAsyncKeyState lido dentro do callback do hook: refletem os eventos
        // ANTERIORES (o Windows so atualiza o estado depois que o hook devolve), mas nao a tecla
        // deste evento. Por isso a poda roda antes de inserir `k` e so apaga outras teclas.
        if let Some(m) = e.mods { self.prune(m); }
        let chord = self.keys.clone();
        self.pressed.retain(|key, last| chord.contains(key) || keys::is_modifier(*key) || e.t_ms.saturating_sub(*last) <= STUCK_KEY_MS);
        self.pressed.insert(k, e.t_ms);
        if !self.enabled { return vec![]; }
        if k == keys::ESCAPE {
            if self.state != State::Idle {
                self.reset();
                return vec![Output::Hotkey(Event::Cancel)];
            }
            return vec![];
        }
        if !self.keys.contains(&k) || !self.chord_down() { return vec![]; }

        let now = e.t_ms;
        match (self.state, self.mode) {
            (State::Idle, _) => {
                self.state = State::Held;
                self.pressed_at = now;
                vec![Output::Hotkey(Event::Start)]
            }
            (State::Locked, _) => {
                if now.saturating_sub(self.locked_at) < RELOCK_GUARD_MS { return vec![]; }
                self.reset();
                vec![Output::Hotkey(Event::Stop)]
            }
            (State::Held, Mode::Toggle) => {
                self.reset();
                vec![Output::Hotkey(Event::Stop)]
            }
            _ => vec![],
        }
    }

    fn handle_up(&mut self, e: KeyEvent) -> Vec<Output> {
        let k = norm(e.code);
        self.pressed.remove(&k);
        if self.capture.is_some() { return self.capture_up(k); }
        if !self.keys.contains(&k) { return vec![]; }
        if !self.enabled || self.mode != Mode::Hold || self.state != State::Held { return vec![]; }
        let dur = e.t_ms.saturating_sub(self.pressed_at);
        if self.tap_to_lock && dur < TAP_MS {
            self.state = State::Locked;
            self.locked_at = e.t_ms;
            vec![Output::Hotkey(Event::Lock)]
        } else {
            self.reset();
            vec![Output::Hotkey(Event::Stop)]
        }
    }

    /// Comeca a capturar a proxima combinacao (ate 3 teclas, termina quando todas sao soltas).
    /// Uma captura pendente e encerrada com `Cancelled`.
    pub fn begin_capture(&mut self, now_ms: u64) -> Vec<Output> {
        let mut out = Vec::new();
        if self.capture.is_some() { out.push(Output::Capture(CaptureResult::Cancelled)); }
        self.capture = Some(Capture { started_ms: now_ms, ..Default::default() });
        out
    }

    /// Cancela a captura em andamento (clicar de novo no botao).
    pub fn cancel_capture(&mut self) -> Vec<Output> {
        if self.capture.is_some() { self.finish_capture(CaptureResult::Cancelled) } else { vec![] }
    }

    /// Chamar periodicamente: encerra a captura apos 15 s.
    pub fn tick(&mut self, now_ms: u64) -> Vec<Output> {
        match &self.capture {
            Some(c) if now_ms.saturating_sub(c.started_ms) >= CAPTURE_TIMEOUT_MS => {
                self.finish_capture(CaptureResult::Cancelled)
            }
            _ => vec![],
        }
    }

    fn finish_capture(&mut self, r: CaptureResult) -> Vec<Output> {
        self.capture = None;
        self.pressed.clear();
        let mut out = self.abort();
        out.push(Output::Capture(r));
        out
    }

    fn capture_down(&mut self, k: u16) -> Vec<Output> {
        if k == keys::ESCAPE { return self.finish_capture(CaptureResult::Cancelled); }
        let c = self.capture.as_mut().unwrap();
        if c.held.contains(&k) || c.held.len() >= MAX_KEYS { return vec![]; }
        c.held.push(k);
        if c.held.len() > c.best.len() { c.best = c.held.clone(); }
        vec![]
    }

    fn capture_up(&mut self, k: u16) -> Vec<Output> {
        let c = self.capture.as_mut().unwrap();
        c.held.retain(|x| *x != k);
        if !c.held.is_empty() || c.best.is_empty() { return vec![]; }
        let ks = keys::sort_keys(&c.best);
        let label = keys::keys_label(&ks);
        if ks.len() == 1 && keys::is_typing(ks[0]) {
            return self.finish_capture(CaptureResult::Typing { label });
        }
        let typing = ks.iter().any(|k| keys::is_typing(*k));
        self.finish_capture(CaptureResult::Done { label, keys: ks, typing })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkeys::keys::*;

    const D: u16 = 0x20;
    const A: u16 = 0x1E;

    /// Simula teclado + relogio.
    struct T { h: Hotkeys, t: u64, log: Vec<Event>, caps: Vec<CaptureResult> }

    impl T {
        fn new(keys: &[u16], mode: Mode, tap: bool) -> Self {
            let mut h = Hotkeys::new();
            h.configure(Some(keys), Some(mode), Some(tap));
            T { h, t: 1000, log: vec![], caps: vec![] }
        }
        fn push(&mut self, o: Vec<Output>) {
            for x in o {
                match x { Output::Hotkey(e) => self.log.push(e), Output::Capture(c) => self.caps.push(c) }
            }
        }
        fn ev(&mut self, code: u16, down: bool, mods: Option<Mods>) {
            let o = self.h.on_key(KeyEvent { code, down, mods, t_ms: self.t });
            self.push(o);
        }
        fn down(&mut self, c: u16) { self.ev(c, true, None) }
        fn up(&mut self, c: u16) { self.ev(c, false, None) }
        fn wait(&mut self, ms: u64) { self.t += ms; }
    }

    fn m(ctrl: bool, alt: bool, shift: bool) -> Option<Mods> { Some(Mods { ctrl, alt, shift, meta: false }) }

    // ---- portados de test/hotkeys.test.js ----

    #[test]
    fn reconfigurar_durante_gravacao_travada_emite_cancel() {
        let mut t = T::new(&[F9], Mode::Hold, true);
        t.h.state = State::Locked;
        let o = t.h.configure(None, Some(Mode::Toggle), None);
        assert_eq!(o, vec![Output::Hotkey(Event::Cancel)]);
        assert_eq!(t.h.state, State::Idle);
    }

    #[test]
    fn reconfigurar_parado_nao_emite_nada() {
        let mut t = T::new(&[F9], Mode::Hold, true);
        assert!(t.h.configure(None, Some(Mode::Hold), None).is_empty());
    }

    #[test]
    fn acorde_de_2_teclas_comeca_so_com_as_duas_e_para_ao_soltar_qualquer_uma() {
        let mut t = T::new(&[CTRL, SPACE], Mode::Hold, false);
        t.down(SPACE);
        assert!(t.log.is_empty());
        t.up(SPACE);
        t.ev(CTRL, true, m(true, false, false));
        t.ev(SPACE, true, m(true, false, false));
        assert_eq!(t.log, [Event::Start]);
        t.ev(SPACE, true, m(true, false, false)); // auto-repeat
        t.up(CTRL);
        t.up(SPACE);
        assert_eq!(t.log, [Event::Start, Event::Stop]);
    }

    #[test]
    fn acorde_de_3_teclas_com_ctrl_direito_e_tecla_extra_bloqueando() {
        let mut t = T::new(&[CTRL, SHIFT, D], Mode::Hold, false);
        t.ev(CTRL_R, true, m(true, false, false));
        t.ev(SHIFT, true, m(true, false, true));
        t.ev(D, true, m(true, false, true));
        assert_eq!(t.log, [Event::Start]);
        t.up(D); t.up(SHIFT); t.up(CTRL_R);
        t.ev(ALT, true, m(false, true, false));
        t.ev(CTRL, true, m(true, true, false));
        t.ev(SHIFT, true, m(true, true, true));
        t.ev(D, true, m(true, true, true));
        assert_eq!(t.log, [Event::Start, Event::Stop]); // Alt extra: nao reinicia
    }

    #[test]
    fn modo_alternar_o_acorde_liga_e_desliga() {
        let mut t = T::new(&[CTRL, SPACE], Mode::Toggle, true);
        t.ev(CTRL, true, m(true, false, false));
        t.ev(SPACE, true, m(true, false, false));
        t.ev(SPACE, false, m(true, false, false));
        t.ev(SPACE, true, m(true, false, false));
        assert_eq!(t.log, [Event::Start, Event::Stop]);
    }

    #[test]
    fn modificador_solto_sem_keyup_e_limpo_pelas_flags_do_evento() {
        let mut t = T::new(&[F9], Mode::Hold, false);
        t.ev(CTRL, true, m(true, false, false)); // keyup perdido
        t.ev(F9, true, m(false, false, false));
        assert_eq!(t.log, [Event::Start]);
    }

    #[test]
    fn sem_flags_a_tecla_presa_bloqueia() {
        // contrapartida do teste acima: sem a poda, Ctrl "preso" impede o acorde de F9.
        let mut t = T::new(&[F9], Mode::Hold, false);
        t.down(CTRL);
        t.down(F9);
        assert!(t.log.is_empty());
    }

    #[test]
    fn captura_junta_ate_3_teclas_e_ordena_modificadores_primeiro() {
        let mut t = T::new(&[F9], Mode::Hold, false);
        t.h.begin_capture(t.t);
        t.down(SPACE); t.down(CTRL); t.up(SPACE); t.up(CTRL);
        assert_eq!(t.caps, [CaptureResult::Done { label: "Ctrl+Space".into(), keys: vec![CTRL, SPACE], typing: true }]);
    }

    #[test]
    fn captura_recusa_tecla_que_digita_sozinha_e_aceita_f9_sozinha() {
        let mut t = T::new(&[F9], Mode::Hold, false);
        t.h.begin_capture(t.t);
        t.down(SPACE); t.up(SPACE);
        assert_eq!(t.caps, [CaptureResult::Typing { label: "Space".into() }]);
        t.caps.clear();
        t.h.begin_capture(t.t);
        t.down(F9); t.up(F9);
        assert_eq!(t.caps, [CaptureResult::Done { label: "F9".into(), keys: vec![F9], typing: false }]);
    }

    #[test]
    fn nova_captura_ou_cancelamento_encerram_a_pendente_com_cancelled() {
        let mut t = T::new(&[F9], Mode::Hold, false);
        t.h.begin_capture(t.t);
        let o = t.h.begin_capture(t.t); // clicou de novo sem apertar nada
        t.push(o);
        assert_eq!(t.caps, [CaptureResult::Cancelled]);
        let o = t.h.cancel_capture();
        t.push(o);
        assert_eq!(t.caps, [CaptureResult::Cancelled, CaptureResult::Cancelled]);
        assert!(!t.h.capturing());
        t.h.begin_capture(t.t);
        t.down(CTRL); t.down(D); t.up(D); t.up(CTRL);
        assert_eq!(t.caps[2], CaptureResult::Done { label: "Ctrl+D".into(), keys: vec![CTRL, D], typing: true });
    }

    // ---- logica do acorde e demais comportamentos ----

    #[test]
    fn hold_simples_com_f9() {
        let mut t = T::new(&[F9], Mode::Hold, false);
        t.down(F9); t.wait(500); t.up(F9);
        assert_eq!(t.log, [Event::Start, Event::Stop]);
    }

    #[test]
    fn tecla_extra_impede_o_acorde() {
        let mut t = T::new(&[CTRL, SPACE], Mode::Hold, false);
        t.down(A); t.down(CTRL); t.down(SPACE);
        assert!(t.log.is_empty());
    }

    #[test]
    fn soltar_qualquer_tecla_do_acorde_encerra() {
        let mut t = T::new(&[CTRL, SHIFT, SPACE], Mode::Hold, false);
        t.down(CTRL); t.down(SHIFT); t.down(SPACE);
        t.wait(400);
        t.up(CTRL); // solta a primeira
        assert_eq!(t.log, [Event::Start, Event::Stop]);
        t.up(SHIFT); t.up(SPACE);
        assert_eq!(t.log.len(), 2);
    }

    #[test]
    fn lados_esquerdo_e_direito_sao_equivalentes() {
        {
            let (c, s, a, w) = (CTRL_R, SHIFT_R, ALT_R, META_R);
            let mut t = T::new(&[CTRL, SHIFT, ALT], Mode::Hold, false);
            t.down(c); t.down(s); t.down(a);
            assert_eq!(t.log, [Event::Start]);
            t.up(c);
            assert_eq!(t.log, [Event::Start, Event::Stop]);
            let mut t = T::new(&[META, F9], Mode::Hold, false);
            t.down(w); t.down(F9);
            assert_eq!(t.log, [Event::Start]);
        }
    }

    #[test]
    fn configurar_normaliza_lados_remove_duplicatas_e_limita_a_3() {
        let mut h = Hotkeys::new();
        h.configure(Some(&[CTRL_R, CTRL, SHIFT_R, SPACE, F9]), None, None);
        assert_eq!(h.keys, vec![CTRL, SHIFT, SPACE]);
    }

    #[test]
    fn toque_rapido_trava_e_novo_acorde_para() {
        let mut t = T::new(&[F9], Mode::Hold, true);
        t.down(F9); t.wait(100); t.up(F9);
        assert_eq!(t.log, [Event::Start, Event::Lock]);
        assert_eq!(t.h.state, State::Locked);
        t.wait(400);
        t.down(F9);
        assert_eq!(t.log, [Event::Start, Event::Lock, Event::Stop]);
        t.up(F9);
        assert_eq!(t.h.state, State::Idle);
    }

    #[test]
    fn toque_longo_nao_trava() {
        let mut t = T::new(&[F9], Mode::Hold, true);
        t.down(F9); t.wait(TAP_MS); t.up(F9);
        assert_eq!(t.log, [Event::Start, Event::Stop]);
    }

    #[test]
    fn guarda_de_300ms_ignora_novo_toque_logo_apos_travar() {
        let mut t = T::new(&[F9], Mode::Hold, true);
        t.down(F9); t.wait(50); t.up(F9);
        t.wait(100); // < 300 ms depois do lock
        t.down(F9);
        assert_eq!(t.log, [Event::Start, Event::Lock]);
        t.up(F9);
        t.wait(300);
        t.down(F9);
        assert_eq!(t.log, [Event::Start, Event::Lock, Event::Stop]);
    }

    #[test]
    fn esc_cancela_held_e_locked() {
        let mut t = T::new(&[F9], Mode::Hold, true);
        t.down(F9); t.wait(500);
        t.down(ESCAPE);
        assert_eq!(t.log, [Event::Start, Event::Cancel]);
        t.up(ESCAPE); t.up(F9);
        assert_eq!(t.log.len(), 2); // soltar depois do cancel nao emite stop

        let mut t = T::new(&[F9], Mode::Hold, true);
        t.down(F9); t.wait(50); t.up(F9);
        t.down(ESCAPE);
        assert_eq!(t.log, [Event::Start, Event::Lock, Event::Cancel]);
        assert_eq!(t.h.state, State::Idle);
    }

    #[test]
    fn esc_parado_nao_emite() {
        let mut t = T::new(&[F9], Mode::Hold, true);
        t.down(ESCAPE); t.up(ESCAPE);
        assert!(t.log.is_empty());
    }

    #[test]
    fn desabilitado_ignora_tudo() {
        let mut t = T::new(&[F9], Mode::Hold, false);
        let _ = t.h.set_enabled(false);
        t.down(F9); t.up(F9);
        assert!(t.log.is_empty());
    }

    #[test]
    fn captura_esc_devolve_cancelled_e_nao_dispara_atalho() {
        let mut t = T::new(&[F9], Mode::Hold, false);
        t.h.begin_capture(t.t);
        t.down(CTRL); t.down(ESCAPE);
        assert_eq!(t.caps, [CaptureResult::Cancelled]);
        t.up(ESCAPE); t.up(CTRL);
        assert!(t.log.is_empty());
        assert!(!t.h.capturing());
    }

    #[test]
    fn captura_limita_a_3_teclas() {
        let mut t = T::new(&[F9], Mode::Hold, false);
        t.h.begin_capture(t.t);
        t.down(CTRL); t.down(SHIFT); t.down(ALT); t.down(D);
        t.up(D); t.up(ALT); t.up(SHIFT); t.up(CTRL);
        assert_eq!(t.caps, [CaptureResult::Done { label: "Ctrl+Alt+Shift".into(), keys: vec![CTRL, ALT, SHIFT], typing: false }]);
    }

    #[test]
    fn captura_so_termina_quando_todas_sao_soltas() {
        let mut t = T::new(&[F9], Mode::Hold, false);
        t.h.begin_capture(t.t);
        t.down(CTRL); t.down(F9); t.up(F9);
        assert!(t.caps.is_empty());
        t.up(CTRL);
        assert_eq!(t.caps.len(), 1);
    }

    #[test]
    fn captura_expira_em_15s() {
        let mut t = T::new(&[F9], Mode::Hold, false);
        t.h.begin_capture(t.t);
        let o = t.h.tick(t.t + CAPTURE_TIMEOUT_MS - 1);
        assert!(o.is_empty());
        let o = t.h.tick(t.t + CAPTURE_TIMEOUT_MS);
        assert_eq!(o, vec![Output::Capture(CaptureResult::Cancelled)]);
        assert!(!t.h.capturing());
    }

    #[test]
    fn captura_cancela_gravacao_em_andamento() {
        let mut t = T::new(&[F9], Mode::Hold, false);
        t.down(F9);
        t.h.begin_capture(t.t);
        let o = t.h.cancel_capture();
        t.push(o);
        assert_eq!(t.log, [Event::Start, Event::Cancel]);
    }

    #[test]
    fn flags_atrasadas_nao_removem_o_proprio_modificador() {
        // Premissa do GetAsyncKeyState no callback: o estado assincrono ainda nao inclui a tecla
        // do evento em curso. Um keydown de Ctrl com a flag ctrl=false (atrasada) nao pode
        // derrubar o proprio Ctrl; e o Space seguinte ja ve Ctrl=true.
        let mut t = T::new(&[CTRL, SPACE], Mode::Hold, false);
        t.ev(CTRL, true, m(false, false, false));
        t.ev(SPACE, true, m(true, false, false));
        assert_eq!(t.log, [Event::Start]);
    }

    #[test]
    fn keydown_repetido_logo_e_auto_repeat_mas_apos_1500ms_e_novo_aperto() {
        let mut t = T::new(&[F9], Mode::Toggle, false);
        t.down(F9); // start
        t.wait(600); t.down(F9); // repeat inicial lento: ignorado
        t.wait(30); t.down(F9);
        assert_eq!(t.log, [Event::Start]);
        // keyup perdido (ex.: Win+L); 5 s depois um novo aperto desliga
        t.wait(5000); t.down(F9);
        assert_eq!(t.log, [Event::Start, Event::Stop]);
    }

    #[test]
    fn resync_limpa_teclas_presas_e_cancela_gravacao() {
        let mut t = T::new(&[CTRL, SPACE], Mode::Hold, false);
        t.down(A); // keyup perdido: tecla "presa" bloqueia o acorde
        t.down(CTRL); t.down(SPACE);
        assert!(t.log.is_empty());
        let o = t.h.resync();
        assert!(o.is_empty()); // parado: nada a cancelar
        t.up(CTRL); t.up(SPACE);
        t.down(CTRL); t.down(SPACE);
        assert_eq!(t.log, [Event::Start]);
        let o = t.h.resync(); // retomada do PC durante a gravacao
        assert_eq!(o, vec![Output::Hotkey(Event::Cancel)]);
        assert_eq!(t.h.state, State::Idle);
    }

    #[test]
    fn rotulo_do_atalho_configurado() {
        let t = T::new(&[CTRL, SHIFT, SPACE], Mode::Hold, false);
        assert_eq!(t.h.label(), "Ctrl+Shift+Space");
    }
}
