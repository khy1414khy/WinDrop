//! Peer WCID table and hardware RX block-ack (RX A-MPDU responder) sessions.
//! Command order follows Linux v6.14 mt7921_mac_sta_add / mt7921_ampdu_action /
//! mt7921_mac_sta_remove.
use crate::{
    Mt7921auPhy, Result, error,
    mcu::{self, Cmd, HtCaps, RxBa, Sta, VhtCaps},
};

/// Raw TX descriptors carry WCID 0.
pub(crate) const RAW_TX_WCID: u16 = 0;
/// MT792x_WTBL_RESERVED: broadcast WCID of the monitor BSS (`set_mac_addr`).
pub(crate) const BSS_WCID: u16 = 19;
pub(crate) const FIRST_PEER_WCID: u16 = 1;
pub(crate) const MAX_PEERS: usize = 16;
const _: () = assert!(
    FIRST_PEER_WCID > RAW_TX_WCID && FIRST_PEER_WCID as usize + MAX_PEERS <= BSS_WCID as usize
);

/// Largest reorder window of an HT/VHT agreement (IEEE80211_MAX_AMPDU_BUF_HT).
pub(crate) const MAX_WIN_SIZE: u16 = 64;
/// sta_rec_ba.ba_en is a one-byte TID bitmap.
pub(crate) const MAX_TID: u8 = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Peer {
    mac: [u8; 6],
    /// Bitmap of TIDs with a programmed RX block-ack session.
    tids: u8,
    /// Value of the table clock when the peer was last used.
    used: u64,
}

/// Unicast peers by WCID. Slot `i` owns WCID `FIRST_PEER_WCID + i`.
#[derive(Debug, Default)]
pub(crate) struct PeerTable {
    slots: [Option<Peer>; MAX_PEERS],
    clock: u64,
}

impl PeerTable {
    fn slot(wcid: u16) -> usize {
        usize::from(wcid - FIRST_PEER_WCID)
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    pub fn len(&self) -> usize {
        self.slots.iter().flatten().count()
    }

    pub fn wcid(&self, mac: [u8; 6]) -> Option<u16> {
        let i = self.slots.iter().position(|p| p.is_some_and(|p| p.mac == mac))?;
        Some(FIRST_PEER_WCID + i as u16)
    }

    pub fn mac(&self, wcid: u16) -> Option<[u8; 6]> {
        Some(self.slots.get(Self::slot(wcid))?.as_ref()?.mac)
    }

    pub fn tids(&self, wcid: u16) -> u8 {
        self.slots[Self::slot(wcid)].map_or(0, |p| p.tids)
    }

    /// Claims the lowest free WCID for `mac`, or `None` when every slot is taken.
    pub fn insert(&mut self, mac: [u8; 6]) -> Option<u16> {
        let i = self.slots.iter().position(Option::is_none)?;
        let used = self.tick();
        self.slots[i] = Some(Peer { mac, tids: 0, used });
        Some(FIRST_PEER_WCID + i as u16)
    }

    pub fn remove(&mut self, wcid: u16) {
        self.slots[Self::slot(wcid)] = None;
    }

    /// Records the state of one TID session and marks the peer as most recently used.
    pub fn set_tid(&mut self, wcid: u16, tid: u8, active: bool) {
        let used = self.tick();
        if let Some(p) = &mut self.slots[Self::slot(wcid)] {
            p.tids = p.tids & !(1 << tid) | u8::from(active) << tid;
            p.used = used;
        }
    }

    /// The least recently used peer: the one to evict when the table is full.
    pub fn oldest(&self) -> Option<u16> {
        let (i, _) = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, p)| Some((i, p.as_ref()?.used)))
            .min_by_key(|&(_, used)| used)?;
        Some(FIRST_PEER_WCID + i as u16)
    }

    pub fn wcids(&self) -> Vec<u16> {
        (0..MAX_PEERS)
            .filter(|&i| self.slots[i].is_some())
            .map(|i| FIRST_PEER_WCID + i as u16)
            .collect()
    }
}

/// Station record of a peer. The synthetic AID equals the WCID (AWDL assigns none). The
/// capabilities are a fixed single-stream HT/VHT baseline: they only steer firmware TX to
/// that WCID, which raw TX never selects.
pub(crate) fn sta(wcid: u16, mac: [u8; 6]) -> Sta {
    Sta {
        wcid,
        mac,
        aid: wcid,
        qos: true,
        ht: Some(HtCaps {
            cap: 0x000c, // SM power save disabled
            ampdu_factor: 3,
            ampdu_density: 0,
        }),
        vht: Some(VhtCaps {
            cap: 0,
            rx_mcs_map: 0xfffc, // one stream, MCS 0-7
            tx_mcs_map: 0xfffc,
        }),
    }
}

impl Mt7921auPhy {
    /// Starts hardware RX A-MPDU reception and BlockAck response for `tid` of `peer_mac`
    /// before sending ADDBA Accept. The peer gets a WCID on its first session. When all
    /// `MAX_PEERS` WCIDs are taken, the least recently used peer is torn down and its WCID
    /// reused. A session that is already active on the TID is stopped first.
    pub fn start_rx_ba_session(
        &mut self,
        peer_mac: [u8; 6],
        tid: u8,
        ssn: u16,
        win_size: u16,
        amsdu: bool,
    ) -> Result<()> {
        if peer_mac[0] & 1 != 0 || peer_mac == [0; 6] {
            return Err(error("invalid unicast peer MAC address"));
        }
        if tid > MAX_TID || ssn > 0xfff || !(1..=MAX_WIN_SIZE).contains(&win_size) {
            return Err(error(format!(
                "invalid RX BA parameters (tid {tid}, ssn {ssn}, window {win_size})"
            )));
        }
        self.ensure_ready()?;
        let wcid = match self.peers.wcid(peer_mac) {
            Some(wcid) => wcid,
            None => self.add_peer(peer_mac)?,
        };
        let session = RxBa {
            ssn,
            win_size,
            amsdu,
        };
        let mut result = Ok(());
        if self.peers.tids(wcid) & 1 << tid != 0 {
            result = self.program_rx_ba(wcid, peer_mac, tid, None);
            self.peers.set_tid(wcid, tid, false);
        }
        result = result.and_then(|()| self.program_rx_ba(wcid, peer_mac, tid, Some(session)));
        match result {
            Ok(()) => self.peers.set_tid(wcid, tid, true),
            Err(_) => {
                // The firmware may hold half a session. Undo it, but do not keep sending
                // to a transport that fails again.
                let undone = self.program_rx_ba(wcid, peer_mac, tid, None).is_ok();
                if self.peers.tids(wcid) == 0 {
                    if undone {
                        let _ = self.send_sta_rec(wcid, peer_mac, false);
                    }
                    self.peers.remove(wcid);
                }
            }
        }
        result
    }

    /// Stops the RX block-ack session after a DELBA or a session timeout. The peer and its
    /// WCID are released with its last session. Unknown peers and inactive TIDs are a no-op.
    pub fn stop_rx_ba_session(&mut self, peer_mac: [u8; 6], tid: u8) -> Result<()> {
        if tid > MAX_TID {
            return Err(error(format!("invalid RX BA TID {tid}")));
        }
        self.ensure_ready()?;
        let Some(wcid) = self.peers.wcid(peer_mac) else {
            return Ok(());
        };
        if self.peers.tids(wcid) & 1 << tid == 0 {
            return Ok(());
        }
        let stopped = self.program_rx_ba(wcid, peer_mac, tid, None);
        self.peers.set_tid(wcid, tid, false);
        if self.peers.tids(wcid) != 0 {
            return stopped;
        }
        // Removing the station resets its WTBL entry, so it follows a failed stop as well.
        stopped.and(self.remove_peer(wcid))
    }

    /// mt76_connac_mcu_sta_ba with tx = false: WTBL_BA, then STA_REC_BA.
    fn program_rx_ba(
        &mut self,
        wcid: u16,
        peer: [u8; 6],
        tid: u8,
        session: Option<RxBa>,
    ) -> Result<()> {
        let win_size = session.map_or(0, |s| s.win_size);
        let wtbl = mcu::wtbl_rx_ba(wcid, peer, tid, win_size);
        self.bus.command(Cmd::Uni(mcu::STA_REC_UPDATE), &wtbl)?;
        let sta_rec = mcu::sta_rec_rx_ba(wcid, tid, session);
        self.bus.command(Cmd::Uni(mcu::STA_REC_UPDATE), &sta_rec)?;
        Ok(())
    }

    fn send_sta_rec(&mut self, wcid: u16, mac: [u8; 6], enable: bool) -> Result<()> {
        let req = mcu::sta_rec_update(&sta(wcid, mac), enable);
        self.bus.command(Cmd::Uni(mcu::STA_REC_UPDATE), &req)?;
        Ok(())
    }

    /// Allocates a WCID for a new peer, evicting the least recently used one if needed,
    /// and creates its station record.
    fn add_peer(&mut self, mac: [u8; 6]) -> Result<u16> {
        if self.peers.len() == MAX_PEERS
            && let Some(oldest) = self.peers.oldest()
        {
            self.remove_peer(oldest)?;
        }
        let wcid = self
            .peers
            .insert(mac)
            .ok_or_else(|| error("no free peer WCID"))?;
        if let Err(e) = self.send_sta_rec(wcid, mac, true) {
            self.peers.remove(wcid);
            return Err(e);
        }
        Ok(wcid)
    }

    /// Stops every session of the peer, deletes its station record and frees the WCID.
    /// The WCID is freed even when a command fails: a later add resets the WTBL entry.
    fn remove_peer(&mut self, wcid: u16) -> Result<()> {
        let Some(mac) = self.peers.mac(wcid) else {
            return Ok(());
        };
        let tids = self.peers.tids(wcid);
        self.peers.remove(wcid);
        for tid in (0..=MAX_TID).filter(|tid| tids & 1 << tid != 0) {
            self.program_rx_ba(wcid, mac, tid, None)?;
        }
        self.send_sta_rec(wcid, mac, false)
    }

    /// Tears down every peer. Stops at the first failed command: the table is cleared
    /// regardless, and the transport is not retried once it has failed.
    pub(crate) fn release_peers(&mut self) -> Result<()> {
        let wcids = self.peers.wcids();
        let mut result = Ok(());
        for wcid in wcids {
            if result.is_ok() {
                result = self.remove_peer(wcid);
            } else {
                self.peers.remove(wcid);
            }
        }
        result
    }
}
