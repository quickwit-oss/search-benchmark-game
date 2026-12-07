//! Index construction (contract D09, D11, D45, D49). Documents are split into
//! contiguous doc id ranges; each range buffers its postings in memory and
//! flushes them to temporary segments when they exceed its share of the
//! memory budget. The final step merges every segment, in doc id order, into
//! the final index term by term and block by block, then deletes the
//! temporaries.
//!
//! The merge runs even with a single segment and only concatenates ranges, so
//! the final bytes depend only on the documents and never on the budget or on
//! the number of threads.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, mpsc};
use std::thread;

use super::{
    BLOCK_HEADER_LEN, DICT_FILE, FORMAT_VERSION, MAGIC, META_FILE, NORMS_FILE, POSITIONS_FILE,
    POSTINGS_FILE, TERMINATED, TERMS_FILE, URL_OFFSETS_FILE, URLS_FILE,
};
use crate::codec::{BLOCK_LEN, write_stream};
use crate::scoring::{self, Bm25, int_to_byte4};
use crate::tokenizer::for_each_token;

/// Default total memory budget of the indexer: 2 GiB (D09).
pub const DEFAULT_MEMORY_BUDGET: usize = 2 << 30;

/// Maximum number of threads that build segments (D11).
pub const MAX_INDEX_THREADS: usize = 6;

/// Maximum number of temporary segments read at once by a merge; beyond it
/// consecutive groups are first merged into intermediate segments.
const MERGE_FAN_IN: usize = 64;

/// Postings of one term in the current segment, positions absolute.
#[derive(Default)]
struct TermPostings {
    docs: Vec<u32>,
    freqs: Vec<u32>,
    positions: Vec<u32>,
}

impl TermPostings {
    fn heap_bytes(&self) -> usize {
        4 * (self.docs.capacity() + self.freqs.capacity() + self.positions.capacity())
    }
}

/// Estimated bytes of a new hash map entry besides the term bytes and vectors.
const ENTRY_OVERHEAD: usize = size_of::<(String, TermPostings)>() + 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexStats {
    pub num_docs: u32,
    pub total_tokens: u64,
    pub num_terms: u64,
    /// Temporary segments written before the merge.
    pub segments: usize,
}

/// In-memory postings of consecutive documents.
#[derive(Default)]
struct SegmentBuffer {
    terms: HashMap<String, TermPostings>,
    /// Estimated heap bytes of `terms`.
    used: usize,
}

impl SegmentBuffer {
    /// Adds the tokens of `doc`, which follows every buffered document, and
    /// returns its length in tokens.
    fn add(&mut self, doc: u32, text: &str) -> u32 {
        let terms = &mut self.terms;
        let used = &mut self.used;
        let mut len = 0u32;
        for_each_token(text, |token, position| {
            len = position + 1;
            if !terms.contains_key(token) {
                *used += ENTRY_OVERHEAD + token.len();
                terms.insert(token.to_owned(), TermPostings::default());
            }
            let postings = terms.get_mut(token).expect("term was just inserted");
            let before = postings.heap_bytes();
            if postings.docs.last() == Some(&doc) {
                *postings.freqs.last_mut().expect("freq of the last doc") += 1;
            } else {
                postings.docs.push(doc);
                postings.freqs.push(1);
            }
            postings.positions.push(position);
            *used += postings.heap_bytes() - before;
        });
        len
    }

    fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Writes the buffered postings, sorted by term, to a temporary segment
    /// and empties the buffer.
    fn flush(&mut self, path: &Path) -> io::Result<()> {
        let mut entries: Vec<(String, TermPostings)> =
            std::mem::take(&mut self.terms).into_iter().collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut w = SegmentWriter::create(path)?;
        for (term, postings) in entries {
            w.start_term(term.as_bytes(), postings.docs.len() as u32)?;
            let mut rest = &postings.positions[..];
            for (&doc, &freq) in postings.docs.iter().zip(&postings.freqs) {
                let (doc_positions, tail) = rest.split_at(freq as usize);
                w.write_posting(doc, doc_positions)?;
                rest = tail;
            }
        }
        w.finish()?;
        self.used = 0;
        Ok(())
    }
}

/// Writes a temporary segment: a `u64` term count, then per term, in
/// increasing byte order, its VByte length, bytes and `df`, and per posting
/// the doc id delta (from the previous posting of the term, or from 0), `tf`
/// and the position deltas.
struct SegmentWriter {
    w: BufWriter<File>,
    terms: u64,
    prev_doc: u32,
}

impl SegmentWriter {
    fn create(path: &Path) -> io::Result<SegmentWriter> {
        let mut w = BufWriter::new(File::create(path)?);
        w.write_all(&0u64.to_le_bytes())?;
        Ok(SegmentWriter {
            w,
            terms: 0,
            prev_doc: 0,
        })
    }

    fn start_term(&mut self, term: &[u8], df: u32) -> io::Result<()> {
        put_vbyte(&mut self.w, term.len() as u32)?;
        self.w.write_all(term)?;
        put_vbyte(&mut self.w, df)?;
        self.terms += 1;
        self.prev_doc = 0;
        Ok(())
    }

    fn write_posting(&mut self, doc: u32, positions: &[u32]) -> io::Result<()> {
        put_vbyte(&mut self.w, doc - self.prev_doc)?;
        self.prev_doc = doc;
        put_vbyte(&mut self.w, positions.len() as u32)?;
        let mut prev = 0;
        for &pos in positions {
            put_vbyte(&mut self.w, pos - prev)?;
            prev = pos;
        }
        Ok(())
    }

    /// Flushes the data and writes the term count at the start.
    fn finish(self) -> io::Result<()> {
        let mut file = self
            .w
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&self.terms.to_le_bytes())
    }
}

/// Builds the temporary files of one contiguous range of doc ids: segments
/// with its postings and a docs file with, per document, its VByte length in
/// tokens, VByte url length and url bytes.
struct RangeBuilder {
    dir: PathBuf,
    range: u64,
    first_doc: u32,
    next_doc: u32,
    /// Estimated bytes of the buffered postings that trigger a flush.
    limit: usize,
    buffer: SegmentBuffer,
    segments: Vec<PathBuf>,
    docs_path: PathBuf,
    docs: BufWriter<File>,
}

/// Temporary files of a finished range.
struct RangeFiles {
    segments: Vec<PathBuf>,
    docs: PathBuf,
    num_docs: u32,
}

impl RangeBuilder {
    fn create(dir: &Path, range: u64, first_doc: u32, limit: usize) -> io::Result<RangeBuilder> {
        let docs_path = dir.join(format!("docs-{range:010}.tmp"));
        let docs = BufWriter::new(File::create(&docs_path)?);
        Ok(RangeBuilder {
            dir: dir.to_path_buf(),
            range,
            first_doc,
            next_doc: first_doc,
            limit,
            buffer: SegmentBuffer::default(),
            segments: Vec::new(),
            docs_path,
            docs,
        })
    }

    fn add_document(&mut self, url: &str, text: &str) -> io::Result<u32> {
        let doc = self.next_doc;
        if doc == TERMINATED {
            return Err(io::Error::other("too many documents"));
        }
        let len = self.buffer.add(doc, text);
        put_vbyte(&mut self.docs, len)?;
        let url_len = u32::try_from(url.len()).map_err(|_| io::Error::other("url too long"))?;
        put_vbyte(&mut self.docs, url_len)?;
        self.docs.write_all(url.as_bytes())?;
        self.next_doc += 1;
        if self.buffer.used > self.limit {
            self.flush()?;
        }
        Ok(doc)
    }

    fn flush(&mut self) -> io::Result<()> {
        let path = self.dir.join(format!(
            "segment-{:010}-{:05}.tmp",
            self.range,
            self.segments.len()
        ));
        self.buffer.flush(&path)?;
        self.segments.push(path);
        Ok(())
    }

    fn finish(mut self) -> io::Result<RangeFiles> {
        if !self.buffer.is_empty() {
            self.flush()?;
        }
        self.docs.flush()?;
        Ok(RangeFiles {
            segments: self.segments,
            docs: self.docs_path,
            num_docs: self.next_doc - self.first_doc,
        })
    }
}

/// Single-threaded writer: the documents, added in order, form one range
/// whose buffered postings are flushed whenever they exceed `budget`.
pub struct IndexWriter {
    dir: PathBuf,
    range: RangeBuilder,
}

impl IndexWriter {
    /// Creates `dir` if needed; `budget` bounds the estimated bytes of the
    /// in-memory postings before a segment is flushed.
    pub fn create(dir: &Path, budget: usize) -> io::Result<IndexWriter> {
        fs::create_dir_all(dir)?;
        Ok(IndexWriter {
            dir: dir.to_path_buf(),
            range: RangeBuilder::create(dir, 0, 0, budget)?,
        })
    }

    pub fn num_docs(&self) -> u32 {
        self.range.next_doc
    }

    /// Adds the next document and returns its doc id (0, 1, 2, ...).
    pub fn add_document(&mut self, url: &str, text: &str) -> io::Result<u32> {
        self.range.add_document(url, text)
    }

    /// Flushes the last segment, merges all segments into the final index and
    /// deletes them. `meta.bin` is written last.
    pub fn finish(self) -> io::Result<IndexStats> {
        let files = self.range.finish()?;
        assemble(&self.dir, vec![files])
    }
}

/// Memory plan of the parallel indexer (D49): the reader holds at most two
/// `batch_bytes` while filling a batch, the batches sent and not yet indexed
/// hold at most `queue_bytes` (one batch always passes), and each worker
/// flushes its postings beyond `postings_bytes`. The three add up to at most
/// the budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Plan {
    batch_bytes: usize,
    queue_bytes: usize,
    postings_bytes: usize,
}

fn plan(budget: usize, threads: usize) -> Plan {
    let text = budget / 4;
    let batch_bytes = (text / (2 * (threads + 1))).max(1);
    Plan {
        batch_bytes,
        queue_bytes: text.saturating_sub(2 * batch_bytes),
        postings_bytes: (budget - text) / threads,
    }
}

/// Consecutive corpus lines read for one range, newlines removed: line `i`
/// is `text[ends[i - 1]..ends[i]]` (from 0 for the first one).
struct Batch {
    range: u64,
    first_doc: u32,
    text: Vec<u8>,
    ends: Vec<usize>,
}

impl Batch {
    fn bytes(&self) -> usize {
        self.text.capacity() + self.ends.capacity() * size_of::<usize>()
    }
}

/// Bounds the bytes of the batches sent and not yet indexed.
struct Gate {
    used: Mutex<usize>,
    freed: Condvar,
    limit: usize,
}

impl Gate {
    /// Waits until `n` more bytes fit; a batch always fits when none is held,
    /// so a single line larger than the limit still goes through.
    fn acquire(&self, n: usize) {
        let mut used = self.used.lock().unwrap();
        while *used > 0 && *used + n > self.limit {
            used = self.freed.wait(used).unwrap();
        }
        *used += n;
    }

    fn release(&self, n: usize) {
        *self.used.lock().unwrap() -= n;
        self.freed.notify_all();
    }
}

/// Ranges finished by a worker, or the error of its lowest failed range.
type WorkerResult = Result<Vec<(u64, RangeFiles)>, (u64, io::Error)>;

/// No range has failed yet.
const NO_FAILURE: u64 = u64::MAX;

/// Reads the corpus JSON lines (`id`, `text`; other fields ignored) and builds
/// the index in `dir`; doc id = line number from 0. The calling thread reads
/// batches of consecutive lines and up to `threads` workers turn each batch
/// into its own range of temporary segments; `budget` bounds the batches in
/// memory plus the postings of all workers together (D09, D49). The result is
/// the same for any `threads` and `budget`.
pub fn index_jsonl<R: BufRead>(
    mut input: R,
    dir: &Path,
    budget: usize,
    threads: usize,
) -> io::Result<IndexStats> {
    let threads = threads.max(1);
    let plan = plan(budget, threads);
    fs::create_dir_all(dir)?;
    let gate = Gate {
        used: Mutex::new(0),
        freed: Condvar::new(),
        limit: plan.queue_bytes,
    };
    let first_failed = AtomicU64::new(NO_FAILURE);
    let (tx, rx) = mpsc::sync_channel::<Batch>(threads);
    let rx = Mutex::new(rx);

    let (rx, gate, first_failed) = (&rx, &gate, &first_failed);
    let (read_result, worker_results) = thread::scope(|s| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(move || index_batches(rx, gate, first_failed, dir, plan.postings_bytes))
            })
            .collect();
        let read_result = read_batches(&mut input, &tx, gate, first_failed, plan.batch_bytes);
        drop(tx);
        let results: Vec<WorkerResult> = workers
            .into_iter()
            .map(|w| w.join().expect("indexing thread panicked"))
            .collect();
        (read_result, results)
    });

    let mut ranges = Vec::new();
    let mut first_error: Option<(u64, io::Error)> = None;
    for result in worker_results {
        match result {
            Ok(done) => ranges.extend(done),
            Err((range, e)) => {
                if first_error.as_ref().is_none_or(|(r, _)| range < *r) {
                    first_error = Some((range, e));
                }
            }
        }
    }
    // Every batch sent precedes the line where reading failed.
    if let Some((_, e)) = first_error {
        return Err(e);
    }
    read_result?;
    ranges.sort_unstable_by_key(|(range, _)| *range);
    debug_assert!(ranges.iter().enumerate().all(|(i, (r, _))| *r == i as u64));
    assemble(dir, ranges.into_iter().map(|(_, files)| files).collect())
}

/// Reader thread: sends batches of at least `batch_bytes` of consecutive
/// lines (fewer at the end of input) until the input ends or a range fails.
fn read_batches<R: BufRead>(
    input: &mut R,
    tx: &mpsc::SyncSender<Batch>,
    gate: &Gate,
    first_failed: &AtomicU64,
    batch_bytes: usize,
) -> io::Result<()> {
    let mut next_doc = 0u64;
    let mut range = 0u64;
    while first_failed.load(Ordering::Relaxed) == NO_FAILURE {
        let mut batch = Batch {
            range,
            first_doc: next_doc as u32,
            text: Vec::new(),
            ends: Vec::new(),
        };
        while batch.text.len() < batch_bytes {
            let start = batch.text.len();
            if input.read_until(b'\n', &mut batch.text)? == 0 {
                break;
            }
            // Same line endings as `BufRead::lines`: "\n" or "\r\n".
            if batch.text.last() == Some(&b'\n') {
                batch.text.pop();
                if batch.text.len() > start && batch.text.last() == Some(&b'\r') {
                    batch.text.pop();
                }
            }
            if next_doc >= u64::from(TERMINATED) {
                return Err(io::Error::other("too many documents"));
            }
            next_doc += 1;
            batch.ends.push(batch.text.len());
        }
        if batch.ends.is_empty() {
            break;
        }
        let bytes = batch.bytes();
        gate.acquire(bytes);
        if tx.send(batch).is_err() {
            gate.release(bytes);
            break;
        }
        range += 1;
    }
    Ok(())
}

/// Worker thread: indexes batches until the channel closes. After a failure
/// it still drains the channel, so the reader never blocks, but skips the
/// ranges after the lowest failed one; every lower range is indexed, so the
/// reported error is the first one in line order.
fn index_batches(
    rx: &Mutex<mpsc::Receiver<Batch>>,
    gate: &Gate,
    first_failed: &AtomicU64,
    dir: &Path,
    limit: usize,
) -> WorkerResult {
    let mut done = Vec::new();
    let mut error: Option<(u64, io::Error)> = None;
    loop {
        let received = rx.lock().unwrap().recv();
        let Ok(batch) = received else {
            break;
        };
        let bytes = batch.bytes();
        if batch.range < first_failed.load(Ordering::Relaxed) {
            match index_batch(&batch, dir, limit) {
                Ok(files) => done.push((batch.range, files)),
                Err(e) => {
                    first_failed.fetch_min(batch.range, Ordering::Relaxed);
                    if error.as_ref().is_none_or(|(r, _)| batch.range < *r) {
                        error = Some((batch.range, e));
                    }
                }
            }
        }
        drop(batch);
        gate.release(bytes);
    }
    match error {
        Some(e) => Err(e),
        None => Ok(done),
    }
}

fn index_batch(batch: &Batch, dir: &Path, limit: usize) -> io::Result<RangeFiles> {
    let mut range = RangeBuilder::create(dir, batch.range, batch.first_doc, limit)?;
    let mut start = 0;
    for (i, &end) in batch.ends.iter().enumerate() {
        let line = &batch.text[start..end];
        start = end;
        let line_no = u64::from(batch.first_doc) + i as u64 + 1;
        let invalid = |what: String| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("line {line_no}: {what}"),
            )
        };
        let value: serde_json::Value =
            serde_json::from_slice(line).map_err(|e| invalid(e.to_string()))?;
        let field = |name: &str| {
            value
                .get(name)
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| invalid(format!("missing string field \"{name}\"")))
        };
        range.add_document(field("id")?, field("text")?)?;
    }
    range.finish()
}

/// Turns the temporary files of the ranges, in doc id order, into the final
/// index: norms and urls from the docs files, then the merge of the
/// segments, and `meta.bin` last. Deletes every temporary file.
fn assemble(dir: &Path, ranges: Vec<RangeFiles>) -> io::Result<IndexStats> {
    let mut urls = BufWriter::new(File::create(dir.join(URLS_FILE))?);
    let mut url_offsets = BufWriter::new(File::create(dir.join(URL_OFFSETS_FILE))?);
    let mut urls_len = 0u64;
    url_offsets.write_all(&urls_len.to_le_bytes())?;
    let mut norms = Vec::new();
    let mut total_tokens = 0u64;
    let mut url = Vec::new();
    for range in &ranges {
        let mut r = BufReader::new(File::open(&range.docs)?);
        for _ in 0..range.num_docs {
            let len = get_vbyte(&mut r)?;
            norms.push(int_to_byte4(len));
            total_tokens += u64::from(len);
            url.resize(get_vbyte(&mut r)? as usize, 0);
            r.read_exact(&mut url)?;
            urls.write_all(&url)?;
            urls_len += url.len() as u64;
            url_offsets.write_all(&urls_len.to_le_bytes())?;
        }
        drop(r);
        fs::remove_file(&range.docs)?;
    }
    urls.flush()?;
    url_offsets.flush()?;
    fs::write(dir.join(NORMS_FILE), &norms)?;

    let num_docs = u32::try_from(norms.len())
        .ok()
        .filter(|&n| n != TERMINATED)
        .ok_or_else(|| io::Error::other("too many documents"))?;
    let segments: Vec<PathBuf> = ranges.into_iter().flat_map(|r| r.segments).collect();
    let num_segments = segments.len();
    let segments = reduce_segments(dir, segments)?;
    let num_terms = merge(dir, &segments, &norms, u64::from(num_docs), total_tokens)?;
    for path in &segments {
        fs::remove_file(path)?;
    }

    let mut meta = Vec::with_capacity(super::META_LEN);
    meta.extend_from_slice(MAGIC);
    meta.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    meta.extend_from_slice(&u64::from(num_docs).to_le_bytes());
    meta.extend_from_slice(&total_tokens.to_le_bytes());
    meta.extend_from_slice(&num_terms.to_le_bytes());
    fs::write(dir.join(META_FILE), meta)?;

    Ok(IndexStats {
        num_docs,
        total_tokens,
        num_terms,
        segments: num_segments,
    })
}

fn put_vbyte<W: Write>(w: &mut W, mut v: u32) -> io::Result<()> {
    let mut buf = [0u8; 5];
    let mut n = 0;
    while v >= 0x80 {
        buf[n] = v as u8 | 0x80;
        n += 1;
        v >>= 7;
    }
    buf[n] = v as u8;
    w.write_all(&buf[..=n])
}

fn get_vbyte<R: Read>(r: &mut R) -> io::Result<u32> {
    let mut v = 0u32;
    let mut shift = 0;
    loop {
        let mut b = [0u8; 1];
        r.read_exact(&mut b)?;
        v |= u32::from(b[0] & 0x7f) << shift;
        if b[0] & 0x80 == 0 {
            return Ok(v);
        }
        shift += 7;
        if shift > 28 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "VByte value longer than 5 bytes",
            ));
        }
    }
}

/// Sequential reader of a temporary segment, positioned on a term header.
struct SegmentReader {
    r: BufReader<File>,
    terms_left: u64,
    done: bool,
    term: Vec<u8>,
    df: u32,
}

impl SegmentReader {
    fn open(path: &Path) -> io::Result<SegmentReader> {
        let mut r = BufReader::new(File::open(path)?);
        let mut count = [0u8; 8];
        r.read_exact(&mut count)?;
        let mut seg = SegmentReader {
            r,
            terms_left: u64::from_le_bytes(count),
            done: false,
            term: Vec::new(),
            df: 0,
        };
        seg.next_term()?;
        Ok(seg)
    }

    /// Reads the next term header; call only after all postings of the
    /// current term were read.
    fn next_term(&mut self) -> io::Result<()> {
        if self.terms_left == 0 {
            self.done = true;
            self.term.clear();
            return Ok(());
        }
        self.terms_left -= 1;
        let len = get_vbyte(&mut self.r)? as usize;
        self.term.resize(len, 0);
        self.r.read_exact(&mut self.term)?;
        self.df = get_vbyte(&mut self.r)?;
        Ok(())
    }

    /// Reads one posting, appends its absolute positions and returns (doc, tf).
    fn read_posting(
        &mut self,
        prev_doc: &mut u32,
        positions: &mut Vec<u32>,
    ) -> io::Result<(u32, u32)> {
        let doc = *prev_doc + get_vbyte(&mut self.r)?;
        *prev_doc = doc;
        let freq = get_vbyte(&mut self.r)?;
        let mut pos = 0u32;
        for _ in 0..freq {
            pos += get_vbyte(&mut self.r)?;
            positions.push(pos);
        }
        Ok((doc, freq))
    }
}

/// Walks the terms of several segments in byte order. For the current term,
/// `current` lists the segments that contain it in input order, which is doc
/// id order; a min-heap keyed by (term, segment) keeps the cost per term
/// logarithmic in the number of segments.
struct SegmentMerger {
    readers: Vec<SegmentReader>,
    heap: BinaryHeap<Reverse<(Vec<u8>, usize)>>,
    current: Vec<usize>,
    term: Vec<u8>,
}

impl SegmentMerger {
    fn open(paths: &[PathBuf]) -> io::Result<SegmentMerger> {
        let readers = paths
            .iter()
            .map(|p| SegmentReader::open(p))
            .collect::<io::Result<Vec<_>>>()?;
        let heap = readers
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.done)
            .map(|(i, r)| Reverse((r.term.clone(), i)))
            .collect();
        Ok(SegmentMerger {
            readers,
            heap,
            current: Vec::new(),
            term: Vec::new(),
        })
    }

    /// Moves to the next term and returns its total `df`, or `None` after the
    /// last one. Every posting of the previous term must have been read.
    fn next_term(&mut self) -> io::Result<Option<u64>> {
        for &i in &self.current {
            let r = &mut self.readers[i];
            r.next_term()?;
            if !r.done {
                self.heap.push(Reverse((r.term.clone(), i)));
            }
        }
        self.current.clear();
        let Some(Reverse((term, i))) = self.heap.pop() else {
            return Ok(None);
        };
        self.current.push(i);
        while self.heap.peek().is_some_and(|Reverse((t, _))| *t == term) {
            let Reverse((_, j)) = self.heap.pop().expect("peeked entry");
            self.current.push(j);
        }
        self.term = term;
        Ok(Some(
            self.current
                .iter()
                .map(|&i| u64::from(self.readers[i].df))
                .sum(),
        ))
    }
}

/// Merges consecutive groups of at most `MERGE_FAN_IN` segments into
/// intermediate segments, deleting the inputs, until at most `MERGE_FAN_IN`
/// remain. Groups keep the doc id order, so the result is the same
/// concatenation.
fn reduce_segments(dir: &Path, mut segments: Vec<PathBuf>) -> io::Result<Vec<PathBuf>> {
    let mut pass = 0;
    while segments.len() > MERGE_FAN_IN {
        let mut next = Vec::with_capacity(segments.len().div_ceil(MERGE_FAN_IN));
        for group in segments.chunks(MERGE_FAN_IN) {
            let path = dir.join(format!("merge-{pass:02}-{:06}.tmp", next.len()));
            merge_to_segment(group, &path)?;
            for input in group {
                fs::remove_file(input)?;
            }
            next.push(path);
        }
        segments = next;
        pass += 1;
    }
    Ok(segments)
}

/// Merges `inputs` into one temporary segment, posting by posting.
fn merge_to_segment(inputs: &[PathBuf], path: &Path) -> io::Result<()> {
    let mut merger = SegmentMerger::open(inputs)?;
    let mut out = SegmentWriter::create(path)?;
    let mut positions = Vec::new();
    while let Some(df) = merger.next_term()? {
        out.start_term(&merger.term, df as u32)?;
        for &i in &merger.current {
            let r = &mut merger.readers[i];
            let mut prev_doc = 0;
            for _ in 0..r.df {
                positions.clear();
                let (doc, _) = r.read_posting(&mut prev_doc, &mut positions)?;
                out.write_posting(doc, &positions)?;
            }
        }
    }
    out.finish()
}

/// Writes `terms.bin`, `dict.bin`, `postings.bin` and `positions.bin`.
struct FinalWriter {
    terms: BufWriter<File>,
    terms_len: u64,
    dict: BufWriter<File>,
    postings: BufWriter<File>,
    postings_len: u64,
    positions: BufWriter<File>,
    positions_len: u64,
    /// Scratch buffers reused across blocks.
    values: Vec<u32>,
    bytes: Vec<u8>,
}

impl FinalWriter {
    fn create(dir: &Path) -> io::Result<FinalWriter> {
        let open = |name: &str| File::create(dir.join(name)).map(BufWriter::new);
        Ok(FinalWriter {
            terms: open(TERMS_FILE)?,
            terms_len: 0,
            dict: open(DICT_FILE)?,
            postings: open(POSTINGS_FILE)?,
            postings_len: 0,
            positions: open(POSITIONS_FILE)?,
            positions_len: 0,
            values: Vec::new(),
            bytes: Vec::new(),
        })
    }

    /// Writes one posting block and returns its block-max score: the largest
    /// score of its documents with the final statistics.
    fn write_block(
        &mut self,
        docs: &[u32],
        freqs: &[u32],
        positions: &[u32],
        prev_last_doc: u32,
        bm25: &Bm25,
        norms: &[u8],
    ) -> io::Result<f32> {
        debug_assert!(!docs.is_empty() && docs.len() <= BLOCK_LEN);
        let block_max = docs
            .iter()
            .zip(freqs)
            .map(|(&doc, &freq)| bm25.score(norms[doc as usize], freq))
            .fold(f32::NEG_INFINITY, f32::max);

        let positions_offset = self.positions_len;
        self.values.clear();
        let mut rest = positions;
        for &freq in freqs {
            let (doc_positions, tail) = rest.split_at(freq as usize);
            let mut prev = 0;
            for &pos in doc_positions {
                self.values.push(pos - prev);
                prev = pos;
            }
            rest = tail;
        }
        debug_assert!(rest.is_empty());
        self.bytes.clear();
        write_stream(&self.values, &mut self.bytes);
        self.positions.write_all(&self.bytes)?;
        self.positions_len += self.bytes.len() as u64;

        self.values.clear();
        let mut prev = prev_last_doc;
        for &doc in docs {
            self.values.push(doc - prev);
            prev = doc;
        }
        self.bytes.clear();
        write_stream(&self.values, &mut self.bytes);
        self.values.clear();
        self.values.extend(freqs.iter().map(|&f| f - 1));
        write_stream(&self.values, &mut self.bytes);

        let mut header = [0u8; BLOCK_HEADER_LEN];
        header[0..4].copy_from_slice(&prev.to_le_bytes());
        header[4..8].copy_from_slice(&(self.bytes.len() as u32).to_le_bytes());
        header[8..16].copy_from_slice(&positions_offset.to_le_bytes());
        header[16..20].copy_from_slice(&block_max.to_le_bytes());
        self.postings.write_all(&header)?;
        self.postings.write_all(&self.bytes)?;
        self.postings_len += (BLOCK_HEADER_LEN + self.bytes.len()) as u64;
        Ok(block_max)
    }

    fn write_term(&mut self, term: &[u8]) -> io::Result<u64> {
        let offset = self.terms_len;
        self.terms.write_all(term)?;
        self.terms_len += term.len() as u64;
        Ok(offset)
    }

    fn write_record(
        &mut self,
        term_offset: u64,
        term_len: u32,
        df: u32,
        postings_offset: u64,
        positions_offset: u64,
        max_score: f32,
    ) -> io::Result<()> {
        let mut record = [0u8; super::DICT_RECORD_LEN];
        record[0..8].copy_from_slice(&term_offset.to_le_bytes());
        record[8..12].copy_from_slice(&term_len.to_le_bytes());
        record[12..16].copy_from_slice(&df.to_le_bytes());
        record[16..24].copy_from_slice(&postings_offset.to_le_bytes());
        record[24..32].copy_from_slice(&positions_offset.to_le_bytes());
        record[32..36].copy_from_slice(&max_score.to_le_bytes());
        self.dict.write_all(&record)
    }

    fn finish(self) -> io::Result<()> {
        for mut w in [self.terms, self.dict, self.postings, self.positions] {
            w.flush()?;
        }
        Ok(())
    }
}

/// Merges the segments (contiguous, increasing doc ranges) into the final
/// files and returns the number of terms. Holds at most one block of each
/// term in memory.
fn merge(
    dir: &Path,
    segments: &[PathBuf],
    norms: &[u8],
    num_docs: u64,
    total_tokens: u64,
) -> io::Result<u64> {
    let mut merger = SegmentMerger::open(segments)?;
    let mut out = FinalWriter::create(dir)?;
    let avgdl = scoring::avgdl(total_tokens, num_docs);
    let mut num_terms = 0u64;
    let mut docs = Vec::with_capacity(BLOCK_LEN);
    let mut freqs = Vec::with_capacity(BLOCK_LEN);
    let mut positions = Vec::new();

    while let Some(df) = merger.next_term()? {
        let bm25 = Bm25::new(scoring::idf(df, num_docs), avgdl);
        let term_offset = out.write_term(&merger.term)?;
        let postings_offset = out.postings_len;
        let positions_offset = out.positions_len;
        let mut max_score = f32::NEG_INFINITY;
        let mut prev_last_doc = 0;
        docs.clear();
        freqs.clear();
        positions.clear();

        for &i in &merger.current {
            let r = &mut merger.readers[i];
            let mut prev_doc = 0;
            for _ in 0..r.df {
                let (doc, freq) = r.read_posting(&mut prev_doc, &mut positions)?;
                debug_assert!(docs.last().is_none_or(|&d| d < doc));
                docs.push(doc);
                freqs.push(freq);
                if docs.len() == BLOCK_LEN {
                    let block_max =
                        out.write_block(&docs, &freqs, &positions, prev_last_doc, &bm25, norms)?;
                    max_score = max_score.max(block_max);
                    prev_last_doc = doc;
                    docs.clear();
                    freqs.clear();
                    positions.clear();
                }
            }
        }
        if !docs.is_empty() {
            let block_max =
                out.write_block(&docs, &freqs, &positions, prev_last_doc, &bm25, norms)?;
            max_score = max_score.max(block_max);
        }
        out.write_record(
            term_offset,
            merger.term.len() as u32,
            df as u32,
            postings_offset,
            positions_offset,
            max_score,
        )?;
        num_terms += 1;
    }
    out.finish()?;
    Ok(num_terms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vbyte_io_roundtrip() {
        let values = [0, 1, 127, 128, 16_383, 16_384, u32::MAX];
        let mut buf = Vec::new();
        for v in values {
            put_vbyte(&mut buf, v).unwrap();
        }
        let mut encoded = Vec::new();
        crate::codec::write_vbytes(&values, &mut encoded);
        assert_eq!(buf, encoded);
        let mut r = &buf[..];
        for v in values {
            assert_eq!(get_vbyte(&mut r).unwrap(), v);
        }
        assert!(get_vbyte(&mut r).is_err());
    }

    #[test]
    fn plan_stays_within_the_total_budget() {
        for budget in [1 << 12, 1 << 20, DEFAULT_MEMORY_BUDGET, 3 << 30] {
            for threads in 1..=MAX_INDEX_THREADS {
                let p = plan(budget, threads);
                let total = 2 * p.batch_bytes + p.queue_bytes + threads * p.postings_bytes;
                assert!(total <= budget, "{budget} {threads}: {p:?}");
                // The queue holds a batch for every worker plus one waiting.
                assert!(p.queue_bytes >= threads * p.batch_bytes, "{p:?}");
            }
        }
        // 2 GiB and 6 threads: 512 MiB of text, 256 MiB of postings each.
        let p = plan(DEFAULT_MEMORY_BUDGET, MAX_INDEX_THREADS);
        assert_eq!(p.postings_bytes, 256 << 20);
        assert_eq!(p.batch_bytes, (512 << 20) / 14);
    }

    #[test]
    fn gate_lets_one_oversized_batch_through() {
        let gate = Gate {
            used: Mutex::new(0),
            freed: Condvar::new(),
            limit: 10,
        };
        gate.acquire(25);
        gate.release(25);
        gate.acquire(4);
        gate.acquire(6);
        assert_eq!(*gate.used.lock().unwrap(), 10);
        gate.release(10);
        assert_eq!(*gate.used.lock().unwrap(), 0);
    }
}
