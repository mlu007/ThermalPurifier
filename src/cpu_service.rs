//! Optional, fixed-purpose Windows service. Its only output is a fresh CPU
//! temperature in protected HKLM state. No IPC commands, config, or networking.
use super::{native, Reading};
use std::{
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use windows_sys::Win32::System::{Registry::*, Services::*, SystemInformation::GetTickCount64};
const ROOT: &str = r"SOFTWARE\ThermalPurifier";
const SUB: &str = "CpuRuntime";
const ENTRY: &str = "Reading";
const NAME: &str = "ThermalPurifierCpu";
static STOP: AtomicBool = AtomicBool::new(false);
fn wide(v: &str) -> Vec<u16> {
    v.encode_utf16().chain(Some(0)).collect()
}
struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}
fn unpack(value: u64, now: u64) -> Option<u8> {
    let c = value as u8;
    let age = now.checked_sub(value >> 8)?;
    (age <= 12_000 && (1..=125).contains(&c)).then_some(c)
}
pub(super) fn read() -> Option<Reading> {
    unsafe {
        let mut value = 0u64;
        let mut len = 8u32;
        if RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(&format!(r"{ROOT}\{SUB}")).as_ptr(),
            wide(ENTRY).as_ptr(),
            RRF_RT_REG_QWORD | RRF_SUBKEY_WOW6464KEY,
            null_mut(),
            (&mut value as *mut u64).cast(),
            &mut len,
        ) != 0
            || len != 8
        {
            return None;
        }
        Some(Reading {
            celsius: unpack(value, GetTickCount64())?,
            source: "CPU Package",
        })
    }
}
unsafe fn create(parent: HKEY, name: &str, options: u32, access: u32) -> Option<Key> {
    let mut raw = null_mut();
    (RegCreateKeyExW(
        parent,
        wide(name).as_ptr(),
        0,
        null(),
        options,
        access,
        null(),
        &mut raw,
        null_mut(),
    ) == 0)
        .then_some(Key(raw))
        .filter(|k| !k.0.is_null())
}
unsafe extern "system" fn control(code: u32) {
    if code == SERVICE_CONTROL_STOP || code == SERVICE_CONTROL_SHUTDOWN {
        STOP.store(true, Ordering::Release);
    }
}
unsafe fn status(h: SERVICE_STATUS_HANDLE, state: u32, exit: u32) {
    let s = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: exit,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 0,
    };
    SetServiceStatus(h, &s);
}
unsafe extern "system" fn main_service(_: u32, _: *mut *mut u16) {
    let h = RegisterServiceCtrlHandlerW(wide(NAME).as_ptr(), Some(control));
    if h.is_null() {
        return;
    }
    STOP.store(false, Ordering::Release);
    let key = create(
        HKEY_LOCAL_MACHINE,
        ROOT,
        REG_OPTION_NON_VOLATILE,
        KEY_CREATE_SUB_KEY | KEY_WOW64_64KEY,
    )
    .and_then(|parent| create(parent.0, SUB, REG_OPTION_VOLATILE, KEY_SET_VALUE));
    let Some(k) = key else {
        status(h, SERVICE_STOPPED, 5);
        return;
    };
    let entry = wide(ENTRY);
    let mut sensor = None;
    status(h, SERVICE_RUNNING, 0);
    while !STOP.load(Ordering::Acquire) {
        if sensor.is_none() {
            sensor = native::Device::connect();
        }
        if let Some(r) = sensor.as_ref().and_then(native::Device::sample) {
            let value = (GetTickCount64() << 8) | u64::from(r.celsius);
            let bytes = value.to_ne_bytes();
            RegSetValueExW(k.0, entry.as_ptr(), 0, REG_QWORD, bytes.as_ptr(), 8);
        } else {
            sensor = None;
            RegDeleteValueW(k.0, entry.as_ptr());
        }
        for _ in 0..20 {
            if STOP.load(Ordering::Acquire) {
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
    }
    RegDeleteValueW(k.0, entry.as_ptr());
    status(h, SERVICE_STOPPED, 0);
}
pub(super) fn dispatch() -> Result<(), String> {
    unsafe {
        let mut name = wide(NAME);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: name.as_mut_ptr(),
                lpServiceProc: Some(main_service),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: null_mut(),
                lpServiceProc: None,
            },
        ];
        if StartServiceCtrlDispatcherW(table.as_ptr()) == 0 {
            return Err(format!(
                "Start the sensor through Windows Services: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_fresh_readings_are_accepted() {
        let v = (1000 << 8) | 88;
        assert_eq!(unpack(v, 3000), Some(88));
        assert_eq!(unpack(v, 14000), None);
        assert_eq!(unpack(v, 600), None);
        assert_eq!(unpack((1000 << 8) | 255, 1020), None);
    }
}
