//! RTL8852B factory TSSI alignment and temperature compensation.
use crate::{Result, phy::{BB, Channel, write_rf}, usb::Io};
mod tables { include!("tables/tssi.rs"); }

#[derive(Default)]
pub(crate) struct Tssi {
    trim: [[i8; 8]; 2],
    thermal: [u8; 2],
    cck: [[i8; 6]; 2],
    mcs: [[i8; 19]; 2],
}

impl Tssi {
    pub fn from_efuse(logical: &[u8; 2048], trim: [[i8; 8]; 2]) -> Self {
        let mut data = Self {
            thermal: [logical[0x2d0], logical[0x2d1]],
            trim: if trim == [[-1;8];2] {[[0;8];2]} else {trim},
            ..Self::default()
        };
        for (path, start) in [0x210, 0x23a].into_iter().enumerate() {
            for (i, v) in data.cck[path].iter_mut().enumerate() {
                *v = logical[start+i] as i8;
            }
            for (i, v) in data.mcs[path].iter_mut().enumerate() {
                *v = logical[start+6+i+if i>=5 {7} else {0}] as i8;
            }
        }
        data
    }

    fn offsets(&self, path: usize, ch: u8) -> (u32, u32) {
        let trim_group = match ch {
            1..=8=>0, 9..=14=>1, 36..=48=>2, 52..=64=>3, 100..=112=>4,
            116..=128=>5, 132..=144=>6, 149..=177=>7, _=>0,
        };
        let trim = i32::from(self.trim[path][trim_group]);
        let cck = match ch {3..=5=>1,6..=8=>2,9..=11=>3,12..=13=>4,14=>5,_=>0};
        let mcs = if ch<=14 {
            i32::from(self.mcs[path][cck.min(4)])
        } else {
            let (start, group) = if ch>=149 {(149,15)} else if ch>=100 {(100,9)} else {(36,5)};
            let idx = group+usize::from((ch-start)/8);
            let a = i32::from(self.mcs[path][idx]);
            if (ch-start)%8>4 {(a+i32::from(self.mcs[path][idx+1]))/2} else {a}
        };
        ((i32::from(self.cck[path][cck])+trim) as u32, (mcs+trim) as u32)
    }

    pub fn configure(&self, io: &mut dyn Io, ch: Channel, first: bool) -> Result<()> {
        use tables::*;
        let subband = match ch.center {1..=14=>0, 36..=64=>1, 100..=144=>2, _=>3};
        let five = usize::from(subband!=0);
        let apply = |io: &mut dyn Io, rows: Sequence| -> Result<()> {
            for &(addr, mask, value) in rows {io.field(BB+addr, mask, value)?;}
            Ok(())
        };
        for base in [BB, BB+0x2000] {
            io.field(base+0x5820, 1<<31, 0)?;
            io.field(base+0x5818, 3<<27, 1)?;
            io.field(base+0x58e4, 1<<14, 1)?;
        }
        for path in 0..2 {
            let base = BB+0x2000*path as u32;
            write_rf(io,path as u32,0x7f,if five!=0 {1<<8} else {1<<1},1)?;
            apply(io,SYS)?;
            apply(io,SYS_BAND[path][five])?;
            if first {apply(io,CONTROL[path])?;}
            let thermal = self.thermal[path];
            let reference = if thermal==0xff {32} else {u32::from(thermal)};
            io.field(base+0x5810, 1<<16, 0)?;
            io.field(base+0x5810, 1<<24, 1)?;
            io.field(base+0x5810, 0xfc00, reference)?;
            io.field(base+0x5864, 0x03f00000, reference)?;
            let mut offsets = [0u8;64];
            if thermal!=0xff {
                for i in 0..32 {
                    offsets[i] = (-DOWN[path][subband][i.min(29)]) as u8;
                    offsets[63-i] = UP[path][subband][(i+1).min(29)] as u8;
                }
            }
            for (i, bytes) in offsets.as_chunks::<4>().0.iter().enumerate() {
                io.write(base+0x5c00+4*i as u32, 4, u32::from_le_bytes(*bytes))?;
            }
            io.field(base+0x5864, 1<<26, 1)?;
            io.field(base+0x5864, 1<<26, 0)?;
            if first {apply(io,DAC[path])?;}
            apply(io,SLOPE[path][five])?;
            apply(io,ALIGN[path][subband])?;
            apply(io,ENABLE_SLOPE[path])?;
        }
        for path in 0..2 {
            let base = BB+0x2000*path as u32;
            io.field(base+0x5814,1<<11,0)?;
            io.field(base+0x58e4,0xff800,0x10)?;
            io.field(base+0x58e4,1<<14,0)?;
            io.field(base+0x5820,1<<31,0)?;
            io.field(base+0x5820,1<<31,1)?;
            write_rf(io,path as u32,0x10055,1<<7,1)?;
            io.field(base+0x5818,3<<27,3)?;
            io.field(base+0x5818,0xff,0xc0)?;
            io.field(base+0x5818,1<<28,0)?;
            io.field(base+0x5818,1<<28,1)?;
            let (cck,mcs) = self.offsets(path,ch.center);
            for reg in [0x5858,0x5860] {io.field(base+reg,0x003ff000,cck)?;}
            for reg in [0x5838,0x5840,0x5848,0x5850,0x5828,0x5830] {io.field(base+reg,0x003ff000,mcs)?;}
        }
        Ok(())
    }
}
