# 0003. RTL8188CU 초기화 테이블 라이선스 전략 및 5GHz Plan B

`RTL8188CU`의 MAC/BB/RF/AGC 초기화 시퀀스를 리눅스 커널(`rtl8xxxu` 등)에서 포팅할 경우 GPL-2.0 파생저작물이 되므로, 본 프로젝트는 (a) GPL-2.0+ 라이선스를 채택하거나 (b) USBPcap으로 Windows 공식 Realtek 드라이버의 초기화 레지스터 쓰기 시퀀스를 캡처해 데이터 테이블로 재생하는 클린룸 방식을 선택합니다.

## 파급 효과 (Consequences)
- Wave 0에서 `iOS 17+` 기기가 2.4GHz 채널 6 전용 AWDL 피어와 파일 전송에 실패할 경우, RTL8188CU 드라이버 구현에 매몰되지 않고 즉시 **5GHz 지원 USB 동글(Plan B)**로 하드웨어를 전환할 수 있도록 `RadioPhy` 트레이트 경계를 유지합니다.
