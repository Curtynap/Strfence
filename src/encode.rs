//! The engine of [`crate::json`], [`crate::url`], [`crate::xml`], [`crate::csv`] and the writers
//! of [`crate::stream_encode`]: it measures, cuts and writes text in which some bytes turn into an
//! escape.
//!
//! A [`Format`] says what each byte turns into. The code here goes through the text in blocks of
//! 32 bytes, for which the compiler can use vector instructions.

// Most functions here are a part of a loop, and a call would cost more than they do.
#![allow(clippy::inline_always)]

use core::fmt;

use crate::floor_char_boundary;

/// Input bytes that are handled together. They turn into at most 6 * 32 bytes, which a `u8` counts.
pub(crate) const BLOCK: usize = 32;

/// An escaping format.
pub(crate) trait Format {
    /// What every byte turns into. This and [`Self::LENS`] are `static` items, because a program
    /// can hold several copies of a constant.
    const UNITS: &'static Units;
    /// [`Units::lens`] of [`Self::UNITS`].
    const LENS: &'static [u8; 256];

    /// Returns by how much the output of `byte` is longer than one byte. [`Self::LENS`] says so
    /// too, but the compiler can do this arithmetic for a whole block at once.
    fn extra(byte: u8) -> u8;

    /// Writes the escape of `byte` with one call. A text of known length is cheaper to write than
    /// one from the table.
    fn write_escape(writer: &mut impl fmt::Write, byte: u8) -> fmt::Result;
}

/// What every byte turns into: itself, or an escape of two to six bytes. The last of the eight
/// bytes is the length of this output.
pub(crate) struct Units([[u8; 8]; 256]);

impl Units {
    /// Every byte stays as it is.
    pub(crate) const PLAIN: Self = {
        let mut units = [[0, 0, 0, 0, 0, 0, 0, 1]; 256];
        let mut byte = 0_u8;
        loop {
            units[byte as usize][0] = byte;
            if byte == u8::MAX {
                break Self(units);
            }
            byte += 1;
        }
    };

    /// Makes `byte` turn into `output`.
    pub(crate) const fn escape(mut self, byte: u8, output: &[u8]) -> Self {
        let mut unit = [0; 8];
        while (unit[7] as usize) < output.len() {
            unit[unit[7] as usize] = output[unit[7] as usize];
            unit[7] += 1;
        }
        self.0[byte as usize] = unit;
        self
    }

    /// Returns the length of the output of each byte.
    pub(crate) const fn lens(&self) -> [u8; 256] {
        let mut lens = [0; 256];
        let mut byte = 0;
        while byte < 256 {
            lens[byte] = self.0[byte][7];
            byte += 1;
        }
        lens
    }
}

/// Returns the length of the output of `block`.
#[inline(always)]
pub(crate) fn block_len<F: Format>(block: &[u8; BLOCK]) -> usize {
    let mut extra = 0_u8;
    for &byte in block {
        extra += F::extra(byte);
    }
    BLOCK + usize::from(extra)
}

/// Returns how many bytes can be taken from the front of `bytes` before `accept` refuses.
///
/// `accept` gets the sum of the `lens` of a few bytes, or the `block_len` of a whole block. It has
/// to agree exactly if it would agree to these bytes one after the other.
#[inline(always)]
pub(crate) fn scan(
    bytes: &[u8],
    lens: &[u8; 256],
    block_len: impl Fn(&[u8; BLOCK]) -> usize,
    mut accept: impl FnMut(usize) -> bool,
) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    let mut rest = bytes;
    while let Some((block, tail)) = rest.split_first_chunk() {
        if !accept(block_len(block)) {
            break;
        }
        rest = tail;
    }
    while step::<8>(&mut rest, lens, &mut accept) {}
    // Fewer than eight bytes can follow now. One step of each size finds them.
    step::<4>(&mut rest, lens, &mut accept);
    step::<2>(&mut rest, lens, &mut accept);
    step::<1>(&mut rest, lens, &mut accept);
    bytes.len() - rest.len()
}

/// Takes `N` bytes off the front of `rest` if `accept` agrees to the sum of their `lens`.
#[inline(always)]
fn step<const N: usize>(
    rest: &mut &[u8],
    lens: &[u8; 256],
    accept: &mut impl FnMut(usize) -> bool,
) -> bool {
    let Some((bytes, tail)) = rest.split_first_chunk::<N>() else {
        return false;
    };
    let len = bytes
        .iter()
        .map(|&byte| usize::from(lens[usize::from(byte)]));
    let accepted = accept(len.sum());
    if accepted {
        *rest = tail;
    }
    accepted
}

/// Returns the length of the output of `input`, saturating at `usize::MAX`.
#[inline(always)]
pub(crate) fn encoded_len<F: Format>(input: &str) -> usize {
    let mut total = 0_usize;
    scan(input.as_bytes(), F::LENS, block_len::<F>, |len| {
        total = total.saturating_add(len);
        true
    });
    total
}

/// Returns `input` if its output fits `max` bytes, and otherwise the longest prefix, up to a
/// character boundary, whose output leaves `suffix` of them free; and the length of that output.
#[inline(always)]
pub(crate) fn clamp<F: Format>(input: &str, max: usize, suffix: usize) -> (&str, usize) {
    let (end, len) = take::<F>(input, max, suffix);
    if end == input.len() {
        return (input, len);
    }
    back_off::<F>(input, end, len, max.saturating_sub(suffix))
}

/// Returns how many bytes of `input` have an output that fits `max` bytes, and its length. If that
/// is not all of `input`, [`back_off`] has to follow.
#[inline(always)]
pub(crate) fn take<F: Format>(input: &str, max: usize, suffix: usize) -> (usize, usize) {
    let (part, max) = window(input, max, suffix);
    let mut room = max;
    let end = scan(part.as_bytes(), F::LENS, block_len::<F>, |len| {
        let fits = len <= room;
        if fits {
            room -= len;
        }
        fits
    });
    (end, max - room)
}

/// Returns the part of `input` that [`take`] has to look at, and how long its output may be.
///
/// No output is shorter than its input. So an input longer than `max` needs the suffix for sure,
/// and the bytes past what is left of `max` cannot fit.
#[inline(always)]
pub(crate) fn window(input: &str, max: usize, suffix: usize) -> (&str, usize) {
    if input.len() <= max {
        return (input, max);
    }
    let max = max.saturating_sub(suffix);
    (prefix(input, max), max)
}

/// Returns at most the first `end` bytes of `input`, up to a character boundary.
#[inline(always)]
fn prefix(input: &str, end: usize) -> &str {
    let end = floor_char_boundary(input, end);
    input.get(..end).unwrap_or_default()
}

/// Shortens the first `end` bytes of `input`, whose output takes `len` bytes, until it takes at
/// most `limit` and they end at a character boundary. Returns them and the new length.
#[inline(always)]
pub(crate) fn back_off<F: Format>(
    input: &str,
    end: usize,
    mut len: usize,
    limit: usize,
) -> (&str, usize) {
    if len == end {
        // All of these bytes stay as they are.
        let kept = prefix(input, limit.min(end));
        return (kept, kept.len());
    }
    let mut kept = input.as_bytes().get(..end).unwrap_or_default();
    while let Some((&last, before)) = kept.split_last() {
        if len <= limit && input.is_char_boundary(kept.len()) {
            break;
        }
        len -= usize::from(F::LENS[usize::from(last)]);
        kept = before;
    }
    (input.get(..kept.len()).unwrap_or_default(), len)
}

/// Writes the output of `input` to `writer`, with one call for each run of bytes that stay as
/// they are and one for each escape.
pub(crate) fn write<F: Format>(writer: &mut impl fmt::Write, input: &str) -> fmt::Result {
    let bytes = input.as_bytes();
    // `bytes[run..at]` stay as they are and are not written yet.
    let (mut at, mut run) = (0, 0);
    while let Some(block) = bytes[at..].first_chunk() {
        let mut escapes = escapes::<F>(block);
        while escapes != 0 {
            run = write_to::<F>(writer, input, run, at + escapes.trailing_zeros() as usize)?;
            escapes &= escapes - 1;
        }
        at += BLOCK;
    }
    while let Some(&byte) = bytes.get(at) {
        if F::LENS[usize::from(byte)] > 1 {
            run = write_to::<F>(writer, input, run, at)?;
        }
        at += 1;
    }
    if run < at {
        writer.write_str(&input[run..])?;
    }
    Ok(())
}

/// Returns one bit for each byte of `block`, set if the byte turns into an escape.
#[inline(always)]
fn escapes<F: Format>(block: &[u8; BLOCK]) -> u32 {
    if block_len::<F>(block) == BLOCK {
        return 0;
    }
    let mut flags = [0; BLOCK];
    for (flag, &byte) in flags.iter_mut().zip(block) {
        *flag = u8::from(F::extra(byte) > 0);
    }
    // Each byte of a word is 0 or 1. The product has these bits side by side in its top byte.
    flags.chunks_exact(8).rev().fold(0, |escapes, word| {
        let word = u64::from_le_bytes(word.try_into().unwrap());
        escapes << 8 | (word.wrapping_mul(0x0102_0408_1020_4080) >> 56) as u32
    })
}

/// Writes `input[run..at]` as it is, and then the escape of the byte at `at`. Returns the position
/// after that.
#[inline(always)]
fn write_to<F: Format>(
    writer: &mut impl fmt::Write,
    input: &str,
    run: usize,
    at: usize,
) -> Result<usize, fmt::Error> {
    if run < at {
        writer.write_str(&input[run..at])?;
    }
    F::write_escape(writer, input.as_bytes()[at])?;
    Ok(at + 1)
}

/// Writes the output of `input` to `out`, which has exactly its length.
#[inline(always)]
pub(crate) fn fill<F: Format>(out: &mut [u8], input: &str) {
    if out.len() == input.len() {
        out.copy_from_slice(input.as_bytes());
    } else if input.len() < 8 {
        let mut buffer = [0; SHORT];
        let len = encode::<F, SHORT>(input.as_bytes(), &mut buffer);
        out.copy_from_slice(&buffer[..len]);
    } else {
        fill_blocks::<F>(out, input.as_bytes());
    }
}

/// [`fill`] for a longer input with escapes.
#[inline(never)]
fn fill_blocks<F: Format>(mut out: &mut [u8], mut input: &[u8]) {
    let mut buffer = [0; LONG];
    while let Some((block, tail)) = input.split_first_chunk() {
        let output = if block_len::<F>(block) == BLOCK {
            &block[..]
        } else {
            let len = encode::<F, LONG>(block, &mut buffer);
            &buffer[..len]
        };
        let (now, later) = out.split_at_mut(output.len());
        now.copy_from_slice(output);
        (out, input) = (later, tail);
    }
    let len = encode::<F, LONG>(input, &mut buffer);
    out.copy_from_slice(&buffer[..len]);
}

/// The sizes of the buffer for [`encode`] with at most 8 bytes of input, and with a block: one unit
/// for each of them, and one more.
pub(crate) const SHORT: usize = 8 * 8 + 8;
const LONG: usize = 8 * BLOCK + 8;

/// Writes the output of `bytes` to the start of `buffer` and returns its length. This needs no
/// decision for a byte, so it takes the same time for any text.
#[inline(always)]
pub(crate) fn encode<F: Format, const N: usize>(bytes: &[u8], buffer: &mut [u8; N]) -> usize {
    let mut len = 0;
    for &byte in bytes {
        // This never happens. Without it, compilers unroll the loop, and the preparation for that
        // takes longer than a few bytes do.
        if N == SHORT && len >= N - 8 {
            break;
        }
        // This stores all eight bytes of a unit, and the next one overwrites those that are too
        // many. The remainder is `len` itself. It tells the compiler that the store is in bounds.
        let unit = F::UNITS.0[usize::from(byte)];
        buffer[len % (N - 8)..][..8].copy_from_slice(&unit);
        len += usize::from(unit[7]);
    }
    len
}

#[cfg(test)]
mod tests {
    use core::fmt;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use std::string::String;
    use std::vec::Vec;

    use super::{BLOCK, Format, Units, block_len, clamp, encoded_len, fill, scan, write};
    use crate::csv::Quoted;
    use crate::json::Json;
    use crate::stream_encode::NulSanitized;
    use crate::url::Url;
    use crate::xml::Xml;

    /// Remembers each call.
    #[derive(Default)]
    struct Calls(Vec<String>);

    impl fmt::Write for Calls {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            self.0.push(text.into());
            Ok(())
        }
    }

    fn output<F: Format>(byte: u8) -> Vec<u8> {
        F::UNITS.0[usize::from(byte)][..usize::from(F::LENS[usize::from(byte)])].to_vec()
    }

    #[test]
    fn a_format_says_the_same_in_its_table_its_arithmetic_and_its_texts() {
        fn check<F: Format>() {
            assert_eq!(F::UNITS.lens(), *F::LENS);
            for byte in 0..=u8::MAX {
                let output = output::<F>(byte);
                assert_eq!(output.len(), 1 + usize::from(F::extra(byte)), "{byte:#x}");
                assert!(output.len() <= 6, "{byte:#x}");
                let block = [byte; BLOCK];
                assert_eq!(block_len::<F>(&block), BLOCK * output.len(), "{byte:#x}");
                if output.len() == 1 {
                    assert_eq!(output, [byte]);
                    continue;
                }
                let mut calls = Calls::default();
                F::write_escape(&mut calls, byte).unwrap();
                assert_eq!(calls.0.len(), 1, "{byte:#x}");
                assert_eq!(calls.0[0].as_bytes(), output, "{byte:#x}");
            }
        }
        check::<Json>();
        check::<Url>();
        check::<Xml>();
        check::<Quoted>();
        check::<NulSanitized>();
    }

    #[test]
    fn scan_takes_as_many_bytes_as_one_step_at_a_time() {
        // Each byte counts as its value, so that the limits fall between any two bytes.
        let mut lens = [0; 256];
        for (len, byte) in lens.iter_mut().zip(0..=u8::MAX) {
            *len = byte;
        }
        let sum = |bytes: &[u8]| bytes.iter().map(|&byte| usize::from(byte)).sum::<usize>();
        let bytes: Vec<u8> = (0..100).map(|index| 1 + index % 5).collect();
        for count in 0..=bytes.len() {
            let bytes = &bytes[..count];
            for limit in 0..=3 * count + 1 {
                let mut room = limit;
                let taken = scan(
                    bytes,
                    &lens,
                    |block| sum(block),
                    |len| {
                        let fits = len <= room;
                        if fits {
                            room -= len;
                        }
                        fits
                    },
                );
                let context = (count, limit);
                assert_eq!(limit - room, sum(&bytes[..taken]), "{context:?}");
                assert!(
                    taken == count || sum(&bytes[..=taken]) > limit,
                    "{context:?}"
                );
            }
        }
    }

    #[test]
    fn clamp_looks_only_at_bytes_that_can_fit() {
        static SEEN: AtomicUsize = AtomicUsize::new(0);
        struct Counting;
        impl Format for Counting {
            const UNITS: &'static Units = &Units::PLAIN;
            const LENS: &'static [u8; 256] = &Units::PLAIN.lens();
            fn extra(_: u8) -> u8 {
                SEEN.fetch_add(1, Ordering::Relaxed);
                0
            }
            fn write_escape(_: &mut impl fmt::Write, _: u8) -> fmt::Result {
                Ok(())
            }
        }
        let text = "a".repeat(1000);
        for max in 0..=300 {
            for suffix in [0, 3, 40] {
                SEEN.store(0, Ordering::Relaxed);
                let (prefix, _) = clamp::<Counting>(&text, max, suffix);
                assert_eq!(prefix.len(), max.saturating_sub(suffix));
                let seen = SEEN.load(Ordering::Relaxed);
                assert!(seen <= max, "max {max}, suffix {suffix}: {seen}");
            }
        }
    }

    #[test]
    fn clamp_is_exact_at_the_end_of_usize() {
        for max in [usize::MAX - 1, usize::MAX] {
            for suffix in [0, 1, usize::MAX - 1, usize::MAX] {
                assert_eq!(clamp::<Xml>("a&b", max, suffix), ("a&b", 7));
            }
        }
        assert_eq!(clamp::<Xml>("a&b", 6, usize::MAX), ("", 0));
        assert_eq!(clamp::<Xml>("a&b", 2, usize::MAX), ("", 0));
    }

    #[test]
    fn every_way_to_write_gives_the_same_output_around_a_block() {
        fn check<F: Format>(text: &str) {
            let expected: Vec<u8> = text.bytes().flat_map(output::<F>).collect();
            assert_eq!(encoded_len::<F>(text), expected.len(), "{text:?}");
            let mut calls = Calls::default();
            write::<F>(&mut calls, text).unwrap();
            assert_eq!(calls.0.concat().as_bytes(), expected, "{text:?}");
            let mut out = std::vec![0; expected.len()];
            fill::<F>(&mut out, text);
            assert_eq!(out, expected, "{text:?}");
        }
        for count in 0..=2 * BLOCK + 1 {
            let plain = "a".repeat(count);
            for special in ["\"", "\u{1}", "&", "\u{e9}", "\u{1f980}"] {
                let texts = [
                    special.repeat(count),
                    std::format!("{plain}{special}"),
                    std::format!("{special}{plain}"),
                ];
                for text in &texts {
                    check::<Json>(text);
                    check::<Url>(text);
                    check::<Xml>(text);
                }
            }
        }
    }
}
