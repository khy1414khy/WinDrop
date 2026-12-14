//! MT76x2U 레지스터 맵 (Linux mt76 `mt76x02_regs.h`, `mt76x02_usb.h`, `mt76x2/mac.h`).
//!
//! USB 레지스터 주소의 상위 2비트는 벤더 요청 종류를 고른다(`MT_VEND_TYPE_*`).

pub const VEND_TYPE_EEPROM: u32 = 1 << 31;
pub const VEND_TYPE_CFG: u32 = 1 << 30;
pub const VEND_TYPE_MASK: u32 = VEND_TYPE_EEPROM | VEND_TYPE_CFG;

/// `MT_VEND_ADDR(CFG, addr)`: USB 컨트롤러 설정 공간.
pub const fn cfg(addr: u32) -> u32 {
    VEND_TYPE_CFG | addr
}

/// `MT_VEND_ADDR(EEPROM, addr)`: EEPROM/efuse 읽기 공간.
pub const fn eeprom(addr: u32) -> u32 {
    VEND_TYPE_EEPROM | addr
}

// enum mt_vendor_req
pub const VEND_DEV_MODE: u8 = 0x01;
pub const VEND_MULTI_WRITE: u8 = 0x06;
pub const VEND_MULTI_READ: u8 = 0x07;
pub const VEND_READ_EEPROM: u8 = 0x09;
pub const VEND_WRITE_FCE: u8 = 0x42;
pub const VEND_WRITE_CFG: u8 = 0x46;
pub const VEND_READ_CFG: u8 = 0x47;

/// `MT_VEND_DEV_MODE` wValue: MCU vendor reset.
pub const DEV_MODE_FW_RESET: u16 = 0x01;
/// `MT_VEND_DEV_MODE` wValue: load interrupt vector block (start firmware).
pub const DEV_MODE_LOAD_IVB: u16 = 0x12;

pub const ASIC_VERSION: u32 = 0x0000;
pub const EFUSE_CTRL: u32 = 0x0024;
pub const COEXCFG0: u32 = 0x0040;
pub const COEXCFG0_COEX_EN: u32 = 1 << 0;

pub const WLAN_FUN_CTRL: u32 = 0x0080;
pub const WLAN_FUN_CTRL_WLAN_EN: u32 = 1 << 0;
pub const WLAN_FUN_CTRL_WLAN_CLK_EN: u32 = 1 << 1;
pub const WLAN_FUN_CTRL_WLAN_RESET_RF: u32 = 1 << 2;
pub const WLAN_FUN_CTRL_FRC_WL_ANT_SEL: u32 = 1 << 5;

pub const WPDMA_GLO_CFG: u32 = 0x0208;
pub const WPDMA_GLO_CFG_TX_DMA_BUSY: u32 = 1 << 1;
pub const WPDMA_GLO_CFG_RX_DMA_BUSY: u32 = 1 << 3;
pub const DELAY_INT_CFG: u32 = 0x0210;
pub const WMM_AIFSN: u32 = 0x0214;
pub const WMM_CWMIN: u32 = 0x0218;
pub const WMM_CWMAX: u32 = 0x021c;
pub const WMM_TXOP_01: u32 = 0x0220;
pub const WMM_TXOP_23: u32 = 0x0224;
pub const TSO_CTRL: u32 = 0x0250;
pub const HEADER_TRANS_CTRL_REG: u32 = 0x0260;
pub const US_CYC_CFG: u32 = 0x02a4;
pub const US_CYC_CNT: u32 = 0xff;

pub const PBF_SYS_CTRL: u32 = 0x0400;
pub const PBF_CFG: u32 = 0x0404;
pub const PBF_TX_MAX_PCNT: u32 = 0x0408;
pub const PBF_RX_MAX_PCNT: u32 = 0x040c;

pub const MCU_CLOCK_CTL: u32 = 0x0708;
pub const MCU_COM_REG0: u32 = 0x0730;
pub const MCU_SEMAPHORE_03: u32 = 0x07bc;

pub const FCE_PSE_CTRL: u32 = 0x0800;
pub const FCE_WLAN_FLOW_CONTROL1: u32 = 0x0824;
pub const TX_CPU_FROM_FCE_BASE_PTR: u32 = 0x09a0;
pub const TX_CPU_FROM_FCE_MAX_COUNT: u32 = 0x09a4;
pub const TX_CPU_FROM_FCE_CPU_DESC_IDX: u32 = 0x09a8;
pub const FCE_PDMA_GLOBAL_CONF: u32 = 0x09c4;
pub const PAUSE_ENABLE_CONTROL1: u32 = 0x0a38;
pub const FCE_SKIP_FS: u32 = 0x0a6c;
/// `MT_VEND_WRITE_FCE` wIndex targets.
pub const FCE_DMA_ADDR: u16 = 0x0230;
pub const FCE_DMA_LEN: u16 = 0x0234;

pub const USB_U3DMA_CFG: u32 = 0x9018;
pub const USB_DMA_CFG_RX_BULK_AGG_TOUT: u32 = 0xff;
pub const USB_DMA_CFG_RX_DROP_OR_PAD: u32 = 1 << 18;
pub const USB_DMA_CFG_RX_BULK_AGG_EN: u32 = 1 << 21;
pub const USB_DMA_CFG_RX_BULK_EN: u32 = 1 << 22;
pub const USB_DMA_CFG_TX_BULK_EN: u32 = 1 << 23;
pub const USB_DMA_CFG_RX_BUSY: u32 = 1 << 30;
pub const USB_DMA_CFG_TX_BUSY: u32 = 1 << 31;

pub const MAC_CSR0: u32 = 0x1000;
pub const MAC_SYS_CTRL: u32 = 0x1004;
pub const MAC_SYS_CTRL_RESET_CSR: u32 = 1 << 0;
pub const MAC_SYS_CTRL_RESET_BBP: u32 = 1 << 1;
pub const MAC_SYS_CTRL_ENABLE_TX: u32 = 1 << 2;
pub const MAC_SYS_CTRL_ENABLE_RX: u32 = 1 << 3;
pub const MAC_ADDR_DW0: u32 = 0x1008;
pub const MAC_ADDR_DW1: u32 = 0x100c;
pub const MAC_ADDR_DW1_U2ME_MASK: u32 = 0xff << 16;
pub const MAC_BSSID_DW0: u32 = 0x1010;
pub const MAC_BSSID_DW1: u32 = 0x1014;
pub const MAC_BSSID_DW1_MBSS_MODE: u32 = 0x3 << 16;
pub const MAC_APC_BSSID0_L: u32 = 0x1090;
pub const MAC_APC_BSSID0_H: u32 = 0x1094;
pub const MAC_APC_BSSID0_H_EN: u32 = 1 << 16;
pub const MAX_LEN_CFG: u32 = 0x1018;
pub const AMPDU_MAX_LEN_20M1S: u32 = 0x1030;
pub const AMPDU_MAX_LEN_20M2S: u32 = 0x1034;

pub const XIFS_TIME_CFG: u32 = 0x1100;
pub const XIFS_TIME_CFG_OFDM_SIFS: u32 = 0xff << 8;
pub const BKOFF_SLOT_CFG: u32 = 0x1104;
pub const BEACON_TIME_CFG: u32 = 0x1114;
pub const BEACON_TIME_CFG_INTVAL: u32 = 0xffff;
pub const BEACON_TIME_CFG_TIMER_EN: u32 = 1 << 16;
pub const BEACON_TIME_CFG_SYNC_MODE: u32 = 0x3 << 17;
pub const BEACON_TIME_CFG_TBTT_EN: u32 = 1 << 19;
pub const BEACON_TIME_CFG_BEACON_TX: u32 = 1 << 20;
pub const TBTT_SYNC_CFG: u32 = 0x1118;
pub const TSF_TIMER_DW0: u32 = 0x111c;
pub const TSF_TIMER_DW1: u32 = 0x1120;
pub const CH_IDLE: u32 = 0x1130;
pub const CH_BUSY: u32 = 0x1134;

pub const MAC_STATUS: u32 = 0x1200;
pub const MAC_STATUS_TX: u32 = 1 << 0;
pub const MAC_STATUS_RX: u32 = 1 << 1;
pub const PWR_PIN_CFG: u32 = 0x1204;
pub const AUX_CLK_CFG: u32 = 0x120c;
pub const BB_PA_MODE_CFG0: u32 = 0x1214;
pub const BB_PA_MODE_CFG1: u32 = 0x1218;
pub const RF_PA_MODE_CFG0: u32 = 0x121c;
pub const RF_PA_MODE_CFG1: u32 = 0x1220;
pub const RF_PA_MODE_ADJ0: u32 = 0x1228;
pub const RF_PA_MODE_ADJ1: u32 = 0x122c;
pub const DACCLK_EN_DLY_CFG: u32 = 0x1264;

pub const EDCA_CFG_BASE: u32 = 0x1300;
pub const TX_PWR_CFG_0: u32 = 0x1314;
pub const TX_PWR_CFG_1: u32 = 0x1318;
pub const TX_PWR_CFG_2: u32 = 0x131c;
pub const TX_PWR_CFG_3: u32 = 0x1320;
pub const TX_PWR_CFG_4: u32 = 0x1324;
pub const TX_BAND_CFG: u32 = 0x132c;
pub const TX_PIN_CFG: u32 = 0x1328;
pub const TX_PIN_RF_ENABLE: u32 = 0x0005_0f0f; // TXANT, RXANT, RFTR_EN, TRSW_EN
pub const TX_BAND_CFG_UPPER_40M: u32 = 1 << 0;
pub const TX_BAND_CFG_5G: u32 = 1 << 1;
pub const TX_BAND_CFG_2G: u32 = 1 << 2;
pub const TX_SW_CFG0: u32 = 0x1330;
pub const TX_SW_CFG1: u32 = 0x1334;
pub const TX_SW_CFG2: u32 = 0x1338;
pub const TXOP_CTRL_CFG: u32 = 0x1340;
pub const TXOP_ED_CCA_EN: u32 = 1 << 20;
pub const TX_RTS_CFG: u32 = 0x1344;
pub const TX_RTS_CFG_RETRY_LIMIT: u32 = 0xff;
pub const TX_TIMEOUT_CFG: u32 = 0x1348;
pub const TX_TIMEOUT_CFG_ACKTO: u32 = 0xff << 8;
pub const BKOFF_SLOT_CFG_SLOTTIME: u32 = 0xff;
/// False-CCA counter (read-and-clear), `MT_RX_STAT_1_CCA_ERRORS`.
pub const RX_STAT_1: u32 = 0x1704;
pub const RX_STAT_1_CCA_ERRORS: u32 = 0xffff;
/// `MT_BBP_AGC_GAIN` in `MT_BBP(AGC, 8/9)`.
pub const BBP_AGC_GAIN: u32 = 0x7f << 8;
pub const TX_RETRY_CFG: u32 = 0x134c;
pub const TX_LINK_CFG: u32 = 0x1350;
pub const TX_CFACK_EN: u32 = 1 << 12;
pub const CCK_PROT_CFG: u32 = 0x1364;
pub const OFDM_PROT_CFG: u32 = 0x1368;
pub const MM20_PROT_CFG: u32 = 0x136c;
pub const MM40_PROT_CFG: u32 = 0x1370;
pub const GF20_PROT_CFG: u32 = 0x1374;
pub const GF40_PROT_CFG: u32 = 0x1378;
pub const EXP_ACK_TIME: u32 = 0x1380;
pub const HT_FBK_TO_LEGACY: u32 = 0x1384;
pub const TX0_RF_GAIN_CORR: u32 = 0x13a0;
pub const TX1_RF_GAIN_CORR: u32 = 0x13a4;
pub const TX_ALC_CFG_1: u32 = 0x13b4;
pub const TX_ALC_CFG_2: u32 = 0x13a8;
/// `MT_TX_ALC_CFG_1_TEMP_COMP` / `MT_TX_ALC_CFG_2_TEMP_COMP`.
pub const TX_ALC_CFG_TEMP_COMP: u32 = 0x3f;
pub const TX_ALC_CFG_3: u32 = 0x13ac;
pub const TX_ALC_CFG_0: u32 = 0x13b0;
pub const TX_ALC_CFG_0_CH_INIT_0: u32 = 0x3f;
pub const TX_ALC_CFG_0_CH_INIT_1: u32 = 0x3f << 8;
pub const TX_ALC_CFG_4: u32 = 0x13c0;
pub const TX_ALC_VGA3: u32 = 0x13c8;
pub const TX_PWR_CFG_7: u32 = 0x13d4;
pub const TX_PWR_CFG_8: u32 = 0x13d8;
pub const TX_PWR_CFG_9: u32 = 0x13dc;
pub const TX_PROT_CFG6: u32 = 0x13e0;
pub const TX_PROT_CFG7: u32 = 0x13e4;
pub const TX_PROT_CFG8: u32 = 0x13e8;
pub const PIFS_TX_CFG: u32 = 0x13ec;

pub const RX_FILTR_CFG: u32 = 0x1400;
pub const RX_FILTR_CFG_CRC_ERR: u32 = 1 << 0;
pub const RX_FILTR_CFG_PHY_ERR: u32 = 1 << 1;
pub const RX_FILTR_CFG_PROMISC: u32 = 1 << 2;
pub const RX_FILTR_CFG_OTHER_BSS: u32 = 1 << 3;
pub const RX_FILTR_CFG_VER_ERR: u32 = 1 << 4;
pub const RX_FILTR_CFG_MCAST: u32 = 1 << 5;
pub const RX_FILTR_CFG_BCAST: u32 = 1 << 6;
pub const RX_FILTR_CFG_DUP: u32 = 1 << 7;
/// CFACK, CFEND, ACK, CTS, RTS, PSPOLL, BA, BAR, CTRL_RSV drop bits.
pub const RX_FILTR_CFG_CTRL_FRAMES: u32 = 0x1ff << 8;
pub const AUTO_RSP_CFG: u32 = 0x1404;
pub const LEGACY_BASIC_RATE: u32 = 0x1408;
pub const HT_BASIC_RATE: u32 = 0x140c;
pub const HT_CTRL_CFG: u32 = 0x1410;
pub const EXT_CCA_CFG: u32 = 0x141c;
pub const EXT_CCA_CFG_CCA_ALL: u32 = 0xfff;
pub const TX_SW_CFG3: u32 = 0x1478;
pub const PN_PAD_MODE: u32 = 0x150c;
pub const TXOP_HLDR_ET: u32 = 0x1608;
pub const TXOP_HLDR_TX40M_BLK_EN: u32 = 1 << 1;
pub const VHT_HT_FBK_CFG1: u32 = 0x1638;
pub const PROT_AUTO_TX_CFG: u32 = 0x1648;

pub const WCID_ADDR_BASE: u32 = 0x1800;
pub const WCID_ATTR_BASE: u32 = 0x6800;
pub const SKEY_MODE_BASE_0: u32 = 0x7040;

// BBP blocks (`MT_BBP(type, n)`).
pub const BBP_CORE: u32 = 0x2000;
pub const BBP_IBI: u32 = 0x2100;
pub const BBP_AGC: u32 = 0x2300;
pub const BBP_TXO: u32 = 0x2600;
pub const BBP_TXBE: u32 = 0x2700;
pub const BBP_RXO: u32 = 0x2900;

pub const fn bbp(block: u32, n: u32) -> u32 {
    block + n * 4
}

/// `MT76XX_REV_E3` / `MT76XX_REV_E4` (low 16 bits of `MT_ASIC_VERSION`).
pub const REV_E3: u16 = 0x22;
pub const REV_E4: u16 = 0x33;
