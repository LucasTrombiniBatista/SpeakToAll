//! Decisao do watchdog do hook (pura, testavel).
//! O Windows remove hooks LL sem avisar (timeout do callback, troca de sessao, hibernacao).
//! A cada ~5 s comparamos o ultimo WM_INPUT de teclado (Raw Input) com o ultimo evento que o hook viu.

/// Hook considerado mudo se houve teclado depois da ultima checagem e o ultimo evento do hook
/// e mais de 1 s mais antigo que o input (margem para a entrega normal do evento).
pub const SILENCE_MS: i32 = 1000;

/// Todos os valores sao `GetTickCount()` (32 bits, com wraparound).
///
/// `input` vem do Raw Input de teclado, entao mouse/toque nao disparam reinstalacao.
pub fn should_reinstall(prev_input: u32, input: u32, last_hook_event: u32) -> bool {
    input != prev_input && (input.wrapping_sub(last_hook_event) as i32) > SILENCE_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sem_input_novo_nao_reinstala() {
        assert!(!should_reinstall(5000, 5000, 100));
    }

    #[test]
    fn input_novo_com_hook_vivo_nao_reinstala() {
        assert!(!should_reinstall(5000, 9000, 8990)); // hook viu o evento ha 10 ms
    }

    #[test]
    fn input_novo_com_hook_mudo_reinstala() {
        assert!(should_reinstall(5000, 9000, 5000));
    }

    #[test]
    fn funciona_com_wraparound_do_tick() {
        assert!(should_reinstall(u32::MAX - 5000, 3000, u32::MAX - 4000)); // input apos virar
        assert!(!should_reinstall(u32::MAX - 5000, 3000, 2990));
    }
}
