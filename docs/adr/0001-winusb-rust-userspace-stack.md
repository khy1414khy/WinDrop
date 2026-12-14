# 0001. WinUSB 직접 제어 및 Rust 유저모드 네트워크 스택 채택

WSL2(Ubuntu) USB 패스스루나 Wintun 가상 랜카드 대신, WinUSB로 `RTL8188CU`를 직접 제어하고 Rust 단일 앱 내부의 유저모드 네트워크 스택(`smoltcp` + `rustls`)으로 IPv6/TCP/TLS/AirDrop까지 완결하는 구조를 선택했습니다. 사용자가 WSL 의존성 없는 순수 윈도우 네이티브 구동을 원했고, 별도 가상 랜카드 드라이버 설치 없이 단일 실행 파일로 동작하게 하기 위함입니다.

## 검토한 대안 (Considered Options)
- **WSL2 + `usbipd` + 리눅스 OWL/OpenDrop**: 리눅스 커널 드라이버(`rtl8xxxu`)를 재사용할 수 있어 검증 속도는 빠르지만, WSL2 및 `usbipd` 설치·관리 부담이 생깁니다.
- **WinUSB + Wintun 가상 랜카드 브리지**: 윈도우 기본 IPv6/HTTP 스택을 재사용할 수 있으나, 별도 가상 어댑터 드라이버 배포와 관리자 권한 관리가 필요합니다.

## 파급 효과 (Consequences)
- `RTL8188CU`의 펌웨어 업로드, 레지스터 초기화, 2.4GHz 채널 6 튜닝, 모니터/인젝션 경로를 유저모드 USB 제어로 직접 구현해야 합니다.
- 해당 USB 동글은 WinUSB 바인딩 동안 일반 윈도우 와이파이로 사용할 수 없으며(장치 관리자에서 원복 가능), Rust 툴체인 및 MSVC 빌드 환경이 사전 준비되어야 합니다.
