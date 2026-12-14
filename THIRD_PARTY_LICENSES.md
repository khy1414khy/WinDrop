# Third-Party Licenses & Legal Notices

This document records the licensing status of everything WinDrop ships or derives from: its own source code, Linux-kernel-derived driver logic, vendor firmware blobs, Rust crate dependencies, driver-installation tooling and Apple trademarks.

> This is an engineering audit, not legal advice. If you redistribute WinDrop commercially or in a modified form, have the findings below reviewed by counsel.

**Audit date:** 2026-12-14 · **Scope:** `Cargo.toml`, `Cargo.lock`, `LICENSE`, `crates/**`, `assets/**`, `.github/workflows/release.yml`, `README*.md`.

---

## 1. Project license — `GPL-2.0-or-later`

| Item | Finding |
| :--- | :--- |
| `LICENSE` | Full, unmodified text of the GNU General Public License, version 2 (June 1991). |
| `Cargo.toml` `[workspace.package]` | `license = "GPL-2.0-or-later"`. |
| Crate manifests | 8 crates inherit `license.workspace = true`; `mt7612u-winusb`, `mt7921au-winusb`, `rtl8812au-winusb` and `rtl8832bu-winusb` set `license = "GPL-2.0-or-later"` explicitly. All 12 workspace crates agree. |
| SPDX headers in `crates/**/*.rs` | 5 files carry `GPL-2.0-or-later`; 13 files carrying ported Linux tables / calibration code carry the upstream `GPL-2.0 OR BSD-3-Clause`. The remaining files have no per-file header and fall under the workspace license. |

**Effective license of a distributed binary.** WinDrop's own code is GPL-2.0-or-later. Some ported data (see §2, `rtlwifi`) is GPL-2.0-only upstream. A combined `windrop.exe` / `windrop-ui.exe` is therefore distributable under **GPL-2.0**. Recipients keep the "or later" option for WinDrop's original code. Do not add any dependency that is incompatible with GPL-2.0, for example a crate licensed only under Apache-2.0 or GPL-3.0 (see §5).

---

## 2. Linux-kernel-derived driver logic

WinDrop's userspace WinUSB drivers port register sequences, PHY/RF tables, calibration routines and USB ID tables from the mainline Linux kernel. Each upstream license is compatible with GPL-2.0-or-later.

| WinDrop crate / asset | Upstream source | Upstream SPDX | Compatible? |
| :--- | :--- | :--- | :--- |
| `rtl8812au-winusb` (tables, IQK) | `drivers/net/wireless/realtek/rtw88` (`rtw8812a`, `rtw8821a`) | `GPL-2.0 OR BSD-3-Clause` | ✅ |
| `rtl8812bu-winusb` + `assets/rtw8822b_tables.json` | `rtw88` (`rtw8822b.c`, `rtw8822b_table.c`) | `GPL-2.0 OR BSD-3-Clause` | ✅ |
| `rtl8821cu-winusb` | `rtw88` (`rtw8821c`) | `GPL-2.0 OR BSD-3-Clause` | ✅ |
| `rtl8832bu-winusb` (BB/RF/TSSI/TX-limit tables, calibration) | `drivers/net/wireless/realtek/rtw89` (`rtw8852b`) | `GPL-2.0 OR BSD-3-Clause` | ✅ |
| `mt7612u-winusb` | `drivers/net/wireless/mediatek/mt76` (`mt76x2u`) | `ISC` | ✅ |
| `mt7921au-winusb` | `mt76` (`mt7921`) | `ISC` | ✅ |
| `rtl8188cu-winusb` + `assets/init_table.json` | `drivers/net/wireless/realtek/rtlwifi/rtl8192cu` (`table.c`), behavioural reference to `rtl8xxxu` | `GPL-2.0` (GPL-2.0-only) | ✅ (pins the combined binary to GPL-2.0; see §1) |

The JSON tables under `assets/` were generated from those upstream files. Each table records its generator and upstream source in its metadata.

---

## 3. Driver installation — Zadig & `libwdi`

| Question | Finding |
| :--- | :--- |
| Is `zadig.exe` bundled in the repo or release zip? | **No.** The release file list in `.github/workflows/release.yml` contains no Zadig binary. No `zadig*` file exists in the repository. |
| Is `libwdi` linked, vendored or called? | **No.** `Cargo.lock` has no `libwdi` crate, and no C/FFI binding to it exists. |
| How is WinUSB bound then? | WinDrop uses the **Windows inbox, Microsoft-signed `%SystemRoot%\INF\winusb.inf`** through SetupAPI (`SetupDiBuildDriverInfoList` on `winusb.inf` → `DiInstallDevice`), behind one UAC prompt (GUI **Set Up WinDrop**). **Restore Wi-Fi** re-selects a compatible Net-class driver. No self-signed certificates and no test-signing mode are involved. |
| References to "Zadig" in source | Only in comments and user-facing strings ("no Zadig needed"). The driver ranking logic also recognises an existing Zadig-installed package so that it can replace it. None of this is code reuse. |

**Guidance for redistributors.** Zadig is `GPL-3.0` and `libwdi` is `LGPL-3.0`. Neither license is compatible with GPL-2.0-only code. **Never bundle `zadig.exe`, `libwdi` or its generated driver packages in a WinDrop distribution.** Linking to the upstream site (`https://zadig.akeo.ie/`) in documentation is safe. Users may then install Zadig themselves as a separate program.

---

## 4. Vendor firmware blobs (`assets/firmware/`)

All firmware images are **unmodified binaries from [`linux-firmware`](https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git)**. They are **not** covered by WinDrop's GPL. Each image stays under its vendor license, and the matching license text sits in the same directory.

| File | Size (bytes) | SHA-256 (prefix) | Chipset / WinDrop crate | `linux-firmware` path | License file | How WinDrop uses it |
| :--- | ---: | :--- | :--- | :--- | :--- | :--- |
| `rtl8192cufw.bin` | 16 014 | `6327de71c544c27f` | RTL8188CU · `rtl8188cu-winusb` | `rtlwifi/` | `LICENCE.rtlwifi_firmware.txt` | Loaded at runtime from `assets/firmware` |
| `rtl8192cufw_A.bin` | 16 126 | `32846065b017c8b1` | RTL8188CU (UMC A-cut) | `rtlwifi/` | `LICENCE.rtlwifi_firmware.txt` | Runtime |
| `rtl8192cufw_B.bin` | 16 096 | `479e5e6732b0e07c` | RTL8188CU (UMC B-cut) | `rtlwifi/` | `LICENCE.rtlwifi_firmware.txt` | Runtime |
| `rtl8192cufw_TMSC.bin` | 16 126 | `c083f2db36ef33d0` | RTL8188CU (TSMC) | `rtlwifi/` | `LICENCE.rtlwifi_firmware.txt` | Runtime |
| `rtw8812a_fw.bin` | 27 030 | `abdcca4e8bf76ebf` | RTL8812AU · `rtl8812au-winusb` | `rtw88/` | `LICENCE.rtlwifi_firmware.txt` | Embedded (`include_bytes!`) |
| `rtw8821a_fw.bin` | 31 898 | `4693ece655044d96` | RTL8821AU · `rtl8812au-winusb` | `rtw88/` | `LICENCE.rtlwifi_firmware.txt` | Embedded |
| `rtw8821c_fw.bin` | 139 472 | `2ef409bc418549fc` | RTL8821CU · `rtl8821cu-winusb` | `rtw88/` | `LICENCE.rtlwifi_firmware.txt` | Embedded |
| `rtw8822b_fw.bin` | 161 240 | `a72da690597bfa99` | RTL8812BU/8822BU · `rtl8812bu-winusb` | `rtw88/` | `LICENCE.rtlwifi_firmware.txt` | Runtime |
| `rtw8852b_fw.bin` | 1 035 232 | `5b9c224ae014e0ae` | RTL8832BU/8852BU · `rtl8832bu-winusb` | `rtw89/` | `LICENCE.rtlwifi_firmware.txt` | Embedded (legacy image) |
| `rtw8852b_fw-1.bin` | 1 245 944 | `5b68415e3bfe7271` | RTL8832BU/8852BU · `rtl8832bu-winusb` | `rtw89/` | `LICENCE.rtlwifi_firmware.txt` | Embedded (current image) |
| `mt7662.bin` | 81 908 | `f7e52492f58088ca` | MT7612U · `mt7612u-winusb` | top level | `LICENCE.ralink_a_mediatek_company_firmware` | Embedded, with runtime override |
| `mt7662_rom_patch.bin` | 26 350 | `6f0e871268f6e4d9` | MT7612U · `mt7612u-winusb` | top level | `LICENCE.ralink_a_mediatek_company_firmware` | Embedded, with runtime override |
| `mt7662u.bin` | 91 412 | `527dc38380b69833` | MT7612U (USB variant) | top level | `LICENCE.ralink_a_mediatek_company_firmware` | **Not referenced by code.** Candidate for removal |
| `mt7662u_rom_patch.bin` | 20 686 | `3c358bb8feebfa12` | MT7612U (USB variant) | top level | `LICENCE.ralink_a_mediatek_company_firmware` | **Not referenced by code.** Candidate for removal |
| `WIFI_MT7961_patch_mcu_1_2_hdr.bin` | 92 192 | `a276c06c2b772adb` | MT7921AU · `mt7921au-winusb` | `mediatek/` | `LICENCE.mediatek` | Embedded |
| `WIFI_RAM_CODE_MT7961_1.bin` | 792 036 | `b94217a951518a9c` | MT7921AU · `mt7921au-winusb` | `mediatek/` | `LICENCE.mediatek` | Embedded |

### License terms that apply when redistributing firmware

- **`LICENCE.rtlwifi_firmware.txt`** (Realtek, BSD-style binary licence): redistribution in binary form, **without modification**, is allowed if the copyright notice and disclaimer are reproduced in the documentation. The licence forbids reverse engineering, decompilation and disassembly of the firmware. WinDrop only uploads the images to the device and never inspects their code. The licence also grants a limited patent licence.
- **`LICENCE.ralink_a_mediatek_company_firmware`** (Ralink/MediaTek, BSD-style): unmodified binary redistribution is allowed if the copyright notice and disclaimer are reproduced. It has the same no-reverse-engineering clause.
- **`LICENCE.mediatek`**: redistribution is allowed *"for the use with devices containing MediaTek chipsets, but not as part of the Linux kernel or in any other form which would require these files themselves to be covered by the terms of the GNU General Public License"*.

### Requirements & recommendations

1. **Keep every `LICENCE.*` file next to the blobs.** The release workflow copies the whole `assets/` directory, licence texts included, into the zip. Keep it that way.
2. **Never modify a blob.** All three licences allow only unmodified redistribution.
3. **Embedded firmware is not GPL-covered.** Five crates embed blobs with `include_bytes!`. WinDrop treats them as separate, independently licensed works: opaque data uploaded to the USB device, not part of the GPL program. The GPL is not extended to them. This statement exists to satisfy the `LICENCE.mediatek` condition. A cautious redistributor can instead load MediaTek images from disk at runtime, which is already supported for MT7612U, so the GPL executable carries no MediaTek bytes.
4. **Binary-free alternative.** For a repository without binaries, delete `assets/firmware/*.bin` and download the same files at build or setup time from `linux-firmware`. Verify them against the SHA-256 prefixes above.
5. Unused `mt7662u*.bin` can be dropped to reduce the redistributed surface.

---

## 5. Rust crate dependencies

`cargo metadata --locked --filter-platform x86_64-pc-windows-msvc` resolves **159 third-party crates**. They are grouped below by declared license expression:

| License expression | Crates | Examples |
| ---: | :--- | :--- |
| `MIT OR Apache-2.0` (incl. `MIT/Apache-2.0`, `Apache-2.0 OR MIT`) | 126 | `aes-gcm`, `chacha20poly1305`, `p256`, `hkdf`, `nusb`, `log`, `bitflags`, `windows-sys`, `heapless` |
| `MIT` | 13 | `tokio`, `mio`, `bytes`, `plist`, `quick-xml`, `pem` |
| `BSD-3-Clause` | 4 | `curve25519-dalek`, `ed25519-dalek`, `x25519-dalek`, `subtle` |
| `ISC` | 3 | `rustls-webpki`, `untrusted` |
| `Apache-2.0 OR ISC OR MIT` | 1 | `rustls` |
| `0BSD` | 2 | `smoltcp`, `managed` |
| `Unlicense OR MIT` | 2 | `memchr`, `byteorder` |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 2 | `unicode-ident`, `unicode-normalization` |
| `Zlib` / `MIT OR Zlib OR Apache-2.0` / `Zlib OR Apache-2.0 OR MIT` | 3 | `zlib-rs`, `miniz_oxide`, `tinyvec` |
| `0BSD OR MIT OR Apache-2.0` / `BSD-2-Clause OR Apache-2.0 OR MIT` | 2 | `adler2`, `zerocopy` |
| `Apache-2.0 AND ISC` | 1 | `ring`. See the note below. |

**Compatibility.** Every crate that is compiled offers at least one GPL-2.0-compatible option: MIT, BSD-2/3-Clause, ISC, 0BSD, Zlib, Unlicense or Unicode-3.0. WinDrop elects the non-Apache option where a choice exists. Apache-2.0 by itself is *not* compatible with GPL-2.0.

**`ring` note.** `ring 0.17.14` appears in `Cargo.lock` because an optional feature of the TLS stack can select it. `cargo tree -i ring --target all -e all` prints nothing, so **`ring` is not compiled into any WinDrop binary.** WinDrop uses `rustls` with the pure-Rust `rustls-rustcrypto` provider. Keep it that way: enabling `ring` or `aws-lc-rs` would add Apache-2.0-only / OpenSSL-licensed code that is incompatible with the GPL-2.0-only `rtlwifi` tables.

**Attribution.** The MIT, BSD and ISC licenses require their copyright notices in distributed binaries. Before each release, generate the full notice bundle with a tool such as `cargo about generate` or `cargo license --json` and ship it in the release zip.

---

## 6. Apple trademarks, interoperability & reverse-engineering notice

- **WinDrop is an independent, unofficial open-source project.** It is not affiliated with, endorsed by, or sponsored by Apple Inc.
- **Trademarks.** AirDrop, iPhone, iPad, Mac, macOS, iOS and Dynamic Island are trademarks of Apple Inc., registered in the U.S. and other countries. WinDrop uses these names only *nominatively*, to describe the devices and protocol it interoperates with. It does not use Apple logos, icons, artwork, fonts, sounds or other Apple copyrighted assets. The project website and README contain no Apple logo glyph or Apple-hosted imagery.
- **Interoperability.** WinDrop implements the AWDL link layer and AirDrop application protocol so that Windows PCs can exchange files with Apple devices. Its sources are public research and observation of over-the-air traffic between devices the developers own. The project contains no Apple source code, firmware, keys or certificates, and it does not bypass any access control. Because WinDrop cannot hold an Apple-signed identity, it supports only "Everyone" discovery mode.
- **Prior art credited:**
  - [seemoo-lab/owl](https://github.com/seemoo-lab/owl): Open Wireless Link, an open AWDL implementation (GPL-3.0).
  - [seemoo-lab/opendrop](https://github.com/seemoo-lab/opendrop): an open AirDrop implementation (GPL-3.0).
  - The accompanying papers by the Secure Mobile Networking Lab (TU Darmstadt), e.g. *"One Billion Apples' Secret Sauce: Recipe for the Apple Wireless Direct Link Ad hoc Protocol"* (MobiCom 2018) and *"A Billion Open Interfaces for Eve and Mallory"* (USENIX Security 2019).

  WinDrop uses these projects as **protocol references only**. Because both are GPL-3.0, **contributors must not copy code from OWL or OpenDrop into WinDrop**: GPL-3.0 code cannot be combined with the GPL-2.0-only `rtlwifi` tables.

---

## 7. Other bundled assets

| Asset | Origin | License |
| :--- | :--- | :--- |
| `assets/windrop.ico`, `docs/assets/*` (hero SVG, UI showcase PNGs) | Created for WinDrop; showcase images are rendered by `windrop-ui --render-showcase` | GPL-2.0-or-later (project) |
| `docs/trailers_open/*.mp4` | Produced for WinDrop | GPL-2.0-or-later (project) |
| `assets/init_table.json`, `assets/rtw8822b_tables.json` | Generated from Linux kernel tables (§2) | Upstream licenses in §2 |

---

## 8. Release checklist

- [ ] `LICENSE`, `THIRD_PARTY_LICENSES.md` and `assets/firmware/LICENCE.*` are in the zip.
- [ ] A crate-notice bundle (`cargo about` or equivalent) is generated and included.
- [ ] `cargo tree -i ring --target all -e all` prints nothing.
- [ ] No `zadig*.exe`, `libwdi*` or self-signed driver package is in the zip.
- [ ] Firmware blobs match the SHA-256 prefixes in §4 (unmodified).
- [ ] The source for the exact release tag is publicly available (GPL §3).
