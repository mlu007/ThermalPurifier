#[cfg(test)]
use crate::thresholds::{valid_thresholds, DEFAULT_UP};
use crate::thresholds::{CPU_UP, HYSTERESIS};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Band(usize);

pub const LEVELS: [u8; 5] = [0, 1, 2, 3, 4];
impl Band {
    pub const LOW: Self = Self(0);
    pub fn level(self) -> u8 {
        LEVELS[self.0]
    }
    #[cfg(test)]
    pub fn for_level(level: u8) -> Option<Self> {
        LEVELS.iter().position(|value| *value == level).map(Self)
    }
}

#[derive(Debug, Copy, Clone)]
pub struct Rules {
    pub up: [u8; 4],
    pub up_samples: u16,
    pub down_samples: u16,
}

pub struct Policy {
    rules: Rules,
    selected: Band,
    pending: Option<(Band, u16)>,
}

impl Policy {
    pub fn new(rules: Rules) -> Self {
        Self {
            rules,
            selected: Band::LOW,
            pending: None,
        }
    }
    pub fn reconfigure(&mut self, rules: Rules) {
        self.rules = rules;
        self.pending = None;
    }
    pub fn sample(&mut self, temperature: Option<u8>) -> Band {
        let Some(t) = temperature else {
            self.pending = None;
            return self.selected;
        };
        let i = self.selected.0;
        let (target, needed) = if i < self.rules.up.len() && t >= self.rules.up[i] {
            (Band(i + 1), self.rules.up_samples)
        } else if i > 0 && t <= self.rules.up[i - 1] - HYSTERESIS {
            (Band(i - 1), self.rules.down_samples)
        } else {
            self.pending = None;
            return self.selected;
        };
        let count = match self.pending {
            Some((b, n)) if b == target => n.saturating_add(1),
            _ => 1,
        };
        if count >= needed {
            self.selected = target;
            self.pending = None;
        } else {
            self.pending = Some((target, count));
        }
        self.selected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn controller() -> Policy {
        Policy::new(Rules {
            up: DEFAULT_UP,
            up_samples: 3,
            down_samples: 9,
        })
    }
    #[test]
    fn five_favorite_levels_and_no_native_auto() {
        let mut p = controller();
        let rising: Vec<_> = (0..13).map(|_| p.sample(Some(90)).level()).collect();
        assert_eq!(rising, [0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4]);
        for level in [3, 2, 1, 0] {
            for _ in 0..8 {
                assert_ne!(p.sample(Some(39)).level(), level);
            }
            assert_eq!(p.sample(Some(39)).level(), level);
        }
    }
    #[test]
    fn hysteresis_and_missing_sample_keep_previous_gear() {
        let mut p = controller();
        p.sample(Some(55));
        p.sample(Some(60));
        assert_eq!(p.sample(None).level(), 0);
        assert_eq!(p.sample(Some(56)).level(), 0);
        p.sample(Some(56));
        assert_eq!(p.sample(Some(56)).level(), 1);
        for _ in 0..12 {
            assert_eq!(p.sample(Some(51)).level(), 1);
        }
    }
    #[test]
    fn invalid_level_or_threshold_rejected() {
        assert!(valid_thresholds(DEFAULT_UP));
        assert!(!valid_thresholds([55, 56, 75, 85]));
        assert_eq!(Band::for_level(4).unwrap().level(), 4);
        assert!(Band::for_level(11).is_none());
    }
}

/// Per-sensor hysteresis. CPU can jump directly to the corresponding tier
/// after continuous samples, rather than taking several up-stage delays.
pub struct CpuPolicy {
    up: [u8; 4],
    band: Band,
    next: Option<(Band, u16)>,
    missing: u8,
    ever_read: bool,
    up_samples: u16,
    down_samples: u16,
}
impl CpuPolicy {
    pub fn new(up_samples: u16, down_samples: u16) -> Self {
        Self {
            up: CPU_UP,
            band: Band::LOW,
            next: None,
            missing: 0,
            ever_read: false,
            up_samples,
            down_samples,
        }
    }
    pub fn set_thresholds(&mut self, up: [u8; 4]) {
        if self.up != up {
            self.up = up;
            self.reset_filter();
        }
    }
    pub fn reset_filter(&mut self) {
        self.next = None;
    }
    pub fn selected(&self) -> Option<Band> {
        self.ever_read.then_some(self.band)
    }
    pub fn sample(&mut self, value: Option<u8>) -> Option<Band> {
        let Some(t) = value else {
            self.next = None;
            self.missing = self.missing.saturating_add(1);
            if self.missing >= 3 {
                self.ever_read = false;
                self.band = Band::LOW;
            }
            return self.ever_read.then_some(self.band);
        };
        self.ever_read = true;
        self.missing = 0;
        let hotter = self.up.iter().filter(|&&x| t >= x).count();
        let cooler = self.up.iter().filter(|&&x| t > x - HYSTERESIS).count();
        let (candidate, wait) = if hotter > self.band.0 {
            (Band(hotter), self.up_samples)
        } else if cooler < self.band.0 {
            (Band(cooler), self.down_samples)
        } else {
            self.next = None;
            return Some(self.band);
        };
        let n = match self.next {
            Some((prior, n)) if prior == candidate => n.saturating_add(1),
            _ => 1,
        };
        if n >= wait {
            self.band = candidate;
            self.next = None;
        } else {
            self.next = Some((candidate, n));
        }
        Some(self.band)
    }
}
pub fn combine(gpu: Band, cpu: Option<Band>) -> Band {
    cpu.filter(|v| v.level() > gpu.level()).unwrap_or(gpu)
}

#[cfg(test)]
mod cpu_tests {
    use super::*;
    #[test]
    fn requested_boundaries_and_competing_gpu() {
        for (temp, expected) in [
            (74, 0),
            (75, 1),
            (84, 1),
            (85, 2),
            (94, 2),
            (95, 3),
            (99, 3),
            (100, 4),
        ] {
            let mut c = CpuPolicy::new(1, 1);
            assert_eq!(c.sample(Some(temp)).unwrap().level(), expected);
        }
        assert_eq!(
            combine(Band::for_level(2).unwrap(), Band::for_level(4)).level(),
            4
        );
        assert_eq!(
            combine(Band::for_level(3).unwrap(), Band::for_level(1)).level(),
            3
        );
    }
    #[test]
    fn custom_thresholds_preserve_hysteresis_and_clear_pending() {
        let mut c = CpuPolicy::new(2, 1);
        assert_eq!(c.sample(Some(80)).unwrap().level(), 0);
        c.set_thresholds([76, 86, 96, 101]);
        assert_eq!(c.sample(Some(80)).unwrap().level(), 0);
        c.set_thresholds([76, 86, 96, 101]);
        assert_eq!(c.sample(Some(80)).unwrap().level(), 1);
        assert_eq!(c.sample(Some(72)).unwrap().level(), 1);
        assert_eq!(c.sample(Some(71)).unwrap().level(), 0);
    }
    #[test]
    fn hold_on_noise_then_expire_an_unavailable_sensor() {
        let mut c = CpuPolicy::new(2, 3);
        assert_eq!(c.sample(None), None);
        assert_eq!(c.sample(Some(100)).unwrap().level(), 0);
        assert_eq!(c.sample(Some(100)).unwrap().level(), 4);
        assert_eq!(c.sample(Some(96)).unwrap().level(), 4);
        assert_eq!(c.sample(Some(95)).unwrap().level(), 4);
        assert_eq!(c.sample(Some(95)).unwrap().level(), 4);
        assert_eq!(c.sample(Some(95)).unwrap().level(), 3);
        assert_eq!(c.sample(None).unwrap().level(), 3);
        assert_eq!(c.sample(None).unwrap().level(), 3);
        assert_eq!(c.sample(None), None);
    }
}
