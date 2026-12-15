# ThermalPurifier

**用米家空气净化器的顶出风，给笔记本辅助散热。** 把笔记本稳稳架在净化器上方，让向上的气流吹向机身底部。ThermalPurifier 读取电脑的 CPU / GPU 温度，在局域网内自动调节米家空气净化器 2 的风量。不用在玩游戏或渲染时来回拿手机调档。

[下载 Windows x64 便携版](https://github.com/mlu007/ThermalPurifier/releases/latest)

## 这个项目是怎么用的？

- 这个摆法针对**底部进风**的笔记本：用独立承重、稳固的开放式支架把电脑架在净化器上方，勿把电脑直接压在净化器格栅上。顶出风口和电脑底部进风口之间要有明显空隙，也不要遮住净化器侧面进风或电脑侧、后方排风。
- 软件只控制**外部辅助风量**，不改电脑原有风扇和温控。实际效果取决于机型、风道、摆放和负载。本项目验证了控制联动，尚未发布同一台设备的降温对照测试，不承诺固定降温幅度。
- 这是独立项目，不是小米官方的散热用法。[小米空气净化器 2 说明书](https://app-common.ks3-cn-beijing.ksyun.com/home_zhimi/737b8868e70174635222f258d254fb5d.pdf)要求保持通风和稳定、不要向风口伸入异物。[社区实测案例](https://www.sohu.com/a/201647801_444417)和[个人搭配记录](https://post.smzdm.com/p/agq2m7gd/)用的是 Pro / 4 Pro，可参考摆法，不能把它们的结果当成 2 代实测。

## 有什么好用的？

- **五档自动调节，也能随时接管。** 自动模式使用净化器「最爱」模式的 2、4、5、6、7 档，由电脑决定档位，不用净化器自己的自动模式。CPU 和 GPU 分别判断，取需要的较高档位；升降档有延迟和回差，避免在阈值附近反复切换。想安静一点，也可以手动选档或暂停控制。
- **阈值可以自己调。** CPU 默认从 75、85、95、100 °C 开始依次升到最爱 4、5、6、7 档；GPU 默认升档阈值为 55、65、75、85 °C。两组阈值各自可改。温度越过阈值不代表立刻切档。
- **关窗缩到托盘，一个 EXE 就能运行。** 日常不用开浏览器，也不用部署 Home Assistant、常驻 Python 或另开 PowerShell。重启应用后，同一个 Windows 用户可以继续用原来的配对与阈值。
- **配对后在局域网控制。** 应用只读校验设备型号和授权，验证成功后才保存配对；运行时会回读净化器状态，不把发送指令当作设备已执行。日常调档不需要登录小米云账号。
- **可跟着电脑开关。** 设好 Windows 登录自启并启用随启动开启后，可在登录时尝试打开净化器。应用仍在托盘、且净化器在线时，正常关机或重启会尝试关闭净化器。关窗、退出应用、休眠和直接断电不等同于正常关机。

## 支持范围

| 项目 | 说明 |
| --- | --- |
| 电脑 | Windows 10/11 x64 |
| 净化器 | 米家空气净化器 2：`zhimi.airpurifier.m1` 已实测；程序也接受 `zhimi.airpurifier.m2`，但暂无本项目实测。不是 2S 或 2H 的兼容承诺 |
| GPU 温度 | 来自 NVIDIA 驱动提供的 `nvidia-smi`，已在 RTX 4060 Laptop GPU 上实测 |
| CPU 温度 | 来自已安装并授权的 **Argus Task Manager 0.8** 服务，只读 CPU Package 温度；并非 Argus Monitor。本项目不安装传感器驱动。没有该来源时，仍可只用可用的 GPU 温度 |
| 网络 | Windows 电脑与净化器在互通的局域网内。校园网、访客网等可能隔离设备 |

## 第一次使用

1. 打开 `ThermalPurifier.exe`。在托盘打开小窗，填入**自己的**净化器局域网 IPv4 和 miIO 设备令牌，点「验证并保存」。
2. 先确认设备状态正常，再选择自动或手动，按需要调整阈值。应用不会自动去小米账号获取令牌。
3. 再打开时不用重复配对。若显示离线，先查设备是否在线，以及路由器有没有给净化器换地址。仅地址变更且仍是同一台设备时，可更新 IPv4、令牌留空，再验证一次。
4. 需要登录自启时，把应用的快捷方式放进 `shell:startup`；如果还要登录时打开净化器，先退出托盘，再将 `%LOCALAPPDATA%\ThermalPurifier\config.toml` 中的 `open_on_start` 设为 `true`。需要关闭自启时移除快捷方式，不影响配对。

配置和设备令牌保存在当前 Windows 用户的 `%LOCALAPPDATA%\ThermalPurifier`。手动输入的令牌可能以文件保存在该目录；不要分享这个目录、令牌或未打码的设备配置和日志。此项目不是小米官方产品。

## 从源码构建

在 Windows x64 机器安装 Rust 和对应的 Windows 构建工具，然后在项目目录运行：

```powershell
cargo test --locked
cargo build --release --locked --bin thermal-tray
Copy-Item .\target\release\thermal-tray.exe .\ThermalPurifier.exe
```

`thermal-tray` 是一体化托盘程序；同仓库的 `thermal-purifier` 是命令行入口。第三方声明见 `third-party-licenses/INDEX.txt`。

## 许可证

MIT. 第三方 / Third-party notices: [third-party-licenses/INDEX.txt](third-party-licenses/INDEX.txt).
