<div align="center">

<img src="docs/assets/hero.svg" alt="WinDrop" width="640" />

**Your Windows PC, in the iPhone's AirDrop sheet.**

Native AirDrop for Windows. Receive from your iPhone over 5&nbsp;GHz AWDL with a supported USB Wi-Fi dongle, and send back with drag and drop. Nothing to install on the phone.

[![Rust](https://img.shields.io/badge/Rust-Edition%202024-CE422B?logo=rust&logoColor=white)](Cargo.toml)
[![Windows](https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-0078D4)](#quick-start-3-steps)
[![AirDrop](https://img.shields.io/badge/AirDrop-iOS%2017%E2%80%9326-0A84FF)](#key-features)
[![Tests](https://img.shields.io/badge/Tests-254%20passing-2EA043)](#workspace-crates)
[![Native UI](https://img.shields.io/badge/Native%20UI-EN%20%C2%B7%20KO%20%C2%B7%20JA%20%C2%B7%20ZH--CN-8B5CF6)](#key-features)
[![License](https://img.shields.io/badge/License-GPL--2.0--or--later-blue)](LICENSE)

**English** · [한국어](docs/i18n/README.ko.md) · [日本語](docs/i18n/README.ja.md) · [简体中文](docs/i18n/README.zh-CN.md)

**[⬇ Download Setup (.exe)](../../releases)** · [Portable (.zip)](../../releases) · [Website](docs/index.html) · [Quick Start](#quick-start-3-steps)

<img src="docs/assets/showcase-en.png" alt="WinDrop Dynamic Island-style UI (English)" width="100%" />

<sub>WinDrop Dynamic Island-style UI — receive, send, and 1-click dongle setup</sub>

### Real Workflow Captures

<table>
<tr>
<td width="50%" valign="top" align="center">
<img src="docs/assets/capture-iphone-to-pc.png" alt="iPhone to PC: AirDrop sheet and Windows receiving" width="100%" /><br />
<b>iPhone → PC</b> · <sub>Primary</sub><br />
<sub>Share → AirDrop → <b>WinDrop PC</b> on the iPhone, while WinDrop's Dynamic Island shows the receive on Windows.</sub>
</td>
<td width="50%" valign="top" align="center">
<img src="docs/assets/capture-pc-to-iphone.png" alt="PC to iPhone: Windows sending and iPhone accept alert" width="100%" /><br />
<b>PC → iPhone</b> · <sub>Drag &amp; Drop</sub><br />
<sub>Drop files on the island and pick the iPhone. Set the iPhone to <b>Everyone for 10 Minutes</b> first; iOS then shows a text-only accept alert, without a preview thumbnail.</sub>
</td>
</tr>
</table>

<table>
<tr>
<td width="33%" align="center"><img src="docs/assets/state_ask.png" alt="Incoming request" width="100%" /><br /><sub>Incoming request</sub></td>
<td width="33%" align="center"><img src="docs/assets/state_uploading.png" alt="Receiving" width="100%" /><br /><sub>Receiving</sub></td>
<td width="33%" align="center"><img src="docs/assets/state_dongle.png" alt="Dongle settings" width="100%" /><br /><sub>Dongle settings</sub></td>
</tr>
</table>

</div>

> **Hardware required — read this first.**
> WinDrop needs a dedicated [supported USB Wi-Fi dongle](#supported-usb-wi-fi-dongles) plugged in while it runs. Once switched to WinDrop, that dongle does AirDrop only (it is not an internet adapter) until you click **Restore Wi-Fi** — one click switches it to a compatible Windows Wi-Fi driver. Your PC's own Ethernet / Wi-Fi connection is never touched.

<sub>AirDrop, iPhone, iPad, Mac, macOS, iOS and Dynamic Island are trademarks of Apple Inc., registered in the U.S. and other countries. WinDrop is an independent, unofficial open-source project and is not affiliated with, endorsed by, or sponsored by Apple Inc. See [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md#6-apple-trademarks-interoperability--reverse-engineering-notice).</sub>

---

## Why WinDrop?

Other tools move files between an iPhone and a PC. WinDrop is the one that uses AirDrop itself, on Windows itself.

| | **WinDrop** | LocalSend | KDE Connect | PairDrop | `owl` + `opendrop` |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **Native iOS Share Sheet** (zero iPhone app) | ✅ | ❌ app on phone | ❌ app on phone | ❌ open a browser on iPhone | ✅ |
| **Direct 5 GHz AWDL** (no shared Wi-Fi router) | ✅ | ❌ same LAN | ❌ same LAN | ❌ same Wi-Fi / router | ✅ |
| **Native Windows userspace** (no VM / WSL) | ✅ | ✅ | ✅ | ✅ runs in a browser | ❌ Linux / macOS |
| **1-click built-in driver setup & revert** | ✅ | n/a — no radio driver | n/a | n/a — no dongle needed | ❌ manual monitor-mode setup |
| **Bidirectional files + URLs / text** | ✅ files both ways · URLs / text iPhone → PC | ✅ | ✅ | ✅ | ✅ files · URLs send-only |
| **Single native binary (no runtime)** | ✅ | Native app | Native app | Web app | Python + C build |

The trade-off is hardware: the other Windows options need no dongle, WinDrop does. If installing an app on the iPhone and sharing a LAN is fine for you, LocalSend is excellent and simpler. WinDrop is for when you want the Share Sheet → AirDrop path to just work.

---

## Key Features

**For people who just want AirDrop**

- **Shows up in the iPhone Share Sheet.** Share → AirDrop → your PC → **Accept** / **Decline** on the top popup. Files land in `Downloads\AirDrop`.
- **Send back in one click or drag and drop.** Click the top floating bar directly, drop files or whole folders onto it, or use tray → **Send Files to iPhone…** — pick the iPhone, done. Up to 256 files and 4 folder levels per drop.
- **Links and text too.** A URL or text snippet AirDropped from the iPhone is copied to the clipboard. URLs get an explicit **Open Link** button — WinDrop never opens a browser on its own, and only `http://` / `https://` links are openable.
- **1-click built-in WinUSB driver setup and revert.** **Set Up WinDrop** silently binds Microsoft's inbox-signed `%SystemRoot%\INF\winusb.inf` — no manual driver tools needed, no self-signed certificate, no test-signing mode. **Restore Wi-Fi** installs a compatible Windows Wi-Fi driver.
- **Stays out of the way.** A tray app with a Dynamic Island-style floating bar at the top of the screen: progress ring, click-to-cancel, custom PC display name (tray → **Change Device Name…**), start with Windows, notification sound, single-instance lock.
- **Speaks your language.** Native UI in English, Korean, Japanese and Simplified Chinese, picked from the Windows display language (`GetUserDefaultUILanguage`) or forced with `--lang en|ko|ja|zh`.

**For Rust and systems developers**

- **Userspace 802.11 drivers over WinUSB.** [`nusb`](https://github.com/kevinmehall/nusb) does firmware download, MAC / BB / RF register init, monitor-mode RX and raw frame injection across seven Realtek and MediaTek chipset families. No kernel driver, no NDIS, no Wintun. Chips plug in behind one `RadioPhy` trait.
- **AWDL from scratch.** PSF / MIF action frames and TLVs, TSF clock sync, availability-window TX gating, social-channel hopping (Ch 149 → 6 → 44), and 802.11 data ↔ Ethernet encapsulation.
- **The network stack lives inside the app.** `smoltcp` IPv6 link-local, an mDNS responder and browser for `_airdrop._tcp.local`, and `rustls` HTTPS on port `8770`, with the pure-Rust `rustls-rustcrypto` provider instead of `ring` / `aws-lc`.
- **Current AirDrop protocol.** `/Discover`, `/Ask` with iOS 17–26 `TransferID` + `TransferType`, and `/Upload` as streaming `application/x-dvzip` (zlib-compressed ODC cpio) through a temp spool, so sends don't sit in RAM.
- **BLE wake-up via WinRT.** Watches for Apple Continuity AirDrop beacons (`0x004C`, type `0x05`) and advertises the same format to wake nearby iPhones.
- **Testable without a radio.** `--phy sim` and `--phy pcap:PATH` replay run the whole stack end to end. 254 automated tests pass, `cargo clippy --workspace --all-targets -- -D warnings` is clean, and no C / C++ is compiled anywhere in the build.

---

## How It Works (Architecture)

```mermaid
flowchart LR
    APPLE["iPhone / iPad / Mac<br/>native AirDrop"]

    subgraph HW["Hardware"]
        DONGLE["USB Wi-Fi Dongle<br/>AWDL · Ch 149 / 44 / 6"]
        BLE["WinRT BLE<br/>0x004C wake-up"]
    end

    subgraph RUST["WinDrop — pure-Rust Windows userspace"]
        PHY["RadioPhy<br/>Realtek and MediaTek WinUSB drivers"]
        AWDL["awdl-core<br/>TSF sync · AW gating"]
        STACK["airdrop-stack<br/>smoltcp IPv6 · mDNS · rustls 8770 · dvzip/cpio"]
        UI["windrop-ui<br/>Dynamic Island"]
    end

    APPLE <-->|"802.11 AWDL"| DONGLE
    APPLE <-->|"BLE adv"| BLE
    DONGLE <-->|"WinUSB (nusb)"| PHY
    PHY --> AWDL --> STACK --> UI
    BLE <-->|"win-ui"| UI
```

1. **Wake.** The iPhone opens its Share Sheet and emits a BLE beacon. WinDrop sees it and starts the AWDL session (and advertises the same beacon when it is the sender).
2. **Sync.** Over the dongle, `awdl-core` trades PSF / MIF action frames with the iPhone and locks onto its availability-window clock.
3. **Discover.** Inside that link, `airdrop-stack` runs IPv6 link-local and mDNS so each side finds the other's `_airdrop._tcp.local` service.
4. **Transfer.** HTTPS on port `8770`: `/Discover` → `/Ask` (you click **Accept**) → `/Upload`, unpacked into a staging directory and moved into place only on success.

Windows never sees a network adapter. The dongle is a raw radio owned by one process.

---

## Supported USB Wi-Fi Dongles

WinDrop supports five live-verified dual-band families (MT7921AU, RTL8832BU/8852BU, RTL8812AU, MT7612U/MT7662U and RTL8811CU/RTL8821CU), the code-ported dual-band RTL8812BU/8822BU family, and the 2.4 GHz-only RTL8188CU family.

**Use a 5 GHz USB Wi-Fi adapter for real-world transfer speeds (3–4+ MB/s).** 2.4 GHz-only dongles are much slower and are intended only for basic compatibility/testing.

| Chipset | `--phy` | Band | Status | Notes |
| :--- | :--- | :--- | :--- | :--- |
| **MediaTek MT7921AU** | `mt7921au` | 5 GHz + 2.4 GHz | ✅ Live-verified 5 GHz | Optional High-Speed Block Ack (Beta) |
| **Realtek RTL8832BU / RTL8852BU** | `rtl8832bu` | 5 GHz + 2.4 GHz | ✅ Live-verified 5 GHz | Optional High-Speed Block Ack (Beta) |
| **Realtek RTL8812AU** | `rtl8812au` | 5 GHz + 2.4 GHz | ✅ Live-verified 5 GHz | Also drives RTL8821AU / RTL8811AU (see note below) |
| **MediaTek MT7612U / MT7662U** | `mt7612u` | 5 GHz + 2.4 GHz | ✅ Live-verified 5 GHz | Firmware can be loaded from disk at runtime |
| **Realtek RTL8811CU / RTL8821CU** | `rtl8821cu` | 5 GHz + 2.4 GHz | ✅ Live-verified 5 GHz | 1×1 dual-band |
| **Realtek RTL8812BU / RTL8822BU** | `rtl8812bu` | 5 GHz + 2.4 GHz | 🧪 Code-ported 5 GHz | **35** IDs from `rtw8822bu.c`; `0BDA:B812` (NEXI NX-AC1300) RX-checked on Ch 36 / 44 / 6 |
| **Realtek RTL8188CU / CUS / RU** | `rtl8188cu` | 2.4 GHz only (Ch 6) | ⚠️ 2.4 GHz testing only | **27** IDs from `rtl8192cu`; `0BDA:8176` verified |

> **`--phy rtl8821au`** uses the `rtl8812au-winusb` driver family. RTL8821AU is the 1×1 sibling of RTL8812AU.

Retail examples for the two families with expandable ID lists are below.

| Chipset | IDs | ✅ Hardware-Verified | 🔎 Auto-Recognized via Linux ID Tables |
| :--- | :---: | :--- | :--- |
| **Realtek RTL8812BU / RTL8822BU** | **35** · from `rtw8822bu.c` | `0BDA:B812` — NEXI NX-AC1300. | 34 more: TP-Link Archer T3U / T4U v3, ASUS USB-AC55 B1 / AC58, D-Link DWA-181 / 182, Netgear A6150, Edimax EW-7822ULC … |
| **Realtek RTL8188CU / CUS / RU** | **27** · from `rtl8192cu` | `0BDA:8176` — generic RTL8188CUS 802.11n dongle. | 26 more: Edimax EW-7811Un, Netgear WNA1000M, D-Link DWA-121, Belkin F7D1102 … |

> **Check the ID, not the box.** Vendors reuse a model name across hardware revisions with different chips. Look up your dongle's VID:PID in *Device Manager → Properties → Details → Hardware Ids*. If an auto-recognized dongle works (or doesn't), please [tell us](../../issues/new/choose).

<details>
<summary><b>RTL8812BU / RTL8822BU — all 35 IDs (5 GHz + 2.4 GHz)</b></summary>

| Brand | Model · `VID:PID` |
| :--- | :--- |
| Realtek reference | ✅ **`0BDA:B812`** (verified as NEXI NX-AC1300; rebadged dongles that keep this ID match as well) · `0BDA:B82C` (RTL8822BU) · `0BDA:B81A` · `0BDA:2102` |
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

Source of truth: [`crates/rtl8812bu-winusb/src/usb.rs`](crates/rtl8812bu-winusb/src/usb.rs) (`RTL8822BU_USB_IDS`).

</details>

<details>
<summary><b>RTL8188CU / CUS / RU — all 27 IDs (2.4 GHz)</b></summary>

| Brand | Model · `VID:PID` |
| :--- | :--- |
| Realtek reference | ✅ **`0BDA:8176`** (verified) · `0BDA:8170` · `0BDA:8177` · `0BDA:817A` · `0BDA:817B` · `0BDA:817D` · `0BDA:817E` · `0BDA:817F` · `0BDA:818A` · `0BDA:8191` |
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

Source of truth: [`crates/rtl8188cu-winusb/src/usb.rs`](crates/rtl8188cu-winusb/src/usb.rs) (`RTL8188CU_USB_IDS`).

</details>

---

## Quick Start (3 Steps)

**You need:** Windows 10 (2004 / build 19041 or later) or Windows 11, x64 · one supported dongle · Bluetooth LE (built-in or USB) for automatic wake-up — optional with `--no-ble`.

### 1. Get WinDrop

**Option A — pre-built ([Releases](../../releases)).** Tagged versions publish an **Installer** (`WinDrop-<tag>-windows-x64-setup.exe`, recommended) and a **Portable** zip (`WinDrop-<tag>-windows-x64-portable.zip`), plus `SHA256SUMS.txt`. The installer defaults to a per-user install with no admin prompt; for the portable build, unzip and run `windrop-ui.exe`.
> **SmartScreen:** this open-source release is not code-signed, so Windows SmartScreen may warn on first run (**More info → Run anyway**). Verify downloads with `SHA256SUMS.txt` and the GitHub build provenance attestation.

**Option B — build from source** (Rust 1.89+ stable toolchain; no C / C++ libraries to install):

```powershell
git clone https://github.com/khy1414khy/WinDrop.git WinDrop
cd WinDrop
cargo build --release -p windrop --bins

.\target\release\windrop-ui.exe
```

### 2. Set up the dongle (once, 1 click)

1. Plug in the dongle.
2. Right-click the WinDrop tray icon → **Wi-Fi Dongle Settings…**
3. Click **Set Up WinDrop** and approve the Windows administrator prompt.

Some "free driver" dongles first appear as a virtual CD drive and show **Driver-CD mode** in the card — click **Switch to Wi-Fi** first, then **Set Up WinDrop**. Each row also shows the real USB link (`USB 2.0` / `USB 3.0`); use a USB 3.0 port for the fastest transfers.

The card shows `Connected · Ch 149` (or `Ch 44` / `Ch 6`) when the radio is up. To hand the dongle back to Windows, open the same card and click **Restore Wi-Fi**.

### 3. AirDrop

| | How |
| :--- | :--- |
| **Receive** (iPhone → PC) | On the iPhone: Share → AirDrop → your PC. On the PC: click **Accept** on the top popup. Files are saved to `Downloads\AirDrop`. |
| **Send** (PC → iPhone) | A Windows PC is not in your iCloud Contacts, so to discover your iPhone, first set its AirDrop Receiving to **Everyone for 10 Minutes** (Control Center or Settings → General → AirDrop). Then click the top bar or drag files/folders onto it (or tray → **Send Files to iPhone…**), pick the iPhone, tap Accept on the phone. Because the sender is not a contact, iOS shows a text-only accept prompt without a media preview thumbnail. |
| **URL / text** (iPhone → PC) | Share a link or text over AirDrop and click **Accept**. It is copied to the clipboard; links also get an **Open Link** button. |

### CLI reference

`windrop-ui.exe` — tray GUI:

| Flag | Meaning |
| :--- | :--- |
| `--lang <LANG>` | Force the UI language (`en`, `ko`, `ja`, `zh`) instead of following Windows |
| `--phy <BACKEND>` | Radio backend (default `auto`): `rtl8832bu`, `mt7921au`, `rtl8812au`, `mt7612u`, `rtl8821cu`, `rtl8812bu`, `rtl8821au`, `rtl8188cu`, `sim` |
| `--no-ble` | Skip BLE monitoring and keep AWDL awake |
| `--name <NAME>`<br>`--save-dir <PATH>` | AirDrop display name and save directory for received files |
| `--render-showcase [DIR]` | Re-render showcase PNGs (supports `--lang all`, `en`, `ko`, `ja`, `zh`) |

`windrop.exe` — headless CLI, for debugging and tests:

```powershell
# Receive with the best available dongle (asks before accepting, via a Windows toast)
.\target\release\windrop.exe --phy auto

# Send one file to the first AirDrop peer found
.\target\release\windrop.exe --phy auto --send .\photo.jpg
```

| Flag | Meaning |
| :--- | :--- |
| `--phy <BACKEND>` | Radio backend (default `auto`): chipset driver, `sim`, or `pcap:PATH` (`sim` and `pcap:PATH` need no hardware) |
| `--send <FILE>` | Discover the first AirDrop peer and send `FILE` (one-shot) |
| `--no-ble` | Skip BLE monitoring and keep AWDL awake |
| `--no-toast` | ⚠️ **Auto-accepts every incoming request.** Headless testing only — never for everyday use. |
| `--name`, `--save-dir`,<br>`--fw`, `--init-table` | Display name, save directory, firmware, and init-table overrides |

---

## Workspace Crates

Twelve crates, one `cargo` workspace, Rust Edition 2024.

| Crate | What it does |
| :--- | :--- |
| [`crates/radio-phy`](crates/radio-phy) | The hardware-independent `RadioPhy` trait: `tx`, `rx`, `set_channel_width`, `RadioCapabilities` |
| [`crates/rtl8812bu-winusb`](crates/rtl8812bu-winusb) | WinUSB driver for Realtek RTL8812BU / RTL8822BU — 5 GHz + 2.4 GHz, 35 USB IDs |
| [`crates/rtl8188cu-winusb`](crates/rtl8188cu-winusb) | WinUSB driver for Realtek RTL8188CU / CUS / RU — 2.4 GHz, 27 USB IDs |
| `rtl8812au-winusb`, `rtl8821cu-winusb`, `rtl8832bu-winusb`, `mt7612u-winusb`, `mt7921au-winusb` | Additional dual-band WinUSB drivers |
| [`crates/awdl-core`](crates/awdl-core) | AWDL wire codecs (PSF / MIF TLVs, data encapsulation), TSF sync, AW scheduler, `SimPhy` and pcap replay |
| [`crates/airdrop-stack`](crates/airdrop-stack) | `smoltcp` IPv6, mDNS responder / browser, `rustls` HTTPS `8770`, AirDrop server and client (`dvzip` / ODC cpio) |
| [`crates/win-ui`](crates/win-ui) | WinRT BLE watcher and wake-up advertiser, toasts, save directory, autostart, sound, high-resolution timer |
| [`crates/app`](crates/app) | The pipeline that wires it all together, plus both binaries: `windrop` (CLI) and `windrop-ui` (Dynamic Island GUI + WinUSB switcher) |

```powershell
cargo test --workspace                                   # 254 tests
cargo clippy --workspace --all-targets -- -D warnings    # zero warnings
```

---

## Security & Privacy

AirDrop requests come from untrusted devices nearby, so WinDrop treats every input as hostile. Full threat model: [SECURITY.md](.github/SECURITY.md).

- **Nothing is saved without your click.** Every incoming `/Ask` needs an explicit **Accept**. It times out by itself and is cancelled if the sender disconnects. (The CLI's `--no-toast` test flag turns this off — don't use it day to day.)
- **Links are never auto-opened.** A received URL is only copied to the clipboard. **Open Link** exists only for well-formed `http://` / `https://` URLs; `file://`, custom schemes and anything with control characters are refused.
- **Archives can't escape the save folder.** Extraction is staged in a temp directory and rolled back on truncation or size-cap violations. `..` and absolute paths are rejected, symlinks and reparse points are skipped.
- **Filenames are made Windows-safe.** macOS / iOS NFD names are normalized to NFC; forbidden characters and reserved device names (`CON`, `NUL`, …) are sanitized.
- **The elevated helper is minimal.** Driver switching is the only code that runs as administrator. It reports back through its **exit code only**, writes **no temp files**, and calls `System32\pnputil.exe` by absolute path with argument arrays — no shell, no `cmd.exe /c`, no `PATH` lookup.
- **Slow-header connections are dropped.** The HTTP server enforces a header timeout against slowloris-style stalls.
- **Nothing leaves the radio link.** No account, no cloud relay, no telemetry. Transfers run over link-local IPv6 on the AWDL link between the two devices.

Found a vulnerability? Please report it privately — see [SECURITY.md](.github/SECURITY.md).

---

## Honest Limitations, FAQ & Roadmap

### Limitations today

- **"Everyone" mode only.** *Contacts Only* needs an Apple-signed identity that a third-party app cannot have. To receive from your PC, the iPhone must be set to **Everyone for 10 Minutes**. While WinDrop runs, nearby devices can see your PC and send requests; each one still needs your Accept.
- **A dedicated dongle.** While bound to WinUSB the dongle is not a Windows network adapter. **Restore Wi-Fi** reverts it in one click.
- **High-Speed Block Ack (Beta).** Use this tray option to enable hardware RX Block Ack on RTL8832BU and MT7921AU. Both default to off. Outbound transfers do not yet use TX A-MPDU aggregation.
- **URLs and text are receive-only.** Files go both ways; links and text go iPhone → PC.
- **Send limits.** 256 files and 4 folder levels per drop; a single file must be under 8 GiB (ODC cpio format limit).
- **Young crypto backend.** Staying free of C means using `rustls-rustcrypto`, which is still alpha upstream.
- **Unsigned binaries.** Release executables are not code-signed yet.

### FAQ

**Will this break my PC's internet?**
No. WinDrop only touches the dongle you pick in **Wi-Fi Dongle Settings…**. Your built-in Wi-Fi or Ethernet keeps working.

**Do I need to install anything on the iPhone?**
No. It is the stock Share Sheet → AirDrop.

**Do I need extra driver tools, test-signing mode, or a custom certificate?**
No. WinDrop binds the WinUSB driver that ships with Windows, signed by Microsoft.

**Can I get my normal Wi-Fi dongle back?**
Yes — **Restore Wi-Fi** on the same settings card.

**Does it work with iPad and Mac?**
They speak the same AirDrop protocol, but the UI and testing are built around iPhone. Reports welcome.

**My dongle isn't listed.**
Check the WLAN VID:PID and chipset revision, then open a [dongle request](../../issues/new/choose).

### Roadmap

- **Even faster PC → iPhone TX:** Outbound TX A-MPDU aggregation and VHT 80 MHz TX rates on 5 GHz.
- **Wider hardware verification** of the auto-recognized dongle IDs, with community reports.

---

## Demo Videos (Optional)

Prefer motion? Short silent films are in the [trailer gallery](docs/trailers_open/index.html), or watch the [live receive & send flow](docs/trailers_open/02_live_receive_send_flow.mp4) directly. Everything above works without them.

---

## Credits, Contributing & License

**Standing on the shoulders of**

- [seemoo-lab/owl](https://github.com/seemoo-lab/owl) and [seemoo-lab/opendrop](https://github.com/seemoo-lab/opendrop) — the open AWDL and AirDrop research that made this possible, plus community findings on the iOS 17–26 `TransferID` / `dvzip` changes.
- Linux mainline [`rtw88`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/net/wireless/realtek/rtw88) and [`rtl8192cu`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/net/wireless/realtek/rtlwifi/rtl8192cu) — register sequences, firmware loading logic and USB ID tables. Firmware blobs are redistributed unmodified from [`linux-firmware`](https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git) under [`LICENCE.rtlwifi_firmware.txt`](assets/firmware/LICENCE.rtlwifi_firmware.txt), [`LICENCE.mediatek`](assets/firmware/LICENCE.mediatek) and [`LICENCE.ralink_a_mediatek_company_firmware`](assets/firmware/LICENCE.ralink_a_mediatek_company_firmware).
- [`nusb`](https://github.com/kevinmehall/nusb), [`smoltcp`](https://github.com/smoltcp-rs/smoltcp) and [`rustls`](https://github.com/rustls/rustls) — the pure-Rust USB, TCP/IP and TLS foundations.

**Contributing.** New dongle IDs, chipset drivers, protocol fixes and translations are all welcome. Start with [CONTRIBUTING.md](.github/CONTRIBUTING.md), report vulnerabilities via [SECURITY.md](.github/SECURITY.md), and see [CHANGELOG.md](docs/CHANGELOG.md) for what changed.

**License.** [GPL-2.0-only](LICENSE) — WinDrop includes driver logic derived from the Linux kernel (`rtw88` / `rtw89`: GPL-2.0 OR BSD-3-Clause, `mt76`: ISC, `rtlwifi`: GPL-2.0). Vendor firmware in [`assets/firmware/`](assets/firmware) is redistributed unmodified under its own `LICENCE.*` files and is not covered by the GPL. WinDrop does not bundle any third-party driver installer; it binds Windows' inbox `winusb.inf`. The full audit of Rust crate licenses, firmware, and Apple trademark notices is in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
