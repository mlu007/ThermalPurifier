//! Temperature only. Windows loads the graphics driver's NVML directly, never from
//! the application directory, PATH or an arbitrary environment variable.
#[cfg(windows)]
mod nvml {
    use std::{ffi::c_void, ptr::null_mut};
    use windows_sys::Win32::{
        Foundation::{FreeLibrary, HMODULE},
        System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
    };
    type Init = unsafe extern "C" fn() -> i32;
    type Shutdown = unsafe extern "C" fn() -> i32;
    type ByIndex = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
    type Temp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;

    struct Module(HMODULE);
    impl Drop for Module {
        fn drop(&mut self) {
            unsafe {
                FreeLibrary(self.0);
            }
        }
    }
    pub struct Driver {
        _module: Module,
        get: ByIndex,
        temperature: Temp,
        shutdown: Shutdown,
    }
    impl Driver {
        pub fn open() -> Option<Self> {
            let dll: Vec<u16> = "nvml.dll\0".encode_utf16().collect();
            unsafe {
                let module = LoadLibraryExW(dll.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
                if module.is_null() {
                    return None;
                }
                let m = Module(module);
                // The driver is kept alive for the lifetime of all the function pointers.
                macro_rules! bind {
                    ($name:literal, $t:ty) => {
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, $t>(
                            GetProcAddress(module, concat!($name, "\0").as_ptr())?,
                        )
                    };
                }
                let init = bind!("nvmlInit_v2", Init);
                let shutdown = bind!("nvmlShutdown", Shutdown);
                let get = bind!("nvmlDeviceGetHandleByIndex_v2", ByIndex);
                let temperature = bind!("nvmlDeviceGetTemperature", Temp);
                if init() != 0 {
                    return None;
                }
                Some(Self {
                    _module: m,
                    get,
                    temperature,
                    shutdown,
                })
            }
        }
        pub fn read(&self, index: u32) -> Option<u8> {
            let mut device = null_mut();
            let mut t = 0u32;
            unsafe {
                if (self.get)(index, &mut device) != 0
                    || device.is_null()
                    || (self.temperature)(device, 0, &mut t) != 0
                {
                    return None;
                }
            }
            super::validate(t)
        }
    }
    impl Drop for Driver {
        fn drop(&mut self) {
            unsafe {
                (self.shutdown)();
            }
        }
    }
}
fn validate(t: u32) -> Option<u8> {
    (1..=125).contains(&t).then_some(t as u8)
}
#[derive(Default)]
pub struct Gpu {
    #[cfg(windows)]
    driver: Option<nvml::Driver>,
}
impl Gpu {
    pub fn read(&mut self, index: u32) -> Result<u8, String> {
        #[cfg(windows)]
        {
            if self.driver.is_none() {
                self.driver = nvml::Driver::open();
            }
            if let Some(c) = self.driver.as_ref().and_then(|d| d.read(index)) {
                return Ok(c);
            }
            self.driver = None; // retry after a driver update, sleep or laptop GPU switch
        }
        #[cfg(not(windows))]
        {
            let _ = index;
        }
        Err("No valid GPU temperature from the system NVIDIA driver (NVML).".to_owned())
    }
}
pub fn read(index: u32) -> Result<u8, String> {
    Gpu::default().read(index)
}
#[cfg(test)]
mod tests {
    #[test]
    fn rejects_spurious_driver_values() {
        assert_eq!(super::validate(49), Some(49));
        for v in [0, 126, 300, u32::MAX] {
            assert!(super::validate(v).is_none());
        }
    }
}
