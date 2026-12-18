//! Whole-buffer zlib decoding using libdeflate 1.27 (Eric Biggers, MIT).
//! The alternate DirectStorage backend was adapted from dasidk/bandaid 1.0.7.

use std::ffi::{c_int, c_void};
use std::ptr::{NonNull, null_mut};

unsafe extern "C" {
    fn libdeflate_alloc_decompressor() -> *mut c_void;
    fn libdeflate_free_decompressor(decompressor: *mut c_void);
    fn libdeflate_zlib_decompress_ex(
        decompressor: *mut c_void,
        input: *const c_void,
        input_len: usize,
        output: *mut c_void,
        output_len: usize,
        consumed: *mut usize,
        written: *mut usize,
    ) -> c_int;
}

/// Decoder state owned by one worker.
pub struct Decompressor(NonNull<c_void>);

impl Decompressor {
    pub fn new() -> Option<Self> {
        // SAFETY: libdeflate returns an owned decompressor or null.
        NonNull::new(unsafe { libdeflate_alloc_decompressor() }).map(Self)
    }

    /// Decode the first complete stream. The output may be shorter than the destination.
    pub fn zlib(&mut self, input: &[u8], output: &mut [u8]) -> Result<usize, c_int> {
        let output_len = output.len();
        let mut scratch = [0];
        let destination = if output.is_empty() {
            &mut scratch[..]
        } else {
            output
        };
        let mut written = 0;
        // SAFETY: the state is exclusively borrowed, the slices provide valid,
        // disjoint buffers for their stated lengths, and written is writable.
        let status = unsafe {
            libdeflate_zlib_decompress_ex(
                self.0.as_ptr(),
                input.as_ptr().cast(),
                input.len(),
                destination.as_mut_ptr().cast(),
                destination.len(),
                null_mut(),
                &mut written,
            )
        };
        const INSUFFICIENT_SPACE: c_int = 3;
        match status {
            0 if written <= output_len => Ok(written),
            0 => Err(INSUFFICIENT_SPACE),
            error => Err(error),
        }
    }
}

impl Drop for Decompressor {
    fn drop(&mut self) {
        // SAFETY: this is the sole owner of the allocation.
        unsafe { libdeflate_free_decompressor(self.0.as_ptr()) };
    }
}
