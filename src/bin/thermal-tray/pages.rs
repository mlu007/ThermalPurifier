impl App {
    unsafe fn strategy(&self, dc: HDC) {
        rounded(dc, &rect(22, 72, 708, 231), 10, CARD, EDGE);
        label(dc, self.title, TEXT, rect(41, 83, 196, 30), "升档阈值", 0);
        label(
            dc,
            self.small,
            SOFT,
            rect(187, 83, 521, 30),
            "单位 °C   ·   25 至 110   ·   相邻档至少相差 5 度",
            gd::DT_RIGHT,
        );
        segment(dc, (41, 124), (711, 124), 1, EDGE);
        label(dc, self.body, SOFT, rect(42, 131, 192, 32), "温度来源", 0);
        for i in 0..4 {
            let x = 235 + i * 120;
            label(
                dc,
                self.body,
                SOFT,
                rect(x, 131, 97, 32),
                &format!("最爱 {} 档", if i == 3 { self.status.as_ref().map_or(7, |s| s.fan_max) } else { LEVELS[1 + i as usize] }),
                gd::DT_CENTER,
            );
            for y in [181, 239] {
                rounded(dc, &rect(x, y, 97, 44), 7, EDIT_BG, 0x484C54);
            }
        }
        for (name, c, y) in [("CPU 封装温度", CPU, 203), ("GPU 核心温度", GPU, 261)] {
            dot(dc, 46, y, 4, c);
            label(dc, self.body, TEXT, rect(60, y - 15, 166, 30), name, 0);
        }
        rounded(dc, &rect(22, 316, 708, 192), 10, CARD, EDGE);
        label(
            dc,
            self.title,
            TEXT,
            rect(41, 326, 320, 30),
            "自动模式如何选档",
            0,
        );
        for (i, t) in [
            "从最爱 2 档开始。CPU 与 GPU 分别判断，采用需要更大风量的一档。",
            "持续升温才升档，降温后延迟回落，减少反复切换。手动选档优先于自动。",

        ]
        .iter()
        .enumerate()
        {
            label(
                dc,
                self.small,
                SOFT,
                rect(41, 354 + i as i32 * 24, 672, 24),
                t,
                0,
            );
        }
        label(dc, self.small, SOFT, rect(41, 414, 159, 34), "最爱上限（7–17，默认 7）", 0);
        rounded(dc, &rect(198, 415, 71, 34), 7, EDIT_BG, 0x484C54);
        label(dc, self.small, SOFT, rect(324, 414, 193, 34), "采样间隔（5–300 秒）", 0);
        rounded(dc, &rect(518, 415, 81, 34), 7, EDIT_BG, 0x484C54);
        let hint = get_label(self.ctl.hint);
        label(
            dc,
            self.small,
            if hint == "已应用" { FAN } else { ALERT },
            rect(41, 462, 405, 29),
            &hint,
            0,
        );
    }
    unsafe fn device(&self, dc: HDC) {
        rounded(dc, &rect(22, 72, 708, 161), 10, CARD, EDGE);
        label(
            dc,
            self.title,
            TEXT,
            rect(41, 82, 250, 35),
            "米家空气净化器 2",
            0,
        );
        label(
            dc,
            self.small,
            SOFT,
            rect(270, 82, 312, 35),
            "局域网配对   ·   先只读验证，再保存",
            gd::DT_RIGHT,
        );
        label(dc, self.small, SOFT, rect(41, 121, 201, 28), "设备 IPv4", 0);
        label(
            dc,
            self.small,
            SOFT,
            rect(243, 121, 333, 28),
            "miIO 令牌  ·  32 位十六进制",
            0,
        );
        for (x, width) in [(41, 184), (243, 325)] {
            rounded(dc, &rect(x, 156, width, 40), 7, EDIT_BG, 0x484C54);
        }
        let hint = get_label(self.ctl.device_hint);
        let msg = if !hint.is_empty() {
            hint.as_str()
        } else if self.config.is_none() {
            "预览模式不读取配对信息，也不会修改系统启动项。"
        } else {
            "同一设备更换地址时可留空令牌，继续使用已保存的配对。"
        };
        label(
            dc,
            self.small,
            if hint.is_empty() { SOFT } else { ACCENT },
            rect(41, 198, 671, 31),
            msg,
            0,
        );
        rounded(dc, &rect(22, 245, 708, 263), 10, CARD, EDGE);
        let login = match self.login_setting {
            LoginStatus::Shortcut => "检测到原启动快捷方式。可在 shell:startup 目录管理。",
            LoginStatus::Other => "已存在其他路径的启动项，未覆盖。",
            _ => "仅在当前用户登录时运行，静默驻留托盘。",
        };
        for (idx, (name, hint)) in [
            ("登录 Windows 时启动应用", login),
            (
                "应用启动时开启净化器",
                "需要先配对；联动已暂停时不会自动开机。",
            ),
            (
                "CPU 温度监控",
                "只读封装温度；首次点击右侧安装并授权。",
            ),
            (
                "系统关机联动",
                "应用在托盘时，正常关机或重启会尝试关闭净化器。",
            ),
        ]
        .iter()
        .enumerate()
        {
            let y = 256 + idx as i32 * 62;
            label(dc, self.body, TEXT, rect(41, y, 405, 26), name, 0);
            label(dc, self.small, SOFT, rect(41, y + 25, if idx == 2 { 405 } else { 512 }, 25), hint, 0);
            if idx < 3 {
                segment(dc, (41, y + 58), (711, y + 58), 1, EDGE);
            }
        }
        label(
            dc,
            self.body,
            SOFT,
            rect(567, 452, 144, 36),
            "随系统关机",
            gd::DT_CENTER,
        );
    }
}
