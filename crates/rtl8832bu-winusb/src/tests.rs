use super::*;
use super::regs::*;
use nusb::descriptors::ConfigurationDescriptor;
use std::{collections::{BTreeSet,HashMap},sync::{Arc,Mutex}};

#[test]
#[ignore = "requires WinUSB 3574:6121 and WINDROP_RTL8832_HW_BA=1"]
fn live_rx_ba_h2c_roundtrip() {
    assert_eq!(std::env::var("WINDROP_RTL8832_HW_BA").as_deref(), Ok("1"));
    let mut radio = Rtl8832buPhy::open_ids(0x3574, 0x6121).expect("open and initialize 3574:6121");
    assert!(radio.capabilities().supports_hw_ba);

    let peer = [0x02, 0xba, 0, 0, 0, 1];
    radio.start_rx_ba(peer, 0, 4094, 32, true).expect("start RX BA");
    radio.stop_rx_ba(peer, 0).expect("stop RX BA");
}

#[test]
#[ignore = "requires the live 3574:6121 adapter"]
fn live_tx_queues_and_phy_counters() {
    use std::time::Duration;
    let mut radio = Rtl8832buPhy::open_ids(0x3574, 0x6121).unwrap();
    radio.set_channel_width(149, ChannelWidth::Bw80).unwrap();
    let src = radio.mac_addr();
    for reg in [0xc614,0xc300,0xc304,0xc308,0xc30c,0x8400,0xc000,0xc348,0xc088,0xc600,0x9408,0x9410,0x9414,0xc62c] {
        println!("{reg:#x}={:#x}",radio.io.read(reg,4).unwrap());
    }
    assert_eq!(radio.io.read(R_AX_AGG_LEN_HT_0, 2).unwrap(), 0x02ff);
    for (label,fc,da) in [("MGMT",0x40,[0xff;6]),("data",8,[0xff;6]),("ZLP",8,[0xff;6]),("unicast",8,[2,0,0,0,0,1])] {
        let mut frame = vec![0;24];
        frame[0]=fc;
        frame[4..10].copy_from_slice(&da);
        frame[10..16].copy_from_slice(&src);
        frame[16..22].copy_from_slice(&[0xff;6]);
        if fc==0x40 {frame.extend([0,0,1,1,0x8c]);} else {frame.extend([0xaa,0xaa,3,0,0,0,0x88,0xb5]);}
        if label=="ZLP" {frame.resize(512-48,0);}
        radio.io.update(0xcae0,2,15,2).unwrap();
        std::thread::sleep(Duration::from_millis(1));
        let ppdu=radio.io.read(0xcae0,4).unwrap()>>16;
        let before=radio.io.read(0x11a40,4).unwrap();
        let mut busy=0;
        let mut sent=0u16;
        let start=Instant::now();
        let end=start+Duration::from_secs(20);
        while sent<256 && Instant::now()<end {
            frame[22..24].copy_from_slice(&(sent<<4).to_le_bytes());
            match radio.tx(&frame,TxRate::Ofdm6M) {
                Ok(())=>sent+=1,
                Err(PhyError::Busy)=>{busy+=1;std::thread::sleep(Duration::from_millis(1));}
                Err(e)=>panic!("{e}"),
            }
        }
        let drain=radio.io.flush_tx();
        std::thread::sleep(Duration::from_millis(120));
        let empty=radio.io.poll(0x8430,1<<21,1<<21,5000);
        println!("DLE empty={empty:?}, OFDM PPDU {} -> {}",ppdu,radio.io.read(0xcae0,4).unwrap()>>16);
        let after=radio.io.read(0x11a40,4).unwrap();
        println!("{label} sent={sent} busy={busy} drain={drain:?} BB={before:08x}->{after:08x} time={:?}",start.elapsed());
        for reg in [0x8a50,0x8a70,0x8a98,0x8a9c,0x8aa8,0xca20,0xc6c4,0x9434] {
            println!("{reg:#x}={:#x}",radio.io.read(reg,4).unwrap());
        }
        assert_eq!(sent,256);
        drain.unwrap();
    }
}

#[test]
fn exactly_twelve_wlan_ids(){
    let expected="0bda:b832 0bda:b83a 0bda:b852 0bda:b85a 0bda:a85b 0586:3428 0b05:1a62 2001:3327 3574:6121 35bc:0100 35bc:0108 7392:6822";
    assert_eq!(RTL8832BU_USB_IDS.len(),12);
    assert_eq!(RTL8832BU_USB_IDS.iter().map(|(v,p)|format!("{v:04x}:{p:04x}")).collect::<BTreeSet<_>>(),expected.split_whitespace().map(str::to_owned).collect());
    assert!(Rtl8832buPhy::open_ids(0x0bda,0xb812).is_err());
}
type Iface<'a>=(u8,u8,[u8;3],&'a [u8]);
fn descriptor(ifaces:&[Iface<'_>])->Vec<u8>{
    let mut b=vec![9,2,0,0,ifaces.len() as u8,1,0,128,50];
    for &(num,alt,classes,eps) in ifaces{
        b.extend([9,4,num,alt,eps.len() as u8]);b.extend(classes);b.push(0);
        for &a in eps{b.extend([7,5,a,2,0,2,0]);}
    }
    let n=(b.len() as u16).to_le_bytes(); b[2..4].copy_from_slice(&n);b
}
#[test]
fn composite_selection_preserves_out_order_and_preferred_interface(){
    let b=descriptor(&[(0,0,[255,255,1],&[0x81,1,2]),(1,0,[255;3],&[0x83,7,5,0x84,4])]);
    let cfg=ConfigurationDescriptor::new(&b).unwrap();let p=usb::select(cfg.clone(),None).unwrap();
    assert_eq!((p.number,p.input,p.outputs),(1,0x83,vec![7,5,4]));
    assert!(usb::select(cfg,Some(0)).is_err());
}
#[test]
fn alternate_settings_and_minimum_pipes(){
    let b=descriptor(&[(1,0,[255;3],&[]),(1,1,[255;3],&[0x81,1,2])]);
    assert_eq!(usb::select(ConfigurationDescriptor::new(&b).unwrap(),None).unwrap().alt,1);
    for eps in [&[0x81,1][..],&[1,2],&[0x80,1,2],&[0x81,2,2]]{
        let b=descriptor(&[(0,0,[255;3],eps)]);
        assert!(usb::select(ConfigurationDescriptor::new(&b).unwrap(),None).is_err());
    }
}
#[test]
fn rtl8852bu_prefers_the_setting_with_both_command_and_data_pipes(){
    let b=descriptor(&[
        (0,0,[255;3],&[0x84,5,6,7]),
        (0,1,[255;3],&[0x84,5,6,7,9,10,11,12]),
    ]);
    let p=usb::select(ConfigurationDescriptor::new(&b).unwrap(),Some(0)).unwrap();
    assert_eq!((p.alt,p.input),(1,0x84));
    assert_eq!(p.outputs[usb::H2C_PIPE],7);
    assert_eq!(p.outputs[usb::B0MG_PIPE],5);
    assert_eq!(p.outputs[usb::ACH0_PIPE],9);
}
#[test]
fn ambiguous_interfaces_require_selection(){
    let b=descriptor(&[(1,0,[255;3],&[0x81,1,2]),(2,0,[255;3],&[0x82,3,4])]);
    let cfg=ConfigurationDescriptor::new(&b).unwrap();
    assert!(usb::select(cfg.clone(),None).is_err()); assert_eq!(usb::select(cfg,Some(2)).unwrap().number,2);
}
#[test]
fn real_firmware_selects_best_cut_and_skips_dynamic_header(){
    for (blob,ver,cut,sizes,offset) in [
        (firmware::CURRENT,[0,29,29,15],1,[0x4bed0,0x3478,2048],0x60+144),
        (firmware::CURRENT,[0,29,29,15],2,[0x4bec0,0x3438,2048],0x4fc38+144),
        (firmware::LEGACY,[0,27,32,1],1,[0x3e458,0x2e18,2048],0x41b48+80),
        (firmware::LEGACY,[0,27,32,1],2,[0x3e490,0x2e18,2048],0x50+80)
    ]{
        let fw=firmware::Firmware::parse(blob,cut).unwrap();
        assert_eq!(fw.version,ver);assert_eq!(fw.cut,cut);
        assert_eq!(fw.sections.iter().map(|s|s.len()).collect::<Vec<_>>(),sizes);
        assert_eq!(fw.sections[0],&blob[offset..offset+sizes[0]]);
        assert_eq!(firmware::Firmware::parse(blob,3).unwrap().cut,2);
        assert!(firmware::Firmware::parse(blob,0).is_err());
    }
}
#[test]
fn rejects_truncation_invalid_directory_section_and_dynamic_lengths(){
    for len in [0,15,32,95,96,0x4fc38,firmware::CURRENT.len()-1]{assert!(firmware::Firmware::parse(&firmware::CURRENT[..len],1).is_err())}
    for (i,v) in [(20,1),(23,255),(0x60+25,11),(0x60+14,33),(0x60+80,63),(0x60+36,0xff),(0x60+15,1)]{
        let mut b=firmware::CURRENT.to_owned();b[i]=v;assert!(firmware::Firmware::parse(&b,1).is_err(),"offset {i}");
    }
}
fn frame()->Vec<u8>{let mut f=vec![0;32];f[0]=0xd0;f[4]=0xff;f[22..24].copy_from_slice(&0xabc0u16.to_le_bytes());f}
#[test]
fn ofdm_ht_vht_he_txwd_matches_wire_fields(){
    use ChannelWidth::*;
    let f=frame();
    for (rate,info) in [
        (Rate::Standard(TxRate::Ofdm54M),0x400b0400),
        (Rate::Standard(TxRate::Mcs{mcs:15,width:Bw40,short_gi:true}),0x528f0400),
        (Rate::Vht{streams:2,mcs:9,width:Bw80,short_gi:true},0x63190400),
        (Rate::He{streams:2,mcs:11,width:Bw80},0x679b0c00)
    ]{
        let (p,b)=wire::tx(&f,rate,Channel::new(149,Bw80).unwrap()).unwrap();assert_eq!(p,0);
        assert_eq!(wire::word(&b,0),0x00480480);assert_eq!(wire::word(&b,8),0x00240020);assert_eq!(wire::word(&b,12),0xabc);
        assert_eq!(wire::word(&b,24),info);assert_eq!(&b[48..],&f);
    }
    let mut data=f;data[0]=0x88;let (pipe,b)=wire::tx(&data,Rate::Standard(TxRate::Ofdm6M),Channel::new(6,Bw20).unwrap()).unwrap();assert_eq!(pipe,3);assert_eq!((wire::word(&b,0)>>11)&31,13);
}
#[test]
fn invalid_tx_never_builds_packet(){
    use ChannelWidth::*;
    let tuned=Channel::new(6,Bw20).unwrap();
    for f in [vec![],vec![0;23],vec![0;0x4000]]{assert!(wire::tx(&f,Rate::Standard(TxRate::Ofdm6M),tuned).is_err())}
    for r in [Rate::He{streams:0,mcs:0,width:Bw20},Rate::Vht{streams:1,mcs:10,width:Bw20,short_gi:false},Rate::Standard(TxRate::Mcs{mcs:16,width:Bw40,short_gi:true}),Rate::He{streams:1,mcs:3,width:Bw80}]{assert!(wire::tx(&frame(),r,tuned).is_err())}
}
#[test]
fn awdl_fixed_rates_and_qos_queues(){
    let mut data=frame();
    data[0]=0x88;
    let cfg=descriptor(&[(0,1,[255;3],&[0x84,5,6,7,9,10,11,12])]);
    let pipes=usb::select(ConfigurationDescriptor::new(&cfg).unwrap(),None).unwrap();
    for (tid,(queue,indicate)) in [(0,0),(1,0),(1,1),(0,1),(2,0),(2,1),(3,0),(3,1)].into_iter().enumerate(){
        data[24]=tid as u8;
        for (rate,code) in [(TxRate::Ofdm6M,4),(TxRate::Ofdm12M,6),(TxRate::Ofdm24M,8),
                            (TxRate::HtMcs0,0x80),(TxRate::HtMcs7,0x87)] {
            let (pipe,b)=wire::tx(&data,Rate::Standard(rate),Channel::new(6,ChannelWidth::Bw20).unwrap()).unwrap();
            assert_eq!(pipes.outputs[pipe],9+queue as u8);
            let expected=[0x00406c80|(queue<<16),0,32|(queue<<17)|(indicate<<23),0xabc,
                          0,0,0x40000400|(code<<16),0,0,0,0x80000000,0];
            assert_eq!(b[..48],expected.map(u32::to_le_bytes).concat());
            assert_eq!(b[48..],data);
        }
    }
}
#[test]
fn center_and_primary_subchannels(){
    use ChannelWidth::*;
    for (p,w,c,s) in [(1,Bw40,3,2),(13,Bw40,11,1),(14,Bw20,14,0),(36,Bw80,42,4),(40,Bw80,42,2),(44,Bw80,42,1),(48,Bw80,42,3),(161,Bw80,155,3),(144,Bw40,142,1)]{
        let ch=Channel::new(p,w).unwrap();assert_eq!((ch.center,ch.sc),(c,s));
    }
    for (p,w) in [(6,Bw80),(165,Bw80),(14,Bw40),(42,Bw20),(0,Bw20)]{assert!(Channel::new(p,w).is_err())}
}

#[test]
fn bw80_legacy_tx_uses_the_primary_20mhz_and_band_retry_rate() {
    let (mut radio, mock) = mock_phy();
    for (primary, txsc, prich, ofdm_limit) in [(36, 0xa4, 4, 21), (44, 0x91, 1, 21), (149, 0xa4, 4, 14)] {
        radio.set_channel_width(primary, ChannelWidth::Bw80).unwrap();
        for (fc, pipe, dma, queue, lowest_rate) in [
            (0x08, 3, 0, 0, 4), (0x88, 3, 0, 0, 4), (0xd0, 0, 8, 0x12, 0),
        ] {
            let mut packet = frame();
            packet[0] = fc;
            packet[4] = 2;
            radio.tx(&packet, TxRate::Ofdm6M).unwrap();
            let s = mock.0.lock().unwrap();
            assert_eq!(s.regs[&R_AX_TX_SUB_CARRIER_VALUE], txsc);
            assert_eq!(s.regs[&(R_AX_PWR_LMT_TABLE0 + 4)] & 0xff, ofdm_limit);
            assert_eq!((s.regs[&(phy::BB + R_CHBW_MOD_V1)] & B_CHBW_MOD_PRICH) >> 8, prich);
            let (actual_pipe, wd) = s.sent.last().unwrap();
            assert_eq!(*actual_pipe, pipe);
            assert_eq!((wire::word(wd, 0) >> 16) & 15, dma);
            assert_eq!(wire::word(wd, 8) >> 17, queue); // MACID 0
            assert_eq!(wire::word(wd, 24), 0x4004_0400); // fixed OFDM6, BW20
            assert_eq!(wire::word(wd, 28), lowest_rate << 16);
            assert_eq!(wire::word(wd, 40), 0x8800_0000); // unicast RTS, no report tag
            assert_eq!(&wd[48..], packet);
        }
    }
}

#[test]
fn upload_avoids_rts_retries_but_keeps_the_data_retry_policy() {
    let (mut radio, mock) = mock_phy();
    radio.set_channel_width(149, ChannelWidth::Bw80).unwrap();
    for (rate, code) in [(TxRate::Ofdm24M, 8), (TxRate::Ofdm54M, 11)] {
        for (fc, len, rts) in [(0x08, 1492, false), (0x08, 100, true), (0xd0, 1492, true)] {
            let mut packet = frame();
            packet.resize(len, 0);
            packet[0] = fc;
            packet[4] = 2;
            radio.tx(&packet, rate).unwrap();
            let (pipe, wd) = mock.0.lock().unwrap().sent.pop().unwrap();
            assert_eq!(pipe, if fc == 8 { usb::ACH0_PIPE } else { usb::B0MG_PIPE });
            assert_eq!(wire::word(&wd, 12), 0xabc); // sequence, no TX aggregation
            assert_eq!(wire::word(&wd, 24), 0x4000_0400 | code << 16);
            assert_eq!(wire::word(&wd, 28), if fc == 8 { 4 << 16 } else { 0 });
            assert_eq!(wire::word(&wd, 40), 0x8000_0000 | u32::from(rts) << 27);
            assert_eq!(&wd[48..], packet);
        }
    }
}

#[test]
fn outbound_tcp_flight_fits_one_egress_burst() {
    let (radio, _) = mock_phy();
    assert_eq!(radio.outbound_tcp_segment_limit(), Some(16));
}

#[test]
fn monitor_initializes_unicast_rts_thresholds_and_preserves_ampdu_limit() {
    let mut io = Mock::default();
    io.write(R_AX_AGG_LEN_HT_0, 4, 0xabcd_0000).unwrap();
    mac::monitor(&mut io, 1).unwrap();
    assert_eq!(io.read(R_AX_AGG_LEN_HT_0, 4).unwrap(), 0xabcd_02ff);
}

#[test]
fn usb_uses_store_and_forward_for_descriptor_release() {
    let mut io = Mock::default();
    for (addr, reset) in [(R_AX_WDRLS_CFG, 0x4000), (R_AX_RLSRPT0_CFG0, 0x0f07_0001),
                          (R_AX_RLSRPT0_CFG1, 1)] {
        io.write(addr, 4, reset).unwrap();
    }
    mac::monitor(&mut io, 1).unwrap();
    assert_eq!(io.read(R_AX_WDRLS_CFG, 4).unwrap(), 0x4001);
    assert_eq!(io.read(R_AX_RLSRPT0_CFG0, 4).unwrap(), 0x0007_0001);
    assert_eq!(io.read(R_AX_RLSRPT0_CFG1, 4).unwrap(), 0x00ff_001e);
}

#[derive(Default)]
struct State{regs:HashMap<u32,u32>,sent:Vec<(usize,Vec<u8>)>,rx:VecDeque<Vec<u8>>,efuse:u32,xtal_trim:Option<u8>,xtal_writes:Vec<u32>,rf_addr:u32,fail_write:Option<u32>,fail_send:bool,starts:u32,
    stall_next_shot:bool, nctl_commands:Vec<u32>}
#[derive(Clone,Default)]
struct Mock(Arc<Mutex<State>>, Vec<u8>);
impl Io for Mock{
    fn read(&mut self,a:u32,_:usize)->Result<u32>{
        let s=self.0.lock().unwrap();
        let saved=*s.regs.get(&a).unwrap_or(&0);
        let v=match a{
            R_AX_SYS_CFG1=>0x1000,R_AX_SYS_PW_CTRL=>(saved|B_AX_RDY_SYSPWR)&!(B_AX_APFN_ONMAC|B_AX_APFM_OFFMAC),
            R_AX_WLAN_XTAL_SI_CTRL=>saved & !B_AX_WL_XTAL_SI_CMD_POLL,
            R_AX_RESPBA_CAM_CTRL=>saved & !3,
            R_AX_LTE_CTRL=>saved | B_AX_LTE_READY,
            R_AX_DLE_EMPTY0=>*s.regs.get(&a).unwrap_or(&B_AX_B0_TX_EMPTY),
            R_AX_EFUSE_CTRL=>{
                let byte=match s.efuse{
                    // Logical 0x2ca and 0x488, using standard two-byte OTP headers.
                    4=>5,5=>0x9d,6=>1,7=>0,8=>9,9=>0x18,10=>2,11=>1,12=>2,13=>3,14=>4,15=>5,
                    16 if s.xtal_trim.is_some()=>5,17=>0x7e,19=>u32::from(s.xtal_trim.unwrap_or(255)),_=>255
                };
                B_AX_EF_RDY|byte
            }
            R_AX_WDE_INI_STATUS|R_AX_PLE_INI_STATUS=>3,
            R_AX_WCPU_FW_CTRL=>saved|B_AX_H2C_PATH_RDY|B_AX_FWDL_PATH_RDY|(7<<B_AX_WCPU_FWDL_STS_MASK.trailing_zeros()),
            R_AX_SS_CTRL=>saved|B_AX_SS_INIT_DONE_1,R_AX_ADDR_CAM_CTRL=>saved & !B_AX_ADDR_CAM_CLR,
            reg if reg==0x10000+R_SWSI_V1=>B_SWSI_R_DATA_DONE_V1|match s.rf_addr &255 {
                RR_SYNFB=>RR_SYNFB_LK, RR_RCKS=>8, RR_TXMO=>(8<<15)|(8<<10), RR_LOKVB=>(8<<14)|(8<<4), _=>0,
            },
            0x1bff8 if s.stall_next_shot && s.nctl_commands.last() == Some(&0x119)=>0,
            0x1bff8=>0x55,
            reg if reg==0x10000+R_DRCK_RS=>saved|B_DRCK_RS_DONE,
            reg if [R_ADDCKR0,R_ADDCKR1].contains(&reg.wrapping_sub(0x10000))=>saved|1,
            reg if [R_DACK_S0P0,R_DACK_S0P1,R_DACK_S0P2,R_DACK_S0P3,R_DACK_S1P0,R_DACK_S1P1,R_DACK10S,R_DACK11S].contains(&reg.wrapping_sub(0x10000))=>u32::MAX,
            _=>saved,
        };Ok(v)
    }
    fn write(&mut self,a:u32,_:usize,v:u32)->Result<()>{
        let mut s=self.0.lock().unwrap();
        if s.fail_write==Some(a){return Err(error("mock write failure"))}
        if a==R_AX_EFUSE_CTRL{s.efuse=(v&B_AX_EF_ADDR_MASK)>>B_AX_EF_ADDR_MASK.trailing_zeros();}
        if a==R_AX_WLAN_XTAL_SI_CTRL {s.xtal_writes.push(v);}
        if a==phy::BB+R_NCTL_CFG {s.nctl_commands.push(v);}
        if a==phy::BB+R_NCTL_N1 && v & 255 == 0 && s.nctl_commands.last()==Some(&0x119) {
            s.stall_next_shot=false;
        }
        if a==0x10000+R_SWSI_READ_ADDR_V1{s.rf_addr=v;}
        s.regs.insert(a,v);Ok(())
    }
    fn send(&mut self,p:usize,b:Vec<u8>)->Result<()>{let mut s=self.0.lock().unwrap();if s.fail_send{return Err(error("mock USB disconnected"))}s.sent.push((p,b));Ok(())}
    fn start_rx(&mut self)->Result<()>{self.0.lock().unwrap().starts+=1;Ok(())}
    fn reset_rx(&mut self)->Result<()>{self.0.lock().unwrap().rx.clear();Ok(())}
    fn receive(&mut self)->Result<Option<&[u8]>>{
        let Some(bytes) = self.0.lock().unwrap().rx.pop_front() else { return Ok(None) };
        self.1 = bytes;
        Ok(Some(&self.1))
    }
    fn shutdown_bulk(&mut self) { self.0.lock().unwrap().rx.clear(); }
    fn delay(&self,_:u64){}
}
fn mock_phy()->(Rtl8832buPhy,Mock){let m=Mock::default();(Rtl8832buPhy::initialize(Box::new(m.clone()),1,firmware::CURRENT).unwrap(),m)}
#[test]
fn factory_xcap_applies_both_trim_codes_only_when_programmed() {
    for trim in [None, Some(0xbf)] {
        let m = Mock::default();
        m.0.lock().unwrap().xtal_trim = trim;
        let _radio = Rtl8832buPhy::initialize(Box::new(m.clone()), 1, firmware::CURRENT).unwrap();
        let state = m.0.lock().unwrap();
        let writes: Vec<_> = state.xtal_writes.iter().copied().filter(|v| matches!(v & 255, 4 | 5)).collect();
        let expected = if trim.is_some() { vec![0x80ff3f05, 0x80ff3f04] } else { vec![] };
        assert_eq!(writes, expected);
    }
}

#[test]
fn timed_out_iqk_shot_restores_kip_before_retrying() {
    let (mut radio, m) = mock_phy();
    {
        let mut state = m.0.lock().unwrap();
        state.nctl_commands.clear();
        state.stall_next_shot = true;
    }
    radio.set_channel(149).unwrap();
    assert!(m.0.lock().unwrap().nctl_commands.starts_with(&[0x119, 0xe19, 0x119]));
}

#[test]
fn retune_waits_for_old_channel_and_switches_both_rf_grants() {
    let (mut radio, m) = mock_phy();
    m.0.lock().unwrap().regs.insert(R_AX_DLE_EMPTY0, 0);
    assert!(radio.set_channel(149).is_err());
    assert_eq!(radio.channel.unwrap().primary, 6);
    m.0.lock().unwrap().regs.remove(&R_AX_DLE_EMPTY0);
    for (ch, grants, pollution) in [(149, 0x33003300, 0x100), (6, 0, 0x166)] {
        radio.set_channel(ch).unwrap();
        let state = m.0.lock().unwrap();
        assert_eq!(state.regs[&R_AX_LTE_WDATA], grants);
        assert_eq!(state.regs[&R_AX_LTE_CTRL], 0xc00f0038);
        assert_eq!(state.regs[&R_AX_BT_PLT], pollution);
        assert_eq!(state.regs[&(R_AX_SYS_SDIO_CTRL + 3)] & 4, 4);
    }
}

#[test]
fn mac_change_waits_for_frames_using_the_old_address() {
    let (mut radio, mock) = mock_phy();
    let old = radio.mac_addr();
    let submitted = mock.0.lock().unwrap().sent.len();
    mock.0.lock().unwrap().regs.insert(R_AX_DLE_EMPTY0, 0);
    let local = [2, 1, 2, 3, 4, 5];
    assert!(radio.set_mac_addr(local).is_err());
    assert_eq!(radio.mac_addr(), old);
    assert_eq!(mock.0.lock().unwrap().sent.len(), submitted);
    mock.0.lock().unwrap().regs.remove(&R_AX_DLE_EMPTY0);
    radio.set_mac_addr(local).unwrap();
    assert_eq!(radio.mac_addr(), local);
}
#[test]
fn usb_boot_mode_and_active_mac_are_cleared_before_power_on(){
    for (boot,active) in [(false,false),(true,false),(false,true),(true,true)] {
        let mut m=Mock::default();
        {
            let mut state=m.0.lock().unwrap();
            state.regs.extend([
                (R_AX_GPIO_MUXCFG,0x20 | if boot {B_AX_BOOT_MODE} else {0}),
                (R_AX_SYS_STATUS1,B_AX_AUTO_WLPON | 1),
                (R_AX_RSV_CTRL,B_AX_R_DIS_PRST | 1),
                (R_AX_IC_PWR_STATE,u32::from(active)<<8),
            ]);
        }
        power::on(&mut m).unwrap();
        let state=m.0.lock().unwrap();
        assert_eq!(state.regs[&R_AX_GPIO_MUXCFG],0x20);
        assert_eq!(state.regs[&R_AX_SYS_STATUS1],if boot {1} else {B_AX_AUTO_WLPON|1});
        assert_eq!(state.regs[&R_AX_RSV_CTRL],if boot {1} else {B_AX_R_DIS_PRST|1});
        assert_eq!(state.regs.contains_key(&R_AX_SYS_SWR_CTRL1),active);
        assert_eq!(state.regs[&R_AX_SYS_PW_CTRL]&B_AX_AFSM_WLSUS_EN,0);
    }
}
#[test]
fn downloads_each_real_section_in_h2c_packets(){
    for blob in [firmware::CURRENT,firmware::LEGACY]{
        let mut m=Mock::default();let fw=firmware::Firmware::parse(blob,1).unwrap();fw.download(&mut m).unwrap();
        let s=m.0.lock().unwrap();
        let (pipe,hdr)=&s.sent[0];assert_eq!(*pipe,2);assert_eq!(wire::word(hdr,0),12<<16);
        assert_eq!(wire::word(hdr,24),13);assert_eq!(wire::word(hdr,28),88);
        assert_eq!(&hdr[60..62],&2020u16.to_le_bytes());
        let mut chunks=s.sent[1..].iter();
        for sec in &fw.sections{for part in sec.chunks(2020){
            let (p,b)=chunks.next().unwrap();assert_eq!(*p,2);assert_eq!(wire::word(b,0),0x1c0000);assert_eq!(wire::word(b,8) as usize,b.len()-24);assert_eq!(&b[24..24+part.len()],part);
        }}
        assert!(chunks.next().is_none());
    }
}
fn rxbuf(long:bool)->Vec<u8>{
    let len=if long{32}else{16};
    let mut b=vec![0;len+2+8+36];
    wire::put(&mut b,0,36 | (1<<14)|(1<<28)|(u32::from(long)<<31));
    wire::put(&mut b,4,0x00040030);wire::put(&mut b,8,0xfffffff0);
    b[len+10..len+10+32].copy_from_slice(&frame());b
}
#[test]
fn rxwd_short_long_shift_fcs_tsf_and_corrupt_lengths(){
    for long in [true,false]{
        let mut b=rxbuf(long);
        let wire::Rx::Frame(_,f)=wire::rx(&b,149,100).unwrap() else{panic!()};
        assert_eq!((f.payload,f.tsf_us,f.host_us,f.channel,f.rx_rate),(frame(),0xfffffff0,100,149,Some(4)));
        wire::put(&mut b,12,0x200);assert!(matches!(wire::rx(&b,1,0).unwrap(),wire::Rx::Other));
        b.pop();assert!(wire::rx(&b,1,0).is_err());
    }
    assert!(wire::rx(&[0;15],1,0).is_err());
}
#[test]
fn mock_init_cam_retune_tx_rx_and_ppdu_rssi(){
    let (mut p,m)=mock_phy();
    assert!(p.capabilities().supports_5ghz);assert_eq!(p.capabilities().supports_hw_ba, p.hw_ba);p.health_check().unwrap();
    p.set_channel_width(149,ChannelWidth::Bw80).unwrap();
    p.set_mac_addr([2,3,4,5,6,7]).unwrap();p.tx(&frame(),TxRate::Ofdm6M).unwrap();
    let mut report=vec![0;24];wire::put(&mut report,0,(1<<24)|8);wire::put(&mut report,4,0x00040030);
    report[16..24].copy_from_slice(&[0x8c,1,0,128,128,120,0,0]);
    {
        let mut s=m.0.lock().unwrap();
        assert_eq!(s.regs[&R_AX_TX_SUB_CARRIER_VALUE],0xa4);
        let (pipe,tx)=s.sent.last().unwrap();assert_eq!(*pipe,0);assert_eq!(&tx[48..],&frame());
        let (pipe,cam)=&s.sent[s.sent.len()-2];assert_eq!(*pipe,2);assert_eq!(&cam[48..54],&[2,3,4,5,6,7]);
        s.rx.push_back(rxbuf(true));s.rx.push_back(report);
    }
    let f=p.rx().unwrap().unwrap();assert_eq!(f.rssi_dbm,-46);assert_eq!(f.channel,149);assert_eq!(f.payload,frame());
    assert!(p.rx().unwrap().is_none());
}
#[test]
fn delayed_ppdu_report_supplies_rssi_only_to_its_own_group(){
    let (mut radio,m)=mock_phy();
    m.0.lock().unwrap().rx.push_back(rxbuf(true));
    assert!(radio.rx().unwrap().is_none());
    radio.clock-=std::time::Duration::from_millis(100);
    assert!(radio.rx().unwrap().is_none());

    let mut report=vec![0;24];
    wire::put(&mut report,0,(1<<24)|8);
    wire::put(&mut report,4,0x00040040);
    report[16..].copy_from_slice(&[0x8c,1,0,128,128,120,0,0]);
    m.0.lock().unwrap().rx.push_back(report.clone());
    assert!(radio.rx().unwrap().is_none());
    wire::put(&mut report,4,0x00040030);
    m.0.lock().unwrap().rx.push_back(report);
    assert_eq!(radio.rx().unwrap().unwrap().rssi_dbm,-46);

    m.0.lock().unwrap().rx.push_back(rxbuf(true));
    assert!(radio.rx().unwrap().is_none());
    radio.clock-=std::time::Duration::from_micros(PPDU_REPORT_TIMEOUT_US);
    assert_eq!(radio.rx().unwrap().unwrap().rssi_dbm,0);
}
#[test]
fn frame_delivery_without_rssi_preserves_order_and_survives_retune() {
    let (mut radio, mock) = mock_phy();
    mock.0.lock().unwrap().rx.push_back(rxbuf(true));
    assert!(radio.rx().unwrap().is_none());
    radio.set_rx_rssi(false).unwrap();
    radio.set_channel_width(149, ChannelWidth::Bw80).unwrap();
    let mut burst = Vec::new();
    for seq in 0..64 {
        let mut packet = rxbuf(true);
        wire::put(&mut packet, 8, seq);
        burst.push(packet);
    }
    {
        let mut state = mock.0.lock().unwrap();
        assert_eq!(state.regs[&R_AX_PPDU_STAT] & B_AX_PPDU_STAT_RPT_EN, 0);
        state.rx.extend(burst);
    }
    assert_eq!(radio.rx().unwrap().unwrap().channel, 6);
    for seq in 0..64 {
        let f = radio.rx().unwrap().unwrap();
        assert_eq!((f.channel, f.tsf_us, f.rx_rate, f.rssi_dbm), (149, seq, Some(4), 0));
    }
    assert!(radio.rx().unwrap().is_none());
    radio.set_rx_rssi(true).unwrap();
    assert_ne!(mock.0.lock().unwrap().regs[&R_AX_PPDU_STAT] & B_AX_PPDU_STAT_RPT_EN, 0);
    mock.0.lock().unwrap().rx.push_back(rxbuf(true));
    assert!(radio.rx().unwrap().is_none());
}
#[test]
#[ignore = "requires 3574:6121 and beacon traffic on channel 44"]
fn live_rx_with_and_without_ppdu_reports() {
    use std::time::Duration;
    let mut radio = Rtl8832buPhy::open_ids(0x3574, 0x6121).unwrap();
    for enabled in [false, true] {
        radio.set_channel(6).unwrap();
        radio.set_rx_rssi(enabled).unwrap();
        let start = Instant::now();
        radio.set_channel_width(44, ChannelWidth::Bw80).unwrap();
        let tune = start.elapsed();
        assert_eq!(radio.io.read(R_AX_PPDU_STAT, 4).unwrap() & B_AX_PPDU_STAT_RPT_EN != 0, enabled);
        let mut beacons = 0;
        let mut with_rssi = 0;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            match radio.rx().unwrap() {
                Some(f) if f.channel == 44 && f.payload.first() == Some(&0x80) => {
                    beacons += 1;
                    with_rssi += usize::from(f.rssi_dbm != 0);
                }
                None => std::thread::sleep(Duration::from_millis(1)),
                _ => {}
            }
        }
        println!("RSSI enabled={enabled} Ch6/20 -> Ch44/80 tune={tune:?} beacons={beacons} with_rssi={with_rssi}");
        assert!(beacons > 0);
        assert_eq!(with_rssi > 0, enabled);
    }
}
#[test]
fn validation_preserves_channel_and_failed_programming_invalidates_it(){
    let (mut p,m)=mock_phy();
    assert!(p.set_channel_width(1,ChannelWidth::Bw80).is_err());p.health_check().unwrap();
    m.0.lock().unwrap().fail_write=Some(R_AX_WMAC_RFMOD);
    assert!(p.set_channel(44).is_err());assert!(matches!(p.tx(&frame(),TxRate::Ofdm6M),Err(PhyError::NotReady)));
    assert_eq!(m.0.lock().unwrap().regs[&R_AX_CTN_TXEN]&0x10f,0x10f);
    m.0.lock().unwrap().fail_write=None;p.set_channel(44).unwrap();p.health_check().unwrap();
    m.0.lock().unwrap().regs.insert(R_AX_PLATFORM_ENABLE,0);assert!(p.health_check().is_err());
}
#[test]
fn failed_firmware_submission_aborts_initialization(){
    let m=Mock::default();m.0.lock().unwrap().fail_send=true;
    assert!(Rtl8832buPhy::initialize(Box::new(m.clone()),1,firmware::CURRENT).is_err());
    let s=m.0.lock().unwrap();assert_eq!(s.starts,0);assert!(s.sent.is_empty());assert_ne!(s.regs[&R_AX_SYS_PW_CTRL]&B_AX_AFSM_WLSUS_EN,0);
}

#[test]
fn macid_zero_and_response_setup() {
    let (_radio,m)=mock_phy();
    let s=m.0.lock().unwrap();
    assert_ne!(s.regs[&R_AX_CMAC_FUNC_EN]&B_AX_TMAC_EN,0);
    assert_eq!(s.regs[&R_AX_CTN_TXEN]&0x10f,0x10f);
    assert_eq!(s.regs[&R_AX_PORT_CFG_P0]&0x1e0c,0x404);
    assert_eq!(s.regs[&R_AX_RX_FLTR_OPT]&1,0);
    assert_eq!(s.regs[&R_AX_TRXPTCL_RESP_0]&0x1f80ffff,0x110a);
    assert_eq!(s.regs[&R_AX_TRXPTCL_RRSR_CTL_0]&0xe00,0x800);
    let role=&s.sent[s.sent.len()-5..];
    let ids:Vec<_>=role.iter().map(|(pipe,b)| {assert_eq!(*pipe,2); wire::word(b,24)&0xffff}).collect();
    assert_eq!(ids,[0x825,0x421,0x21,0x19,0x215]);
    assert_ne!(wire::word(&role[0].1,28)&(1<<14),0);
    let cam=&role[3].1[32..];
    assert_eq!(&cam[22..28],&[0,0x25,0,0xff,0x94,0x73]);
    assert_eq!(cam[52],0xfd);
    assert_eq!(&cam[54..60],&cam[22..28]);
    let cctl=&role[4].1[32..];
    assert_eq!(wire::word(cctl,24),0x00430000);
    assert_eq!(wire::word(cctl,56),0xffff0000);
}

#[test]
fn ch149_targets_and_limit_pages(){
    let (mut radio,m)=mock_phy();
    radio.set_channel(149).unwrap();
    let s=m.0.lock().unwrap();
    assert_eq!(s.regs[&R_AX_PWR_BY_RATE_TABLE0],0x28282828);
    for r in [0x15804,0x15808,0x17804,0x17808]{
        assert_eq!(s.regs[&r]&0x07ffffff,(172<<18)|(312<<9));
    }
    assert_eq!(s.regs[&(R_AX_PWR_LMT_TABLE0+4)],0x000e000e);
    assert_eq!(s.regs[&(R_AX_PWR_LMT_TABLE0+44)],0x02080008);
    assert_eq!(s.regs[&R_AX_PWR_RU_LMT_TABLE0],13);
    assert_eq!(s.regs[&0xd36c],0);
    assert_eq!(s.regs[&0x14494]&(3<<24),0);
}

#[test]
fn ch149_factory_detector_offsets_on_both_paths(){
    let mut efuse=[0xff;2048];
    efuse[0x2d0]=27;
    let mut trims=[[0;8];2];
    trims[0][7]=2;
    trims[1][7] = -1;
    for (start,a,b) in [(0x210,-9i8,4i8),(0x23a,9,-2)] {
        efuse[start+28]=a as u8;
        efuse[start+29]=b as u8;
    }
    let detector=tssi::Tssi::from_efuse(&efuse,trims);
    let mut io=Mock::default();
    for (width,pa,pb) in [(ChannelWidth::Bw20,0x3f9,8),(ChannelWidth::Bw80,0,2)] {
        detector.configure(&mut io,Channel::new(149,width).unwrap(),true).unwrap();
        let s=io.0.lock().unwrap();
        for (base,target,thermal) in [(0x10000,pa,27),(0x12000,pb,32)] {
            assert_eq!((s.regs[&(base+0x5838)]>>12)&0x3ff,target);
            assert_eq!((s.regs[&(base+0x5810)]>>10)&63,thermal);
            assert_ne!(s.regs[&(base+0x5820)]&(1<<31),0);
        }
        assert_ne!(s.regs[&0x15c3c],0);
        assert_eq!(s.regs[&0x17c3c],0);
    }
}

#[test]
fn null_and_control_use_linux_queues(){
    for (fc,len,pipe,llc) in [(0x48,24,0,0),(0xc8,26,3,13),(0xd4,10,3,5)] {
        let mut packet=vec![0;len];
        packet[0]=fc;
        let (index,wd)=wire::tx(&packet,Rate::Standard(TxRate::Ofdm6M),Channel::new(6,ChannelWidth::Bw20).unwrap()).unwrap();
        assert_eq!(index,pipe);
        assert_eq!((wire::word(&wd,0)>>11)&31,llc);
    }
}

// Beacon and probe response IEs follow the same 12-byte fixed parameters.
fn ap_identity(frame: &[u8], subtype: u8, channel: u8) -> Option<([u8; 6], &[u8])> {
    if frame.first() != Some(&subtype) || frame.get(10..16)? != frame.get(16..22)?
        || frame[10] & 1 != 0 || frame.get(34)? & 3 != 1 {
        return None;
    }
    let bssid = frame[16..22].try_into().ok()?;
    let mut ssid = None;
    let mut ies = frame.get(36..)?;
    while !ies.is_empty() {
        let (&id, tail) = ies.split_first()?;
        let (&size, tail) = tail.split_first()?;
        let (value, rest) = tail.split_at_checked(usize::from(size))?;
        match id {
            0 if size <= 32 => ssid = Some(if value.iter().all(|v| *v == 0) { &[] } else { value }),
            3 | 61 if value.first() != Some(&channel) => return None,
            _ => {}
        }
        ies = rest;
    }
    Some((bssid, ssid?))
}

fn directed_probe(source: [u8; 6], bssid: [u8; 6], ssid: &[u8], channel: u8, seq: u16) -> Vec<u8> {
    let mut frame = vec![0x40, 0, 0, 0];
    frame.extend(bssid);
    frame.extend(source);
    frame.extend(bssid);
    frame.extend((seq << 4).to_le_bytes());
    frame.extend([0, ssid.len() as u8]);
    frame.extend(ssid);
    if channel <= 14 {
        frame.extend([1, 8, 2, 4, 11, 22, 12, 18, 24, 36, 50, 4, 48, 72, 96, 108]);
    } else {
        frame.extend([1, 8, 12, 18, 24, 36, 48, 72, 96, 108]);
    }
    frame
}

#[derive(Default, Debug)]
struct ProbeResult {
    responder: Option<[u8; 6]>,
    responses: usize,
    acks: usize,
}

fn measure_probes(radio: &mut Rtl8832buPhy, channel: u8, preferred: Option<[u8; 6]>) -> ProbeResult {
    use std::time::Duration;
    let mut targets = HashMap::new();
    let mut beacons = 0;
    let source = radio.mac_addr();
    let rate = if channel <= 14 { Rate::Cck1M } else { Rate::Standard(TxRate::Ofdm6M) };
    let start = Instant::now();
    let deadline = start + Duration::from_secs(3);
    let mut scan_seq = 0;
    while Instant::now() < deadline {
        if scan_seq < 2 && start.elapsed() >= Duration::from_secs(scan_seq.into()) {
            radio.tx_rate(&directed_probe(source, [0xff; 6], &[], channel, scan_seq), rate).unwrap();
            radio.io.flush_tx().unwrap();
            scan_seq += 1;
        }
        if let Some(f) = radio.rx().unwrap() {
            if f.channel != channel { continue; }
            let subtype = f.payload.first().copied().unwrap_or(0);
            beacons += usize::from(subtype == 0x80);
            if matches!(subtype, 0x50 | 0x80)
                && let Some((bssid, ssid)) = ap_identity(&f.payload, subtype, channel) {
                // The RX API returns zero when a PPDU has no RSSI report.
                let rssi = (f.rssi_dbm < 0).then_some(f.rssi_dbm);
                let peak = targets.entry((bssid, ssid.to_vec())).or_insert(rssi);
                *peak = (*peak).max(rssi);
            }
        } else { std::thread::sleep(Duration::from_millis(1)); }
    }
    let mut targets: Vec<_> = targets.into_iter().collect();
    targets.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut responses = 0;
    let mut auths = 0;
    let mut sent = 0u16;
    let mut retries = 0;
    let mut acks = 0;
    let mut responder = None;
    for ((bssid, ssid), peak) in targets.iter().filter(|((ap, _), _)| preferred.is_none_or(|p| p == *ap)).take(8) {
        println!("Ch{channel} target={bssid:02x?} beacon_rssi_dbm={peak:?} ssid_len={}", ssid.len());
        let attempts = if preferred.is_some() || channel == 44 { 8 } else { 4 };
        acks = 0;
        for _ in 0..attempts {
            sent += 1;
            // Hidden-SSID APs never answer a wildcard probe, so open-system
            // authentication (which carries no SSID) is their directed request.
            let request = if ssid.is_empty() { open_auth(source, *bssid, sent + 2) }
                else { directed_probe(source, *bssid, ssid, channel, sent + 2) };
            radio.tx_rate(&request, rate).unwrap();
            radio.io.flush_tx().unwrap();
            let deadline = Instant::now() + Duration::from_millis(250);
            while Instant::now() < deadline {
                if let Some(f) = radio.rx().unwrap() {
                    if f.channel != channel || f.payload.get(4..10) != Some(&source) { continue; }
                    if f.payload.first() == Some(&0xd4) { acks += 1; }
                    if !ssid.is_empty() && let Some((ap, name)) = ap_identity(&f.payload, 0x50, channel)
                        && ap == *bssid && name == ssid {
                        responses += 1;
                        retries += usize::from(f.payload[1] & 8 != 0);
                    }
                    if ssid.is_empty() && f.payload.get(16..22) == Some(bssid)
                        && f.payload.get(10..16) == Some(bssid) && f.payload[0] == 0xb0
                        && f.payload.get(24..30) == Some(&[0, 0, 2, 0, 0, 0]) {
                        auths += 1;
                        retries += usize::from(f.payload[1] & 8 != 0);
                    }
                } else { std::thread::sleep(Duration::from_millis(1)); }
            }
            if responses + auths > 0 {
                responder = Some(*bssid);
                if acks > 0 { break; }
            }
        }
        if responses + auths > 0 { break; }
    }
    println!("Ch{channel} {:?} mac={source:02x?} responder={responder:02x?} directed_requests={sent} beacons={beacons} eligible_aps={} directed_probe_responses={responses} hidden_ap_auth_responses={auths} retries={retries} acks_to_local={acks}", radio.channel.unwrap().width, targets.len());
    ProbeResult { responder, responses: responses + auths, acks }
}

fn open_auth(source: [u8; 6], bssid: [u8; 6], seq: u16) -> Vec<u8> {
    let mut frame = vec![0xb0, 0, 0, 0];
    frame.extend(bssid);
    frame.extend(source);
    frame.extend(bssid);
    frame.extend((seq << 4).to_le_bytes());
    frame.extend([0, 0, 1, 0, 0, 0]);
    frame
}

#[test]
fn directed_probes_use_the_advertised_bssid_ssid_and_band_rates() {
    let src = [2, 0, 1, 2, 3, 4];
    let bssid = [2, 5, 6, 7, 8, 9];
    let mut beacon = vec![0; 36];
    beacon[0] = 0x80;
    beacon[10..16].copy_from_slice(&bssid);
    beacon[16..22].copy_from_slice(&bssid);
    beacon[34] = 1;
    beacon.extend([0, 3, 0xff, 0, 1, 61, 1, 36]);
    let (ap, ssid) = ap_identity(&beacon, 0x80, 36).unwrap();
    assert_eq!(ap_identity(&beacon, 0x80, 44), None);
    assert_eq!(ap_identity(&beacon[..beacon.len()-1], 0x80, 36), None);
    for ch in [36, 6] {
        let req = directed_probe(src, ap, ssid, ch, 0x123);
        assert_eq!((&req[4..10], &req[10..16], &req[16..22]), (&bssid[..], &src[..], &bssid[..]));
        assert_eq!(&req[22..29], &[0x30, 0x12, 0, 3, 0xff, 0, 1]);
        assert_eq!(req[31], if ch == 6 { 2 } else { 12 });
    }
}

#[test]
fn cck_tuning_and_basic_rate_follow_the_primary_channel() {
    let (mut radio, mock) = mock_phy();
    for (ch, width, barker, cck, first_tap) in [
        (1, ChannelWidth::Bw20, 0x1cfea, 0x27de3, 0x3d23ff),
        (14, ChannelWidth::Bw20, 0x1ddc4, 0x290ed, 0x3b13ff),
        (6, ChannelWidth::Bw40, 0x1d4b9, 0x2847f, 0x3d23ff),
    ] {
        radio.set_channel_width(ch, width).unwrap();
        radio.tx_rate(&frame(), Rate::Cck1M).unwrap();
        let state = mock.0.lock().unwrap();
        assert_eq!(state.regs[&(phy::BB + R_RXSCOBC)] & B_RXSCO_TH, barker);
        assert_eq!(state.regs[&(phy::BB + R_RXSCOCCK)] & B_RXSCO_TH, cck);
        assert_eq!(state.regs[&(phy::BB + R_TXFIR0)] & 0xffffff, first_tap);
        assert_eq!(wire::word(&state.sent.last().unwrap().1, 24), 0x40000400);
    }
    radio.set_channel(36).unwrap();
    assert!(radio.tx_rate(&frame(), Rate::Cck1M).is_err());
}

#[test]
#[ignore = "requires 3574:6121 and responding APs on both bands"]
fn live_tx_path_counters() {
    use std::time::Duration;
    let mut radio = Rtl8832buPhy::open_ids(0x3574, 0x6121).unwrap();
    let io = radio.io.as_mut();
    let deadline = Instant::now() + Duration::from_millis(100);
    let mut completed = BTreeSet::new();
    while Instant::now() < deadline {
        if let Some(bytes) = io.receive().unwrap() {
            let wd = wire::word(bytes, 0);
            if (wd >> 24) & 15 == 10 {
                let offset = if wd >> 31 != 0 {32} else {16}
                    + (((wd >> 14) & 3) * 2 + ((wd >> 28) & 7) * 8) as usize;
                if let Some(body) = bytes.get(offset..offset + 12)
                    && wire::word(body, 0) & 0xffff == 0x0101 {
                    let ack = wire::word(body, 8);
                    if ack & 3 == 1 && (ack >> 16) & 255 == 0 {
                        completed.insert(((ack >> 2) & 63, (ack >> 8) & 255));
                    }
                    println!("H2C done class={} func={} seq={} return={}",
                             (ack >> 2) & 63, (ack >> 8) & 255, ack >> 24, (ack >> 16) & 255);
                }
            }
        } else { std::thread::sleep(Duration::from_millis(1)); }
    }
    assert!(completed.is_superset(&BTreeSet::from([(8,4), (8,0), (6,0), (5,2)])));
    for addr in [0x04, 0x05] {
        io.write(R_AX_WLAN_XTAL_SI_CTRL, 4, (1 << 31) | (1 << 24) | addr).unwrap();
        let value = io.poll(R_AX_WLAN_XTAL_SI_CTRL, 1 << 31, 0, 50).unwrap();
        println!("XTAL SI {addr:#x}: {:#x}", (value >> 8) & 255);
    }
    for (name, base, words) in [
        ("CCTL", 0x1884_0000, 8), ("DCTL", 0x1880_0000, 4),
        ("ADDR_CAM", 0x1885_0000, 10), ("BSSID_CAM", 0x1885_3000, 2),
    ] {
        io.write(R_AX_FILTER_MODEL_ADDR, 4, base).unwrap();
        let values: Vec<_> = (0..words).map(|i| io.read(R_AX_INDIR_ACCESS_ENTRY + 4*i, 4).unwrap()).collect();
        println!("MACID 0 {name}: {values:08x?}");
        if name == "CCTL" { assert_eq!(values[5] & 0x0fff_0000, 0x0043_0000); }
    }
    let mut probe = vec![0x40, 0, 0, 0];
    probe.extend([0xff; 6]);
    probe.extend(radio.mac_addr());
    probe.extend([0xff; 6]);
    probe.extend([0, 0, 0, 0, 1, 8, 0x8c, 18, 0x98, 36, 0xb0, 72, 96, 108]);
    let mut data = probe[..24].to_vec();
    data[0] = 8;
    data[16..22].copy_from_slice(&[0, 0x25, 0, 0xff, 0x94, 0x73]);
    data.extend([0xaa, 0xaa, 3, 0, 0, 0, 0x88, 0xb5]);
    data.extend(b"WinDrop radio test");

    let mut band_responses = [0; 2];
    let factory = radio.mac_addr();
    use std::hash::{BuildHasher, RandomState};
    let bytes = RandomState::new().hash_one(factory).to_le_bytes();
    let mut local: [u8; 6] = bytes[..6].try_into().unwrap();
    local[0] = (local[0] | 2) & 0xfe;
    if local == factory { local[5] ^= 1; }
    for ch in [36, 44] {
        let mut preferred = None;
        for (width, source) in [(ChannelWidth::Bw20, factory), (ChannelWidth::Bw80, factory),
                                (ChannelWidth::Bw80, local), (ChannelWidth::Bw20, local)] {
            radio.set_channel_width(ch, width).unwrap();
            if source != radio.mac_addr() { radio.set_mac_addr(source).unwrap(); }
            let io = radio.io.as_mut();
            io.write(R_AX_FILTER_MODEL_ADDR, 4, 0x1885_0000).unwrap();
            io.poll(R_AX_INDIR_ACCESS_ENTRY + 8, u32::MAX, u32::from_le_bytes(source[..4].try_into().unwrap()), 100).unwrap();
            io.poll(R_AX_INDIR_ACCESS_ENTRY + 12, 0xffff, u16::from_le_bytes(source[4..].try_into().unwrap()).into(), 100).unwrap();
            assert_eq!(io.read(R_AX_INDIR_ACCESS_ENTRY, 4).unwrap() & 1, 1); // valid
            assert_eq!(io.read(R_AX_INDIR_ACCESS_ENTRY + 24, 4).unwrap() & 0x7ff, 0); // MACID and port
            let sc = io.read(R_AX_TX_SUB_CARRIER_VALUE, 4).unwrap();
            let rf = phy::read_rf(io, 0, RR_CFGCH).unwrap();
            println!("Ch{ch} {width:?} CAM SMA={source:02x?} TX_SUB_CARRIER={sc:#x} RF_CFGCH={rf:#x}");
            let (center, rf_bw, txsc) = match (ch, width) {
                (36, ChannelWidth::Bw80) => (42, 1, 0xa4),
                (44, ChannelWidth::Bw80) => (42, 1, 0x91),
                _ => (u32::from(ch), 3, 0),
            };
            assert_eq!((rf & RR_CFGCH_CH, (rf & RR_CFGCH_BW) >> 10, sc), (center, rf_bw, txsc));
            let observed = measure_probes(&mut radio, ch, preferred);
            if ch == 36 {
                assert!(observed.responses > 0, "Ch{ch} {width:?} {source:02x?}: {observed:?}");
                if source == local {
                    assert!(observed.acks > 0, "Ch{ch} randomized MAC: {observed:?}");
                }
            }
            preferred = preferred.or(observed.responder);
        }
        radio.set_mac_addr(factory).unwrap();
    }
    for (ch, width) in [(36, ChannelWidth::Bw20), (44, ChannelWidth::Bw20), (149, ChannelWidth::Bw20), (6, ChannelWidth::Bw20), (1, ChannelWidth::Bw20), (11, ChannelWidth::Bw20), (149, ChannelWidth::Bw80)] {
        radio.set_channel_width(ch, width).unwrap();
        println!("Ch{ch} tuned {width:?}");
        band_responses[usize::from(ch > 14)] += measure_probes(&mut radio, ch, None).responses;
        let io = radio.io.as_mut();
        for path in 0..2 {
            let rf = phy::read_rf(io, path, RR_CFGCH).unwrap();
            let tssi = io.read(phy::BB + 0x5820 + path*0x2000, 4).unwrap();
            let bias = phy::read_rf(io, path, RR_BIASA).unwrap();
            println!("Ch{ch} path {path} RF_CFGCH={rf:#x} PA_BIAS={bias:#x} TSSI_CTRL={tssi:#x}");
        }
        let limit_page = io.read(R_AX_PWR_LMT_TABLE0 + 4, 4).unwrap();
        let limit_dbm = f32::from(limit_page as i8) / 2.0;
        println!("Ch{ch} by-rate={:#x} OFDM limit page={limit_page:#x} 1T non-BF={limit_dbm} dBm port={:#x}",
                 io.read(R_AX_PWR_BY_RATE_TABLE0, 4).unwrap(), io.read(R_AX_PORT_CFG_P0, 4).unwrap());
        // WMAC TX counter selector 2 counts legacy OFDM PPDUs on band 0.
        io.update(0xcae0, 2, 15, 2).unwrap();
        io.delay(1000);
        let snapshot = |io: &mut dyn Io| {
            let ppdu = (io.read(0xcae0, 4).unwrap() >> 16) as u16;
            let bb = io.read(phy::BB + 0x1a40, 4).unwrap() as u16;
            let dma_mpdu = io.read(0xca20, 4).unwrap();
            let errors = [0x8c3c, 0x903c, 0x8524, 0xc164].map(|addr| io.read(addr, 4).unwrap());
            (ppdu, bb, dma_mpdu, errors)
        };
        for (label, count, rate) in [("idle", 0u16, TxRate::Ofdm6M),
                                     ("data", 16, TxRate::Ofdm24M), ("probe", 16, TxRate::Ofdm6M)] {
            let packet = if label == "data" { &mut data } else { &mut probe };
            let before = snapshot(radio.io.as_mut());
            for seq in 0..count {
                packet[22..24].copy_from_slice(&(seq << 4).to_le_bytes());
                radio.tx(packet, rate).unwrap();
            }
            radio.io.flush_tx().unwrap();
            std::thread::sleep(Duration::from_millis(80));
            let after = snapshot(radio.io.as_mut());
            println!("Ch{ch} {label} {count} (PPDU,BB,MACTX,[WDE,PLE,DMAC,CMAC]): {before:08x?} -> {after:08x?}");
            assert_eq!(before.3, [0; 4]);
            assert_eq!(after.3, [0; 4]);
            for (a, b) in [(before.0, after.0), (before.1, after.1)] {
                assert!(b.wrapping_sub(a) >= count);
            }
            for shift in [16, 24] {
                let delta = ((after.2 >> shift) as u8).wrapping_sub((before.2 >> shift) as u8);
                assert!(u16::from(delta) >= count);
            }
        }
        let io = radio.io.as_mut();
        let grants = mac::read_lte(io, 0x38).unwrap();
        let status = mac::read_lte(io, 0x54).unwrap();
        println!("Ch{ch} LTE grant config={grants:#010x} status={status:#010x}");
        assert_eq!(grants, if ch > 14 { 0x33003300 } else { 0 });
        for (name, addr) in [("WL_OWNER",0x70),("PTA",0xda20),("MAC_SEL",0x109a4),
                             ("TXAGC_A",0x11c60),("TXAGC_B",0x13c60),("TSSI_CW_A",0x11c18),
                             ("TSSI_CW_B",0x13c18),("TXPWR_A",0x11c78),("TXPWR_B",0x13c78)] {
            println!("Ch{ch} {name}={:#010x}",io.read(addr,4).unwrap());
        }
    }
    assert!(band_responses.iter().all(|&n| n > 0), "directed responses [2.4 GHz, 5 GHz]={band_responses:?}");
}

#[test]
#[ignore]
fn temporary_passive_survey() {
    use std::time::Duration;
    let mut radio = Rtl8832buPhy::open_ids(0x3574, 0x6121).unwrap();
    let source = radio.mac_addr();
    let mut advertised = BTreeSet::new();
    for ch in [1, 11, 165, 36, 44, 149, 6] {
        radio.set_channel(ch).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Some(f) = radio.rx().unwrap() {
                if let Some((_, ssid)) = ap_identity(&f.payload, 0x80, ch) && !ssid.is_empty() {
                    advertised.insert(ssid.to_vec());
                }
            } else { std::thread::sleep(Duration::from_millis(1)); }
        }
        if ![36, 44, 149, 6].contains(&ch) { continue; }
        let mut seq = 0;
        for name in &advertised {
            for _ in 0..2 {
                seq += 1;
                let req = directed_probe(source, [0xff; 6], name, ch, seq);
                radio.tx(&req, TxRate::Ofdm6M).unwrap();
                radio.io.flush_tx().unwrap();
                let stop = Instant::now() + Duration::from_millis(300);
                while Instant::now() < stop {
                    if let Some(f) = radio.rx().unwrap() {
                        if f.payload.get(4..10) == Some(&source) && let Some((ap, ssid)) = ap_identity(&f.payload, 0x50, ch)
                            && ssid == name {
                            println!("ESS response Ch{ch} ap={ap:02x?} ssid_len={}", name.len());
                        }
                    } else { std::thread::sleep(Duration::from_millis(1)); }
                }
            }
        }
        println!("ESS scan Ch{ch} public_ssids={} requests={seq}", advertised.len());
    }
}

#[test]
fn usb_support_ability_matches_vendor_decode_and_never_writes() {
    use crate::usb::{UsbSupportAbility as A, usb_support_ability};
    assert_eq!((A::ForceUsb2 as u32, A::ForceUsb3 as u32, A::Switch as u32), (0, 1, 2));
    assert_eq!((R_AX_PAD_CTRL2, B_AX_USB3_USB2_TRANSITION), (0xc4, 1 << 20));
    for (host, pad, want) in [
        (B_AX_R_USBIO_MODE, 0, A::ForceUsb3),
        (B_AX_R_USBIO_MODE, B_AX_USB3_USB2_TRANSITION, A::Switch),
        (B_AX_R_FORCE_U3MAC_HS_MODE, 0, A::ForceUsb2),
        // The forced high-speed strap wins over an armed transition.
        (B_AX_R_FORCE_U3MAC_HS_MODE | B_AX_R_USBIO_MODE, B_AX_USB3_USB2_TRANSITION, A::ForceUsb2),
        (!B_AX_R_FORCE_U3MAC_HS_MODE & 0x7fff_ffff, !B_AX_USB3_USB2_TRANSITION, A::ForceUsb3),
    ] {
        let mut m = Mock::default();
        {
            let mut s = m.0.lock().unwrap();
            s.regs.insert(R_AX_USB_HOST_REQUEST_2, host);
            s.regs.insert(R_AX_PAD_CTRL2, pad);
        }
        assert_eq!(usb_support_ability(&mut m).unwrap(), want, "{host:#x} {pad:#x}");
        let s = m.0.lock().unwrap();
        assert_eq!((s.regs[&R_AX_USB_HOST_REQUEST_2], s.regs[&R_AX_PAD_CTRL2]), (host, pad));
        assert!(s.sent.is_empty());
    }
    for dead in [u32::MAX, 0xdead_beef] {
        let mut m = Mock::default();
        m.0.lock().unwrap().regs.insert(R_AX_PAD_CTRL2, dead);
        assert!(matches!(usb_support_ability(&mut m), Err(PhyError::NotReady)));
    }
    let (mut p, _m) = mock_phy();
    p.usb_support_ability().unwrap();
}

#[test]
fn ba_capability_requires_opt_in() {
    // Give each case its own environment so parallel tests never observe a changed flag.
    const CHILD: &str = "WINDROP_RTL8832_TEST_BA_CAPABILITY";
    const FLAG: &str = "WINDROP_RTL8832_HW_BA";
    if let Ok(expected) = std::env::var(CHILD) {
        assert_eq!(mock_phy().0.capabilities().supports_hw_ba, expected == "on");
        return;
    }
    for expected in ["off", "on"] {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "tests::ba_capability_requires_opt_in"]).env(CHILD, expected);
        if expected == "off" { cmd.env_remove(FLAG); } else { cmd.env(FLAG, "0"); }
        assert!(cmd.status().unwrap().success());
    }
}

#[test]
fn ba_start_stop_wire_and_peer_binding() {
    let (mut radio, mock) = mock_phy();
    radio.hw_ba = true;
    let peer = [2, 3, 4, 5, 6, 7];
    radio.seq = 10;
    mock.0.lock().unwrap().sent.clear();
    radio.start_rx_ba(peer, 5, 0xabc, 65, true).unwrap();
    radio.start_rx_ba(peer, 7, 0xfff, 64, false).unwrap();
    radio.stop_rx_ba(peer, 7).unwrap();
    radio.stop_rx_ba(peer, 5).unwrap();
    radio.stop_rx_ba(peer, 5).unwrap();

    let state = mock.0.lock().unwrap();
    assert_eq!(state.regs[&R_AX_RESPBA_CAM_CTRL] & 7, 4);
    let packets = &state.sent;
    assert_eq!(packets.len(), 8);
    assert!(packets.iter().all(|(pipe, _)| *pipe == usb::H2C_PIPE));
    assert_eq!(&packets[0].1[32..], &[1, 0x80, 0, 0]); // role create
    let cam = &packets[1].1[32..];
    assert_eq!((cam[4], cam[32], cam[8]), (1, 1, 3));
    assert_eq!(&cam[16..22], &radio.mac);
    assert_eq!(&cam[22..28], &peer);
    // Complete H2C headers and V0 bodies, after the 24-byte USB TX descriptor.
    assert_eq!(&packets[2].1[24..], &[0x31,0,0,12,16,0xc0,0,0,0x53,1,0xc4,0xab,0,0,0,0]);
    assert_eq!(&packets[3].1[24..], &[0x31,0,0,13,16,0x80,0,0,0x77,1,0xf0,0xff,0,0,0,0]);
    assert_eq!(&packets[4].1[24..], &[0x31,0,0,14,16,0x80,0,0,4,1,0,0,0,0,0,0]);
    assert_eq!(&packets[5].1[24..], &[0x31,0,0,15,16,0x80,0,0,0,1,0,0,0,0,0,0]);
    assert_eq!(packets[6].1[40] & 1, 0);
    assert_eq!(&packets[7].1[32..], &[1, 0x84, 0, 0]); // role remove
}

#[test]
fn ba_full_table_reuse_and_drop() {
    let (mut radio, mock) = mock_phy();
    radio.hw_ba = true;
    let a = [2; 6];
    let b = [4; 6];
    let c = [6; 6];
    radio.start_rx_ba(a, 0, 0, 1, false).unwrap();
    radio.start_rx_ba(b, 0, 8, 64, false).unwrap();
    mock.0.lock().unwrap().sent.clear();
    assert!(radio.start_rx_ba(c, 0, 1, 64, false).is_err());
    radio.stop_rx_ba(c, 0).unwrap();
    assert!(mock.0.lock().unwrap().sent.is_empty());
    radio.start_rx_ba(b, 0, 1, 256, false).unwrap();
    assert_eq!(&mock.0.lock().unwrap().sent[0].1[32..], &[7,2,0x14,0,0,0,0,0]);
    radio.stop_rx_ba(a, 0).unwrap();
    radio.start_rx_ba(c, 0, 1, 64, false).unwrap();
    assert_eq!(&mock.0.lock().unwrap().sent.last().unwrap().1[32..], &[3,1,0x10,0,0,0,0,0]);
    mock.0.lock().unwrap().sent.clear();
    drop(radio);
    let state = mock.0.lock().unwrap();
    assert_eq!(state.sent.len(), 6);
    for (i, group) in state.sent.as_chunks::<3>().0.iter().enumerate() {
        assert_eq!(&group[0].1[32..], &[(i*4) as u8, i as u8+1, 0,0,0,0,0,0]);
        assert_eq!(group[1].1[40] & 1, 0);
        assert_eq!(&group[2].1[32..], &[i as u8+1, 0x84, 0, 0]);
    }
}

#[test]
fn ba_rejects_invalid_requests_and_retries_failed_teardown() {
    let (mut radio, mock) = mock_phy();
    radio.hw_ba = true;
    let peer = [2; 6];
    mock.0.lock().unwrap().sent.clear();
    for (addr, tid, ssn, window) in [([0;6],0,0,1), ([1;6],0,0,1), (peer,16,0,1),
        (peer,0,4096,1), (peer,0,0,0), (peer,0,0,257)] {
        assert!(radio.start_rx_ba(addr, tid, ssn, window, false).is_err());
    }
    assert!(mock.0.lock().unwrap().sent.is_empty());
    radio.start_rx_ba(peer, 3, 4, 32, false).unwrap();
    mock.0.lock().unwrap().fail_send = true;
    assert!(radio.stop_rx_ba(peer, 3).is_err());
    assert!(radio.start_rx_ba(peer, 4, 4, 32, false).is_err());
    mock.0.lock().unwrap().fail_send = false;
    radio.stop_rx_ba(peer, 3).unwrap();
    assert!(radio.ba.iter().all(Option::is_none));
}

#[test]
fn radio_phy_conformance_with_and_without_hardware_block_ack() {
    for hw_ba in [false, true] {
        let (mut radio, mock) = mock_phy();
        radio.hw_ba = hw_ba;
        mock.0.lock().unwrap().sent.clear();
        radio_phy::conformance::assert_driver_conformance(&mut radio);
        assert!(radio.ba.iter().all(Option::is_none));
        // Without the opt-in, the rejected ADDBA must not reach the BA CAM (H2C class 1, function 0x0c).
        let ba_cam = mock.0.lock().unwrap().sent.iter()
            .filter(|(pipe, packet)| *pipe == usb::H2C_PIPE && packet.len() == 40 && packet[24..26] == [0x31, 0])
            .count();
        assert_eq!(ba_cam > 0, hw_ba);
    }
}

#[test]
fn unadvertised_block_ack_is_unsupported_and_sends_nothing() {
    let (mut radio, mock) = mock_phy();
    radio.hw_ba = false;
    mock.0.lock().unwrap().sent.clear();
    assert!(matches!(radio.start_rx_ba([2, 3, 4, 5, 6, 7], 0, 0, 64, false), Err(PhyError::Unsupported)));
    radio.stop_rx_ba([2, 3, 4, 5, 6, 7], 0).unwrap();
    assert!(mock.0.lock().unwrap().sent.is_empty());
    assert!(radio.ba.iter().all(Option::is_none) && !radio.ba_initialized);
}
