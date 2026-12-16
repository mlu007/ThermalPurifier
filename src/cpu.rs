//! Read Intel package temperature with the official signed PawnIO module.
//! No Argus process, write IOCTL, or driver installation is performed here.
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
#[derive(Clone, Copy)]
pub struct Reading {
    pub celsius: u8,
    pub source: &'static str,
}

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
fn decode(target: u64, status: u64) -> Option<u8> {
    if status & (1 << 31) == 0 {
        return None;
    }
    let tj = ((target >> 16) & 0xff) as u8;
    let delta = ((status >> 16) & 0x7f) as u8;
    if !(60..=125).contains(&tj) {
        return None;
    }
    tj.checked_sub(delta).filter(|t| (1..=125).contains(t))
}
#[cfg(all(windows, target_arch = "x86_64"))]
mod native {
    use super::*;
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, ptr::null_mut};
    use windows_sys::Win32::{
        Foundation::{FreeLibrary, HANDLE, HMODULE, INVALID_HANDLE_VALUE},
        System::LibraryLoader::{
            GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        },
        UI::Shell::{SHGetFolderPathW, CSIDL_PROGRAM_FILES},
    };
    type Close = unsafe extern "system" fn(HANDLE) -> i32;
    type Exec = unsafe extern "system" fn(
        HANDLE,
        *const u8,
        *const u64,
        usize,
        *mut u64,
        usize,
        *mut usize,
    ) -> i32;
    pub struct Device {
        dll: HMODULE,
        handle: HANDLE,
        close: Option<Close>,
        exec: Option<Exec>,
    }
    impl Drop for Device {
        fn drop(&mut self) {
            unsafe {
                if let Some(close) = self.close {
                    if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                        close(self.handle);
                    }
                }
                FreeLibrary(self.dll);
            }
        }
    }
    fn trace(stage: &str, status: i32) {
        if std::env::var_os("THERMAL_CPU_DIAG").is_some_and(|v| v == "1") {
            eprintln!("CPU {stage}: 0x{:08x}", status as u32);
        }
    }
    impl Device {
        pub fn connect() -> Option<Self> {
            unsafe {
                let vendor = std::arch::x86_64::__cpuid(0);
                if (vendor.ebx, vendor.edx, vendor.ecx) != (0x756e6547, 0x49656e69, 0x6c65746e)
                    || vendor.eax < 6
                    || std::arch::x86_64::__cpuid(6).eax & (1 << 6) == 0
                {
                    return None;
                }
                let mut root = [0u16; 260];
                if SHGetFolderPathW(
                    null_mut(),
                    CSIDL_PROGRAM_FILES as i32,
                    null_mut(),
                    0,
                    root.as_mut_ptr(),
                ) < 0
                {
                    return None;
                }
                let mut path = std::path::PathBuf::from(OsString::from_wide(
                    &root[..root.iter().position(|&v| v == 0)?],
                ));
                path.push(r"PawnIO\PawnIOLib.dll");
                use std::os::windows::ffi::OsStrExt;
                let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
                let dll = LoadLibraryExW(
                    wide.as_ptr(),
                    null_mut(),
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                );
                if dll.is_null() {
                    trace(
                        "library load Win32",
                        windows_sys::Win32::Foundation::GetLastError() as i32,
                    );
                    return None;
                }
                let mut d = Self {
                    dll,
                    handle: null_mut(),
                    close: None,
                    exec: None,
                };
                macro_rules! import {
                    ($name:literal,$sig:ty) => {
                        std::mem::transmute::<_, $sig>(GetProcAddress(
                            dll,
                            concat!($name, "\0").as_ptr(),
                        )?)
                    };
                }
                d.close = Some(import!("pawnio_close", Close));
                d.exec = Some(import!("pawnio_execute", Exec));
                let open = import!("pawnio_open", unsafe extern "system" fn(*mut HANDLE) -> i32);
                let load = import!(
                    "pawnio_load",
                    unsafe extern "system" fn(HANDLE, *const u8, usize) -> i32
                );
                let opened = open(&mut d.handle);
                trace("driver open", opened);
                if opened < 0 || d.handle.is_null() || d.handle == INVALID_HANDLE_VALUE {
                    return None;
                }
                let blob = include_bytes!("../third-party-licenses/pawnio/IntelMSR.bin");
                let loaded = load(d.handle, blob.as_ptr(), blob.len());
                trace("signed module load", loaded);
                if loaded < 0 {
                    return None;
                }
                Some(d)
            }
        }
        fn msr(&self, register: u64) -> Option<u64> {
            unsafe {
                let (mut value, mut count) = (0, 0);
                ((self.exec?)(
                    self.handle,
                    b"ioctl_read_msr\0".as_ptr(),
                    &register,
                    1,
                    &mut value,
                    1,
                    &mut count,
                ) >= 0
                    && count == 1)
                    .then_some(value)
            }
        }
        pub fn sample(&self) -> Option<Reading> {
            Some(Reading {
                celsius: decode(self.msr(0x1a2)?, self.msr(0x1b1)?)?,
                source: "CPU Package",
            })
        }
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[path = "cpu_service.rs"]
mod cpu_service;
pub fn run_sensor_service() -> Result<(), String> {
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        cpu_service::dispatch()
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        Err("CPU sensor service requires Windows x64".into())
    }
}
pub struct Sampler {
    enabled: Arc<AtomicBool>,
    data: Arc<Mutex<Option<(Instant, Reading)>>>,
}
impl Sampler {
    pub fn new() -> Self {
        Self::with_enabled(true)
    }
    pub fn with_enabled(enabled: bool) -> Self {
        let enabled = Arc::new(AtomicBool::new(enabled));
        let data = Arc::new(Mutex::new(None));
        #[cfg(all(windows, target_arch = "x86_64"))]
        {
            let shared = Arc::downgrade(&data);
            let permit = Arc::downgrade(&enabled);
            let _ = std::thread::Builder::new()
                .name("cpu-package-readonly".into())
                .spawn(move || {
                    let mut device = None;
                    loop {
                        let Some(flag) = permit.upgrade() else { break };
                        let sample = if flag.load(Ordering::Acquire) {
                            if device.is_none() {
                                device = native::Device::connect();
                            }
                            let result = device
                                .as_ref()
                                .and_then(|d| d.sample())
                                .or_else(cpu_service::read);
                            if result.is_none() {
                                device = None;
                            }
                            result.map(|v| (Instant::now(), v))
                        } else {
                            device = None;
                            None
                        };
                        let Some(slot) = shared.upgrade() else { break };
                        if let Ok(mut value) = slot.lock() {
                            *value = if flag.load(Ordering::Acquire) {
                                sample
                            } else {
                                None
                            };
                        }
                        drop((slot, flag));
                        std::thread::sleep(Duration::from_secs(5));
                    }
                });
        }
        Self { enabled, data }
    }
    pub fn set_allowed(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        if !enabled {
            if let Ok(mut value) = self.data.lock() {
                *value = None;
            }
        }
    }
    pub fn current(&self) -> Option<Reading> {
        if !self.enabled.load(Ordering::Acquire) {
            return None;
        }
        self.data
            .lock()
            .ok()?
            .as_ref()
            .copied()
            .filter(|(t, _)| t.elapsed() <= Duration::from_secs(12))
            .map(|(_, r)| r)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_or_impossible_readings() {
        assert_eq!(decode(100 << 16, (1 << 31) | (25 << 16)), Some(75));
        assert_eq!(decode(100 << 16, 25 << 16), None);
        assert_eq!(decode(0, 1 << 31), None);
        assert_eq!(decode(100 << 16, (1 << 31) | (101 << 16)), None);
    }
}
