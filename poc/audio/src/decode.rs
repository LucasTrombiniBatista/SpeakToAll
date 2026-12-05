//! Decodifica mp3/m4a/wav/ogg/flac/mkv com symphonia -> WAV mono 16 kHz, pacote a pacote
//! (sem acumular o arquivo inteiro na RAM).
use crate::dsp::{self, StreamResampler, WavSink};
use anyhow::{anyhow, bail, Result};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CodecParameters, Decoder, DecoderOptions, CODEC_TYPE_AAC, CODEC_TYPE_NULL, CODEC_TYPE_OPUS};
use symphonia::core::errors::Error as SymErr;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

pub struct DecodeInfo {
    pub first_rate: u32,
    pub seconds: f64,
    pub rate_changes: u32,
}

/// Tipo de objeto do AudioSpecificConfig do AAC: 2 = LC; 5 = SBR (HE-AAC); 29 = PS (HE-AACv2).
pub fn aac_object_type(extra: &[u8]) -> Option<u8> {
    extra.first().map(|b| b >> 3)
}

/// Erro claro para codecs que o symphonia 0.5 não decodifica.
pub fn check_codec(p: &CodecParameters) -> Result<()> {
    if p.codec == CODEC_TYPE_OPUS {
        bail!("codec Opus não suportado pelo symphonia 0.5 (ver README: sidecar ffmpeg ou libopus)");
    }
    if p.codec == CODEC_TYPE_AAC {
        if let Some(t) = p.extra_data.as_deref().and_then(aac_object_type) {
            if t == 5 || t == 29 {
                bail!("HE-AAC (SBR/PS, objeto {t}) não suportado: só AAC-LC (ver README)");
            }
        }
    }
    Ok(())
}

fn make_decoder(format: &dyn FormatReader) -> Result<(Box<dyn Decoder>, u32)> {
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| anyhow!("nenhuma faixa de áudio reconhecida"))?;
    check_codec(&track.codec_params)?;
    let dec = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default()).map_err(|e| match e {
        SymErr::Unsupported(m) => anyhow!("codec não suportado ({:?}): {m}", track.codec_params.codec),
        e => e.into(),
    })?;
    Ok((dec, track.id))
}

pub fn decode_to_wav(path: &str, out_path: &str) -> Result<DecodeInfo> {
    let file = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = std::path::Path::new(path).extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| match e {
            SymErr::Unsupported(m) => anyhow!("formato não reconhecido/suportado: {m}"),
            e => e.into(),
        })?;
    let mut format = probed.format;
    let (mut decoder, mut track_id) = make_decoder(format.as_ref())?;

    let mut sink = WavSink::create(out_path, 1, dsp::SAMPLE_RATE)?;
    let mut cur: Option<(u32, usize, StreamResampler)> = None;
    let mut sb: Option<SampleBuffer<f32>> = None;
    let (mut mono, mut out16) = (Vec::<f32>::new(), Vec::<f32>::new());
    let (mut first_rate, mut rate_changes, mut resets) = (0u32, 0u32, 0u32);
    let mut frames_per_rate: Vec<(u32, u64)> = vec![];

    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymErr::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymErr::ResetRequired) => {
                resets += 1;
                if resets > 16 {
                    bail!("muitos resets de decodificador");
                }
                (decoder, track_id) = make_decoder(format.as_ref())?;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let buf = match decoder.decode(&packet) {
            Ok(b) => b,
            Err(SymErr::DecodeError(_)) => continue, // pacote corrompido: pula
            Err(SymErr::ResetRequired) => {
                resets += 1;
                if resets > 16 {
                    bail!("muitos resets de decodificador");
                }
                (decoder, track_id) = make_decoder(format.as_ref())?;
                continue;
            }
            Err(SymErr::Unsupported(m)) => bail!("codec não suportado durante a decodificação: {m}"),
            Err(e) => return Err(e.into()),
        };
        let spec = *buf.spec();
        let (rate, ch) = (spec.rate, spec.channels.count());
        // Mudou taxa ou canais no meio do arquivo: fecha o reamostrador anterior e cria outro.
        if cur.as_ref().is_none_or(|(r, c, _)| *r != rate || *c != ch) {
            if let Some((_, _, mut old)) = cur.take() {
                out16.clear();
                old.finish(&mut out16)?;
                sink.write(&out16)?;
                rate_changes += 1;
            }
            if first_rate == 0 {
                first_rate = rate;
            }
            cur = Some((rate, ch, StreamResampler::new(rate, dsp::SAMPLE_RATE)?));
            frames_per_rate.push((rate, 0));
        }
        if sb.as_ref().is_none_or(|s| s.capacity() < buf.capacity() * ch) {
            sb = Some(SampleBuffer::<f32>::new(buf.capacity() as u64, spec));
        }
        let sbuf = sb.as_mut().unwrap();
        sbuf.copy_interleaved_ref(buf);
        mono.clear();
        if ch <= 1 {
            mono.extend_from_slice(sbuf.samples());
        } else {
            mono.extend(sbuf.samples().chunks_exact(ch).map(|f| f.iter().sum::<f32>() / ch as f32));
        }
        frames_per_rate.last_mut().unwrap().1 += mono.len() as u64;
        out16.clear();
        cur.as_mut().unwrap().2.process_into(&mono, &mut out16)?;
        sink.write(&out16)?;
    }
    if let Some((_, _, mut r)) = cur.take() {
        out16.clear();
        r.finish(&mut out16)?;
        sink.write(&out16)?;
    }
    if first_rate == 0 {
        bail!("nenhum áudio decodificado");
    }
    sink.finalize()?;
    let seconds = frames_per_rate.iter().map(|(r, n)| *n as f64 / *r as f64).sum();
    Ok(DecodeInfo { first_rate, seconds, rate_changes })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aac_profiles() {
        assert_eq!(aac_object_type(&[0x12, 0x10]), Some(2)); // AAC-LC 44,1 kHz estéreo
        assert_eq!(aac_object_type(&[0x2B, 0x92]), Some(5)); // SBR
        assert_eq!(aac_object_type(&[]), None);
    }
    #[test]
    fn rejects_opus_and_he_aac() {
        let mut p = CodecParameters::new();
        p.for_codec(CODEC_TYPE_OPUS);
        assert!(check_codec(&p).unwrap_err().to_string().contains("Opus"));
        let mut p = CodecParameters::new();
        p.for_codec(CODEC_TYPE_AAC).with_extra_data(vec![0x2B, 0x92].into_boxed_slice());
        assert!(check_codec(&p).unwrap_err().to_string().contains("HE-AAC"));
        let mut p = CodecParameters::new();
        p.for_codec(CODEC_TYPE_AAC).with_extra_data(vec![0x12, 0x10].into_boxed_slice());
        assert!(check_codec(&p).is_ok());
    }
}
