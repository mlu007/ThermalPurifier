// Graphite native controls. All drawing happens on the UI thread; graphs
// use only samples from this monitor session and break across missing data.
use std::sync::atomic::{AtomicI32, Ordering};
use windows_sys::Win32::{
    Graphics::{
        Dwm::DwmSetWindowAttribute,
        Gdi::{self as gd, SetBkColor, HDC},
    },
    UI::{
        Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED},
        HiDpi::{
            GetDpiForSystem, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE,
        },
    },
};
const W: i32 = 752;
const H: i32 = 562;
const BG: u32 = 0x1D1E20;
const CARD: u32 = 0x27282B;
const EDGE: u32 = 0x37393E;
const EDIT_BG: u32 = 0x1C1D20;
const TEXT: u32 = 0xF0F1F3;
const SOFT: u32 = 0xACB0B8;
const DIM: u32 = 0x8C929C;
const CPU: u32 = 0x67CCFF;
const GPU: u32 = 0xF782B2;
const FAN: u32 = 0x64DFBD;
const ALERT: u32 = 0xF8BC70;
const ACCENT: u32 = 0x7CCDFB;
const READINGS: usize = 60;
static SCALE: AtomicI32 = AtomicI32::new(96);
fn u(v: i32) -> i32 {
    (v * SCALE.load(Ordering::Relaxed) + 48) / 96
}
unsafe fn initialize_scale() {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
    let max_h = GetSystemMetrics(SM_CYSCREEN) * 96 / (H + 92);
    let max_w = GetSystemMetrics(SM_CXSCREEN) * 96 / (W + 24);
    SCALE.store(
        (GetDpiForSystem() as i32).min(max_h).min(max_w).max(72),
        Ordering::Relaxed,
    );
}
unsafe fn dark_caption(hwnd: HWND) {
    let yes = 1i32;
    DwmSetWindowAttribute(hwnd, 20, (&yes as *const i32).cast(), 4);
}
fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: u(x),
        top: u(y),
        right: u(x + w),
        bottom: u(y + h),
    }
}
unsafe fn fill(dc: HDC, r: &RECT, color: u32) {
    let b = CreateSolidBrush(hex(color));
    FillRect(dc, r, b);
    DeleteObject(b);
}
unsafe fn rounded(dc: HDC, r: &RECT, radius: i32, color: u32, edge: u32) {
    let b = CreateSolidBrush(hex(color));
    let p = CreatePen(0, 1, hex(edge));
    let ob = SelectObject(dc, b);
    let op = SelectObject(dc, p);
    gd::RoundRect(
        dc,
        r.left,
        r.top,
        r.right,
        r.bottom,
        u(2 * radius),
        u(2 * radius),
    );
    SelectObject(dc, ob);
    SelectObject(dc, op);
    DeleteObject(b);
    DeleteObject(p);
}
unsafe fn segment(dc: HDC, from: (i32, i32), to: (i32, i32), width: i32, c: u32) {
    let p = CreatePen(0, u(width).max(1), hex(c));
    let old = SelectObject(dc, p);
    MoveToEx(dc, u(from.0), u(from.1), null_mut());
    LineTo(dc, u(to.0), u(to.1));
    SelectObject(dc, old);
    DeleteObject(p);
}
unsafe fn dot(dc: HDC, x: i32, y: i32, r: i32, c: u32) {
    rounded(dc, &rect(x - r, y - r, 2 * r, 2 * r), r, c, c);
}
unsafe fn label(dc: HDC, font: HFONT, c: u32, mut r: RECT, s: &str, align: u32) {
    let old = SelectObject(dc, font);
    SetBkMode(dc, TRANSPARENT as _);
    SetTextColor(dc, hex(c));
    let w = wide(s);
    gd::DrawTextW(
        dc,
        w.as_ptr(),
        -1,
        &mut r,
        gd::DT_VCENTER | gd::DT_SINGLELINE | gd::DT_NOPREFIX | gd::DT_END_ELLIPSIS | align,
    );
    SelectObject(dc, old);
}
unsafe fn get_label(h: HWND) -> String {
    let mut buf = [0u16; 260];
    let n = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}
unsafe fn controls(controls: &[HWND], show: bool) {
    for &h in controls {
        ShowWindow(h, if show { SW_SHOWNA } else { SW_HIDE });
    }
}
impl App {
    unsafe fn construct(&mut self) {
        self.body = Self::font(14, 450);
        self.title = Self::font(16, 600);
        self.stats = Self::font(32, 600);
        self.small = Self::font(13, 400);
        for (i, name) in ["实时监控", "调温策略", "设备与启动"]
            .into_iter()
            .enumerate()
        {
            self.ctl.tabs[i] = self.button(name, 206 + i as i32 * 105, 0, 103, 54, TAB + i);
        }
        self.ctl.automatic = self.button("自动调档", 41, 452, 122, 40, AUTO);
        for (i, level) in LEVELS.into_iter().enumerate() {
            self.ctl.levels[i] = self.button(
                &format!("{level}"),
                176 + 83 * i as i32,
                452,
                76,
                40,
                GEAR + i,
            );
        }
        self.ctl.pause = self.button("暂停联动", 596, 452, 115, 40, PAUSE);
        for i in 0..4 {
            let x = 243 + 120 * i as i32;
            let style = ES_CENTER as u32 | ES_NUMBER as u32 | WS_TABSTOP;
            self.ctl.cpu_fields[i] =
                self.put("EDIT", "", x, 192, 81, 23, style, 1200 + i, self.title);
            self.ctl.fields[i] = self.put("EDIT", "", x, 250, 81, 23, style, 1210 + i, self.title);
            for h in [self.ctl.cpu_fields[i], self.ctl.fields[i]] {
                SendMessageW(h, EM_LIMITTEXT, 3, 0);
            }
        }
        self.ctl.fan_max = self.put("EDIT", "4", 204, 421, 59, 23, ES_CENTER as u32 | ES_NUMBER as u32 | WS_TABSTOP, 1230, self.title);
        SendMessageW(self.ctl.fan_max, EM_LIMITTEXT, 1, 0);
        self.ctl.sampling = self.put("EDIT", "10", 524, 421, 68, 23, ES_CENTER as u32 | ES_NUMBER as u32 | WS_TABSTOP, 1231, self.title);
        SendMessageW(self.ctl.sampling, EM_LIMITTEXT, 3, 0);
        self.ctl.recover_off = self.button("异常恢复", 557, 369, 154, 34, RECOVERY);
        self.ctl.reset = self.button("恢复默认", 468, 449, 112, 40, RESET);
        self.ctl.apply = self.button("保存阈值", 591, 449, 120, 40, APPLY);
        self.ctl.hint = self.put("STATIC", "", 0, 0, 0, 0, 0, 0, self.body);
        self.ctl.device_hint = self.put("STATIC", "", 0, 0, 0, 0, 0, 0, self.body);
        let style = ES_AUTOHSCROLL as u32 | WS_TABSTOP;
        self.ctl.ip = self.put("EDIT", "", 53, 166, 160, 22, style, 1220, self.body);
        self.ctl.token = self.put(
            "EDIT",
            "",
            255,
            166,
            301,
            22,
            style | ES_PASSWORD as u32,
            1221,
            self.body,
        );
        SendMessageW(self.ctl.ip, EM_LIMITTEXT, 15, 0);
        SendMessageW(self.ctl.token, EM_LIMITTEXT, 32, 0);
        self.ctl.save_device = self.button("验证并保存", 586, 156, 125, 40, SAVE_DEVICE);
        self.ctl.login = self.button("登录自启", 574, 266, 137, 36, LOGIN);
        self.ctl.power_start = self.button("启动时开机", 574, 328, 137, 36, START_DEVICE);
        self.ctl.allow_cpu = self.button("处理器温度", 574, 390, 137, 36, CPU_INPUT);
        self.ctl.pair_help = self.button("首次配对", 599, 83, 112, 30, PAIR_HELP);
        self.ctl.sensor_help = self.button("安装驱动", 456, 390, 108, 36, SENSOR_HELP);
        self.load_settings();
        let needs_pair = self.trial.is_none() && self.config.as_ref().is_some_and(|p| !Config::read(p).is_ok_and(|c| c.live));
        self.switch(if needs_pair { 2 } else { 0 });
        self.refresh_view();
    }
    unsafe fn load_settings(&mut self) {
        if let Some(ref path) = self.config {
            self.login_setting = login_status();
            if let Ok(cfg) = Config::read(path) {
                self.open_setting = cfg.live && cfg.open_on_start;
                if self.page == 2 && get_label(self.ctl.ip).is_empty() {
                    Self::text(self.ctl.ip, &cfg.ip);
                }
            }
        }
    }
    unsafe fn clear_secret(&self) {
        SetWindowTextW(self.ctl.token, wide("").as_ptr());
        SendMessageW(
            self.ctl.token,
            windows_sys::Win32::UI::Controls::EM_EMPTYUNDOBUFFER,
            0,
            0,
        );
    }
    unsafe fn switch(&mut self, page: usize) {
        if self.page == 2 && page != 2 {
            self.clear_secret();
        }
        self.page = page;
        let c = &self.ctl;
        controls(&[c.automatic, c.pause], page == 0);
        controls(&c.levels, page == 0);
        controls(&c.fields, page == 1);
        controls(&c.cpu_fields, page == 1);
        controls(&[c.apply, c.reset, c.fan_max, c.sampling, c.recover_off], page == 1);
        if page == 1 { Self::text(c.sampling, &self.status.as_ref().map_or(10, |s| s.poll_seconds).to_string()); Self::text(c.fan_max, &self.status.as_ref().map_or(default_fan_max(), |s| s.fan_max).to_string()); }
        controls(
            &[
                c.ip,
                c.token,
                c.save_device,
                c.login,
                c.power_start,
                c.allow_cpu,
                c.pair_help,
                c.sensor_help,
            ],
            page == 2,
        );
        if page == 2 {
            self.load_settings();
        }
        self.buttons();
        self.repaint();
    }
    unsafe fn write_fields(&self, gpu: [u8; 4], cpu: [u8; 4]) {
        for i in 0..4 {
            Self::text(self.ctl.fields[i], &gpu[i].to_string());
            Self::text(self.ctl.cpu_fields[i], &cpu[i].to_string());
        }
    }
    unsafe fn page_command(&mut self, id: usize) -> bool {
        let c = &self.ctl;
        match id {
            id if (TAB..TAB + 3).contains(&id) => {
                self.switch(id - TAB);
                return true;
            }
            RESET => {
                self.write_fields(DEFAULT_UP, CPU_UP);
                Self::text(c.fan_max, "4");
                Self::text(c.sampling, "10");
                Self::text(c.hint, "已填入默认值，保存后生效。");
            }
            PAIR_HELP => {
                let choice = MessageBoxW(self.hwnd, wide("1. 先在米家绑定自己的米家空气净化器 2。\n2. 电脑和净化器接到同一局域网，从路由器取得净化器 IPv4。\n3. 使用自己的米家账号获取该设备的 miIO 令牌（不是账号密码），填入后点「验证并保存」。\n\n本应用不会收集米家密码或上传令牌。是否打开开源工具的取令牌文档？").as_ptr(), wide("首次配对").as_ptr(), MB_YESNO | MB_DEFBUTTON2 | MB_ICONINFORMATION);
                if choice == IDYES {
                    windows_sys::Win32::UI::Shell::ShellExecuteW(self.hwnd, wide("open").as_ptr(), wide("https://python-miio.readthedocs.io/en/latest/discovery.html").as_ptr(), null(), null(), SW_SHOWNORMAL);
                }
            }
            SENSOR_HELP => {
                if sensor_setup::ready() { Self::text(c.device_hint,"CPU 温度服务已经在运行。"); self.repaint(); return true; }
                let choice = MessageBoxW(self.hwnd, wide("安装软件内置的官方签名驱动和只读 CPU 温度服务？Windows 将要求管理员确认。驱动窗口中请保留默认的签名检查，不要选择无签名版本。").as_ptr(), wide("安装 CPU 温度驱动").as_ptr(), MB_YESNO | MB_DEFBUTTON2 | MB_ICONINFORMATION);
                if choice == IDYES {
                    if let Ok(exe) = std::env::current_exe() {
                        use std::os::windows::ffi::OsStrExt;
                        let target: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
                        let ret = windows_sys::Win32::UI::Shell::ShellExecuteW(self.hwnd, wide("runas").as_ptr(), target.as_ptr(), wide("--install-cpu-driver").as_ptr(), null(), SW_SHOWNORMAL);
                        if ret as isize <= 32 { Self::text(c.device_hint,"没有启动安装，未更改系统。"); }
                    }
                }
            }
            CPU_INPUT if self.config.is_some() && self.setup.is_none() => {
                let on = !self.worker.signal.permits_cpu();
                match app_profile::set_cpu(&self.worker.panel, on) {
                    Ok(()) => {
                        self.worker.signal.set_cpu(on);
                        self.worker.wake();
                        Self::text(
                            c.device_hint,
                            if on {
                                "已启用只读 CPU 温度监控。"
                            } else {
                                "已停用 CPU 扩展，GPU 独立调档。"
                            },
                        );
                    }
                    Err(_) => Self::text(c.device_hint, "无法保存 CPU 温度源。"),
                }
            }
            START_DEVICE if self.config.is_some() && self.setup.is_none() => {
                let on = !self.open_setting;
                match app_profile::set_open_on_start(self.config.as_ref().unwrap(), on) {
                    Ok(()) => {
                        self.open_setting = on;
                        Self::text(c.device_hint, "已保存，下次启动应用时生效。");
                    }
                    Err(_) => Self::text(c.device_hint, "请先验证净化器，再设置联动。"),
                }
            }
            LOGIN if self.config.is_some() && self.setup.is_none() => {
                match set_login(self.login_setting == LoginStatus::Off) {
                    Ok(v) => {
                        self.login_setting = v;
                        Self::text(c.device_hint, "登录启动设置已保存。");
                    }
                    Err(e) => Self::text(c.device_hint, e),
                }
            }
            _ => return false,
        }
        self.buttons();
        true
    }
    unsafe fn buttons(&self) {
        let c = &self.ctl;
        let ready = self.status.is_some();
        EnableWindow(c.fan_max, ready as i32);
        EnableWindow(c.sampling, ready as i32);
        let cap = self.status.as_ref().map_or(default_fan_max(), |s| s.fan_max);
        for (gear, &h) in c.levels.iter().enumerate() {
            EnableWindow(h, (ready && gear as u8 <= cap) as i32);
        }
        Self::text(c.recover_off, if self.status.as_ref().is_none_or(|s| s.recover_off) {
            "异常恢复：开"
        } else {
            "异常恢复：关"
        });
        for &h in c
            .fields
            .iter()
            .chain(c.cpu_fields.iter())
            .chain([c.apply, c.reset, c.pause, c.automatic, c.recover_off].iter())
        {
            EnableWindow(h, ready as i32);
        }
        let can_save = self.config.is_some() && self.setup.is_none();
        for h in [c.ip, c.token, c.save_device, c.allow_cpu] {
            EnableWindow(h, can_save as i32);
        }
        EnableWindow(
            c.login,
            (can_save && matches!(self.login_setting, LoginStatus::Off | LoginStatus::On)) as i32,
        );
        EnableWindow(
            c.power_start,
            (can_save && self.status.as_ref().is_some_and(|s| s.live)) as i32,
        );
        Self::text(
            c.pause,
            if self.status.as_ref().is_some_and(|s| s.paused) {
                "恢复联动"
            } else {
                "暂停联动"
            },
        );
        Self::text(
            c.allow_cpu,
            if self.worker.signal.permits_cpu() {
                "已启用"
            } else {
                "未启用"
            },
        );
        Self::text(
            c.power_start,
            if self.open_setting {
                "已开启"
            } else {
                "未开启"
            },
        );
        Self::text(
            c.login,
            match self.login_setting {
                LoginStatus::On => "已开启",
                LoginStatus::Off => "未开启",
                LoginStatus::Shortcut => "快捷方式管理",
                LoginStatus::Other => "已有启动项",
            },
        );
    }
    unsafe fn repaint(&self) {
        if IsWindowVisible(self.hwnd) == 0 {
            return;
        }
        InvalidateRect(self.hwnd, null(), 0);
        let c = &self.ctl;
        for &h in c
            .tabs
            .iter()
            .chain(c.levels.iter())
            .chain(c.fields.iter())
            .chain(c.cpu_fields.iter())
            .chain(
                [
                    c.automatic,
                    c.pause,
                    c.reset,
                    c.apply,
                    c.ip,
                    c.token,
                    c.save_device,
                    c.login,
                    c.power_start,
                    c.allow_cpu,
                c.pair_help,
                c.sensor_help,
                ]
                .iter(),
            )
        {
            if IsWindowVisible(h) != 0 {
                InvalidateRect(h, null(), 0);
            }
        }
    }
    unsafe fn refresh_view(&mut self) {
        self.last_stamp = sync_now();
        let mut pt = zeroed();
        if IsWindowVisible(self.hwnd) != 0 && GetCursorPos(&mut pt) != 0 {
            let h = WindowFromPoint(pt);
            let target = if !h.is_null() && GetParent(h) == self.hwnd {
                h
            } else {
                null_mut()
            };
            if target != self.hover {
                if !self.hover.is_null() {
                    InvalidateRect(self.hover, null(), 0);
                }
                if !target.is_null() {
                    InvalidateRect(target, null(), 0);
                }
                self.hover = target;
            }
        }
        let next = self
            .worker
            .read()
            .or_else(|| self.status.clone().filter(|s| s.expires >= sync_now()));
        let mut changed = self.status != next;
        if let Some(s) = next.as_ref() {
            if self.status.as_ref().is_some_and(|old| old.poll_seconds != s.poll_seconds) { self.history.clear(); }
            let sample = if s.sample_seq == 0 { s.expires } else { s.sample_seq };
            if self.last_sample != sample {
                self.last_sample = sample;
                if self.history.len() == READINGS {
                    self.history.remove(0);
                }
                self.history.push([s.cpu_temp, s.temp]);
            }
            if !self.init_fields {
                self.write_fields(s.thresholds.up, s.cpu_up);
                Self::text(self.ctl.fan_max, &s.fan_max.to_string());
                Self::text(self.ctl.sampling, &s.poll_seconds.to_string());
                self.init_fields = true;
            }
            if let Some((want, sent)) = self.pending {
                if s.control() == want {
                    self.pending = None;
                    Self::text(self.ctl.hint, "已应用");
                    changed = true;
                } else if sent.elapsed().as_secs() > 15 {
                    self.pending = None;
                    Self::text(self.ctl.hint, "没有收到确认，请检查当前设置。");
                    changed = true;
                }
            }
        }
        if changed {
            self.status = next;
            self.buttons();
            self.repaint();
        }
    }
}

include!("drawing.rs");
