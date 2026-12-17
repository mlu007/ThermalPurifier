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
        config.token_file = PathBuf::from(format!("token-{}.dpapi", unique()?));
        Some(Config::resolve(path, &config.token_file))
    };
    let content = toml::to_string(&config).map_err(|_| "无法生成设备设置")?;
    if let Some(file) = &new_file {
        let encrypted = protect_token(token.as_bytes(), false)?;
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(file)
            .map_err(|_| "无法创建本地令牌文件")?;
        if output
            .write_all(&encrypted)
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

pub fn set_open_on_start(path: &Path, enabled: bool) -> Result<(), String> {
    let mut cfg = Config::read(path)?;
    if !cfg.live {
        return Err("请先验证净化器，再设置联动。".into());
    }
    cfg.open_on_start = enabled;
    let data = toml::to_string(&cfg).map_err(|_| "无法保存联动选项")?;
    atomic_config(path, data.as_bytes())
}
pub fn set_cpu(panel: &Path, enabled: bool) -> Result<(), String> {
    let file = panel.join("cpu-source.txt");
    atomic_config(&file, if enabled { b"native" } else { b"independent" })
}
/// Keep an existing user's on/off preference across the backend change.
pub fn cpu_enabled(panel: &Path, default_enabled: bool) -> bool {
    match fs::read(panel.join("cpu-source.txt")) {
        Ok(v) => v == b"native" || v == b"argus",
        Err(ref e) if e.kind() == io::ErrorKind::NotFound => default_enabled,
        Err(_) => false,
    }
}

/// Control updates must not expose truncated JSON to the monitoring thread.
pub fn store_control(panel: &Path, bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.len() <= 2048
        && atomic_config(&panel.join(crate::CONTROL_FILE), bytes).is_ok()
}

/// Windows DPAPI binds newly entered device secrets to the current logon.
/// Keep old files readable without migrating or deleting them on application launch.
fn protect_token(input: &[u8], decrypt: bool) -> Result<zeroize::Zeroizing<Vec<u8>>, String> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    };
    use zeroize::{Zeroize, Zeroizing};
    if input.is_empty() || input.len() > 16384 {
        return Err("设备令牌长度不正确。".into());
    }
    let src = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut dst = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // No CRYPTPROTECT_LOCAL_MACHINE. DPAPI memory is wiped before LocalFree.
    unsafe {
        let ok = if decrypt {
            CryptUnprotectData(
                &src,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut dst,
            )
        } else {
            CryptProtectData(
                &src,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut dst,
            )
        };
        if ok == 0 || dst.pbData.is_null() {
            return Err("Windows 无法保护或读取此用户的配对。".into());
        }
        let bytes = std::slice::from_raw_parts_mut(dst.pbData, dst.cbData as usize);
        let saved = Zeroizing::new(bytes.to_vec());
        bytes.zeroize();
        LocalFree(dst.pbData.cast());
        Ok(saved)
    }
}
pub(crate) fn decode_token(input: &[u8]) -> Result<zeroize::Zeroizing<Vec<u8>>, String> {
    protect_token(input, true)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_by_default_preserve_legacy_pair_and_explicit_override() {
        let path = std::env::temp_dir().join(format!("tp-prefs-{}", unique().unwrap()));
        prepare_panel(&path).unwrap();
        assert!(!cpu_enabled(&path, false));
        assert!(cpu_enabled(&path, true));
        set_cpu(&path, false).unwrap();
        assert!(!cpu_enabled(&path, true));
        set_cpu(&path, true).unwrap();
        assert!(cpu_enabled(&path, false));
        assert!(store_control(&path, b"{\"paused\":true}"));
        assert_eq!(
            fs::read(path.join(crate::CONTROL_FILE)).unwrap(),
            b"{\"paused\":true}"
        );
        let file = path.join("config.toml");
        fs::write(&file,"live = true\nip = '192.168.1.3'\nopen_on_start = false\ngpu_index = 7\ntoken_file = 'saved.txt'\n").unwrap();
        set_open_on_start(&file, true).unwrap();
        let cfg = Config::read(&file).unwrap();
        assert!(cfg.open_on_start && cfg.live);
        assert_eq!(cfg.gpu_index, 7);
        assert_eq!(cfg.token_file, PathBuf::from("saved.txt"));
        for file in [
            "config.toml",
            "control.json",
            crate::CONTROL_FILE,
            "status.json",
            "cpu-source.txt",
        ] {
            fs::remove_file(path.join(file)).unwrap();
        }
        fs::remove_dir(path).unwrap();
    }
    #[test]
    fn new_pair_encrypted_legacy_plaintext_unchanged() {
        let path = std::env::temp_dir().join(format!("tp-secret-{}", unique().unwrap()));
        fs::create_dir(&path).unwrap();
        let dummy = b"abcdef0123456789abcdef0123456789";
        let blob = protect_token(dummy, false).unwrap();
        assert_ne!(blob.as_slice(), dummy);
        let mut cfg = Config {
            token_file: "example.dpapi".into(),
            ..Config::default()
        };
        let conf = path.join("config.toml");
        fs::write(path.join("example.dpapi"), &blob).unwrap();
        assert_eq!(cfg.read_token(&conf).unwrap().as_bytes(), dummy);
        assert!(decode_token(&blob[..blob.len() / 2]).is_err());
        cfg.token_file = "previous.txt".into();
        fs::write(path.join("previous.txt"), dummy).unwrap();
        assert_eq!(cfg.read_token(&conf).unwrap().as_bytes(), dummy);
        assert_eq!(fs::read(path.join("previous.txt")).unwrap(), dummy);
        fs::remove_file(path.join("previous.txt")).unwrap();
        fs::remove_file(path.join("example.dpapi")).unwrap();
        fs::remove_dir(path).unwrap();
    }
}
