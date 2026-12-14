<div align="center">

<img src="../assets/hero.svg" alt="WinDrop" width="640" />

**你的 Windows 电脑，出现在 iPhone 的隔空投送列表里。**

适用于 Windows 的原生 AirDrop（隔空投送）。搭配受支持的 USB 无线网卡，通过 5&nbsp;GHz AWDL 接收 iPhone 的文件，并可拖放发送回去。手机上无需安装任何东西。

[![Rust](https://img.shields.io/badge/Rust-Edition%202024-CE422B?logo=rust&logoColor=white)](../../Cargo.toml)
[![Windows](https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-0078D4)](#快速上手3-步)
[![AirDrop](https://img.shields.io/badge/AirDrop-iOS%2017%E2%80%9326-0A84FF)](#核心特性)
[![Tests](https://img.shields.io/badge/Tests-254%20passing-2EA043)](#工作区-crate)
[![Native UI](https://img.shields.io/badge/Native%20UI-EN%20%C2%B7%20KO%20%C2%B7%20JA%20%C2%B7%20ZH--CN-8B5CF6)](#核心特性)
[![License](https://img.shields.io/badge/License-GPL--2.0--or--later-blue)](../../LICENSE)

[English](../../README.md) · [한국어](./README.ko.md) · [日本語](./README.ja.md) · **简体中文**

**[⬇ 下载安装程序 (.exe)](../../../../releases)** · [便携版 (.zip)](../../../../releases) · [网站](../index.html) · [快速上手](#快速上手3-步)

<img src="../assets/showcase-zh.png" alt="WinDrop Dynamic Island-style UI（简体中文）" width="100%" />

<sub>WinDrop 灵动岛风格界面 — 接收、发送与一键网卡配置</sub>

### 真实工作流程

<table>
<tr>
<td width="50%" valign="top" align="center">
<img src="../assets/capture-iphone-to-pc.png" alt="iPhone 到 PC：AirDrop 面板与 Windows 接收画面" width="100%" /><br />
<b>iPhone → PC</b> · <sub>主要</sub><br />
<sub>在 iPhone 上选择 分享 → AirDrop → <b>WinDrop PC</b>，Windows 端的 WinDrop Dynamic Island 会显示接收进度。</sub>
</td>
<td width="50%" valign="top" align="center">
<img src="../assets/capture-pc-to-iphone.png" alt="PC 到 iPhone：Windows 发送画面与 iPhone 接受提示" width="100%" /><br />
<b>PC → iPhone</b> · <sub>拖放发送</sub><br />
<sub>把文件拖到 Island 上并选择 iPhone。请先将 iPhone 设为<b>所有人（10 分钟）</b>；iOS 只会显示纯文字的接受提示，不带预览缩略图。</sub>
</td>
</tr>
</table>

<table>
<tr>
<td width="33%" align="center"><img src="../assets/state_ask.png" alt="收到请求" width="100%" /><br /><sub>收到请求</sub></td>
<td width="33%" align="center"><img src="../assets/state_uploading.png" alt="接收中" width="100%" /><br /><sub>接收中</sub></td>
<td width="33%" align="center"><img src="../assets/state_dongle.png" alt="网卡设置" width="100%" /><br /><sub>网卡设置</sub></td>
</tr>
</table>

</div>

> **需要硬件，请先阅读。**
> WinDrop 运行期间，需要一枚专用的 [Realtek USB 无线网卡](#支持的-usb-无线网卡)插在电脑上。切换给 WinDrop 之后，这枚网卡只负责 AirDrop（不能当作上网网卡使用），直到你点击**恢复普通 Wi-Fi**——一键即可切换到兼容的 Windows Wi-Fi 驱动。电脑自身的有线网络 / Wi-Fi 连接完全不受影响。

<sub>AirDrop、iPhone、iPad、Mac、iOS 和 Dynamic Island 是 Apple Inc. 的商标。WinDrop 是独立的开源项目，与 Apple 没有任何关联，也未获得 Apple 的认可或背书。</sub>

---

## 为什么选择 WinDrop？

在 iPhone 和电脑之间传文件的工具有很多。WinDrop 的不同之处在于：它用的就是 AirDrop 本身，而且直接运行在 Windows 上。

| | **WinDrop** | LocalSend | KDE Connect | PairDrop | `owl` + `opendrop` |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **iOS 原生共享表单**（iPhone 端无需装 App） | ✅ | ❌ 手机需装 App | ❌ 手机需装 App | ❌ 需在 iPhone 上打开浏览器 | ✅ |
| **5 GHz AWDL 直连**（无需共用 Wi-Fi 路由器） | ✅ | ❌ 需同一局域网 | ❌ 需同一局域网 | ❌ 需同一 Wi-Fi / 路由器 | ✅ |
| **Windows 原生用户态**（无需虚拟机 / WSL） | ✅ | ✅ | ✅ | ✅ 在浏览器中运行 | ❌ Linux / macOS |
| **一键内置驱动配置与还原** | ✅ | 不适用（不涉及无线驱动） | 不适用 | 不适用 — 无需网卡 | ❌ 需手动配置监听模式 |
| **双向文件 + URL / 文本** | ✅ 文件双向 · URL / 文本为 iPhone → PC | ✅ | ✅ | ✅ | ✅ 文件 · URL 仅发送 |
| **单文件原生程序（无需额外运行时）** | ✅ | 原生应用 | 原生应用 | 网页应用 | Python + C 构建 |

代价在硬件上：其他 Windows 方案都不需要网卡，WinDrop 需要。如果你不介意在 iPhone 上装一个 App，并且双方在同一个局域网里，LocalSend 非常出色，也更简单。WinDrop 适合的场景是：你希望“共享表单 → 隔空投送”这条路径直接可用。

---

## 核心特性

**给只想用 AirDrop 的人**

- **出现在 iPhone 的共享表单里。** 共享 → 隔空投送 → 你的电脑，然后在顶部弹窗上点击**接受** / **拒绝**。文件保存在 `Downloads\AirDrop`。
- **点击或拖放即可回传。** 直接点击顶部悬浮条、把文件或整个文件夹拖到上面（或托盘 → **发送文件到 iPhone…**），选择 iPhone 即可。每次拖放最多 256 个文件、4 层文件夹。
- **链接和文本也能收。** 从 iPhone 隔空投送过来的 URL 或文本片段会被复制到剪贴板。URL 会显示一个明确的**打开链接**按钮——WinDrop 绝不会自行打开浏览器，而且只有 `http://` / `https://` 链接可以打开。
- **一键内置 WinUSB 驱动配置与还原。** 点击**设为 WinDrop**，即可静默绑定微软签名的系统自带 `%SystemRoot%\INF\winusb.inf`——无需额外驱动工具，没有自签名证书，也不需要测试签名模式。点击**恢复普通 Wi-Fi**，即可切换到兼容的 Windows Wi-Fi 驱动。
- **平时不打扰你。** 常驻托盘，在屏幕顶部显示 Dynamic Island 风格的悬浮条：进度环、点击取消、自定义电脑显示名称（托盘 → **更改设备名称…**）、开机自启、提示音、单实例锁。
- **说你的语言。** 提供英语、韩语、日语和简体中文的原生界面，跟随 Windows 显示语言（`GetUserDefaultUILanguage`）自动选择，也可以用 `--lang en|ko|ja|zh` 强制指定。

**给 Rust 与系统开发者**

- **基于 WinUSB 的用户态 802.11 驱动。** [`nusb`](https://github.com/kevinmehall/nusb) 负责 RTL8812BU/8822BU 和 RTL8188CU 的固件下载、MAC / BB / RF 寄存器初始化、监听模式接收和原始帧注入。没有内核驱动，没有 NDIS，没有 Wintun。各芯片都接在同一个 `RadioPhy` trait 之后。
- **从零实现 AWDL。** PSF / MIF 动作帧与 TLV、TSF 时钟同步、基于可用窗口（Availability Window）的发送门控、社交信道跳转（Ch 149 → 6 → 44），以及 802.11 数据帧 ↔ 以太网帧封装。
- **网络协议栈就在应用内部。** `smoltcp` IPv6 链路本地地址、面向 `_airdrop._tcp.local` 的 mDNS 响应器与浏览器，以及端口 `8770` 上的 `rustls` HTTPS；加密后端使用纯 Rust 的 `rustls-rustcrypto`，而不是 `ring` / `aws-lc`。
- **跟进当前的 AirDrop 协议。** `/Discover`、带 iOS 17–26 `TransferID` + `TransferType` 的 `/Ask`，以及以 `application/x-dvzip`（zlib 压缩的 ODC cpio）流式传输的 `/Upload`。发送内容经由临时暂存文件，不会整个驻留在内存里。
- **通过 WinRT 实现 BLE 唤醒。** 监听 Apple Continuity 的 AirDrop 信标（`0x004C`，类型 `0x05`），并以相同格式发出广播来唤醒附近的 iPhone。
- **没有无线硬件也能测试。** `--phy sim` 和 `--phy pcap:PATH` 回放可以端到端地跑通整个协议栈。254 项自动化测试全部通过，`cargo clippy --workspace --all-targets -- -D warnings` 零警告，整个构建过程不编译任何 C / C++ 代码。

---

## 工作原理（架构）

```mermaid
flowchart LR
    APPLE["iPhone / iPad / Mac<br/>原生隔空投送"]

    subgraph HW["硬件"]
        DONGLE["USB 无线网卡<br/>AWDL · Ch 149 / 44 / 6"]
        BLE["WinRT BLE<br/>0x004C 唤醒"]
    end

    subgraph RUST["WinDrop — 纯 Rust 的 Windows 用户态"]
        PHY["rtl8812bu-winusb<br/>rtl8188cu-winusb"]
        AWDL["awdl-core<br/>TSF 同步 · AW 门控"]
        STACK["airdrop-stack<br/>smoltcp IPv6 · mDNS · rustls 8770 · dvzip/cpio"]
        UI["windrop-ui<br/>Dynamic Island"]
    end

    APPLE <-->|"802.11 AWDL"| DONGLE
    APPLE <-->|"BLE 广播"| BLE
    DONGLE <-->|"WinUSB (nusb)"| PHY
    PHY --> AWDL --> STACK --> UI
    BLE <-->|"win-ui"| UI
```

1. **唤醒。** iPhone 打开共享表单时会发出 BLE 信标。WinDrop 检测到后启动 AWDL 会话（当电脑是发送方时，则由它广播同样的信标）。
2. **同步。** `awdl-core` 通过网卡与 iPhone 交换 PSF / MIF 动作帧，并锁定对方的可用窗口（Availability Window）时钟。
3. **发现。** 在这条链路之上，`airdrop-stack` 运行 IPv6 链路本地地址和 mDNS，让双方找到彼此的 `_airdrop._tcp.local` 服务。
4. **传输。** 端口 `8770` 上的 HTTPS：`/Discover` → `/Ask`（此时你点击**接受**）→ `/Upload`。数据先解包到暂存目录，只有成功后才会移入保存位置。

Windows 始终看不到任何网络适配器。这枚网卡只是一台被单个进程独占的原始无线电。

---

## 支持的 USB 无线网卡

WinDrop 支持 5 个已实机验证的双频系列（MT7921AU、RTL8832BU/8852BU、RTL8812AU、MT7612U/MT7662U、RTL8811CU/RTL8821CU）、代码移植的双频 RTL8812BU/8822BU 系列，以及仅 2.4 GHz 的 RTL8188CU 系列。

**要获得实用的传输速度（3–4+ MB/s），请使用支持 5 GHz 的 USB Wi-Fi 网卡。** 仅支持 2.4 GHz 的网卡速度较慢，仅适合基础连通测试。

| 芯片 | `--phy` | 频段 | 状态 | 备注 |
| :--- | :--- | :--- | :--- | :--- |
| **MediaTek MT7921AU** | `mt7921au` | 5 GHz + 2.4 GHz | ✅ 5 GHz 已实机验证 | 可选高速 Block Ack（测试版） |
| **Realtek RTL8832BU / RTL8852BU** | `rtl8832bu` | 5 GHz + 2.4 GHz | ✅ 5 GHz 已实机验证 | 可选高速 Block Ack（测试版） |
| **Realtek RTL8812AU** | `rtl8812au` | 5 GHz + 2.4 GHz | ✅ 5 GHz 已实机验证 | 同时驱动 RTL8821AU / RTL8811AU（见下方说明） |
| **MediaTek MT7612U / MT7662U** | `mt7612u` | 5 GHz + 2.4 GHz | ✅ 5 GHz 已实机验证 | 固件可在运行时从磁盘加载 |
| **Realtek RTL8811CU / RTL8821CU** | `rtl8821cu` | 5 GHz + 2.4 GHz | ✅ 5 GHz 已实机验证 | 1×1 双频 |
| **Realtek RTL8812BU / RTL8822BU** | `rtl8812bu` | 5 GHz + 2.4 GHz | 🧪 5 GHz 代码移植 | 取自 `rtw8822bu.c` 的 **35** 个 ID；`0BDA:B812`（NEXI NX-AC1300）已确认在 Ch 36 / 44 / 6 上接收 |
| **Realtek RTL8188CU / CUS / RU** | `rtl8188cu` | 仅 2.4 GHz（Ch 6） | ⚠️ 仅用于 2.4 GHz 测试 | 取自 `rtl8192cu` 的 **27** 个 ID；`0BDA:8176` 已验证 |

> **`--phy rtl8821au`** 使用 `rtl8812au-winusb` 驱动系列。RTL8821AU 是 RTL8812AU 的 1×1 兄弟芯片。

下面是提供可展开 ID 列表的两个系列的市售示例。

| 芯片 | ID 数 | ✅ 已实机验证 | 🔎 依据 Linux ID 表自动识别 |
| :--- | :---: | :--- | :--- |
| **Realtek RTL8812BU / RTL8822BU** | **35** · 取自 `rtw8822bu.c` | `0BDA:B812` — NEXI NX-AC1300。 | 另有 34 个：TP-Link Archer T3U / T4U v3、ASUS USB-AC55 B1 / AC58、D-Link DWA-181 / 182、Netgear A6150、Edimax EW-7822ULC 等 |
| **Realtek RTL8188CU / CUS / RU** | **27** · 取自 `rtl8192cu` | `0BDA:8176` — 通用 RTL8188CUS 802.11n 网卡。 | 另有 26 个：Edimax EW-7811Un、Netgear WNA1000M、D-Link DWA-121、Belkin F7D1102 等 |

> **看 ID，别看包装盒。** 厂商经常在芯片不同的多个硬件版本上沿用同一个型号名。请在 *设备管理器 → 属性 → 详细信息 → 硬件 Id* 中查看网卡的 VID:PID。如果某款自动识别的网卡能用（或不能用），请[告诉我们](../../../../issues/new/choose)。

<details>
<summary><b>RTL8812BU / RTL8822BU — 全部 35 个 ID（5 GHz + 2.4 GHz）</b></summary>

| 品牌 | 型号 · `VID:PID` |
| :--- | :--- |
| Realtek 公版 | ✅ **`0BDA:B812`**（以 NEXI NX-AC1300 验证；沿用此 ID 的贴牌网卡同样可以匹配） · `0BDA:B82C`（RTL8822BU） · `0BDA:B81A` · `0BDA:2102` |
| TP-Link | Archer T3U v1 `2357:012D` · Archer T3U Plus v1 `2357:0138` · Archer T4U v3 `2357:0115` · `2357:012E` · `2357:0116` · `2357:0117` |
| ASUS | USB-AC55 B1 `0B05:1841` · USB-AC53 Nano `0B05:184C` · USB-AC58 rev A1 `0B05:19AA` · `0B05:1870` · `0B05:1874` |
| D-Link | DWA-181 `2001:331E` · DWA-182 D1 `2001:331C` · DWA-183 D1 `2001:331F` · DWA-T185 A1 `2001:3322` |
| Edimax | EW-7822ULC `7392:B822` · EW-7822UTC `7392:C822` · EW-7822UAD `7392:F822` · `7392:D822` · `7392:E822` |
| Linksys | WUSB3600 v2 `13B1:0045` |
| Buffalo | WI-U2-866DM `0411:03D1` · WI-U3-866DHP `0411:03D0` |
| TRENDnet | TEW-808UBM `20F4:808A` · TEW-805UBH `20F4:805A` |
| Mercusys | MA30H `2C4E:0107` · MA30N `2C4E:010A` |
| Netgear | A6150 `0846:9055` |
| ELECOM | WDB-867DU3S `056E:4011` |
| Hawking | HW12ACU `0E66:0025` |
| LiteOn | `04CA:8602` |

权威来源：[`crates/rtl8812bu-winusb/src/usb.rs`](../../crates/rtl8812bu-winusb/src/usb.rs)（`RTL8822BU_USB_IDS`）。

</details>

<details>
<summary><b>RTL8188CU / CUS / RU — 全部 27 个 ID（2.4 GHz）</b></summary>

| 品牌 | 型号 · `VID:PID` |
| :--- | :--- |
| Realtek 公版 | ✅ **`0BDA:8176`**（已验证） · `0BDA:8170` · `0BDA:8177` · `0BDA:817A` · `0BDA:817B` · `0BDA:817D` · `0BDA:817E` · `0BDA:817F` · `0BDA:818A` · `0BDA:8191` |
| D-Link | DWA-121 `2001:3308` |
| Belkin | F7D1102 `050D:1102` · `050D:11F2` |
| Sitecom | WLA-1000 `0DF6:0052` · WLA-2000 `0DF6:005C` |
| AzureWave | `13D3:3357` · `13D3:3358` · `13D3:3359` |
| Planex | GW-USNano2 `2019:AB2A` · GW-USValue-EZ `2019:ED17` |
| Edimax | EW-7811Un `7392:7811` |
| Netgear | WNA1000M `0846:9041` |
| TRENDnet | TEW-648UBM `20F4:648B` |
| I-O Data | WN-G150UM `04BB:094C` |
| Hercules | HWNUp-150 `06F8:E033` |
| AboCom | `07B8:8189` |
| Feixun | `4855:0090` |

权威来源：[`crates/rtl8188cu-winusb/src/usb.rs`](../../crates/rtl8188cu-winusb/src/usb.rs)（`RTL8188CU_USB_IDS`）。

</details>

---

## 快速上手（3 步）

**你需要：** Windows 10（2004 / 内部版本 19041 及以上）或 Windows 11，x64 · 一枚受支持的网卡 · 用于自动唤醒的低功耗蓝牙（Bluetooth LE，内置或 USB）——使用 `--no-ble` 时可以不需要。

### 1. 获取 WinDrop

**方式 A — 预编译发行版（[Releases](../../../../releases)）。** 每个带标签的版本都会发布**安装程序**（`WinDrop-<标签>-windows-x64-setup.exe`，推荐）和**便携版** zip（`WinDrop-<标签>-windows-x64-portable.zip`），以及 `SHA256SUMS.txt`。安装程序默认按当前用户安装，无需管理员权限；便携版解压后运行 `windrop-ui.exe` 即可。
> **SmartScreen 提示：** 这个开源发行版没有代码签名，首次运行时 Windows SmartScreen 可能会弹出警告（**更多信息 → 仍要运行**）。下载的文件可通过 `SHA256SUMS.txt` 和 GitHub 构建来源证明（build provenance attestation）进行校验。

**方式 B — 从源码构建**（只需 Rust 1.89+ 稳定版工具链；无需安装任何 C / C++ 库）：

```powershell
git clone https://github.com/khy1414khy/WinDrop.git WinDrop
cd WinDrop
cargo build --release -p windrop --bins

.\target\release\windrop-ui.exe
```

### 2. 设置网卡（仅需一次，一键完成）

1. 插入网卡。
2. 右键点击 WinDrop 托盘图标 → **Wi-Fi 网卡设置…**
3. 点击**设为 WinDrop**，并批准 Windows 的管理员权限提示。

部分“免驱（Free Driver）”网卡初次插入时会显示为虚拟光驱，卡片上标为**驱动光盘模式**——请先点击**切换到 Wi-Fi**，再点击**设为 WinDrop**。每一行还会显示实际的 USB 连接速度（`USB 2.0` / `USB 3.0`）；想要最快的传输速度，请使用 USB 3.0 接口。

无线就绪后，卡片上会显示 `已连接 · Ch 149`（或 `Ch 44` / `Ch 6`）。要把网卡交还给 Windows，打开同一张卡片，点击**恢复普通 Wi-Fi**。

### 3. 隔空投送

| | 做法 |
| :--- | :--- |
| **接收**（iPhone → PC） | 在 iPhone 上：共享 → 隔空投送 → 你的电脑。在电脑上：点击顶部弹窗上的**接受**。文件保存到 `Downloads\AirDrop`。 |
| **发送**（PC → iPhone） | Windows PC 不在 iCloud 通讯录中，因此要发现 iPhone 并从电脑发送文件，请先把 iPhone 的隔空投送接收设置为 **所有人（10分钟）**（控制中心或 设置 → 通用 → 隔空投送）。然后点击顶部悬浮条或把文件/文件夹拖到上面（或托盘 → **发送文件到 iPhone…**），选择 iPhone，然后在手机上轻点“接受”。由于发送方不在通讯录中，iOS 只会显示不带媒体预览缩略图的纯文字接受提示。 |
| **URL / 文本**（iPhone → PC） | 通过隔空投送共享链接或文本，然后点击**接受**。内容会被复制到剪贴板；链接还会显示**打开链接**按钮。 |

### 命令行参考

`windrop-ui.exe` — 托盘 GUI：

| 参数 | 含义 |
| :--- | :--- |
| `--lang <LANG>` | 强制指定界面语言（`en`, `ko`, `ja`, `zh`），不跟随 Windows |
| `--phy <BACKEND>` | 无线后端（默认 `auto`）：`rtl8832bu`, `mt7921au`, `rtl8812au`, `mt7612u`, `rtl8821cu`, `rtl8812bu`, `rtl8821au`, `rtl8188cu`, `sim` |
| `--no-ble` | 跳过 BLE 监听，让 AWDL 保持唤醒 |
| `--name <NAME>`<br>`--save-dir <PATH>` | AirDrop 显示名称与接收文件的保存位置 |
| `--render-showcase [DIR]` | 重新渲染 README 展示图 PNG（支持 `--lang all`, `en`, `ko`, `ja`, `zh`） |

`windrop.exe` — 无界面 CLI，用于调试和测试：

```powershell
# 用可用的最佳网卡接收（接受前会通过 Windows 通知询问）
.\target\release\windrop.exe --phy auto

# 向发现的第一个 AirDrop 设备发送一个文件
.\target\release\windrop.exe --phy auto --send .\photo.jpg
```

| 参数 | 含义 |
| :--- | :--- |
| `--phy <BACKEND>` | 无线后端（默认 `auto`）：芯片驱动、`sim` 或 `pcap:PATH`（`sim` 与 `pcap:PATH` 无需硬件） |
| `--send <FILE>` | 发现第一个 AirDrop 设备并发送 `FILE`（一次性） |
| `--no-ble` | 跳过 BLE 监听，让 AWDL 保持唤醒 |
| `--no-toast` | ⚠️ **自动接受所有传入请求。** 仅供无界面测试使用，切勿用于日常。 |
| `--name`, `--save-dir`,<br>`--fw`, `--init-table` | 显示名称、保存目录、固件与初始化表覆盖 |

---

## 工作区 Crate

七个 crate，一个 `cargo` 工作区，Rust Edition 2024。

| Crate | 职责 |
| :--- | :--- |
| [`crates/radio-phy`](../../crates/radio-phy) | 与硬件无关的 `RadioPhy` trait：`tx`、`rx`、`set_channel_width`、`RadioCapabilities` |
| [`crates/rtl8812bu-winusb`](../../crates/rtl8812bu-winusb) | Realtek RTL8812BU / RTL8822BU 的 WinUSB 驱动 — 5 GHz + 2.4 GHz，35 个 USB ID |
| [`crates/rtl8188cu-winusb`](../../crates/rtl8188cu-winusb) | Realtek RTL8188CU / CUS / RU 的 WinUSB 驱动 — 2.4 GHz，27 个 USB ID |
| [`crates/awdl-core`](../../crates/awdl-core) | AWDL 线上编解码（PSF / MIF TLV、数据帧封装）、TSF 同步、AW 调度器、`SimPhy` 与 pcap 回放 |
| [`crates/airdrop-stack`](../../crates/airdrop-stack) | `smoltcp` IPv6、mDNS 响应器 / 浏览器、`rustls` HTTPS `8770`、AirDrop 服务端与客户端（`dvzip` / ODC cpio） |
| [`crates/win-ui`](../../crates/win-ui) | WinRT BLE 监听与唤醒广播、Toast 通知、保存目录、开机自启、提示音、高精度定时器 |
| [`crates/app`](../../crates/app) | 把各部分串起来的管线，以及两个可执行文件：`windrop`（CLI）和 `windrop-ui`（Dynamic Island GUI + WinUSB 切换器） |

```powershell
cargo test --workspace                                   # 254 项测试
cargo clippy --workspace --all-targets -- -D warnings    # 零警告
```

---

## 安全与隐私

AirDrop 请求来自附近不受信任的设备，因此 WinDrop 把所有输入都当作恶意输入来处理。完整的威胁模型见 [SECURITY.md](../../.github/SECURITY.md)。

- **不经你点击，什么都不会保存。** 每个传入的 `/Ask` 都需要你明确点击**接受**。它会自行超时，发送方断开时也会被取消。（CLI 的测试参数 `--no-toast` 会关闭这一保护——日常请勿使用。）
- **绝不自动打开链接。** 收到的 URL 只会被复制到剪贴板。**打开链接**按钮只对格式正确的 `http://` / `https://` URL 提供；`file://`、自定义协议以及任何带控制字符的内容都会被拒绝。
- **归档文件逃不出保存目录。** 解包先在临时目录中进行，遇到数据截断或超出大小上限时整体回滚。`..` 和绝对路径会被拒绝，符号链接和重解析点会被跳过。
- **文件名会处理成 Windows 安全的形式。** macOS / iOS 的 NFD 文件名会规范化为 NFC；禁用字符和保留设备名（`CON`、`NUL` 等）会被清理。
- **提权辅助进程做到最小。** 只有驱动切换这部分代码以管理员身份运行。它**只通过退出码**返回结果，**不写任何临时文件**，并以绝对路径加参数数组的方式调用 `System32\pnputil.exe`——不经过 shell，不用 `cmd.exe /c`，也不做 `PATH` 查找。
- **慢速请求头连接会被断开。** HTTP 服务器设有请求头超时，以抵御 slowloris 式的拖延。
- **数据不会离开无线链路。** 没有账号，没有云端中转，没有遥测。传输只在两台设备之间的 AWDL 链路上通过链路本地 IPv6 进行。

发现了漏洞？请私下报告——参见 [SECURITY.md](../../.github/SECURITY.md)。

---

## 坦诚的局限、常见问题与路线图

### 目前的局限

- **仅支持“所有人”模式。** “仅限联系人”需要 Apple 签名的身份，第三方应用无法获得。要从电脑接收文件，iPhone 必须设为“所有人（10分钟）”。WinDrop 运行期间，附近的设备可以看到你的电脑并发来请求；每个请求仍然需要你点击接受。
- **需要专用网卡。** 绑定到 WinUSB 期间，这枚网卡不是 Windows 网络适配器。点击**恢复普通 Wi-Fi**即可一键还原。
- **速度。** 在 5 GHz RTL8812BU/8822BU 网卡上，WinDrop 会调谐到 80 MHz 信道带宽，通告 2×2 MIMO HT/VHT 与硬件 Immediate Block Ack（带 12 位重排缓冲区的 A-MPDU + A-MSDU 接收），并以 HT40 SGI MCS7（带硬件速率回退）发送 5 GHz 大块数据；2.4 GHz RTL8188CU 网卡仍为 20 MHz 12 Mbps OFDM，且 PC → iPhone 方向的发送端 A-MPDU 聚合尚未实现。
- **验证覆盖面。** 62 个网卡 ID 中有 2 个经过实机验证。其余的应该可以工作，但尚未确认。
- **URL 和文本只能接收。** 文件可以双向传输；链接和文本只能从 iPhone → PC。
- **发送限制。** 每次拖放最多 256 个文件、4 层文件夹；单个文件必须小于 8 GiB（ODC cpio 格式的限制）。
- **尚年轻的加密后端。** 为了不引入 C 代码而使用 `rustls-rustcrypto`，它在上游仍处于 alpha 阶段。
- **未签名的可执行文件。** 发布的可执行文件目前还没有代码签名。

### 常见问题

**这会影响电脑上网吗？**
不会。WinDrop 只会动你在 **Wi-Fi 网卡设置…** 中选择的那枚网卡。内置 Wi-Fi 和有线网络照常工作。

**需要在 iPhone 上安装什么吗？**
不需要。用的就是系统自带的共享表单 → 隔空投送。

**需要额外驱动工具、测试签名模式或自定义证书吗？**
不需要。WinDrop 绑定的是 Windows 自带、由微软签名的 WinUSB 驱动。

**能把网卡变回普通的 Wi-Fi 网卡吗？**
可以——在同一张设置卡片上点击**恢复普通 Wi-Fi**。

**支持 iPad 和 Mac 吗？**
它们使用同样的 AirDrop 协议，但界面和测试都是围绕 iPhone 进行的。欢迎反馈。

**我的网卡不在列表里。**
如果它的芯片是 RTL8812BU / RTL8822BU 或 RTL8188CU，只需一行改动的 PR 即可添加 VID:PID——参见 [CONTRIBUTING.md](../../.github/CONTRIBUTING.md)。否则请提交一个[网卡支持请求](../../../../issues/new/choose)。

### 路线图

- **更快的 PC → iPhone 发送：** 在 5 GHz 上支持发送端 A-MPDU 聚合与 VHT 80 MHz 发送速率。
- **更多芯片：** 计划使用同一个 `RadioPhy` trait 实现 `RTL8811CU / RTL8821CU` 系列（`0BDA:B82B`）和 `MT7921AU` 的驱动。
- **更广的实机验证：** 借助社区反馈，逐步验证自动识别的网卡 ID。

---

## 演示视频（可选）

想看动态效果，可以打开[预告片合集](../trailers_open/index.html)或直接观看[接收与发送的实际流程](../trailers_open/02_live_receive_send_flow.mp4)。以上内容无需视频也能看懂。

---

## 致谢、贡献与许可证

**站在这些项目的肩膀上**

- [seemoo-lab/owl](https://github.com/seemoo-lab/owl) 和 [seemoo-lab/opendrop](https://github.com/seemoo-lab/opendrop) — 让这一切成为可能的开放 AWDL 与 AirDrop 研究，以及社区对 iOS 17–26 `TransferID` / `dvzip` 变化的分析成果。
- Linux 主线内核的 [`rtw88`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/net/wireless/realtek/rtw88) 和 [`rtl8192cu`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/net/wireless/realtek/rtlwifi/rtl8192cu) — 寄存器序列、固件加载逻辑和 USB ID 表。固件文件取自 [`linux-firmware`](https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git)，依据 [`LICENCE.rtlwifi_firmware.txt`](../../assets/firmware/LICENCE.rtlwifi_firmware.txt)、[`LICENCE.mediatek`](../../assets/firmware/LICENCE.mediatek) 和 [`LICENCE.ralink_a_mediatek_company_firmware`](../../assets/firmware/LICENCE.ralink_a_mediatek_company_firmware) 未经修改原样再分发。
- [`nusb`](https://github.com/kevinmehall/nusb)、[`smoltcp`](https://github.com/smoltcp-rs/smoltcp) 和 [`rustls`](https://github.com/rustls/rustls) — 纯 Rust 的 USB、TCP/IP 与 TLS 基础。

**参与贡献。** 新的网卡 ID、芯片驱动、协议修复和翻译都非常欢迎。请从 [CONTRIBUTING.md](../../.github/CONTRIBUTING.md) 开始，通过 [SECURITY.md](../../.github/SECURITY.md) 报告漏洞，并在 [CHANGELOG.md](../CHANGELOG.md) 查看变更内容。

**许可证。** [GPL-2.0-only](../../LICENSE) — WinDrop 包含源自 Linux 内核的驱动逻辑。
