//! Per-lane list slots for the tiled transmission light on 32-lane hosts.
//!
//! The console's tile-generating compute program puts each light tile into one of two lists.
//! The console takes a whole wave's slots with one counter add: the first lane adds the wave's
//! count and each lane writes at its rank in the wave on top of the counter's old value. On a
//! host of 32-lane waves the program runs as two waves; the second half's ranks start over and
//! overwrite slots the first half took. Those tiles then get no light for that frame, which
//! leaves rectangular dark gaps around objects that carry lamps.
//!
//! Here each lane adds one to the counter and writes the value it found. Every slot is still
//! handed out once and both counters finish at the same value; only the order of entries in a
//! list differs, and nothing reads that order. The mask exchange between the halves disappears
//! from both appends.
//!
//! The edit is made to the console program before translation: the instructions that stay (the
//! atomic add, the waits and the list-size load) move to the front of each append and the rest
//! of its words become no-ops. Branch targets and the code after the appends keep their
//! positions. Only a host whose waves have at most 32 lanes is affected;
//! `VICTORY_WATER_TILE_SLOTS=0` leaves every program byte as it was.

use std::ffi::OsStr;

use crate::native::{HwStage, NativeProgram};

/// The container identity (bytes 4..20 of its header).
pub(super) const CONTAINER: [u8; 16] = [
    0xf5, 0xd1, 0x0c, 0xde, 0x74, 0x33, 0x37, 0x82, 0xf3, 0x0f, 0x9b, 0xb5, 0x56, 0xc0, 0x73, 0xd4,
];
/// The program's length and the FNV-1a hash of its bytes.
const BYTES: usize = 2112;
const CODE: u64 = 0x377a_8d97_4fb8_631f;

/// The word whose source operand becomes the constant one, and the no-op word.
const MOVE: usize = 0x6c4;
const NOP: usize = 0x6d8;

/// An append: its span, and the pieces of the original code that stay, in order.
struct Append {
    body: std::ops::Range<usize>,
    kept: &'static [std::ops::Range<usize>],
}

/// Tiles without lamps: counter add, then the memory wait.
const FRONT: Append = Append { body: 0x6a8..0x704, kept: &[0x6dc..0x6e4, 0x6f0..0x6f4] };
/// Tiles with lamps: counter add, the list-size load, then the two waits.
const BACK: Append = Append {
    body: 0x70c..0x774,
    kept: &[0x740..0x748, 0x74c..0x754, 0x75c..0x760, 0x770..0x774],
};

/// Whether the rewrite is wanted. The unset switch keeps it on; only an explicit `0` turns it off.
fn enabled(value: Option<&OsStr>) -> bool {
    value != Some(OsStr::new("0"))
}

pub(super) fn on() -> bool {
    enabled(std::env::var_os("VICTORY_WATER_TILE_SLOTS").as_deref())
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// Whether `native` is the program this edit knows byte for byte.
fn known(native: &NativeProgram) -> bool {
    native.stage == HwStage::Cs && native.wave64 && native.code.len() == BYTES && fnv(&native.code) == CODE
}

/// Rewrites the two appends of the known program; every other program is left alone.
/// Returns whether the program changed.
pub(super) fn rewrite(native: &mut NativeProgram) -> bool {
    if !known(native) {
        return false;
    }
    rewrite_code(&mut native.code);
    true
}

/// The edit itself, kept apart from the identity check so a test can feed it synthetic bytes.
fn rewrite_code(code: &mut [u8]) {
    let before = code.to_vec();
    // The source operand's low bit picks the constant: clear is zero, set is one.
    let mut one: [u8; 4] = before[MOVE..MOVE + 4].try_into().expect("four bytes");
    one[0] |= 1;
    let nop: [u8; 4] = before[NOP..NOP + 4].try_into().expect("four bytes");
    for append in [FRONT, BACK] {
        let mut new = one.to_vec();
        for piece in append.kept {
            new.extend_from_slice(&before[piece.clone()]);
        }
        let body = &mut code[append.body];
        debug_assert!(new.len() <= body.len() && body.len().is_multiple_of(4));
        body[..new.len()].copy_from_slice(&new);
        for word in body[new.len()..].chunks_exact_mut(4) {
            word.copy_from_slice(&nop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{ComputeIo, StageIo};

    /// A synthetic program of the known length: the words the edit copies and uses as a no-op,
    /// plus a distinct marker in each piece it keeps, so the result can be read piece by piece.
    fn stand_in() -> Vec<u8> {
        let mut code = vec![0xa5; BYTES];
        // The low bit of this made-up operand is clear, as the constant zero's is.
        code[MOVE..MOVE + 4].copy_from_slice(&0x1234_5670u32.to_le_bytes());
        code[NOP..NOP + 4].copy_from_slice(&0x8765_4321u32.to_le_bytes());
        for (n, piece) in FRONT.kept.iter().chain(BACK.kept).enumerate() {
            code[piece.clone()].fill(n as u8 + 1);
        }
        code
    }

    #[test]
    fn the_switch_is_on_unless_it_is_explicitly_zero() {
        assert!(enabled(None));
        assert!(enabled(Some(OsStr::new("1"))));
        assert!(enabled(Some(OsStr::new(""))));
        assert!(!enabled(Some(OsStr::new("0"))));
    }

    #[test]
    fn an_unknown_program_is_left_alone() {
        let code = stand_in();
        let mut native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 32,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo { rsrc2: 0, threads: [8, 8, 1] }),
            code: code.clone(),
        };
        assert!(!rewrite(&mut native));
        assert_eq!(native.code, code);
    }

    #[test]
    fn each_append_keeps_its_span_and_its_shared_words() {
        let before = stand_in();
        let mut code = before.clone();
        rewrite_code(&mut code);

        let one = 0x1234_5671u32.to_le_bytes();
        let nop = 0x8765_4321u32.to_le_bytes();
        assert_eq!(code.len(), before.len());
        // Front: the one, the counter add (two marked words), the wait (one marked word).
        assert_eq!(&code[FRONT.body.start..FRONT.body.start + 4], &one);
        assert_eq!(&code[FRONT.body.start + 4..FRONT.body.start + 12], &[1; 8]);
        assert_eq!(&code[FRONT.body.start + 12..FRONT.body.start + 16], &[2; 4]);
        assert!(code[FRONT.body.start + 16..FRONT.body.end].chunks_exact(4).all(|w| w == nop));
        // Back: the one, the add, the size load and the two waits (marks 3 through 6).
        assert_eq!(&code[BACK.body.start..BACK.body.start + 4], &one);
        assert_eq!(&code[BACK.body.start + 4..BACK.body.start + 12], &[3; 8]);
        assert_eq!(&code[BACK.body.start + 12..BACK.body.start + 20], &[4; 8]);
        assert_eq!(&code[BACK.body.start + 20..BACK.body.start + 24], &[5; 4]);
        assert_eq!(&code[BACK.body.start + 24..BACK.body.start + 28], &[6; 4]);
        assert!(code[BACK.body.start + 28..BACK.body.end].chunks_exact(4).all(|w| w == nop));
        // Nothing outside the two appends moved.
        assert_eq!(&code[..FRONT.body.start], &before[..FRONT.body.start]);
        assert_eq!(&code[FRONT.body.end..BACK.body.start], &before[FRONT.body.end..BACK.body.start]);
        assert_eq!(&code[BACK.body.end..], &before[BACK.body.end..]);
    }
}
