//! Current-user profile; installing or moving the executable does not change it.
use crate::{config::Config, lan::Lan};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

pub fn root() -> Result<PathBuf, String> {
    std::env::var_os("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("ThermalPurifier"))
        .ok_or_else(|| "找不到当前 Windows 用户的本地资料目录".into())
}

fn put_if_missing(path: &Path, content: &[u8]) -> io::Result<()> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => file.write_all(content),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

pub fn prepare_panel(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path)
        .and_then(|_| put_if_missing(&path.join("control.json"), b"{\"paused\":false}"))
        .and_then(|_| put_if_missing(&path.join("status.json"), b"{}"))
        .map_err(|_| "无法打开当前用户的温控设置".into())
}

fn unique() -> Result<String, String> {
    let mut bytes = [0u8; 12];
    getrandom::getrandom(&mut bytes).map_err(|_| "无法生成保存编号".to_owned())?;
    Ok(bytes.iter().map(|x| format!("{x:02x}")).collect())
}

fn atomic_config(path: &Path, data: &[u8]) -> Result<(), String> {
    let temp = path.with_extension(format!("{}.pending", unique()?));
    let result = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        if unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|_| "无法保存设备设置，旧配对未更改".into())
}

pub fn save_device(path: &Path, ip: &str, new_token: &str) -> Result<(), String> {
    let mut config = match Config::read(path) {
        Ok(c) => c,
        Err(_) if !path.exists() => Config {
            open_on_start: false,
            ..Config::default()
        },
        Err(_) => return Err("原设置文件无法读取；为避免覆盖，未保存".into()),
    };
    let new_token = new_token.trim();
    let saved;
    let token = if new_token.is_empty() {
        saved = config
            .read_token(path)
            .map_err(|_| "没有可复用的本地令牌，请填设备令牌")?;
        saved.as_str()
    } else {
        new_token
    };
    let device = Lan::new(ip, token)?;
    // No device writes and no profile changes until authenticated read succeeds.
    device.probe()?;
    config.ip = ip.trim().into();
    config.live = true;
    let new_file = if new_token.is_empty() {
        None
    } else {
        config.token_file = PathBuf::from(format!("token-{}.txt", unique()?));
        Some(Config::resolve(path, &config.token_file))
    };
    let content = toml::to_string(&config).map_err(|_| "无法生成设备设置")?;
    if let Some(file) = &new_file {
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(file)
            .map_err(|_| "无法创建本地令牌文件")?;
        if output
            .write_all(token.as_bytes())
            .and_then(|_| output.sync_all())
            .is_err()
        {
            drop(output);
            let _ = fs::remove_file(file);
            return Err("无法保存本地令牌，旧配对未更改".into());
        }
    }
    if let Err(e) = atomic_config(path, content.as_bytes()) {
        if let Some(file) = &new_file {
            let _ = fs::remove_file(file);
        }
        return Err(e);
    }
    Ok(())
}
