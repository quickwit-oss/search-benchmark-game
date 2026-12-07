//! BM25 (contract §4.3, D30, D31) and the one-byte length norm.
//!
//! This is the only implementation of the formula: the indexer uses it for the
//! block-max bounds and the query side for the scores, so both perform the same
//! `f32` operations in the same order.

pub const K1: f32 = 1.2;
pub const B: f32 = 0.75;

/// Largest 4-bit-mantissa code of a non-negative `i32` (Lucene's `MAX_INT4`).
const MAX_INT4: u32 = long_to_int4(i32::MAX as u64);
/// Byte values below this one encode the length exactly.
const NUM_FREE_VALUES: u32 = 255 - MAX_INT4;

/// Float-like encoding with 3 explicit mantissa bits; codes below 8 are exact.
const fn long_to_int4(i: u64) -> u32 {
    let num_bits = 64 - i.leading_zeros();
    if num_bits < 4 {
        i as u32
    } else {
        let shift = num_bits - 4;
        // Keep the 4 most significant bits and drop the implicit leading one.
        let mantissa = (i >> shift) as u32 & 0x07;
        // Shift + 1 because exponent 0 is reserved for exact small values.
        mantissa | ((shift + 1) << 3)
    }
}

const fn int4_to_long(i: u32) -> u64 {
    let mantissa = (i & 0x07) as u64;
    let exponent = i >> 3;
    if exponent == 0 {
        mantissa
    } else {
        (mantissa | 0x08) << (exponent - 1)
    }
}

/// Lucene's `SmallFloat.intToByte4`: lengths below 24 are exact, larger ones
/// are rounded down to a 4-bit mantissa. Saturates at `i32::MAX`.
pub fn int_to_byte4(i: u32) -> u8 {
    let i = i.min(i32::MAX as u32);
    if i < NUM_FREE_VALUES {
        i as u8
    } else {
        (NUM_FREE_VALUES + long_to_int4(u64::from(i - NUM_FREE_VALUES))) as u8
    }
}

/// Lucene's `SmallFloat.byte4ToInt`, the inverse of [`int_to_byte4`] on its image.
pub fn byte4_to_int(b: u8) -> u32 {
    let i = u32::from(b);
    if i < NUM_FREE_VALUES {
        i
    } else {
        NUM_FREE_VALUES + int4_to_long(i - NUM_FREE_VALUES) as u32
    }
}

/// `ln(1 + (N - df + 0.5) / (df + 0.5))`.
pub fn idf(df: u64, num_docs: u64) -> f32 {
    let x = (num_docs - df) as f32 + 0.5;
    (1.0 + x / (df as f32 + 0.5)).ln()
}

/// `total_tokens / N`, or 0 for an empty index.
pub fn avgdl(total_tokens: u64, num_docs: u64) -> f32 {
    if num_docs == 0 {
        0.0
    } else {
        total_tokens as f32 / num_docs as f32
    }
}

/// BM25 of one term or phrase with a fixed `idf` and `avgdl`.
#[derive(Debug, Clone)]
pub struct Bm25 {
    /// `idf · (k1 + 1)`.
    weight: f32,
    /// `k1 · (1 - b + b · dl / avgdl)` for each norm byte.
    norm_factor: [f32; 256],
}

impl Bm25 {
    /// For a phrase, `idf` is the sum of the idf of its terms.
    pub fn new(idf: f32, avgdl: f32) -> Bm25 {
        let mut norm_factor = [0f32; 256];
        for (norm, factor) in norm_factor.iter_mut().enumerate() {
            let dl = byte4_to_int(norm as u8) as f32;
            *factor = K1 * (1.0 - B + B * dl / avgdl);
        }
        Bm25 {
            weight: idf * (1.0 + K1),
            norm_factor,
        }
    }

    /// `idf · (k1 + 1) · tf / (tf + k1 · (1 - b + b · dl / avgdl))`.
    pub fn score(&self, norm: u8, tf: u32) -> f32 {
        let tf = tf as f32;
        self.weight * (tf / (tf + self.norm_factor[norm as usize]))
    }

    /// `idf · (k1 + 1)`: no score reaches more. With a positive length factor
    /// the rounded `tf / (tf + factor)` is at most 1 and rounding is monotonic,
    /// so the bound holds for the `f32` scores, not just the real ones.
    pub fn max_score(&self) -> f32 {
        self.weight
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte4_known_values() {
        assert_eq!(NUM_FREE_VALUES, 24);
        assert_eq!(byte4_to_int(0), 0);
        assert_eq!(byte4_to_int(23), 23);
        assert_eq!(byte4_to_int(40), 40);
        assert_eq!(byte4_to_int(41), 42);
        assert_eq!(byte4_to_int(255), 2013265944);
    }

    #[test]
    fn byte4_roundtrip_all_bytes() {
        for b in 0..=255u8 {
            assert_eq!(int_to_byte4(byte4_to_int(b)), b, "byte {b}");
        }
    }

    #[test]
    fn int_to_byte4_rounds_down_and_is_monotonic() {
        let mut prev = 0u8;
        for i in (0..100_000u32).chain([i32::MAX as u32 - 1, i32::MAX as u32]) {
            let b = int_to_byte4(i);
            assert!(b >= prev);
            assert!(byte4_to_int(b) <= i);
            prev = b;
        }
        assert_eq!(int_to_byte4(u32::MAX), 255);
        assert_eq!(int_to_byte4(41), 40);
        assert_eq!(int_to_byte4(42), 41);
    }

    #[test]
    fn idf_matches_formula() {
        assert_eq!(idf(1, 1), (1.0f32 + 0.5 / 1.5).ln());
        let expected = (1.0 + (1000.0 - 10.0 + 0.5) / (10.0 + 0.5f64)).ln();
        assert!((f64::from(idf(10, 1000)) - expected).abs() < 1e-6);
        assert!(idf(1000, 1000) > 0.0);
    }

    #[test]
    fn score_matches_formula() {
        let avgdl = 12.5f32;
        let bm25 = Bm25::new(idf(10, 1000), avgdl);
        for (dl, tf) in [(1u32, 1u32), (10, 3), (100, 7), (2000, 1)] {
            let norm = int_to_byte4(dl);
            let dl = f64::from(byte4_to_int(norm));
            let (k1, b, tf_f) = (1.2f64, 0.75f64, f64::from(tf));
            let expected = f64::from(idf(10, 1000)) * (k1 + 1.0) * tf_f
                / (tf_f + k1 * (1.0 - b + b * dl / f64::from(avgdl)));
            assert!((f64::from(bm25.score(norm, tf)) - expected).abs() < 1e-4);
        }
    }

    #[test]
    fn score_grows_with_tf_and_shrinks_with_length() {
        let bm25 = Bm25::new(1.5, 20.0);
        assert!(bm25.score(10, 2) > bm25.score(10, 1));
        assert!(bm25.score(10, 1) > bm25.score(60, 1));
    }

    #[test]
    fn max_score_bounds_every_score() {
        for (idf, avgdl) in [(0.01f32, 1.0f32), (1.5, 20.0), (9.7, 3.3), (25.0, 700.0)] {
            let bm25 = Bm25::new(idf, avgdl);
            for norm in 0..=255u8 {
                for tf in [1u32, 2, 7, 100, 10_000, u32::MAX] {
                    assert!(bm25.score(norm, tf) <= bm25.max_score());
                }
            }
        }
    }

    #[test]
    fn avgdl_of_empty_index_is_zero() {
        assert_eq!(avgdl(0, 0), 0.0);
        assert_eq!(avgdl(30, 4), 7.5);
    }
}
