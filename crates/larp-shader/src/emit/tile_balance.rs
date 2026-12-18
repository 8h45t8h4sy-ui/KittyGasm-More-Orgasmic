//! `CS_ShadowTileBalanceRTCost` (`7b2c3c1db2298f44`) with its tile loop
//! bounded to the console's register array. Adapted from larp-more-better 0.7.0 hotfix 1.
//!
//! The program (wave64, 8 x 6 threads, no LDS) first fills a 12-entry
//! register array, `v11..v22`, with slices 1 to 12 of a 3D texture, then reads
//! a range `(lo, hi)` from slice 0 and loops `for i in lo..=hi` reading entry
//! `i` (`v_movrels_b32` at 0x14e4). On the PC some lanes read ranges past 11 and
//! run to the compute loop cap; clamping `hi` to `min(hi, 11)` before the loop
//! entry test keeps every valid range (`hi <= 11`) bit-identical and limits
//! out-of-range lanes to at most 12 iterations:
//!
//! ```text
//! 0x114c  v_cmp_gt_u32 vcc, v28, v29   ->  v_min_u32 v29, 11, v29
//! 0x116c  v_mov_b32 v42, v32           ->  v_cmp_gt_u32 vcc, v28, v29
//! ```
//!
//! At `0x116c`, `v42` already holds `0` from `v32` at `0x112c` and is unmodified
//! between `0x114c` and `0x116c`; `vcc` and `v29` are unused between them and
//! `vcc` is first read by `s_or_b64` at `0x1170`.

use crate::native::{HwStage, NativeProgram};

/// First 16 hex digits of the container's BLAKE3 hash (`7b2c3c1db2298f44`).
const PROGRAM: u64 = 0x7b2c_3c1d_b229_8f44;
/// Console GFX10 code size in bytes.
const CODE_BYTES: usize = 11_648;
/// Loop entry test `v_cmp_gt_u32 vcc, v28, v29` (`lo > hi`).
const ENTRY_TEST: usize = 0x114c;
const ENTRY_TEST_WORD: u32 = 0x7d88_3b1c;
/// `v_mov_b32 v42, v32` (writes the `0` that `v42` already holds).
const SPARE: usize = 0x116c;
const SPARE_WORD: u32 = 0x7e54_0320;
/// `v_min_u32 v29, 11, v29` (VOP2 0x13, inline constant 11 = 128 + 11 as src0).
const CLAMP_WORD: u32 = 0x263a_3a8b;
/// Last valid index of the 12-entry `v11..v22` register array.
const LAST_INDEX: u32 = 11;
const _: () = assert!(CLAMP_WORD & 0x1ff == 128 + LAST_INDEX);

fn word(code: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(code[at..at + 4].try_into().unwrap())
}

/// Apply the correction before constructing IR, both offline and at runtime.
/// Check the original opcodes before hashing to keep unrelated programs cheap.
pub fn bound_shadow_tiles(container: &crate::Container, native: &mut NativeProgram) -> bool {
    patch(native, || super::by_hash::hash(container))
}

fn matches_program(native: &NativeProgram) -> bool {
    native.stage == HwStage::Cs
        && native.wave64
        && native.code.len() == CODE_BYTES
        && word(&native.code, ENTRY_TEST) == ENTRY_TEST_WORD
        && word(&native.code, SPARE) == SPARE_WORD
}

fn patch(native: &mut NativeProgram, hash: impl FnOnce() -> u64) -> bool {
    if !matches_program(native)
        || super::shader_opt() & super::TILE_BALANCE == 0
        || hash() != PROGRAM
    {
        return false;
    }
    let code = &mut native.code;
    code[ENTRY_TEST..ENTRY_TEST + 4].copy_from_slice(&CLAMP_WORD.to_le_bytes());
    code[SPARE..SPARE + 4].copy_from_slice(&ENTRY_TEST_WORD.to_le_bytes());
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx10;
    use crate::native::{ComputeIo, StageIo};

    fn names_at(code: &[u8]) -> (Option<&'static str>, Option<&'static str>) {
        let insts = gfx10::decode(code).unwrap();
        let at = |offset| {
            insts
                .iter()
                .find(|i| i.offset == offset)
                .and_then(gfx10::Instruction::name)
        };
        (at(ENTRY_TEST), at(SPARE))
    }

    #[test]
    fn only_the_program_is_bounded() {
        let mut code: Vec<u8> = (0..CODE_BYTES / 4)
            .flat_map(|i| {
                if i == CODE_BYTES / 4 - 1 {
                    0xbf81_0000u32
                } else {
                    0xbf80_0000
                }
                .to_le_bytes()
            })
            .collect();
        code[ENTRY_TEST..ENTRY_TEST + 4].copy_from_slice(&ENTRY_TEST_WORD.to_le_bytes());
        code[SPARE..SPARE + 4].copy_from_slice(&SPARE_WORD.to_le_bytes());
        let mut native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 80,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo {
                rsrc2: 0,
                threads: [8, 6, 1],
            }),
            code: code.clone(),
        };
        assert!(matches_program(&native));
        assert!(!patch(&mut native, || PROGRAM ^ 1));
        assert_eq!(native.code, code);
        native.wave64 = false;
        assert!(!matches_program(&native));
        native.wave64 = true;
        native.stage = HwStage::Ms;
        assert!(!matches_program(&native));
        native.stage = HwStage::Cs;
        native.code[SPARE] ^= 1;
        assert!(!matches_program(&native));
        native.code[SPARE] ^= 1;
        assert!(!super::super::with_shader_opt(0, || patch(
            &mut native,
            || PROGRAM
        )));
        assert!(super::super::with_shader_opt(
            super::super::TILE_BALANCE,
            || patch(&mut native, || PROGRAM)
        ));
        assert!(!matches_program(&native));
        assert_eq!(native.code[..ENTRY_TEST], code[..ENTRY_TEST]);
        assert_eq!(
            native.code[ENTRY_TEST + 4..SPARE],
            code[ENTRY_TEST + 4..SPARE]
        );
        assert_eq!(native.code[SPARE + 4..], code[SPARE + 4..]);
        assert_eq!(
            names_at(&native.code),
            (Some("v_min_u32"), Some("v_cmp_gt_u32"))
        );
        assert_eq!(
            native.code[SPARE..SPARE + 4],
            code[ENTRY_TEST..ENTRY_TEST + 4]
        );
    }

    #[test]
    fn inclusive_ranges_keep_all_valid_indices_and_never_exceed_twelve_iterations() {
        // Decode the inline operand from the word the patch actually emits.
        let limit = (CLAMP_WORD & 0x1ff) - 128;
        let iterations = |lo: u32, hi: u32| (u64::from(hi) + 1).saturating_sub(u64::from(lo));
        for lo in (0..=13).chain([u32::MAX]) {
            for hi in (0..=13).chain([u32::MAX]) {
                let count = iterations(lo, hi.min(limit));
                if hi <= 11 {
                    assert_eq!(count, iterations(lo, hi));
                }
                assert!(count <= 12);
                if lo > 11 {
                    assert_eq!(count, 0);
                }
            }
        }
        assert_eq!(iterations(0, u32::MAX.min(limit)), 12);
    }
}
