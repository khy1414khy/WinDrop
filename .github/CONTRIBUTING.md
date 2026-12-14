# Contributing to WinDrop

Thank you for your interest in **WinDrop**! Contributions — from new USB VID:PID entries and chipset drivers to protocol improvements and translations — are warmly welcome.

## Development Setup

1. Install the latest stable Rust toolchain (`rustup`, Edition 2024) on Windows 10 (2004+) or Windows 11.
2. Run the full test & lint suite before opening a PR:

```powershell
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Adding a Rebadged USB Dongle ID

If your USB Wi-Fi dongle uses an already-supported chipset (`RTL8812BU`/`RTL8822BU` or `RTL8188CU`):

1. Add its `(VID, PID)` tuple to:
   - `crates/rtl8812bu-winusb/src/usb.rs` (`RTL8822BU_USB_IDS`), or
   - `crates/rtl8188cu-winusb/src/usb.rs` (`RTL8188CU_USB_IDS`).
2. `windrop-ui`'s dongle settings card automatically picks up new entries from those constants.
3. Open a PR with the dongle model name and confirmation that `probe_8812bu` or WinDrop connects cleanly.

## Architecture Notes

- **100% Pure Rust**: Please avoid introducing C/C++ build dependencies (`cc`, `bindgen`, native OpenSSL/libusb).
- **Hardware Abstraction**: All new chipset drivers should implement `radio_phy::RadioPhy` in their own crate under `crates/`.
- **License**: All contributions are licensed under `GPL-2.0-or-later`.

## Translations & Documentation

WinDrop ships a native 4-language UI and matching documentation (`en`, `ko`, `ja`, `zh-CN`):

1. **GUI strings**: Add or update fields in [`crates/app/src/bin/windrop_ui/strings.rs`](../crates/app/src/bin/windrop_ui/strings.rs) for all 4 tables (`EN`, `KO`, `JA`, `ZH`) and update unit tests in `strings::tests`.
2. **Showcase images**: Re-render all 4 localized 2x GDI+ boards whenever UI copy or layout changes:
   ```powershell
   cargo run -p windrop --bin windrop-ui -- --render-showcase docs/assets --lang all
   ```
3. **READMEs**: Keep `README.md` (English source of truth), `README.ko.md`, `README.ja.md`, and `README.zh-CN.md` synchronized in section order, feature claims, CLI flags, and supported dongle counts.
