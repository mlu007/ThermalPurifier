//! Read one documented snapshot from an existing, authorized Argus 0.8 service.
//! Nothing here installs a sensor driver, enables Argus AI access, or sends a
//! privileged-action operation. See Argus's privileged-service documentation.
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

#[cfg(any(windows, test))]
fn extract(data: &[u8]) -> Option<Reading> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Sensors {
        state: String,
        package_celsius: Option<f32>,
    }
    #[derive(serde::Deserialize)]
    struct Snapshot {
        kind: String,
        value: Option<Sensors>,
    }
    let result: Snapshot = serde_json::from_slice(data).ok()?;
    let s = result.value?;
    if result.kind != "sensors" || s.state != "ready" {
        return None;
    }
    let t = s
        .package_celsius
        .filter(|v| v.is_finite() && (1.0..=125.0).contains(v))?;
    Some(Reading {
        celsius: t.floor() as u8,
        source: "Argus",
    })
}

#[cfg(windows)]
mod rpc {
    use super::*;
    use std::{
        mem::{size_of, zeroed},
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, GetLastError, ERROR_IO_PENDING, HANDLE, INVALID_HANDLE_VALUE,
            WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Storage::FileSystem::{
            CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES,
            FILE_READ_DATA, FILE_WRITE_DATA, OPEN_EXISTING, SECURITY_IDENTIFICATION,
            SECURITY_SQOS_PRESENT,
        },
        System::{
            Pipes::GetNamedPipeServerProcessId,
            Services::{
                CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, SC_HANDLE,
                SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS, SERVICE_RUNNING,
                SERVICE_STATUS_PROCESS,
            },
            Threading::{CreateEventW, OpenProcess, WaitForSingleObject},
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        },
    };
    const SYNCHRONIZE: u32 = 0x00100000;
    const MAX_REPLY: usize = 1024 * 1024;
    const REQUEST: &[u8] = br#"{"protocol":13,"operation":{"op":"sensorSnapshot"}}"#;
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }
    struct Handle(HANDLE);
    impl Handle {
        fn assigned(raw: HANDLE) -> Option<Self> {
            (!raw.is_null() && raw != INVALID_HANDLE_VALUE).then_some(Self(raw))
        }
    }
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }
    struct Service(SC_HANDLE);
    impl Service {
        fn assigned(raw: SC_HANDLE) -> Option<Self> {
            if raw.is_null() {
                None
            } else {
                Some(Self(raw))
            }
        }
    }
    impl Drop for Service {
        fn drop(&mut self) {
            unsafe {
                CloseServiceHandle(self.0);
            }
        }
    }

    // This function owns each event, OVERLAPPED and buffer until completion,
    // including cancellation. Its caller shares one deadline across all I/O.
    unsafe fn frame_io(pipe: HANDLE, b: &mut [u8], write: bool, deadline: Instant) -> Option<()> {
        let mut offset = 0;
        while offset < b.len() {
            if Instant::now() >= deadline {
                return None;
            }
            let event = Handle::assigned(CreateEventW(null(), 1, 0, null()))?;
            let mut req: OVERLAPPED = zeroed();
            req.hEvent = event.0;
            let frame = &mut b[offset..];
            let count = frame.len() as u32;
            let res = if write {
                WriteFile(pipe, frame.as_ptr(), count, null_mut(), &mut req)
            } else {
                ReadFile(pipe, frame.as_mut_ptr(), count, null_mut(), &mut req)
            };
            if res == 0 {
                if GetLastError() != ERROR_IO_PENDING {
                    return None;
                }
                let wait = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis() as u32;
                if WaitForSingleObject(event.0, wait) != WAIT_OBJECT_0 {
                    let _ = CancelIoEx(pipe, &req);
                    let mut discarded = 0;
                    let _ = GetOverlappedResult(pipe, &req, &mut discarded, 1);
                    return None;
                }
            }
            let mut count_done = 0;
            if GetOverlappedResult(pipe, &req, &mut count_done, 0) == 0
                || count_done == 0
                || count_done > count
            {
                return None;
            }
            offset += count_done as usize;
        }
        Some(())
    }

    pub fn sample() -> Option<Reading> {
        unsafe {
            let scm = Service::assigned(OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT))?;
            let service = Service::assigned(OpenServiceW(
                scm.0,
                wide("ArgusPrivileged").as_ptr(),
                SERVICE_QUERY_STATUS,
            ))?;
            let mut status: SERVICE_STATUS_PROCESS = zeroed();
            let mut needed = 0;
            if QueryServiceStatusEx(
                service.0,
                SC_STATUS_PROCESS_INFO,
                (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
                size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut needed,
            ) == 0
                || status.dwCurrentState != SERVICE_RUNNING
                || status.dwProcessId == 0
            {
                return None;
            }
            // Pin the OS-identified process and reject pipes belonging to any other PID.
            let process = Handle::assigned(OpenProcess(SYNCHRONIZE, 0, status.dwProcessId))?;
            let pipe_name = wide(r"\\.\pipe\Argus.Privileged.v1");
            let pipe = Handle::assigned(CreateFileW(
                pipe_name.as_ptr(),
                FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            ))?;
            let mut actual = 0;
            if GetNamedPipeServerProcessId(pipe.0, &mut actual) == 0
                || actual != status.dwProcessId
                || WaitForSingleObject(process.0, 0) != WAIT_TIMEOUT
            {
                return None;
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut request = (REQUEST.len() as u32).to_le_bytes().to_vec();
            request.extend_from_slice(REQUEST);
            frame_io(pipe.0, &mut request, true, deadline)?;
            let mut len = [0; 4];
            frame_io(pipe.0, &mut len, false, deadline)?;
            let wanted = u32::from_le_bytes(len) as usize;
            if !(1..=MAX_REPLY).contains(&wanted) {
                return None;
            }
            let mut payload = vec![0; wanted];
            frame_io(pipe.0, &mut payload, false, deadline)?;
            extract(&payload)
        }
    }
}
pub struct Sampler {
    enabled: Arc<AtomicBool>,
    data: Arc<Mutex<Option<(Instant, Reading)>>>,
}
impl Sampler {
    pub fn new() -> Self {
        Self::with_argus(true)
    }
    pub fn with_argus(enabled: bool) -> Self {
        let enabled = Arc::new(AtomicBool::new(enabled));
        let data = Arc::new(Mutex::new(None));
        #[cfg(windows)]
        {
            let shared = Arc::downgrade(&data);
            let permit = Arc::downgrade(&enabled);
            let _ = std::thread::Builder::new()
                .name("argus-cpu-readonly".into())
                .spawn(move || loop {
                    let Some(flag) = permit.upgrade() else {
                        break;
                    };
                    let now = if flag.load(Ordering::Acquire) {
                        rpc::sample().map(|v| (Instant::now(), v))
                    } else {
                        None
                    };
                    let Some(slot) = shared.upgrade() else {
                        break;
                    };
                    if let Ok(mut item) = slot.lock() {
                        *item = if flag.load(Ordering::Acquire) {
                            now
                        } else {
                            None
                        };
                    }
                    drop(slot);
                    drop(flag);
                    std::thread::sleep(Duration::from_secs(5));
                });
        }
        Self { data, enabled }
    }
    pub fn set_allowed(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        if !enabled {
            if let Ok(mut d) = self.data.lock() {
                *d = None;
            }
        }
    }
    pub fn current(&self) -> Option<Reading> {
        if !self.enabled.load(Ordering::Acquire) {
            return None;
        }
        self.data
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().copied())
            .filter(|(start, _)| start.elapsed() <= Duration::from_secs(12))
            .map(|(_, value)| value)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_ready_package_temperature_is_accepted() {
        let s=br#"{"kind":"sensors","value":{"state":"ready","packageCelsius":74.9,"coreTemperatures":[{"celsius":96}]}}"#;
        let v = extract(s).unwrap();
        assert_eq!((v.celsius, v.source), (74, "Argus"));
        assert!(
            extract(br#"{"kind":"sensors","value":{"state":"pending","packageCelsius":100}}"#)
                .is_none()
        );
        assert!(extract(br#"{"kind":"sensors","value":{"state":"ready","packageCelsius":null,"controlCelsius":100}}"#).is_none());
        assert!(
            extract(br#"{"kind":"sensors","value":{"state":"ready","packageCelsius":273}}"#)
                .is_none()
        );
        assert!(extract(br#"{"kind":"protocolMismatch","value":{"protocol":14}}"#).is_none());
    }
}
