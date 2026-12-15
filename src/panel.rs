//! Typed local control channel. Only the installing user can write control.json.
use crate::{
    config::Config,
    policy::{Band, Policy, Rules},
    thresholds::{valid_thresholds, CPU_UP},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Copy, Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Thresholds {
    pub up: [u8; 4],
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyThresholds {
    medium_up: u8,
    high_up: u8,
    medium_down: u8,
    high_down: u8,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Deserialize)]
#[serde(untagged)]
enum SavedThresholds {
    Five(Thresholds),
    Legacy(LegacyThresholds),
}

#[derive(Debug, Copy, Clone, Default, Eq, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Control {
    pub paused: bool,
    pub manual_level: Option<u8>,
    thresholds: Option<SavedThresholds>,
    cpu_up: Option<[u8; 4]>,
}
impl Control {
    pub fn thresholds(self, defaults: Rules) -> Thresholds {
        match self.thresholds {
            Some(SavedThresholds::Five(t)) => t,
            _ => Thresholds { up: defaults.up },
        }
    }
    pub fn cpu_up(self) -> [u8; 4] {
        self.cpu_up.unwrap_or(CPU_UP)
    }
    pub fn manual(self) -> Option<Band> {
        self.manual_level.and_then(Band::for_level)
    }
}

#[derive(Serialize)]
pub struct Status<'a> {
    pub demo: bool,
    pub live: bool,
    pub temp: Option<u8>,
    pub cpu_temp: Option<u8>,
    pub cpu_source: Option<&'a str>,
    pub power: Option<bool>,
    pub mode: Option<&'a str>,
    pub level: Option<u8>,
    pub target_level: u8,
    pub manual_level: Option<u8>,
    pub paused: bool,
    pub thresholds: Thresholds,
    pub cpu_up: [u8; 4],
    pub sensor_error: Option<&'a str>,
    pub device_error: Option<&'a str>,
    pub control_error: bool,
    pub expires: u64,
    pub argus_enabled: bool,
    pub poll_seconds: u64,
}
pub struct Panel {
    path: PathBuf,
    pub control: Control,
    pub invalid: bool,
}
impl Panel {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.into(),
            control: Control {
                paused: true,
                ..Control::default()
            },
            invalid: false,
        }
    }
    pub fn update(&mut self, rules: Rules, policy: &mut Policy) {
        let mut data = Vec::new();
        let next = std::fs::File::open(self.path.join("control.json"))
            .and_then(|file| file.take(2049).read_to_end(&mut data))
            .ok()
            .filter(|&len| len <= 2048)
            .and_then(|_| serde_json::from_slice::<Control>(&data).ok())
            .filter(|c| {
                (c.manual_level.is_none() || c.manual().is_some())
                    && valid_thresholds(c.thresholds(rules).up)
                    && valid_thresholds(c.cpu_up())
            });
        self.invalid = next.is_none();
        if let Some(c) = next {
            if self.control.thresholds(rules) != c.thresholds(rules) {
                policy.reconfigure(Rules {
                    up: c.thresholds(rules).up,
                    ..rules
                });
            }
            self.control = c;
        }
    }
    pub fn publish(&self, status: Status<'_>) -> Result<(), String> {
        let bytes = serde_json::to_vec(&status).map_err(|_| "cannot encode panel status")?;
        OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(self.path.join("status.json"))
            .and_then(|mut f| f.write_all(&bytes))
            .map_err(|_| "cannot write panel status".to_owned())
    }
}
pub fn expires(seconds: u64) -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .saturating_add(seconds)
}
pub fn demo(path: &Path) -> Result<(), String> {
    demo_until(path, &crate::Monitor::continuous())
}
pub(crate) fn demo_until(path: &Path, signal: &crate::Monitor) -> Result<(), String> {
    let rules = Config::default().rules();
    let mut policy = Policy::new(rules);
    let mut panel = Panel::new(path);
    let mut applied = Band::LOW;
    let demo = [
        48, 52, 55, 57, 59, 65, 69, 73, 76, 78, 80, 86, 87, 88, 88, 88, 84, 82, 78, 78, 76, 64, 60,
        54, 49, 48, 47, 46,
    ];
    for t in demo.into_iter().cycle() {
        if signal.stopped() {
            break;
        }
        panel.update(rules, &mut policy);
        let c = panel.control;
        let auto = policy.sample(if c.paused || c.manual().is_some() {
            None
        } else {
            Some(t)
        });
        let target = c.manual().unwrap_or(auto);
        if !c.paused {
            applied = target;
        }
        panel.publish(Status {
            demo: true,
            live: false,
            temp: Some(t),
            cpu_temp: Some(t.saturating_add(7)),
            cpu_source: Some("Demo"),
            argus_enabled: false,
            poll_seconds: 1,
            power: Some(true),
            mode: Some("favorite"),
            level: Some(applied.level()),
            target_level: target.level(),
            manual_level: c.manual_level,
            paused: c.paused,
            thresholds: c.thresholds(rules),
            cpu_up: c.cpu_up(),
            sensor_error: None,
            device_error: None,
            control_error: panel.invalid,
            expires: expires(4),
        })?;
        signal.wait(Duration::from_millis(1000));
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_controls_without_losing_last_good_state() {
        let rules = Config::default().rules();
        let path = std::env::temp_dir().join(format!("thermal-five-test-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let mut p = Panel::new(&path);
        let mut policy = Policy::new(rules);
        for (text, invalid, paused, manual) in [
            (r#"{"paused":true,"manual_level":5}"#, false, true, Some(5)),
            (r#"{"paused":false,"manual_level":11}"#, true, true, Some(5)),
            (
                r#"{"paused":false,"thresholds":{"up":[55,57,75,85]}}"#,
                true,
                true,
                Some(5),
            ),
            (r#"{"paused":false"#, true, true, Some(5)),
            (
                r#"{"paused":false,"thresholds":{"medium_up":65,"high_up":78,"medium_down":60,"high_down":73}}"#,
                false,
                false,
                None,
            ),
            (
                r#"{"paused":false,"thresholds":{"up":[52,62,72,85]}}"#,
                false,
                false,
                None,
            ),
        ] {
            std::fs::write(path.join("control.json"), text).unwrap();
            p.update(rules, &mut policy);
            assert_eq!(
                (p.invalid, p.control.paused, p.control.manual_level),
                (invalid, paused, manual)
            );
        }
        assert_eq!(p.control.thresholds(rules).up, [52, 62, 72, 85]);
        assert_eq!(p.control.cpu_up(), CPU_UP);
        for (cpu, expected, invalid) in [
            ([70, 80, 90, 100], [70, 80, 90, 100], false),
            ([70, 71, 90, 100], [70, 80, 90, 100], true),
        ] {
            let request =
                serde_json::json!({"paused":false,"thresholds":{"up":[52,62,72,85]},"cpu_up":cpu});
            std::fs::write(path.join("control.json"), request.to_string()).unwrap();
            p.update(rules, &mut policy);
            assert_eq!(p.invalid, invalid);
            assert_eq!(p.control.cpu_up(), expected);
            assert_eq!(p.control.thresholds(rules).up, [52, 62, 72, 85]);
        }
        std::fs::remove_dir_all(path).unwrap();
    }
}
