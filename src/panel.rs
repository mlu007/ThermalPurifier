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

#[derive(Debug, Copy, Clone, Eq, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Control {
    gear_version: Option<u8>,
    pub(crate) paused: bool,
    recover_off: bool,
    pub manual_level: Option<u8>,
    thresholds: Option<SavedThresholds>,
    cpu_up: Option<[u8; 4]>,
    fan_max: Option<u8>,
    poll_seconds: Option<u64>,
}
pub const GEAR_VERSION: u8 = 2;
pub const DEFAULT_FAN_MAX: u8 = 4;

impl Default for Control {
    fn default() -> Self {
        Self {
            gear_version: None,
            paused: false,
            recover_off: true,
            manual_level: None,
            thresholds: None,
            cpu_up: None,
            fan_max: None,
            poll_seconds: None,
        }
    }
}

impl Control {
    fn normalize(mut self, defaults: Rules) -> Option<Self> {
        if self.gear_version.is_none() {
            // Old installations stored actual Favorite levels in manual_level and
            // used fan_max as the fifth button, not as a cap. Preserve the old
            // manual button position while adopting the new native 0..=4 cap.
            let old_max = self.fan_max.unwrap_or(7);
            self.manual_level = match self.manual_level {
                Some(2) => Some(0),
                Some(4) => Some(1),
                Some(5) => Some(2),
                Some(6) => Some(3),
                Some(n) if (7..=17).contains(&n) && n <= old_max => Some(4),
                Some(_) => return None,
                None => None,
            };
            self.gear_version = Some(GEAR_VERSION);
            self.fan_max = Some(DEFAULT_FAN_MAX);
        }
        (self.gear_version == Some(GEAR_VERSION)
            && self.fan_max() <= DEFAULT_FAN_MAX
            && self.poll_seconds.is_none_or(|n| (2..=300).contains(&n))
            && (self.manual_level.is_none() || self.manual().is_some())
            && valid_thresholds(self.thresholds(defaults).up)
            && valid_thresholds(self.cpu_up()))
        .then_some(self)
    }
    pub fn recover_off(self) -> bool {
        self.recover_off
    }

    pub fn thresholds(self, defaults: Rules) -> Thresholds {
        match self.thresholds {
            Some(SavedThresholds::Five(t)) => t,
            _ => Thresholds { up: defaults.up },
        }
    }
    pub fn interval(self, fallback: u64) -> u64 {
        self.poll_seconds.unwrap_or(fallback)
    }
    pub fn cpu_up(self) -> [u8; 4] {
        self.cpu_up.unwrap_or(CPU_UP)
    }
    pub fn fan_max(self) -> u8 {
        self.fan_max.unwrap_or(DEFAULT_FAN_MAX)
    }
    pub fn manual(self) -> Option<u8> {
        self.manual_level.filter(|&n| n <= self.fan_max())
    }
    pub fn target(self, auto: Band) -> u8 {
        self.manual()
            .unwrap_or_else(|| auto.level().min(self.fan_max()))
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
    pub sample_seq: u64,
    pub fan_max: u8,
    pub recover_off: bool,
    pub device_check_seconds: u64,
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
        let next = std::fs::File::open(self.path.join(crate::CONTROL_FILE))
            .or_else(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    std::fs::File::open(self.path.join("control.json"))
                } else {
                    Err(e)
                }
            })
            .and_then(|file| file.take(2049).read_to_end(&mut data))
            .ok()
            .filter(|&len| len <= 2048)
            .and_then(|_| serde_json::from_slice::<Control>(&data).ok())
            .and_then(|c| c.normalize(rules));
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
    let mut applied = Band::LOW.level();
    let demo = [
        48, 52, 55, 57, 59, 65, 69, 73, 76, 78, 80, 86, 87, 88, 88, 88, 84, 82, 78, 78, 76, 64, 60,
        54, 49, 48, 47, 46,
    ];
    for (seq, t) in demo.into_iter().cycle().enumerate() {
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
        let target = c.target(auto);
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
            poll_seconds: c.interval(1),
            power: Some(true),
            mode: Some("favorite"),
            level: Some(applied),
            target_level: target,
            sample_seq: seq as u64 + 1,
            manual_level: c.manual_level,
            fan_max: c.fan_max(),
            recover_off: c.recover_off(),
            device_check_seconds: crate::guard::CHECK_INTERVAL.as_secs(),
            paused: c.paused,
            thresholds: c.thresholds(rules),
            cpu_up: c.cpu_up(),
            sensor_error: None,
            device_error: None,
            control_error: panel.invalid,
            expires: expires(c.interval(1) + 4),
        })?;
        signal.wait(Duration::from_secs(c.interval(1)));
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_gears_are_direct_and_the_cap_limits_auto_and_manual() {
        for level in 0..=4 {
            let band = Band::for_level(level).unwrap();
            assert_eq!(Control::default().target(band), level);
            for cap in 0..=4 {
                let control = Control {
                    fan_max: Some(cap),
                    ..Control::default()
                };
                assert_eq!(control.target(band), level.min(cap));
                let manual = Control {
                    manual_level: Some(level),
                    ..control
                };
                assert_eq!(manual.manual(), (level <= cap).then_some(level));
            }
        }
    }

    #[test]
    fn saved_controls_migrate_legacy_favorite_values_but_preserve_native_gears() {
        let rules = Config::default().rules();
        for (old, expected) in [(2, 0), (4, 1), (5, 2), (6, 3), (7, 4), (12, 4)] {
            let old: Control = serde_json::from_value(serde_json::json!({
                "manual_level":old, "fan_max":12, "paused":true, "poll_seconds":55
            }))
            .unwrap();
            let c = old.normalize(rules).unwrap();
            assert_eq!(
                (c.manual(), c.fan_max(), c.paused, c.interval(10)),
                (Some(expected), 4, true, 55)
            );
            assert!(c.recover_off());
        }
        for gear in 0..=4 {
            let new: Control = serde_json::from_value(serde_json::json!({
                "gear_version":2, "manual_level":gear, "fan_max":gear,"recover_off":false
            }))
            .unwrap();
            let c = new.normalize(rules).unwrap();
            assert_eq!(c.manual(), Some(gear));
            assert_eq!(c.fan_max(), gear);
            assert!(!c.recover_off());
        }
        let invalid: Control = serde_json::from_str(r#"{"gear_version":5}"#).unwrap();
        assert!(invalid.normalize(rules).is_none());
    }
    #[test]
    fn native_settings_override_but_do_not_modify_legacy_profile() {
        let rules = Config::default().rules();
        let path =
            std::env::temp_dir().join(format!("thermal-native-migrate-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let mut p = Panel::new(&path);
        let mut policy = Policy::new(rules);
        let old = path.join("control.json");
        let original = r#"{"paused":true,"manual_level":5}"#;
        std::fs::write(&old, original).unwrap();
        p.update(rules, &mut policy);
        assert_eq!(p.control.manual(), Some(2));
        assert!(p.control.paused);
        std::fs::write(
            path.join(crate::CONTROL_FILE),
            r#"{"gear_version":2,"manual_level":0,"fan_max":1}"#,
        )
        .unwrap();
        p.update(rules, &mut policy);
        assert_eq!(p.control.manual(), Some(0));
        assert_eq!(p.control.fan_max(), 1);
        assert!(!p.control.paused);
        assert_eq!(std::fs::read_to_string(&old).unwrap(), original);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn validates_controls_without_losing_last_good_state() {
        let rules = Config::default().rules();
        let path = std::env::temp_dir().join(format!("thermal-five-test-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let mut p = Panel::new(&path);
        let mut policy = Policy::new(rules);
        for (text, invalid, paused, manual) in [
            (r#"{"paused":true,"manual_level":5}"#, false, true, Some(2)),
            (r#"{"paused":false,"manual_level":11}"#, true, true, Some(2)),
            (
                r#"{"paused":false,"thresholds":{"up":[55,57,75,85]}}"#,
                true,
                true,
                Some(2),
            ),
            (r#"{"paused":false"#, true, true, Some(2)),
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
