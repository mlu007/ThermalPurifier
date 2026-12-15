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
        os::windows::process::CommandExt,
        path::PathBuf,
        process::{Child, Command, Stdio},
        ptr::{null, null_mut},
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

    const CLASS: &str = "ThermalPurifierRustTray.V1";
    const SHOW_MSG: u32 = WM_APP + 1;
    const TRAY_MSG: u32 = WM_APP + 2;
    const OPEN: usize = 1001;
    const EXIT: usize = 1002;
    const APPLY: usize = 1011;
    const PAUSE: usize = 1012;
    const MANUAL: usize = 1013;
    const AUTO: usize = 1014;
    const CLOSE_PANEL: usize = 1015;
    const SAVE_DEVICE: usize = 1016;
    const LEVELS: [u8; 5] = [2, 4, 5, 6, 7];
    const TEST_LIMIT: Duration = Duration::from_secs(25);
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
        paused: bool,
        manual_level: Option<u8>,
        thresholds: Thresholds,
        cpu_up: [u8; 4],
    }
    #[derive(Clone, Deserialize)]
    struct Status {
        demo: bool,
        live: bool,
        temp: Option<u8>,
        cpu_temp: Option<u8>,
        cpu_source: Option<String>,
        power: Option<bool>,
        mode: Option<String>,
        level: Option<u8>,
        target_level: u8,
        manual_level: Option<u8>,
        paused: bool,
        thresholds: Thresholds,
        cpu_up: [u8; 4],
        expires: u64,
        sensor_error: Option<String>,
        device_error: Option<String>,
        control_error: bool,
    }
    impl Status {
        fn control(&self) -> Control {
            Control {
                paused: self.paused,
                manual_level: self.manual_level,
                thresholds: self.thresholds,
                cpu_up: self.cpu_up,
            }
        }
    }

    struct Worker {
        child: Option<Child>,
        panel: PathBuf,
        scratch: Option<PathBuf>,
    }
    impl Worker {
        fn start(demo: bool, test: bool) -> Result<Self, String> {
            let installed = env::var_os("ProgramFiles")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
                .join("ThermalPurifier")
                .join("panel");
            if !demo && !test && installed.is_dir() {
                return Ok(Self {
                    child: None,
                    panel: installed,
                    scratch: None,
                });
            }
            let local = app_profile::root()?;
            let mut work = Self {
                child: None,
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
            let exe = env::current_exe().map_err(|_| "找不到应用")?;
            let mut cmd = Command::new(exe);
            if demo {
                cmd.arg("--internal-demo").arg(&work.panel);
            } else {
                cmd.arg("--internal-worker").arg(&config);
            }
            work.child = Some(
                cmd.stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(0x08000000)
                    .spawn()
                    .map_err(|_| "无法启动温控后台")?,
            );
            Ok(work)
        }
        fn stop(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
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
            // The installed worker pre-creates the file; keep its existing ACL.
            use std::io::Write;
            fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(self.panel.join("control.json"))
                .and_then(|mut f| f.write_all(&bytes))
                .is_ok()
        }
    }
    impl Drop for Worker {
        fn drop(&mut self) {
            self.stop();
            if let Some(dir) = &self.scratch {
                for name in ["panel/status.json", "panel/control.json", "config.toml"] {
                    let _ = fs::remove_file(dir.join(name));
                }
                let _ = fs::remove_dir(dir.join("panel"));
                let _ = fs::remove_dir(dir);
            }
        }
    }

    #[derive(Default)]
    struct Controls {
        conn: HWND,
        temp: HWND,
        cpu: HWND,
        power: HWND,
        gear: HWND,
        mode: HWND,
        fields: [HWND; 4],
        cpu_fields: [HWND; 4],
        list: HWND,
        apply: HWND,
        pause: HWND,
        manual: HWND,
        automatic: HWND,
        hint: HWND,
        detail: HWND,
        ip: HWND,
        token: HWND,
        save_device: HWND,
        device_hint: HWND,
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
        brush: HBRUSH,
        status: Option<Status>,
        pending: Option<(Control, Instant)>,
        init_fields: bool,
        history: Vec<i32>,
        last_stamp: u64,
        trial: Option<Trial>,
        did_tray: bool,
        setup: Option<Receiver<Result<(), String>>>,
        shutdown_handled: bool,
        config: Option<PathBuf>,
    }
    fn hex(c: u32) -> u32 {
        ((c >> 16) & 0xff) | (c & 0xff00) | ((c & 0xff) << 16)
    }
    fn gear_label(n: u8) -> String {
        match n {
            2 => "低档 · 最爱 2".into(),
            4 => "中档 · 最爱 4".into(),
            5 => "高档 · 最爱 5".into(),
            6 => "加强档 · 最爱 6".into(),
            7 => "最高档 · 最爱 7".into(),
            _ => format!("最爱 {n}"),
        }
    }

    impl App {
        unsafe fn font(px: i32, weight: i32) -> HFONT {
            CreateFontW(
                -px,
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
                x,
                y,
                w,
                h,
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
        unsafe fn label(&self, title: &str, x: i32, y: i32, w: i32, h: i32, font: HFONT) -> HWND {
            self.put("STATIC", title, x, y, w, h, 0, 0, font)
        }
        unsafe fn button(&self, title: &str, x: i32, y: i32, w: i32, id: usize) -> HWND {
            self.put("BUTTON", title, x, y, w, 32, WS_TABSTOP, id, self.body)
        }
        unsafe fn construct(&mut self) {
            self.body = Self::font(15, 400);
            self.title = Self::font(26, 700);
            self.stats = Self::font(30, 700);
            self.label("温度联动", 22, 15, 240, 40, self.title);
            self.label(
                "NVIDIA GPU  /  米家空气净化器 2",
                22,
                56,
                330,
                22,
                self.body,
            );
            self.ctl.conn = self.label("等待温控后台", 350, 29, 144, 25, self.body);
            self.label("显卡温度", 35, 99, 160, 20, self.body);
            self.ctl.temp = self.label("— °C", 35, 117, 174, 38, self.stats);
            self.ctl.cpu = self.label("CPU — °C", 35, 156, 206, 22, self.body);
            self.label("净化器状态", 280, 99, 185, 20, self.body);
            self.ctl.power = self.label("未知", 280, 123, 190, 32, self.title);
            self.ctl.gear = self.label("—", 280, 156, 190, 22, self.body);
            self.label("升档温度（°C）", 22, 250, 245, 23, self.body);
            self.ctl.mode = self.label("等待温度采样", 270, 250, 220, 23, self.body);
            for (i, n) in [4, 5, 6, 7].into_iter().enumerate() {
                let x = 75 + 107 * i as i32;
                self.label(&format!("最爱 {n}"), x, 282, 95, 20, self.body);
            }
            for (row, defaults) in [DEFAULT_UP, CPU_UP].into_iter().enumerate() {
                let y = 306 + 35 * row as i32;
                self.label(
                    if row == 0 { "GPU" } else { "CPU" },
                    22,
                    y + 4,
                    48,
                    20,
                    self.body,
                );
                for (i, value) in defaults.into_iter().enumerate() {
                    let field = self.put(
                        "EDIT",
                        &value.to_string(),
                        75 + 107 * i as i32,
                        y,
                        95,
                        28,
                        WS_TABSTOP | WS_BORDER | ES_NUMBER as u32,
                        1020 + 4 * row + i,
                        self.body,
                    );
                    SendMessageW(field, EM_LIMITTEXT, 3, 0);
                    if row == 0 {
                        self.ctl.fields[i] = field;
                    } else {
                        self.ctl.cpu_fields[i] = field;
                    }
                }
            }
            self.ctl.apply = self.button("应用阈值", 22, 382, 110, APPLY);
            self.ctl.pause = self.button("暂停控制", 142, 382, 110, PAUSE);
            self.ctl.hint = self.label("", 262, 387, 240, 22, self.body);
            self.ctl.list = self.put(
                "COMBOBOX",
                "",
                22,
                430,
                173,
                174,
                WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
                1030,
                self.body,
            );
            for n in LEVELS {
                SendMessageW(
                    self.ctl.list,
                    CB_ADDSTRING,
                    0,
                    wide(&gear_label(n)).as_ptr() as LPARAM,
                );
            }
            SendMessageW(self.ctl.list, CB_SETCURSEL, 0, 0);
            self.ctl.manual = self.button("设为手动", 209, 427, 115, MANUAL);
            self.ctl.automatic = self.button("恢复电脑自动", 338, 427, 160, AUTO);
            self.ctl.detail = self.label(
                "关小窗只收进托盘，不会停止联动。",
                22,
                480,
                475,
                22,
                self.body,
            );
            self.label("设备 IPv4", 22, 516, 175, 20, self.body);
            self.label("设备令牌（留空沿用）", 185, 516, 180, 20, self.body);
            self.ctl.ip = self.put(
                "EDIT",
                "",
                22,
                538,
                150,
                27,
                WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32,
                1040,
                self.body,
            );
            self.ctl.token = self.put(
                "EDIT",
                "",
                185,
                538,
                180,
                27,
                WS_TABSTOP | WS_BORDER | ES_PASSWORD as u32 | ES_AUTOHSCROLL as u32,
                1041,
                self.body,
            );
            SendMessageW(self.ctl.ip, EM_LIMITTEXT, 15, 0);
            SendMessageW(self.ctl.token, EM_LIMITTEXT, 32, 0);
            self.ctl.save_device = self.button("验证并保存", 378, 535, 120, SAVE_DEVICE);
            self.ctl.device_hint = self.label("", 22, 574, 477, 42, self.body);
            if let Some(cfg) = self.config.as_ref() {
                if let Ok(settings) = Config::read(cfg) {
                    Self::text(self.ctl.ip, &settings.ip);
                    let saved = settings.live && settings.read_token(cfg).is_ok();
                    Self::text(
                        self.ctl.device_hint,
                        if saved {
                            "已保存配对。只有设备地址变了才需要修改。"
                        } else {
                            "尚未配对。在本机填地址和设备令牌即可。"
                        },
                    );
                } else {
                    Self::text(self.ctl.device_hint, "首次配对请在本机填地址和设备令牌。");
                }
            } else {
                EnableWindow(self.ctl.ip, 0);
                EnableWindow(self.ctl.token, 0);
                EnableWindow(self.ctl.save_device, 0);
            }
            self.buttons(false);
        }
        unsafe fn buttons(&self, enabled: bool) {
            for h in [
                self.ctl.apply,
                self.ctl.pause,
                self.ctl.manual,
                self.ctl.automatic,
            ] {
                EnableWindow(h, enabled as i32);
            }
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
            Self::text(self.ctl.token, "");
            let (tx, rx) = mpsc::channel();
            self.setup = Some(rx);
            EnableWindow(self.ctl.save_device, 0);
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
            EnableWindow(self.ctl.save_device, 1);
            match result {
                Ok(()) => {
                    self.worker.stop();
                    match Worker::start(false, false) {
                        Ok(worker) => {
                            self.worker = worker;
                            self.status = None;
                            self.pending = None;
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
        }
        unsafe fn command(&mut self, id: usize) {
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
                }
                PAUSE => {
                    request.paused = !request.paused;
                }
                MANUAL => {
                    let selected = SendMessageW(self.ctl.list, CB_GETCURSEL, 0, 0);
                    let Some(level) = LEVELS.get(selected as usize) else {
                        return;
                    };
                    request.manual_level = Some(*level);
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
            let Some(s) = self.worker.read() else {
                self.status = None;
                Self::text(self.ctl.conn, "等待温控后台");
                Self::text(self.ctl.temp, "— °C");
                Self::text(self.ctl.cpu, "CPU — °C");
                Self::text(self.ctl.power, "未知");
                Self::text(self.ctl.gear, "—");
                self.buttons(false);
                return;
            };
            self.buttons(true);
            if !self.init_fields {
                for (h, n) in self.ctl.fields.into_iter().zip(s.thresholds.up) {
                    Self::text(h, &n.to_string());
                }
                for (h, n) in self.ctl.cpu_fields.into_iter().zip(s.cpu_up) {
                    Self::text(h, &n.to_string());
                }
                if let Some(i) = s
                    .manual_level
                    .and_then(|n| LEVELS.iter().position(|v| *v == n))
                {
                    SendMessageW(self.ctl.list, CB_SETCURSEL, i, 0);
                }
                self.init_fields = true;
            }
            Self::text(
                self.ctl.conn,
                if s.demo {
                    "演示数据"
                } else if !s.live {
                    "本机温度 · 未配对"
                } else if s.power.is_none() {
                    "离线 · 保留配对"
                } else {
                    "局域网已连接"
                },
            );
            Self::text(
                self.ctl.temp,
                &s.temp.map(|n| format!("{n} °C")).unwrap_or("— °C".into()),
            );
            Self::text(
                self.ctl.cpu,
                &match s.cpu_temp {
                    Some(t) if s.cpu_source.as_deref() == Some("Argus") => {
                        format!("CPU {t} °C · Argus")
                    }
                    Some(t) => format!("CPU {t} °C"),
                    None => "CPU 暂不可读".into(),
                },
            );
            Self::text(
                self.ctl.power,
                match s.power {
                    Some(true) => "已开启",
                    Some(false) => "已关闭",
                    None => "未知",
                },
            );
            let gear = match (s.power, s.mode.as_deref(), s.level) {
                (Some(true), Some("favorite"), Some(v)) => gear_label(v),
                (Some(true), Some("auto"), _) => "净化器自身自动".into(),
                (Some(true), Some("silent"), _) => "净化器睡眠模式".into(),
                (Some(true), _, _) => "设备当前模式".into(),
                _ => "—".into(),
            };
            Self::text(self.ctl.gear, &gear);
            let new_mode = if s.paused {
                "已暂停 · 不改档".into()
            } else if let Some(n) = s.manual_level {
                format!("手动固定 · 最爱 {n}")
            } else {
                format!("电脑自动 · 目标最爱 {}", s.target_level)
            };
            Self::text(self.ctl.mode, &new_mode);
            Self::text(
                self.ctl.pause,
                if s.paused {
                    "继续控制"
                } else {
                    "暂停控制"
                },
            );
            if let Some((c, started)) = self.pending {
                if c == s.control() {
                    self.pending = None;
                    let msg = if s.paused {
                        "已暂停"
                    } else if s.live && s.power == Some(true) && s.level == Some(s.target_level) {
                        "已回读"
                    } else {
                        "设置已应用"
                    };
                    Self::text(self.ctl.hint, msg);
                } else if started.elapsed() > Duration::from_secs(45) {
                    Self::text(self.ctl.hint, "后台尚未确认");
                    self.pending = None;
                }
            }
            let detail = s.device_error.as_deref().unwrap_or_else(|| {
                if s.sensor_error.is_some() {
                    "温度暂不可读；自动档保持，仍可手动选档。"
                } else if s.control_error {
                    "配置无效，仍使用上次有效设置。"
                } else if !s.live && !s.demo {
                    "尚未配对：需要时从项目里打开 Pair-Device.cmd。"
                } else {
                    "CPU 75/85/95/100°C → 4/5/6/7 档；自动取较高档。"
                }
            });
            Self::text(self.ctl.detail, detail);
            if self.last_stamp != s.expires {
                self.last_stamp = s.expires;
                if let Some(t) = s.temp {
                    if self.history.len() >= 30 {
                        self.history.remove(0);
                    }
                    self.history.push(t as i32);
                }
                let chart = RECT {
                    left: 23,
                    top: 193,
                    right: 498,
                    bottom: 237,
                };
                InvalidateRect(self.hwnd, &chart, 0);
            }
            self.status = Some(s);
        }
        unsafe fn draw(&self) {
            let mut ps: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(self.hwnd, &mut ps);
            FillRect(dc, &ps.rcPaint, self.brush);
            let tile = CreateSolidBrush(hex(0xdcebee));
            for r in [
                RECT {
                    left: 22,
                    top: 87,
                    right: 247,
                    bottom: 182,
                },
                RECT {
                    left: 263,
                    top: 87,
                    right: 498,
                    bottom: 182,
                },
                RECT {
                    left: 23,
                    top: 193,
                    right: 498,
                    bottom: 237,
                },
            ] {
                FillRect(dc, &r, tile);
            }
            DeleteObject(tile);
            let n = self.history.len();
            if n > 1 {
                let pen = CreatePen(0, 2, hex(0x087c72));
                let old = SelectObject(dc, pen);
                for (i, t) in self.history.iter().enumerate() {
                    let x = 35 + (i * 451 / (n - 1)) as i32;
                    let y = 230 - (t.clamp(&30, &100) - 30) * 30 / 70;
                    if i == 0 {
                        MoveToEx(dc, x, y, null_mut());
                    } else {
                        LineTo(dc, x, y);
                    }
                }
                SelectObject(dc, old);
                DeleteObject(pen);
            }
            EndPaint(self.hwnd, &ps);
        }
        unsafe fn tray(&mut self, op: u32) {
            let mut d: NOTIFYICONDATAW = zeroed();
            d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            d.hWnd = self.hwnd;
            d.uID = 1;
            d.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
            d.hIcon = self.icon;
            d.uCallbackMessage = TRAY_MSG;
            let title = wide("温度联动 · 米家净化器 2");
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
                    Self::text(self.ctl.fields[0], "54");
                    Self::text(self.ctl.cpu_fields[0], "74");
                    APPLY
                }
                1 if s.thresholds.up[0] == 54 && s.cpu_up == [74, 85, 95, 100] => {
                    r.out.push("GPU_CPU_THRESHOLDS=PASS".into());
                    SendMessageW(self.ctl.list, CB_SETCURSEL, 3, 0);
                    MANUAL
                }
                2 if s.manual_level == Some(6) && s.target_level == 6 => {
                    r.out.push("MANUAL_6=PASS".into());
                    AUTO
                }
                3 if s.manual_level.is_none() => {
                    r.out.push("BACK_TO_AUTO=PASS".into());
                    PAUSE
                }
                4 if s.paused => {
                    r.out.push("PAUSE=PASS".into());
                    CLOSE_PANEL
                }
                5 if IsWindowVisible(self.hwnd) == 0 => {
                    r.out.push("HIDDEN_TO_TRAY=PASS".into());
                    if self.did_tray {
                        r.out.push("TRAY_ICON_REGISTERED=PASS".into());
                    }
                    r.step += 1;
                    PostMessageW(self.hwnd, TRAY_MSG, 1, WM_LBUTTONUP as LPARAM);
                    return;
                }
                6 if IsWindowVisible(self.hwnd) != 0 => {
                    r.out.push("REOPENED=PASS".into());
                    r.ok = self.did_tray;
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
                                a.worker.stop();
                                thermal_purifier::shutdown_power_off(&config);
                            }
                        }
                        return 0;
                    }
                    WM_CREATE => {
                        a.hwnd = hwnd;
                        a.construct();
                        a.tray(NIM_ADD);
                        SetTimer(hwnd, 1, 700, None);
                        return 0;
                    }
                    WM_TIMER => {
                        if IsWindowVisible(hwnd) != 0 || a.trial.is_some() {
                            a.refresh();
                        }
                        a.trial();
                        return 0;
                    }
                    WM_COMMAND => {
                        a.command(w & 0xffff);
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
                    WM_CTLCOLORSTATIC => {
                        SetBkMode(w as _, TRANSPARENT as i32);
                        SetTextColor(w as _, hex(0x16323c));
                        return a.brush as LRESULT;
                    }
                    WM_PAINT => {
                        a.draw();
                        return 0;
                    }
                    WM_SIZE if w == SIZE_MINIMIZED as usize && a.did_tray => {
                        ShowWindow(hwnd, SW_HIDE);
                        return 0;
                    }
                    WM_CLOSE if a.did_tray => {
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
            let class = wide(if test {
                "ThermalPurifierRustTray.Test"
            } else {
                CLASS
            });
            let mutex = CreateMutexW(
                null(),
                1,
                wide(if test {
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
            let brush = CreateSolidBrush(hex(0xf1f6f7));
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
                brush,
                status: None,
                pending: None,
                init_fields: false,
                history: Vec::new(),
                last_stamp: 0,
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
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
            let mut bounds = RECT {
                left: 0,
                top: 0,
                right: 520,
                bottom: 624,
            };
            AdjustWindowRectEx(&mut bounds, style, 0, 0);
            let h = CreateWindowExW(
                0,
                class.as_ptr(),
                wide("温度联动 · 米家净化器 2").as_ptr(),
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
            for font in [a.body, a.title, a.stats] {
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
    let mut args = std::env::args_os().skip(1);
    if let Some(mode) = args
        .next()
        .filter(|a| a == "--internal-worker" || a == "--internal-demo")
    {
        let Some(path) = args.next().map(std::path::PathBuf::from) else {
            std::process::exit(2);
        };
        if thermal_purifier::tray_worker(&mode.to_string_lossy(), &path).is_err() {
            std::process::exit(1);
        }
        return;
    }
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
