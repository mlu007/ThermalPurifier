use crate::{policy::Rules, thresholds::DEFAULT_UP};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    net::Ipv4Addr,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub live: bool,
    pub ip: String,
    pub token_file: PathBuf,
    pub log_file: Option<PathBuf>,
    pub gpu_index: u32,
    pub poll_seconds: u64,
    pub medium_up: u8,
    pub high_up: u8,
    pub medium_down: u8,
    pub high_down: u8,
    pub up_samples: u16,
    pub down_samples: u16,
    pub medium_level: u8,
    pub high_level: u8,
    pub open_on_start: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            live: false,
            ip: String::new(),
            token_file: "token.txt".into(),
            log_file: None,
            gpu_index: 0,
            poll_seconds: 10,
            medium_up: 65,
            high_up: 78,
            medium_down: 60,
            high_down: 73,
            up_samples: 3,
            down_samples: 9,
            medium_level: 6,
            high_level: 11,
            open_on_start: true,
        }
    }
}

impl Config {
    pub fn read(path: &Path) -> Result<Self, String> {
        let content = fs::read_to_string(path).map_err(|e| format!("cannot read config: {e}"))?;
        // The config is non-secret; still avoid echoing it in case a token was pasted there.
        let settings: Self = toml::from_str(&content)
            .map_err(|_| "invalid TOML or unknown setting; check config.example.toml".to_owned())?;
        settings.validate()?;
        Ok(settings)
    }
    fn validate(&self) -> Result<(), String> {
        if !(2..=300).contains(&self.poll_seconds)
            || !(1..=360).contains(&self.up_samples)
            || !(1..=360).contains(&self.down_samples)
            || self.medium_down >= self.medium_up
            || self.medium_up > self.high_down
            || self.high_down >= self.high_up
            || self.high_up > 110
            || self.medium_level >= self.high_level
            || self.high_level > 17
        {
            return Err(
                "invalid thresholds, durations or favorite levels; check config.example.toml"
                    .into(),
            );
        }
        if self.live && !self.ip.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_private()) {
            return Err("live requires one RFC1918 private IPv4 address".into());
        }
        Ok(())
    }
    pub fn rules(&self) -> Rules {
        Rules {
            up: DEFAULT_UP,
            up_samples: self.up_samples,
            down_samples: self.down_samples,
        }
    }
    pub fn read_token(&self, config_path: &Path) -> Result<Zeroizing<String>, String> {
        let file = Self::resolve(config_path, &self.token_file);
        let raw =
            Zeroizing::new(fs::read(&file).map_err(|_| {
                "cannot read token file; check local file and permissions".to_owned()
            })?);
        #[cfg(windows)]
        let raw = if self
            .token_file
            .extension()
            .is_some_and(|ext| ext == "dpapi")
        {
            crate::app_profile::decode_token(&raw)?
        } else {
            raw
        };
        let token = std::str::from_utf8(&raw).map_err(|_| "invalid token file".to_owned())?;
        let hex = token.trim();
        if hex.len() != 32 || !hex.bytes().all(|x| x.is_ascii_hexdigit()) {
            return Err("token file must contain exactly 32 hexadecimal characters".into());
        }
        Ok(Zeroizing::new(hex.to_owned()))
    }
    pub fn resolve(config_path: &Path, local_path: &Path) -> PathBuf {
        config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(local_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_needs_private_address_and_ordered_settings() {
        let mut c = Config {
            live: true,
            ..Config::default()
        };
        assert!(c.validate().is_err());
        c.ip = "192.168.1.20".into();
        assert!(c.validate().is_ok());
        c.high_up = 60;
        assert!(c.validate().is_err());
    }
}
