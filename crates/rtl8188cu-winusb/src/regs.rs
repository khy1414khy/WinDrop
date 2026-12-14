//! RTL8188CU/RTL8192CU 레지스터 주소 및 비트 정의.

// --- 시스템 / 전원 ---
pub const REG_SYS_FUNC_EN: u16 = 0x0002;
pub const REG_SYS_CFG: u16 = 0x00F0;

// --- MCU 펌웨어 다운로드 ---
pub const REG_MCUFWDL: u16 = 0x0080;
/// `REG_MCUFWDL + 2`: 하위 3비트가 4KiB 펌웨어 페이지 선택.
pub const REG_MCUFWDL_PAGE: u16 = 0x0082;
pub const FW_START_ADDRESS: u16 = 0x1000;
pub const FW_PAGE_SIZE: usize = 0x1000;
pub const FW_MAX_PAGES: usize = 8;

pub const MCUFWDL_EN: u32 = 1 << 0;
pub const MCUFWDL_RDY: u32 = 1 << 1;
pub const FWDL_CHKSUM_RPT: u32 = 1 << 2;
pub const WINTINI_RDY: u32 = 1 << 6;
pub const RAM_DL_SEL: u32 = 1 << 7;
/// `REG_MCUFWDL` bit 19 (= 0x82 bit 3): 8051 리셋 관련 ROM DL 비트.
pub const MCUFWDL_PAGE_ROM_DLEN: u8 = 1 << 3;
/// `REG_SYS_FUNC_EN + 1` bit 2: 8051 CPU enable.
pub const FEN_CPUEN: u8 = 1 << 2;

// --- REG_SYS_CFG 비트 ---
pub const SYS_CFG_TRP_VAUX_EN: u32 = 1 << 23;
pub const SYS_CFG_VENDOR_ID_UMC: u32 = 1 << 19;
pub const SYS_CFG_TYPE_ID: u32 = 1 << 27;
pub const SYS_CFG_CHIP_VER_MASK: u32 = 0xF000;
pub const SYS_CFG_CHIP_VER_SHIFT: u32 = 12;

// --- LLT & TX/RX DMA ---
pub const REG_TRXDMA_CTRL: u16 = 0x010C;
pub const REG_LLT_INIT: u16 = 0x01E0;
pub const LLT_OP_WRITE: u32 = 1 << 30;
pub const LLT_OP_MASK: u32 = 0b11 << 30;
pub const REG_RQPN: u16 = 0x0200;
pub const REG_RQPN_NPQ: u16 = 0x0214;
pub const LD_RQPN: u32 = 1 << 31;
pub const REG_TXPAUSE: u16 = 0x0522;
pub const REG_NORMAL_SIE_EP: u16 = 0xFE65;

// --- MAC ---
pub const REG_BW_OPMODE: u16 = 0x0603;
pub const BW_OPMODE_20MHZ: u8 = 1 << 2;
pub const REG_RCR: u16 = 0x0608;
pub const REG_MACID: u16 = 0x0610;
pub const REG_RXFLTMAP0: u16 = 0x06A0; // management
pub const REG_RXFLTMAP1: u16 = 0x06A2; // control
pub const REG_RXFLTMAP2: u16 = 0x06A4; // data

// --- RCR 비트 ---
pub const RCR_AAP: u32 = 1 << 0;
pub const RCR_APM: u32 = 1 << 1;
pub const RCR_AM: u32 = 1 << 2;
pub const RCR_AB: u32 = 1 << 3;
pub const RCR_CBSSID_DATA: u32 = 1 << 6;
pub const RCR_CBSSID_BCN: u32 = 1 << 7;
pub const RCR_ACRC32: u32 = 1 << 8;
pub const RCR_ADF: u32 = 1 << 11;
pub const RCR_ACF: u32 = 1 << 12;
pub const RCR_AMF: u32 = 1 << 13;
pub const RCR_HTC_LOC_CTRL: u32 = 1 << 14;
pub const RCR_APP_PHYSTS: u32 = 1 << 28;
pub const RCR_APP_ICV: u32 = 1 << 29;
pub const RCR_APP_MIC: u32 = 1 << 30;
pub const RCR_APP_FCS: u32 = 1 << 31;

/// AWDL 모니터/주입용 promiscuous RCR 값:
/// 모든 목적지(AAP) + 자기 주소 매치(APM, HW auto-ACK 전제) + 멀티/브로드캐스트,
/// data/mgmt/ctrl 수용, BSSID 필터 해제, PHY status 첨부(RSSI 용). CRC 오류 프레임은 거부.
/// FCS 첨부(APP_FCS): `RxPacket::payload()` 가 끝 4바이트를 FCS 로 제거하므로 필수 (rtl8xxxu 동일).
pub const RCR_PROMISC: u32 = RCR_AAP
    | RCR_APM
    | RCR_AM
    | RCR_AB
    | RCR_ADF
    | RCR_ACF
    | RCR_AMF
    | RCR_HTC_LOC_CTRL
    | RCR_APP_PHYSTS
    | RCR_APP_ICV
    | RCR_APP_MIC
    | RCR_APP_FCS;

// --- BB / RF (3-wire) ---
pub const REG_FPGA0_RF_MODE: u16 = 0x0800;
pub const REG_FPGA1_RF_MODE: u16 = 0x0900;
pub const FPGA_RF_MODE_BW40: u32 = 1 << 0;
pub const REG_FPGA0_ANALOG2: u16 = 0x0884;
pub const FPGA0_ANALOG2_20MHZ: u32 = 1 << 10;

pub const HSSI_PARM2_ADDR_MASK: u32 = 0x7F80_0000;
pub const HSSI_PARM2_ADDR_SHIFT: u32 = 23;
pub const HSSI_PARM2_EDGE_READ: u32 = 1 << 31;
pub const HSSI_PARM1_PI: u32 = 1 << 8;

/// RF 경로별 3-wire 레지스터 셋.
#[derive(Debug, Clone, Copy)]
pub struct RfPathRegs {
    pub hssi_parm1: u16,
    pub hssi_parm2: u16,
    pub lssi_parm: u16,
    pub hspi_read: u16,
    pub lssi_read: u16,
}

pub const RF_PATH_REGS: [RfPathRegs; 2] = [
    RfPathRegs { hssi_parm1: 0x0820, hssi_parm2: 0x0824, lssi_parm: 0x0840, hspi_read: 0x08B8, lssi_read: 0x08A0 },
    RfPathRegs { hssi_parm1: 0x0828, hssi_parm2: 0x082C, lssi_parm: 0x0844, hspi_read: 0x08BC, lssi_read: 0x08A4 },
];

/// RF6052 채널/대역폭 레지스터.
pub const RF_MODE_AG: u8 = 0x18;
pub const RF_MODE_AG_CHANNEL_MASK: u32 = 0xFF;
pub const RF_MODE_AG_BW_20MHZ: u32 = 1 << 10;
pub const RF_MODE_AG_BW_MASK: u32 = (1 << 10) | (1 << 11);
pub const RF_DATA_MASK: u32 = 0x000F_FFFF;
