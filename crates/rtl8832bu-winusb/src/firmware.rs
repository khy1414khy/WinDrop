//! Multi-firmware directory and v0 section headers, Linux rtw89/fw.c.
use crate::{Result, error, usb::Io, regs::*, wire::{word, put}};
pub const CURRENT:&[u8]=include_bytes!("../../../assets/firmware/rtw8852b_fw-1.bin");
pub const LEGACY:&[u8]=include_bytes!("../../../assets/firmware/rtw8852b_fw.bin");
const PART:usize=2020;

pub struct Firmware<'a>{pub cut:u8, pub version:[u8;4], header:&'a [u8], pub sections:Vec<&'a [u8]>}
impl<'a> Firmware<'a>{
    pub fn parse(data:&'a [u8],cut:u8)->Result<Self>{
        let bad=||error("invalid RTL8852B firmware directory or section header");
        if data.len()<16 || data[0]!=255{return Err(bad())}
        let end=16+usize::from(data[1])*16;
        let entries=data.get(16..end).ok_or_else(bad)?;
        let mut best=None;
        for e in entries.as_chunks::<16>().0{
            let off=word(e,4) as usize;
            let size=word(e,8) as usize;
            let image=data.get(off..off.checked_add(size).ok_or_else(bad)?).filter(|_|off>=end).ok_or_else(bad)?;
            if matches!(e[1],1|5) && e[2]==0 && e[0]<=cut{
                let rank=(e[1]==5,e[0]);
                if best.is_none_or(|(prev,_)|rank>prev){best=Some((rank,image))}
            }
        }
        let ((_,cv),s)=best.ok_or_else(||error("no NIC firmware compatible with silicon cut"))?;
        if s.len()<32 || s[2..4]!=[0x52,0x88] || s[15]!=0{return Err(bad())}
        let count=usize::from(s[25]);
        if !(1..=10).contains(&count){return Err(bad())}
        let fixed=32+count*16;
        let header=s.get(..fixed).ok_or_else(bad)?;
        let mut cursor=fixed;
        if word(s,28)&(1<<16)!=0{
            cursor=usize::from(s[14]);
            let dynhdr=s.get(fixed..cursor).filter(|b|b.len()>=4).ok_or_else(bad)?;
            if word(dynhdr,0) as usize!=dynhdr.len(){return Err(bad())}
        }
        let mut sections=Vec::with_capacity(count);
        for h in header[32..].as_chunks::<16>().0{
            let flags=word(h,4);
            if flags>>24 & 15==9 && word(h,8)!=0{return Err(error("unrecognized signed firmware layout"))}
            let len=(flags&0xff_ffff) as usize+if flags & (1<<28)!=0{8}else{0};
            let next=cursor.checked_add(len).ok_or_else(bad)?;
            sections.push(s.get(cursor..next).ok_or_else(bad)?);
            cursor=next;
        }
        if cursor!=s.len(){return Err(bad())}
        Ok(Self{cut:cv,version:s[4..8].try_into().unwrap(),header,sections})
    }
    pub(crate) fn download(&self,io:&mut dyn Io)->Result<()>{
        io.poll(R_AX_WCPU_FW_CTRL,B_AX_H2C_PATH_RDY,B_AX_H2C_PATH_RDY,500)?;
        let mut header=self.header.to_vec();
        header[28..30].copy_from_slice(&(PART as u16).to_le_bytes());
        command(io,0,1,3,0,&header,false)?;
        io.poll(R_AX_WCPU_FW_CTRL,B_AX_FWDL_PATH_RDY,B_AX_FWDL_PATH_RDY,500)?;
        for reg in [R_AX_HALT_H2C_CTRL,R_AX_HALT_C2H_CTRL]{io.write(reg,4,0)?;}
        for section in &self.sections{
            for part in section.chunks(PART){packet(io,part,true)?;}
        }
        io.delay(5000);
        io.poll(R_AX_WCPU_FW_CTRL,B_AX_WCPU_FWDL_STS_MASK,7<<B_AX_WCPU_FWDL_STS_MASK.trailing_zeros(),1000)?;
        Ok(())
    }
}
pub(crate) fn command(io:&mut dyn Io,seq:u8,cat:u8,class:u8,function:u8,body:&[u8],done_ack:bool)->Result<()>{
    let mut bytes=vec![0;8+body.len()];
    put(&mut bytes,0,u32::from(cat)|(u32::from(class)<<2)|(u32::from(function)<<8)|(u32::from(seq)<<24));
    let receive_ack=(cat,class,function)==(1,9,8) || ((cat,class)!=(1,3) && seq.is_multiple_of(4));
    put(&mut bytes,4,((8+body.len()) as u32)|(u32::from(done_ack)<<15)|(u32::from(receive_ack)<<14));
    bytes[8..].copy_from_slice(body);
    packet(io,&bytes,false)
}
fn packet(io:&mut dyn Io,payload:&[u8],download:bool)->Result<()>{
    let padding=if (24+payload.len()).is_multiple_of(512){4}else{0};
    let size=payload.len()+padding;
    let mut bytes=vec![0;24+size];
    put(&mut bytes,0,(12<<16)|(u32::from(download)<<20));
    put(&mut bytes,8,size as u32);
    bytes[24..24+payload.len()].copy_from_slice(payload);
    io.send(crate::usb::H2C_PIPE,bytes)
}
