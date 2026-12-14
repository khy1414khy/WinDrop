// SPDX-License-Identifier: GPL-2.0 OR BSD-3-Clause
// Copyright(c) 2019-2020 Realtek Corporation.
//! Wide-band I/Q calibration for the two RTL8852B RF paths (rtw8852b_rfk.c).
use crate::{phy::{BB,RF,read_rf,write_rf,Channel},usb::Io,regs::*,wire::bw,Result,error};

fn run_nctl(io:&mut dyn Io,cmd:u32)->Result<()>{
    io.write(BB+R_NCTL_CFG,4,cmd)?;
    io.delay(1);
    let done=io.poll(BB+0xbff8,255,0x55,20);
    io.delay(200);
    let report=done.and_then(|_| io.read(BB+R_NCTL_RPT,4));
    io.field(BB+R_NCTL_N1,255,0)?;
    let result=report.map_err(|e| error(format!("IQ calibration command {cmd:#x}: {e}")))?;
    if result & B_NCTL_RPT_FLG!=0{return Err(error(format!("IQ calibration command {cmd:#x} failed")))}
    Ok(())
}
fn shot(io:&mut dyn Io,p:u32,mode:u32,rf_clock:bool)->Result<()>{
    io.field(BB+R_P0_RFCTM,B_P0_RFCTM_EN,u32::from(rf_clock))?;
    let result=run_nctl(io,(mode<<8)|(1<<(4+p))|9);
    io.field(BB+R_P0_RFCTM,B_P0_RFCTM_EN,0)?;
    result
}
fn lok(io:&mut dyn Io,p:u32,is2:bool)->Result<()>{
    for bias in 1..=3 {
        for (reg,val) in [(RR_LUTWE,2),(RR_LUTWA,u32::from(!is2)),(RR_LUTWD0,bias),(RR_LUTWE,0)]{write_rf(io,p,reg,RF,val)?;}
        write_rf(io,p,RR_TXVBUF,RR_TXVBUF_DACEN,1)?;
        if is2{
            write_rf(io,p,RR_XALNA2,RR_XALNA2_SW2,0)?;
            write_rf(io,p,RR_TXG1,RR_TXG1_ATT2,0)?; write_rf(io,p,RR_TXG1,RR_TXG1_ATT1,0)?;
            write_rf(io,p,RR_TXG2,RR_TXG2_ATT0,1)?;
        }else{
            write_rf(io,p,RR_XGLNA2,RR_XGLNA2_SW,0)?;
            write_rf(io,p,RR_BIASA,RR_BIASA_A,1)?;
        }
        write_rf(io,p,RR_TXGA,RR_TXGA_LOK_EXT,0)?;
        write_rf(io,p,RR_LUTWE,RR_LUTWE_LOK,1)?;
        write_rf(io,p,RR_LUTWA,RR_LUTWA_M1,if is2{0}else{0x80})?;
        write_rf(io,p,RR_MOD,RR_MOD_IQK,0x403e)?;
        io.delay(1);
        write_rf(io,p,RR_TXIG,RR_TXIG_GR0,0)?;
        write_rf(io,p,RR_TXIG,RR_TXIG_GR1,if is2{6}else{4})?;
        for (id,gain,iqp) in [(1,0,9),(3,0x12,0x24),(2,0,9),(3,0x12,0x24)]{
            write_rf(io,p,RR_TXIG,RR_TXIG_TG,gain)?;
            io.write(BB+R_KIP_IQP+(p<<8),4,iqp)?;
            io.field(BB+R_IQK_DIF4,B_IQK_DIF4_TXT,0x21)?;
            shot(io,p,id,true)?;
        }
        let core=read_rf(io,p,RR_TXMO)?;let buffer=read_rf(io,p,RR_LOKVB)?;
        if [(core,RR_TXMO_COI,29),(core,RR_TXMO_COQ,29),(buffer,RR_LOKVB_COI,61),(buffer,RR_LOKVB_COQ,61)].into_iter().all(|(v,m,max)|(2..=max).contains(&((v&m)>>m.trailing_zeros()))){return Ok(())}
    }
    Err(error("LO calibration out of range on all three bias settings"))
}
fn calibrate_path(io:&mut dyn Io,p:u32,ch:Channel)->Result<()>{
    let is2=ch.primary<=14;
    let w=bw(ch.width);
    let bank=p<<8;
    for (reg,mask,val) in [(R_COEF_SEL,B_COEF_SEL_IQC,0),(R_CFIR_LUT,B_CFIR_LUT_G3,0)]{io.field(BB+reg+bank,mask,val)?}
    write_rf(io,p,RR_RSV1,RR_RSV1_RST,0)?;
    write_rf(io,p,RR_BBDC,RR_BBDC_SEL,0)?;
    io.write(BB+R_NCTL_RPT,4,0x80)?;
    io.write(BB+R_KIP_SYSCFG,4,0x81ff010a)?;
    clocks(io,false,false)?;
    lok(io,p,is2)?;
    let lut=BB+R_CFIR_LUT+bank;
    let tracks=if is2{[4,4,6,6]}else{[3,3,6,6]};
    let gains=[8,14,6,14];
    let iqt=if is2{[9,18,27,36]}else{[18,18,18,27]};
    for gp in 0..4{
        write_rf(io,p,RR_TXIG,RR_TXIG_GR0,0)?;
        write_rf(io,p,RR_TXIG,RR_TXIG_GR1,tracks[gp])?;
        write_rf(io,p,RR_TXIG,RR_TXIG_TG,gains[gp])?;
        io.write(BB+R_KIP_IQP+bank,4,iqt[gp])?;
        for (mask,val) in [(B_CFIR_LUT_SEL,1),(B_CFIR_LUT_SET,1),(B_CFIR_LUT_G2,0),(B_CFIR_LUT_GP,gp as u32)]{io.field(lut,mask,val)?;}
        io.field(BB+R_NCTL_N1,B_NCTL_N1_CIP,0)?;
        shot(io,p,8+w,false)?;
    }
    io.field(BB+R_IQK_RES+bank,B_IQK_RES_TXCFIR,5)?;
    clocks(io,true,w==2)?;
    write_rf(io,p,RR_MOD,RR_MOD_MASK,12)?;
    write_rf(io,p,RR_RXK,if is2{RR_RXK_SEL2G}else{RR_RXK_SEL5G},1)?;
    let rf=read_rf(io,p,RR_CFGCH)?;
    write_rf(io,p,RR_RSV4,RF,rf)?;
    let (rx,a2,a1)=if is2{([0x212,0x21c,0x350,0x360],[0,0,0x28,0x5f],[3,3,2,1])}else{([0x190,0x198,0x350,0x352],[15,15,63,127],[3,1,0,0])};
    for gp in 0..4{
        write_rf(io,p,RR_MOD,RR_MOD_RGM,rx[gp])?;
        if is2{
            write_rf(io,p,RR_RXBB,RR_RXBB_C2G,a2[gp])?; write_rf(io,p,RR_RXBB,RR_RXBB_C1G,a1[gp])?;
        }else{
            write_rf(io,p,RR_RXA2,RR_RXA2_HATT,a2[gp])?; write_rf(io,p,RR_RXA2,RR_RXA2_CC2,a1[gp])?;
        }
        io.field(lut,B_CFIR_LUT_SEL,1)?;io.field(lut,B_CFIR_LUT_SET,0)?;io.field(lut,B_CFIR_LUT_GP_V1,gp as u32)?;
        shot(io,p,11+w,true)?;
    }
    write_rf(io,p,RR_RXK,RR_RXK_SEL5G,0)?;
    io.field(BB+R_IQK_RES+bank,B_IQK_RES_RXCFIR,5)?;
    Ok(())
}
fn clocks(io:&mut dyn Io,rx:bool,wide:bool)->Result<()>{
    io.field(BB+R_P0_NRBW,B_P0_NRBW_DBG,1)?;
    io.field(BB+R_P1_DBGMOD,B_P1_DBGMOD_ON,1)?;io.delay(1);
    io.field(BB+R_ANAPAR_PW15,B_ANAPAR_PW15,if rx{15}else{31})?;io.delay(1);
    io.field(BB+R_ANAPAR_PW15,B_ANAPAR_PW15,if rx{3}else{19})?;
    let mode=if rx{0xa000}else{0};
    io.field(BB+R_ANAPAR,B_ANAPAR_15,mode|1)?;io.delay(1);
    io.field(BB+R_ANAPAR,B_ANAPAR_15,mode|0x41)?;
    if rx{
        for r in [R_P0_RXCK,R_P1_RXCK]{io.field(BB+r,B_P0_RXCK_VAL,if wide{2}else{1})?;io.field(BB+r,B_P0_RXCK_ON,1)?;}
        io.field(BB+R_UPD_CLK_ADC,B_UPD_CLK_ADC_ON,1)?;
        io.field(BB+R_UPD_CLK_ADC,B_UPD_CLK_ADC_VAL,u32::from(wide))?;
    }
    Ok(())
}
pub(crate) fn iqk(io:&mut dyn Io,ch:Channel)->Result<()>{
    for p in 0..2{
        let start=std::time::Instant::now();
        while read_rf(io,p,RR_MOD)? & RR_MOD_MASK == 2 << RR_MOD_MASK.trailing_zeros() {
            if start.elapsed() >= std::time::Duration::from_millis(5) {
                return Err(error(format!("RF path {p} still transmitting before IQ calibration")));
            }
            io.delay(2);
        }
        let mut bb=[(0x2344,0),(0x5800,0),(0x7800,0)];
        let mut rf=[0xde,0xdf,0x8b,0x90,0x97,0x85,0x1e,0,2,5,0x10005].map(|r|(r,0));
        for (r,v) in &mut bb{*v=io.read(BB+*r,4)?;}
        for (r,v) in &mut rf{*v=read_rf(io,p,*r)?;}
        for attempt in 0..2 {
            for &(r,m,v) in SETUP{io.field(BB+r,m,v)?;}
            let result=calibrate_path(io,p,ch);
            // _iqk_restore returns KIP to normal operation even if a shot failed.
            io.write(BB+R_TXIQC+(p<<8),4,0x40000000)?;
            io.write(BB+R_RXIQC+(p<<8),4,0x40000000)?;
            let restore=run_nctl(io,0xe19+(p<<4));
            restore_path(io,p)?;
            for (r,v) in bb{io.write(BB+r,4,v)?;}
            for (r,v) in rf{write_rf(io,p,r,RF,v)?;}
            restore?;
            if result.is_ok() {break;}
            if attempt == 1 {
                return result.map_err(|e| error(format!("Ch{} {:?} path {p}: {e}", ch.primary, ch.width)));
            }
        }
    }
    Ok(())
}

fn restore_path(io: &mut dyn Io, p: u32) -> Result<()> {
        io.field(BB+R_NCTL_N1,B_NCTL_N1_CIP,0)?;
        io.write(BB+R_NCTL_RPT,4,0)?;io.write(BB+R_KIP_SYSCFG,4,0x80000000)?;
        io.field(BB+R_CFIR_SYS,B_IQK_RES_K,0)?;
        io.field(BB+R_IQRSN,B_IQRSN_K1,0)?;io.field(BB+R_IQRSN,B_IQRSN_K2,0)?;
        write_rf(io,p,RR_LUTWE,RR_LUTWE_LOK,0)?;
        write_rf(io,p,RR_MOD,RR_MOD_MASK,3)?;
        write_rf(io,p,RR_RSV1,RR_RSV1_RST,1)?;
        write_rf(io,p,RR_BBDC,RR_BBDC_SEL,1)?;
        for &(r,m,v) in RESTORE{io.field(BB+r,m,v)?;}
    Ok(())
}

const SETUP: &[(u32,u32,u32)] = &[
    (0x20fc, 0xffff0000, 0x0303),
    (0x5864, 0x18000000, 0x3),
    (0x7864, 0x18000000, 0x3),
    (0x12b8, 0x40000000, 0x1),
    (0x32b8, 0x40000000, 0x1),
    (0x030c, 0xff000000, 0x13),
    (0x032c, 0xffff0000, 0x0041),
    (0x12b8, 0x10000000, 0x1),
    (0x58c8, 0x01000000, 0x1),
    (0x78c8, 0x01000000, 0x1),
    (0x5864, 0xc0000000, 0x3),
    (0x7864, 0xc0000000, 0x3),
    (0x2008, 0x01ffffff, 0x1ffffff),
    (0x0c1c, 0x00000004, 0x1),
    (0x0700, 0x08000000, 0x1),
    (0x0c70, 0x000003ff, 0x3ff),
    (0x0c60, 0x00000003, 0x3),
    (0x0c6c, 0x00000001, 0x1),
    (0x58ac, 0x08000000, 0x1),
    (0x78ac, 0x08000000, 0x1),
    (0x0c3c, 0x00000200, 0x1),
    (0x2344, 0x80000000, 0x1),
    (0x4490, 0x80000000, 0x1),
    (0x12a0, 0x00007000, 0x7),
    (0x12a0, 0x00008000, 0x1),
    (0x12a0, 0x00070000, 0x3),
    (0x12a0, 0x00080000, 0x1),
    (0x32a0, 0x00070000, 0x3),
    (0x32a0, 0x00080000, 0x1),
    (0x0700, 0x01000000, 0x1),
    (0x0700, 0x06000000, 0x2),
    (0x20fc, 0xffff0000, 0x3333),
];

const RESTORE: &[(u32,u32,u32)] = &[
    (0x20fc, 0xffff0000, 0x0303),
    (0x12b8, 0x40000000, 0x0),
    (0x32b8, 0x40000000, 0x0),
    (0x5864, 0xc0000000, 0x0),
    (0x7864, 0xc0000000, 0x0),
    (0x2008, 0x01ffffff, 0x0000000),
    (0x0c1c, 0x00000004, 0x0),
    (0x0700, 0x08000000, 0x0),
    (0x0c70, 0x0000001f, 0x03),
    (0x0c70, 0x000003e0, 0x03),
    (0x12a0, 0x000ff000, 0x00),
    (0x32a0, 0x000ff000, 0x00),
    (0x0700, 0x07000000, 0x0),
    (0x20fc, 0xffff0000, 0x0000),
    (0x58c8, 0x01000000, 0x0),
    (0x78c8, 0x01000000, 0x0),
    (0x0c3c, 0x00000200, 0x0),
    (0x2344, 0x80000000, 0x0),
];
