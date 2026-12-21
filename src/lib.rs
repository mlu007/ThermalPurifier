#[cfg(windows)]
pub mod app_profile;
pub mod config;
mod cpu;
pub use cpu::run_sensor_service;
mod guard;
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
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, TryLockError,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const CONTROL_FILE: &str = "control-native.json";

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
    send_gate: Arc<Mutex<()>>,
    control_revision: Arc<AtomicU64>,
    pub allow_argus: Arc<AtomicBool>,
}
impl Monitor {
    pub fn new(cpu_on: bool) -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            send_gate: Arc::new(Mutex::new(())),
            control_revision: Arc::new(AtomicU64::new(0)),
            allow_argus: Arc::new(AtomicBool::new(cpu_on)),
        }
    }
    fn continuous() -> Self {
        Self::new(true)
    }
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Release);
    }
    fn fence_sends(&self, deadline: Instant) -> bool {
        loop {
            if Instant::now() >= deadline {
                return false;
            }
            match self.send_gate.try_lock() {
                Ok(_) | Err(TryLockError::Poisoned(_)) => return true,
                Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(2)),
            }
        }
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
    /// Start/end are paired by the tray UI around its atomic control-file write.
    /// No pending network command may write while the pause/settings change.
    pub fn begin_control_update(&self) {
        self.control_revision.fetch_add(1, Ordering::AcqRel);
    }
    pub fn end_control_update(&self) {
        self.control_revision.fetch_add(1, Ordering::AcqRel);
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
pub fn shutdown_power_off(path: &Path, monitor: Monitor) {
    // GUI shutdown has a short OS-controlled grace period. Even a stalled
    // disk/driver must not block WM_ENDSESSION indefinitely.
    let start = Instant::now();
    let deadline = start + Duration::from_millis(4000);
    monitor.cancel();
    let path = path.to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    if thread::Builder::new()
        .name("shutdown-off".into())
        .spawn(move || {
            let cfg = Config::read(&path);
            let log_path = cfg
                .as_ref()
                .ok()
                .and_then(|c| c.log_file.as_deref())
                .map(|f| Config::resolve(&path, f))
                .unwrap_or_else(|| path.with_file_name("thermal-purifier.log"));
            let mut log = OpenOptions::new()
                .append(true)
                .create(true)
                .open(&log_path)
                .ok();
            let mut trace = |msg: &str| {
                if let Some(f) = &mut log {
                    let t = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    let _ = writeln!(
                        f,
                        "[{t}] shutdown: {msg} elapsed_ms={}",
                        start.elapsed().as_millis()
                    );
                    let _ = f.flush();
                }
            };
            trace("received confirmed machine end-session");
            let result: Result<(), String> = (|| {
                let cfg = cfg
                    .map_err(|_| "stage=config: invalid or unavailable configuration".to_owned())?;
                let lan = make_lan(&cfg, &path)
                    .map_err(|_| "stage=credentials: cannot initialize local device".to_owned())?
                    .ok_or("stage=config: device is not paired/live")?;
                trace("stage=fence-old-sends");
                if !monitor.fence_sends(deadline) {
                    return Err("stage=fence-old-sends: deadline".into());
                }
                lan.shutdown_until(deadline, &mut trace)
            })();
            match result {
                Ok(()) => trace("purifier confirmed off"),
                Err(reason) => trace(&format!("purifier off not verified: {reason}")),
            }
            let _ = tx.send(());
        })
        .is_ok()
    {
        let _ = rx.recv_timeout(
            deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(100),
        );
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
        appliance.cancel_on(monitor.stop.clone(), monitor.send_gate.clone());
    }
    let mut gpu = sensor::Gpu::default();
    let mut log = Log::new(cfg, path)?;
    let rules = cfg.rules();
    let mut policy = Policy::new(rules);
    let cpu_input = cpu::Sampler::with_enabled(monitor.permits_cpu());
    let mut cpu_policy = CpuPolicy::new(rules.up_samples, rules.down_samples);
    let mut gpu_auto = Band::LOW;
    let mut cpu_auto = None;
    let mut gpu_missing = 0u8;
    let mut gpu_temp = None;
    let mut package = None;
    let mut last_sample: Option<Instant> = None;
    let mut sample_seq = 0u64;
    let mut last_cpu_enabled = monitor.permits_cpu();
    let mut panel_error = None;
    let mut cpu_error = None;
    let mut sensor_error = None;
    let mut lan_error = None;
    let mut last_target = None;
    let mut snapshot = None;
    let mut guard = guard::Guard::new(cfg.open_on_start, Instant::now());
    let panel_path = Config::resolve(path, Path::new("panel"));
    let mut dashboard = with_panel.then(|| panel::Panel::new(&panel_path));
    log.line(if lan.is_some() {
        "live monitor started"
    } else {
        "dry-run monitor started, no device contacted"
    });

    while !monitor.stopped() {
        let now = Instant::now();
        let revision = monitor.control_revision.load(Ordering::Acquire);
        let allow_cpu = monitor.permits_cpu();
        let mut changed = false;
        if let Some(panel) = &mut dashboard {
            let previous = (panel.control, panel.invalid);
            panel.update(rules, &mut policy);
            changed = (panel.control, panel.invalid) != previous;
            if panel.control.manual() != previous.0.manual() {
                guard.request_changed();
            }
        }
        let control = dashboard.as_ref().map(|p| p.control).unwrap_or_default();
        let invalid = dashboard.as_ref().is_some_and(|p| p.invalid);
        let active = !control.paused && !invalid;
        let may_write = || {
            active
                && revision % 2 == 0
                && !monitor.stopped()
                && monitor.control_revision.load(Ordering::Acquire) == revision
        };
        let manual = control.manual();
        let seconds = control.interval(cfg.poll_seconds);
        let period = Duration::from_secs(seconds);
        let frozen = !active || manual.is_some();
        if !active {
            guard.paused();
        }
        if changed {
            guard.wake(now);
            if frozen {
                policy.sample(None);
                cpu_policy.reset_filter();
            }
        }
        cpu_input.set_allowed(allow_cpu);
        cpu_policy.set_thresholds(control.cpu_up());
        // Device checks and UI wakeups do not count as thermal samples.
        if last_sample.is_none_or(|t| now >= t + period) || last_cpu_enabled != allow_cpu {
            last_cpu_enabled = allow_cpu;
            last_sample = Some(now);
            sample_seq += 1;
            let reading = gpu.read(cfg.gpu_index);
            condition(
                &mut sensor_error,
                reading.as_ref().err().cloned(),
                &mut log,
                "GPU",
            );
            gpu_temp = reading.ok();
            package = cpu_input.current();
            condition(
                &mut cpu_error,
                (allow_cpu && package.is_none())
                    .then(|| "CPU package temperature unavailable from native reader".to_owned()),
                &mut log,
                "CPU",
            );
            gpu_auto = policy.sample(if frozen { None } else { gpu_temp });
            gpu_missing = if gpu_temp.is_some() {
                0
            } else {
                gpu_missing.saturating_add(1)
            };
            cpu_auto = if !allow_cpu {
                cpu_policy = CpuPolicy::new(rules.up_samples, rules.down_samples);
                cpu_policy.set_thresholds(control.cpu_up());
                None
            } else if frozen {
                cpu_policy.reset_filter();
                cpu_policy.selected()
            } else {
                cpu_policy.sample(package.as_ref().map(|r| r.celsius))
            };
        }
        let cpu_temp = package.as_ref().map(|r| r.celsius);
        let auto = combine(
            if gpu_missing >= 3 {
                Band::LOW
            } else {
                gpu_auto
            },
            cpu_auto,
        );
        let target = control.target(auto);
        let desired = if manual.is_some() || gpu_temp.is_some() || cpu_temp.is_some() {
            Some(target)
        } else {
            // Sensor loss must not invent a new speed during outage recovery.
            last_target.map(|n: u8| n.min(control.fan_max()))
        };
        if active && desired != last_target {
            if let Some(target) = desired {
                let marks = if manual.is_some() {
                    "manual".into()
                } else {
                    let compact = |v: Option<u8>| v.map(|t| t.to_string()).unwrap_or("NA".into());
                    format!("CPU {} C / GPU {} C", compact(cpu_temp), compact(gpu_temp))
                };
                log.line(&format!("{marks} -> Favorite/{target}"));
            }
            last_target = desired;
            guard.wake(now);
        }
        if let Some(device) = lan.as_ref().filter(|_| now >= guard.next()) {
            match device.snapshot().and_then(|actual| {
                let action = guard.plan(
                    Instant::now(),
                    actual,
                    desired,
                    may_write(),
                    control.recover_off(),
                );
                let known = match action {
                    guard::Action::Observe => actual,
                    guard::Action::Set(level) => {
                        device.favorite_when(level, may_write)?;
                        (true, "favorite", Some(level))
                    }
                    guard::Action::PowerOn(level) => {
                        device.power_on_when(may_write)?;
                        if let Some(level) = level {
                            device.favorite_when(level, may_write)?;
                            (true, "favorite", Some(level))
                        } else {
                            device.snapshot()?
                        }
                    }
                };
                Ok((known, action))
            }) {
                Ok((actual, action)) => {
                    snapshot = Some(actual);
                    guard.success(Instant::now(), action);
                    condition(&mut lan_error, None, &mut log, "purifier");
                    match action {
                        guard::Action::Observe => {}
                        guard::Action::Set(level) => {
                            log.line(&format!("purifier: confirmed Favorite/{level}"))
                        }
                        guard::Action::PowerOn(level) => log.line(&format!(
                            "purifier: power on confirmed{}",
                            level
                                .map(|level| format!(", Favorite/{level}"))
                                .unwrap_or_default()
                        )),
                    }
                }
                Err(err) => {
                    snapshot = None;
                    // User control changes or cancellation are not network failures.
                    if may_write() || revision == monitor.control_revision.load(Ordering::Acquire) {
                        guard.fail(Instant::now());
                    }
                    condition(&mut lan_error, Some(err), &mut log, "purifier");
                }
            }
        }
        if monitor.stopped() {
            break;
        }
        if let Some(p) = &dashboard {
            let status = panel::Status {
                demo: false,
                argus_enabled: allow_cpu,
                poll_seconds: seconds,
                live: lan.is_some(),
                temp: gpu_temp,
                cpu_temp,
                cpu_source: package.as_ref().map(|r| r.source),
                power: snapshot.map(|s| s.0),
                mode: snapshot.map(|s| s.1),
                level: snapshot.and_then(|s| if s.0 && s.1 == "favorite" { s.2 } else { None }),
                target_level: if active {
                    desired.unwrap_or(target)
                } else {
                    target
                },
                fan_max: control.fan_max(),
                sample_seq,
                recover_off: control.recover_off(),
                device_check_seconds: guard::CHECK_INTERVAL.as_secs(),
                manual_level: manual,
                paused: control.paused,
                thresholds: control.thresholds(rules),
                cpu_up: control.cpu_up(),
                sensor_error: sensor_error.as_deref(),
                device_error: lan_error.as_deref(),
                control_error: p.invalid,
                expires: panel::expires(45),
            };
            condition(&mut panel_error, p.publish(status).err(), &mut log, "panel");
        }
        let mut deadline = last_sample.unwrap_or(now) + period;
        if lan.is_some() {
            // Re-read local pause/config promptly even while LAN reconnects.
            deadline = deadline.min(guard.next()).min(now + guard::CHECK_INTERVAL);
        }
        if monitor.control_revision.load(Ordering::Acquire) != revision {
            continue;
        }
        monitor.wait(deadline.saturating_duration_since(Instant::now()));
    }
    Ok(())
}
