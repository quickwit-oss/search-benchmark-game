//! On-disk index (contract §5, D02, D04, D09, D44). Every integer is little-endian.
//!
//! - `meta.bin`: magic `LINCEIDX`, format version `u32`, `N` `u64`,
//!   `total_tokens` `u64`, number of terms `u64`.
//! - `terms.bin`: term bytes concatenated in dictionary order.
//! - `dict.bin`: one 40-byte record per term, sorted by term bytes:
//!   term offset `u64`, term length `u32`, `df` `u32`, postings offset `u64`,
//!   positions offset `u64`, term max score `f32`, reserved `u32` (0).
//! - `postings.bin`: per term, `ceil(df / 128)` blocks; each one is a 20-byte
//!   skip header (last doc id `u32`, data length `u32`, positions offset `u64`,
//!   block-max score `f32`) followed by the doc id deltas and then `tf - 1`,
//!   each as a stream of [`crate::codec::write_stream`]: bit-packed for a full
//!   block of 128, VByte for the last incomplete one. The first delta of a
//!   block is taken from the last doc id of the previous block (0 for the
//!   first block).
//! - `positions.bin`: per posting block, the position deltas of its documents
//!   (restarting from 0 at each document) as one stream: bit-packed blocks of
//!   128 values and a VByte tail.
//! - `norms.bin`: one `int_to_byte4(length)` byte per document.
//! - `urls.bin` and `urls.off`: urls concatenated and `N + 1` `u64` offsets.

pub mod reader;
pub mod writer;

pub use reader::{Index, PostingCursor, SkipReader, TERMINATED, TermInfo};
pub use writer::{DEFAULT_MEMORY_BUDGET, IndexStats, IndexWriter, MAX_INDEX_THREADS, index_jsonl};

pub(crate) const MAGIC: &[u8; 8] = b"LINCEIDX";
pub(crate) const FORMAT_VERSION: u32 = 1;
pub(crate) const META_LEN: usize = 8 + 4 + 8 + 8 + 8;
pub(crate) const DICT_RECORD_LEN: usize = 40;
pub(crate) const BLOCK_HEADER_LEN: usize = 20;

pub(crate) const META_FILE: &str = "meta.bin";
pub(crate) const TERMS_FILE: &str = "terms.bin";
pub(crate) const DICT_FILE: &str = "dict.bin";
pub(crate) const POSTINGS_FILE: &str = "postings.bin";
pub(crate) const POSITIONS_FILE: &str = "positions.bin";
pub(crate) const NORMS_FILE: &str = "norms.bin";
pub(crate) const URLS_FILE: &str = "urls.bin";
pub(crate) const URL_OFFSETS_FILE: &str = "urls.off";
