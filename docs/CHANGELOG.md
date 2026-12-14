# Changelog

All notable changes to **WinDrop** are documented in this file.

## [Unreleased]

### Added
- **In-app Language setting**: Tray → **Language** submenu (Auto (Windows) / English / 한국어 / 日本語 / 中文) with a radio check on the active choice. The choice is saved to `%LOCALAPPDATA%\WinDrop\language.txt` and applied live without restarting; an explicit `--lang` still takes precedence at startup.

## [0.1.0] - 2026-11-27

### Added
- **5 GHz AirDrop Driver (`rtl8812bu-winusb`)**: Pure-Rust WinUSB 2T2R driver for Realtek `RTL8812BU` / `RTL8822BU` supporting 5 GHz (20 MHz OFDM up to 54 Mbps PHY rate) and 2.4 GHz (Ch 6) with automatic priority detection and 2.4 GHz `RTL8188CU` fallback.
- **75 Retail USB Wi-Fi IDs**: Full Linux mainline `rtw8822bu` (37 IDs) and `rtl8192cu` (38 IDs) retail VID:PID tables wired across both drivers and the GUI dongle manager (2 hardware-verified, 73 auto-recognized via ID tables).
- **Zero-Zadig One-Click WinUSB Switcher & Revert**: Silent setup via Microsoft's inbox signed `winusb.inf` + one-click revert back to standard Windows Wi-Fi directly from the tray → **Wi-Fi Dongle Settings…** card.
- **Bidirectional AirDrop (Windows ↔ iPhone)**: Drag-and-drop files and folders onto the Dynamic Island floating bar — or click it directly to pick files (with symlink/junction protection), modern iOS 17–26 `TransferID` + `TransferType` + streaming temp-spool `application/x-dvzip` uploads, and incoming URL/text AirDrop (`Items`, receive-only, clipboard copy + click-to-open for `http://`/`https://`).
- **Global AWDL Compatibility**: Multi-channel social discovery (`Ch 149 → Ch 6 → Ch 44`), RFC 6762 mDNS IPv6 Hop Limit 255 + 2-stage PTR→SRV→AAAA resolution, macOS/iOS NFD→NFC filename normalization, and Windows-forbidden character sanitization.
- **Multi-Language Documentation & CI**: English, Korean, Japanese, and Simplified Chinese READMEs, 2x GDI+ UI showcase renders (sample data), GitHub Actions Windows CI + tagged release packaging, and `GPL-2.0-or-later` licensing.
- **4-Language Native GUI (`EN/KO/JA/ZH-CN`)**: Dynamic Island, tray menu, file picker, error messages, and dongle settings localized to English, Korean, Japanese, and Simplified Chinese, auto-selected from the Windows display language (`--lang` override supported).
- **`--demo` Dongle-Free Preview**: Preview the Dynamic Island receive flow without any USB dongle attached.
- **Single-Instance Lock**: A second launch no longer starts a competing engine on the same dongle.

### Security
- **Exit-code-only elevated WinUSB helper**: The elevated driver helper reports results solely via its exit code — no temp-file writes or free-form IPC.
- **HTTP header slowloris timeout**: Connections that stall while sending request headers are dropped.

### Fixed
- Fixed `RTL8812BU` Bulk OUT stall handling: stalled TX endpoints are now recovered instead of hanging the link.
- Fixed `RTL8812BU` RX `shift`-before-`phy_status` offset bug causing missing 5 GHz OFDM RSSI readings.
- Replaced locale-dependent `pnputil` text parsing with direct Win32 SetupAPI device enumeration (works on all Windows UI languages).
- Fixed elevated driver revert to invoke `System32\pnputil.exe` directly via WinDrop's own helper instead of `cmd.exe /c`, preventing AutoRun injection and masked exit codes.
- Fixed upload cancellation race conditions (`cancel_gen` + grant revocation) and ghost `/Ask` prompts when the sender disconnects early.
- Fixed `Per-Monitor DPI v2` scaling and secondary-monitor positioning on `WM_DPICHANGED` / `WM_DISPLAYCHANGE`.
