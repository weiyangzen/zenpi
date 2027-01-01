//! Audited multi-arch FFI bridge (`<= 60 LOC`) for Raisin Wave-25 Pi-v3 usage kernel.

#[cfg(not(raisin_slab_native))]
use crate::usage_ledger::{encode_turn_rust, normalize_rust, scan_jsonl_rust};

#[cfg(raisin_slab_native)]
unsafe extern "C" {
    fn raisin_usage_normalize(r: *const u64, rl: u64, o: *mut u64, ol: u64) -> u64;
    fn raisin_usage_encode_turn(q: *const u8, ql: u64, o: *mut u8, ol: u64) -> u64;
    fn raisin_usage_scan_jsonl(b: *const u8, bl: u64, t: *mut u64, tl: u64) -> u64;
}

pub const fn is_native_ffi_active() -> bool {
    cfg!(raisin_slab_native)
}

pub const fn backend_name() -> &'static str {
    if cfg!(raisin_slab_native) {
        "raisin-usage-native-ffi"
    } else {
        "pure-rust-usage-v3"
    }
}

pub fn normalize(raw5: &[u64; 5], out6: &mut [u64; 6]) -> u64 {
    #[cfg(raisin_slab_native)]
    // SAFETY: `raw5` (5 u64s) and `out6` (6 u64s) are valid, non-overlapping slices.
    unsafe {
        raisin_usage_normalize(raw5.as_ptr(), 5, out6.as_mut_ptr(), 6)
    }
    #[cfg(not(raisin_slab_native))]
    normalize_rust(raw5, out6)
}

pub fn encode_turn(req: &[u8], out_buf: &mut [u8]) -> usize {
    #[cfg(raisin_slab_native)]
    // SAFETY: `req` is readable and `out_buf` is uniquely writable for their lengths.
    unsafe {
        raisin_usage_encode_turn(
            req.as_ptr(),
            req.len() as u64,
            out_buf.as_mut_ptr(),
            out_buf.len() as u64,
        ) as usize
    }
    #[cfg(not(raisin_slab_native))]
    encode_turn_rust(req, out_buf)
}

pub fn scan_jsonl(buf: &[u8], out_totals: &mut [u64; 6]) -> u64 {
    #[cfg(raisin_slab_native)]
    // SAFETY: `buf` is readable and `out_totals` (6 u64s) is uniquely writable.
    unsafe {
        raisin_usage_scan_jsonl(buf.as_ptr(), buf.len() as u64, out_totals.as_mut_ptr(), 6)
    }
    #[cfg(not(raisin_slab_native))]
    scan_jsonl_rust(buf, out_totals)
}
