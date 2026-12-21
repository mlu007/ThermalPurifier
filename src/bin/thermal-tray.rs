#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod native {
    use serde::{Deserialize, Serialize};
    use std::sync::mpsc::{self, Receiver, TryRecvError};
    use std::{
        cell::RefCell,
        env, fs,
        io::Read,
        mem::{size_of, zeroed},
        path::PathBuf,
        ptr::{null, null_mut},
        thread::JoinHandle,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };
    use thermal_purifier::{
        app_profile,
        config::Config,
        thresholds::{valid_thresholds, CPU_UP, DEFAULT_UP},
    };
    use windows_sys::Win32::UI::{Controls::EM_LIMITTEXT, Input::KeyboardAndMouse::EnableWindow};
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, RECT, WPARAM,
        },
        Graphics::Gdi::{
            BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, EndPaint, FillRect,
            InvalidateRect, LineTo, MoveToEx, SelectObject, SetBkMode, SetTextColor, UpdateWindow,
            HBRUSH, HFONT, PAINTSTRUCT, TRANSPARENT,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
        UI::{
            Shell::{
                Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
                NOTIFYICONDATAW,
            },
            WindowsAndMessaging::*,
        },
    };
    use zeroize::Zeroizing;
    mod sensor_setup {
        include!("thermal-tray/setup.rs");
    }

    const CLASS: &str = "ThermalPurifierRustTray.V1";
    const SHOW_MSG: u32 = WM_APP + 1;
    const TRAY_MSG: u32 = WM_APP + 2;
    const OPEN: usize = 1001;
    const EXIT: usize = 1002;
    const APPLY: usize = 1011;
    const PAUSE: usize = 1012;
    const GEAR: usize = 1100;
    const TAB: usize = 1110;
    const CPU_INPUT: usize = 1114;
    const RESET: usize = 1115;
    const START_DEVICE: usize = 1116;
    const LOGIN: usize = 1117;
    const AUTO: usize = 1014;
    const CLOSE_PANEL: usize = 1015;
    const SAVE_DEVICE: usize = 1016;
    const PAIR_HELP: usize = 1017;
    const SENSOR_HELP: usize = 1018;
    const LEVELS: [u8; 5] = [0, 1, 2, 3, 4];
    const RECOVERY: usize = 1118;
    const TEST_LIMIT: Duration = Duration::from_secs(65);
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    fn wnull() -> HWND {
        null_mut()
    }
    fn sync_now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    #[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Thresholds {
        up: [u8; 4],
    }
    #[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Control {
        gear_version: u8,
        recover_off: bool,
        paused: bool,
        manual_level: Option<u8>,
        thresholds: Thresholds,
        cpu_up: [u8; 4],
        #[serde(default = "default_fan_max")]
        fan_max: u8,
        #[serde(default = "poll_default")]
        poll_seconds: u64,
    }
    #[derive(Clone, Deserialize, PartialEq)]
    struct Status {
        demo: bool,
        live: bool,
        temp: Option<u8>,
        cpu_temp: Option<u8>,
        cpu_source: Option<String>,
        #[serde(default)]
        argus_enabled: bool,
        #[serde(default = "poll_default")]
        poll_seconds: u64,
        power: Option<bool>,
        mode: Option<String>,
        level: Option<u8>,
        target_level: u8,
        manual_level: Option<u8>,
        paused: bool,
        thresholds: Thresholds,
        cpu_up: [u8; 4],
        #[serde(default = "default_fan_max")]
        fan_max: u8,
        expires: u64,
        #[serde(default)]
        sample_seq: u64,
        #[serde(default = "default_recovery")]
        recover_off: bool,
        sensor_error: Option<String>,
        device_error: Option<String>,
        control_error: bool,
    }
    fn default_fan_max() -> u8 {
        4
    }
    fn default_recovery() -> bool {
        true
    }
    fn poll_default() -> u64 {
        10
    }
    impl Status {
        fn control(&self) -> Control {
            Control {
                gear_version: 2,
                recover_off: self.recover_off,
                paused: self.paused,
                manual_level: self.manual_level,
                thresholds: self.thresholds,
                cpu_up: self.cpu_up,
                fan_max: self.fan_max,
                poll_seconds: self.poll_seconds,
            }
        }
    }

    struct Worker {
        child: Option<JoinHandle<()>>,
        signal: thermal_purifier::Monitor,
        panel: PathBuf,
        scratch: Option<PathBuf>,
    }
    impl Worker {
        fn start(demo: bool, test: bool) -> Result<Self, String> {
            if env::args_os().any(|a| a == "--legacy-service") {
                return Err("新版档位不兼容旧服务，请从独立程序运行。".into());
            }
            let local = app_profile::root()?;
            let mut work = Self {
                child: None,
                signal: thermal_purifier::Monitor::new(false),
                panel: local.join("panel"),
                scratch: None,
            };
            let mut config = local.join("config.toml");
            if demo || test {
                let scratch = env::temp_dir().join(format!(
                    "ThermalRust-{}-{}",
                    std::process::id(),
                    sync_now()
                ));
                fs::create_dir(&scratch).map_err(|_| "无法建立临时监控目录")?;
                work.scratch = Some(scratch.clone());
                work.panel = scratch.join("panel");
                config = scratch.join("config.toml");
                fs::write(&config, b"live = false\npoll_seconds = 2\n")
                    .map_err(|_| "无法写入临时配置")?;
            }
            app_profile::prepare_panel(&work.panel)?;
            // A stale view must not get mistaken for the new worker's status.
            fs::write(work.panel.join("status.json"), b"{}").map_err(|_| "无法刷新状态")?;
            let old_pair = Config::read(&config).is_ok_and(|c| c.live);
            let allow = !demo && app_profile::cpu_enabled(&work.panel, !test || old_pair);
            if !test && !demo && !work.panel.join("cpu-source.txt").exists() {
                app_profile::set_cpu(&work.panel, allow)?;
            }
            work.signal.set_cpu(allow);
            let monitor = work.signal.clone();
            let target = if demo { work.panel.clone() } else { config };
            work.child = Some(
                std::thread::Builder::new()
                    .name("temperature-monitor".into())
                    .spawn(move || {
                        let _ = thermal_purifier::tray_worker(demo, &target, &monitor);
                    })
                    .map_err(|_| "无法启动温控线程")?,
            );
            Ok(work)
        }
        fn wake(&self) {
            if let Some(h) = &self.child {
                h.thread().unpark();
            }
        }
        fn stop(&mut self) {
            self.signal.cancel();
            self.wake();
            if let Some(h) = self.child.take() {
                let _ = h.join();
            }
        }
        fn read(&self) -> Option<Status> {
            let f = fs::File::open(self.panel.join("status.json")).ok()?;
            let mut data = Vec::new();
            f.take(8193).read_to_end(&mut data).ok()?;
            if data.len() > 8192 {
                return None;
            }
            let s: Status = serde_json::from_slice(&data).ok()?;
            (s.expires >= sync_now()).then_some(s)
        }
        fn send(&self, c: Control) -> bool {
            let Ok(bytes) = serde_json::to_vec(&c) else {
                return false;
            };
            if self.child.is_some() {
                self.signal.begin_control_update();
                let saved = app_profile::store_control(&self.panel, &bytes);
                self.signal.end_control_update();
                if saved {
                    self.wake();
                }
                return saved;
            }
            false
        }
    }
    impl Drop for Worker {
        fn drop(&mut self) {
            self.stop();
            if let Some(dir) = &self.scratch {
                for name in [
                    "thermal-purifier.log",
                    "panel/status.json",
                    "panel/control.json",
                    "panel/cpu-source.txt",
                    "config.toml",
                ] {
                    let _ = fs::remove_file(dir.join(name));
                }
                let _ = fs::remove_file(dir.join("panel").join(thermal_purifier::CONTROL_FILE));
                let _ = fs::remove_dir(dir.join("panel"));
                let _ = fs::remove_dir(dir);
            }
        }
    }

    #[derive(Default)]
    struct Controls {
        tabs: [HWND; 3],
        levels: [HWND; 5],
        reset: HWND,
        allow_cpu: HWND,
        fan_max: HWND,
        sampling: HWND,
        recover_off: HWND,
        power_start: HWND,
        login: HWND,
        fields: [HWND; 4],
        cpu_fields: [HWND; 4],
        apply: HWND,
        pause: HWND,
        automatic: HWND,
        hint: HWND,
        ip: HWND,
        token: HWND,
        save_device: HWND,
        device_hint: HWND,
        pair_help: HWND,
        sensor_help: HWND,
    }
    struct Trial {
        path: PathBuf,
        start: Instant,
        step: u8,
        out: Vec<String>,
        ok: bool,
    }
    struct App {
        hwnd: HWND,
        worker: Worker,
        ctl: Controls,
        icon: windows_sys::Win32::UI::WindowsAndMessaging::HICON,
        restart_message: u32,
        body: HFONT,
        title: HFONT,
        stats: HFONT,
        status: Option<Status>,
        pending: Option<(Control, Instant)>,
        init_fields: bool,
        history: Vec<[Option<u8>; 2]>,
        page: usize,
        field_bg: HBRUSH,
        small: HFONT,
        open_setting: bool,
        login_setting: LoginStatus,
        hover: HWND,
        last_stamp: u64,
        last_sample: u64,
        trial: Option<Trial>,
        did_tray: bool,
        setup: Option<Receiver<Result<(), String>>>,
        shutdown_handled: bool,
        config: Option<PathBuf>,
    }
    fn hex(c: u32) -> u32 {
        ((c >> 16) & 0xff) | (c & 0xff00) | ((c & 0xff) << 16)
    }
    include!("thermal-tray/dashboard.rs");
    include!("thermal-tray/login.rs");

    impl App {
        unsafe fn font(px: i32, weight: i32) -> HFONT {
            CreateFontW(
                -u(px),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                wide("Microsoft YaHei UI").as_ptr(),
            )
        }
        #[allow(clippy::too_many_arguments)]
        unsafe fn put(
            &self,
            class: &str,
            text: &str,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            style: u32,
            id: usize,
            font: HFONT,
        ) -> HWND {
            let a = wide(class);
            let b = wide(text);
            let ctl = CreateWindowExW(
                0,
                a.as_ptr(),
                b.as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                u(x),
                u(y),
                u(w),
                u(h),
                self.hwnd,
                id as HMENU,
                GetModuleHandleW(null()),
                null(),
            );
            if !ctl.is_null() {
                SendMessageW(ctl, WM_SETFONT, font as WPARAM, 1);
            }
            ctl
        }
        unsafe fn button(&self, title: &str, x: i32, y: i32, w: i32, h: i32, id: usize) -> HWND {
            self.put(
                "BUTTON",
                title,
                x,
                y,
                w,
                h,
                WS_TABSTOP | BS_OWNERDRAW as u32,
                id,
                self.body,
            )
        }
        unsafe fn text(h: HWND, s: &str) {
            if h.is_null() {
                return;
            }
            let mut before = [0u16; 300];
            let n = GetWindowTextW(h, before.as_mut_ptr(), before.len() as i32).max(0) as usize;
            let desired = wide(s);
            if before[..n] != desired[..desired.len() - 1] {
                SetWindowTextW(h, desired.as_ptr());
            }
        }
        unsafe fn edit(h: HWND, output: &mut [u16]) -> usize {
            GetWindowTextW(h, output.as_mut_ptr(), output.len() as i32).max(0) as usize
        }
        unsafe fn save_device(&mut self) {
            let Some(path) = self.config.clone() else {
                return;
            };
            if self.setup.is_some() {
                return;
            }
            let mut addr = [0u16; 16];
            let mut secret = Zeroizing::new([0u16; 33]);
            let a = Self::edit(self.ctl.ip, &mut addr);
            let b = Self::edit(self.ctl.token, &mut *secret);
            let ip = String::from_utf16_lossy(&addr[..a]);
            let token = Zeroizing::new(String::from_utf16_lossy(&secret[..b]));
            SetWindowTextW(self.ctl.token, wide("").as_ptr());
            SendMessageW(
                self.ctl.token,
                windows_sys::Win32::UI::Controls::EM_EMPTYUNDOBUFFER,
                0,
                0,
            );
            let (tx, rx) = mpsc::channel();
            self.setup = Some(rx);
            self.buttons();
            Self::text(self.ctl.device_hint, "正在用局域网只读验证设备…");
            std::thread::spawn(move || {
                let _ = tx.send(app_profile::save_device(&path, &ip, &token));
            });
        }
        unsafe fn finish_setup(&mut self) {
            let Some(rx) = self.setup.as_ref() else {
                return;
            };
            let result = match rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err("验证未完成；旧配对未更改。".into()),
            };
            self.setup = None;
            self.buttons();
            match result {
                Ok(()) => {
                    self.worker.stop();
                    match Worker::start(false, false) {
                        Ok(worker) => {
                            self.worker = worker;
                            self.status = None;
                            self.pending = None;
                            self.load_settings();
                            Self::text(self.ctl.device_hint, "配对已保存；下次打开会自动使用。");
                        }
                        Err(_) => Self::text(
                            self.ctl.device_hint,
                            "已保存，但后台未启动，请重新打开应用。",
                        ),
                    }
                }
                Err(e) => Self::text(self.ctl.device_hint, &format!("验证未通过：{e}")),
            }
            self.repaint();
        }
        unsafe fn command(&mut self, id: usize) {
            if self.page_command(id) {
                return;
            }
            if id == OPEN {
                self.show();
                return;
            }
            if id == CLOSE_PANEL {
                ShowWindow(self.hwnd, SW_HIDE);
                return;
            }
            if id == SAVE_DEVICE {
                self.save_device();
                return;
            }
            if id == EXIT {
                if self.setup.is_some() {
                    Self::text(self.ctl.device_hint, "等设备验证结束后再退出。");
                    return;
                }
                self.tray(NIM_DELETE);
                DestroyWindow(self.hwnd);
                return;
            }
            let Some(status) = self.status.as_ref() else {
                return;
            };
            let mut request = self
                .pending
                .map(|(c, _)| c)
                .unwrap_or_else(|| status.control());
            match id {
                APPLY => {
                    let read = |fields: [HWND; 4]| -> Option<[u8; 4]> {
                        let mut up = [0u8; 4];
                        for (src, dst) in fields.into_iter().zip(up.iter_mut()) {
                            let mut text = [0u16; 8];
                            let got = GetWindowTextW(src, text.as_mut_ptr(), text.len() as i32)
                                .max(0) as usize;
                            *dst = String::from_utf16_lossy(&text[..got]).parse().ok()?;
                        }
                        valid_thresholds(up).then_some(up)
                    };
                    let Some(up) = read(self.ctl.fields) else {
                        Self::text(self.ctl.hint, "GPU：25–110°C，至少间隔 5°C");
                        return;
                    };
                    let Some(cpu_up) = read(self.ctl.cpu_fields) else {
                        Self::text(self.ctl.hint, "CPU：25–110°C，至少间隔 5°C");
                        return;
                    };
                    request.thresholds = Thresholds { up };
                    request.cpu_up = cpu_up;
                    let Ok(max) = get_label(self.ctl.fan_max).trim().parse::<u8>() else {
                        Self::text(self.ctl.hint, "请输入 0 至 4 的风量上限。");
                        return;
                    };
                    if max > default_fan_max() {
                        Self::text(self.ctl.hint, "风量上限必须为 0 至 4。");
                        return;
                    }
                    request.fan_max = max;
                    let Ok(seconds) = get_label(self.ctl.sampling).trim().parse::<u64>() else {
                        Self::text(self.ctl.hint, "请输入 5 至 300 秒采样间隔。");
                        return;
                    };
                    if !(5..=300).contains(&seconds) {
                        Self::text(self.ctl.hint, "采样间隔必须在 5 至 300 秒。");
                        return;
                    }
                    request.poll_seconds = seconds;
                    if request.manual_level.is_some_and(|n| n > max) {
                        request.manual_level = None;
                    }
                }
                PAUSE => {
                    request.paused = !request.paused;
                }
                RECOVERY => {
                    request.recover_off = !request.recover_off;
                }
                id if (GEAR..GEAR + 5).contains(&id) => {
                    let gear = LEVELS[id - GEAR];
                    if gear > request.fan_max {
                        Self::text(self.ctl.hint, "该档超过风量上限，请先在调温策略中调整。");
                        return;
                    }
                    request.manual_level = Some(gear);
                    request.paused = false;
                }
                AUTO => {
                    request.manual_level = None;
                    request.paused = false;
                }
                _ => return,
            }
            if self.worker.send(request) {
                self.pending = Some((request, Instant::now()));
                Self::text(self.ctl.hint, "等待后台应用…");
            } else {
                Self::text(self.ctl.hint, "无法保存设置");
            }
        }
        unsafe fn show(&mut self) {
            ShowWindow(self.hwnd, SW_RESTORE);
            SetForegroundWindow(self.hwnd);
            self.refresh();
        }
        unsafe fn refresh(&mut self) {
            self.finish_setup();
            self.refresh_view();
        }
        unsafe fn tray(&mut self, op: u32) {
            let mut d: NOTIFYICONDATAW = zeroed();
            d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            d.hWnd = self.hwnd;
            d.uID = 1;
            d.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
            d.hIcon = self.icon;
            d.uCallbackMessage = TRAY_MSG;
            let title = wide(if self.worker.scratch.is_some() {
                "ThermalPurifier · 隔离预览"
            } else {
                "ThermalPurifier · 温控散热"
            });
            d.szTip[..title.len()].copy_from_slice(&title);
            let ok = Shell_NotifyIconW(op, &d) != 0;
            if op == NIM_ADD {
                self.did_tray = ok;
            } else if op == NIM_DELETE {
                self.did_tray = false;
            }
        }
        unsafe fn popup(&mut self) {
            let m = CreatePopupMenu();
            if m.is_null() {
                return;
            }
            AppendMenuW(m, MF_STRING, OPEN, wide("打开温度面板").as_ptr());
            AppendMenuW(m, MF_SEPARATOR, 0, null());
            AppendMenuW(m, MF_STRING, EXIT, wide("退出托盘").as_ptr());
            let mut cursor = zeroed();
            GetCursorPos(&mut cursor);
            SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(
                m,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                cursor.x,
                cursor.y,
                0,
                self.hwnd,
                null(),
            );
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(m);
            if cmd != 0 {
                PostMessageW(self.hwnd, WM_COMMAND, cmd as WPARAM, 0);
            }
        }
        unsafe fn trial(&mut self) {
            let Some(r) = &mut self.trial else { return };
            if r.start.elapsed() > TEST_LIMIT {
                r.out.push(format!("FAIL_TIMEOUT={}", r.step));
                PostMessageW(self.hwnd, WM_COMMAND, EXIT, 0);
                return;
            }
            let Some(s) = &self.status else { return };
            let cmd = match r.step {
                0 if !s.live && !s.demo && s.temp.is_some() => {
                    r.out
                        .push(format!("REAL_GPU_C={}", s.temp.unwrap_or_default()));
                    if let Some(t) = s.cpu_temp {
                        r.out.push(format!("REAL_CPU_C={t}"));
                    }
                    if !s.argus_enabled && s.cpu_temp.is_none() {
                        r.out.push("INDEPENDENT_GPU=PASS".into());
                    }
                    if env::args_os().any(|v| v == "--cpu") {
                        self.worker.signal.set_cpu(true);
                        self.worker.wake();
                    }
                    Self::text(self.ctl.fields[0], "54");
                    Self::text(self.ctl.cpu_fields[0], "74");
                    if s.fan_max != 4 {
                        return;
                    }
                    Self::text(self.ctl.fan_max, "3");
                    Self::text(self.ctl.sampling, "5");
                    APPLY
                }
                1 if s.thresholds.up[0] == 54
                    && s.cpu_up == [74, 85, 95, 100]
                    && s.fan_max == 3
                    && s.poll_seconds == 5 =>
                {
                    r.out.push("GPU_CPU_THRESHOLDS=PASS".into());
                    if windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(
                        self.ctl.levels[4],
                    ) != 0
                    {
                        return;
                    }
                    GEAR + 3
                }
                2 if s.manual_level == Some(3) && s.target_level == 3 => {
                    r.out.push("NATIVE_3_AND_CAP_4_TO_3=PASS".into());
                    r.out.push("SAMPLE_INTERVAL_5_SEC=PASS".into());
                    GEAR
                }
                3 if s.manual_level == Some(0) && s.target_level == 0 => {
                    r.out.push("NATIVE_0=PASS".into());
                    RECOVERY
                }
                4 if !s.recover_off => {
                    r.out.push("POWER_RECOVERY_TOGGLE=PASS".into());
                    AUTO
                }
                5 if s.manual_level.is_none() => {
                    r.out.push("BACK_TO_AUTO=PASS".into());
                    PAUSE
                }
                6 if s.paused => {
                    r.out.push("PAUSE=PASS".into());
                    CLOSE_PANEL
                }
                7 if IsWindowVisible(self.hwnd) == 0 => {
                    r.out.push("HIDDEN_TO_TRAY=PASS".into());
                    if self.did_tray {
                        r.out.push("TRAY_ICON_REGISTERED=PASS".into());
                    }
                    r.step += 1;
                    PostMessageW(self.hwnd, TRAY_MSG, 1, WM_LBUTTONUP as LPARAM);
                    return;
                }
                8 if IsWindowVisible(self.hwnd) != 0 => {
                    r.out.push("REOPENED=PASS".into());
                    TAB
                }
                9 if !self.worker.signal.permits_cpu() => TAB + 2,
                9 if s.argus_enabled
                    && (s.cpu_temp.is_some() || r.start.elapsed().as_secs() > 12) =>
                {
                    r.out.push(format!(
                        "OPTIONAL_CPU={}",
                        s.cpu_temp
                            .map_or_else(|| "NOT_AVAILABLE".into(), |v| v.to_string())
                    ));
                    self.worker.signal.set_cpu(false);
                    self.worker.wake();
                    TAB + 2
                }
                10 if !s.argus_enabled && s.cpu_temp.is_none() && self.page == 2 => {
                    r.out.push("DISABLE_CPU=PASS".into());
                    r.out.push("DEVICE_TAB=PASS".into());
                    TAB + 1
                }
                11 if self.page == 1 => {
                    r.out.push("POLICY_TAB=PASS".into());
                    TAB
                }
                12 if self.page == 0 => {
                    r.out.push("DASHBOARD_TAB=PASS".into());
                    // Exercise this test instance's native window only. Its temporary
                    // config is live=false; no broadcast, reboot or device access.
                    let Some(scratch) = &self.worker.scratch else {
                        return;
                    };
                    self.config = Some(scratch.join("config.toml"));
                    for (msg, w, flags) in [
                        (WM_QUERYENDSESSION, 0, 0u32),
                        (WM_ENDSESSION, 0, 0),
                        (WM_ENDSESSION, 1, 0x8000_0000),
                        (WM_ENDSESSION, 1, 1),
                    ] {
                        PostMessageW(self.hwnd, msg, w, flags as LPARAM);
                    }
                    r.step += 1;
                    return;
                }
                13 => {
                    if self.shutdown_handled || self.worker.signal.stopped() {
                        r.out.push("FAIL_UNCONFIRMED_SHUTDOWN".into());
                        EXIT
                    } else {
                        r.out.push("CANCEL_LOGOFF_CLOSEAPP_IGNORED=PASS".into());
                        PostMessageW(self.hwnd, WM_ENDSESSION, 1, 0);
                        r.step += 1;
                        return;
                    }
                }
                14 if self.shutdown_handled && self.worker.signal.stopped() => {
                    let Some(scratch) = &self.worker.scratch else {
                        return;
                    };
                    let text = fs::read_to_string(scratch.join("thermal-purifier.log"))
                        .unwrap_or_default();
                    if text.contains("received confirmed machine end-session")
                        && text.contains("stage=config: device is not paired/live")
                        && !text.contains("purifier confirmed off")
                    {
                        r.out.push("NATIVE_ENDSESSION_DRY_RUN=PASS".into());
                        r.ok = self.did_tray;
                    }
                    EXIT
                }
                _ => return,
            };
            r.step += 1;
            PostMessageW(self.hwnd, WM_COMMAND, cmd, 0);
        }
    }

    unsafe extern "system" fn winproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if msg == WM_NCCREATE {
            let cs = &*(l as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, w, l);
        }
        if msg == WM_QUERYENDSESSION {
            // A query may be cancelled; do not touch the appliance yet.
            return 1;
        }
        if msg == WM_DESTROY {
            PostQuitMessage(0);
            return 0;
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<App>;
        if let Some(cell) = ptr.as_ref() {
            if let Ok(mut a) = cell.try_borrow_mut() {
                if a.restart_message != 0 && msg == a.restart_message {
                    a.tray(NIM_ADD);
                    return 0;
                }
                match msg {
                    WM_ENDSESSION => {
                        if thermal_purifier::is_machine_shutdown(w != 0, l as u32)
                            && !a.shutdown_handled
                        {
                            a.shutdown_handled = true;
                            if let Some(config) = a.config.clone() {
                                // Stop thermal control so startup retry cannot race this off command.
                                a.worker.signal.cancel();
                                a.worker.wake();
                                // No joining a blocked sensor/UDP reader on the GUI thread.
                                // Drop this JoinHandle only for a confirmed OS shutdown.
                                drop(a.worker.child.take());
                                thermal_purifier::shutdown_power_off(
                                    &config,
                                    a.worker.signal.clone(),
                                );
                            }
                        }
                        return 0;
                    }
                    WM_CREATE => {
                        a.hwnd = hwnd;
                        a.construct();
                        a.tray(NIM_ADD);
                        SetTimer(hwnd, 1, 200, None);
                        return 0;
                    }
                    WM_TIMER => {
                        if IsWindowVisible(hwnd) != 0
                            || a.trial.is_some()
                            || a.setup.is_some()
                            || sync_now() >= a.last_stamp.saturating_add(10)
                        {
                            a.refresh();
                        }
                        a.trial();
                        return 0;
                    }
                    WM_COMMAND => {
                        if w >> 16 == 0 {
                            a.command(w & 0xffff);
                            a.repaint();
                        }
                        return 0;
                    }
                    SHOW_MSG => {
                        a.show();
                        return 0;
                    }
                    TRAY_MSG => {
                        match l as u32 {
                            WM_LBUTTONUP | WM_LBUTTONDBLCLK => a.show(),
                            WM_RBUTTONUP | WM_CONTEXTMENU => a.popup(),
                            _ => {}
                        }
                        return 0;
                    }
                    WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
                        SetBkColor(w as _, hex(EDIT_BG));
                        SetTextColor(w as _, hex(TEXT));
                        return a.field_bg as LRESULT;
                    }
                    WM_DRAWITEM if l != 0 => {
                        a.draw_button(&*(l as *const DRAWITEMSTRUCT));
                        return 1;
                    }
                    WM_ERASEBKGND => return 1,
                    WM_PAINT => {
                        a.draw();
                        return 0;
                    }
                    WM_SIZE if w == SIZE_MINIMIZED as usize && a.did_tray => {
                        a.clear_secret();
                        ShowWindow(hwnd, SW_HIDE);
                        return 0;
                    }
                    WM_CLOSE if a.did_tray => {
                        a.clear_secret();
                        ShowWindow(hwnd, SW_HIDE);
                        return 0;
                    }
                    WM_CLOSE => {
                        DestroyWindow(hwnd);
                        return 0;
                    }
                    _ => {}
                }
            }
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
    pub fn start() -> Result<(), String> {
        let mut args = env::args_os().skip(1);
        let option = args.next();
        if option.as_deref().is_some_and(|v| v == "--cpu-service") {
            return thermal_purifier::run_sensor_service();
        }
        if option
            .as_deref()
            .is_some_and(|v| v == "--install-cpu-driver")
        {
            let result = sensor_setup::install()?;
            unsafe {
                MessageBoxW(
                    null_mut(),
                    wide(result).as_ptr(),
                    wide("CPU 温度").as_ptr(),
                    MB_OK | MB_ICONINFORMATION,
                );
            }
            return Ok(());
        }
        if option.as_deref().is_some_and(|v| v == "--quit") {
            unsafe {
                let hwnd = FindWindowW(wide(CLASS).as_ptr(), null());
                if !hwnd.is_null() {
                    PostMessageW(hwnd, WM_COMMAND, EXIT, 0);
                }
            }
            return Ok(());
        }
        let demo = option.as_deref().is_some_and(|v| v == "--demo");
        let test_path = if option.as_deref().is_some_and(|v| v == "--self-test") {
            Some(args.next().map(PathBuf::from).ok_or("需要自检结果路径")?)
        } else {
            None
        };
        let test = test_path.is_some();
        let headless = option.as_deref().is_some_and(|v| v == "--hidden");
        unsafe {
            initialize_scale();
            let class = wide(if demo {
                "ThermalPurifierRustTray.Demo"
            } else if test {
                "ThermalPurifierRustTray.Test"
            } else {
                CLASS
            });
            let mutex = CreateMutexW(
                null(),
                1,
                wide(if demo {
                    r"Local\ThermalRustTrayDemo.V1"
                } else if test {
                    r"Local\ThermalRustTrayTest.V1"
                } else {
                    r"Local\ThermalRustTray.V1"
                })
                .as_ptr(),
            );
            let busy = GetLastError() == ERROR_ALREADY_EXISTS;
            if mutex.is_null() {
                return Err("无法初始化托盘锁".into());
            }
            struct MutexHandle(windows_sys::Win32::Foundation::HANDLE);
            impl Drop for MutexHandle {
                fn drop(&mut self) {
                    unsafe {
                        CloseHandle(self.0);
                    }
                }
            }
            let _guard = MutexHandle(mutex);
            if busy {
                let old = FindWindowW(class.as_ptr(), null());
                if !old.is_null() {
                    PostMessageW(old, SHOW_MSG, 0, 0);
                }
                return Ok(());
            }
            if !demo && !test {
                // Ask to shut this process down before ordinary applications
                // (default 0x280), while LAN networking is more likely available.
                // Best effort only; no machine-wide timeout or settings changes.
                let _ =
                    windows_sys::Win32::System::Threading::SetProcessShutdownParameters(0x300, 0);
            }
            let worker = Worker::start(demo, test)?;
            let config = if demo || test || worker.child.is_none() {
                None
            } else {
                Some(app_profile::root()?.join("config.toml"))
            };
            let instance = GetModuleHandleW(null());
            let ico = include_bytes!("../../windows/airflow.ico");
            let size = u32::from_le_bytes(ico[14..18].try_into().unwrap());
            let offset = u32::from_le_bytes(ico[18..22].try_into().unwrap()) as usize;
            let custom_icon = if offset + size as usize <= ico.len() {
                CreateIconFromResourceEx(
                    ico[offset..].as_ptr(),
                    size,
                    1,
                    0x30000,
                    32,
                    32,
                    LR_DEFAULTCOLOR,
                )
            } else {
                null_mut()
            };
            let icon = if custom_icon.is_null() {
                LoadIconW(null_mut(), IDI_APPLICATION)
            } else {
                custom_icon
            };
            let brush = CreateSolidBrush(hex(BG));
            let rmsg = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
            let state = Box::new(RefCell::new(App {
                hwnd: wnull(),
                worker,
                ctl: Controls::default(),
                icon,
                restart_message: rmsg,
                body: null_mut(),
                title: null_mut(),
                stats: null_mut(),
                status: None,
                pending: None,
                init_fields: false,
                history: Vec::new(),
                page: 0,
                field_bg: CreateSolidBrush(hex(EDIT_BG)),
                small: null_mut(),
                open_setting: false,
                login_setting: LoginStatus::Off,
                hover: null_mut(),
                last_stamp: 0,
                last_sample: 0,
                did_tray: false,
                config,
                setup: None,
                shutdown_handled: false,
                trial: test_path.map(|path| Trial {
                    path,
                    start: Instant::now(),
                    step: 0,
                    out: Vec::new(),
                    ok: false,
                }),
            }));
            let mut wc: WNDCLASSW = zeroed();
            wc.lpfnWndProc = Some(winproc);
            wc.hInstance = instance;
            wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
            wc.hIcon = icon;
            wc.hbrBackground = brush;
            wc.lpszClassName = class.as_ptr();
            if RegisterClassW(&wc) == 0 {
                return Err("无法注册原生窗体".into());
            }
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
            let mut bounds = RECT {
                left: 0,
                top: 0,
                right: u(W),
                bottom: u(H),
            };
            AdjustWindowRectEx(&mut bounds, style, 0, 0);
            let h = CreateWindowExW(
                0,
                class.as_ptr(),
                wide(if demo {
                    "ThermalPurifier · 演示"
                } else {
                    "ThermalPurifier"
                })
                .as_ptr(),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                null_mut(),
                null_mut(),
                instance,
                (&*state as *const RefCell<App>).cast(),
            );
            if h.is_null() {
                return Err("无法创建原生窗体".into());
            }
            dark_caption(h);
            if !headless || test || !state.borrow().did_tray {
                ShowWindow(h, SW_SHOW);
                UpdateWindow(h);
            }
            let mut message: MSG = zeroed();
            while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                if IsDialogMessageW(h, &message) == 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            let a = state.into_inner();
            let mut a = a;
            if a.did_tray {
                a.tray(NIM_DELETE);
            }
            for font in [a.body, a.title, a.stats, a.small, a.field_bg] {
                if !font.is_null() {
                    DeleteObject(font);
                }
            }
            if !brush.is_null() {
                DeleteObject(brush);
            }
            if !custom_icon.is_null() {
                DestroyIcon(custom_icon);
            }
            if let Some(t) = a.trial.take() {
                let mut log = t.out.join("\n");
                log.push_str(if t.ok {
                    "\nRESULT=PASS\n"
                } else {
                    "\nRESULT=FAIL\n"
                });
                fs::write(t.path, log).map_err(|_| "无法写入自检结果")?;
                if !t.ok {
                    return Err("Rust 托盘自检未通过".into());
                }
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
fn main() {
    if let Err(e) = native::start() {
        if std::env::args_os().any(|value| value == "--self-test") {
            std::process::exit(2);
        }
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
        let label: Vec<u16> = "温度联动".encode_utf16().chain(Some(0)).collect();
        let error: Vec<u16> = e.encode_utf16().chain(Some(0)).collect();
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                error.as_ptr(),
                label.as_ptr(),
                MB_ICONERROR,
            );
        }
        std::process::exit(1)
    }
}
