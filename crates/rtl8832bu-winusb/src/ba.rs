use crate::{error, firmware, mac, regs::R_AX_RESPBA_CAM_CTRL, PhyError, Result, Rtl8832buPhy};

#[derive(Clone, Copy)]
pub(crate) struct Session {
    pub peer: [u8; 6],
    pub tid: u8,
    macid: u8,
    // Keep a failed teardown reserved until the caller retries or the device closes.
    releasing: bool,
}

impl Rtl8832buPhy {
    fn peer_role(&mut self, macid: u8, remove: bool) -> Result<()> {
        let role = u32::from(macid) | (u32::from(remove) << 10) | (4 << 13);
        firmware::command(self.io.as_mut(), self.seq, 1, 8, 4, &role.to_le_bytes(), true)?;
        self.seq = self.seq.wrapping_add(1);
        Ok(())
    }

    fn peer_address(&mut self, s: Session, valid: bool) -> Result<()> {
        mac::cam_address(self.io.as_mut(), self.seq, self.mac, Some((s.macid, s.peer, valid)))?;
        self.seq = self.seq.wrapping_add(1);
        Ok(())
    }

    fn ba_command(&mut self, slot: usize, s: Session, start: Option<(u16, u16)>) -> Result<()> {
        // fw.c: rtw89_fw_h2c_ba_cam, RTL8852B BACAM_V0. W1 is reserved.
        let mut body = [0; 8];
        let mut w0 = ((slot as u32) << 2) | (u32::from(s.macid) << 8);
        if let Some((ssn, window)) = start {
            w0 |= 3 | (u32::from(s.tid) << 4) | (u32::from(window > 64) << 18)
                | (u32::from(ssn) << 20);
        }
        body[..4].copy_from_slice(&w0.to_le_bytes());
        firmware::command(self.io.as_mut(), self.seq, 1, 0x0c, 0, &body, true)?;
        self.seq = self.seq.wrapping_add(1);
        Ok(())
    }

    pub(crate) fn start_ba(&mut self, peer: [u8; 6], tid: u8, ssn: u16, window: u16) -> Result<()> {
        if !self.tuning_valid {
            return Err(PhyError::NotReady);
        }
        if peer == [0; 6] || peer[0] & 1 != 0 || tid > 15 || ssn > 4095 || !(1..=256).contains(&window) {
            return Err(error("invalid RX BA agreement"));
        }
        if !self.ba_initialized {
            // rmac_init_ax: reset the response CAM, wait for completion, then select SSN.
            self.io.field(R_AX_RESPBA_CAM_CTRL, 3, 2)?;
            self.io.poll(R_AX_RESPBA_CAM_CTRL, 3, 0, 1)?;
            self.io.update(R_AX_RESPBA_CAM_CTRL, 1, 4, 4)?;
            self.ba_initialized = true;
        }
        for slot in 0..self.ba.len() {
            if self.ba[slot].is_some_and(|s| s.releasing) {
                self.release_ba(slot)?;
            }
        }
        let mut existing_id = None;
        for (slot, session) in self.ba.iter().copied().enumerate() {
            if let Some(s) = session.filter(|s| s.peer == peer) {
                if s.tid == tid {
                    return self.ba_command(slot, s, Some((ssn, window)));
                }
                existing_id = Some(s.macid);
            }
        }
        let slot = self.ba.iter().position(Option::is_none).ok_or_else(|| error("RX BA CAM full"))?;
        // MACID 0 belongs to the local AWDL role. TIDs for one peer share an address CAM.
        let macid = existing_id.or_else(|| (1..=2).find(|id| self.ba.iter().flatten().all(|s| s.macid != *id)))
            .ok_or_else(|| error("no free RX BA MACID"))?;
        let s = Session { peer, tid, macid, releasing: false };
        self.ba[slot] = Some(s);
        let result = (|| {
            if existing_id.is_none() {
                self.peer_role(macid, false)?;
                self.peer_address(s, true)?;
            }
            self.ba_command(slot, s, Some((ssn, window)))
        })();
        if result.is_err() {
            let _ = self.release_ba(slot);
        }
        result
    }

    pub(crate) fn release_ba(&mut self, slot: usize) -> Result<()> {
        let Some(session) = self.ba[slot].as_mut() else { return Ok(()) };
        session.releasing = true;
        let s = *session;
        self.ba_command(slot, s, None)?;
        if !self.ba.iter().enumerate().any(|(i, other)| i != slot && other.is_some_and(|other| other.macid == s.macid)) {
            self.peer_address(s, false)?;
            self.peer_role(s.macid, true)?;
        }
        self.ba[slot] = None;
        Ok(())
    }
}
