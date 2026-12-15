use std::{
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[cfg(windows)]
fn nvidia_smi() -> Result<PathBuf, String> {
    // These Windows locations are protected by default. Never run a PATH/CWD executable.
    let root = std::env::var_os("SystemRoot").ok_or("SystemRoot missing")?;
    let system = PathBuf::from(root).join("System32");
    let built_in = system.join("nvidia-smi.exe");
    if built_in.is_file() {
        return Ok(built_in);
    }
    if let Some(programs) = std::env::var_os("ProgramFiles") {
        let vendor = PathBuf::from(programs)
            .join("NVIDIA Corporation")
            .join("NVSMI")
            .join("nvidia-smi.exe");
        if vendor.is_file() {
            return Ok(vendor);
        }
    }
    let drivers = system.join("DriverStore").join("FileRepository");
    let mut candidates = Vec::new();
    if let Ok(entries) = std::fs::read_dir(drivers) {
        for entry in entries.flatten() {
            let n = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if n.starts_with("nv") && n.contains(".inf_amd64_") {
                let binary = entry.path().join("nvidia-smi.exe");
                if binary.is_file() {
                    let time = binary.metadata().and_then(|m| m.modified()).ok();
                    candidates.push((time, binary));
                }
            }
        }
    }
    candidates.sort();
    candidates
        .pop()
        .map(|(_, p)| p)
        .ok_or_else(|| "nvidia-smi.exe not found in system driver locations".into())
}

#[cfg(not(windows))]
fn nvidia_smi() -> Result<PathBuf, String> {
    Ok("nvidia-smi".into())
}

pub fn read(index: u32) -> Result<u8, String> {
    let mut cmd = Command::new(nvidia_smi()?);
    cmd.args([
        "--query-gpu=temperature.gpu",
        "--format=csv,noheader,nounits",
        "-i",
        &index.to_string(),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = cmd
        .spawn()
        .map_err(|_| "could not launch nvidia-smi".to_owned())?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let out = child
                    .wait_with_output()
                    .map_err(|_| "could not read GPU temperature")?;
                return parse(&String::from_utf8_lossy(&out.stdout));
            }
            Ok(Some(_)) => return Err("nvidia-smi could not read selected GPU".into()),
            Ok(None) if start.elapsed() < Duration::from_secs(4) => {
                thread::sleep(Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("GPU sensor timed out or failed".into());
            }
        }
    }
}

fn parse(value: &str) -> Result<u8, String> {
    value
        .trim()
        .parse::<u8>()
        .ok()
        .filter(|t| (1..=125).contains(t))
        .ok_or_else(|| "no valid GPU temperature".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_one_gpu_temperature_only() {
        assert_eq!(parse(" 72\r\n").unwrap(), 72);
        for reading in ["N/A", "0", "126", "85\n88", ""] {
            assert!(parse(reading).is_err());
        }
    }
}
