//! BLE 광고 감지 (Apple AirDrop 발견 신호).

/// Apple Inc. Bluetooth company ID.
pub const APPLE_COMPANY_ID: u16 = 0x004C;
/// Apple 제조사 데이터 내 AirDrop 타입 바이트.
pub const AIRDROP_TYPE: u8 = 0x05;
#[cfg(any(windows, test))]
const AIRDROP_WAKEUP_DATA: [u8; 20] = [
    AIRDROP_TYPE, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// iPhone 이 공유 시트를 열 때 송출하는 AirDrop BLE 신호.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BleWakeupEvent {
    /// 송신자 Bluetooth 주소 (파서 단독 호출 시 0).
    pub bluetooth_address: u64,
    /// 수신 신호 세기 dBm (파서 단독 호출 시 0).
    pub rssi: i16,
    /// AirDrop TLV의 길이 바이트와 값.
    pub payload: Vec<u8>,
}

/// Apple 제조사 데이터(company ID 제외)에서 AirDrop 발견 TLV를 찾는다.
pub fn parse_apple_airdrop_ble(company_id: u16, mut data: &[u8]) -> Option<BleWakeupEvent> {
    if company_id != APPLE_COMPANY_ID {
        return None;
    }
    while let [ty, length, rest @ ..] = data {
        let (value, next) = rest.split_at_checked(usize::from(*length))?;
        if *ty == AIRDROP_TYPE && !value.is_empty() {
            return Some(BleWakeupEvent {
                payload: data[1..2 + value.len()].to_vec(),
                ..Default::default()
            });
        }
        data = next;
    }
    None
}

#[cfg(windows)]
pub use watcher::{BleAirDropAdvertiser, BleDiscoveryWatcher};

#[cfg(windows)]
mod watcher {
    use super::*;
    use crate::{Error, Result};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use windows::Devices::Bluetooth::Advertisement::{
        BluetoothLEAdvertisement, BluetoothLEAdvertisementPublisher,
        BluetoothLEAdvertisementPublisherStatus as PublisherStatus,
        BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
        BluetoothLEAdvertisementWatcherStatus as WatcherStatus,
        BluetoothLEAdvertisementWatcherStoppedEventArgs, BluetoothLEManufacturerData,
        BluetoothLEScanningMode,
    };
    use windows::Foundation::TypedEventHandler;
    use windows::Storage::Streams::{DataReader, DataWriter};
    use windows::core::Ref;

    /// `BluetoothLEAdvertisementWatcher` 래퍼. 감지 시 채널로 [`BleWakeupEvent`] 전달.
    /// 블루투스 어댑터가 없거나 꺼져 있으면 시작 직후 `Stopped`/`Aborted` 상태를 감지해 오류를 반환하고,
    /// 실행 중 꺼지면 송신 채널을 닫아 상위 파이프라인이 자동으로 Wi-Fi 단독(상시 활성) 모드로 전환할 수 있게 한다.
    pub struct BleDiscoveryWatcher {
        watcher: BluetoothLEAdvertisementWatcher,
        rx_token: Option<i64>,
        stop_token: Option<i64>,
        sender: Arc<Mutex<Option<Sender<BleWakeupEvent>>>>,
    }

    impl BleDiscoveryWatcher {
        /// 스캔을 시작하고 이벤트 수신 채널을 반환한다.
        pub fn start() -> Result<(Self, Receiver<BleWakeupEvent>)> {
            let (tx, rx) = channel();
            let watcher = BluetoothLEAdvertisementWatcher::new()?;
            watcher.SetScanningMode(BluetoothLEScanningMode::Active)?;

            let mut scan = Self {
                watcher,
                rx_token: None,
                stop_token: None,
                sender: Arc::new(Mutex::new(Some(tx))),
            };
            let tx_for_rx = scan.sender.clone();
            scan.rx_token = Some(scan.watcher.Received(&TypedEventHandler::new(
                move |_, args: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
                    if let Some(args) = args.as_ref()
                        && let Some(event) = read_wakeup(args)?
                        && let Some(tx) = tx_for_rx.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                    {
                        let _ = tx.send(event);
                    }
                    Ok(())
                },
            ))?);

            let tx_for_stop = scan.sender.clone();
            scan.stop_token = Some(scan.watcher.Stopped(&TypedEventHandler::new(
                move |_, _args: Ref<BluetoothLEAdvertisementWatcherStoppedEventArgs>| {
                    tx_for_stop.lock().unwrap_or_else(|e| e.into_inner()).take();
                    Ok(())
                },
            ))?);

            scan.watcher.Start()?;
            wait_for_started(
                "watcher",
                || scan.watcher.Status(),
                WatcherStatus::Started,
                &[WatcherStatus::Created],
                Duration::from_millis(150),
            )?;
            Ok((scan, rx))
        }

        /// 스캔을 멈추고 이벤트 채널을 닫는다. `Stop()`이 실패해도(어댑터 제거 등) 채널은 먼저 닫아
        /// 수신 측이 끊김을 즉시 감지하도록 한다.
        pub fn stop(&self) -> Result<()> {
            self.sender.lock().unwrap_or_else(|e| e.into_inner()).take();
            self.watcher.Stop()?;
            Ok(())
        }
    }

    fn read_wakeup(
        args: &BluetoothLEAdvertisementReceivedEventArgs,
    ) -> windows::core::Result<Option<BleWakeupEvent>> {
        let records = args.Advertisement()?.GetManufacturerDataByCompanyId(APPLE_COMPANY_ID)?;
        for index in 0..records.Size()? {
            let buf = records.GetAt(index)?.Data()?;
            let mut bytes = vec![0; buf.Length()? as usize];
            DataReader::FromBuffer(&buf)?.ReadBytes(&mut bytes)?;
            if let Some(mut ev) = parse_apple_airdrop_ble(APPLE_COMPANY_ID, &bytes) {
                ev.bluetooth_address = args.BluetoothAddress()?;
                ev.rssi = args.RawSignalStrengthInDBm()?;
                return Ok(Some(ev));
            }
        }
        Ok(None)
    }

    impl Drop for BleDiscoveryWatcher {
        fn drop(&mut self) {
            self.sender.lock().unwrap_or_else(|e| e.into_inner()).take();
            let _ = self.watcher.Stop();
            if let Some(token) = self.rx_token {
                let _ = self.watcher.RemoveReceived(token);
            }
            if let Some(token) = self.stop_token {
                let _ = self.watcher.RemoveStopped(token);
            }
        }
    }

    /// Apple AirDrop BLE 깨우기 신호(`0x004C`, type `0x05`)를 송출해 주변 iPhone의 AWDL을 깨운다.
    pub struct BleAirDropAdvertiser {
        publisher: BluetoothLEAdvertisementPublisher,
    }

    impl BleAirDropAdvertiser {
        pub fn start() -> Result<Self> {
            let writer = DataWriter::new()?;
            writer.WriteBytes(&AIRDROP_WAKEUP_DATA)?;
            let buf = writer.DetachBuffer()?;

            let mfg = BluetoothLEManufacturerData::Create(APPLE_COMPANY_ID, &buf)?;
            let adv = BluetoothLEAdvertisement::new()?;
            adv.ManufacturerData()?.Append(&mfg)?;

            let advertiser = Self {
                publisher: BluetoothLEAdvertisementPublisher::Create(&adv)?,
            };
            advertiser.publisher.Start()?;
            wait_for_started(
                "advertiser",
                || advertiser.publisher.Status(),
                PublisherStatus::Started,
                &[PublisherStatus::Created, PublisherStatus::Waiting],
                Duration::from_millis(100),
            )?;
            Ok(advertiser)
        }

        pub fn stop(&self) -> Result<()> {
            if publisher_alive(self.publisher.Status()?) {
                self.publisher.Stop()?;
            }
            Ok(())
        }

        /// 송출이 계속 유효한지 확인한다. 블루투스 라디오가 꺼지거나 어댑터가 제거되면 publisher는
        /// `Aborted`로 바뀌고 다시 켜져도 스스로 재시작하지 않으므로, `false`이면 새로 만들어야 한다.
        pub fn is_active(&self) -> bool {
            self.publisher.Status().is_ok_and(publisher_alive)
        }
    }

    /// 송출 중이거나 리소스를 기다리는(라디오 복귀 시 자동 재개되는) 상태인지.
    fn publisher_alive(status: PublisherStatus) -> bool {
        matches!(status, PublisherStatus::Created | PublisherStatus::Waiting | PublisherStatus::Started)
    }

    fn wait_for_started<S: PartialEq + std::fmt::Debug>(
        name: &str,
        mut status: impl FnMut() -> windows::core::Result<S>,
        started: S,
        pending: &[S],
        timeout: Duration,
    ) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            let current = status()?;
            if current == started {
                return Ok(());
            }
            if !pending.contains(&current) {
                return Err(Error::Other(format!("BLE {name} failed to start ({current:?})")));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Error::Other(format!("BLE {name} timed out starting ({current:?})")));
            }
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }

    impl Drop for BleAirDropAdvertiser {
        fn drop(&mut self) {
            let _ = self.stop();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn aborted_or_stopped_advertisers_must_be_recreated() {
            for (status, alive) in [
                (PublisherStatus::Created, true),
                (PublisherStatus::Waiting, true),
                (PublisherStatus::Started, true),
                (PublisherStatus::Stopping, false),
                (PublisherStatus::Stopped, false),
                (PublisherStatus::Aborted, false),
            ] {
                assert_eq!(publisher_alive(status), alive, "{status:?}");
            }
        }

        #[test]
        fn advertiser_requires_started_status() {
            for (status, success) in [
                (PublisherStatus::Created, false),
                (PublisherStatus::Waiting, false),
                (PublisherStatus::Started, true),
                (PublisherStatus::Stopping, false),
                (PublisherStatus::Stopped, false),
                (PublisherStatus::Aborted, false),
            ] {
                let result = wait_for_started(
                    "advertiser",
                    || Ok(status),
                    PublisherStatus::Started,
                    &[PublisherStatus::Created, PublisherStatus::Waiting],
                    Duration::ZERO,
                );
                assert_eq!(result.is_ok(), success, "{status:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_advertised_airdrop_tlv() {
        let ev = parse_apple_airdrop_ble(0x004C, &AIRDROP_WAKEUP_DATA).unwrap();
        assert_eq!(ev.payload, AIRDROP_WAKEUP_DATA[1..]);
        assert_eq!(ev.payload.len(), 19);
    }

    #[test]
    fn rejects_other_company_type_or_empty() {
        assert!(parse_apple_airdrop_ble(0x0006, &AIRDROP_WAKEUP_DATA).is_none());
        assert!(parse_apple_airdrop_ble(0x004C, &[0x10, 0x01, 0x05]).is_none());
        assert!(parse_apple_airdrop_ble(0x004C, &[]).is_none());
    }

    #[test]
    fn rejects_incomplete_or_empty_airdrop_tlvs() {
        for end in 0..AIRDROP_WAKEUP_DATA.len() {
            assert!(parse_apple_airdrop_ble(APPLE_COMPANY_ID, &AIRDROP_WAKEUP_DATA[..end]).is_none());
        }
        assert!(parse_apple_airdrop_ble(APPLE_COMPANY_ID, &[AIRDROP_TYPE, 0]).is_none());
    }

    #[test]
    fn accepts_a_complete_variable_length_value() {
        let ev = parse_apple_airdrop_ble(APPLE_COMPANY_ID, &[AIRDROP_TYPE, 2, 0xAA, 0xBB]).unwrap();
        assert_eq!(ev.payload, [2, 0xAA, 0xBB]);
    }

    #[test]
    fn extracts_only_airdrop_from_multiple_tlvs() {
        let mut data = vec![0x10, 2, AIRDROP_TYPE, 0x12];
        data.extend_from_slice(&AIRDROP_WAKEUP_DATA);
        data.extend_from_slice(&[0x10, 1, 0xBB]);
        let ev = parse_apple_airdrop_ble(APPLE_COMPANY_ID, &data).unwrap();
        assert_eq!(ev.payload, AIRDROP_WAKEUP_DATA[1..]);

        data[1] = 0xFF;
        assert!(parse_apple_airdrop_ble(APPLE_COMPANY_ID, &data).is_none());
    }
}
