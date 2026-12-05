// Hardware da máquina e a regra do modelo recomendado (`detectHardware` e `threadsFor` do engine.js).
// O motor roda só na CPU; a GPU aparece apenas como informação.

use std::time::Duration;

use serde_json::{json, Value};
use tokio::process::Command;

use crate::js;

/// Tempo máximo de cada comando auxiliar (`reg`, `nvidia-smi`), como o `timeout: 8000` do JS.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(8);

/// Threads lógicas (o `os.cpus().length` do Node).
pub fn logical_cpus() -> usize {
    std::thread::available_parallelism().map(|count| count.get()).unwrap_or(1)
}

/// Padrão = núcleos físicos (assume hyperthreading, daí a metade das lógicas), no máximo 8:
/// threads a mais deixam o whisper mais lento.
pub fn default_threads(logical: usize) -> usize {
    (logical / 2).clamp(1, 8)
}

/// Threads do motor: o pedido em `threads` (0 ou ausente = automático), limitado ao padrão
/// (configs antigas salvaram `cpus - 2`, 6 threads em 4 núcleos). `Math.min(s.threads || padrão, padrão)`.
pub fn threads_for(requested: Option<&Value>, logical: usize) -> f64 {
    let default = default_threads(logical) as f64;
    let requested = match requested {
        Some(value) if js::is_truthy(Some(value)) => js_number(value).filter(|number| !number.is_nan()).unwrap_or(default),
        _ => default,
    };
    requested.min(default)
}

/// `Number(valor)` do JS para número, texto e booleano (o `Math.min("4", 4)` do original aceitava "4").
/// `None` quando o JS daria `NaN`; quem chama cai no padrão em vez de passar "NaN" ao servidor.
fn js_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::String(text) => {
            let text = js::trim(text);
            if text.is_empty() {
                Some(0.0)
            } else {
                text.parse::<f64>().ok().filter(|number| number.is_finite())
            }
        }
        _ => None,
    }
}

/// Pela CPU e RAM: na CPU o large-v3-turbo leva quase o tempo do próprio áudio, o small
/// transcreve ~4x mais rápido; máquinas fracas ficam com o base.
pub fn recommended_model(ram_gb: u64, logical_threads: usize) -> &'static str {
    if ram_gb < 6 || logical_threads < 4 {
        "base"
    } else {
        "small"
    }
}

/// RAM total em bytes (0 se o Windows não informar).
#[cfg(windows)]
fn total_ram_bytes() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: `MEMORYSTATUSEX` é só dados; `dwLength` é preenchido como a API exige.
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut status) != 0 {
            status.ullTotalPhys
        } else {
            0
        }
    }
}

#[cfg(not(windows))]
fn total_ram_bytes() -> u64 {
    0
}

/// Executa um comando sem janela e devolve o stdout, ou `None` se falhar ou passar do tempo.
async fn run(program: &str, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
    super::no_window(&mut command);
    let output = tokio::time::timeout(COMMAND_TIMEOUT, command.output()).await.ok()?.ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Nome da CPU, do mesmo registro que o Node usa no `os.cpus()[0].model`.
async fn cpu_name() -> Option<String> {
    let out = run("reg", &["query", r"HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0", "/v", "ProcessorNameString"]).await?;
    out.lines().find_map(|line| line.split_once("REG_SZ").map(|(_, name)| name.trim().to_string())).filter(|name| !name.is_empty())
}

/// Primeira GPU NVIDIA, se houver `nvidia-smi`.
async fn gpu_name() -> Option<String> {
    let out = run("nvidia-smi", &["--query-gpu=name", "--format=csv,noheader"]).await?;
    let out = js::trim(&out);
    (!out.is_empty()).then(|| js::trim(out.lines().next().unwrap_or("")).to_string())
}

/// `{cpu, ramGb, gpu, recommendedModel}` (`engine:hardware`).
pub async fn detect() -> Value {
    let threads = logical_cpus();
    let (name, gpu) = tokio::join!(cpu_name(), gpu_name());
    let cpu = format!("{} ({threads} threads)", name.unwrap_or_else(|| "CPU".into()));
    let ram_gb = (total_ram_bytes() as f64 / 1_073_741_824.0).round() as u64;
    json!({ "cpu": cpu, "ramGb": ram_gb, "gpu": gpu, "recommendedModel": recommended_model(ram_gb, threads) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_padrao_sao_os_nucleos_fisicos_ate_8() {
        assert_eq!(default_threads(1), 1);
        assert_eq!(default_threads(4), 2);
        assert_eq!(default_threads(12), 6);
        assert_eq!(default_threads(64), 8);
    }

    #[test]
    fn threads_nao_passam_dos_nucleos_fisicos() {
        let max = default_threads(logical_cpus()) as f64;
        assert_eq!(threads_for(Some(&json!(64)), logical_cpus()), max);
        assert_eq!(threads_for(Some(&json!(0)), logical_cpus()), max);
        assert_eq!(threads_for(None, logical_cpus()), max);
        assert_eq!(threads_for(Some(&json!(1)), logical_cpus()), 1.0);
        assert_eq!(threads_for(Some(&json!(6)), 8), 4.0);
        // Texto numérico vale como número (`Math.min("4", 4)`); texto que não é número cai no padrão.
        assert_eq!(threads_for(Some(&json!("2")), 8), 2.0);
        assert_eq!(threads_for(Some(&json!("64")), 8), 4.0);
        assert_eq!(threads_for(Some(&json!("abc")), 8), 4.0);
    }

    #[test]
    fn modelo_recomendado_pela_ram_e_pelas_threads() {
        assert_eq!(recommended_model(5, 16), "base");
        assert_eq!(recommended_model(16, 3), "base");
        assert_eq!(recommended_model(6, 4), "small");
        assert_eq!(recommended_model(32, 16), "small");
    }

    #[tokio::test]
    async fn detecta_o_hardware_desta_maquina() {
        let hardware = detect().await;
        assert!(hardware["cpu"].as_str().unwrap().contains("threads"));
        assert!(hardware["ramGb"].as_u64().unwrap() > 0);
        assert!(["base", "small"].contains(&hardware["recommendedModel"].as_str().unwrap()));
    }
}
