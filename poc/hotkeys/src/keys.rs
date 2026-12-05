//! Codigos de tecla no formato do uiohook (usados em `hotkeyKeys` nas configuracoes)
//! e conversao a partir dos codigos do Windows (VK + scan code + flag "extended").

/// Nome do UiohookKey -> codigo. Espelha uiohook-napi/dist/index.js.
pub const NAMES: &[(&str, u16)] = &[
    ("Backspace", 0x000E), ("Tab", 0x000F), ("Enter", 0x001C), ("CapsLock", 0x003A),
    ("Escape", 0x0001), ("Space", 0x0039), ("PageUp", 0x0E49), ("PageDown", 0x0E51),
    ("End", 0x0E4F), ("Home", 0x0E47), ("ArrowLeft", 0xE04B), ("ArrowUp", 0xE048),
    ("ArrowRight", 0xE04D), ("ArrowDown", 0xE050), ("Insert", 0x0E52), ("Delete", 0x0E53),
    ("0", 0x000B), ("1", 0x0002), ("2", 0x0003), ("3", 0x0004), ("4", 0x0005),
    ("5", 0x0006), ("6", 0x0007), ("7", 0x0008), ("8", 0x0009), ("9", 0x000A),
    ("A", 0x001E), ("B", 0x0030), ("C", 0x002E), ("D", 0x0020), ("E", 0x0012),
    ("F", 0x0021), ("G", 0x0022), ("H", 0x0023), ("I", 0x0017), ("J", 0x0024),
    ("K", 0x0025), ("L", 0x0026), ("M", 0x0032), ("N", 0x0031), ("O", 0x0018),
    ("P", 0x0019), ("Q", 0x0010), ("R", 0x0013), ("S", 0x001F), ("T", 0x0014),
    ("U", 0x0016), ("V", 0x002F), ("W", 0x0011), ("X", 0x002D), ("Y", 0x0015),
    ("Z", 0x002C),
    ("Numpad0", 0x0052), ("Numpad1", 0x004F), ("Numpad2", 0x0050), ("Numpad3", 0x0051),
    ("Numpad4", 0x004B), ("Numpad5", 0x004C), ("Numpad6", 0x004D), ("Numpad7", 0x0047),
    ("Numpad8", 0x0048), ("Numpad9", 0x0049), ("NumpadMultiply", 0x0037),
    ("NumpadAdd", 0x004E), ("NumpadSubtract", 0x004A), ("NumpadDecimal", 0x0053),
    ("NumpadDivide", 0x0E35), ("NumpadEnter", 0x0E1C), ("NumpadEnd", 0xEE4F),
    ("NumpadArrowDown", 0xEE50), ("NumpadPageDown", 0xEE51), ("NumpadArrowLeft", 0xEE4B),
    ("NumpadArrowRight", 0xEE4D), ("NumpadHome", 0xEE47), ("NumpadArrowUp", 0xEE48),
    ("NumpadPageUp", 0xEE49), ("NumpadInsert", 0xEE52), ("NumpadDelete", 0xEE53),
    ("F1", 0x003B), ("F2", 0x003C), ("F3", 0x003D), ("F4", 0x003E), ("F5", 0x003F),
    ("F6", 0x0040), ("F7", 0x0041), ("F8", 0x0042), ("F9", 0x0043), ("F10", 0x0044),
    ("F11", 0x0057), ("F12", 0x0058), ("F13", 0x005B), ("F14", 0x005C), ("F15", 0x005D),
    ("F16", 0x0063), ("F17", 0x0064), ("F18", 0x0065), ("F19", 0x0066), ("F20", 0x0067),
    ("F21", 0x0068), ("F22", 0x0069), ("F23", 0x006A), ("F24", 0x006B),
    ("Semicolon", 0x0027), ("Equal", 0x000D), ("Comma", 0x0033), ("Minus", 0x000C),
    ("Period", 0x0034), ("Slash", 0x0035), ("Backquote", 0x0029), ("BracketLeft", 0x001A),
    ("Backslash", 0x002B), ("BracketRight", 0x001B), ("Quote", 0x0028),
    ("Ctrl", CTRL), ("CtrlRight", CTRL_R), ("Alt", ALT), ("AltRight", ALT_R),
    ("Shift", SHIFT), ("ShiftRight", SHIFT_R), ("Meta", META), ("MetaRight", META_R),
    ("NumLock", 0x0045), ("ScrollLock", 0x0046), ("PrintScreen", 0x0E37),
];

/// `dwExtraInfo` das teclas que o PROPRIO app injeta (ex.: Ctrl+V do colar). O hook as ignora;
/// quem injeta deve usar esta constante. Injecao de terceiros (AutoHotkey etc.) continua passando.
pub const APP_INJECT_TAG: usize = 0x5354_4131;
/// `dwExtraInfo` usado so pelo `--selftest` (precisa chegar ao consumidor).
pub const SELFTEST_TAG: usize = 0x5354_4B31;

/// O hook descarta o evento se ele foi injetado pelo proprio app.
pub fn is_own_injection(extra: usize) -> bool {
    extra == APP_INJECT_TAG
}

pub const ESCAPE: u16 = 0x0001;
pub const SPACE: u16 = 0x0039;
pub const F9: u16 = 0x0043;
pub const CTRL: u16 = 0x001D;
pub const CTRL_R: u16 = 0x0E1D;
pub const ALT: u16 = 0x0038;
pub const ALT_R: u16 = 0x0E38;
pub const SHIFT: u16 = 0x002A;
pub const SHIFT_R: u16 = 0x0036;
pub const META: u16 = 0x0E5B;
pub const META_R: u16 = 0x0E5C;

/// Ordem dos modificadores no rotulo.
pub const MOD_ORDER: [u16; 4] = [CTRL, ALT, SHIFT, META];

fn pretty(name: &str) -> Option<&'static str> {
    Some(match name {
        "CtrlRight" => "Ctrl Direito", "AltRight" => "AltGr", "ShiftRight" => "Shift Direito",
        "Meta" => "Win", "MetaRight" => "Win Direito", "Escape" => "Esc",
        "ArrowLeft" => "\u{2190}", "ArrowUp" => "\u{2191}", "ArrowRight" => "\u{2192}",
        "ArrowDown" => "\u{2193}", "Backquote" => "`", "Semicolon" => ";", "Equal" => "=",
        "Comma" => ",", "Minus" => "-", "Period" => ".", "Slash" => "/", "BracketLeft" => "[",
        "Backslash" => "\\", "BracketRight" => "]", "Quote" => "'",
        _ => return None,
    })
}

/// Rotulo de uma tecla (igual a `keycodeToLabel` do hotkeys.js).
pub fn label(code: u16) -> String {
    for (name, c) in NAMES {
        if *c == code {
            return pretty(name).map(String::from).unwrap_or_else(|| (*name).to_string());
        }
    }
    format!("Key{code}")
}

/// Lado direito conta como o esquerdo.
pub fn norm(code: u16) -> u16 {
    match code {
        CTRL_R => CTRL,
        ALT_R => ALT,
        SHIFT_R => SHIFT,
        META_R => META,
        c => c,
    }
}

pub fn is_modifier(code: u16) -> bool {
    MOD_ORDER.contains(&norm(code))
}

/// Teclas que tambem digitam algo no app em foco (o hook e passivo).
pub fn is_typing(code: u16) -> bool {
    code == SPACE || label(code).chars().count() == 1
}

/// Modificadores primeiro (Ctrl, Alt, Shift, Win), depois as demais na ordem recebida.
pub fn sort_keys(keys: &[u16]) -> Vec<u16> {
    let mut out: Vec<u16> = MOD_ORDER
        .iter()
        .copied()
        .filter(|m| keys.iter().any(|k| norm(*k) == *m))
        .collect();
    out.extend(keys.iter().copied().filter(|k| !MOD_ORDER.contains(&norm(*k))));
    out
}

pub fn keys_label(keys: &[u16]) -> String {
    if keys.len() == 1 {
        return label(keys[0]);
    }
    sort_keys(keys).iter().map(|k| label(norm(*k))).collect::<Vec<_>>().join("+")
}

/// Formato antigo: uma tecla + flags de modificador (ctrl, alt, shift, meta).
pub fn keys_from_legacy(keycode: u16, mods: [bool; 4]) -> Vec<u16> {
    let own = match keycode {
        CTRL | CTRL_R => Some(0),
        ALT | ALT_R => Some(1),
        SHIFT | SHIFT_R => Some(2),
        META | META_R => Some(3),
        _ => None,
    };
    let mut keys = Vec::new();
    for (i, code) in [CTRL, ALT, SHIFT, META].into_iter().enumerate() {
        if mods[i] && own != Some(i) {
            keys.push(code);
        }
    }
    keys.push(keycode);
    keys
}

/// Le o que vem das configuracoes: `hotkeyKeys` (lista de inteiros) ou, no formato antigo,
/// `hotkeyKeycode` + flags de modificador. Cada codigo precisa caber em u16 (o JS aceita qualquer
/// inteiro). Como no JS, valor invalido nao e erro: lista invalida cai para o formato antigo e,
/// sem nenhum valido, devolve `None` e o atalho atual e mantido (F9 no estado inicial); tudo com log.
/// Prioridade igual a `configure` do hotkeys.js: lista valida e nao vazia > formato antigo.
pub fn keys_from_config(keys: Option<&[i64]>, legacy_keycode: Option<i64>, legacy_mods: [bool; 4]) -> Option<Vec<u16>> {
    fn dedup_norm(it: impl IntoIterator<Item = u16>) -> Vec<u16> {
        let mut out: Vec<u16> = Vec::new();
        for k in it.into_iter().map(norm) {
            if !out.contains(&k) {
                out.push(k);
            }
        }
        out
    }
    if let Some(list) = keys.filter(|l| !l.is_empty()) {
        match list.iter().map(|v| u16::try_from(*v)).collect::<Result<Vec<u16>, _>>() {
            Ok(codes) => {
                let mut out = dedup_norm(codes);
                out.truncate(3);
                return Some(out);
            }
            Err(_) => log::warn!("hotkeyKeys invalido {list:?} (cada codigo deve caber em u16); tentando o formato antigo"),
        }
    }
    if let Some(kc) = legacy_keycode {
        match u16::try_from(kc) {
            Ok(k) => return Some(dedup_norm(keys_from_legacy(k, legacy_mods))),
            Err(_) => log::warn!("hotkeyKeycode invalido ({kc}); mantendo o atalho atual"),
        }
    }
    None
}

/// Nome digitado na CLI ("Ctrl", "space", "f9", "67") -> codigo uiohook.
pub fn parse_key(s: &str) -> Option<u16> {
    let t = s.trim();
    if let Ok(n) = t.parse::<u16>() {
        return Some(n);
    }
    let l = t.to_lowercase();
    let alias = match l.as_str() {
        "control" => "Ctrl",
        "win" | "windows" | "super" | "cmd" => "Meta",
        "esc" => "Escape",
        "return" => "Enter",
        "del" => "Delete",
        "ins" => "Insert",
        "pgup" => "PageUp",
        "pgdn" => "PageDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        _ => "",
    };
    let want = if alias.is_empty() { l.clone() } else { alias.to_lowercase() };
    NAMES.iter().find(|(n, _)| n.to_lowercase() == want).map(|(_, c)| *c)
}

pub fn parse_chord(s: &str) -> Result<Vec<u16>, String> {
    let mut keys = Vec::new();
    for part in s.split('+') {
        let k = parse_key(part).ok_or_else(|| format!("tecla desconhecida: '{part}'"))?;
        let k = norm(k);
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    if keys.is_empty() || keys.len() > 3 {
        return Err("o atalho precisa ter de 1 a 3 teclas".into());
    }
    Ok(keys)
}

/// Converte um evento do hook do Windows (`KBDLLHOOKSTRUCT`) em codigo uiohook.
/// O uiohook e baseado em scan code (posicional), entao a regra geral e: scan code,
/// com prefixo 0x0E00 quando a tecla e "extended" (0xE000 nas setas). Excecoes por VK:
/// modificadores esquerdo/direito, Win, F13-F24 (scan codes diferem) e teclas especiais.
pub fn from_windows(vk: u32, scan: u32, extended: bool) -> Option<u16> {
    const F13_24: [u16; 12] = [0x5B, 0x5C, 0x5D, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x6B];
    // Shift "falso" (scan 0x2A ou 0x36 + extended) que o Windows injeta ao redor de
    // setas/Home/End com NumLock ligado. (Premissa: o Shift real nao vem com a flag extended.)
    if (vk == 0xA0 || vk == 0xA1) && extended && (scan == 0x2A || scan == 0x36) {
        return None;
    }
    // AltGr: o Windows manda um Ctrl esquerdo "falso" (scan 0x21D, bit 0x200) antes do Alt direito.
    // Descartando-o, AltGr vira so ALT_R (igual ao uiohook em teclado fisico com Alt direito).
    if vk == 0xA2 && scan & 0x200 != 0 {
        return None;
    }
    match vk {
        0xA0 => return Some(SHIFT),
        0xA1 => return Some(SHIFT_R),
        0xA2 => return Some(CTRL),
        0xA3 => return Some(CTRL_R),
        0xA4 => return Some(ALT),
        0xA5 => return Some(ALT_R),
        0x5B => return Some(META),
        0x5C => return Some(META_R),
        0x7C..=0x87 => return Some(F13_24[(vk - 0x7C) as usize]),
        0x13 => return None, // Pause: o uiohook nao tem codigo; sem isso cairia no 0x45 do NumLock
        0x2C => return Some(0x0E37), // PrintScreen
        0x90 => return Some(0x0045), // NumLock
        0x91 => return Some(0x0046), // ScrollLock
        0x6F => return Some(0x0E35), // Numpad /
        0x0D if extended => return Some(0x0E1C), // Numpad Enter
        _ => {}
    }
    if scan == 0 || scan > 0xFF {
        return None;
    }
    let s = scan as u16;
    Some(if !extended {
        s
    } else if matches!(s, 0x4B | 0x48 | 0x4D | 0x50) {
        0xE000 | s
    } else {
        0x0E00 | s
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nomes_sem_codigos_duplicados() {
        for (i, (_, a)) in NAMES.iter().enumerate() {
            for (_, b) in &NAMES[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn rotulos() {
        assert_eq!(label(0x43), "F9");
        assert_eq!(label(SPACE), "Space");
        assert_eq!(label(ESCAPE), "Esc");
        assert_eq!(label(META), "Win");
        assert_eq!(label(CTRL_R), "Ctrl Direito");
        assert_eq!(label(0x27), ";");
        assert_eq!(label(0xFFFF), "Key65535");
    }

    #[test]
    fn rotulo_do_combo() {
        assert_eq!(keys_label(&keys_from_legacy(67, [true, false, true, false])), "Ctrl+Shift+F9");
        assert_eq!(keys_label(&[SPACE, CTRL, SHIFT]), "Ctrl+Shift+Space");
        assert_eq!(keys_label(&[CTRL_R, SPACE]), "Ctrl+Space");
        assert_eq!(keys_label(&[CTRL_R]), "Ctrl Direito");
    }

    #[test]
    fn formato_antigo() {
        assert_eq!(keys_from_legacy(F9, [true, false, true, false]), vec![CTRL, SHIFT, F9]);
        assert_eq!(keys_from_legacy(CTRL, [true, false, false, false]), vec![CTRL]);
    }

    #[test]
    fn digitaveis() {
        assert!(is_typing(SPACE));
        assert!(is_typing(0x1E)); // A
        assert!(is_typing(0x0B)); // 0
        assert!(!is_typing(F9));
        assert!(!is_typing(CTRL));
        assert!(!is_typing(0x0E)); // Backspace
    }

    #[test]
    fn parse() {
        assert_eq!(parse_chord("Ctrl+Shift+Space").unwrap(), vec![CTRL, SHIFT, SPACE]);
        assert_eq!(parse_chord("win+f9").unwrap(), vec![META, F9]);
        assert_eq!(parse_chord("67").unwrap(), vec![67]);
        assert!(parse_chord("a+b+c+d").is_err());
        assert!(parse_chord("Foo").is_err());
    }

    // Mapeamento Windows -> uiohook para teclas comuns (valores conferidos na tabela do uiohook).
    #[test]
    fn mapeamento_teclas_comuns() {
        // (vk, scan, extended, esperado)
        let casos: &[(u32, u32, bool, u16)] = &[
            (0x78, 0x43, false, 67),      // F9 (o padrao das configuracoes)
            (0x20, 0x39, false, SPACE),   // Space
            (0x1B, 0x01, false, ESCAPE),  // Esc
            (0x41, 0x1E, false, 0x1E),    // A
            (0x5A, 0x2C, false, 0x2C),    // Z
            (0x31, 0x02, false, 0x02),    // 1
            (0x30, 0x0B, false, 0x0B),    // 0
            (0xA2, 0x1D, false, CTRL),    // Ctrl esquerdo
            (0xA3, 0x1D, true, CTRL_R),   // Ctrl direito
            (0xA0, 0x2A, false, SHIFT),
            (0xA1, 0x36, false, SHIFT_R),
            (0xA4, 0x38, false, ALT),
            (0xA5, 0x38, true, ALT_R),    // AltGr
            (0x5B, 0x5B, true, META),     // Win esquerda
            (0x5C, 0x5C, true, META_R),
            (0x25, 0x4B, true, 0xE04B),   // seta esquerda
            (0x28, 0x50, true, 0xE050),   // seta baixo
            (0x24, 0x47, true, 0x0E47),   // Home
            (0x2E, 0x53, true, 0x0E53),   // Delete
            (0x0D, 0x1C, false, 0x1C),    // Enter
            (0x0D, 0x1C, true, 0x0E1C),   // Enter do numpad
            (0x7C, 0x64, false, 0x5B),    // F13: scan do Windows != codigo uiohook
            (0x87, 0x76, false, 0x6B),    // F24
            (0x7A, 0x57, false, 0x57),    // F11
            (0x08, 0x0E, false, 0x0E),    // Backspace
            (0x09, 0x0F, false, 0x0F),    // Tab
            (0xBA, 0x27, false, 0x27),    // ;
            (0x60, 0x52, false, 0x52),    // Numpad0
            (0x2C, 0x37, true, 0x0E37),   // PrintScreen
        ];
        for (vk, scan, ext, want) in casos {
            assert_eq!(from_windows(*vk, *scan, *ext), Some(*want), "vk={vk:#x} scan={scan:#x} ext={ext}");
        }
    }

    #[test]
    fn shift_falso_e_ignorado() {
        assert_eq!(from_windows(0xA0, 0x2A, true), None);
        assert_eq!(from_windows(0xA1, 0x36, true), None); // Shift direito "falso"
        assert_eq!(from_windows(0xA1, 0x36, false), Some(SHIFT_R)); // o real continua
    }

    #[test]
    fn altgr_vira_so_alt_direito() {
        // Sequencia do Windows ao apertar AltGr: LCtrl falso (scan 0x21D) e depois RAlt (0x38, ext).
        assert_eq!(from_windows(0xA2, 0x21D, false), None);
        assert_eq!(from_windows(0xA5, 0x38, true), Some(ALT_R));
        // O Ctrl esquerdo de verdade (scan 0x1D) nao e afetado.
        assert_eq!(from_windows(0xA2, 0x1D, false), Some(CTRL));
        // AltGr + um atalho "Alt": norm() leva ALT_R a ALT.
        assert_eq!(norm(from_windows(0xA5, 0x38, true).unwrap()), ALT);
    }

    #[test]
    fn pause_nao_vira_numlock() {
        assert_eq!(from_windows(0x13, 0x45, false), None);
        assert_eq!(from_windows(0x90, 0x45, true), Some(0x45)); // NumLock de verdade
    }

    #[test]
    fn tags_de_injecao() {
        assert!(is_own_injection(APP_INJECT_TAG));
        assert!(!is_own_injection(0)); // teclado fisico
        assert!(!is_own_injection(SELFTEST_TAG));
        assert!(!is_own_injection(0xDEAD)); // terceiros continuam passando
    }

    #[test]
    fn config_hotkey_keys_valida_u16() {
        let nm = [false; 4];
        assert_eq!(keys_from_config(Some(&[29, 57]), None, nm), Some(vec![CTRL, SPACE]));
        assert_eq!(keys_from_config(Some(&[3613, 57]), None, nm), Some(vec![CTRL, SPACE])); // Ctrl direito normalizado
        assert_eq!(keys_from_config(Some(&[29, 29, 42, 57, 67]), None, nm), Some(vec![CTRL, SHIFT, SPACE]));
        assert_eq!(keys_from_config(Some(&[]), None, nm), None);
        assert_eq!(keys_from_config(None, None, nm), None);
    }

    #[test]
    fn config_invalida_cai_no_formato_antigo_ou_mantem_o_atual() {
        let nm = [false; 4];
        // lista invalida (nao cabe em u16) sem formato antigo: mantem o atual (None)
        assert_eq!(keys_from_config(Some(&[70000]), None, nm), None);
        assert_eq!(keys_from_config(Some(&[-1]), None, nm), None);
        assert_eq!(keys_from_config(Some(&[29, 70000]), None, nm), None);
        // lista invalida mas com formato antigo valido: usa o antigo
        assert_eq!(keys_from_config(Some(&[70000]), Some(67), [true, false, false, false]), Some(vec![CTRL, F9]));
        // formato antigo invalido: mantem o atual
        assert_eq!(keys_from_config(None, Some(-5), nm), None);
    }

    #[test]
    fn config_formato_antigo_migra_para_lista() {
        // { hotkeyKeycode: 67, ctrl: true, shift: true } -> [Ctrl, Shift, F9]
        assert_eq!(keys_from_config(None, Some(67), [true, false, true, false]), Some(vec![CTRL, SHIFT, F9]));
        // a lista valida tem prioridade sobre o formato antigo
        assert_eq!(keys_from_config(Some(&[F9 as i64]), Some(1), [true, false, false, false]), Some(vec![F9]));
    }

    // Toda tecla da tabela do uiohook (exceto F13-F24, que dependem do VK, e o bloco
    // numerico sem NumLock 0xEExx) deve ser recuperavel a partir de (scan, extended).
    #[test]
    fn ida_e_volta_pela_tabela_do_uiohook() {
        for (name, code) in NAMES {
            let hi = code >> 8;
            let f13_24 = name.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| n >= 13);
            if hi == 0xEE || f13_24 {
                continue;
            }
            let (scan, ext) = match hi {
                0x00 => (*code as u32, false),
                0x0E | 0xE0 => ((*code & 0xFF) as u32, true),
                _ => panic!("prefixo inesperado em {name}"),
            };
            assert_eq!(from_windows(0, scan, ext), Some(*code), "{name}");
        }
    }
}
