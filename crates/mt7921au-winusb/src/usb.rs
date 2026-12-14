use crate::Result;
#[cfg(any(windows, test))]
use crate::error;
#[cfg(any(windows, test))]
use nusb::descriptors::{ConfigurationDescriptor, TransferType};
use std::time::{Duration, Instant};

pub const MT7921AU_USB_IDS: &[(u16, u16)] = &[
    (0x0e8d, 0x7961),
    (0x0846, 0x9060),
    (0x0846, 0x9065),
    (0x3574, 0x6211),
    (0x35bc, 0x0107),
];

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Pipes {
    pub number: u8,
    pub input: Vec<u8>,
    pub command: u8,
    pub data: u8,
}

#[cfg(any(windows, test))]
pub(crate) fn select(config: ConfigurationDescriptor<'_>, preferred: Option<u8>) -> Result<Pipes> {
    let mut found = None;
    for d in config.interface_alt_settings().filter(|d| {
        d.alternate_setting() == 0
            && (d.class(), d.subclass(), d.protocol()) == (255, 255, 255)
            && preferred.is_none_or(|n| n == d.interface_number())
    }) {
        let mut input = vec![];
        let mut output = vec![];
        if d.endpoints().count() != d.num_endpoints() as usize {
            continue;
        }
        let mut valid = true;
        for ep in d
            .endpoints()
            .filter(|e| e.transfer_type() == TransferType::Bulk)
        {
            let a = ep.address();
            let v = if a & 128 != 0 {
                &mut input
            } else {
                &mut output
            };
            if a & 0x70 != 0
                || a & 15 == 0
                || v.contains(&a)
                || !matches!(ep.max_packet_size_raw(), 8 | 16 | 32 | 64 | 512 | 1024)
            {
                valid = false;
                break;
            }
            v.push(a);
        }
        if !valid || input.is_empty() || output.len() < 2 {
            continue;
        }
        if found.is_some() {
            return Err(error(
                "multiple matching WLAN interfaces; specify the interface number",
            ));
        }
        // mt76u_set_endpoints assigns roles in descriptor order, independent of pipe addresses.
        found = Some(Pipes {
            number: d.interface_number(),
            input,
            command: output[0],
            data: output[1],
        });
    }
    found.ok_or_else(|| error("no matching MT7921AU WLAN interface"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Out {
    Command,
    Data,
}

pub(crate) trait Io: Send {
    fn control(
        &mut self,
        kind: u8,
        request: u8,
        value: u16,
        index: u16,
        buf: &mut [u8],
    ) -> Result<()>;
    fn start_rx(&mut self) -> Result<()>;
    fn send(&mut self, pipe: Out, bytes: &[u8]) -> Result<()>;
    fn receive(&mut self, wait: Duration) -> Result<Option<(Instant, Vec<u8>)>>;
}
