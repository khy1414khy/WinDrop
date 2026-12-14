<div align="center">

<img src="../assets/hero.svg" alt="WinDrop" width="640" />

**iPhone의 AirDrop 목록에 내 Windows PC가 뜹니다.**

Windows용 네이티브 AirDrop. 지원되는 USB Wi-Fi 동글로 5&nbsp;GHz AWDL을 통해 iPhone의 파일을 받고, 드래그 앤 드롭으로 다시 보낼 수 있습니다. 휴대폰에는 아무것도 설치하지 않습니다.

[![Rust](https://img.shields.io/badge/Rust-Edition%202024-CE422B?logo=rust&logoColor=white)](../../Cargo.toml)
[![Windows](https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-0078D4)](#빠른-시작-3단계)
[![AirDrop](https://img.shields.io/badge/AirDrop-iOS%2017%E2%80%9326-0A84FF)](#주요-기능)
[![Tests](https://img.shields.io/badge/Tests-254%20passing-2EA043)](#워크스페이스-크레이트)
[![Native UI](https://img.shields.io/badge/Native%20UI-EN%20%C2%B7%20KO%20%C2%B7%20JA%20%C2%B7%20ZH--CN-8B5CF6)](#주요-기능)
[![License](https://img.shields.io/badge/License-GPL--2.0--or--later-blue)](../../LICENSE)

[English](../../README.md) · **한국어** · [日本語](./README.ja.md) · [简体中文](./README.zh-CN.md)

**[⬇ 설치 프로그램 (.exe) 받기](../../../../releases)** · [포터블 (.zip)](../../../../releases) · [웹사이트](../index.html) · [빠른 시작](#빠른-시작-3단계)

<img src="../assets/showcase-ko.png" alt="WinDrop Dynamic Island-style UI (한국어)" width="100%" />

<sub>WinDrop 다이나믹 아일랜드 스타일 UI — 수신, 송신, 원클릭 동글 설정</sub>

### 실제 작동 장면

<table>
<tr>
<td width="50%" valign="top" align="center">
<img src="../assets/capture-iphone-to-pc.png" alt="iPhone에서 PC로: AirDrop 시트와 Windows 수신 화면" width="100%" /><br />
<b>iPhone → PC</b> · <sub>주 경로</sub><br />
<sub>iPhone에서 공유 → AirDrop → <b>WinDrop PC</b>를 누르면, Windows의 WinDrop Dynamic Island에 수신 진행률이 표시됩니다.</sub>
</td>
<td width="50%" valign="top" align="center">
<img src="../assets/capture-pc-to-iphone.png" alt="PC에서 iPhone으로: Windows 전송 화면과 iPhone 수락 알림" width="100%" /><br />
<b>PC → iPhone</b> · <sub>드래그 앤 드롭</sub><br />
<sub>Island 위로 파일을 끌어다 놓고 iPhone을 고릅니다. 먼저 iPhone을 <b>모든 사람에 대해 10분 동안</b>으로 설정해야 하며, iOS에는 미리보기 썸네일 없이 텍스트만 있는 수락 알림이 표시됩니다.</sub>
</td>
</tr>
</table>

<table>
<tr>
<td width="33%" align="center"><img src="../assets/state_ask.png" alt="수신 요청" width="100%" /><br /><sub>수신 요청</sub></td>
<td width="33%" align="center"><img src="../assets/state_uploading.png" alt="수신 중" width="100%" /><br /><sub>수신 중</sub></td>
<td width="33%" align="center"><img src="../assets/state_dongle.png" alt="동글 설정" width="100%" /><br /><sub>동글 설정</sub></td>
</tr>
</table>

</div>

> **하드웨어가 필요합니다. 먼저 읽어 주세요.**
> WinDrop을 쓰는 동안에는 전용 [Realtek USB Wi-Fi 동글](#지원-usb-wi-fi-동글)이 PC에 꽂혀 있어야 합니다. WinDrop용으로 전환한 동글은 AirDrop만 담당하고 인터넷 어댑터로는 쓸 수 없습니다. **일반 Wi-Fi 복귀**를 한 번 누르면 호환 Windows Wi-Fi 드라이버로 전환합니다. PC가 쓰던 유선 랜이나 내장 Wi-Fi 연결은 전혀 건드리지 않습니다.

<sub>AirDrop, iPhone, iPad, Mac, iOS, Dynamic Island는 Apple Inc.의 상표입니다. WinDrop은 Apple과 무관한 독립 오픈소스 프로젝트이며, Apple의 승인이나 보증을 받지 않았습니다.</sub>

---

## 왜 WinDrop인가?

iPhone과 PC 사이에 파일을 옮기는 도구는 많습니다. WinDrop은 그중에서 AirDrop 자체를, Windows에서 그대로 쓰는 도구입니다.

| | **WinDrop** | LocalSend | KDE Connect | PairDrop | `owl` + `opendrop` |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **iOS 기본 공유 시트 사용** (iPhone 앱 설치 불필요) | ✅ | ❌ 앱 설치 필요 | ❌ 앱 설치 필요 | ❌ iPhone에서 브라우저를 열어야 함 | ✅ |
| **5 GHz AWDL 직접 연결** (같은 공유기 불필요) | ✅ | ❌ 같은 LAN 필요 | ❌ 같은 LAN 필요 | ❌ 같은 Wi-Fi·공유기 필요 | ✅ |
| **Windows 네이티브 유저모드** (VM·WSL 불필요) | ✅ | ✅ | ✅ | ✅ 브라우저에서 실행 | ❌ Linux·macOS 전용 |
| **원클릭 내장 드라이버 설정·복귀** | ✅ | 해당 없음 (무선 드라이버 미사용) | 해당 없음 | 해당 없음 — 동글 불필요 | ❌ 모니터 모드 수동 설정 |
| **양방향 파일 + URL·텍스트** | ✅ 파일은 양방향 · URL·텍스트는 iPhone → PC | ✅ | ✅ | ✅ | ✅ 파일 · URL은 송신만 |
| **단일 네이티브 실행 파일 (추가 런타임 불필요)** | ✅ | 네이티브 앱 | 네이티브 앱 | 웹 앱 | Python + C 빌드 |

대신 하드웨어가 필요합니다. 다른 Windows용 도구는 동글 없이 동작하지만 WinDrop은 동글이 있어야 합니다. iPhone에 앱을 설치하고 같은 공유기에 연결해 써도 괜찮다면 LocalSend가 더 간단하고 훌륭한 선택입니다. WinDrop은 공유 시트 → AirDrop이라는 익숙한 경로를 그대로 쓰고 싶을 때를 위한 도구입니다.

---

## 주요 기능

**그냥 AirDrop을 쓰고 싶은 분께**

- **iPhone 공유 시트에 PC가 뜹니다.** 공유 → AirDrop → 내 PC를 고르고, PC 화면 상단 팝업에서 **수락** / **거절**을 누르면 됩니다. 받은 파일은 `다운로드\AirDrop`(`Downloads\AirDrop`)에 저장됩니다.
- **클릭 한 번이나 끌어다 놓기로 iPhone에 보냅니다.** 상단 바를 바로 클릭하거나 파일·폴더를 끌어다 놓고(또는 트레이 → <b>iPhone으로 파일 보내기…</b>) 받을 iPhone을 선택합니다. 한 번에 파일 256개, 폴더 4단계까지 보낼 수 있습니다.
- **링크와 텍스트도 받습니다.** iPhone에서 AirDrop으로 보낸 URL이나 텍스트는 클립보드에 복사됩니다. URL에는 **링크 열기** 버튼이 따로 표시되며, WinDrop이 브라우저를 멋대로 띄우는 일은 없습니다. 열 수 있는 링크는 `http://` / `https://`뿐입니다.
- **원클릭 내장 WinUSB 드라이버 설정과 복귀.** **WinDrop 설정**을 누르면 Microsoft가 서명한 Windows 내장 `%SystemRoot%\INF\winusb.inf`를 조용히 적용합니다. 별도 드라이버 설치 도구도, 자체 서명 인증서도, 테스트 서명 모드도 필요 없습니다. **일반 Wi-Fi 복귀**를 누르면 호환 Windows Wi-Fi 드라이버로 전환합니다.
- **평소에는 눈에 띄지 않습니다.** 트레이에 상주하다가 화면 상단에 Dynamic Island 스타일의 플로팅 바로 나타납니다. 진행 링, 클릭해서 취소, PC 표시 이름 변경(트레이 → **기기 이름 변경…**), Windows 시작 시 자동 실행, 알림음, 중복 실행 방지를 지원합니다.
- **4개 언어 네이티브 UI.** 영어·한국어·일본어·중국어 간체를 지원합니다. Windows 표시 언어(`GetUserDefaultUILanguage`)를 따라가며, `--lang en|ko|ja|zh`로 직접 지정할 수도 있습니다.

**Rust·시스템 개발자께**

- **WinUSB 위에서 도는 유저모드 802.11 드라이버.** [`nusb`](https://github.com/kevinmehall/nusb)로 RTL8812BU/8822BU와 RTL8188CU의 펌웨어 다운로드, MAC / BB / RF 레지스터 초기화, 모니터 모드 수신, 802.11 프레임 직접 송출까지 처리합니다. 커널 드라이버도, NDIS도, Wintun도 없습니다. 칩셋은 `RadioPhy` 트레이트 하나 뒤에 끼워 넣습니다.
- **AWDL을 처음부터 구현했습니다.** PSF / MIF 액션 프레임과 TLV, TSF 클록 동기화, Availability Window 기반 송신 게이팅, 소셜 채널 순회(Ch 149 → 6 → 44), 802.11 데이터 ↔ 이더넷 캡슐화가 들어 있습니다.
- **네트워크 스택이 앱 안에 있습니다.** `smoltcp` IPv6 링크-로컬, `_airdrop._tcp.local` mDNS 응답기·브라우저, 포트 `8770`의 `rustls` HTTPS를 씁니다. 암호 백엔드는 `ring` / `aws-lc` 대신 순수 Rust인 `rustls-rustcrypto`입니다.
- **최신 AirDrop 프로토콜.** `/Discover`, iOS 17–26의 `TransferID` + `TransferType`을 담은 `/Ask`, 그리고 `application/x-dvzip`(zlib 압축 ODC cpio) 스트리밍 `/Upload`를 지원합니다. 송신 데이터는 임시 스풀 파일을 거치므로 메모리에 통째로 올리지 않습니다.
- **WinRT BLE 깨우기.** Apple Continuity AirDrop 비콘(`0x004C`, 타입 `0x05`)을 감지하고, 같은 형식의 광고를 내보내 주변 iPhone을 깨웁니다.
- **무선 장비 없이도 테스트할 수 있습니다.** `--phy sim`과 `--phy pcap:PATH` 리플레이로 스택 전체를 돌려 볼 수 있습니다. 자동화 테스트 254개가 통과하고, `cargo clippy --workspace --all-targets -- -D warnings`에서 경고가 없으며, 빌드 과정에서 C / C++ 코드는 한 줄도 컴파일하지 않습니다.

---

## 동작 원리 (아키텍처)

```mermaid
flowchart LR
    APPLE["iPhone / iPad / Mac<br/>기본 AirDrop"]

    subgraph HW["하드웨어"]
        DONGLE["USB Wi-Fi 동글<br/>AWDL · Ch 149 / 44 / 6"]
        BLE["WinRT BLE<br/>0x004C 깨우기"]
    end

    subgraph RUST["WinDrop — 순수 Rust Windows 유저모드"]
        PHY["rtl8812bu-winusb<br/>rtl8188cu-winusb"]
        AWDL["awdl-core<br/>TSF 동기화 · AW 게이팅"]
        STACK["airdrop-stack<br/>smoltcp IPv6 · mDNS · rustls 8770 · dvzip/cpio"]
        UI["windrop-ui<br/>Dynamic Island"]
    end

    APPLE <-->|"802.11 AWDL"| DONGLE
    APPLE <-->|"BLE 광고"| BLE
    DONGLE <-->|"WinUSB (nusb)"| PHY
    PHY --> AWDL --> STACK --> UI
    BLE <-->|"win-ui"| UI
```

1. **깨우기.** iPhone이 공유 시트를 열면 BLE 비콘을 내보냅니다. WinDrop이 이를 감지해 AWDL 세션을 시작합니다. PC가 보내는 쪽일 때는 같은 비콘을 직접 광고합니다.
2. **동기화.** `awdl-core`가 동글을 통해 iPhone과 PSF / MIF 액션 프레임을 주고받으며 Availability Window 클록을 맞춥니다.
3. **발견.** 이 링크 위에서 `airdrop-stack`이 IPv6 링크-로컬과 mDNS를 돌려 서로의 `_airdrop._tcp.local` 서비스를 찾습니다.
4. **전송.** 포트 `8770`의 HTTPS로 `/Discover` → `/Ask`(여기서 **수락**을 누릅니다) → `/Upload` 순으로 진행합니다. 받은 데이터는 임시 폴더에 먼저 풀고, 성공했을 때만 저장 폴더로 옮깁니다.

Windows 입장에서는 네트워크 어댑터가 새로 생기지 않습니다. 동글은 프로세스 하나가 독점하는 원시 무선 장치로만 동작합니다.

---

## 지원 USB Wi-Fi 동글

WinDrop은 실기 검증을 마친 듀얼밴드 5개 계열(MT7921AU, RTL8832BU/8852BU, RTL8812AU, MT7612U/MT7662U, RTL8811CU/RTL8821CU)과 코드 이식된 듀얼밴드 RTL8812BU/8822BU 계열, 2.4 GHz 전용 RTL8188CU 계열을 지원합니다.

**제대로 된 실사용 속도(3~4+ MB/s)를 내려면 5 GHz 지원 USB Wi-Fi 랜카드가 필요합니다.** 2.4 GHz 전용 동글은 속도가 크게 떨어져 기본 연결 확인용으로만 권장합니다.

| 칩셋 | `--phy` | 대역 | 상태 | 비고 |
| :--- | :--- | :--- | :--- | :--- |
| **MediaTek MT7921AU** | `mt7921au` | 5 GHz + 2.4 GHz | ✅ 5 GHz 실기 검증 | 고속 Block Ack(베타) 선택 가능 |
| **Realtek RTL8832BU / RTL8852BU** | `rtl8832bu` | 5 GHz + 2.4 GHz | ✅ 5 GHz 실기 검증 | 고속 Block Ack(베타) 선택 가능 |
| **Realtek RTL8812AU** | `rtl8812au` | 5 GHz + 2.4 GHz | ✅ 5 GHz 실기 검증 | RTL8821AU / RTL8811AU도 구동 (아래 참고) |
| **MediaTek MT7612U / MT7662U** | `mt7612u` | 5 GHz + 2.4 GHz | ✅ 5 GHz 실기 검증 | 펌웨어를 실행 시 디스크에서 불러올 수 있음 |
| **Realtek RTL8811CU / RTL8821CU** | `rtl8821cu` | 5 GHz + 2.4 GHz | ✅ 5 GHz 실기 검증 | 1×1 듀얼밴드 |
| **Realtek RTL8812BU / RTL8822BU** | `rtl8812bu` | 5 GHz + 2.4 GHz | 🧪 5 GHz 코드 이식 | `rtw8822bu.c` 기준 **35**개 ID. `0BDA:B812`(NEXI NX-AC1300)로 Ch 36 / 44 / 6 수신 확인 |
| **Realtek RTL8188CU / CUS / RU** | `rtl8188cu` | 2.4 GHz 전용 (Ch 6) | ⚠️ 2.4 GHz 테스트용 | `rtl8192cu` 기준 **27**개 ID. `0BDA:8176` 검증 |

> **`--phy rtl8821au`** 는 `rtl8812au-winusb` 드라이버 계열을 사용합니다. RTL8821AU는 RTL8812AU의 1×1 자매 칩입니다.

펼쳐 볼 수 있는 ID 목록이 있는 두 계열의 시판 예시입니다.

| 칩셋 | ID 수 | ✅ 실기 검증 | 🔎 Linux ID 테이블로 자동 인식 |
| :--- | :---: | :--- | :--- |
| **Realtek RTL8812BU / RTL8822BU** | **35** · `rtw8822bu.c` 기준 | `0BDA:B812` — NEXI NX-AC1300. | 그 외 34개: TP-Link Archer T3U / T4U v3, ASUS USB-AC55 B1 / AC58, D-Link DWA-181 / 182, Netgear A6150, Edimax EW-7822ULC 등 |
| **Realtek RTL8188CU / CUS / RU** | **27** · `rtl8192cu` 기준 | `0BDA:8176` — 범용 RTL8188CUS 802.11n 동글. | 그 외 26개: Edimax EW-7811Un, Netgear WNA1000M, D-Link DWA-121, Belkin F7D1102 등 |

> **상자의 모델명이 아니라 ID를 확인하세요.** 같은 모델명이라도 하드웨어 리비전에 따라 칩셋이 다른 경우가 많습니다. *장치 관리자 → 속성 → 자세히 → 하드웨어 ID*에서 VID:PID를 확인해 주세요. 자동 인식 동글이 잘 되는지(또는 안 되는지) [알려 주시면](../../../../issues/new/choose) 큰 도움이 됩니다.

<details>
<summary><b>RTL8812BU / RTL8822BU — 전체 35개 ID (5 GHz + 2.4 GHz)</b></summary>

| 브랜드 | 모델 · `VID:PID` |
| :--- | :--- |
| Realtek 레퍼런스 | ✅ **`0BDA:B812`** (NEXI NX-AC1300으로 검증. 이 ID를 그대로 쓰는 리브랜드 동글도 함께 인식됩니다) · `0BDA:B82C` (RTL8822BU) · `0BDA:B81A` · `0BDA:2102` |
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

기준 목록: [`crates/rtl8812bu-winusb/src/usb.rs`](../../crates/rtl8812bu-winusb/src/usb.rs)의 `RTL8822BU_USB_IDS`.

</details>

<details>
<summary><b>RTL8188CU / CUS / RU — 전체 27개 ID (2.4 GHz)</b></summary>

| 브랜드 | 모델 · `VID:PID` |
| :--- | :--- |
| Realtek 레퍼런스 | ✅ **`0BDA:8176`** (검증) · `0BDA:8170` · `0BDA:8177` · `0BDA:817A` · `0BDA:817B` · `0BDA:817D` · `0BDA:817E` · `0BDA:817F` · `0BDA:818A` · `0BDA:8191` |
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

기준 목록: [`crates/rtl8188cu-winusb/src/usb.rs`](../../crates/rtl8188cu-winusb/src/usb.rs)의 `RTL8188CU_USB_IDS`.

</details>

---

## 빠른 시작 (3단계)

**준비물:** Windows 10(2004 / 빌드 19041 이상) 또는 Windows 11, 64비트 · 지원 동글 1개 · 자동 깨우기용 Bluetooth LE(내장 또는 USB) — `--no-ble`을 쓰면 없어도 됩니다.

### 1. WinDrop 받기

**방법 A — 빌드된 릴리스 ([Releases](../../../../releases)).** 버전 태그가 올라가면 **설치 프로그램**(`WinDrop-<태그>-windows-x64-setup.exe`, 권장)과 **포터블** zip(`WinDrop-<태그>-windows-x64-portable.zip`), 그리고 `SHA256SUMS.txt`가 게시됩니다. 설치 프로그램은 기본적으로 현재 사용자 기준으로 설치되어 관리자 권한이 필요 없으며, 포터블 zip은 압축을 풀고 `windrop-ui.exe`를 실행하면 됩니다.
> **SmartScreen 안내:** 이 오픈소스 릴리스는 코드 서명이 되어 있지 않아 처음 실행할 때 Windows SmartScreen 경고가 표시될 수 있습니다(**추가 정보 → 실행**). 내려받은 파일은 `SHA256SUMS.txt`와 GitHub 빌드 출처 증명(build provenance attestation)으로 검증할 수 있습니다.

**방법 B — 소스에서 빌드** (Rust 1.89+ 안정 버전 툴체인만 있으면 됩니다. 따로 설치할 C / C++ 라이브러리는 없습니다):

```powershell
git clone https://github.com/khy1414khy/WinDrop.git WinDrop
cd WinDrop
cargo build --release -p windrop --bins

.\target\release\windrop-ui.exe
```

### 2. 동글 설정하기 (처음 한 번, 클릭 한 번)

1. 동글을 PC에 꽂습니다.
2. WinDrop 트레이 아이콘을 우클릭하고 <b>Wi-Fi 동글 설정…</b>을 엽니다.
3. **WinDrop 설정**을 누르고 Windows 관리자 권한 요청을 승인합니다.

일부 "드라이버 내장(Free Driver)" 동글은 처음에 가상 CD 드라이브로 잡혀 카드에 **드라이버 CD 모드**로 표시됩니다. 이때는 **Wi-Fi 모드 전환**을 먼저 누른 뒤 **WinDrop 설정**을 누르세요. 각 행에는 실제 USB 연결 속도(`USB 2.0` / `USB 3.0`)도 표시되며, 가장 빠른 전송을 원하면 USB 3.0 포트를 쓰세요.

무선이 준비되면 카드에 `연결됨 · Ch 149`(또는 `Ch 44` / `Ch 6`)가 표시됩니다. 동글을 다시 일반 Wi-Fi로 쓰고 싶으면 같은 카드에서 **일반 Wi-Fi 복귀**를 누르세요.

### 3. AirDrop 쓰기

| | 방법 |
| :--- | :--- |
| **받기** (iPhone → PC) | iPhone에서 공유 → AirDrop → 내 PC를 고릅니다. PC 상단 팝업에서 **수락**을 누르면 `Downloads\AirDrop`에 저장됩니다. |
| **보내기** (PC → iPhone) | Windows PC는 iCloud 연락처에 등록되어 있지 않으므로, iPhone을 찾거나 PC에서 iPhone으로 보내려면 먼저 iPhone의 AirDrop 수신 설정을 **모든 사람에 대해 10분 동안**(제어 센터 또는 설정 → 일반 → AirDrop)으로 바꿔야 합니다. 그런 다음 상단 바를 클릭하거나 파일·폴더를 끌어다 놓고(또는 트레이 → **iPhone으로 파일 보내기…**) iPhone을 고른 뒤, iPhone에서 수락을 누릅니다. 보내는 쪽이 연락처에 없으므로 iOS에는 미리보기 썸네일 없이 텍스트만 있는 수락 알림이 표시됩니다. |
| **URL·텍스트** (iPhone → PC) | 링크나 텍스트를 AirDrop으로 공유하고 **수락**을 누릅니다. 내용은 클립보드에 복사되고, 링크에는 **링크 열기** 버튼이 표시됩니다. |

### CLI 옵션

`windrop-ui.exe` — 트레이 GUI

| 옵션 | 설명 |
| :--- | :--- |
| `--lang <LANG>` | Windows 설정과 상관없이 UI 언어를 지정합니다 (`en`, `ko`, `ja`, `zh`) |
| `--phy <BACKEND>` | 무선 백엔드 (기본값 `auto`): `rtl8832bu`, `mt7921au`, `rtl8812au`, `mt7612u`, `rtl8821cu`, `rtl8812bu`, `rtl8821au`, `rtl8188cu`, `sim` |
| `--no-ble` | BLE 감시 없이 AWDL을 계속 깨워 둡니다 |
| `--name <NAME>`<br>`--save-dir <PATH>` | AirDrop 표시 이름 및 받은 파일 저장 위치 |
| `--render-showcase [DIR]` | README 쇼케이스 PNG를 다시 렌더링합니다 (`--lang all`, `en`, `ko`, `ja`, `zh`) |

`windrop.exe` — 디버깅·테스트용 헤드리스 CLI

```powershell
# 가장 좋은 동글을 골라 수신 (Windows 토스트로 수락 여부를 묻습니다)
.\target\release\windrop.exe --phy auto

# 처음 발견한 AirDrop 기기로 파일 하나 보내기
.\target\release\windrop.exe --phy auto --send .\photo.jpg
```

| 옵션 | 설명 |
| :--- | :--- |
| `--phy <BACKEND>` | 무선 백엔드 (기본값 `auto`): 칩셋 드라이버, `sim`, `pcap:PATH` (`sim`·`pcap:PATH`는 하드웨어 불필요) |
| `--send <FILE>` | 처음 발견한 AirDrop 기기로 `FILE`을 한 번 보냅니다 |
| `--no-ble` | BLE 감시 없이 AWDL을 계속 깨워 둡니다 |
| `--no-toast` | ⚠️ **들어오는 요청을 전부 자동 수락합니다.** 헤드리스 테스트 전용이며 평소에는 쓰지 마세요. |
| `--name`, `--save-dir`,<br>`--fw`, `--init-table` | 표시 이름, 저장 폴더, 펌웨어·초기화 테이블 직접 지정 |

---

## 워크스페이스 크레이트

크레이트 7개로 이루어진 `cargo` 워크스페이스이며, Rust Edition 2024를 씁니다.

| 크레이트 | 역할 |
| :--- | :--- |
| [`crates/radio-phy`](../../crates/radio-phy) | 하드웨어 독립 `RadioPhy` 트레이트: `tx`, `rx`, `set_channel_width`, `RadioCapabilities` |
| [`crates/rtl8812bu-winusb`](../../crates/rtl8812bu-winusb) | Realtek RTL8812BU / RTL8822BU용 WinUSB 드라이버 — 5 GHz + 2.4 GHz, USB ID 35개 |
| [`crates/rtl8188cu-winusb`](../../crates/rtl8188cu-winusb) | Realtek RTL8188CU / CUS / RU용 WinUSB 드라이버 — 2.4 GHz, USB ID 27개 |
| [`crates/awdl-core`](../../crates/awdl-core) | AWDL 와이어 코덱(PSF / MIF TLV, 데이터 캡슐화), TSF 동기화, AW 스케줄러, `SimPhy`와 pcap 리플레이 |
| [`crates/airdrop-stack`](../../crates/airdrop-stack) | `smoltcp` IPv6, mDNS 응답기·브라우저, `rustls` HTTPS `8770`, AirDrop 서버·클라이언트(`dvzip` / ODC cpio) |
| [`crates/win-ui`](../../crates/win-ui) | WinRT BLE 감시자·깨우기 광고, 토스트, 저장 폴더, 자동 실행, 알림음, 고해상도 타이머 |
| [`crates/app`](../../crates/app) | 전체를 잇는 파이프라인과 두 실행 파일: `windrop`(CLI), `windrop-ui`(Dynamic Island GUI + WinUSB 전환기) |

```powershell
cargo test --workspace                                   # 테스트 254개
cargo clippy --workspace --all-targets -- -D warnings    # 경고 0
```

---

## 보안 및 개인정보

AirDrop 요청은 주변의 신뢰할 수 없는 기기에서 들어옵니다. 그래서 WinDrop은 모든 입력을 일단 의심합니다. 전체 위협 모델은 [SECURITY.md](../../.github/SECURITY.md)에 있습니다.

- **누르기 전에는 아무것도 저장하지 않습니다.** 들어오는 `/Ask`는 반드시 **수락**을 눌러야 진행됩니다. 일정 시간이 지나면 자동으로 만료되고, 보낸 쪽이 연결을 끊으면 취소됩니다. (CLI의 테스트용 `--no-toast`는 이 보호를 끄므로 평소에는 쓰지 마세요.)
- **링크를 자동으로 열지 않습니다.** 받은 URL은 클립보드에 복사만 합니다. **링크 열기** 버튼은 형식이 올바른 `http://` / `https://` URL에만 나타나며, `file://`이나 커스텀 스킴, 제어 문자가 섞인 주소는 거부합니다.
- **압축 파일이 저장 폴더 밖으로 나갈 수 없습니다.** 임시 폴더에 먼저 풀고, 데이터가 잘리거나 크기 제한을 넘으면 전부 되돌립니다. `..`과 절대 경로는 거부하고, 심볼릭 링크와 재분석 지점은 건너뜁니다.
- **파일명을 Windows에 맞게 정리합니다.** macOS / iOS의 NFD 파일명을 NFC로 정규화하고, 금지 문자와 예약 장치 이름(`CON`, `NUL` 등)을 안전하게 바꿉니다.
- **관리자 권한 헬퍼는 최소한만 합니다.** 관리자 권한으로 실행되는 코드는 드라이버 전환뿐입니다. 결과는 **종료 코드로만** 돌려주고, **임시 파일을 전혀 쓰지 않으며**, `System32\pnputil.exe`를 절대 경로와 인자 배열로 직접 호출합니다. 셸도, `cmd.exe /c`도, `PATH` 탐색도 거치지 않습니다.
- **헤더를 끌며 버티는 연결은 끊습니다.** HTTP 서버에 헤더 타임아웃이 있어 slowloris류의 지연 공격을 막습니다.
- **데이터가 무선 링크 밖으로 나가지 않습니다.** 계정도, 클라우드 중계도, 텔레메트리도 없습니다. 전송은 두 기기 사이 AWDL 링크의 링크-로컬 IPv6로만 이루어집니다.

취약점을 발견하셨다면 공개 이슈 대신 비공개로 제보해 주세요. 방법은 [SECURITY.md](../../.github/SECURITY.md)에 있습니다.

---

## 솔직한 한계, FAQ, 로드맵

### 지금의 한계

- **"모든 사람" 모드만 지원합니다.** *연락처만* 모드는 Apple이 서명한 신원 인증서가 필요해서 서드파티 앱이 구현할 수 없습니다. PC에서 iPhone으로 보내려면 iPhone을 **모든 사람에 대해 10분 동안**으로 설정해야 합니다. WinDrop이 실행 중일 때는 주변 기기가 내 PC를 발견하고 요청을 보낼 수 있지만, 수락하지 않으면 아무것도 받지 않습니다.
- **전용 동글이 필요합니다.** WinUSB로 전환된 동안에는 Windows 네트워크 어댑터로 쓸 수 없습니다. **일반 Wi-Fi 복귀**를 누르면 동글을 Windows 네트워크 어댑터로 다시 사용할 수 있습니다.
- **속도.** 5 GHz RTL8812BU/8822BU 동글에서는 80 MHz 채널 대역폭으로 튜닝하고 2×2 MIMO HT/VHT와 하드웨어 Immediate Block Ack(12비트 재정렬 버퍼 포함 A-MPDU + A-MSDU 수신)을 활성화하며, 대용량 5 GHz 송신에는 HT40 SGI MCS7(하드웨어 레이트 폴백 포함)을 사용합니다. 2.4 GHz RTL8188CU 동글은 20 MHz 12 Mbps OFDM으로 동작하며, PC → iPhone 방향의 송신 A-MPDU 집계는 아직 구현 전입니다.
- **검증 범위.** 62개 ID 중 실기로 확인한 것은 2개입니다. 나머지는 동작할 것으로 예상하지만 아직 확인하지 못했습니다.
- **URL·텍스트는 수신만 됩니다.** 파일은 양방향이고, 링크와 텍스트는 iPhone → PC 방향만 지원합니다.
- **송신 제한.** 한 번에 파일 256개, 폴더 4단계까지 보낼 수 있고, 파일 하나는 8 GiB 미만이어야 합니다(ODC cpio 형식의 한계).
- **아직 젊은 암호 백엔드.** C 의존성을 없애려고 `rustls-rustcrypto`를 쓰는데, 업스트림 기준으로 아직 알파 단계입니다.
- **서명되지 않은 실행 파일.** 릴리스 바이너리에는 아직 코드 서명이 없습니다.

### FAQ

**PC 인터넷이 끊기지 않나요?**
끊기지 않습니다. WinDrop은 <b>Wi-Fi 동글 설정…</b>에서 고른 동글만 건드립니다. 내장 Wi-Fi나 유선 랜은 그대로 동작합니다.

**iPhone에 뭔가 설치해야 하나요?**
아니요. iOS 기본 공유 시트의 AirDrop을 그대로 씁니다.

**별도 드라이버 도구, 테스트 서명 모드, 별도 인증서가 필요한가요?**
필요 없습니다. Windows에 기본 포함된 Microsoft 서명 WinUSB 드라이버를 연결할 뿐입니다.

**동글을 다시 일반 Wi-Fi로 쓸 수 있나요?**
네. 같은 설정 카드에서 **일반 Wi-Fi 복귀**를 누르면 됩니다.

**iPad나 Mac에서도 되나요?**
같은 AirDrop 프로토콜을 쓰지만, UI와 테스트는 iPhone을 기준으로 만들었습니다. 사용 후기를 알려 주시면 반영하겠습니다.

**제 동글이 목록에 없어요.**
칩셋이 RTL8812BU / RTL8822BU나 RTL8188CU라면 VID:PID 한 줄만 추가하는 PR로 해결됩니다. [CONTRIBUTING.md](../../.github/CONTRIBUTING.md)를 참고해 주세요. 다른 칩셋이라면 [동글 지원 요청](../../../../issues/new/choose)을 남겨 주세요.

### 로드맵

- **더 빠른 PC → iPhone 송신:** 5 GHz 송신 측 A-MPDU 집계 및 VHT 80 MHz TX 레이트 지원.
- **더 많은 칩셋:** `RTL8811CU / RTL8821CU` 계열(`0BDA:B82B`)과 `MT7921AU`를 지원하는 드라이버를 같은 `RadioPhy` 트레이트로 구현할 예정입니다.
- **실기 검증 확대:** 자동 인식 동글 ID를 커뮤니티 제보와 함께 하나씩 확인.

---

## 데모 영상 (선택)

움직이는 장면이 보고 싶다면 [트레일러 모음](../trailers_open/index.html)이나 [수신·전송 실제 흐름 영상](../trailers_open/02_live_receive_send_flow.mp4)을 열어 보세요. 위 내용은 영상 없이도 모두 확인할 수 있습니다.

---

## 크레딧, 기여, 라이선스

**이 프로젝트가 기대고 있는 작업들**

- [seemoo-lab/owl](https://github.com/seemoo-lab/owl), [seemoo-lab/opendrop](https://github.com/seemoo-lab/opendrop) — WinDrop을 가능하게 한 공개 AWDL·AirDrop 연구입니다. iOS 17–26의 `TransferID` / `dvzip` 변경에 대한 커뮤니티 분석도 참고했습니다.
- Linux 메인라인 [`rtw88`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/net/wireless/realtek/rtw88), [`rtl8192cu`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/net/wireless/realtek/rtlwifi/rtl8192cu) — 레지스터 초기화 시퀀스, 펌웨어 로딩 로직, USB ID 테이블의 출처입니다. 펌웨어 파일은 [`linux-firmware`](https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git)의 것을 [`LICENCE.rtlwifi_firmware.txt`](../../assets/firmware/LICENCE.rtlwifi_firmware.txt), [`LICENCE.mediatek`](../../assets/firmware/LICENCE.mediatek), [`LICENCE.ralink_a_mediatek_company_firmware`](../../assets/firmware/LICENCE.ralink_a_mediatek_company_firmware) 조건에 따라 수정 없이 재배포합니다.
- [`nusb`](https://github.com/kevinmehall/nusb), [`smoltcp`](https://github.com/smoltcp-rs/smoltcp), [`rustls`](https://github.com/rustls/rustls) — 순수 Rust USB, TCP/IP, TLS의 토대입니다.

**기여.** 새 동글 ID, 칩셋 드라이버, 프로토콜 수정, 번역 모두 환영합니다. [CONTRIBUTING.md](../../.github/CONTRIBUTING.md)부터 읽어 주세요. 취약점은 [SECURITY.md](../../.github/SECURITY.md)의 절차로 제보해 주시고, 변경 내역은 [CHANGELOG.md](../CHANGELOG.md)에서 볼 수 있습니다.

**라이선스.** [GPL-2.0-only](../../LICENSE) — Linux 커널에서 파생된 드라이버 로직을 포함하고 있습니다.
