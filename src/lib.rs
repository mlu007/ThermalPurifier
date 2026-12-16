#[cfg(windows)]
pub mod app_profile;
pub mod config;
mod cpu;
pub use cpu::run_sensor_service;
mod lan;
mod panel;
mod policy;
mod sensor;
pub mod thresholds;

use config::Config;
use lan::Lan;
use policy::{combine, Band, CpuPolicy, Policy};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const HELP: &str = "thermal-purifier 0.7.0 — Xiaomi Air Purifier 2
  thermal-purifier simulate [45,70,70,70,82,82,82,...]
  thermal-purifier validate --config config.toml
  thermal-purifier probe --config config.toml
  thermal-purifier run --config config.toml [--panel]
  thermal-purifier demo-panel --dir DIRECTORY
  thermal-purifier gpu [index]
  thermal-purifier cpu
  thermal-purifier simulate-cpu [74,75,85,95,100]

simulate is fully offline. validate does not contact a device.
probe reads the model and power state; it does not send write commands.
run writes to the purifier only if config contains live = true.";

pub fn cli(args: Vec<String>) -> Result<(), String> {
    let parts = args.iter().map(String::as_str).collect::<Vec<_>>();
    match parts.as_slice() {
        [] | ["help"] | ["--help"] | ["-h"] => {
            println!("{HELP}");
            Ok(())
        }
        ["simulate"] => simulate(
            "45,70,70,70,82,82,82,77,55,55,55,55,55,55,55,55,55,55,55,55,55,55,55,55,55,55",
        ),
        ["simulate", samples] => simulate(samples),
        ["cpu"] => cpu_probe(),
        ["--cpu-service"] => cpu::run_sensor_service(),
        ["simulate-cpu"] => simulate_cpu(&[74, 75, 85, 95, 100]),
        ["simulate-cpu", values] => {
            let values = values
                .split(',')
                .map(|s| {
                    s.trim()
                        .parse::<u8>()
                        .ok()
                        .filter(|n| (1..=125).contains(n))
                        .ok_or("enter comma-separated temperatures from 1 through 125")
                })
                .collect::<Result<Vec<_>, _>>()?;
            simulate_cpu(&values)
        }
        ["gpu"] => {
            println!("{} C", sensor::read(0)?);
            Ok(())
        }
        ["gpu", index] => {
            println!(
                "{} C",
                sensor::read(index.parse().map_err(|_| "invalid GPU index")?)?
            );
            Ok(())
        }
        ["demo-panel", "--dir", dir] => panel::demo(Path::new(dir)),
        ["run", "--config", p, "--panel"] => {
            let path = PathBuf::from(p);
            let cfg = Config::read(&path)?;
            let lan = make_lan(&cfg, &path)?;
            run(&cfg, &path, lan, true)
        }
        [command @ ("validate" | "probe" | "run"), "--config", p] => {
            let path = PathBuf::from(p);
            let cfg = Config::read(&path)?;
            let lan = make_lan(&cfg, &path)?;
            match *command {
                "validate" => {
                    println!(
                        "Configuration valid (live={}); no device contacted.",
                        cfg.live
                    );
                    Ok(())
                }
                "probe" => {
                    let device = lan
                        .ok_or("set live=true and configure the local token file before probing")?;
                    println!("Model: {}", device.probe()?);
                    println!("Power: {}", if device.is_on()? { "on" } else { "off" });
                    Ok(())
                }
                _ => run(&cfg, &path, lan, false),
            }
        }
        _ => Err(format!("unknown command or invalid arguments\n{HELP}")),
    }
}

fn cpu_probe() -> Result<(), String> {
    let input = cpu::Sampler::new();
    for _ in 0..72 {
        if let Some(v) = input.current() {
            println!("CPU {} C ({})", v.celsius, v.source);
            return Ok(());
        }
        thread::sleep(Duration::from_millis(125));
    }
    Err("No CPU package temperature from the native reader.".into())
}
fn simulate_cpu(samples: &[u8]) -> Result<(), String> {
    println!("CPU simulation: no hardware calls, no device contacted");
    for &t in samples {
        let mut p = CpuPolicy::new(1, 1);
        if let Some(b) = p.sample(Some(t)) {
            println!("{t} C -> {}", label(b));
        }
    }
    Ok(())
}

/// Cancellation belongs to one monitor generation. A stopped monitor cannot
/// send subsequent commands after re-pairing or during Windows shutdown.
#[derive(Clone)]
pub struct Monitor {
    stop: Arc<AtomicBool>,
    pub allow_argus: Arc<AtomicBool>,
}
impl Monitor {
    pub fn new(cpu_on: bool) -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            allow_argus: Arc::new(AtomicBool::new(cpu_on)),
        }
    }
    fn continuous() -> Self {
        Self::new(true)
    }
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Release);
    }
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
    pub fn permits_cpu(&self) -> bool {
        self.allow_argus.load(Ordering::Acquire)
    }
    pub fn set_cpu(&self, enable: bool) {
        self.allow_argus.store(enable, Ordering::Release);
    }
    fn wait(&self, d: Duration) {
        if !self.stopped() {
            thread::park_timeout(d)
        }
    }
}
#[cfg(windows)]
pub fn tray_worker(demo: bool, path: &Path, monitor: &Monitor) -> Result<(), String> {
    if demo {
        return panel::demo_until(path, monitor);
    }
    let loaded = Config::read(path);
    if let Ok(cfg) = loaded {
        if let Ok(lan) = make_lan(&cfg, path) {
            return run_until(&cfg, path, lan, true, monitor);
        }
    }
    // An absent/incomplete profile must not open a setup prompt or recreate credentials.
    let cfg = Config {
        open_on_start: false,
        ..Config::default()
    };
    run_until(&cfg, path, None, true, monitor)
}

/// Windows uses these flags for updates/Restart Manager, forced shutdown, and logoff.
pub fn is_machine_shutdown(confirmed: bool, flags: u32) -> bool {
    confirmed && (flags & (0x8000_0000 | 0x0000_0001)) == 0
}

#[cfg(test)]
#[test]
fn only_confirmed_machine_shutdown_or_restart_requests_power_off() {
    assert!(is_machine_shutdown(true, 0));
    assert!(is_machine_shutdown(true, 0x4000_0000));
    assert!(!is_machine_shutdown(false, 0));
    assert!(!is_machine_shutdown(true, 0x8000_0000));
    assert!(!is_machine_shutdown(true, 0x0000_0001));
    assert!(!is_machine_shutdown(true, 0xC000_0001));
}

#[cfg(windows)]
pub fn shutdown_power_off(path: &Path) {
    let Ok(cfg) = Config::read(path) else { return };
    let Ok(Some(lan)) = make_lan(&cfg, path) else {
        return;
    };
    let result = lan.power_off_at_shutdown();
    if let Ok(mut log) = Log::new(&cfg, path) {
        log.line(if result.is_ok() {
            "shutdown: purifier confirmed off"
        } else {
            "shutdown: purifier off not verified"
        });
    }
}

fn make_lan(cfg: &Config, path: &Path) -> Result<Option<Lan>, String> {
    if !cfg.live {
        return Ok(None);
    }
    let token = cfg.read_token(path)?;
    Lan::new(&cfg.ip, &token).map(Some)
}

fn simulate(samples: &str) -> Result<(), String> {
    let parsed = samples
        .split(',')
        .map(|s| {
            let s = s.trim();
            if s.eq_ignore_ascii_case("na") {
                Ok(None)
            } else {
                s.parse::<u8>()
                    .ok()
                    .filter(|t| (1..=125).contains(t))
                    .map(Some)
                    .ok_or("simulation takes comma-separated temperatures (1–125) or NA")
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let cfg = Config::default();
    let mut state = Policy::new(cfg.rules());
    println!("SIMULATION (no network): would power on at startup");
    for (i, temperature) in parsed.into_iter().enumerate() {
        let band = state.sample(temperature);
        println!(
            "{:02}  {:>3} C  {}",
            i + 1,
            temperature.map_or_else(|| "NA".into(), |t| t.to_string()),
            label(band)
        );
    }
    Ok(())
}

struct Log(Option<File>);
impl Log {
    fn new(cfg: &Config, path: &Path) -> Result<Self, String> {
        let f = cfg
            .log_file
            .as_ref()
            .map(|log| {
                OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(Config::resolve(path, log))
            })
            .transpose()
            .map_err(|e| format!("cannot open log file: {e}"))?;
        Ok(Self(f))
    }
    fn line(&mut self, message: &str) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let row = format!("[{now}] {message}");
        let _ = writeln!(std::io::stdout().lock(), "{row}");
        if let Some(f) = &mut self.0 {
            let _ = writeln!(f, "{row}");
        }
    }
}

// Log the first error and a changed error, not a new line every poll.
fn condition(slot: &mut Option<String>, current: Option<String>, log: &mut Log, area: &str) {
    if current == *slot {
        return;
    }
    if let Some(err) = &current {
        log.line(&format!("{area}: {err}"));
    } else {
        log.line(&format!("{area}: recovered"));
    }
    *slot = current;
}

fn label(band: Band) -> String {
    format!("Favorite/{}", band.level())
}

fn run(cfg: &Config, path: &Path, lan: Option<Lan>, with_panel: bool) -> Result<(), String> {
    run_until(cfg, path, lan, with_panel, &Monitor::continuous())
}
fn run_until(
    cfg: &Config,
    path: &Path,
    mut lan: Option<Lan>,
    with_panel: bool,
    monitor: &Monitor,
) -> Result<(), String> {
    if let Some(ref mut appliance) = lan {
        appliance.cancel_on(monitor.stop.clone());
    }
    let mut gpu = sensor::Gpu::default();
    let mut log = Log::new(cfg, path)?;
    let mut state = Policy::new(cfg.rules());
    let rules = cfg.rules();
    let cpu_input = cpu::Sampler::with_enabled(monitor.permits_cpu());
    let mut cpu_policy = CpuPolicy::new(rules.up_samples, rules.down_samples);
    let mut cpu_error = None;
    let mut gpu_missing = 0u8;
    let panel_path = Config::resolve(path, Path::new("panel"));
    let mut dashboard = with_panel.then(|| panel::Panel::new(&panel_path));
    let mut panel_error = None;
    let mut started = !cfg.open_on_start || lan.is_none();
    let mut sensor_error = None;
    let mut lan_error = None;
    let mut last_sent = None;
    let mut last_target = None;
    log.line(if lan.is_some() {
        "live monitor started"
    } else {
        "dry-run monitor started, no device contacted"
    });
    if lan.is_none() && cfg.open_on_start {
        log.line("dry-run: would power on at startup");
    }

    while !monitor.stopped() {
        let allow_argus = monitor.permits_cpu();
        cpu_input.set_allowed(allow_argus);
        if let Some(panel) = &mut dashboard {
            panel.update(rules, &mut state);
        }
        let control = dashboard.as_ref().map(|p| p.control).unwrap_or_default();
        cpu_policy.set_thresholds(control.cpu_up());
        let seconds = control.interval(cfg.poll_seconds);

        if !started && !control.paused {
            match lan.as_ref().expect("live mode").power_on() {
                Ok(()) => {
                    started = true;
                    condition(&mut lan_error, None, &mut log, "startup");
                    log.line("startup: purifier power is on");
                }
                Err(e) => condition(&mut lan_error, Some(e), &mut log, "startup"),
            }
        }

        let reading = gpu.read(cfg.gpu_index);
        condition(
            &mut sensor_error,
            reading.as_ref().err().cloned(),
            &mut log,
            "GPU",
        );
        let temperature = reading.ok();
        let package = cpu_input.current();
        condition(
            &mut cpu_error,
            (allow_argus && package.is_none())
                .then(|| "CPU package temperature unavailable from native reader".to_owned()),
            &mut log,
            "CPU",
        );
        let cpu_t = package.map(|r| r.celsius);
        let manual = control.manual();
        let frozen = control.paused || manual.is_some();
        let gpu_auto = state.sample(if frozen { None } else { temperature });
        gpu_missing = if temperature.is_some() {
            0
        } else {
            gpu_missing.saturating_add(1)
        };
        let cpu_auto = if !allow_argus {
            cpu_policy = CpuPolicy::new(rules.up_samples, rules.down_samples);
            None
        } else if frozen {
            cpu_policy.reset_filter();
            cpu_policy.selected()
        } else {
            cpu_policy.sample(cpu_t)
        };
        let auto = combine(
            if gpu_missing >= 3 {
                Band::LOW
            } else {
                gpu_auto
            },
            cpu_auto,
        );
        let target = control.target(auto);
        let can_change = manual.is_some() || temperature.is_some() || cpu_t.is_some();
        if can_change && last_target != Some(target) {
            let marks = if manual.is_some() {
                "manual".into()
            } else {
                let compact = |v: Option<u8>| v.map(|t| t.to_string()).unwrap_or("NA".into());
                format!("CPU {} C / GPU {} C", compact(cpu_t), compact(temperature))
            };
            log.line(&format!("{marks} -> {}", format_args!("Favorite/{target}")));
            last_target = Some(target);
        }
        if can_change && started && !control.paused && last_sent != Some(target) {
            if let Some(device) = &lan {
                match device.favorite(target) {
                    Ok(()) => {
                        last_sent = Some(target);
                        condition(&mut lan_error, None, &mut log, "purifier");
                        log.line(&format!(
                            "purifier: confirmed {}",
                            format_args!("Favorite/{target}")
                        ));
                    }
                    Err(e) => condition(&mut lan_error, Some(e), &mut log, "purifier"),
                }
            }
        }
        if monitor.stopped() {
            break;
        }
        if let Some(p) = &dashboard {
            let device_status = lan.as_ref().map(Lan::snapshot).transpose();
            let snapshot = device_status.as_ref().ok().and_then(|s| *s);
            let status = panel::Status {
                demo: false,
                argus_enabled: allow_argus,
                poll_seconds: seconds,
                live: lan.is_some(),
                temp: temperature,
                cpu_temp: cpu_t,
                cpu_source: package.map(|r| r.source),
                power: snapshot.map(|s| s.0),
                mode: snapshot.map(|s| s.1),
                level: snapshot.and_then(|s| if s.0 && s.1 == "favorite" { s.2 } else { None }),
                target_level: target,
                fan_max: control.fan_max(),
                manual_level: control.manual_level,
                paused: control.paused,
                thresholds: control.thresholds(rules),
                cpu_up: control.cpu_up(),
                sensor_error: sensor_error.as_deref(),
                device_error: device_status
                    .as_ref()
                    .err()
                    .or(lan_error.as_ref())
                    .map(String::as_str),
                control_error: p.invalid,
                expires: panel::expires(seconds + 35),
            };
            condition(&mut panel_error, p.publish(status).err(), &mut log, "panel");
        }
        monitor.wait(Duration::from_secs(seconds));
    }
    Ok(())
}
