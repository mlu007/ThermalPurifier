// Explicitly authorized, offline Windows installer. Never runs from startup.
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::Command,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::GetLastError,
    System::Services::*,
    UI::Shell::{SHGetFolderPathW, CSIDL_PROGRAM_FILES},
};
fn wide(v: &str) -> Vec<u16> {
    v.encode_utf16().chain(Some(0)).collect()
}
fn win(stage: &str) -> String {
    format!("{stage}：{}", std::io::Error::last_os_error())
}
struct Handle(SC_HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseServiceHandle(self.0);
        }
    }
}
fn query(scm: &Handle, name: &str) -> Result<Option<(Handle, u32)>, String> {
    unsafe {
        let raw = OpenServiceW(scm.0, wide(name).as_ptr(), SERVICE_QUERY_STATUS);
        if raw.is_null() {
            return if GetLastError() == 1060 {
                Ok(None)
            } else {
                Err(win("无法查询服务"))
            };
        }
        let h = Handle(raw);
        let mut status = std::mem::zeroed();
        if QueryServiceStatus(h.0, &mut status) == 0 {
            return Err(win("无法读取服务状态"));
        }
        Ok(Some((h, status.dwCurrentState)))
    }
}
pub fn ready() -> bool {
    unsafe {
        let scm = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return false;
        }
        query(&Handle(scm), "ThermalPurifierCpu")
            .is_ok_and(|v| v.is_some_and(|(_, s)| s == SERVICE_RUNNING))
    }
}
fn program_files() -> Result<PathBuf, String> {
    unsafe {
        let mut out = [0u16; 260];
        if SHGetFolderPathW(
            null_mut(),
            CSIDL_PROGRAM_FILES as i32,
            null_mut(),
            0,
            out.as_mut_ptr(),
        ) < 0
        {
            return Err("未找到系统 Program Files 目录。".into());
        }
        use std::os::windows::ffi::OsStringExt;
        let stop = out.iter().position(|&v| v == 0).ok_or("系统目录名称过长")?;
        Ok(PathBuf::from(std::ffi::OsString::from_wide(&out[..stop])))
    }
}
pub fn install() -> Result<&'static str, String> {
    unsafe {
        let raw = OpenSCManagerW(
            null(),
            null(),
            SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE,
        );
        if raw.is_null() {
            return Err(win("需要管理员授权才能安装 Windows 温度服务"));
        }
        let scm = Handle(raw);
        if let Some((_, state)) = query(&scm, "ThermalPurifierCpu")? {
            return if state == SERVICE_RUNNING {
                Ok("CPU 温度服务已在运行，无需重复安装。")
            } else {
                Err("CPU 温度服务已存在但没有运行。请在 Windows 服务中检查 ThermalPurifierCpu，安装器不会覆盖它。".into())
            };
        }
        let root = program_files()?.join("ThermalPurifierCpu");
        fs::create_dir(&root)
            .map_err(|_| "无法创建专用安装目录；如果已有安装，请先核对，程序不会覆盖原文件。")?;
        let service = root.join("ThermalPurifier-Sensor.exe");
        let outcome = (|| {
            if !query(&scm, "PawnIO")?.is_some_and(|(_, state)| state == SERVICE_RUNNING) {
                let path = root.join("PawnIO_setup.exe");
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .map_err(|_| "无法写入已签名的驱动安装器。")?;
                file.write_all(include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/third-party-licenses/pawnio/PawnIO_setup.exe"
                )))
                .map_err(|_| "无法展开已签名的驱动安装器。")?;
                drop(file);
                let result = Command::new(&path).current_dir(&root).status();
                let _ = fs::remove_file(&path);
                let code = result.map_err(|_| "无法启动已签名的驱动安装器。")?.code();
                if code == Some(3010) || code == Some(1641) {
                    return Err("驱动要求重启。重启后请再次点击「安装驱动」。".into());
                }
                if !query(&scm, "PawnIO")?.is_some_and(|(_, state)| state == SERVICE_RUNNING) {
                    return Err("驱动没有开始运行，安装已停止。未更改 Windows 安全设置。".into());
                }
            }
            let source = std::env::current_exe().map_err(|_| "无法定位当前程序。")?;
            let mut bytes = fs::File::open(source).map_err(|_| "无法读取当前程序。")?;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&service)
                .map_err(|_| "无法创建专用温度服务程序。")?;
            std::io::copy(&mut bytes, &mut file)
                .and_then(|_| file.sync_all())
                .map_err(|_| "无法复制温度服务程序。")?;
            drop(file);
            let command = format!("\"{}\" --cpu-service", service.display());
            let h = CreateServiceW(
                scm.0,
                wide("ThermalPurifierCpu").as_ptr(),
                wide("ThermalPurifier CPU 温度").as_ptr(),
                SERVICE_START | DELETE_SERVICE_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                wide(&command).as_ptr(),
                null(),
                null_mut(),
                null(),
                null(),
                null(),
            );
            if h.is_null() {
                return Err(win("无法注册温度服务"));
            }
            let installed = Handle(h);
            if StartServiceW(installed.0, 0, null()) == 0 {
                let why = win("无法启动温度服务");
                if DeleteService(installed.0) == 0 {
                    return Err(format!(
                        "{why}；服务已注册但无法回滚，请在 Windows 服务中检查。"
                    ));
                }
                return Err(why);
            }
            Ok("独立 CPU 温度服务已安装。返回应用稍等几秒即可读取；无需重启托盘。")
        })();
        if outcome.is_err() && query(&scm, "ThermalPurifierCpu").is_ok_and(|v| v.is_none()) {
            let _ = fs::remove_file(&service);
            let _ = fs::remove_file(root.join("PawnIO_setup.exe"));
            let _ = fs::remove_dir(&root);
        }
        outcome
    }
}
const DELETE_SERVICE_ACCESS: u32 = 0x0001_0000;
