//! Integer compression (contract D03): FOR bit packing of blocks of 128 `u32`
//! with one width per block, and VByte for the values that do not fill a block.

/// Number of values in a bit-packed block.
pub const BLOCK_LEN: usize = 128;

/// Number of bits needed to represent every value of `values` (0 if all are 0).
pub fn bit_width(values: &[u32]) -> u8 {
    let max = values.iter().fold(0u32, |acc, &v| acc | v);
    (32 - max.leading_zeros()) as u8
}

/// Bytes taken by a block of 128 values packed with `width` bits each.
pub const fn packed_len(width: u8) -> usize {
    BLOCK_LEN * width as usize / 8
}

/// Appends the 128 values packed with `width` bits each, least significant bit first.
pub fn pack(values: &[u32; BLOCK_LEN], width: u8, out: &mut Vec<u8>) {
    debug_assert!(width <= 32);
    let start = out.len();
    out.resize(start + packed_len(width), 0);
    if width == 0 {
        return;
    }
    let buf = &mut out[start..];
    let mut acc = 0u64;
    let mut bits = 0u32;
    let mut pos = 0;
    for &v in values {
        debug_assert!(width == 32 || v >> width == 0);
        acc |= u64::from(v) << bits;
        bits += u32::from(width);
        while bits >= 8 {
            buf[pos] = acc as u8;
            pos += 1;
            acc >>= 8;
            bits -= 8;
        }
    }
    debug_assert_eq!(bits, 0);
}

/// Bytes of the zero-padded copy that [`unpack`] reads: a full block of 32-bit
/// values plus the 8 bytes that the last word load can reach past it.
const PADDED_LEN: usize = BLOCK_LEN * 4 + 8;

/// Reads 128 values packed with `width` bits each from the start of `bytes`.
///
/// The packed bytes are copied into a zero-padded buffer, so every value is
/// one unaligned 8-byte load, a shift and a mask; the width is a constant of
/// each specialization, so LLVM unrolls the loop.
pub fn unpack(bytes: &[u8], width: u8, out: &mut [u32; BLOCK_LEN]) {
    assert!(width <= 32, "invalid bit width {width}");
    if width == 0 {
        out.fill(0);
        return;
    }
    let len = packed_len(width);
    let mut buf = [0u8; PADDED_LEN];
    buf[..len].copy_from_slice(&bytes[..len]);
    macro_rules! dispatch {
        ($($w:literal)*) => {
            match width {
                $($w => unpack_fixed::<$w>(&buf, out),)*
                _ => unreachable!(),
            }
        };
    }
    dispatch!(1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32);
}

#[inline(always)]
fn unpack_fixed<const W: usize>(buf: &[u8; PADDED_LEN], out: &mut [u32; BLOCK_LEN]) {
    let mask = (1u64 << W) - 1;
    for (i, o) in out.iter_mut().enumerate() {
        let bit = i * W;
        let byte = bit / 8;
        let word = u64::from_le_bytes(buf[byte..byte + 8].try_into().unwrap());
        *o = ((word >> (bit % 8)) & mask) as u32;
    }
}

/// Appends a block as one width byte followed by the packed values.
pub fn write_block(values: &[u32; BLOCK_LEN], out: &mut Vec<u8>) {
    let width = bit_width(values);
    out.push(width);
    pack(values, width, out);
}

/// Reads a block written by [`write_block`] at `*pos` and moves `*pos` past it.
pub fn read_block(bytes: &[u8], pos: &mut usize, out: &mut [u32; BLOCK_LEN]) {
    let width = bytes[*pos];
    *pos += 1;
    let len = packed_len(width);
    unpack(&bytes[*pos..*pos + len], width, out);
    *pos += len;
}

/// Appends `v` in VByte: 7 bits per byte, least significant first, high bit set
/// on every byte but the last.
pub fn write_vbyte(mut v: u32, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Reads one VByte value at `*pos` and moves `*pos` past it.
pub fn read_vbyte(bytes: &[u8], pos: &mut usize) -> u32 {
    let mut v = 0u32;
    let mut shift = 0;
    loop {
        let b = bytes[*pos];
        *pos += 1;
        v |= u32::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return v;
        }
        shift += 7;
        assert!(shift <= 28, "VByte value longer than 5 bytes");
    }
}

pub fn write_vbytes(values: &[u32], out: &mut Vec<u8>) {
    for &v in values {
        write_vbyte(v, out);
    }
}

pub fn read_vbytes(bytes: &[u8], pos: &mut usize, out: &mut [u32]) {
    for o in out {
        *o = read_vbyte(bytes, pos);
    }
}

/// Appends `values` as full bit-packed blocks of 128 followed by the rest in VByte.
/// The reader must know the number of values.
pub fn write_stream(values: &[u32], out: &mut Vec<u8>) {
    let mut chunks = values.chunks_exact(BLOCK_LEN);
    for chunk in &mut chunks {
        write_block(<&[u32; BLOCK_LEN]>::try_from(chunk).unwrap(), out);
    }
    write_vbytes(chunks.remainder(), out);
}

/// Reads `out.len()` values written by [`write_stream`] at `*pos`.
pub fn read_stream(bytes: &[u8], pos: &mut usize, out: &mut [u32]) {
    let mut chunks = out.chunks_exact_mut(BLOCK_LEN);
    for chunk in &mut chunks {
        read_block(
            bytes,
            pos,
            <&mut [u32; BLOCK_LEN]>::try_from(chunk).unwrap(),
        );
    }
    read_vbytes(bytes, pos, chunks.into_remainder());
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);

    impl Rng {
        fn next_u32(&mut self) -> u32 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (z ^ (z >> 31)) as u32
        }

        /// Values of varied magnitude: a random number of significant bits.
        fn varied(&mut self) -> u32 {
            let shift = self.next_u32() % 33;
            self.next_u32().checked_shr(shift).unwrap_or(0)
        }
    }

    fn mask(width: u8) -> u32 {
        if width == 32 {
            u32::MAX
        } else {
            (1u32 << width) - 1
        }
    }

    #[test]
    fn for_roundtrip_every_width() {
        let mut rng = Rng(7);
        for width in 0..=32u8 {
            for trial in 0..4 {
                let mut values = [0u32; BLOCK_LEN];
                for v in values.iter_mut() {
                    *v = rng.next_u32() & mask(width);
                }
                // Force the exact width and test the extremes.
                values[trial * 31] = mask(width);
                values[trial * 7 + 1] = 0;
                assert_eq!(bit_width(&values), width);

                let mut packed = vec![0xaa];
                pack(&values, width, &mut packed);
                assert_eq!(packed.len(), 1 + packed_len(width));
                let mut out = [u32::MAX; BLOCK_LEN];
                unpack(&packed[1..], width, &mut out);
                assert_eq!(out, values, "width {width}");

                let mut block = Vec::new();
                write_block(&values, &mut block);
                block.push(0x55);
                let mut pos = 0;
                let mut out = [u32::MAX; BLOCK_LEN];
                read_block(&block, &mut pos, &mut out);
                assert_eq!(out, values);
                assert_eq!(pos, block.len() - 1);
            }
        }
    }

    #[test]
    fn width_zero_takes_no_bytes() {
        let mut out = Vec::new();
        write_block(&[0; BLOCK_LEN], &mut out);
        assert_eq!(out, vec![0]);
    }

    #[test]
    fn vbyte_known_encodings() {
        let cases: [(u32, &[u8]); 5] = [
            (0, &[0x00]),
            (127, &[0x7f]),
            (128, &[0x80, 0x01]),
            (300, &[0xac, 0x02]),
            (u32::MAX, &[0xff, 0xff, 0xff, 0xff, 0x0f]),
        ];
        for (v, bytes) in cases {
            let mut out = Vec::new();
            write_vbyte(v, &mut out);
            assert_eq!(out, bytes, "{v}");
            let mut pos = 0;
            assert_eq!(read_vbyte(&out, &mut pos), v);
            assert_eq!(pos, bytes.len());
        }
    }

    #[test]
    fn vbyte_tails_of_1_to_127_values_roundtrip() {
        let mut rng = Rng(11);
        for n in 1..BLOCK_LEN {
            let mut values: Vec<u32> = (0..n).map(|_| rng.varied()).collect();
            values[0] = u32::MAX;
            values[n - 1] = 0;
            let mut out = vec![0x42];
            write_vbytes(&values, &mut out);
            out.push(0x42);
            let mut pos = 1;
            let mut back = vec![u32::MAX; n];
            read_vbytes(&out, &mut pos, &mut back);
            assert_eq!(back, values, "tail of {n}");
            assert_eq!(pos, out.len() - 1);
        }
    }

    #[test]
    fn stream_roundtrip_mixes_blocks_and_tail() {
        let mut rng = Rng(13);
        for n in [0, 1, 127, 128, 129, 255, 256, 257, 300, 640] {
            let values: Vec<u32> = (0..n).map(|_| rng.varied()).collect();
            let mut out = Vec::new();
            write_stream(&values, &mut out);
            let mut pos = 0;
            let mut back = vec![u32::MAX; n];
            read_stream(&out, &mut pos, &mut back);
            assert_eq!(back, values, "stream of {n}");
            assert_eq!(pos, out.len());
        }
    }
}
