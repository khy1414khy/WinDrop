//! RTL8852B BB/RF table interpreter and channel control, Linux v6.19.
use crate::{regs::*,usb::Io,Result,error,firmware,power,wire::bw};
use radio_phy::{ChannelWidth,validate_channel_width};
pub(crate) const BB:u32=0x10000;
pub(crate) const RF:u32=0xfffff;
const RADIO_A:&[(u32,u32)]=include!("tables/radioa.rs");
const RADIO_B:&[(u32,u32)]=include!("tables/radiob.rs");
const BASEBAND:&[(u32,u32)]=include!("tables/bb.rs");
const NCTL:&[(u32,u32)]=include!("tables/nctl.rs");

fn direct(path:u32,reg:u32)->u32{BB+0xe000+path*0x1000+(reg&255)*4}
pub(crate) fn write_rf(io:&mut dyn Io,path:u32,reg:u32,mask:u32,val:u32)->Result<()>{
    if reg&0x10000!=0{io.field(direct(path,reg),mask,val)?;io.delay(1);return Ok(())}
    io.poll(BB+R_SWSI_V1,B_SWSI_R_BUSY_V1|B_SWSI_W_BUSY_V1,0,10)?;
    let mut cmd=(path<<28)|((reg&255)<<20)|((val<<mask.trailing_zeros())&mask);
    if mask!=RF{io.field(BB+R_SWSI_BIT_MASK_V1,RF,mask)?;cmd|=1<<31;}
    io.write(BB+R_SWSI_DATA_V1,4,cmd)
}
pub(crate) fn read_rf(io:&mut dyn Io,path:u32,reg:u32)->Result<u32>{
    if reg&0x10000!=0{return Ok(io.read(direct(path,reg),4)? & RF)}
    io.poll(BB+R_SWSI_V1,B_SWSI_R_BUSY_V1|B_SWSI_W_BUSY_V1,0,10)?;
    io.field(BB+R_SWSI_READ_ADDR_V1,B_SWSI_READ_ADDR_V1,path<<8|reg)?;
    io.delay(2);
    Ok(io.poll(BB+R_SWSI_V1,B_SWSI_R_DATA_DONE_V1,B_SWSI_R_DATA_DONE_V1,10)? & RF)
}

pub(crate) fn table(rows:&[(u32,u32)],rfe:u8,cv:u8,mut apply:impl FnMut(u32,u32)->Result<()>)->Result<()>{
    let heads=rows.iter().take_while(|r|r.0>>28==15).count();
    let mut target=0;
    if heads!=0{
        let rank=|a:u32|{
            let board=(a>>16) as u8;let cut=a as u8;
            if board==rfe{(if cut==cv{4}else if cut==255{3}else{2},cut)}
            else if board==255{(1,cut)}else{(0,0)}
        };
        let best=rows[..heads].iter().max_by_key(|r|rank(r.0)).unwrap().0;
        if rank(best).0==0{return Err(error(format!("missing RF table for board RFE {rfe}, cut {cv}")))}
        target=best&0x0fff_ffff;
    }
    let (mut selected,mut found,mut branch)=(true,false,0);
    for &(a,v) in &rows[heads..]{
        match a>>28{
            8|9=>branch=a&0x0fff_ffff,
            4=>{selected=!found && branch==target;found|=selected;}
            10=>{if !found{return Err(error("RF table has no matching branch"))} selected=false;}
            11=>{selected=true;found=false;}
            _ if selected=>apply(a,v)?,
            _=>{}
        }
    }
    Ok(())
}
fn bb_table(io:&mut dyn Io,rows:&[(u32,u32)],rfe:u8,cut:u8)->Result<()>{
    table(rows,rfe,cut,|a,v|{
        if (0xf9..=0xfe).contains(&a){io.delay([1,5,50,1000,5000,50000][(a-0xf9) as usize]);}
        else if v!=0xbabecafe{io.write(BB+a,4,v)?;}
        Ok(())
    })
}
pub(crate) fn enable(io:&mut dyn Io)->Result<()>{
    io.update(R_AX_SYS_FUNC_EN,1,3,3)?;
    io.field(R_AX_SPS_DIG_ON_CTRL0,B_AX_REG_ZCDC_H_MASK,1)?;
    for bit in [1,0,1]{io.field(R_AX_WLRF_CTRL,B_AX_AFC_AFEDIG,bit)?;}
    for reg in [XTAL_SI_WL_RFC_S0,XTAL_SI_WL_RFC_S1]{power::xtal(io,reg,0xc7,255)?;}
    io.write(R_AX_PHYREG_SET,1,14)?;
    Ok(())
}
pub(crate) fn initialize_tables(io:&mut dyn Io,rfe:u8,cut:u8,seq:&mut u8)->Result<()>{
    bb_table(io,BASEBAND,rfe,cut)?;
    for (reg,mask) in [(R_IOQ_IQK_DPK,3),(R_GNT_BT_WGT_EN,1),(R_P0_PATH_RST,1<<27),(R_P1_PATH_RST,1<<27)]{io.update(BB+reg,4,mask,mask)?;}
    io.write(BB+R_NCTL_CFG,4,8)?;
    io.write(BB+0x8080,4,4)?;io.delay(1);io.poll(BB+0x8080,u32::MAX,4,10)?;
    bb_table(io,NCTL,rfe,cut)?;
    for (path,rows) in [RADIO_A,RADIO_B].into_iter().enumerate(){
        let path=path as u32;
        let mut fw=Vec::new();
        table(rows,rfe,cut,|reg,val|{
            write_rf(io,path,reg,RF,val)?;
            if reg>=0x100{fw.extend_from_slice(&((reg<<20)|val).to_le_bytes())}
            Ok(())
        })?;
        for (page,bytes) in fw.chunks(2000).enumerate(){
            firmware::command(io,*seq,2,8+path as u8,page as u8,bytes,false)?;
            *seq=seq.wrapping_add(1);
        }
        let saved=read_rf(io,path,RR_RSV1)?;
        write_rf(io,path,RR_RSV1,RR_RSV1_RST,0)?;
        write_rf(io,path,RR_MOD,RR_MOD_MASK,RR_MOD_V_RX)?;
        write_rf(io,path,RR_RCKC,RF,0x240)?;
        let deadline=std::time::Instant::now();
        while read_rf(io,path,RR_RCKS)?&8==0{
            if deadline.elapsed()>std::time::Duration::from_millis(10){return Err(error("RF RCK did not complete"))}
        }
        let rck=(read_rf(io,path,RR_RCKC)?&RR_RCKC_CA)>>RR_RCKC_CA.trailing_zeros();
        write_rf(io,path,RR_RCKC,RF,rck)?;
        write_rf(io,path,RR_RSV1,RF,saved)?;
    }
    crate::calibration::dack(io)
}
#[derive(Clone,Copy,Debug)]
pub(crate) struct Channel{pub primary:u8,pub width:ChannelWidth,pub center:u8,pub sc:u8}
impl Channel{
    pub fn new(primary:u8,width:ChannelWidth)->Result<Self>{
        validate_channel_width(primary,width)?;
        let first=if primary>=149{149}else if primary>=100{100}else{36};
        let center=match width{
            ChannelWidth::Bw20=>primary,
            ChannelWidth::Bw40 if primary<=13=>if primary<=7{primary+2}else{primary-2},
            ChannelWidth::Bw40=>first+((primary-first)/8)*8+2,
            ChannelWidth::Bw80=>first+((primary-first)/16)*16+6,
        };
        let sc=if primary==center{0}else{primary.abs_diff(center)/2+u8::from(primary<center)};
        Ok(Self{primary,width,center,sc})
    }
}
fn rf_channel(io:&mut dyn Io,ch:Channel)->Result<()>{
    let n=bw(ch.width);
    for reg in [RR_CFGCH,RR_CFGCH_V1]{
        for p in 0..2{
            let old=read_rf(io,p,reg)?;
            let keep=old & !(RR_CFGCH_BAND1|RR_CFGCH_BAND0|RR_CFGCH_POW_LCK|RR_CFGCH_TRX_AH|RR_CFGCH_BCN|RR_CFGCH_CH);
            let val=keep|u32::from(ch.center)|RR_CFGCH_BW2|if ch.center>14{0x10100}else{0};
            if reg==RR_CFGCH && p==0{
                let ldo=read_rf(io,p,RR_LDO)?;
                write_rf(io,p,RR_LDO,RR_LDO_SEL,1)?;
                write_rf(io,p,reg,RF,val)?;
                let start=std::time::Instant::now();
                let mut status=Ok(());
                while read_rf(io,p,RR_LPF)?&RR_LPF_BUSY!=0{
                    if start.elapsed()>std::time::Duration::from_millis(10){status=Err(error("RF synthesizer timeout"));break}
                }
                write_rf(io,p,RR_LDO,RF,ldo)?;
                status?;
                if read_rf(io,p,RR_SYNFB)? & RR_SYNFB_LK==0{return Err(error("RF synthesizer failed to lock"))}
            }else{write_rf(io,p,reg,RF,val)?;}
            write_rf(io,p,RR_LCKST,RR_LCKST_BIN,0)?;
            write_rf(io,p,RR_LCKST,RR_LCKST_BIN,1)?;
        }
    }
    for reg in [RR_CFGCH,RR_CFGCH_V1]{for p in 0..2{write_rf(io,p,reg,RR_CFGCH_BW,3-n)?;}}
    for p in 0..2{
        write_rf(io,p,RR_LUTWE2,RR_LUTWE2_RTXBW,1)?;
        write_rf(io,p,RR_LUTWA,RR_LUTWA_M2,0x12)?;
        write_rf(io,p,RR_LUTWD0,RR_LUTWD0_LB,0x1b-8*n)?;
        write_rf(io,p,RR_LUTWE2,RR_LUTWE2_RTXBW,0)?;
        let saved=read_rf(io,p,RR_RSV1)?;
        let tune=(read_rf(io,p,RR_DCK)? & RR_DCK_FINE)>>RR_DCK_FINE.trailing_zeros();
        for (reg,mask,v) in [(RR_RSV1,RR_RSV1_RST,0),(RR_DCK,RR_DCK_FINE,0),(RR_MOD,RR_MOD_MASK,RR_MOD_V_RX),(RR_DCK1,RR_DCK1_CLR,0),(RR_DCK,RR_DCK_LV,0),(RR_DCK,RR_DCK_LV,1)]{write_rf(io,p,reg,mask,v)?}
        io.delay(1000);
        write_rf(io,p,RR_DCK,RR_DCK_FINE,tune)?;
        write_rf(io,p,RR_RSV1,RF,saved)?;
    }
    Ok(())
}
pub(crate) fn tune(io:&mut dyn Io,ch:Channel,tssi:&crate::tssi::Tssi,first:bool,rx_rssi:bool)->Result<()>{
    let txen=io.read(R_AX_CTN_TXEN,2)?;
    io.write(R_AX_CTN_TXEN,2,0)?;
    let result=crate::mac::coex_calibration(io).and_then(|_| tune_paused(io,ch,tssi,first,rx_rssi));
    let grants=crate::mac::coex_channel(io,ch.center<=14);
    let restore=io.write(R_AX_CTN_TXEN,2,txen);
    result.and(grants).and(restore)
}
fn tune_paused(io:&mut dyn Io,ch:Channel,tssi:&crate::tssi::Tssi,first:bool,rx_rssi:bool)->Result<()> {
    let n=bw(ch.width);let is2=ch.center<=14;let sc=u32::from(ch.sc);
    io.field(R_AX_PPDU_STAT,B_AX_PPDU_STAT_RPT_EN,0)?;
    // rtw8852bx_tssi_cont_en(): MANON/TRK_EN=1 pauses TSSI tracking on both paths.
    for (rstb, trk) in [(R_P0_TXPW_RSTB, R_P0_TSSI_TRK), (R_P1_TXPW_RSTB, R_P1_TSSI_TRK)] {
        io.field(BB + rstb, B_P0_TXPW_RSTB_MANON, 1)?;
        io.field(BB + trk, B_P0_TSSI_TRK_EN, 1)?;
    }
    io.field(BB+R_ADC_FIFO,B_ADC_FIFO_RST,15)?;
    io.delay(40);
    io.field(BB+R_PD_CTRL,B_PD_HIT_DIS,1)?;
    io.field(BB+R_RXCCA,B_RXCCA_DIS,1)?;
    for reg in [R_S0_HW_SI_DIS,R_S1_HW_SI_DIS]{io.field(BB+reg,B_S0_HW_SI_DIS_W_R_TRIG,7)?;}
    io.delay(1);
    io.field(BB+R_RSTB_ASYNC,B_RSTB_ASYNC_ALL,0)?;
    io.update(R_AX_WMAC_RFMOD,1,B_AX_WMAC_RFMOD_MASK,n)?;
    let sc40=if n==2{if ch.primary>ch.center{9}else{10}}else{0};
    io.write(R_AX_TX_SUB_CARRIER_VALUE,4,sc|(sc40<<4))?;
    let five=B_AX_CHECK_CCK_EN|B_AX_RTS_LIMIT_IN_OFDM6;
    io.update(R_AX_TXRATE_CHK,1,B_AX_BAND_MODE|five,if is2{B_AX_BAND_MODE}else{five})?;
    if is2 {
        // rtw8852bx_ctrl_sco_cck indexes these thresholds by primary channel.
        const BARKER: [u32; 14] = [0x1cfea, 0x1d0e1, 0x1d1d7, 0x1d2cd,
            0x1d3c3, 0x1d4b9, 0x1d5b0, 0x1d6a6, 0x1d79c, 0x1d892,
            0x1d988, 0x1da7f, 0x1db75, 0x1ddc4];
        const CCK: [u32; 14] = [0x27de3, 0x27f35, 0x28088, 0x281da,
            0x2832d, 0x2847f, 0x285d2, 0x28724, 0x28877, 0x289c9,
            0x28b1c, 0x28c6e, 0x28dc1, 0x290ed];
        let idx = usize::from(ch.primary - 1);
        io.field(BB + R_RXSCOBC, B_RXSCO_TH, BARKER[idx])?;
        io.field(BB + R_RXSCOCCK, B_RXSCO_TH, CCK[idx])?;
    }
    for reg in [R_PATH0_BAND_SEL_V1,R_PATH1_BAND_SEL_V1]{io.field(BB+reg,B_PATH0_BAND_SEL_MSK_V1,u32::from(is2))?;}
    let sco=match ch.center{1=>109,2..=6=>108,7..=10=>107,11..=14=>106,36|38=>51,40..=58=>50,60..=64=>49,100|102=>48,104..=126=>47,128..=151=>46,_=>45};
    io.field(BB+R_FC0_BW_V1,B_FC0_BW_INV,sco)?;
    io.field(BB+R_FC0_BW_V1,B_FC0_BW_SET,n)?;
    io.field(BB+R_CHBW_MOD_V1,B_CHBW_MOD_SBW,0)?;
    io.field(BB+R_CHBW_MOD_V1,B_CHBW_MOD_PRICH,sc)?;
    if n==1{io.field(BB+R_RXSC,B_RXSC_EN,u32::from(sc==1))?;}
    for (p,reg) in [R_P0_RFMODE_ORI_RX,R_P1_RFMODE_ORI_RX].into_iter().enumerate(){
        io.field(BB+reg,B_P0_RFMODE_ORI_RX_ALL,0x333)?;
        io.field(BB+0xc0ec+(p as u32)*0x100,0x6000,0)?;
        io.field(BB+0xc0e4+(p as u32)*0x100,0x30,2)?;
    }
    io.field(BB+R_UPD_CLK_ADC,B_ENABLE_CCK,u32::from(is2))?;
    let mask5=n==1 || (n==2 && sc>=3);
    for reg in [R_PATH0_5MDET_V1,R_PATH1_5MDET_V1]{
        io.field(BB+reg,B_PATH0_5MDET_EN,u32::from(mask5))?;
        if mask5{
            io.field(BB+reg,B_PATH0_5MDET_TH,4)?;
            io.field(BB+reg,B_PATH0_5MDET_SB0,u32::from(sc.is_multiple_of(2)))?;
            io.field(BB+reg,B_PATH0_5MDET_SB2,sc%2)?;
        }
    }
    io.field(BB+R_ASSIGN_SBD_OPT_V1,B_ASSIGN_SBD_OPT_EN_V1,u32::from(mask5))?;
    // rtw8852bx_bb_reset_all latches the new channel before RF serial access resumes.
    for level in [1, 0] { io.field(BB + R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, level)?; }
    for reg in [R_S0_HW_SI_DIS,R_S1_HW_SI_DIS]{io.field(BB+reg,B_S0_HW_SI_DIS_W_R_TRIG,0)?;}
    io.field(BB+R_RSTB_ASYNC,B_RSTB_ASYNC_ALL,1)?;
    rf_channel(io,ch)?;
    io.field(BB+R_ADC_FIFO,B_ADC_FIFO_RST,0)?;
    // rtw8852bx_tssi_cont_en(): MANON/TRK_EN=0 resumes TSSI tracking on both paths.
    for (rstb, trk) in [(R_P0_TXPW_RSTB, R_P0_TSSI_TRK), (R_P1_TXPW_RSTB, R_P1_TSSI_TRK)] {
        io.field(BB + rstb, B_P0_TXPW_RSTB_MANON, 0)?;
        io.field(BB + trk, B_P0_TSSI_TRK_EN, 0)?;
    }
    io.field(BB+R_RXCCA,B_RXCCA_DIS,u32::from(!is2))?;
    io.field(BB+R_PD_CTRL,B_PD_HIT_DIS,0)?;
    crate::iqk::iqk(io,ch)?;
    tssi.configure(io,ch,first)?;
    crate::txpower::set_limits(io,ch)?;
    if rx_rssi { io.field(R_AX_PPDU_STAT,B_AX_PPDU_STAT_RPT_EN,1)?; }
    Ok(())
}
