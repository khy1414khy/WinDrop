<div align="center">

<img src="../assets/hero.svg" alt="WinDrop" width="640" />

**iPhone の AirDrop 共有シートに、あなたの Windows PC が現れます。**

Windows 向けネイティブ AirDrop。対応する USB Wi-Fi ドングルで 5&nbsp;GHz AWDL 経由で iPhone から受信し、ドラッグ＆ドロップで送り返せます。iPhone 側のインストールは不要です。

[![Rust](https://img.shields.io/badge/Rust-Edition%202024-CE422B?logo=rust&logoColor=white)](../../Cargo.toml)
[![Windows](https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-0078D4)](#クイックスタート3-ステップ)
[![AirDrop](https://img.shields.io/badge/AirDrop-iOS%2017%E2%80%9326-0A84FF)](#主な機能)
[![Tests](https://img.shields.io/badge/Tests-254%20passing-2EA043)](#ワークスペースクレート)
[![Native UI](https://img.shields.io/badge/Native%20UI-EN%20%C2%B7%20KO%20%C2%B7%20JA%20%C2%B7%20ZH--CN-8B5CF6)](#主な機能)
[![License](https://img.shields.io/badge/License-GPL--2.0--or--later-blue)](../../LICENSE)

[English](../../README.md) · [한국어](./README.ko.md) · **日本語** · [简体中文](./README.zh-CN.md)

**[⬇ セットアップ (.exe) をダウンロード](../../../../releases)** · [ポータブル (.zip)](../../../../releases) · [Web サイト](../index.html) · [クイックスタート](#クイックスタート3-ステップ)

<img src="../assets/showcase-ja.png" alt="WinDrop Dynamic Island-style UI（日本語）" width="100%" />

<sub>WinDrop ダイナミックアイランド風 UI — 受信・送信・ワンクリックドングル設定</sub>

### 実際のワークフロー

<table>
<tr>
<td width="50%" valign="top" align="center">
<img src="../assets/capture-iphone-to-pc.png" alt="iPhone から PC へ：AirDrop シートと Windows の受信画面" width="100%" /><br />
<b>iPhone → PC</b> · <sub>主要</sub><br />
<sub>iPhone で共有 → AirDrop → <b>WinDrop PC</b> を選ぶと、Windows 側の WinDrop Dynamic Island に受信状況が表示されます。</sub>
</td>
<td width="50%" valign="top" align="center">
<img src="../assets/capture-pc-to-iphone.png" alt="PC から iPhone へ：Windows の送信画面と iPhone の承諾通知" width="100%" /><br />
<b>PC → iPhone</b> · <sub>ドラッグ＆ドロップ</sub><br />
<sub>Island にファイルをドロップして iPhone を選びます。事前に iPhone を<b>すべての人（10分間のみ）</b>に設定してください。iOS にはプレビュー用サムネールのない、テキストのみの承諾通知が表示されます。</sub>
</td>
</tr>
</table>

<table>
<tr>
<td width="33%" align="center"><img src="../assets/state_ask.png" alt="受信リクエスト" width="100%" /><br /><sub>受信リクエスト</sub></td>
<td width="33%" align="center"><img src="../assets/state_uploading.png" alt="受信中" width="100%" /><br /><sub>受信中</sub></td>
<td width="33%" align="center"><img src="../assets/state_dongle.png" alt="ドングル設定" width="100%" /><br /><sub>ドングル設定</sub></td>
</tr>
</table>

</div>

> **ハードウェアが必要です。最初にお読みください。**
> WinDrop の実行中は、専用の [Realtek USB Wi-Fi ドングル](#対応-usb-wi-fi-ドングル)を PC に挿しておく必要があります。WinDrop 用に切り替えたドングルは AirDrop 専用になり（インターネット用のアダプターとしては使えません）、**通常 Wi-Fi に戻す**をクリックすれば、ワンクリックで互換性のある Windows Wi-Fi ドライバに切り替わります。PC 本体の有線 LAN / Wi-Fi 接続には一切手を加えません。

<sub>AirDrop、iPhone、iPad、Mac、iOS、Dynamic Island は Apple Inc. の商標です。WinDrop は独立したオープンソースプロジェクトであり、Apple とは関係がなく、Apple の承認・後援を受けたものでもありません。</sub>

---

## なぜ WinDrop？

iPhone と PC の間でファイルをやり取りするツールはほかにもあります。WinDrop は、AirDrop そのものを Windows そのものの上で使うツールです。

| | **WinDrop** | LocalSend | KDE Connect | PairDrop | `owl` + `opendrop` |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **iOS 標準の共有シート**（iPhone 側アプリ不要） | ✅ | ❌ アプリが必要 | ❌ アプリが必要 | ❌ iPhone でブラウザを開く必要あり | ✅ |
| **5 GHz AWDL で直接通信**（共有 Wi-Fi ルーター不要） | ✅ | ❌ 同一 LAN | ❌ 同一 LAN | ❌ 同じ Wi-Fi / ルーターが必要 | ✅ |
| **Windows ネイティブのユーザー空間**（VM / WSL 不要） | ✅ | ✅ | ✅ | ✅ ブラウザ上で動作 | ❌ Linux / macOS |
| **ワンクリック内蔵ドライバー設定 & 復元** | ✅ | 該当なし（無線ドライバ不使用） | 該当なし | 該当なし — ドングル不要 | ❌ モニターモードを手動設定 |
| **双方向のファイル + URL / テキスト** | ✅ ファイルは双方向 · URL / テキストは iPhone → PC | ✅ | ✅ | ✅ | ✅ ファイル · URL は送信のみ |
| **単一ネイティブバイナリ（追加ランタイム不要）** | ✅ | ネイティブアプリ | ネイティブアプリ | Web アプリ | Python + C ビルド |

トレードオフはハードウェアです。ほかの Windows 向けツールはドングルなしで動きますが、WinDrop には必要です。iPhone にアプリを入れて同じ LAN につなぐのでかまわないなら、LocalSend はよくできていて、より手軽です。WinDrop は、共有シート → AirDrop という経路をそのまま使いたいときのためのツールです。

---

## 主な機能

**AirDrop を使いたいだけの方へ**

- **iPhone の共有シートに表示されます。** 共有 → AirDrop → あなたの PC を選び、PC 画面の上部ポップアップで **受け入れる** / **辞退** を押すだけです。ファイルは `Downloads\AirDrop` に保存されます。
- **クリックやドラッグ＆ドロップで送り返せます。** 上部バーを直接クリックするか、ファイルやフォルダをまるごとドロップ（またはトレイ → **iPhone にファイルを送信…**）して、送信先の iPhone を選ぶだけです。1 回のドロップで最大 256 ファイル、フォルダは 4 階層まで送れます。
- **リンクとテキストにも対応。** iPhone から AirDrop した URL やテキストは、クリップボードにコピーされます。URL には **開く** ボタンが明示的に表示され、WinDrop が勝手にブラウザを開くことはありません。開けるのは `http://` / `https://` のリンクだけです。
- **ワンクリックの内蔵 WinUSB ドライバー設定と復元。** **WinDrop 用に設定** を押すと、Microsoft 署名済みで Windows 標準の `%SystemRoot%\INF\winusb.inf` をサイレントに適用します。外部ドライバーツールも、自己署名証明書も、テスト署名モードも不要です。**通常 Wi-Fi に戻す** を押せば、互換性のある Windows Wi-Fi ドライバに切り替わります。
- **普段は邪魔になりません。** トレイに常駐し、画面上部に Dynamic Island 風のフローティングバーを表示します。進捗リング、クリックでキャンセル、PC 表示名の変更（トレイ → **デバイス名を変更…**）、Windows 起動時の自動実行、通知音、シングルインスタンスロックに対応しています。
- **あなたの言語で。** 英語・韓国語・日本語・簡体字中国語のネイティブ UI を備えています。Windows の表示言語（`GetUserDefaultUILanguage`）から自動で選ばれ、`--lang en|ko|ja|zh` で指定することもできます。

**Rust / システム開発者の方へ**

- **WinUSB 上で動くユーザー空間 802.11 ドライバ。** [`nusb`](https://github.com/kevinmehall/nusb) で、RTL8812BU/8822BU と RTL8188CU のファームウェアダウンロード、MAC / BB / RF レジスタの初期化、モニターモード受信、生フレームの注入までを行います。カーネルドライバも、NDIS も、Wintun もありません。チップは `RadioPhy` トレイト 1 つの後ろに差し込みます。
- **AWDL をゼロから実装。** PSF / MIF アクションフレームと TLV、TSF クロック同期、Availability Window による送信ゲーティング、ソーシャルチャネルのホッピング（Ch 149 → 6 → 44）、802.11 データ ↔ イーサネットのカプセル化を備えています。
- **ネットワークスタックはアプリの中にあります。** `smoltcp` の IPv6 リンクローカル、`_airdrop._tcp.local` 用の mDNS レスポンダーとブラウザー、ポート `8770` の `rustls` HTTPS を使います。暗号プロバイダーは `ring` / `aws-lc` ではなく、Pure Rust の `rustls-rustcrypto` です。
- **現行の AirDrop プロトコル。** `/Discover`、iOS 17–26 の `TransferID` + `TransferType` を含む `/Ask`、そして `application/x-dvzip`（zlib 圧縮の ODC cpio）をストリーミングする `/Upload` に対応しています。送信データは一時スプールを経由するため、まるごとメモリに載ることはありません。
- **WinRT による BLE ウェイクアップ。** Apple Continuity の AirDrop ビーコン（`0x004C`、タイプ `0x05`）を監視し、同じ形式のアドバタイズを送出して近くの iPhone を起こします。
- **無線機なしでテストできます。** `--phy sim` と `--phy pcap:PATH` のリプレイで、スタックをエンドツーエンドで動かせます。自動テスト 254 件がパスし、`cargo clippy --workspace --all-targets -- -D warnings` は警告ゼロで、ビルドのどこでも C / C++ はコンパイルされません。

---

## 仕組み（アーキテクチャ）

```mermaid
flowchart LR
    APPLE["iPhone / iPad / Mac<br/>標準の AirDrop"]

    subgraph HW["ハードウェア"]
        DONGLE["USB Wi-Fi ドングル<br/>AWDL · Ch 149 / 44 / 6"]
        BLE["WinRT BLE<br/>0x004C ウェイクアップ"]
    end

    subgraph RUST["WinDrop — Pure Rust の Windows ユーザー空間"]
        PHY["rtl8812bu-winusb<br/>rtl8188cu-winusb"]
        AWDL["awdl-core<br/>TSF 同期 · AW ゲーティング"]
        STACK["airdrop-stack<br/>smoltcp IPv6 · mDNS · rustls 8770 · dvzip/cpio"]
        UI["windrop-ui<br/>Dynamic Island"]
    end

    APPLE <-->|"802.11 AWDL"| DONGLE
    APPLE <-->|"BLE アドバタイズ"| BLE
    DONGLE <-->|"WinUSB (nusb)"| PHY
    PHY --> AWDL --> STACK --> UI
    BLE <-->|"win-ui"| UI
```

1. **ウェイク。** iPhone が共有シートを開くと、BLE ビーコンを発信します。WinDrop はそれを検出して AWDL セッションを開始します（PC が送信側のときは、同じビーコンを自分でアドバタイズします）。
2. **同期。** `awdl-core` がドングル経由で iPhone と PSF / MIF アクションフレームを交換し、相手の Availability Window クロックに同期します。
3. **発見。** そのリンク上で `airdrop-stack` が IPv6 リンクローカルと mDNS を動かし、互いの `_airdrop._tcp.local` サービスを見つけます。
4. **転送。** ポート `8770` の HTTPS で、`/Discover` → `/Ask`（ここで **受け入れる** をクリック）→ `/Upload` の順に進みます。受信データはステージング用ディレクトリに展開され、成功したときだけ保存先へ移動されます。

Windows からネットワークアダプターとして見えることはありません。ドングルは、1 つのプロセスが占有する生の無線機として動作します。

---

## 対応 USB Wi-Fi ドングル

WinDrop は、実機検証済みのデュアルバンド 5 系統（MT7921AU、RTL8832BU/8852BU、RTL8812AU、MT7612U/MT7662U、RTL8811CU/RTL8821CU）、コード移植のデュアルバンド RTL8812BU/8822BU 系統、2.4 GHz 専用の RTL8188CU 系統に対応しています。

**実用的な転送速度（3〜4+ MB/s）を得るには 5 GHz 対応の USB Wi-Fi アダプターが必要です。** 2.4 GHz 専用ドングルは低速のため動作確認向けです。

| チップセット | `--phy` | バンド | 状態 | 備考 |
| :--- | :--- | :--- | :--- | :--- |
| **MediaTek MT7921AU** | `mt7921au` | 5 GHz + 2.4 GHz | ✅ 5 GHz 実機検証済み | 高速 Block Ack（ベータ）を選択可能 |
| **Realtek RTL8832BU / RTL8852BU** | `rtl8832bu` | 5 GHz + 2.4 GHz | ✅ 5 GHz 実機検証済み | 高速 Block Ack（ベータ）を選択可能 |
| **Realtek RTL8812AU** | `rtl8812au` | 5 GHz + 2.4 GHz | ✅ 5 GHz 実機検証済み | RTL8821AU / RTL8811AU も駆動（下記参照） |
| **MediaTek MT7612U / MT7662U** | `mt7612u` | 5 GHz + 2.4 GHz | ✅ 5 GHz 実機検証済み | ファームウェアは実行時にディスクから読み込み可能 |
| **Realtek RTL8811CU / RTL8821CU** | `rtl8821cu` | 5 GHz + 2.4 GHz | ✅ 5 GHz 実機検証済み | 1×1 デュアルバンド |
| **Realtek RTL8812BU / RTL8822BU** | `rtl8812bu` | 5 GHz + 2.4 GHz | 🧪 5 GHz コード移植 | `rtw8822bu.c` より **35** ID。`0BDA:B812`（NEXI NX-AC1300）で Ch 36 / 44 / 6 の受信を確認 |
| **Realtek RTL8188CU / CUS / RU** | `rtl8188cu` | 2.4 GHz 専用（Ch 6） | ⚠️ 2.4 GHz 動作確認のみ | `rtl8192cu` より **27** ID。`0BDA:8176` で検証 |

> **`--phy rtl8821au`** は `rtl8812au-winusb` ドライバ系統を使用します。RTL8821AU は RTL8812AU の 1×1 の兄弟チップです。

展開可能な ID 一覧がある 2 系統の市販例です。

| チップセット | ID 数 | ✅ 実機検証済み | 🔎 Linux ID テーブルで自動認識 |
| :--- | :---: | :--- | :--- |
| **Realtek RTL8812BU / RTL8822BU** | **35** · `rtw8822bu.c` より | `0BDA:B812` — NEXI NX-AC1300。 | ほか 34 個：TP-Link Archer T3U / T4U v3、ASUS USB-AC55 B1 / AC58、D-Link DWA-181 / 182、Netgear A6150、Edimax EW-7822ULC など |
| **Realtek RTL8188CU / CUS / RU** | **27** · `rtl8192cu` より | `0BDA:8176` — 汎用の RTL8188CUS 802.11n ドングル。 | ほか 26 個：Edimax EW-7811Un、Netgear WNA1000M、D-Link DWA-121、Belkin F7D1102 など |

> **箱ではなく ID を確認してください。** メーカーは、チップの異なるハードウェアリビジョンに同じ型番を使い回すことがあります。お使いのドングルの VID:PID は *デバイス マネージャー → プロパティ → 詳細 → ハードウェア ID* で確認できます。自動認識のドングルが動いた（または動かなかった）場合は、ぜひ[お知らせください](../../../../issues/new/choose)。

<details>
<summary><b>RTL8812BU / RTL8822BU — 全 35 ID（5 GHz + 2.4 GHz）</b></summary>

| ブランド | モデル · `VID:PID` |
| :--- | :--- |
| Realtek リファレンス | ✅ **`0BDA:B812`**（NEXI NX-AC1300 として検証。この ID をそのまま使うリブランド品も同様に認識されます） · `0BDA:B82C`（RTL8822BU） · `0BDA:B81A` · `0BDA:2102` |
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

正式な一覧：[`crates/rtl8812bu-winusb/src/usb.rs`](../../crates/rtl8812bu-winusb/src/usb.rs)（`RTL8822BU_USB_IDS`）。

</details>

<details>
<summary><b>RTL8188CU / CUS / RU — 全 27 ID（2.4 GHz）</b></summary>

| ブランド | モデル · `VID:PID` |
| :--- | :--- |
| Realtek リファレンス | ✅ **`0BDA:8176`**（検証済み） · `0BDA:8170` · `0BDA:8177` · `0BDA:817A` · `0BDA:817B` · `0BDA:817D` · `0BDA:817E` · `0BDA:817F` · `0BDA:818A` · `0BDA:8191` |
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

正式な一覧：[`crates/rtl8188cu-winusb/src/usb.rs`](../../crates/rtl8188cu-winusb/src/usb.rs)（`RTL8188CU_USB_IDS`）。

</details>

---

## クイックスタート（3 ステップ）

**必要なもの：** Windows 10（2004 / ビルド 19041 以降）または Windows 11（x64） · 対応ドングル 1 本 · 自動ウェイクアップ用の Bluetooth LE（内蔵または USB）— `--no-ble` を使う場合は省略可。

### 1. WinDrop を入手する

**方法 A — ビルド済みリリース（[Releases](../../../../releases)）。** タグ付きバージョンごとに、**インストーラー**（`WinDrop-<タグ>-windows-x64-setup.exe`、推奨）と**ポータブル** zip（`WinDrop-<タグ>-windows-x64-portable.zip`）、および `SHA256SUMS.txt` が公開されます。インストーラーは既定でユーザー単位のインストールとなり、管理者権限は不要です。ポータブル版は展開して `windrop-ui.exe` を実行してください。
> **SmartScreen について:** このオープンソースのリリースはコード署名されていないため、初回起動時に Windows SmartScreen の警告が表示されることがあります（**詳細情報 → 実行**）。ダウンロードしたファイルは `SHA256SUMS.txt` と GitHub のビルド来歴証明（build provenance attestation）で検証できます。

**方法 B — ソースからビルド**（Rust 1.89+ 安定版ツールチェーンだけで足ります。別途インストールする C / C++ ライブラリはありません）：

```powershell
git clone https://github.com/khy1414khy/WinDrop.git WinDrop
cd WinDrop
cargo build --release -p windrop --bins

.\target\release\windrop-ui.exe
```

### 2. ドングルを設定する（初回のみ、ワンクリック）

1. ドングルを PC に挿します。
2. WinDrop のトレイアイコンを右クリック → **Wi-Fi ドングル設定…**
3. **WinDrop 用に設定** をクリックし、Windows の管理者権限の確認を承認します。

一部の「ドライバー内蔵（Free Driver）」ドングルは最初に仮想 CD ドライブとして認識され、カードに **ドライバー CD モード** と表示されます。その場合は先に **Wi-Fi に切替** を押してから **WinDrop 用に設定** を押してください。各行には実際の USB 接続速度（`USB 2.0` / `USB 3.0`）も表示されます。最速で転送するには USB 3.0 ポートを使ってください。

無線が起動すると、カードに `接続済み · Ch 149`（または `Ch 44` / `Ch 6`）と表示されます。ドングルを Windows に返すときは、同じカードで **通常 Wi-Fi に戻す** をクリックします。

### 3. AirDrop する

| | 方法 |
| :--- | :--- |
| **受信**（iPhone → PC） | iPhone で、共有 → AirDrop → あなたの PC を選びます。PC の上部ポップアップで **受け入れる** を押します。ファイルは `Downloads\AirDrop` に保存されます。 |
| **送信**（PC → iPhone） | Windows PC は iCloud の連絡先に登録されていないため、iPhone を検出して PC から送信するには、先に iPhone の AirDrop の受信設定を **すべての人（10分間のみ）**（コントロールセンターまたは設定 → 一般 → AirDrop）にしてください。そのうえで、上部バーをクリックするかファイル・フォルダをドラッグ（またはトレイ → **iPhone にファイルを送信…**）し、iPhone を選んで、iPhone 側で「受け入れる」をタップします。送信元が連絡先にないため、iOS にはプレビュー用サムネールのない、テキストのみの承諾通知が表示されます。 |
| **URL / テキスト**（iPhone → PC） | リンクやテキストを AirDrop で共有し、**受け入れる** をクリックします。内容はクリップボードにコピーされ、リンクには **開く** ボタンも表示されます。 |

### CLI リファレンス

`windrop-ui.exe` — トレイ GUI：

| フラグ | 意味 |
| :--- | :--- |
| `--lang <LANG>` | Windows の設定に従わず、UI 言語を指定（`en`, `ko`, `ja`, `zh`） |
| `--phy <BACKEND>` | 無線バックエンド（既定 `auto`）：`rtl8832bu`, `mt7921au`, `rtl8812au`, `mt7612u`, `rtl8821cu`, `rtl8812bu`, `rtl8821au`, `rtl8188cu`, `sim` |
| `--no-ble` | BLE 監視を行わず、AWDL を起動したままにする |
| `--name <NAME>`<br>`--save-dir <PATH>` | AirDrop の表示名・受信ファイルの保存先 |
| `--render-showcase [DIR]` | README のショーケース PNG を再レンダリング（`--lang all`, `en`, `ko`, `ja`, `zh`） |

`windrop.exe` — デバッグ・テスト用のヘッドレス CLI：

```powershell
# 利用可能な最良のドングルで受信（受け入れる前に Windows のトースト通知で確認します）
.\target\release\windrop.exe --phy auto

# 最初に見つかった AirDrop 相手にファイルを 1 件送信
.\target\release\windrop.exe --phy auto --send .\photo.jpg
```

| フラグ | 意味 |
| :--- | :--- |
| `--phy <BACKEND>` | 無線バックエンド（既定 `auto`）：チップセットドライバー、`sim`、`pcap:PATH`（`sim`・`pcap:PATH` はハードウェア不要） |
| `--send <FILE>` | 最初に見つかった AirDrop 相手に `FILE` を送信（ワンショット） |
| `--no-ble` | BLE 監視を行わず、AWDL を起動したままにする |
| `--no-toast` | ⚠️ **受信リクエストをすべて自動で受け入れます。** ヘッドレステスト専用です。日常利用では絶対に使わないでください。 |
| `--name`, `--save-dir`,<br>`--fw`, `--init-table` | 表示名、保存先、ファームウェアと初期化テーブルの上書き |

---

## ワークスペースクレート

7 つのクレートからなる 1 つの `cargo` ワークスペースで、Rust Edition 2024 を使用しています。

| クレート | 役割 |
| :--- | :--- |
| [`crates/radio-phy`](../../crates/radio-phy) | ハードウェア非依存の `RadioPhy` トレイト：`tx`、`rx`、`set_channel_width`、`RadioCapabilities` |
| [`crates/rtl8812bu-winusb`](../../crates/rtl8812bu-winusb) | Realtek RTL8812BU / RTL8822BU 用 WinUSB ドライバ — 5 GHz + 2.4 GHz、USB ID 35 個 |
| [`crates/rtl8188cu-winusb`](../../crates/rtl8188cu-winusb) | Realtek RTL8188CU / CUS / RU 用 WinUSB ドライバ — 2.4 GHz、USB ID 27 個 |
| [`crates/awdl-core`](../../crates/awdl-core) | AWDL ワイヤーコーデック（PSF / MIF TLV、データカプセル化）、TSF 同期、AW スケジューラー、`SimPhy` と pcap リプレイ |
| [`crates/airdrop-stack`](../../crates/airdrop-stack) | `smoltcp` IPv6、mDNS レスポンダー / ブラウザー、`rustls` HTTPS `8770`、AirDrop サーバーとクライアント（`dvzip` / ODC cpio） |
| [`crates/win-ui`](../../crates/win-ui) | WinRT BLE ウォッチャーとウェイクアップ広告、トースト通知、保存先ディレクトリ、自動起動、通知音、高精度タイマー |
| [`crates/app`](../../crates/app) | 全体をつなぐパイプラインと 2 つのバイナリ：`windrop`（CLI）と `windrop-ui`（Dynamic Island GUI + WinUSB 切り替え） |

```powershell
cargo test --workspace                                   # テスト 254 件
cargo clippy --workspace --all-targets -- -D warnings    # 警告ゼロ
```

---

## セキュリティとプライバシー

AirDrop のリクエストは、近くにある信頼できないデバイスから届きます。そのため WinDrop は、すべての入力を敵対的なものとして扱います。脅威モデルの全体は [SECURITY.md](../../.github/SECURITY.md) にあります。

- **クリックしない限り、何も保存されません。** 受信した `/Ask` には、必ず明示的な **受け入れる** が必要です。一定時間で自動的にタイムアウトし、送信側が切断した場合はキャンセルされます。（CLI のテスト用フラグ `--no-toast` はこの保護を無効にします。日常利用では使わないでください。）
- **リンクを自動で開くことはありません。** 受信した URL は、クリップボードにコピーされるだけです。**開く** ボタンが表示されるのは形式の正しい `http://` / `https://` の URL だけで、`file://`、カスタムスキーム、制御文字を含むものは拒否されます。
- **アーカイブは保存フォルダの外に出られません。** 展開は一時ディレクトリで行い、データが途中で切れたりサイズ上限を超えたりした場合はロールバックします。`..` と絶対パスは拒否し、シンボリックリンクとリパースポイントはスキップします。
- **ファイル名は Windows で安全な形に整えます。** macOS / iOS の NFD ファイル名は NFC に正規化し、禁止文字と予約デバイス名（`CON`、`NUL` など）は無害化します。
- **昇格ヘルパーは最小限です。** 管理者権限で動くコードは、ドライバの切り替えだけです。結果は **終了コードのみ** で返し、**一時ファイルは一切書かず**、`System32\pnputil.exe` を絶対パスと引数配列で呼び出します。シェルも、`cmd.exe /c` も、`PATH` の探索も使いません。
- **ヘッダーを引き延ばす接続は切断します。** HTTP サーバーはヘッダータイムアウトを設け、slowloris 型の引き延ばしを防ぎます。
- **データが無線リンクの外に出ることはありません。** アカウントも、クラウド中継も、テレメトリもありません。転送は、2 台のデバイス間の AWDL リンク上のリンクローカル IPv6 だけで行われます。

脆弱性を見つけた場合は、非公開でご報告ください。手順は [SECURITY.md](../../.github/SECURITY.md) にあります。

---

## 正直な制限事項、FAQ、ロードマップ

### 現在の制限事項

- **「すべての人」モードのみ。** 「連絡先のみ」には Apple が署名した ID が必要で、サードパーティ製アプリは取得できません。PC から受け取るには、iPhone を「すべての人（10分間のみ）」に設定する必要があります。WinDrop の実行中は、近くのデバイスからあなたの PC が見え、リクエストを送ることができますが、どのリクエストもあなたが受け入れない限り受信されません。
- **専用のドングル。** WinUSB にバインドされている間、ドングルは Windows のネットワークアダプターではなくなります。**通常 Wi-Fi に戻す** のワンクリックで元に戻せます。
- **速度。** 5 GHz の RTL8812BU/8822BU ドングルでは 80 MHz チャネル幅でチューニングし、2×2 MIMO の HT / VHT とハードウェア Immediate Block Ack（12 ビット並べ替えバッファ付きの A-MPDU + A-MSDU 受信）を有効化します。大容量の 5 GHz 送信には HT40 SGI MCS7（ハードウェアレートフォールバック付き）を使います。2.4 GHz の RTL8188CU ドングルは 20 MHz 12 Mbps OFDM のままで、PC → iPhone 方向の送信 A-MPDU 集約はまだ未実装です。
- **検証範囲。** 62 個のドングル ID のうち、実機検証済みは 2 個です。残りは動作するはずですが、未確認です。
- **URL とテキストは受信のみ。** ファイルは双方向、リンクとテキストは iPhone → PC の方向だけです。
- **送信の上限。** 1 回のドロップで 256 ファイル、フォルダ 4 階層までです。1 ファイルは 8 GiB 未満である必要があります（ODC cpio 形式の制限）。
- **まだ若い暗号バックエンド。** C に依存しないために `rustls-rustcrypto` を使っていますが、アップストリームではまだアルファ段階です。
- **未署名のバイナリ。** リリースの実行ファイルには、まだコード署名がありません。

### FAQ

**PC のインターネット接続に影響しますか？**
いいえ。WinDrop が触れるのは、**Wi-Fi ドングル設定…** で選んだドングルだけです。内蔵 Wi-Fi や有線 LAN はそのまま使えます。

**iPhone に何かインストールする必要はありますか？**
いいえ。iOS 標準の共有シート → AirDrop をそのまま使います。

**外部ドライバーツールやテスト署名モード、独自の証明書は必要ですか？**
不要です。WinDrop は、Windows に同梱されている Microsoft 署名済みの WinUSB ドライバをバインドするだけです。

**ドングルを通常の Wi-Fi 用に戻せますか？**
はい。同じ設定カードの **通常 Wi-Fi に戻す** を押してください。

**iPad や Mac でも使えますか？**
同じ AirDrop プロトコルを話しますが、UI とテストは iPhone を中心に作られています。動作報告を歓迎します。

**手持ちのドングルが一覧にありません。**
チップセットが RTL8812BU / RTL8822BU または RTL8188CU なら、VID:PID を 1 行追加する PR で対応できます。[CONTRIBUTING.md](../../.github/CONTRIBUTING.md) をご覧ください。それ以外のチップセットの場合は、[ドングル対応リクエスト](../../../../issues/new/choose)を作成してください。

### ロードマップ

- **より高速な PC → iPhone 送信：** 5 GHz での送信側 A-MPDU 集約と VHT 80 MHz TX レート対応。
- **対応チップセットの追加：** `RTL8811CU / RTL8821CU` 系列（`0BDA:B82B`）と `MT7921AU` のドライバを、同じ `RadioPhy` トレイトで実装する予定です。
- **実機検証の拡大：** 自動認識されるドングル ID を、コミュニティからの報告とともに検証。

---

## デモ動画（任意）

動きで見たい方は、[トレーラー一覧](../trailers_open/index.html)や[受信と送信の実際の流れ](../trailers_open/02_live_receive_send_flow.mp4)をご覧ください。上記の内容は動画なしでも確認できます。

---

## クレジット、コントリビュート、ライセンス

**このプロジェクトを支える先行成果**

- [seemoo-lab/owl](https://github.com/seemoo-lab/owl) と [seemoo-lab/opendrop](https://github.com/seemoo-lab/opendrop) — WinDrop を可能にしたオープンな AWDL / AirDrop 研究です。iOS 17–26 の `TransferID` / `dvzip` の変更に関するコミュニティの解析成果も参考にしています。
- Linux メインラインの [`rtw88`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/net/wireless/realtek/rtw88) と [`rtl8192cu`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/net/wireless/realtek/rtlwifi/rtl8192cu) — レジスタシーケンス、ファームウェアのロード処理、USB ID テーブルの出典です。ファームウェアのバイナリは、[`linux-firmware`](https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git) のものを [`LICENCE.rtlwifi_firmware.txt`](../../assets/firmware/LICENCE.rtlwifi_firmware.txt)、[`LICENCE.mediatek`](../../assets/firmware/LICENCE.mediatek)、[`LICENCE.ralink_a_mediatek_company_firmware`](../../assets/firmware/LICENCE.ralink_a_mediatek_company_firmware) に従い無改変で再配布しています。
- [`nusb`](https://github.com/kevinmehall/nusb)、[`smoltcp`](https://github.com/smoltcp-rs/smoltcp)、[`rustls`](https://github.com/rustls/rustls) — Pure Rust の USB、TCP/IP、TLS の基盤です。

**コントリビュート。** 新しいドングル ID、チップセットドライバ、プロトコルの修正、翻訳、いずれも歓迎します。まずは [CONTRIBUTING.md](../../.github/CONTRIBUTING.md) をお読みください。脆弱性は [SECURITY.md](../../.github/SECURITY.md) の手順でご報告いただき、変更内容は [CHANGELOG.md](../CHANGELOG.md) をご覧ください。

**ライセンス。** [GPL-2.0-only](../../LICENSE) — WinDrop には、Linux カーネルに由来するドライバロジックが含まれています。
