//! Mudança do dispositivo PADRÃO do Windows (IMMNotificationClient::OnDefaultDeviceChanged).
//! Só publica o evento num canal; a decisão de reabrir fica em `dsp::follows_default_change`.
use std::sync::mpsc::Sender;
use windows::core::{implement, Result as WinResult, PCWSTR};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator,
    DEVICE_STATE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::Foundation::PROPERTYKEY;

#[derive(Clone, Copy, Debug)]
pub struct DefaultChange {
    /// `true` = captura (eCapture), `false` = renderização (eRender).
    pub capture: bool,
    /// Papel eConsole (os papéis Multimedia/Communications disparam eventos redundantes).
    pub console: bool,
}

#[implement(IMMNotificationClient)]
struct Notifier {
    tx: Sender<DefaultChange>,
}

impl IMMNotificationClient_Impl for Notifier_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> WinResult<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _id: &PCWSTR) -> WinResult<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> WinResult<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _id: &PCWSTR) -> WinResult<()> {
        let _ = self.tx.send(DefaultChange { capture: flow == eCapture, console: role == eConsole });
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> WinResult<()> {
        Ok(())
    }
}

/// Mantém o registro vivo; precisa ser criado e destruído na mesma thread (COM).
pub struct Watcher {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl Watcher {
    pub fn start(tx: Sender<DefaultChange>) -> WinResult<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let client: IMMNotificationClient = Notifier { tx }.into();
            enumerator.RegisterEndpointNotificationCallback(&client)?;
            Ok(Self { enumerator, client })
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        unsafe {
            let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}
