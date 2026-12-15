impl App {
    unsafe fn draw_button(&self, d: &DRAWITEMSTRUCT) {
        // EDIT controls may leave a translated or clipped print DC on some
        // Windows builds. Give each button its own clean text and clipping state.
        let r = d.rcItem;
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        let dc = gd::CreateCompatibleDC(d.hDC);
        let bmp = gd::CreateCompatibleBitmap(d.hDC, w, h);
        if dc.is_null() || bmp.is_null() {
            if !dc.is_null() {
                gd::DeleteDC(dc);
            }
            if !bmp.is_null() {
                DeleteObject(bmp);
            }
            self.paint_button(d, d.hDC, r);
            return;
        }
        let prev = SelectObject(dc, bmp);
        self.paint_button(
            d,
            dc,
            RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            },
        );
        gd::BitBlt(d.hDC, r.left, r.top, w, h, dc, 0, 0, gd::SRCCOPY);
        SelectObject(dc, prev);
        DeleteObject(bmp);
        gd::DeleteDC(dc);
    }
    unsafe fn paint_button(&self, d: &DRAWITEMSTRUCT, dc: HDC, r: RECT) {
        let id = d.CtlID as usize;
        let h = d.hwndItem;
        let hover = self.hover == h;
        let disabled = d.itemState & ODS_DISABLED != 0;
        let pressed = d.itemState & ODS_SELECTED != 0;
        let focus = d.itemState & ODS_FOCUS != 0 && d.itemState & ODS_NOFOCUSRECT == 0;
        let name = match id {
            id if (GEAR..GEAR + 5).contains(&id) => LEVELS[id - GEAR].to_string(),
            SAVE_DEVICE => "验证并保存".to_string(),
            _ => get_label(h),
        };
        if (TAB..TAB + 3).contains(&id) {
            let current = self.page == id - TAB;
            fill(dc, &r, if hover || pressed { 0x292A2E } else { BG });
            label(
                dc,
                self.body,
                if current {
                    TEXT
                } else if hover {
                    ACCENT
                } else {
                    SOFT
                },
                r,
                &name,
                gd::DT_CENTER,
            );
            if current {
                fill(
                    dc,
                    &RECT {
                        left: u(17),
                        right: r.right - u(17),
                        top: r.bottom - u(3),
                        bottom: r.bottom,
                    },
                    ACCENT,
                );
            }
            if focus {
                fill(
                    dc,
                    &RECT {
                        left: u(10),
                        right: r.right - u(10),
                        top: r.bottom - u(3),
                        bottom: r.bottom,
                    },
                    ACCENT,
                );
            }
            return;
        }
        let s = self.status.as_ref();
        let selected = match id {
            AUTO => s.is_some_and(|x| x.manual_level.is_none() && !x.paused),
            PAUSE => s.is_some_and(|x| x.paused),
            id if (GEAR..GEAR + 5).contains(&id) => {
                s.is_some_and(|x| x.manual_level == Some(LEVELS[id - GEAR]) && !x.paused)
            }
            CPU_INPUT => self.worker.signal.permits_cpu(),
            START_DEVICE => self.open_setting,
            LOGIN => self.login_setting == LoginStatus::On,
            APPLY | SAVE_DEVICE => true,
            _ => false,
        };
        let (bg, fg, rim) = if disabled {
            (0x303135, DIM, 0x38393E)
        } else if selected && id == PAUSE {
            (0x483723, ALERT, 0x896433)
        } else if selected && matches!(id, CPU_INPUT | START_DEVICE | LOGIN) {
            (0x243C37, FAN, 0x417568)
        } else if selected {
            (
                if pressed {
                    0x56ABDB
                } else if hover {
                    0x9FDBFC
                } else {
                    ACCENT
                },
                0x122532,
                ACCENT,
            )
        } else if pressed {
            (0x283441, ACCENT, ACCENT)
        } else if hover {
            (0x42454D, TEXT, 0x5B616B)
        } else {
            (0x33353A, TEXT, 0x454950)
        };
        fill(dc, &r, CARD);
        rounded(dc, &r, 7, bg, if focus { TEXT } else { rim });
        label(
            dc,
            if (GEAR..GEAR + 5).contains(&id) {
                self.title
            } else {
                self.body
            },
            fg,
            r,
            &name,
            gd::DT_CENTER,
        );
    }
    unsafe fn draw(&self) {
        let mut ps: PAINTSTRUCT = zeroed();
        let target = BeginPaint(self.hwnd, &mut ps);
        let dc = gd::CreateCompatibleDC(target);
        let bitmap = gd::CreateCompatibleBitmap(target, u(W), u(H));
        if dc.is_null() || bitmap.is_null() {
            if !dc.is_null() {
                gd::DeleteDC(dc);
            }
            if !bitmap.is_null() {
                DeleteObject(bitmap);
            }
            self.render(target);
        } else {
            let old = SelectObject(dc, bitmap);
            self.render(dc);
            gd::BitBlt(target, 0, 0, u(W), u(H), dc, 0, 0, gd::SRCCOPY);
            SelectObject(dc, old);
            DeleteObject(bitmap);
            gd::DeleteDC(dc);
        }
        EndPaint(self.hwnd, &ps);
    }
    unsafe fn render(&self, dc: HDC) {
        let s = self.status.as_ref();
        fill(dc, &rect(0, 0, W, H), BG);
        // Little airflow glyph: upward-flowing separated arcs, not a borrowed logo.
        for (i, y) in [20, 27, 34].into_iter().enumerate() {
            let x = 23 + (i as i32 - 1).abs() * 4;
            segment(dc, (x, y), (44, y), 2, ACCENT);
            segment(dc, (44, y), (48, y - 4), 2, ACCENT);
        }
        label(
            dc,
            self.title,
            TEXT,
            rect(59, 0, 140, 54),
            "ThermalPurifier",
            0,
        );
        let (state, color) = match s {
            Some(v) if v.demo => ("演示数据", ALERT),
            Some(v) if !v.live => ("未配对", SOFT),
            Some(v) if v.device_error.is_some() => ("连接异常", ALERT),
            Some(v) if v.power == Some(false) => ("净化器已关", SOFT),
            Some(v) if v.power == Some(true) => ("设备在线", FAN),
            _ => ("正在读取", SOFT),
        };
        dot(dc, 635, 27, 4, color);
        label(dc, self.body, color, rect(650, 0, 90, 54), state, 0);
        segment(dc, (0, 54), (W, 54), 1, EDGE);
        match self.page {
            1 => self.strategy(dc),
            2 => self.device(dc),
            _ => self.overview(dc),
        }
        segment(dc, (0, 521), (W, 521), 1, EDGE);
        let foot = match s {
            Some(v) if v.demo => "演示模式：模拟温度和风量，不会连接真实设备。",
            Some(v) if v.control_error => "调档设置不可用，已保留上次有效值。",
            Some(v) if !v.live => "仅监控电脑温度。请在「设备与启动」中验证净化器。",
            Some(v) if v.device_error.is_some() => {
                "未确认设备状态，请检查局域网、净化器电源和设备地址。"
            }
            Some(v) if v.paused => "联动已暂停，保留当前风量。点击「恢复联动」继续。",
            Some(v) if v.temp.is_none() && v.cpu_temp.is_none() => {
                "暂无可靠温度。自动调档已等待，仍可手动选档。"
            }
            Some(v) if v.sensor_error.is_some() => {
                "GPU 温度暂不可用，请检查 NVIDIA 驱动。CPU 可用时继续调档。"
            }
            Some(_) => "用稳固支架将笔记本架在顶出风口上方，留出进风空隙。",
            None => "正在连接本地监控线程…",
        };
        label(dc, self.small, SOFT, rect(23, 522, 603, 39), foot, 0);
        label(
            dc,
            self.small,
            DIM,
            rect(621, 522, 108, 39),
            concat!("v", env!("CARGO_PKG_VERSION")),
            gd::DT_RIGHT,
        );
    }
    unsafe fn overview(&self, dc: HDC) {
        let s = self.status.as_ref();
        let cpu = s.and_then(|v| v.cpu_temp);
        let gpu = s.and_then(|v| v.temp);
        let cpu_name = match s {
            Some(v) if v.demo => "演示 · CPU Package",
            Some(v) if v.cpu_source.as_deref() == Some("Argus") => "Argus · CPU Package",
            Some(v) if v.argus_enabled => "等待 Argus 温度源",
            _ => "可在设备页启用 CPU",
        };
        let gpu_name = match s {
            Some(v) if v.demo => "演示 · GPU 温度",
            Some(v) if v.sensor_error.is_some() => "NVML 暂不可用",
            _ => "NVIDIA · NVML",
        };
        let fan_name = match s {
            Some(v) if v.demo => "演示 · 最爱模式",
            Some(v) if !v.live => "等待配对",
            Some(v) if v.power == Some(false) => "净化器已关闭",
            Some(v) if v.mode.as_deref() == Some("favorite") => "米家 2 · 最爱模式",
            Some(v) if v.power == Some(true) => "设备非最爱模式",
            _ => "等待设备回读",
        };
        for (i, (name, reading, detail, c)) in [
            ("CPU 温度", cpu, cpu_name, CPU),
            ("GPU 温度", gpu, gpu_name, GPU),
            ("当前风量", s.and_then(|v| v.level), fan_name, FAN),
        ]
        .into_iter()
        .enumerate()
        {
            let x = 22 + 240 * i as i32;
            rounded(dc, &rect(x, 72, 228, 112), 10, CARD, EDGE);
            dot(dc, x + 22, 94, 4, c);
            label(dc, self.body, SOFT, rect(x + 34, 79, 155, 28), name, 0);
            let value = reading.map_or_else(|| "—".to_owned(), |v| format!("{v}"));
            label(
                dc,
                self.stats,
                if reading.is_some() { TEXT } else { DIM },
                rect(x + 18, 103, 90, 44),
                &value,
                0,
            );
            if reading.is_some() {
                let px = match value.len() {
                    1 => 43,
                    2 => 63,
                    _ => 83,
                };
                label(
                    dc,
                    self.title,
                    c,
                    rect(x + px, 113, 42, 28),
                    if i == 2 { "档" } else { "°C" },
                    0,
                );
            }
            label(dc, self.small, SOFT, rect(x + 19, 146, 202, 28), detail, 0);
            if i != 2 && reading.is_some() {
                self.spark(dc, i, c, rect(x + 125, 108, 84, 33));
            } else if i == 2 {
                let rank = reading.and_then(|level| LEVELS.iter().position(|v| *v == level));
                for j in 0..5 {
                    let h = 8 + 6 * j;
                    let color = if rank.is_some_and(|r| j <= r as i32) {
                        FAN
                    } else {
                        0x40454B
                    };
                    rounded(dc, &rect(x + 133 + 16 * j, 141 - h, 10, h), 2, color, color);
                }
            }
        }
        rounded(dc, &rect(22, 197, 708, 194), 10, CARD, EDGE);
        label(dc, self.title, TEXT, rect(41, 204, 100, 32), "温度趋势", 0);
        segment(dc, (160, 220), (179, 220), 2, CPU);
        label(dc, self.small, SOFT, rect(186, 204, 45, 32), "CPU", 0);
        segment(dc, (238, 220), (257, 220), 2, GPU);
        label(dc, self.small, SOFT, rect(264, 204, 45, 32), "GPU", 0);
        let every = s.map_or(10, |v| v.poll_seconds);
        label(
            dc,
            self.small,
            SOFT,
            rect(445, 204, 266, 32),
            &format!("每 {every} 秒采样  ·  最近 {READINGS} 次"),
            gd::DT_RIGHT,
        );
        let top = if self.history.iter().flatten().flatten().any(|v| *v > 100) {
            130
        } else {
            100
        };
        let low = if self.history.iter().flatten().flatten().any(|v| *v < 20) {
            0
        } else {
            20
        };
        let left = 85;
        let right = 707;
        let start = 251;
        let bottom = 368;
        for i in 0..=4 {
            let y = start + (bottom - start) * i / 4;
            let shade = if i == 4 { 0x474A50 } else { 0x383A3F };
            segment(dc, (left, y), (right + 1, y), 1, shade);
            label(
                dc,
                self.small,
                DIM,
                rect(32, y - 11, 43, 22),
                &format!("{}°", top - (top - low) * i / 4),
                gd::DT_RIGHT,
            );
        }
        for i in 0..=10 {
            let x = left + (right - left) * i / 10;
            segment(dc, (x, start), (x, bottom), 1, 0x383A3F);
        }
        for (series, c) in [CPU, GPU].into_iter().enumerate() {
            let mut prev = None;
            for (i, sample) in self.history.iter().enumerate() {
                let x = right
                    - (self.history.len() - 1 - i) as i32 * (right - left) / (READINGS as i32 - 1);
                let current = sample[series].map(|t| {
                    (
                        x,
                        bottom - (t as i32 - low) * (bottom - start) / (top - low),
                    )
                });
                if let (Some(a), Some(b)) = (prev, current) {
                    segment(dc, a, b, 2, c);
                }
                if let Some((x, y)) = current {
                    if i + 1 == self.history.len() {
                        dot(dc, x, y, 4, c);
                    } else if prev.is_none() {
                        dot(dc, x, y, 2, c);
                    }
                }
                prev = current;
            }
        }
        if self.history.len() < 2 {
            label(
                dc,
                self.small,
                SOFT,
                rect(left, 288, right - left, 34),
                "等待更多采样",
                gd::DT_CENTER,
            );
        }
        rounded(dc, &rect(22, 404, 708, 104), 10, CARD, EDGE);
        label(dc, self.title, TEXT, rect(41, 410, 98, 34), "风量控制", 0);
        let mode = match s {
            Some(v) if v.paused => "已暂停".to_string(),
            Some(v) if v.manual_level.is_some() => format!("手动 · 最爱 {} 档", v.target_level),
            Some(v) if v.temp.is_some() || v.cpu_temp.is_some() => {
                format!("自动 · 目标 {} 档", v.target_level)
            }
            _ => "等待采样".into(),
        };
        label(dc, self.body, ACCENT, rect(141, 410, 250, 34), &mode, 0);
        let hint = get_label(self.ctl.hint);
        label(
            dc,
            self.small,
            SOFT,
            rect(388, 410, 323, 34),
            if hint.is_empty() {
                "点击档位即可手动接管"
            } else {
                &hint
            },
            gd::DT_RIGHT,
        );
    }
    unsafe fn spark(&self, dc: HDC, series: usize, c: u32, r: RECT) {
        let start = self.history.len().saturating_sub(22);
        let visible = &self.history[start..];
        let pen = CreatePen(0, u(1).max(1), hex(c));
        let old = SelectObject(dc, pen);
        let mut active = false;
        for (i, pair) in visible.iter().enumerate() {
            if let Some(t) = pair[series] {
                let x = r.right - (visible.len() - 1 - i) as i32 * (r.right - r.left) / 21;
                let y = r.bottom - ((t as i32).clamp(20, 100) - 20) * (r.bottom - r.top) / 80;
                if active {
                    LineTo(dc, x, y);
                } else {
                    MoveToEx(dc, x, y, null_mut());
                }
                active = true;
            } else {
                active = false;
            }
        }
        SelectObject(dc, old);
        DeleteObject(pen);
    }
}
include!("pages.rs");
