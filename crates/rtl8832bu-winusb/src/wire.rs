//! RTL8852B uses the six-dword AX TXWD body and six-dword WD info.
use crate::{error,Result};
use radio_phy::{ChannelWidth,PhyError,TxRate,RxFrame};

pub(crate) fn word(b:&[u8],off:usize)->u32 {u32::from_le_bytes(b[off..off+4].try_into().unwrap())}
pub(crate) fn put(b:&mut [u8],off:usize,value:u32){b[off..off+4].copy_from_slice(&value.to_le_bytes());}
pub(crate) fn bw(w:ChannelWidth)->u32{match w{ChannelWidth::Bw20=>0,ChannelWidth::Bw40=>1,ChannelWidth::Bw80=>2}}

/// VHT and HE rate selection for callers that need more than RadioPhy's HT rates.
/// HE uses a 2x LTF and a 0.8 us guard interval.
#[derive(Clone,Copy)]
pub enum Rate { Standard(TxRate), Cck1M, Vht{streams:u8,mcs:u8,width:ChannelWidth,short_gi:bool}, He{streams:u8,mcs:u8,width:ChannelWidth} }
impl Rate{
    fn fields(self)->Result<(u32,ChannelWidth,u32)>{
        use ChannelWidth::*;
        let vals=match self {
            Self::Cck1M => (0, Bw20, 0),
            Self::Standard(rate)=>match rate{
                TxRate::Ofdm6M=>(4,Bw20,0),TxRate::Ofdm12M=>(6,Bw20,0),TxRate::Ofdm24M=>(8,Bw20,0),TxRate::Ofdm54M=>(11,Bw20,0),
                TxRate::HtMcs0=>(128,Bw20,0),TxRate::HtMcs7=>(135,Bw20,0),
                TxRate::Mcs{mcs,width,short_gi} if mcs<16 && width!=Bw80=>(128+u32::from(mcs),width,u32::from(short_gi)),
                _=>return Err(error("invalid HT rate")),
            },
            Self::Vht{streams:streams@1..=2,mcs:mcs@0..=9,width,short_gi} if mcs!=9 || width!=Bw20=>(0x100+16*u32::from(streams-1)+u32::from(mcs),width,u32::from(short_gi)),
            Self::He{streams:streams@1..=2,mcs:mcs@0..=11,width}=>(0x180+16*u32::from(streams-1)+u32::from(mcs),width,3),
            _=>return Err(error("invalid VHT/HE rate")),
        }; Ok(vals)
    }
}

pub(crate) fn tx(frame:&[u8],rate:Rate,tuned:crate::phy::Channel)->Result<(usize,Vec<u8>)>{
    let invalid=||PhyError::InvalidFrame(frame.len());
    if frame.len()<10 || frame.len()>0x3fff{return Err(invalid())}
    let fc=u16::from_le_bytes([frame[0],frame[1]]);
    let kind=(fc>>2)&3;
    if fc&3!=0 || kind==3{return Err(invalid())}
    let qos=kind==2 && fc&0x80!=0;
    let hdr=match kind{
        1 if matches!(fc>>4 &15,12|13)=>10,
        1=>16,
        2=>24+6*usize::from(fc&0x300==0x300)+2*usize::from(qos)+4*usize::from(qos && fc&0x8000!=0),
        _=>24+4*usize::from(fc&0x8000!=0),
    };
    if frame.len()<hdr{return Err(invalid())}
    let (code,width,gi)=rate.fields()?;
    if bw(width)>bw(tuned.width){return Err(error("TX rate exceeds current channel width"))}
    // rtw89_core_get_tx_type routes legacy Null Function through the management queue.
    let management = kind==0 || fc&0xfc==0x48;
    let (dma,qsel,pipe,tid_indicate)=if !management {
        let qos_offset=24+6*usize::from(fc&0x300==0x300);
        let tid=if qos {frame[qos_offset]&7} else {0};
        let ac=[0,1,1,0,2,2,3,3][usize::from(tid)];
        (ac,ac,crate::usb::ACH0_PIPE+ac as usize,matches!(tid,2|3|5|7))
    } else {(8,0x12,crate::usb::B0MG_PIPE,false)};
    let mut data=vec![0;48+frame.len()];
    let llc=if management {0}else{(hdr as u32/2)<<11};
    put(&mut data,0,(1<<22)|(dma<<16)|llc|(1<<10)|(1<<7));
    put(&mut data,8,(u32::from(tid_indicate)<<23)|(qsel<<17)|frame.len() as u32);
    // Raw AWDL frames carry the caller's sequence number, including Action frames.
    if kind!=1 {put(&mut data,12,u32::from(u16::from_le_bytes([frame[22],frame[23]])>>4));}
    let ldpc=u32::from(code>=0x180 && code&15>=10)<<11;
    put(&mut data,24,(1<<30)|(bw(width)<<28)|(gi<<25)|(code<<16)|ldpc|(1<<10));
    // rtw89_core_get_data_rate(): without a peer rate table, use the band's lowest rate.
    if !management && tuned.primary > 14 { put(&mut data,28,4<<16); }
    // The 64 us hardware RTS threshold catches full-size AWDL uploads. Avoid
    // the extra RTS retry train on a missed CTS. Keep normal data ACK/retries.
    let bulk_data = fc & 0xfc == 0x08 && tuned.primary > 14 && frame.len() >= 1280
        && matches!(rate, Rate::Standard(TxRate::Ofdm24M | TxRate::Ofdm54M));
    let rts = frame[4] & 1 == 0 && !bulk_data;
    put(&mut data,40,(1<<31)|(u32::from(rts)<<27));
    data[48..].copy_from_slice(frame); Ok((pipe,data))
}

#[derive(PartialEq,Eq,Clone,Copy,Debug)]
pub(crate) struct Ppdu(u32);
pub(crate) enum Rx {Frame(Ppdu,RxFrame), Report(Ppdu,i8), Other}
pub(crate) fn rx(b:&[u8],channel:u8,host_us:u64)->Result<Rx>{
    if b.len()<16{return Err(error("short RXWD"))}
    let w0=word(b,0);
    let w1=word(b,4);
    let size=(w0 & 0x3fff) as usize;
    let desc=if w0>>31!=0{32}else{16};
    let offset=desc+(((w0>>14)&3)*2+((w0>>28)&7)*8) as usize;
    let payload=b.get(offset..offset+size).ok_or_else(||error("RXWD length exceeds bulk transfer"))?;
    let id=Ppdu((w0 & (1<<22))| (w1 & 0xcfff_007f));
    match w0>>24 & 15{
        0 if word(b,12)&0x600==0 && size>=14 => {
            let code=(w1>>16)&0x1ff;
            Ok(Rx::Frame(id,RxFrame{payload:payload[..size-4].to_vec(),tsf_us:word(b,8),host_us,rssi_dbm:0,channel,rx_rate:u8::try_from(code).ok()}))
        },
        1=>{
            let mut phy=payload;
            if w0 & (1<<23)!=0 {
                if phy.len()<8{return Err(error("short PPDU MAC information"))}
                let mac0=word(phy,0);
                let users=(mac0&15) as usize;
                if users>4{return Err(error("invalid PPDU user count"))}
                let start=8+users.next_multiple_of(2)*4+96*usize::from(mac0&(1<<29)!=0)+8*((word(phy,4)>>16)&255) as usize;
                phy=phy.get(start..).ok_or_else(||error("invalid PPDU MAC information length"))?;
            }
            if phy.len()<8 || phy[0]&128==0 || usize::from(phy[1])*8!=phy.len(){return Ok(Rx::Other)}
            let raw=phy[4].max(phy[5]); Ok(Rx::Report(id,((raw/2) as i16-110) as i8))
        }
        _=>Ok(Rx::Other)
    }
}
