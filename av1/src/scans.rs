//! The coefficient scans (from the generated tables), all as u16, and the
//! get_default_scan / get_mrow_scan / get_mcol_scan functions.

use crate::tables::*;

const fn widen<const N: usize>(a: &[u8; N]) -> [u16; N] {
    let mut out = [0u16; N];
    let mut i = 0;
    while i < N {
        out[i] = a[i] as u16;
        i += 1;
    }
    out
}

pub static DEFAULT_4X4: [u16; 16] = widen(&Default_Scan_4x4);
pub static DEFAULT_4X8: [u16; 32] = widen(&Default_Scan_4x8);
pub static DEFAULT_8X4: [u16; 32] = widen(&Default_Scan_8x4);
pub static DEFAULT_8X8: [u16; 64] = widen(&Default_Scan_8x8);
pub static DEFAULT_8X16: [u16; 128] = widen(&Default_Scan_8x16);
pub static DEFAULT_16X8: [u16; 128] = widen(&Default_Scan_16x8);
pub static DEFAULT_16X16: [u16; 256] = widen(&Default_Scan_16x16);
pub static DEFAULT_16X32: [u16; 512] = Default_Scan_16x32;
pub static DEFAULT_32X16: [u16; 512] = Default_Scan_32x16;
pub static DEFAULT_32X32: [u16; 1024] = Default_Scan_32x32;
pub static DEFAULT_4X16: [u16; 64] = widen(&Default_Scan_4x16);
pub static DEFAULT_16X4: [u16; 64] = widen(&Default_Scan_16x4);
pub static DEFAULT_8X32: [u16; 256] = widen(&Default_Scan_8x32);
pub static DEFAULT_32X8: [u16; 256] = widen(&Default_Scan_32x8);

pub static MROW_4X4: [u16; 16] = widen(&Mrow_Scan_4x4);
pub static MROW_4X8: [u16; 32] = widen(&Mrow_Scan_4x8);
pub static MROW_8X4: [u16; 32] = widen(&Mrow_Scan_8x4);
pub static MROW_8X8: [u16; 64] = widen(&Mrow_Scan_8x8);
pub static MROW_8X16: [u16; 128] = widen(&Mrow_Scan_8x16);
pub static MROW_16X8: [u16; 128] = widen(&Mrow_Scan_16x8);
pub static MROW_16X16: [u16; 256] = widen(&Mrow_Scan_16x16);
pub static MROW_4X16: [u16; 64] = widen(&Mrow_Scan_4x16);
pub static MROW_16X4: [u16; 64] = widen(&Mrow_Scan_16x4);

pub static MCOL_4X4: [u16; 16] = widen(&Mcol_Scan_4x4);
pub static MCOL_4X8: [u16; 32] = widen(&Mcol_Scan_4x8);
pub static MCOL_8X4: [u16; 32] = widen(&Mcol_Scan_8x4);
pub static MCOL_8X8: [u16; 64] = widen(&Mcol_Scan_8x8);
pub static MCOL_8X16: [u16; 128] = widen(&Mcol_Scan_8x16);
pub static MCOL_16X8: [u16; 128] = widen(&Mcol_Scan_16x8);
pub static MCOL_16X16: [u16; 256] = widen(&Mcol_Scan_16x16);
pub static MCOL_4X16: [u16; 64] = widen(&Mcol_Scan_4x16);
pub static MCOL_16X4: [u16; 64] = widen(&Mcol_Scan_16x4);

pub fn default_scan(tx_sz: usize) -> &'static [u16] {
    match tx_sz {
        TX_4X4 => &DEFAULT_4X4,
        TX_4X8 => &DEFAULT_4X8,
        TX_8X4 => &DEFAULT_8X4,
        TX_8X8 => &DEFAULT_8X8,
        TX_8X16 => &DEFAULT_8X16,
        TX_16X8 => &DEFAULT_16X8,
        TX_16X16 => &DEFAULT_16X16,
        TX_16X32 => &DEFAULT_16X32,
        TX_32X16 => &DEFAULT_32X16,
        TX_4X16 => &DEFAULT_4X16,
        TX_16X4 => &DEFAULT_16X4,
        TX_8X32 => &DEFAULT_8X32,
        TX_32X8 => &DEFAULT_32X8,
        _ => &DEFAULT_32X32,
    }
}

pub fn mrow_scan(tx_sz: usize) -> &'static [u16] {
    match tx_sz {
        TX_4X4 => &MROW_4X4,
        TX_4X8 => &MROW_4X8,
        TX_8X4 => &MROW_8X4,
        TX_8X8 => &MROW_8X8,
        TX_8X16 => &MROW_8X16,
        TX_16X8 => &MROW_16X8,
        TX_16X16 => &MROW_16X16,
        TX_4X16 => &MROW_4X16,
        _ => &MROW_16X4,
    }
}

pub fn mcol_scan(tx_sz: usize) -> &'static [u16] {
    match tx_sz {
        TX_4X4 => &MCOL_4X4,
        TX_4X8 => &MCOL_4X8,
        TX_8X4 => &MCOL_8X4,
        TX_8X8 => &MCOL_8X8,
        TX_8X16 => &MCOL_8X16,
        TX_16X8 => &MCOL_16X8,
        TX_16X16 => &MCOL_16X16,
        TX_4X16 => &MCOL_4X16,
        _ => &MCOL_16X4,
    }
}
