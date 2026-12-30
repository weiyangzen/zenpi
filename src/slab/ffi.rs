//! Audited multi-arch FFI bridge (`<= 120 LOC`) for Raisin's Lean-4-certified
//! `raisin_slab_kernel.o` (`Linux x86_64`, `Linux aarch64`, `macOS aarch64` Mach-O).
//! Falls back cleanly with zero warnings to pure-Rust `SlabABI v1` everywhere else.

pub use crate::slab::abi::{
    FFI_SLAB_ERR_ALIGN as SLAB_ERR_ALIGN, FFI_SLAB_ERR_CRC as SLAB_ERR_CRC,
    FFI_SLAB_ERR_EXT_ID as SLAB_ERR_EXT_ID, FFI_SLAB_ERR_LEN as SLAB_ERR_LEN,
    FFI_SLAB_ERR_MAGIC as SLAB_ERR_MAGIC, FFI_SLAB_ERR_RECORD_KIND as SLAB_ERR_RECORD_KIND,
    FFI_SLAB_ERR_SPAN_OOB as SLAB_ERR_SPAN_OOB, FFI_SLAB_OK as SLAB_OK,
};
#[cfg(not(raisin_slab_native))]
use crate::slab::abi::{
    crc32c_update, scan_spine_abi_count, scatter_plan_abi, verify_frame_abi_code,
};

#[cfg(raisin_slab_native)]
unsafe extern "C" {
    fn raisin_slab_verify_frame(slab_ptr: *const u8, slab_len: u64, off: u32, len: u32) -> u64;
    fn raisin_slab_scan_spine(
        spine_ptr: *const u8,
        spine_len: u64,
        ext_sizes_ptr: *const u64,
        ext_sizes_len: u64,
    ) -> u64;
    fn raisin_slab_crc32c(seed: u32, buf_ptr: *const u8, buf_len: u64) -> u32;
    fn raisin_slab_scatter_plan(
        frame_ptr: *const u8,
        frame_len: u64,
        cache_ctrl_mask: u32,
        out_spans_ptr: *mut u64,
        out_spans_len: u64,
    ) -> u64;
}

pub const fn is_native_ffi_active() -> bool {
    cfg!(raisin_slab_native)
}

pub const fn backend_name() -> &'static str {
    if cfg!(raisin_slab_native) {
        "raisin-slab-native-ffi"
    } else {
        "pure-rust-slab-v1"
    }
}

pub fn verify_frame(slab: &[u8], off: u32, len: u32) -> u64 {
    #[cfg(raisin_slab_native)]
    // SAFETY: `slab` is a valid readable slice; C ABI takes (ptr, len) and never mutates.
    unsafe {
        raisin_slab_verify_frame(slab.as_ptr(), slab.len() as u64, off, len)
    }
    #[cfg(not(raisin_slab_native))]
    verify_frame_abi_code(slab, off, len)
}

pub fn scan_spine(spine: &[u8], ext_sizes: &[u64]) -> u64 {
    #[cfg(raisin_slab_native)]
    // SAFETY: `spine` and `ext_sizes` are valid readable slices passed by (ptr, len).
    unsafe {
        raisin_slab_scan_spine(
            spine.as_ptr(),
            spine.len() as u64,
            ext_sizes.as_ptr(),
            ext_sizes.len() as u64,
        )
    }
    #[cfg(not(raisin_slab_native))]
    scan_spine_abi_count(spine, ext_sizes)
}

pub fn crc32c_ffi(seed: u32, buf: &[u8]) -> u32 {
    #[cfg(raisin_slab_native)]
    // SAFETY: `buf` is a valid readable byte slice passed by (ptr, len).
    unsafe {
        raisin_slab_crc32c(seed, buf.as_ptr(), buf.len() as u64)
    }
    #[cfg(not(raisin_slab_native))]
    crc32c_update(seed, buf)
}

pub fn scatter_plan(frame: &[u8], cache_ctrl_mask: u32, out_spans: &mut [u64]) -> u64 {
    #[cfg(raisin_slab_native)]
    // SAFETY: `frame` is readable and `out_spans` is uniquely writable up to `out_spans.len()`.
    unsafe {
        raisin_slab_scatter_plan(
            frame.as_ptr(),
            frame.len() as u64,
            cache_ctrl_mask,
            out_spans.as_mut_ptr(),
            out_spans.len() as u64,
        )
    }
    #[cfg(not(raisin_slab_native))]
    scatter_plan_abi(frame, cache_ctrl_mask, out_spans)
}
