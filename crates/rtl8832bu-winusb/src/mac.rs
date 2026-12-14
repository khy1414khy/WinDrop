//! USB HCI, DLE page allocation, CPU boot, and monitor MAC. Linux rtw89/mac.c.
use crate::{regs::*,usb::Io,Result,error,firmware,wire::put};

pub(crate) struct Board {
    pub rfe:u8, pub xtal_k:u8, pub addr:[u8;6], pub trims:crate::txpower::Trims, pub tssi:crate::tssi::Tssi,
}
pub(crate) fn board(io:&mut dyn Io)->Result<Board>{
    io.update(R_AX_PMC_DBG_CTRL2,1,B_AX_SYSON_DIS_PMCR_AX_WRMSK,B_AX_SYSON_DIS_PMCR_AX_WRMSK)?;
    io.update(R_AX_SYS_ISO_CTRL,2,B_AX_PWC_EV2EF_B14,B_AX_PWC_EV2EF_B14)?;
    io.delay(1000);
    io.update(R_AX_SYS_ISO_CTRL,2,B_AX_PWC_EV2EF_B15,B_AX_PWC_EV2EF_B15)?;
    io.update(R_AX_SYS_ISO_CTRL,2,B_AX_ISO_EB2CORE,0)?;
    let result=(||{
        let mut byte=|offset:u32|->Result<u8>{
            io.write(R_AX_EFUSE_CTRL,4,offset<<B_AX_EF_ADDR_MASK.trailing_zeros())?;
            Ok(io.poll(R_AX_EFUSE_CTRL,B_AX_EF_RDY,B_AX_EF_RDY,1000)? as u8)
        };
        if [byte(0x5ec)?,byte(0x5ed)?]!=[255;2]{return Err(error("firmware key selection required by device OTP"))}
        let mut logical=[255u8;2048];
        let mut pos=4;
        while pos+1<1212{
            let a=byte(pos)?;
            if a==255{break}
            let b=byte(pos+1)?;
            if b==255{break}
            let start=usize::from((a&15)<<4 | b>>4)*8;
            pos+=2;
            for w in 0..4{
                if b & (1<<w)==0{
                    if pos+1>=1212{return Err(error("truncated physical efuse word"))}
                    logical[start+2*w]=byte(pos)?;
                    logical[start+2*w+1]=byte(pos+1)?; pos+=2;
                }
            }
        }
        let trims=crate::txpower::Trims {
            thermal:[byte(0x5df)?,byte(0x5dc)?], pa_bias:[byte(0x5de)?,byte(0x5db)?],
        };
        let mut trim=[[0;8];2];
        for (path,start) in [0x5d6,0x5ab].into_iter().enumerate() {
            for (i,v) in trim[path].iter_mut().enumerate() {*v=byte(start-i as u32)? as i8;}
        }
        Ok(Board{rfe:logical[0x2ca],xtal_k:logical[0x2b9],addr:logical[0x488..0x48e].try_into().unwrap(),
                 trims,tssi:crate::tssi::Tssi::from_efuse(&logical,trim)})
    })();
    io.update(R_AX_SYS_ISO_CTRL,2,B_AX_ISO_EB2CORE,B_AX_ISO_EB2CORE)?;
    io.update(R_AX_SYS_ISO_CTRL,2,B_AX_PWC_EV2EF_B15,0)?;
    io.delay(1000);
    io.update(R_AX_SYS_ISO_CTRL,2,B_AX_PWC_EV2EF_B14,0)?;
    io.update(R_AX_PMC_DBG_CTRL2,1,B_AX_SYSON_DIS_PMCR_AX_WRMSK,0)?;
    result
}
fn pages(io:&mut dyn Io,download:bool)->Result<()>{
    let engines=B_AX_DLE_WDE_EN|B_AX_DLE_PLE_EN;
    let clocks=B_AX_DLE_WDE_CLK_EN|B_AX_DLE_PLE_CLK_EN;
    io.update(R_AX_DMAC_FUNC_EN,4,engines,0)?;
    io.update(R_AX_DMAC_CLK_EN,4,clocks,clocks)?;
    let (wde,ple,bound)=if download{(0,64,8)}else{(162,632,2)};
    io.update(R_AX_WDE_PKTBUF_CFG,4,B_AX_WDE_START_BOUND_MASK|B_AX_WDE_FREE_PAGE_NUM_MASK|B_AX_WDE_PAGE_SEL_MASK,wde<<16)?;
    io.update(R_AX_PLE_PKTBUF_CFG,4,B_AX_PLE_START_BOUND_MASK|B_AX_PLE_FREE_PAGE_NUM_MASK|B_AX_PLE_PAGE_SEL_MASK,ple<<16|bound<<8|1)?;
    let wq=if download{[0,2,0,0]}else{[152,2,0,8]};
    for (index,min) in [0,1,3,4].into_iter().zip(wq){let max=if download{0}else{min};io.write(R_AX_WDE_QTA0_CFG+4*index,4,min|(max<<16))?;}
    let (min,max)=if download{
        let q=[0,0,16,48,0,0,0,0,0,0,0];(q,q)
    }else{([286,0,16,48,4,13,178,0,32,14,8],[286,0,32,48,37,13,211,0,65,14,24])};
    for (i,(lo,hi)) in min.into_iter().zip(max).enumerate(){io.write(R_AX_PLE_QTA0_CFG+4*i as u32,4,lo|(hi<<16))?;}
    io.update(R_AX_DMAC_FUNC_EN,4,engines,engines)?;
    for reg in [R_AX_WDE_INI_STATUS,R_AX_PLE_INI_STATUS]{io.poll(reg,3,3,50)?;}
    let fc=B_AX_HCI_FC_EN|B_AX_HCI_FC_CH12_EN;
    io.update(R_AX_HCI_FC_CTRL,4,fc,0)?;
    io.write(R_AX_CH_PAGE_CTRL,4,32<<16 | if download{0}else{9})?;
    io.field(R_AX_HCI_FC_CTRL,B_AX_HCI_FC_CH12_FULL_COND_MASK,1)?;
    if !download{
        for ch in 0..12 {let val=if matches!(ch,0..=3|8|9){(152<<16)|18}else{0};io.write(R_AX_ACH0_PAGE_CTRL+4*ch,4,val)?;}
        io.write(R_AX_PUB_PAGE_CTRL1,4,152)?;
        io.write(R_AX_PUB_PAGE_CTRL2,4,152)?;
        io.write(R_AX_WP_PAGE_CTRL1,4,24<<16|64)?;
        io.write(R_AX_WP_PAGE_CTRL2,4,0)?;
        for mask in [B_AX_HCI_FC_MODE_MASK,B_AX_HCI_FC_WD_FULL_COND_MASK,B_AX_HCI_FC_WP_CH07_FULL_COND_MASK,B_AX_HCI_FC_WP_CH811_FULL_COND_MASK]{io.field(R_AX_HCI_FC_CTRL,mask,1)?;}
    }
    io.update(R_AX_HCI_FC_CTRL,4,fc,if download{B_AX_HCI_FC_CH12_EN}else{fc})
}
pub(crate) fn boot(io:&mut dyn Io,fw:&firmware::Firmware<'_>)->Result<()>{
    let dma=B_AX_HCI_RXDMA_EN|B_AX_HCI_TXDMA_EN;
    io.update(R_AX_HCI_FUNC_EN,4,dma,dma)?;
    io.write(R_AX_DMAC_FUNC_EN,4,B_AX_MAC_FUNC_EN|B_AX_DMAC_FUNC_EN|B_AX_DISPATCHER_EN|B_AX_PKT_BUF_EN)?;
    io.write(R_AX_DMAC_CLK_EN,4,B_AX_DISPATCHER_CLK_EN)?;
    pages(io,true)?;
    io.update(R_AX_USB_HOST_REQUEST_2,4,B_AX_R_USBIO_MODE,B_AX_R_USBIO_MODE)?;
    io.update(R_AX_USB_WLAN0_1,4,B_AX_USBRX_RST|B_AX_USBTX_RST,0)?;
    io.update(R_AX_HCI_FUNC_EN,4,dma,0)?;
    io.update(R_AX_HCI_FUNC_EN,4,dma,dma)?;
    let paths=B_AX_WCPU_FWDL_EN|B_AX_H2C_PATH_RDY|B_AX_FWDL_PATH_RDY;
    io.update(R_AX_PLATFORM_ENABLE,4,B_AX_WCPU_EN,0)?;
    io.update(R_AX_WCPU_FW_CTRL,4,paths,0)?;
    io.update(R_AX_SYS_CLK_CTRL,4,B_AX_CPU_CLK_EN,0)?;
    for bit in [B_AX_APB_WRAP_EN,B_AX_PLATFORM_EN]{
        io.update(R_AX_PLATFORM_ENABLE,4,bit,0)?;io.update(R_AX_PLATFORM_ENABLE,4,bit,bit)?;
    }
    for reg in [R_AX_UDM1,R_AX_UDM2,R_AX_HALT_H2C_CTRL,R_AX_HALT_C2H_CTRL,R_AX_HALT_H2C,R_AX_HALT_C2H]{io.write(reg,4,0)?;}
    io.update(R_AX_SYS_CLK_CTRL,4,B_AX_CPU_CLK_EN,B_AX_CPU_CLK_EN)?;
    io.update(R_AX_WCPU_FW_CTRL,4,paths|B_AX_WCPU_FWDL_STS_MASK,B_AX_WCPU_FWDL_EN)?;
    io.field(R_AX_SEC_CTRL,B_AX_SEC_IDMEM_SIZE_CONFIG_MASK,2)?;
    io.update(R_AX_BOOT_REASON,2,B_AX_BOOT_REASON_MASK,0)?;
    io.update(R_AX_PLATFORM_ENABLE,4,B_AX_WCPU_EN,B_AX_WCPU_EN)?;
    fw.download(io)
}
pub(crate) fn monitor(io:&mut dyn Io,speed:u8)->Result<()>{
    let functions=B_AX_MAC_FUNC_EN|B_AX_DMAC_FUNC_EN|B_AX_MAC_SEC_EN|B_AX_DISPATCHER_EN|B_AX_DLE_CPUIO_EN|B_AX_PKT_IN_EN|B_AX_DMAC_TBL_EN|B_AX_PKT_BUF_EN|B_AX_STA_SCH_EN|B_AX_TXPKT_CTRL_EN|B_AX_WD_RLS_EN|B_AX_MPDU_PROC_EN|B_AX_DMAC_CRPRT;
    io.write(R_AX_DMAC_FUNC_EN,4,functions)?;
    io.write(R_AX_DMAC_CLK_EN,4,B_AX_MAC_SEC_CLK_EN|B_AX_DISPATCHER_CLK_EN|B_AX_DLE_CPUIO_CLK_EN|B_AX_PKT_IN_CLK_EN|B_AX_STA_SCH_CLK_EN|B_AX_TXPKT_CTRL_CLK_EN|B_AX_WD_RLS_CLK_EN|B_AX_BBRPT_CLK_EN)?;
    pages(io,false)?;
    // USB descriptors use store-and-forward. Match set_host_rpr_ax() on release as well.
    io.field(R_AX_WDRLS_CFG, 3, 1)?;
    io.field(R_AX_RLSRPT0_CFG0, 0x0f00_0000, 0)?;
    io.update(R_AX_RLSRPT0_CFG1, 4, 0x00ff_00ff, 0x00ff_001e)?;
    io.update(R_AX_SS_CTRL,1,B_AX_SS_EN,B_AX_SS_EN)?;
    io.poll(R_AX_SS_CTRL,B_AX_SS_INIT_DONE_1,B_AX_SS_INIT_DONE_1,100)?;
    io.update(R_AX_SS_CTRL,4,B_AX_SS_WARM_INIT_FLG|B_AX_SS_NONEMPTY_SS2FINFO_EN,B_AX_SS_WARM_INIT_FLG)?;
    io.write(R_AX_ACTION_FWD0,4,TRXCFG_MPDU_PROC_ACT_FRWD)?;
    io.write(R_AX_TF_FWD,4,TRXCFG_MPDU_PROC_TF_FRWD)?;
    io.update(R_AX_MPDU_PROC,4,B_AX_APPEND_FCS,B_AX_APPEND_FCS)?;
    io.write(R_AX_CK_EN,4,B_AX_CMAC_ALLCKEN)?;
    io.field(R_AX_ADDR_CAM_CTRL,B_AX_ADDR_CAM_RANGE_MASK,0x7f)?;
    io.update(R_AX_ADDR_CAM_CTRL,2,B_AX_ADDR_CAM_CLR|B_AX_ADDR_CAM_EN,B_AX_ADDR_CAM_CLR|B_AX_ADDR_CAM_EN)?;
    io.poll(R_AX_ADDR_CAM_CTRL,B_AX_ADDR_CAM_CLR,0,100)?;
    for reg in [R_AX_MGNT_FLTR,R_AX_CTRL_FLTR,R_AX_DATA_FLTR]{io.write(reg,4,RX_FLTR_FRAME_TO_HOST)?;}
    io.field(R_AX_RCR,B_AX_CH_EN_MASK,1)?;
    // Accept other BSS traffic without placing the MAC in passive sniffer mode.
    io.write(R_AX_RX_FLTR_OPT,4,(23<<B_AX_RX_MPDU_MAX_LEN_MASK.trailing_zeros())|0x0300_4400)?;
    io.field(R_AX_PREBKF_CFG_1,0x7f,0x47)?;
    io.field(R_AX_SCH_EXT_CTRL,1<<1,1)?;
    io.field(R_AX_CCA_CFG_0,1<<5,0)?;
    io.field(R_AX_PREBKF_CFG_0,0x1f,0x18)?;
    io.field(R_AX_MAC_LOOPBACK,1,0)?;
    io.field(R_AX_TCR0,0x7f0000,6)?;
    // rtw89 default RTS thresholds: 88 us in 32-us units and 4080 bytes in 16-byte units.
    io.update(R_AX_AGG_LEN_HT_0, 4, 0xffff, ((88 >> 5) << 8) | (4080 >> 4))?;
    io.field(R_AX_TXD_FIFO_CTRL,0xff00,0x77)?;
    io.update(R_AX_RSP_CHK_SIG,4,0x0038_0000,0)?;
    io.update(R_AX_TRXPTCL_RESP_0,4,0x1f80_ffff,0x110a)?;
    io.update(R_AX_TRXPTCL_RRSR_CTL_0,4,0xe00,2<<10)?;
    io.field(R_AX_PTCL_RRSR1,0xf00,3)?;
    io.update(0xc62c,4,0x3f3f0000,0x04040000)?;
    io.update(R_AX_PTCL_COMMON_SETTING_0,1,0x1f,3)?;
    io.update(R_AX_PTCLRPT_FULL_HDL,1,0x30,0x10)?;
    io.field(R_AX_RXTRIG_TEST_USER_2,1<<20,1)?;
    // Port 0 handles the AWDL IBSS. Beacon generation stays under host control.
    io.update(R_AX_PORT_CFG_P0,4,(3<<10)|(1<<12)|(1<<9)|(1<<3)|(1<<2),(1<<10)|(1<<2))?;
    io.update(R_AX_CTN_TXEN,2,0x10f,0x10f)?;
    io.write(R_AX_PPDU_STAT,4,B_AX_PPDU_STAT_RPT_EN|B_AX_APP_MAC_INFO_RPT|B_AX_APP_PLCP_HDR_RPT|B_AX_PPDU_STAT_RPT_CRC32)?;
    io.field(R_AX_HW_RPT_FWD,B_AX_FWD_PPDU_STAT_MASK,1)?;
    io.update(R_AX_USB3_MAC_NPI_CONFIG_INTF_0,4,B_AX_SSPHY_LFPS_FILTER,0)?;
    io.write(R_AX_RXDMA_SETTING,1,u32::from(speed))?;
    for ep in [5,6,7,9,10,11,12]{io.update(R_AX_USB_ENDPOINT_0,1,B_AX_EP_IDX,ep<<B_AX_EP_IDX.trailing_zeros())?; io.write(R_AX_USB_ENDPOINT_2+1,1,1)?;}
    Ok(())
}
// The AX coexistence block uses an indirect port even on USB.
pub(crate) fn read_lte(io: &mut dyn Io, offset: u32) -> Result<u32> {
    io.poll(R_AX_LTE_CTRL, B_AX_LTE_READY, B_AX_LTE_READY, 50)?;
    io.write(R_AX_LTE_CTRL, 4, 0x800f0000 | offset)?;
    io.poll(R_AX_LTE_CTRL, B_AX_LTE_READY, B_AX_LTE_READY, 50)?;
    io.read(R_AX_LTE_RDATA, 4)
}

fn write_lte(io: &mut dyn Io, offset: u32, value: u32) -> Result<()> {
    io.poll(R_AX_LTE_CTRL, B_AX_LTE_READY, B_AX_LTE_READY, 50)?;
    io.write(R_AX_LTE_WDATA, 4, value)?;
    io.write(R_AX_LTE_CTRL, 4, 0xc00f0000 | offset)?;
    io.poll(R_AX_LTE_CTRL, B_AX_LTE_READY, B_AX_LTE_READY, 50)?;
    Ok(())
}

pub(crate) fn init_coex(io: &mut dyn Io, rfe: u8) -> Result<()> {
    // rtw89_mac_coex_init: Realtek internal PTA, WLAN TX request enabled.
    io.update(R_AX_GPIO_MUXCFG, 1, 0xe0, 0x20)?;
    io.update(R_AX_GPIO_MUXCFG + 1, 1, 6, 2)?;
    io.update(R_AX_BTC_FUNC_EN, 1, 2, 2)?;
    io.update(0xda35, 1, 1, 1)?; // positive BT grant
    io.update(0xda40, 4, 0x1000c, 0x1000c)?;
    io.update(R_AX_TRXPTCL_RESP_0, 4, 1 << 25, 0)?;
    io.update(R_AX_CCA_CFG_0, 2, 0x220, 0x20)?;
    let wl_rx_ctrl = read_lte(io, 0x3c)? & (1 << 8);
    write_lte(io, 0x3c, wl_rx_ctrl)?;
    io.update(0xda4c, 1, 1, 1)?; // Realtek TDMA mode
    io.update(0xda6c, 1, 0x3f, 5)?;
    io.field(0xda30, 1 << 3, 1)?; // TX response priority
    io.field(0xda10, 1 << 8, 1)?; // beacon queue priority
    // rtw8852b_btc_set_rfe and rtw8852bx_btc_init_cfg.
    let shared = rfe == 0 || rfe & 1 != 0;
    for path in 0..2 {
        use crate::phy::{RF, write_rf};
        write_rf(io, path, 0x02, RF, 0)?; // RR_WLSEL: normal RF grant control
        let standby_mask = if shared { 0x5ff } else { 0x5df };
        let bt_tx_mask = if shared && path == 1 { 0x55f } else { 0x5ff };
        for (group, value) in [(0, standby_mask), (2, bt_tx_mask)] {
            write_rf(io, path, RR_LUTWE, RF, 0x20000)?;
            write_rf(io, path, RR_LUTWA, RF, group)?;
            write_rf(io, path, RR_LUTWD0, RF, value)?;
            write_rf(io, path, RR_LUTWE, RF, 0)?;
        }
    }
    io.write(0xda2c, 4, 0xf0ffffff)
}

pub(crate) fn coex_channel(io: &mut dyn Io, is_2g: bool) -> Result<()> {
    // AX BTC_ANT_W2G/W5G, single CMAC. BT stays under hardware control.
    io.update(R_AX_SYS_SDIO_CTRL + 3, 1, 4, 4)?;
    // S0/S1 WLAN BB and RFC grants: hardware on 2G, software high on 5G.
    write_lte(io, 0x38, if is_2g { 0 } else { 0x33003300 })?;
    io.write(R_AX_BT_PLT, 2, if is_2g { 0x166 } else { 0x100 })
}

pub(crate) fn coex_calibration(io: &mut dyn Io) -> Result<()> {
    // BTC_ANT_WRFK grants both paths to WLAN for the duration of RF calibration.
    io.update(R_AX_SYS_SDIO_CTRL + 3, 1, 4, 4)?;
    write_lte(io, 0x38, 0x77007700)?;
    io.write(R_AX_BT_PLT, 2, 0x100)
}

pub(crate) fn init_role(io:&mut dyn Io,seq:&mut u8)->Result<()> {
    // Initialize the two indirect tables for MACID 0 before creating its role.
    for offset in [0,4,8,12] {
        io.write(R_AX_FILTER_MODEL_ADDR,4,0x1880_0000+offset)?;
        io.write(R_AX_INDIR_ACCESS_ENTRY,4,0)?;
    }
    io.write(R_AX_FILTER_MODEL_ADDR,4,0x1884_0000)?;
    for (i,value) in [4,0x400a0004,0,0,0,0x0e43000b,0,0x000b8109].into_iter().enumerate() {
        io.write(R_AX_INDIR_ACCESS_ENTRY+4*i as u32,4,value)?;
    }
    let mut unpause=[0;32];
    put(&mut unpause,16,1);
    let role=(4u32<<13).to_le_bytes(); // WIFI_ROLE_ADHOC, SELF_ROLE_CLIENT
    let join=((4u32<<26)|(1<<24)).to_le_bytes();
    for (class,func,body,done) in [(9,8,&unpause[..],false),(8,4,&role,true),(8,0,&join,true)] {
        firmware::command(io,*seq,1,class,func,body,done)?;
        *seq=seq.wrapping_add(1);
    }
    Ok(())
}
pub(crate) fn tx_paths(io:&mut dyn Io,seq:u8)->Result<()> {
    // CCTL update consists of a control word, eight data words and eight masks.
    let mut cctl=[0;68];
    put(&mut cctl,0,1<<7);
    put(&mut cctl,6*4,(3<<16)|(1<<22)); // RF_AB, stream B mapped to path 1
    put(&mut cctl,9*4,1<<21);
    put(&mut cctl,13*4,7<<9);
    put(&mut cctl,14*4,0xffff0000);
    put(&mut cctl,15*4,(3<<18)|(15<<24));
    firmware::command(io,seq,1,5,2,&cctl,true)
}
pub(crate) fn address(io:&mut dyn Io,seq:u8,mac:[u8;6])->Result<()>{
    if mac==[0;6] || mac[0]&1!=0{return Err(error("invalid unicast MAC address"))}
    cam_address(io, seq, mac, None)
}
pub(crate) fn cam_address(io: &mut dyn Io, seq: u8, mac: [u8;6], peer: Option<(u8, [u8;6], bool)>) -> Result<()> {
    let mut cam=[0;60];

    let bssid=[0x00,0x25,0x00,0xff,0x94,0x73]; // WinDrop AWDL BSSID
    let (id, target, valid) = peer.unwrap_or((0, bssid, true));
    put(&mut cam,4,(0x40<<16) | u32::from(id));
    cam[32] = id;
    let hash=|addr:[u8;6]|u32::from(addr.into_iter().fold(0u8,|h,b|h^b));
    put(&mut cam,8,2|u32::from(valid)|(hash(mac)<<16)|(hash(target)<<24));
    cam[16..22].copy_from_slice(&mac);
    cam[22..28].copy_from_slice(&target);
    put(&mut cam,36,2<<16);
    put(&mut cam,48,8<<16);
    cam[52]=1|(0x3f<<2);
    cam[54..60].copy_from_slice(&bssid);
    firmware::command(io,seq,1,6,0,&cam,true)
}
pub(crate) fn health(io:&mut dyn Io)->Result<()>{
    let cpu=io.read(R_AX_PLATFORM_ENABLE,4)?;
    let fw=io.read(R_AX_WCPU_FW_CTRL,4)?;
    if cpu==u32::MAX || fw==u32::MAX || cpu&B_AX_WCPU_EN==0 || fw&B_AX_WCPU_FWDL_STS_MASK!=7<<B_AX_WCPU_FWDL_STS_MASK.trailing_zeros(){return Err(radio_phy::PhyError::NotReady)}
    Ok(())
}
