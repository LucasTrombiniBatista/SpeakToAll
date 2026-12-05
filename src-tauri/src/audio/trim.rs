//! Corte de silêncio, RMS por bloco e detecção de mic mudo. Porte de `trimSilence` (`audio.js`) e do
//! `isSilent` do `overlay.js`.

/// Mesmos valores do audio.js. Calibrados para o áudio PROCESSADO do Chromium; sem AEC/NS/AGC o mic
/// cru é mais baixo, então o corte de silêncio deve rodar DEPOIS da normalização (ver README).
pub const SILENCE_RMS: f32 = 0.006;
/// Bloco do worklet = 2048 amostras (128 ms a 16 kHz); folga de 2 blocos = ~256 ms.
pub const BLOCK: usize = 2048;
pub const TRIM_PAD: usize = 2;
/// overlay.js: SILENT_RMS / SILENT_CHECK_MS.
pub const SILENT_RMS: f32 = 1e-4;
pub const SILENT_CHECK_MS: u64 = 700;

pub fn rms(block: &[f32]) -> f32 {
    if block.is_empty() {
        return 0.0;
    }
    // Soma em f64, como o `rms` do audio.js (doubles): evita que um bloco no limiar mude de lado.
    (block.iter().map(|x| f64::from(*x) * f64::from(*x)).sum::<f64>() / block.len() as f64).sqrt() as f32
}

/// Igual ao `isSilent` do overlay.js: nenhum BLOCO (2048) com RMS acima de 1e-4.
/// (Antes usava pico por amostra; agora é RMS por bloco, como no overlay.)
pub fn is_all_zero(samples: &[f32]) -> bool {
    !samples.chunks(BLOCK).any(|b| rms(b) > SILENT_RMS)
}

/// Mesmo algoritmo de `trimSilence` (limiar padrão `SILENCE_RMS`).
pub fn trim_silence(samples: &[f32]) -> Vec<f32> {
    trim_silence_with(samples, SILENCE_RMS)
}

pub fn trim_silence_with(samples: &[f32], thr: f32) -> Vec<f32> {
    let chunks: Vec<&[f32]> = samples.chunks(BLOCK).collect();
    let Some(first) = chunks.iter().position(|c| rms(c) > thr) else {
        return Vec::new();
    };
    let mut last = chunks.len() - 1;
    while rms(chunks[last]) <= thr {
        last -= 1;
    }
    let from = first.saturating_sub(TRIM_PAD);
    let to = (last + TRIM_PAD + 1).min(chunks.len());
    chunks[from..to].concat()
}


#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, sr: u32, secs: f32, amp: f32) -> Vec<f32> {
        (0..(sr as f32 * secs) as usize)
            .map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / sr as f32).sin())
            .collect()
    }

    #[test]
    fn rms_of_sine() {
        let s = sine(440.0, 16000, 1.0, 0.5);
        assert!((rms(&s) - 0.5 / 2f32.sqrt()).abs() < 1e-3);
        assert_eq!(rms(&[]), 0.0);
    }

    #[test]
    fn trim_silence_only_silence_is_empty() {
        assert!(trim_silence(&vec![0.0; 40000]).is_empty());
        assert!(trim_silence(&[]).is_empty());
    }

    #[test]
    fn trim_silence_keeps_margin() {
        let mut v = vec![0.0; BLOCK * 10];
        v.extend(sine(440.0, 16000, 1.0, 0.5)[..BLOCK * 3].to_vec());
        v.extend(vec![0.0; BLOCK * 10]);
        let t = trim_silence(&v);
        assert_eq!(t.len(), BLOCK * (3 + 2 * TRIM_PAD));
        assert!(rms(&t[..BLOCK]) <= SILENCE_RMS);
    }

    #[test]
    fn trim_silence_margin_clamped_at_edges() {
        let mut v = sine(440.0, 16000, 1.0, 0.5)[..BLOCK].to_vec();
        v.extend(vec![0.0; BLOCK * 5]);
        assert_eq!(trim_silence(&v).len(), BLOCK * (1 + TRIM_PAD));
    }

    #[test]
    fn zero_detection_matches_overlay_block_rms() {
        assert!(is_all_zero(&vec![0.0; 11200]));
        assert!(is_all_zero(&[]));
        // um clique isolado de pico 0,01 num bloco de 2048 tem RMS ~2e-4 > 1e-4: não é "zero"
        let mut v = vec![0.0; 11200];
        v[5000] = 0.01;
        assert!(!is_all_zero(&v));
        // ruído abaixo de 1e-4 de RMS ainda conta como mudo (o pico por amostra diria o contrário)
        let w = vec![5e-5f32; 11200];
        assert!(is_all_zero(&w));
    }
}
