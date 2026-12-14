# Security Policy

## Supported Versions

| Version | Supported |
| ------- | --------- |
| `0.1.x` | ✅ |
| `< 0.1` | ❌ |

## Scope & Threat Model

WinDrop operates in AirDrop **"Everyone"** mode over local 802.11 AWDL radio links and exposes an HTTPS server on link-local IPv6 port `8770`. Because AirDrop transfers originate from untrusted nearby devices, WinDrop enforces strict defense-in-depth boundaries:

- **Explicit User Consent (default GUI / Toast mode)**: In the default Dynamic Island GUI and the CLI Toast mode, every incoming `/Ask` requires explicit acceptance (with automatic timeout & sender-disconnect cancellation) before an upload grant is issued.
  > ⚠️ **`--no-toast` disables this protection.** It is a headless testing flag for the `windrop` CLI that **auto-accepts every incoming request** from any nearby device. Never use it on an untrusted network or for everyday use.
- **Strict Path & Archive Containment**: `airdrop-stack::cpio` stages extractions in a temporary directory, rejects `..` and absolute paths, normalizes NFD→NFC, sanitizes Windows-forbidden characters and reserved device names, restricts Apple media conversion stems to explicit extension pairs, skips symlinks/reparse points, and rolls back on truncation or size-cap violations.
- **No Shell Escalation**: Driver switching uses WinDrop's own elevated headless helper (`--install-winusb` / `--restore-wifi`) calling absolute `System32\pnputil.exe` with argument arrays — never `cmd.exe /c` — and validates all instance IDs and OEM INF ownership before touching driver state.

## Elevated Helper Security Model

The one-click WinUSB switch / revert is the only code path that runs elevated (UAC prompt, WinDrop's own executable):

- **Exit-code-only IPC**: The helper reports its result to the GUI solely through its process exit code. It accepts no result-file path and returns no free-form text.
- **No temp-file writes**: The elevated process writes no files in `%TEMP%` or any other user-writable location, so there is no symlink/planting surface between the unelevated GUI and the helper.
- **Direct `System32\pnputil.exe`**: `pnputil.exe` is resolved from the absolute system directory and invoked with argument arrays; no shell, `PATH` lookup, or `cmd.exe` is involved.
- **Validated inputs**: Device instance IDs are checked against a strict token allow-list, and only WinDrop-attributable `oemXX.inf` packages are ever removed (without `/force`).

## Firmware Provenance

The Realtek firmware blobs under `assets/firmware/` are redistributed, unmodified, from the upstream Linux [`linux-firmware`](https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git) repository — `rtw88/rtw8822b_fw.bin` (used by the `rtw88` driver) and `rtlwifi/rtl8192cufw*.bin` — under Realtek's redistribution license ([`assets/firmware/LICENCE.rtlwifi_firmware.txt`](../assets/firmware/LICENCE.rtlwifi_firmware.txt)). WinDrop does not patch them. You can verify a copy with `Get-FileHash -Algorithm SHA256` against the upstream files.

## Out of Scope

- **Physical USB access**: Attacks requiring physical access to the PC or its USB ports (malicious or swapped dongles, hardware implants).
- **"Everyone"-mode discoverability**: While WinDrop is running, nearby devices can discover it and send transfer requests. This is how AirDrop "Everyone" mode works by design; accepting a request remains the user's decision.

## Reporting a Vulnerability

Please **do not** open public GitHub issues for security vulnerabilities. Instead, report privately via GitHub Security Advisories (**Security → Advisories → Report a vulnerability**) with reproduction steps and affected crate/lines.

We aim to send an initial acknowledgment within **72 hours**.
