mod capture;
mod decode;
mod dsp;
mod notify;

use anyhow::{anyhow, Result};
use capture::{AudioHandle, Kind};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn report(out: &str) -> Result<()> {
    let mut rd = hound::WavReader::open(out)?;
    let spec = rd.spec();
    let v: Vec<f32> = rd.samples::<i16>().map(|s| s.map(|x| x as f32 / 32768.0)).collect::<Result<_, _>>()?;
    println!(
        "WAV: {out} | {} canal(is) {} Hz | {:.2}s | rms={:.4} pico={:.3}",
        spec.channels,
        spec.sample_rate,
        v.len() as f64 / spec.channels as f64 / spec.sample_rate as f64,
        dsp::rms(&v),
        v.iter().fold(0f32, |m, x| m.max(x.abs()))
    );
    Ok(())
}

/// Normaliza `raw` para `out` (ou só renomeia com --no-normalize).
fn finish_file(raw: &str, out: &str, normalize: bool) -> Result<()> {
    if normalize {
        let g = dsp::normalize_wav_file(raw, out)?;
        println!("normalização: ganho x{g:.2} (alvo {} dBFS, teto +{} dB)", dsp::TARGET_DBFS, dsp::MAX_GAIN_DB);
        std::fs::remove_file(raw)?;
    } else {
        std::fs::rename(raw, out)?;
    }
    report(out)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("");
    let secs: f64 = arg(&args, "--secs").and_then(|s| s.parse().ok()).unwrap_or(3.0);
    let out = arg(&args, "--out").unwrap_or_else(|| "out.wav".into());
    let normalize = !flag(&args, "--no-normalize");
    let t0 = std::time::Instant::now();
    match cmd {
        "list" => capture::list(&AudioHandle::spawn())?,
        "mic" => {
            let h = AudioHandle::spawn();
            let o = capture::record_single(&h, Kind::Mic, arg(&args, "--device").as_deref(), secs)?;
            println!("lacunas={} amostras, descartadas={}, overruns={}", o.gap, o.dropped, o.overruns);
            // normaliza ANTES de cortar o silêncio (fala baixa do mic cru fica abaixo do limiar do JS)
            let (s, g) = dsp::prepare_dictation(&o.samples, normalize);
            println!("normalização: ganho x{g:.2}");
            dsp::write_wav_file(&out, &s)?;
            report(&out)?;
            if o.mic_silent {
                println!("mic sem sinal");
            }
        }
        "loopback" => {
            let h = AudioHandle::spawn();
            let o = capture::record_single(&h, Kind::Loopback, None, secs)?;
            println!("zeros inseridos (sem pacotes)={} amostras, descartadas={}, overruns={}", o.gap, o.dropped, o.overruns);
            let mut s = o.samples;
            if normalize {
                dsp::normalize(&mut s);
            }
            dsp::write_wav_file(&out, &s)?;
            report(&out)?;
        }
        "meeting" => {
            let h = AudioHandle::spawn();
            let st = capture::record_meeting(&h, arg(&args, "--device").as_deref(), secs, &out)?;
            println!(
                "mic: lacunas={} descartadas={} overruns={} | sistema: lacunas={} descartadas={} overruns={} | {} quadros",
                st.mic.0, st.mic.1, st.mic.2, st.sys.0, st.sys.1, st.sys.2, st.frames
            );
            report(&out)?;
            // Mixagem offline (ganho 0,6 por fonte, sem saturar) + normalização para o Whisper.
            let mix = out.replace(".wav", ".mix.wav");
            let tmp = format!("{mix}.tmp");
            let (gl, gr) = dsp::mix_stereo_wav_to_mono(&out, &tmp, dsp::MIX_GAIN, normalize)?;
            println!("normalização por trilha: ganho mic x{gl:.2}, sistema x{gr:.2}");
            finish_file(&tmp, &mix, normalize)?;
        }
        "decode" => {
            let f = args.get(1).ok_or_else(|| anyhow!("uso: decode <arquivo> --out f.wav"))?;
            let tmp = format!("{out}.tmp");
            let info = decode::decode_to_wav(f, &tmp)?;
            println!("decodificado: {} Hz originais, {:.2}s, trocas de formato no meio: {}", info.first_rate, info.seconds, info.rate_changes);
            finish_file(&tmp, &out, normalize)?;
        }
        _ => {
            eprintln!("uso: list | mic --device <id|nome> --secs N --out f.wav | loopback --secs N --out f.wav | meeting --secs N --out f.wav | decode <arquivo> --out f.wav   (--no-normalize)");
            std::process::exit(2);
        }
    }
    println!("tempo de parede: {:.2}s", t0.elapsed().as_secs_f64());
    Ok(())
}
