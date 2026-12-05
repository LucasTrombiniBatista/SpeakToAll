//! Decodifica mp3/m4a/wav/ogg/flac/mkv com symphonia -> WAV mono 16 kHz, pacote a pacote
//! (sem acumular o arquivo inteiro na RAM). Substitui o `decodeAudioData` do `fileToWav` do renderer.
use super::dsp::{self, StreamResampler};
use super::wav::WavSink;
use anyhow::{anyhow, bail, Result};
use std::path::Path;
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
        bail!("Opus ainda não é suportado na importação. Converta o arquivo para mp3, m4a (AAC-LC) ou wav.");
    }
    if p.codec == CODEC_TYPE_AAC {
        if let Some(t) = p.extra_data.as_deref().and_then(aac_object_type) {
            if t == 5 || t == 29 {
                bail!("HE-AAC (SBR/PS, objeto {t}) ainda não é suportado na importação: só AAC-LC. Converta o arquivo para mp3 ou wav.");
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

pub fn decode_to_wav(path: &Path, out_path: &Path) -> Result<DecodeInfo> {
    let file = std::fs::File::open(path).map_err(|error| anyhow!("não foi possível abrir o arquivo: {error}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| match e {
            SymErr::Unsupported(_) => anyhow!("formato de áudio não reconhecido. Use mp3, m4a (AAC-LC), wav, ogg ou flac."),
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
    use crate::audio::trim::rms;
    use std::process::Command;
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

    fn sine(freq: f32, rate: u32, secs: f32, amp: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize).map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin()).collect()
    }

    /// WAV PCM16 com `channels` canais iguais, gerado no teste.
    fn write_wav(path: &Path, rate: u32, channels: u16, samples: &[f32]) {
        let spec = hound::WavSpec { channels, sample_rate: rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for s in samples {
            for _ in 0..channels {
                writer.write_sample(crate::audio::wav::to_i16(*s)).unwrap();
            }
        }
        writer.finalize().unwrap();
    }

    fn read_mono16(path: &Path) -> Vec<f32> {
        let mut reader = hound::WavReader::open(path).unwrap();
        assert_eq!((reader.spec().channels, reader.spec().sample_rate, reader.spec().bits_per_sample), (1, 16000, 16));
        reader.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect()
    }

    fn decode(dir: &Path, input: &Path) -> Result<(DecodeInfo, Vec<f32>)> {
        let out = dir.join("saida.wav");
        let info = decode_to_wav(input, &out)?;
        Ok((info, read_mono16(&out)))
    }

    #[test]
    fn wav_em_varias_taxas_e_canais_vira_16k_mono() {
        let dir = tempfile::tempdir().unwrap();
        for (rate, channels) in [(44100u32, 2u16), (48000, 1), (8000, 1), (16000, 2), (22050, 1)] {
            let input = dir.path().join(format!("entrada-{rate}-{channels}.wav"));
            write_wav(&input, rate, channels, &sine(440.0, rate, 2.0, 0.5));
            let (info, out) = decode(dir.path(), &input).unwrap();
            assert_eq!(info.first_rate, rate);
            assert!((info.seconds - 2.0).abs() < 0.01, "{rate}/{channels}: {} s", info.seconds);
            assert!((out.len() as i64 - 32000).abs() <= 2, "{rate}/{channels}: {} amostras", out.len());
            // O estéreo de canais iguais não perde nível na média; o seno de 0,5 tem RMS 0,354.
            let middle = &out[4000..out.len() - 4000];
            assert!((rms(middle) - 0.354).abs() < 0.02, "{rate}/{channels}: rms {}", rms(middle));
        }
    }

    #[test]
    fn estereo_com_canais_opostos_vira_a_media() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("l-r.wav");
        let spec = hound::WavSpec { channels: 2, sample_rate: 16000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut writer = hound::WavWriter::create(&input, spec).unwrap();
        for _ in 0..16000 {
            writer.write_sample(16000i16).unwrap(); // esquerdo
            writer.write_sample(0i16).unwrap(); // direito mudo
        }
        writer.finalize().unwrap();
        let (_, out) = decode(dir.path(), &input).unwrap();
        // Média dos canais, como o downmix do Web Audio no JS: metade do nível do canal que fala.
        assert!((out[8000] - 8000.0 / 32768.0).abs() < 0.01, "{}", out[8000]);
    }

    /// FLAC mono de 16 bits só com subquadros "verbatim": o menor codificador possível, para gerar
    /// um arquivo FLAC de verdade dentro do teste.
    fn flac_bytes(samples: &[i16], rate: u32) -> Vec<u8> {
        fn crc8(data: &[u8]) -> u8 {
            data.iter().fold(0u8, |mut crc, byte| {
                crc ^= byte;
                for _ in 0..8 {
                    crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
                }
                crc
            })
        }
        fn crc16(data: &[u8]) -> u16 {
            data.iter().fold(0u16, |mut crc, byte| {
                crc ^= (*byte as u16) << 8;
                for _ in 0..8 {
                    crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x8005 } else { crc << 1 };
                }
                crc
            })
        }
        const BLOCK: usize = 4096;
        let mut out = b"fLaC".to_vec();
        out.push(0x80); // último bloco de metadados, tipo STREAMINFO
        out.extend_from_slice(&[0, 0, 34]);
        out.extend_from_slice(&(BLOCK as u16).to_be_bytes());
        out.extend_from_slice(&(BLOCK as u16).to_be_bytes());
        out.extend_from_slice(&[0; 6]); // tamanhos mínimo e máximo de quadro: desconhecidos
        // taxa (20 bits) | canais-1 = 0 (3 bits) | bits-1 = 15 (5 bits) | total de amostras (36)
        let packed: u64 = ((rate as u64) << 44) | (15u64 << 36) | samples.len() as u64;
        out.extend_from_slice(&packed.to_be_bytes());
        out.extend_from_slice(&[0; 16]); // MD5 desconhecido
        for (number, block) in samples.chunks(BLOCK).enumerate() {
            assert!(number < 128, "o teste só codifica o número do quadro em 1 byte");
            let mut frame = vec![0xFF, 0xF8, 0x70, 0x08, number as u8];
            frame.extend_from_slice(&((block.len() - 1) as u16).to_be_bytes());
            frame.push(crc8(&frame));
            frame.push(0x02); // subquadro verbatim, sem bits desperdiçados
            for sample in block {
                frame.extend_from_slice(&sample.to_be_bytes());
            }
            let crc = crc16(&frame);
            frame.extend_from_slice(&crc.to_be_bytes());
            out.extend_from_slice(&frame);
        }
        out
    }

    #[test]
    fn flac_gerado_no_teste_decodifica() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("gerado.flac");
        let samples: Vec<i16> = sine(440.0, 44100, 1.5, 0.5).iter().map(|s| crate::audio::wav::to_i16(*s)).collect();
        std::fs::write(&input, flac_bytes(&samples, 44100)).unwrap();
        let (info, out) = decode(dir.path(), &input).unwrap();
        assert_eq!(info.first_rate, 44100);
        assert!((info.seconds - 1.5).abs() < 0.01, "{}", info.seconds);
        assert!((out.len() as i64 - 24000).abs() <= 2, "{}", out.len());
        assert!((rms(&out[3000..out.len() - 3000]) - 0.354).abs() < 0.02);
    }

    #[test]
    fn arquivo_que_nao_e_audio_da_erro_claro() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("texto.mp3");
        std::fs::write(&input, "isto não é um mp3, é só texto ".repeat(200)).unwrap();
        let error = decode(dir.path(), &input).err().unwrap().to_string();
        assert!(error.contains("não reconhecido") || error.contains("não suportado") || error.contains("nenhum áudio"), "{error}");
        // Arquivo que não existe.
        let error = decode(dir.path(), &dir.path().join("sumiu.mp3")).err().unwrap().to_string();
        assert!(error.contains("não foi possível abrir"), "{error}");
        // Arquivo vazio.
        let empty = dir.path().join("vazio.wav");
        std::fs::write(&empty, b"").unwrap();
        assert!(decode(dir.path(), &empty).is_err());
    }

    #[test]
    fn wav_truncado_aproveita_o_que_leu() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("inteiro.wav");
        write_wav(&input, 16000, 1, &sine(440.0, 16000, 2.0, 0.5));
        let bytes = std::fs::read(&input).unwrap();
        let cut = dir.path().join("cortado.wav");
        std::fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
        let (info, out) = decode(dir.path(), &cut).unwrap();
        assert!(info.seconds > 0.8 && info.seconds < 1.2, "{}", info.seconds);
        assert!(out.len() > 12000 && out.len() < 20000);
    }

    fn ffmpeg_encode(dir: &Path, wav: &Path, name: &str, extra: &[&str]) -> Option<std::path::PathBuf> {
        let out = dir.join(name);
        let done = Command::new("ffmpeg").args(["-y", "-v", "error", "-i"]).arg(wav).args(extra).arg(&out).status().ok().filter(|status| status.success());
        // Na CI (ou com SPEAKTOALL_REQUIRE_NODE) a falta do ffmpeg falha o teste em vez de ignorá-lo em silêncio.
        if done.is_none() && (std::env::var_os("CI").is_some() || std::env::var_os("SPEAKTOALL_REQUIRE_NODE").is_some()) {
            panic!("o ffmpeg com o codec de {name} é obrigatório na CI, mas não rodou");
        }
        done.map(|_| out)
    }

    /// mp3, m4a (AAC-LC) e ogg/vorbis precisam de um codificador: usa o ffmpeg quando ele está no PATH.
    /// Sem ffmpeg o teste avisa e passa (o CI do projeto não instala o ffmpeg).
    #[test]
    fn formatos_comprimidos_gerados_pelo_ffmpeg() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("base.wav");
        write_wav(&wav, 44100, 2, &sine(440.0, 44100, 3.0, 0.5));
        let cases: [(&str, &[&str]); 3] = [("g.mp3", &["-c:a", "libmp3lame"]), ("g.m4a", &["-c:a", "aac"]), ("g.ogg", &["-c:a", "libvorbis"])];
        let mut tested = 0;
        for (name, args) in cases {
            let Some(input) = ffmpeg_encode(dir.path(), &wav, name, args) else {
                eprintln!("[decode] ffmpeg indisponível ou sem codec para {name}: caso ignorado");
                continue;
            };
            let (info, out) = decode(dir.path(), &input).unwrap();
            assert_eq!(info.first_rate, 44100, "{name}");
            // Codecs com perda acrescentam um pouco de silêncio de preenchimento.
            assert!((out.len() as f64 / 16000.0 - 3.0).abs() < 0.2, "{name}: {} s", out.len() as f64 / 16000.0);
            assert!((rms(&out[8000..out.len() - 8000]) - 0.354).abs() < 0.04, "{name}: rms {}", rms(&out[8000..out.len() - 8000]));
            tested += 1;
        }
        eprintln!("[decode] formatos comprimidos testados: {tested} de 3");
    }

    #[test]
    fn opus_e_recusado_com_mensagem_clara_na_importacao() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("base.wav");
        write_wav(&wav, 48000, 1, &sine(440.0, 48000, 1.0, 0.5));
        let Some(input) = ffmpeg_encode(dir.path(), &wav, "g.opus", &["-c:a", "libopus"]) else {
            eprintln!("[decode] ffmpeg indisponível: caso do Opus ignorado");
            return;
        };
        let error = decode(dir.path(), &input).err().unwrap().to_string();
        assert!(error.contains("Opus"), "{error}");
    }
}
