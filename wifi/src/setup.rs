//! What the firmware is told after it's running and has its radio settings,
//! before it can scan (Linux's iwlwifi `iwl_run_unified_mvm_ucode` and
//! `iwl_mvm_up`, for the AX211 with firmware 89, which takes the MLD
//! commands):
//!
//! 1. Its own setup: "NVM" access (the card's stored settings) done, then
//!    its INIT_COMPLETE notification; then what the NVM says (bands,
//!    antennas, whether the firmware picks the country itself: LAR).
//! 2. Antennas, Bluetooth coexistence (the same chip does Bluetooth), the
//!    SoC's timing, temperature handling and power saving.
//! 3. Then the regulatory domain, the scan configuration and a MAC and
//!    link: see [`crate::scan`].

/// Commands (group, ID) and notifications.
pub const INIT_EXTENDED_CONFIG: (u8, u8) = (2, 0x03);
pub const NVM_ACCESS_COMPLETE: (u8, u8) = (0xC, 0x00);
pub const NVM_GET_INFO: (u8, u8) = (0xC, 0x02);
pub const INIT_COMPLETE: u8 = 0x04;
pub const TX_ANTENNAS: (u8, u8) = (0, 0x98);
pub const BT_CONFIG: (u8, u8) = (0, 0x9B);
pub const SOC_CONFIG: (u8, u8) = (2, 0x01);
pub const TEMPERATURE_THRESHOLDS: (u8, u8) = (4, 0x04);
pub const POWER_TABLE: (u8, u8) = (0, 0x77);
/// The firmware turning a command away.
pub const REPLY_ERROR: u8 = 0x02;

/// INIT_EXTENDED_CFG_CMD: the NVM will be read (bit 1).
pub fn init_extended_config() -> [u8; 4] {
    2u32.to_le_bytes()
}

/// TX_ANT_CONFIGURATION_CMD: the antennas to send with.
pub fn tx_antennas(antennas: u32) -> [u8; 4] {
    antennas.to_le_bytes()
}

/// BT_CONFIG version 6: Wi-Fi and Bluetooth sharing the radio, the way
/// Linux sets it (mode "NW"; SYNC2SCO, MPLUT and high band retention on).
pub fn bt_config() -> [u8; 8] {
    let mut bytes = [0u8; 8];
    bytes[..4].copy_from_slice(&1u32.to_le_bytes());
    bytes[4..].copy_from_slice(&0x15u32.to_le_bytes());
    bytes
}

/// SOC_CONFIGURATION_CMD version 2: an integrated chip (not discrete),
/// its long-latency crystal (the AX211 in laptops like HP's: low latency
/// flag and 12 ms), LTR applied after 2.5 ms.
pub fn soc_config(low_latency: bool, latency_us: u32) -> [u8; 8] {
    let flags: u32 = 2 << 2 | if low_latency { 1 << 1 } else { 0 };
    let mut bytes = [0u8; 8];
    bytes[..4].copy_from_slice(&flags.to_le_bytes());
    bytes[4..].copy_from_slice(&latency_us.to_le_bytes());
    bytes
}

/// TEMP_REPORTING_THRESHOLDS_CMD: none (the firmware handles overheating).
pub fn temperature_thresholds() -> [u8; 20] {
    [0; 20]
}

/// POWER_TABLE_CMD version 7: power saving `on` or off.
pub fn power_table(on: bool) -> [u8; 4] {
    [on as u8, 0, 0, 0]
}

/// What NVM_GET_INFO's answer (version 4) says.
#[derive(Debug, PartialEq, Eq)]
pub struct NvmInfo {
    pub otp_empty: bool,
    pub addresses: u8,
    pub band_24: bool,
    pub band_5: bool,
    pub wifi_6: bool,
    pub tx_antennas: u32,
    pub rx_antennas: u32,
    /// The firmware picks the regulatory domain itself (LAR).
    pub lar: bool,
}

pub fn nvm_info(answer: &[u8]) -> Option<NvmInfo> {
    if answer.len() < 28 {
        return None;
    }
    let word = |at: usize| u32::from_le_bytes(answer[at..at + 4].try_into().unwrap());
    let sku = word(8);
    Some(NvmInfo {
        otp_empty: word(0) & 1 != 0,
        addresses: answer[7],
        band_24: sku & 1 != 0,
        band_5: sku & 2 != 0,
        wifi_6: sku & 16 != 0,
        tx_antennas: word(12),
        rx_antennas: word(16),
        lar: word(20) != 0,
    })
}

/// The card's address from its registers: the "strap" pair, or the OTP
/// pair if that's no address (all zeros, or a group address).
pub fn address(strap: (u32, u32), otp: (u32, u32)) -> [u8; 6] {
    let from = |(high, low): (u32, u32)| {
        let h = high.to_be_bytes();
        let l = low.to_be_bytes();
        [h[0], h[1], h[2], h[3], l[2], l[3]]
    };
    let strap = from(strap);
    if strap != [0; 6] && strap[0] & 1 == 0 { strap } else { from(otp) }
}

/// A REPLY_ERROR: the error, and the sequence of the command it was about.
pub fn reply_error(data: &[u8]) -> Option<(u32, u8, u16)> {
    (data.len() >= 8).then(|| (u32::from_le_bytes(data[..4].try_into().unwrap()), data[4], u16::from_le_bytes([data[6], data[7]])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(init_extended_config(), [2, 0, 0, 0]);
        assert_eq!(bt_config(), [1, 0, 0, 0, 0x15, 0, 0, 0]);
        assert_eq!(soc_config(true, 12_000), [0x0A, 0, 0, 0, 0xE0, 0x2E, 0, 0]);
        assert_eq!(power_table(false), [0; 4]);
    }

    #[test]
    fn answers() {
        let mut answer = [0u8; 468];
        answer[7] = 1;
        answer[8] = 0b1_0011; // 2.4 and 5 GHz, Wi-Fi 6
        answer[12] = 3;
        answer[16] = 3;
        answer[20] = 1;
        let info = nvm_info(&answer).unwrap();
        assert_eq!(
            info,
            NvmInfo { otp_empty: false, addresses: 1, band_24: true, band_5: true, wifi_6: true, tx_antennas: 3, rx_antennas: 3, lar: true }
        );
        // The strap registers hold it: 12:34:56:78 and then 9a:bc in the low half.
        assert_eq!(address((0x1234_5678, 0x0000_9ABC), (0, 0)), [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC]);
        // Empty strap: the OTP's.
        assert_eq!(address((0, 0), (0x0011_2233, 0x4455)), [0x00, 0x11, 0x22, 0x33, 0x44, 0x55]);
        let mut error = [0u8; 20];
        error[0] = 5;
        error[4] = 0x0D;
        error[6] = 9;
        assert_eq!(reply_error(&error), Some((5, 0x0D, 9)));
    }
}
