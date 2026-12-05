//! WAV PCM16: conversão igual ao `encodeWav` de `audio.js`, gravação incremental e codificação em memória.

use anyhow::Result;
use std::{io::BufWriter, path::Path};

use super::dsp::SAMPLE_RATE;

pub fn to_i16(s: f32) -> i16 {
    // Igual ao encodeWav do JS: negativo * 0x8000, positivo * 0x7fff. A conta é em f64, como no JS:
    // em f32 o produto poderia arredondar para o inteiro de cima e diferir em 1 LSB.
    let s = f64::from(s.clamp(-1.0, 1.0));
    (if s < 0.0 { s * 32768.0 } else { s * 32767.0 }) as i16
}

/// Gravador WAV PCM16 incremental (nada fica na RAM).
pub struct WavSink {
    w: hound::WavWriter<BufWriter<std::fs::File>>,
    pub samples: u64,
}

impl WavSink {
    pub fn create(path: impl AsRef<Path>, channels: u16, rate: u32) -> Result<Self> {
        let spec = hound::WavSpec { channels, sample_rate: rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        Ok(Self { w: hound::WavWriter::create(path, spec)?, samples: 0 })
    }
    pub fn write(&mut self, samples: &[f32]) -> Result<()> {
        for &s in samples {
            self.w.write_sample(to_i16(s))?;
        }
        self.samples += samples.len() as u64;
        Ok(())
    }
    pub fn finalize(self) -> Result<u64> {
        self.w.finalize()?;
        Ok(self.samples)
    }
}

/// Sempre escreve o arquivo, mesmo vazio.
pub fn write_wav_file(path: impl AsRef<Path>, samples: &[f32]) -> Result<()> {
    let mut s = WavSink::create(path, 1, SAMPLE_RATE)?;
    s.write(samples)?;
    s.finalize()?;
    Ok(())
}

pub fn read_f32_chunk(it: &mut impl Iterator<Item = hound::Result<i16>>, n: usize, buf: &mut Vec<f32>) -> Result<()> {
    buf.clear();
    for s in it.by_ref().take(n) {
        buf.push(s? as f32 / 32768.0);
    }
    Ok(())
}


pub fn encode_wav_bytes(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>> {
    let mut cur = std::io::Cursor::new(Vec::new());
    let spec = hound::WavSpec { channels: 1, sample_rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut wr = hound::WavWriter::new(&mut cur, spec)?;
    for &s in samples {
        wr.write_sample(to_i16(s))?;
    }
    wr.finalize()?;
    Ok(cur.into_inner())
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
    fn wav_roundtrip_and_empty_and_clamp() {
        let s = sine(440.0, 16000, 0.5, 0.5);
        let bytes = encode_wav_bytes(&s, 16000).unwrap();
        assert_eq!(bytes.len(), 44 + s.len() * 2);
        let mut rd = hound::WavReader::new(std::io::Cursor::new(bytes)).unwrap();
        let sp = rd.spec();
        assert_eq!((sp.channels, sp.sample_rate, sp.bits_per_sample), (1, 16000, 16));
        let back: Vec<i16> = rd.samples::<i16>().map(|x| x.unwrap()).collect();
        assert!((back[10] as f32 / 32767.0 - s[10]).abs() < 1e-3);
        assert_eq!(encode_wav_bytes(&[], 16000).unwrap().len(), 44);
        assert_eq!((to_i16(2.0), to_i16(-2.0)), (32767, -32768));
    }
}
