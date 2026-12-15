pub const DEFAULT_UP: [u8; 4] = [55, 65, 75, 85];
pub const HYSTERESIS: u8 = 5;

pub const CPU_UP: [u8; 4] = [75, 85, 95, 100];

pub fn valid_thresholds(up: [u8; 4]) -> bool {
    up[0] >= 25
        && up[3] <= 110
        && up
            .windows(2)
            .all(|pair| pair[1].saturating_sub(pair[0]) >= HYSTERESIS)
}
