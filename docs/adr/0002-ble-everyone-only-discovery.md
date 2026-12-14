# 0002. '모든 사람(Everyone)' 수신 전용 BLE Watcher 감지 및 iOS 2.4GHz 채널 6 대응

Apple ID 인증서 검증이 필요한 '연락처만(Contacts Only)' 모드를 제외하고, '모든 사람(Everyone)' 수신 전용으로 범위를 한정했습니다. AirDrop 프로토콜상 BLE 발견 신호(`0x004C` 타입 `0x05`)는 송신자(iPhone)가 공유 시트를 열 때 송출하므로, 데스크탑은 Windows WinRT `BluetoothLEAdvertisementWatcher`로 이를 감지해 AWDL 세션을 깨우는 수신 트리거로만 사용합니다(Publisher 광고는 범위 제외).

## 파급 효과 (Consequences)
- Apple ID 서명 검증, iCloud 연락처 해시 매칭, 및 Windows BLE Publisher 광고를 구현하지 않습니다.
- `RTL8188CU`는 2.4GHz 전용이므로 AWDL Channel Sequence TLV를 2.4GHz 채널 6 중심으로 광고해야 하며, Wave 0 Go/No-Go 스파이크에서 iOS 17+ 실기 호환성을 최우선으로 검증합니다.
