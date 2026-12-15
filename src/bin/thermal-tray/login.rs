// Current-user only. A legacy Startup shortcut or a Run value that belongs
// to a different executable is never overwritten or silently removed.
use windows_sys::Win32::System::Registry as registry;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoginStatus {
    Off,
    On,
    Shortcut,
    Other,
}
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const START_NAME: &str = "ThermalPurifier";
fn startup_command() -> Option<String> {
    let path = env::current_exe().ok()?;
    let path = path.to_str()?;
    let cmd = format!("\"{path}\" --hidden");
    (cmd.encode_utf16().count() < 260).then_some(cmd)
}
fn login_status() -> LoginStatus {
    if let Some(dir) = env::var_os("APPDATA") {
        let link = PathBuf::from(dir)
            .join(r"Microsoft\Windows\Start Menu\Programs\Startup\ThermalPurifier.lnk");
        if link.is_file() {
            return LoginStatus::Shortcut;
        }
    }
    let mut command = [0u16; 512];
    let mut size = std::mem::size_of_val(&command) as u32;
    let rc = unsafe {
        registry::RegGetValueW(
            registry::HKEY_CURRENT_USER,
            wide(RUN_KEY).as_ptr(),
            wide(START_NAME).as_ptr(),
            registry::RRF_RT_REG_SZ,
            null_mut(),
            command.as_mut_ptr().cast(),
            &mut size,
        )
    };
    match rc {
        windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND => LoginStatus::Off,
        0 if size >= 2 && size as usize <= std::mem::size_of_val(&command) => {
            let v = String::from_utf16_lossy(&command[..(size / 2 - 1) as usize]);
            if startup_command().is_some_and(|cmd| cmd == v) {
                LoginStatus::On
            } else {
                LoginStatus::Other
            }
        }
        _ => LoginStatus::Other,
    }
}
fn set_login(enable: bool) -> Result<LoginStatus, &'static str> {
    match (login_status(), enable) {
        (LoginStatus::Off, true) | (LoginStatus::On, false) => {}
        _ => return Err("启动项已变化，保留原有启动方式。"),
    }
    let cmd = wide(&startup_command().ok_or("程序路径过长，无法设置启动项。")?);
    let mut key = null_mut();
    unsafe {
        if registry::RegOpenKeyExW(
            registry::HKEY_CURRENT_USER,
            wide(RUN_KEY).as_ptr(),
            0,
            registry::KEY_SET_VALUE,
            &mut key,
        ) != 0
        {
            return Err("无法访问此用户的启动设置。");
        }
        let result = if enable {
            registry::RegSetValueExW(
                key,
                wide(START_NAME).as_ptr(),
                0,
                registry::REG_SZ,
                cmd.as_ptr().cast(),
                (cmd.len() * 2) as u32,
            )
        } else {
            registry::RegDeleteValueW(key, wide(START_NAME).as_ptr())
        };
        registry::RegCloseKey(key);
        if result != 0 {
            return Err("无法更新此用户的启动项。");
        }
    }
    let actual = login_status();
    if actual
        != if enable {
            LoginStatus::On
        } else {
            LoginStatus::Off
        }
    {
        return Err("请在 Windows 启动应用列表中核对状态。");
    }
    Ok(actual)
}
