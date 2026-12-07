// Migração do início com o Windows (Fase 7).
//
// O Electron registrava o app em `HKCU\...\Run` com o identificador como nome
// (`com.lucastrombini.speaktoall`) e o caminho da instalação dele. O plugin `autostart` do Tauri
// grava o dele com o nome do produto (`SpeakToAll`) e `--hidden`. Sem esta limpeza os dois
// ficariam registrados (ou o antigo apontaria para um executável removido). A decisão de ligar ou
// desligar continua sendo o `startWithWindows`, que não muda entre os dois apps.

use std::path::Path;

/// Chave onde o Windows guarda os programas que iniciam com o usuário.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Caminho do executável de uma linha de comando do `Run` (`"C:\a b\x.exe" --hidden` ou `C:\x.exe -a`).
pub fn command_exe(command: &str) -> &str {
    let command = command.trim();
    if let Some(rest) = command.strip_prefix('"') {
        return rest.split('"').next().unwrap_or("");
    }
    match command.to_ascii_lowercase().find(".exe") {
        Some(end) => &command[..end + 4],
        None => command.split_whitespace().next().unwrap_or(""),
    }
}

fn same_path(a: &str, b: &str) -> bool {
    a.replace('/', "\\").eq_ignore_ascii_case(&b.replace('/', "\\"))
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Nomes de valores do `Run` que são do app antigo e devem sair: não são o valor atual (`own_name`),
/// não apontam para o executável atual e têm o nome do identificador ou o nome do mesmo `.exe`.
pub fn legacy_values(values: &[(String, String)], own_name: &str, own_exe: &str, identifier: &str) -> Vec<String> {
    values
        .iter()
        .filter(|(name, command)| {
            let exe = command_exe(command);
            !name.eq_ignore_ascii_case(own_name)
                && !same_path(exe, own_exe)
                && (name.eq_ignore_ascii_case(identifier) || file_name(exe).eq_ignore_ascii_case(file_name(own_exe)))
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// Remove do `Run` as entradas do Electron. Devolve os nomes removidos.
pub fn remove_legacy(subkey: &str, own_name: &str, own_exe: &Path, identifier: &str) -> Vec<String> {
    let values = registry::list(subkey);
    let legacy = legacy_values(&values, own_name, &own_exe.to_string_lossy(), identifier);
    legacy.into_iter().filter(|name| registry::delete(subkey, name)).collect()
}

/// Valores (nome, dado) de uma chave de `HKCU`. Exposto para os testes.
pub mod registry {
    use windows::{
        core::{HSTRING, PCWSTR, PWSTR},
        Win32::{
            Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS},
            System::Registry::{
                RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
                KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
            },
        },
    };

    fn open(subkey: &str, access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<HKEY> {
        let mut key = HKEY::default();
        let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(subkey), None, access, &mut key) };
        (status == ERROR_SUCCESS).then_some(key)
    }

    pub fn list(subkey: &str) -> Vec<(String, String)> {
        let Some(key) = open(subkey, KEY_READ) else { return Vec::new() };
        let mut out = Vec::new();
        for index in 0.. {
            let mut name = vec![0u16; 16384];
            let mut name_len = name.len() as u32;
            let mut kind = 0u32;
            let mut data = vec![0u8; 65536];
            let mut data_len = data.len() as u32;
            let status = unsafe {
                RegEnumValueW(key, index, Some(PWSTR(name.as_mut_ptr())), &mut name_len, None, Some(&mut kind), Some(data.as_mut_ptr()), Some(&mut data_len))
            };
            if status == ERROR_MORE_DATA {
                continue;
            }
            if status != ERROR_SUCCESS {
                break;
            }
            if kind != REG_SZ.0 {
                continue;
            }
            let wide: Vec<u16> = data[..data_len as usize].as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
            let text = String::from_utf16_lossy(&wide);
            out.push((String::from_utf16_lossy(&name[..name_len as usize]), text.trim_end_matches('\0').to_string()));
        }
        unsafe {
            let _ = RegCloseKey(key);
        }
        out
    }

    pub fn delete(subkey: &str, name: &str) -> bool {
        let Some(key) = open(subkey, KEY_SET_VALUE) else { return false };
        let status = unsafe { RegDeleteValueW(key, &HSTRING::from(name)) };
        unsafe {
            let _ = RegCloseKey(key);
        }
        status == ERROR_SUCCESS
    }

    /// Só para os testes: grava um valor de texto (criando a chave).
    pub fn set(subkey: &str, name: &str, value: &str) {
        let mut key = HKEY::default();
        let status = unsafe {
            RegCreateKeyExW(HKEY_CURRENT_USER, &HSTRING::from(subkey), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None)
        };
        assert_eq!(status, ERROR_SUCCESS);
        let wide: Vec<u8> = value.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
        let status = unsafe { RegSetValueExW(key, &HSTRING::from(name), None, REG_SZ, Some(&wide)) };
        assert_eq!(status, ERROR_SUCCESS);
        unsafe {
            let _ = RegCloseKey(key);
        }
    }

    /// Só para os testes: apaga a chave de teste.
    pub fn remove_key(subkey: &str) {
        unsafe {
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &HSTRING::from(subkey));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "com.lucastrombini.speaktoall";
    const OWN: &str = r"C:\Users\u\AppData\Local\SpeakToAll\speaktoall.exe";

    fn pair(n: &str, c: &str) -> (String, String) {
        (n.to_string(), c.to_string())
    }

    #[test]
    fn extrai_o_executavel_da_linha_de_comando() {
        assert_eq!(command_exe(r#""C:\a b\x.exe" --hidden"#), r"C:\a b\x.exe");
        assert_eq!(command_exe(r"C:\Docker\Docker Desktop.exe"), r"C:\Docker\Docker Desktop.exe");
        assert_eq!(command_exe(r"C:\x\y.EXE /background"), r"C:\x\y.EXE");
    }

    #[test]
    fn troca_a_entrada_do_electron_e_preserva_o_resto() {
        let values = vec![
            pair("OneDrive", r#""C:\OneDrive.exe" /background"#),
            pair(ID, r#""C:\Users\u\AppData\Local\Programs\SpeakToAll\SpeakToAll.exe" --hidden"#),
            pair("SpeakToAll", &format!("\"{OWN}\" --hidden")),
        ];
        assert_eq!(legacy_values(&values, "SpeakToAll", OWN, ID), [ID]);
    }

    #[test]
    fn entrada_do_electron_com_outro_nome_e_pelo_nome_do_exe() {
        let values = vec![pair("speaktoall-old", r#""C:\Programs\SpeakToAll\SpeakToAll.exe" --hidden"#), pair("Outro", r#""C:\Programs\Outro\Outro.exe""#)];
        assert_eq!(legacy_values(&values, "SpeakToAll", OWN, ID), ["speaktoall-old"]);
    }

    #[test]
    fn nao_remove_a_entrada_que_ja_e_do_app_atual() {
        // Mesmo com o identificador como nome, se aponta para este executável fica.
        let values = vec![pair(ID, &format!("\"{}\" --hidden", OWN.to_uppercase()))];
        assert!(legacy_values(&values, "SpeakToAll", OWN, ID).is_empty());
        assert!(legacy_values(&[], "SpeakToAll", OWN, ID).is_empty());
    }

    #[test]
    fn registro_de_verdade_numa_chave_de_teste() {
        let key = format!(r"Software\SpeakToAllTest\Run-{}", std::process::id());
        registry::set(&key, ID, r#""C:\Programs\SpeakToAll\SpeakToAll.exe" --hidden"#);
        registry::set(&key, "SpeakToAll", &format!("\"{OWN}\" --hidden"));
        registry::set(&key, "Outro", r#""C:\Outro\Outro.exe""#);
        let removed = remove_legacy(&key, "SpeakToAll", Path::new(OWN), ID);
        let mut left: Vec<String> = registry::list(&key).into_iter().map(|(n, _)| n).collect();
        left.sort();
        registry::remove_key(&key);
        registry::remove_key(r"Software\SpeakToAllTest");
        assert_eq!(removed, [ID]);
        assert_eq!(left, ["Outro", "SpeakToAll"]);
    }
}
