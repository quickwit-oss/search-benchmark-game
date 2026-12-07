//! Read-only access to an index directory through mmap (contract D10).

use std::fs::{self, File};
use std::io;
use std::ops::Deref;
use std::path::Path;

use memmap2::Mmap;

use super::{
    BLOCK_HEADER_LEN, DICT_FILE, DICT_RECORD_LEN, FORMAT_VERSION, MAGIC, META_FILE, META_LEN,
    NORMS_FILE, POSITIONS_FILE, POSTINGS_FILE, TERMS_FILE, URL_OFFSETS_FILE, URLS_FILE,
};
use crate::codec::{BLOCK_LEN, packed_len, read_block, read_stream, read_vbytes};
use crate::scoring;

/// Doc id returned by a cursor past its last document.
pub const TERMINATED: u32 = u32::MAX;

/// A mapped file; empty files are not mapped.
enum Data {
    Mapped(Mmap),
    Empty,
}

impl Deref for Data {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Data::Mapped(m) => &m[..],
            Data::Empty => &[],
        }
    }
}

fn map(path: &Path) -> io::Result<Data> {
    let file = File::open(path)?;
    if file.metadata()?.len() == 0 {
        return Ok(Data::Empty);
    }
    // SAFETY: the index is written once and never modified while it is open.
    Ok(Data::Mapped(unsafe { Mmap::map(&file)? }))
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

fn f32_at(b: &[u8], off: usize) -> f32 {
    f32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn corrupt(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("corrupt index: {what}"))
}

/// Dictionary entry of a term.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TermInfo {
    pub df: u32,
    /// Largest block-max score of the term.
    pub max_score: f32,
    pub postings_offset: u64,
    pub positions_offset: u64,
}

pub struct Index {
    num_docs: u32,
    total_tokens: u64,
    num_terms: usize,
    avgdl: f32,
    terms: Data,
    dict: Data,
    postings: Data,
    positions: Data,
    norms: Data,
    urls: Data,
    url_offsets: Data,
}

impl Index {
    pub fn open(dir: &Path) -> io::Result<Index> {
        let meta = fs::read(dir.join(META_FILE))?;
        if meta.len() != META_LEN || &meta[..8] != MAGIC {
            return Err(corrupt("bad meta.bin"));
        }
        if u32_at(&meta, 8) != FORMAT_VERSION {
            return Err(corrupt("unsupported format version"));
        }
        let num_docs = u64_at(&meta, 12);
        let total_tokens = u64_at(&meta, 20);
        let num_terms = u64_at(&meta, 28);
        let num_docs = u32::try_from(num_docs).map_err(|_| corrupt("too many documents"))?;
        let num_terms = usize::try_from(num_terms).map_err(|_| corrupt("too many terms"))?;

        let index = Index {
            num_docs,
            total_tokens,
            num_terms,
            avgdl: scoring::avgdl(total_tokens, u64::from(num_docs)),
            terms: map(&dir.join(TERMS_FILE))?,
            dict: map(&dir.join(DICT_FILE))?,
            postings: map(&dir.join(POSTINGS_FILE))?,
            positions: map(&dir.join(POSITIONS_FILE))?,
            norms: map(&dir.join(NORMS_FILE))?,
            urls: map(&dir.join(URLS_FILE))?,
            url_offsets: map(&dir.join(URL_OFFSETS_FILE))?,
        };
        if index.dict.len() != num_terms * DICT_RECORD_LEN {
            return Err(corrupt("dict.bin size"));
        }
        if index.norms.len() != num_docs as usize {
            return Err(corrupt("norms.bin size"));
        }
        if index.url_offsets.len() != (num_docs as usize + 1) * 8 {
            return Err(corrupt("urls.off size"));
        }
        Ok(index)
    }

    /// `N`, the number of documents.
    pub fn num_docs(&self) -> u32 {
        self.num_docs
    }

    pub fn total_tokens(&self) -> u64 {
        self.total_tokens
    }

    /// `total_tokens / N`.
    pub fn avgdl(&self) -> f32 {
        self.avgdl
    }

    pub fn num_terms(&self) -> usize {
        self.num_terms
    }

    /// Bytes of the term with dictionary ordinal `ord`.
    pub fn term(&self, ord: usize) -> &[u8] {
        let r = ord * DICT_RECORD_LEN;
        let offset = u64_at(&self.dict, r) as usize;
        let len = u32_at(&self.dict, r + 8) as usize;
        &self.terms[offset..offset + len]
    }

    pub fn term_info(&self, ord: usize) -> TermInfo {
        let r = ord * DICT_RECORD_LEN;
        TermInfo {
            df: u32_at(&self.dict, r + 12),
            postings_offset: u64_at(&self.dict, r + 16),
            positions_offset: u64_at(&self.dict, r + 24),
            max_score: f32_at(&self.dict, r + 32),
        }
    }

    /// Binary search of the dictionary.
    pub fn find_term(&self, term: &[u8]) -> Option<TermInfo> {
        let (mut lo, mut hi) = (0, self.num_terms);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.term(mid).cmp(term) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(self.term_info(mid)),
            }
        }
        None
    }

    /// Cursor positioned on the first document of the term.
    pub fn postings(&self, info: &TermInfo) -> PostingCursor<'_> {
        PostingCursor::new(&self.postings, &self.positions, info, true)
    }

    /// Cursor positioned on the first document of the term that decodes only
    /// doc ids: no frequencies and no positions (contract D06).
    pub fn doc_postings(&self, info: &TermInfo) -> PostingCursor<'_> {
        PostingCursor::new(&self.postings, &self.positions, info, false)
    }

    /// Reader of the block headers of the term, on its first block.
    pub fn skips(&self, info: &TermInfo) -> SkipReader<'_> {
        SkipReader::new(&self.postings, info)
    }

    /// Length norm byte (`int_to_byte4` of the token count) of `doc`.
    pub fn norm(&self, doc: u32) -> u8 {
        self.norms[doc as usize]
    }

    pub fn norms(&self) -> &[u8] {
        &self.norms
    }

    /// Corpus `id` of `doc`.
    pub fn url(&self, doc: u32) -> &str {
        let start = u64_at(&self.url_offsets, doc as usize * 8) as usize;
        let end = u64_at(&self.url_offsets, doc as usize * 8 + 8) as usize;
        std::str::from_utf8(&self.urls[start..end]).expect("urls are written as UTF-8")
    }
}

/// Iterator over the postings of one term. It starts on the first document;
/// `doc()` is [`TERMINATED`] once exhausted. `freq()`, `positions()` and the
/// block accessors are only meaningful before that. A cursor without
/// frequencies decodes only the doc ids of each block and has no `freq()` nor
/// `positions()`.
///
/// Moving decodes only the doc ids of a block. The frequencies of a block are
/// decoded on the first `freq()` or `positions()` in it, and `positions()`
/// decodes only the 128-value chunks of the block's position stream that hold
/// the current document, so a document of a frequent term does not pay for
/// the positions of the whole block.
pub struct PostingCursor<'a> {
    postings: &'a [u8],
    positions: &'a [u8],
    with_freqs: bool,
    num_blocks: usize,
    full_blocks: usize,
    tail_len: usize,
    /// Current block and the offset of its header in `postings`.
    block: usize,
    header: usize,
    last_doc: u32,
    data_len: usize,
    positions_offset: usize,
    block_max: f32,
    /// Last doc id of the previous block, 0 for the first one.
    base: u32,
    /// Decoded documents of the current block.
    len: usize,
    docs: [u32; BLOCK_LEN],
    /// Offset of the frequency stream of the current block in `postings`.
    freqs_offset: usize,
    freqs_ready: bool,
    freqs: [u32; BLOCK_LEN],
    idx: usize,
    doc: u32,
    /// Position stream of the current block, decoded on demand.
    pos_state: PositionState,
}

/// Lazy decoding state of the position stream of one posting block: full
/// chunks of 128 bit-packed values, then a VByte tail.
struct PositionState {
    /// `starts[i]..starts[i + 1]` are the stream indices of document `i`;
    /// valid once `ready`.
    ready: bool,
    starts: [u32; BLOCK_LEN + 1],
    /// Next chunk whose start is known and its offset in `positions`.
    next_chunk: usize,
    next_offset: usize,
    /// The decoded chunk in `chunk`, or `usize::MAX`.
    chunk_index: usize,
    chunk: [u32; BLOCK_LEN],
    tail_ready: bool,
    tail: Vec<u32>,
    /// Document index whose absolute positions are in `doc_positions`, or
    /// `usize::MAX`.
    doc_index: usize,
    doc_positions: Vec<u32>,
}

impl PositionState {
    fn new() -> PositionState {
        PositionState {
            ready: false,
            starts: [0; BLOCK_LEN + 1],
            next_chunk: 0,
            next_offset: 0,
            chunk_index: usize::MAX,
            chunk: [0; BLOCK_LEN],
            tail_ready: false,
            tail: Vec::new(),
            doc_index: usize::MAX,
            doc_positions: Vec::new(),
        }
    }
}

impl<'a> PostingCursor<'a> {
    fn new(
        postings: &'a [u8],
        positions: &'a [u8],
        info: &TermInfo,
        with_freqs: bool,
    ) -> PostingCursor<'a> {
        let df = info.df as usize;
        let mut cursor = PostingCursor {
            postings,
            positions,
            with_freqs,
            num_blocks: df.div_ceil(BLOCK_LEN),
            full_blocks: df / BLOCK_LEN,
            tail_len: df % BLOCK_LEN,
            block: 0,
            header: info.postings_offset as usize,
            last_doc: 0,
            data_len: 0,
            positions_offset: 0,
            block_max: 0.0,
            base: 0,
            len: 0,
            docs: [0; BLOCK_LEN],
            freqs_offset: 0,
            freqs_ready: false,
            freqs: [0; BLOCK_LEN],
            idx: 0,
            doc: TERMINATED,
            pos_state: PositionState::new(),
        };
        if cursor.num_blocks > 0 {
            cursor.load_header();
            cursor.decode_block();
            cursor.doc = cursor.docs[0];
        }
        cursor
    }

    fn load_header(&mut self) {
        let h = self.header;
        self.last_doc = u32_at(self.postings, h);
        self.data_len = u32_at(self.postings, h + 4) as usize;
        self.positions_offset = u64_at(self.postings, h + 8) as usize;
        self.block_max = f32_at(self.postings, h + 16);
        self.len = if self.block < self.full_blocks {
            BLOCK_LEN
        } else {
            self.tail_len
        };
    }

    /// Moves to the next block header without decoding it; false at the end.
    fn next_block(&mut self) -> bool {
        self.base = self.last_doc;
        self.header += BLOCK_HEADER_LEN + self.data_len;
        self.block += 1;
        if self.block >= self.num_blocks {
            self.block = self.num_blocks;
            self.doc = TERMINATED;
            self.last_doc = TERMINATED;
            self.block_max = 0.0;
            return false;
        }
        self.load_header();
        true
    }

    /// Decodes the doc ids of the current block; frequencies and positions
    /// wait until they are asked for.
    fn decode_block(&mut self) {
        let len = self.len;
        let mut pos = self.header + BLOCK_HEADER_LEN;
        read_stream(self.postings, &mut pos, &mut self.docs[..len]);
        let mut doc = self.base;
        for d in &mut self.docs[..len] {
            doc += *d;
            *d = doc;
        }
        debug_assert_eq!(doc, self.last_doc);
        self.freqs_offset = pos;
        self.freqs_ready = false;
        self.pos_state.ready = false;
        self.idx = 0;
    }

    fn decode_freqs(&mut self) {
        assert!(self.with_freqs, "cursor without frequencies");
        let len = self.len;
        let mut pos = self.freqs_offset;
        read_stream(self.postings, &mut pos, &mut self.freqs[..len]);
        debug_assert_eq!(pos, self.header + BLOCK_HEADER_LEN + self.data_len);
        for f in &mut self.freqs[..len] {
            *f += 1;
        }
        self.freqs_ready = true;
    }

    /// Current doc id, or [`TERMINATED`].
    pub fn doc(&self) -> u32 {
        self.doc
    }

    /// Moves to the next document and returns it.
    pub fn next(&mut self) -> u32 {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        self.idx += 1;
        if self.idx == self.len {
            if !self.next_block() {
                return TERMINATED;
            }
            self.decode_block();
        }
        self.doc = self.docs[self.idx];
        self.doc
    }

    /// Moves to the first document `>= target` and returns it; does not move
    /// if the current document already is. Skips whole blocks by their header.
    pub fn advance(&mut self, target: u32) -> u32 {
        if self.doc >= target {
            return self.doc;
        }
        if self.last_doc < target {
            loop {
                if !self.next_block() {
                    return TERMINATED;
                }
                if self.last_doc >= target {
                    break;
                }
            }
            self.decode_block();
        }
        let docs = &self.docs[self.idx..self.len];
        self.idx += docs.partition_point(|&d| d < target);
        self.doc = self.docs[self.idx];
        self.doc
    }

    /// Calls `f` with the documents `< end` from the current one on, a block
    /// at a time, as a slice of doc ids and the slice of their frequencies
    /// (meaningless without frequencies); then the cursor is on the first
    /// document `>= end`, which it returns.
    pub fn drain_until<F>(&mut self, end: u32, mut f: F) -> u32
    where
        F: FnMut(&[u32], &[u32]),
    {
        while self.doc < end {
            if self.with_freqs && !self.freqs_ready {
                self.decode_freqs();
            }
            let docs = &self.docs[self.idx..self.len];
            let n = docs.partition_point(|&d| d < end);
            f(&docs[..n], &self.freqs[self.idx..self.idx + n]);
            self.idx += n;
            if self.idx < self.len {
                self.doc = self.docs[self.idx];
            } else if self.next_block() {
                self.decode_block();
                self.doc = self.docs[0];
            }
        }
        self.doc
    }

    /// Term frequency in the current document.
    pub fn freq(&mut self) -> u32 {
        if !self.freqs_ready {
            self.decode_freqs();
        }
        self.freqs[self.idx]
    }

    /// Positions of the term in the current document, ascending.
    pub fn positions(&mut self) -> &[u32] {
        if !self.freqs_ready {
            self.decode_freqs();
        }
        let st = &mut self.pos_state;
        if !st.ready {
            let mut total = 0u32;
            st.starts[0] = 0;
            for (i, &freq) in self.freqs[..self.len].iter().enumerate() {
                total += freq;
                st.starts[i + 1] = total;
            }
            st.next_chunk = 0;
            st.next_offset = self.positions_offset;
            st.chunk_index = usize::MAX;
            st.tail_ready = false;
            st.doc_index = usize::MAX;
            st.ready = true;
        }
        if st.doc_index != self.idx {
            let start = st.starts[self.idx] as usize;
            let end = st.starts[self.idx + 1] as usize;
            let total = st.starts[self.len] as usize;
            st.doc_positions.clear();
            let mut i = start;
            while i < end {
                let c = i / BLOCK_LEN;
                let chunk_start = c * BLOCK_LEN;
                if chunk_start + BLOCK_LEN <= total {
                    st.load_chunk(self.positions, self.positions_offset, c);
                    let stop = end.min(chunk_start + BLOCK_LEN);
                    st.doc_positions
                        .extend_from_slice(&st.chunk[i - chunk_start..stop - chunk_start]);
                    i = stop;
                } else {
                    st.load_tail(
                        self.positions,
                        self.positions_offset,
                        c,
                        total - chunk_start,
                    );
                    st.doc_positions
                        .extend_from_slice(&st.tail[i - chunk_start..end - chunk_start]);
                    i = end;
                }
            }
            // Deltas restart at each document.
            let mut acc = 0;
            for p in &mut st.doc_positions {
                acc += *p;
                *p = acc;
            }
            st.doc_index = self.idx;
        }
        &st.doc_positions
    }

    /// Block-max score of the current block: no document of the block scores
    /// more for this term.
    pub fn block_max_score(&self) -> f32 {
        self.block_max
    }

    /// Last doc id of the current block ([`TERMINATED`] once exhausted).
    pub fn block_last_doc(&self) -> u32 {
        self.last_doc
    }
}

impl PositionState {
    /// Moves the known chunk start to chunk `c`, from the start of the stream
    /// at `base` if `c` is behind it.
    fn seek_chunk(&mut self, positions: &[u8], base: usize, c: usize) {
        if c < self.next_chunk {
            self.next_chunk = 0;
            self.next_offset = base;
        }
        while self.next_chunk < c {
            let width = positions[self.next_offset];
            self.next_offset += 1 + packed_len(width);
            self.next_chunk += 1;
        }
    }

    /// Decodes the full chunk `c` into `chunk`.
    fn load_chunk(&mut self, positions: &[u8], base: usize, c: usize) {
        if self.chunk_index == c {
            return;
        }
        self.seek_chunk(positions, base, c);
        let mut pos = self.next_offset;
        read_block(positions, &mut pos, &mut self.chunk);
        self.chunk_index = c;
        self.next_chunk = c + 1;
        self.next_offset = pos;
    }

    /// Decodes the `len` VByte values that follow the `c` full chunks.
    fn load_tail(&mut self, positions: &[u8], base: usize, c: usize, len: usize) {
        if self.tail_ready {
            return;
        }
        self.seek_chunk(positions, base, c);
        self.tail.clear();
        self.tail.resize(len, 0);
        let mut pos = self.next_offset;
        read_vbytes(positions, &mut pos, &mut self.tail);
        self.tail_ready = true;
    }
}

/// Walks the skip headers of one term without decoding any block, to read the
/// block-max bound of the block that covers a doc id (contract D04, D05).
/// Block `j` covers the doc ids from the last doc id of block `j - 1` plus one
/// (0 for the first block) to its own last doc id; past the last block the
/// range runs to [`TERMINATED`] with bound 0, since the term has no documents
/// there.
pub struct SkipReader<'a> {
    postings: &'a [u8],
    num_blocks: usize,
    block: usize,
    header: usize,
    first_doc: u32,
    last_doc: u32,
    block_max: f32,
}

impl<'a> SkipReader<'a> {
    fn new(postings: &'a [u8], info: &TermInfo) -> SkipReader<'a> {
        let mut reader = SkipReader {
            postings,
            num_blocks: (info.df as usize).div_ceil(BLOCK_LEN),
            block: 0,
            header: info.postings_offset as usize,
            first_doc: 0,
            last_doc: TERMINATED,
            block_max: 0.0,
        };
        if reader.num_blocks > 0 {
            reader.load_header();
        }
        reader
    }

    fn load_header(&mut self) {
        self.last_doc = u32_at(self.postings, self.header);
        self.block_max = f32_at(self.postings, self.header + 16);
    }

    /// Moves forward to the first block whose last doc id is `>= target` and
    /// returns that last doc id ([`TERMINATED`] past the last block). Never
    /// moves backward: if `target` is before the current block, it stays.
    pub fn seek(&mut self, target: u32) -> u32 {
        while self.last_doc < target {
            self.first_doc = self.last_doc + 1;
            self.block += 1;
            if self.block >= self.num_blocks {
                self.block = self.num_blocks;
                self.last_doc = TERMINATED;
                self.block_max = 0.0;
                break;
            }
            let data_len = u32_at(self.postings, self.header + 4) as usize;
            self.header += BLOCK_HEADER_LEN + data_len;
            self.load_header();
        }
        self.last_doc
    }

    /// First doc id covered by the current block.
    pub fn first_doc(&self) -> u32 {
        self.first_doc
    }

    /// Last doc id covered by the current block.
    pub fn last_doc(&self) -> u32 {
        self.last_doc
    }

    /// No document of the current block scores more for this term.
    pub fn block_max_score(&self) -> f32 {
        self.block_max
    }
}
