//! Streaming WebM copy-merge: combines a video track from one WebM with an
//! audio track from another WebM without re-encoding.
//!
//! Supports unencrypted, non-laced SimpleBlock/BlockGroup clusters with known
//! element sizes (common WebM produced by ffmpeg/YouTube). Unsupported inputs
//! return [`MuxError::Unsupported`] so callers can fall back to ffmpeg.

use std::collections::VecDeque;
use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

const ID_EBML: u64 = 0x1A45_DFA3;
const ID_SEGMENT: u64 = 0x1853_8067;
const ID_INFO: u64 = 0x1549_A966;
const ID_TRACKS: u64 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u64 = 0xAE;
const ID_TRACK_NUMBER: u64 = 0xD7;
const ID_TRACK_UID: u64 = 0x73C5;
const ID_TRACK_TYPE: u64 = 0x83;
const ID_CONTENT_ENCODINGS: u64 = 0x6D80;
const ID_DOC_TYPE: u64 = 0x4282;
const ID_CLUSTER: u64 = 0x1F43_B675;
const ID_TIMECODE: u64 = 0xE7;
const ID_SIMPLE_BLOCK: u64 = 0xA3;
const ID_BLOCK_GROUP: u64 = 0xA0;
const ID_BLOCK: u64 = 0xA1;
const ID_TIMECODE_SCALE: u64 = 0x002A_D7B1;
const ID_DURATION: u64 = 0x4489;
const ID_SEEK_HEAD: u64 = 0x114D_9B74;
const ID_SEEK: u64 = 0x4DBB;
const ID_SEEK_ID: u64 = 0x53AB;
const ID_SEEK_POSITION: u64 = 0x53AC;
const ID_VOID: u64 = 0xEC;
const ID_CUES: u64 = 0x1C53_BB6B;
const ID_CUE_POINT: u64 = 0xBB;
const ID_CUE_TIME: u64 = 0xB3;
const ID_CUE_TRACK_POSITIONS: u64 = 0xB7;
const ID_CUE_TRACK: u64 = 0xF7;
const ID_CUE_CLUSTER_POSITION: u64 = 0xF1;
const SEEK_HEAD_RESERVE_BYTES: usize = 96;

const TRACK_TYPE_VIDEO: u64 = 1;
const TRACK_TYPE_AUDIO: u64 = 2;

/// Default Matroska/WebM timecode scale (1 ms in nanoseconds).
const DEFAULT_TIMECODE_SCALE: u64 = 1_000_000;
const NANOS_PER_MS: u64 = 1_000_000;

/// Maximum cluster span in milliseconds before starting a new cluster.
const MAX_CLUSTER_SPAN_MS: i64 = 30_000;
/// Maximum cluster payload bytes before closing the current cluster.
const MAX_CLUSTER_BYTES: usize = 4 * 1024 * 1024;

/// Errors returned by [`merge_webm`].
#[derive(Debug)]
pub enum MuxError {
    Io(io::Error),
    Unsupported(String),
    Malformed(String),
}

impl fmt::Display for MuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Unsupported(msg) => write!(f, "unsupported container layout: {msg}"),
            Self::Malformed(msg) => write!(f, "malformed container: {msg}"),
        }
    }
}

impl std::error::Error for MuxError {}

impl From<io::Error> for MuxError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Reads an EBML element ID (marker bit retained).
fn read_element_id<R: Read>(r: &mut R) -> Result<u64, MuxError> {
    let mut first = [0u8; 1];
    if r.read(&mut first)? == 0 {
        return Err(MuxError::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "unexpected EOF reading EBML element ID",
        )));
    }
    let b = first[0];
    if b == 0 {
        return Err(MuxError::Malformed("invalid EBML ID leading byte 0".into()));
    }
    let len = b.leading_zeros() as usize + 1;
    if len > 4 {
        return Err(MuxError::Malformed(
            "EBML element ID longer than 4 bytes".into(),
        ));
    }
    let mut id = u64::from(b);
    for _ in 1..len {
        let mut next = [0u8; 1];
        r.read_exact(&mut next)?;
        id = (id << 8) | u64::from(next[0]);
    }
    Ok(id)
}

/// Reads an EBML size vint. Returns `(size, is_unknown)`.
fn read_element_size<R: Read>(r: &mut R) -> Result<(u64, bool), MuxError> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first)?;
    let b = first[0];
    if b == 0 {
        return Err(MuxError::Malformed(
            "invalid EBML size leading byte 0".into(),
        ));
    }
    let len = b.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(MuxError::Malformed("EBML size longer than 8 bytes".into()));
    }
    let marker = 0x80u8 >> (len - 1);
    let mut value = u64::from(b & (marker - 1));
    for _ in 1..len {
        let mut next = [0u8; 1];
        r.read_exact(&mut next)?;
        value = (value << 8) | u64::from(next[0]);
    }
    let all_ones = if len == 8 {
        value == (u64::MAX >> 8)
    } else {
        value == ((1u64 << (7 * len)) - 1)
    };
    Ok((value, all_ones))
}

/// Writes an EBML size vint using the minimal number of bytes, reserving the
/// all-ones pattern for "unknown size" per EBML RFC 8794 §6.2.
fn write_size<W: Write>(w: &mut W, size: u64) -> io::Result<()> {
    for len in 1..=8usize {
        let max = if len == 8 {
            (1u64 << 56) - 2
        } else {
            (1u64 << (7 * len)) - 2
        };
        if size <= max {
            // Marker bit sits at bit `7 * len`; lower bits carry the size.
            let encoded = (1u64 << (7 * len)) | size;
            let bytes = encoded.to_be_bytes();
            let start = 8 - len;
            return w.write_all(&bytes[start..]);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "EBML size exceeds 56-bit maximum",
    ))
}

fn write_element_id<W: Write>(w: &mut W, id: u64) -> io::Result<()> {
    let bytes = id.to_be_bytes();
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    w.write_all(&bytes[start..])
}

fn write_uint_payload<W: Write>(w: &mut W, value: u64) -> io::Result<()> {
    let bytes = value.to_be_bytes();
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    w.write_all(&bytes[start..])
}

fn write_element<W: Write>(w: &mut W, id: u64, payload: &[u8]) -> io::Result<()> {
    write_element_id(w, id)?;
    write_size(w, payload.len() as u64)?;
    w.write_all(payload)
}

fn write_uint_element<W: Write>(w: &mut W, id: u64, value: u64) -> io::Result<()> {
    let mut payload = Vec::with_capacity(8);
    write_uint_payload(&mut payload, value)?;
    write_element(w, id, &payload)
}

#[cfg(test)]
fn write_float_element<W: Write>(w: &mut W, id: u64, value: f64) -> io::Result<()> {
    write_element(w, id, &value.to_be_bytes())
}

fn write_string_element<W: Write>(w: &mut W, id: u64, value: &str) -> io::Result<()> {
    write_element(w, id, value.as_bytes())
}

fn write_master<W: Write>(w: &mut W, id: u64, children: &[u8]) -> io::Result<()> {
    write_element(w, id, children)
}

fn parse_float(bytes: &[u8]) -> Result<f64, MuxError> {
    match bytes.len() {
        4 => Ok(f64::from(f32::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3],
        ]))),
        8 => Ok(f64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])),
        _ => Err(MuxError::Malformed("invalid EBML float length".into())),
    }
}

fn parse_uint(bytes: &[u8]) -> Result<u64, MuxError> {
    if bytes.len() > 8 {
        return Err(MuxError::Malformed(
            "EBML unsigned integer exceeds 8 bytes".into(),
        ));
    }
    Ok(bytes.iter().fold(0u64, |acc, &b| (acc << 8) | u64::from(b)))
}

/// One top-level child of a master element: `(id, payload)`.
type RawChild = (u64, Vec<u8>);

fn parse_children(payload: &[u8]) -> Result<Vec<RawChild>, MuxError> {
    let mut cursor = io::Cursor::new(payload);
    let mut out = Vec::new();
    while (cursor.position() as usize) < payload.len() {
        let id = read_element_id(&mut cursor)?;
        let (size, unknown) = read_element_size(&mut cursor)?;
        if unknown {
            return Err(MuxError::Unsupported(
                "unknown-size child inside header element".into(),
            ));
        }
        let start = cursor.position() as usize;
        let size_usize = usize::try_from(size)
            .map_err(|_| MuxError::Malformed("child element size overflows usize".into()))?;
        let end = start
            .checked_add(size_usize)
            .ok_or_else(|| MuxError::Malformed("child element size overflow".into()))?;
        if end > payload.len() {
            return Err(MuxError::Malformed(
                "child element size exceeds parent payload".into(),
            ));
        }
        out.push((id, payload[start..end].to_vec()));
        cursor.seek(SeekFrom::Start(end as u64))?;
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Simple,
    Group,
}

#[derive(Debug, Clone)]
struct Block {
    time_ms: i64,
    flags: u8,
    payload: Vec<u8>,
    kind: BlockKind,
    /// Serialized extra children (excluding `Block`) for `BlockGroup` blocks.
    group_extras: Vec<u8>,
}

struct TrackEntry {
    original_number: u64,
    children: Vec<RawChild>,
}

impl TrackEntry {
    fn serialize(&self, new_number: u64) -> Vec<u8> {
        let mut out = Vec::new();
        let mut saw_uid = false;
        for (id, payload) in &self.children {
            if *id == ID_TRACK_NUMBER {
                let _ = write_uint_element(&mut out, ID_TRACK_NUMBER, new_number);
            } else if *id == ID_TRACK_UID {
                let _ = write_uint_element(&mut out, ID_TRACK_UID, new_number);
                saw_uid = true;
            } else {
                let _ = write_element(&mut out, *id, payload);
            }
        }
        if !saw_uid {
            let _ = write_uint_element(&mut out, ID_TRACK_UID, new_number);
        }
        out
    }
}

struct WebmInput {
    reader: BufReader<File>,
    segment_remaining: Option<u64>,
    timecode_scale: u64,
    source_duration_ms: Option<f64>,
    track_number: u64,
    track_entry: TrackEntry,
    queued_blocks: VecDeque<Block>,
    cluster_timecode: i64,
    eof: bool,
}

impl WebmInput {
    fn open(path: &Path, wanted_track_type: u64) -> Result<Self, MuxError> {
        let file = File::open(path)?;
        let mut reader = BufReader::new(file);

        let ebml_id = read_element_id(&mut reader)?;
        if ebml_id != ID_EBML {
            return Err(MuxError::Unsupported(format!(
                "expected EBML header, found id 0x{ebml_id:x}"
            )));
        }
        let (ebml_size, ebml_unknown) = read_element_size(&mut reader)?;
        if ebml_unknown {
            return Err(MuxError::Malformed("EBML header has unknown size".into()));
        }
        let ebml_payload = read_payload(&mut reader, ebml_size)?;
        let mut doc_type: Option<String> = None;
        for (cid, cpayload) in parse_children(&ebml_payload)? {
            if cid == ID_DOC_TYPE {
                doc_type = Some(
                    String::from_utf8_lossy(&cpayload)
                        .trim_end_matches('\0')
                        .to_string(),
                );
            }
        }
        if let Some(dt) = doc_type.as_deref() {
            if !dt.eq_ignore_ascii_case("webm") {
                return Err(MuxError::Unsupported(format!(
                    "expected WebM DocType, found '{dt}'"
                )));
            }
        }

        let segment_id = read_element_id(&mut reader)?;
        if segment_id != ID_SEGMENT {
            return Err(MuxError::Unsupported(format!(
                "expected Segment element, found id 0x{segment_id:x}"
            )));
        }
        let (segment_size, segment_unknown) = read_element_size(&mut reader)?;
        let mut segment_remaining = if segment_unknown {
            None
        } else {
            Some(segment_size)
        };

        let mut timecode_scale = DEFAULT_TIMECODE_SCALE;
        let mut source_duration_raw: Option<f64> = None;
        let mut track_entry: Option<TrackEntry> = None;

        // Parse header elements (Info/Tracks) until the first Cluster.
        loop {
            if segment_remaining == Some(0) {
                return Err(MuxError::Unsupported(
                    "no tracks/clusters found before end of Segment".into(),
                ));
            }
            let elem_start = reader.stream_position()?;
            let id = match read_element_id(&mut reader) {
                Ok(id) => id,
                Err(MuxError::Io(err)) if err.kind() == io::ErrorKind::UnexpectedEof => {
                    return Err(MuxError::Unsupported(
                        "Segment ended before any media cluster".into(),
                    ));
                }
                Err(err) => return Err(err),
            };
            let (size, unknown) = read_element_size(&mut reader)?;
            if unknown {
                return Err(MuxError::Unsupported(
                    "unknown-size top-level Segment child".into(),
                ));
            }
            let header_len = reader.stream_position()?.saturating_sub(elem_start);
            if let Some(rem) = segment_remaining.as_mut() {
                let total = header_len
                    .checked_add(size)
                    .ok_or_else(|| MuxError::Malformed("Segment child size overflow".into()))?;
                *rem = rem
                    .checked_sub(total)
                    .ok_or_else(|| MuxError::Malformed("Segment child overruns Segment".into()))?;
            }

            match id {
                ID_INFO => {
                    let payload = read_payload(&mut reader, size)?;
                    for (child_id, child) in parse_children(&payload)? {
                        if child_id == ID_TIMECODE_SCALE {
                            timecode_scale = parse_uint(&child)?.max(1);
                        } else if child_id == ID_DURATION {
                            if let Ok(d) = parse_float(&child) {
                                if d.is_finite() && d > 0.0 {
                                    source_duration_raw = Some(d);
                                }
                            }
                        }
                    }
                }
                ID_TRACKS => {
                    let payload = read_payload(&mut reader, size)?;
                    for (child_id, child) in parse_children(&payload)? {
                        if child_id != ID_TRACK_ENTRY {
                            continue;
                        }
                        let children = parse_children(&child)?;
                        let mut number = None;
                        let mut ttype = None;
                        let mut encrypted = false;
                        for (cid, cpayload) in &children {
                            if *cid == ID_TRACK_NUMBER {
                                number = Some(parse_uint(cpayload)?);
                            } else if *cid == ID_TRACK_TYPE {
                                ttype = Some(parse_uint(cpayload)?);
                            } else if *cid == ID_CONTENT_ENCODINGS {
                                encrypted = true;
                            }
                        }
                        if ttype == Some(wanted_track_type) && track_entry.is_none() {
                            if encrypted {
                                return Err(MuxError::Unsupported(
                                    "encrypted WebM ContentEncodings is not supported".into(),
                                ));
                            }
                            let number = number.ok_or_else(|| {
                                MuxError::Malformed("TrackEntry missing TrackNumber".into())
                            })?;
                            track_entry = Some(TrackEntry {
                                original_number: number,
                                children,
                            });
                        }
                    }
                }
                ID_CLUSTER => {
                    let Some(entry) = track_entry.take() else {
                        return Err(MuxError::Unsupported(
                            "first Cluster appeared before Tracks".into(),
                        ));
                    };
                    let source_duration_ms = source_duration_raw
                        .map(|d| d * (timecode_scale as f64) / (NANOS_PER_MS as f64));
                    let mut input = Self {
                        reader,
                        segment_remaining,
                        timecode_scale,
                        source_duration_ms,
                        track_number: entry.original_number,
                        track_entry: entry,
                        queued_blocks: VecDeque::new(),
                        cluster_timecode: 0,
                        eof: false,
                    };
                    input.read_cluster_payload(size)?;
                    return Ok(input);
                }
                _ => {
                    skip_bytes(&mut reader, size)?;
                }
            }
        }
    }

    fn read_payload(&mut self, size: u64) -> Result<Vec<u8>, MuxError> {
        read_payload(&mut self.reader, size)
    }

    fn read_cluster_payload(&mut self, size: u64) -> Result<(), MuxError> {
        let payload = self.read_payload(size)?;
        self.parse_cluster_children(&payload)
    }

    fn parse_cluster_children(&mut self, payload: &[u8]) -> Result<(), MuxError> {
        let mut cursor = io::Cursor::new(payload);
        // Reset cluster timecode per cluster so missing Timecode never inherits the prior cluster.
        self.cluster_timecode = 0;
        let mut saw_timecode = false;
        let mut items: Vec<(u64, Vec<u8>)> = Vec::new();
        while (cursor.position() as usize) < payload.len() {
            let id = read_element_id(&mut cursor)?;
            let (size, unknown) = read_element_size(&mut cursor)?;
            if unknown {
                return Err(MuxError::Unsupported("unknown-size cluster child".into()));
            }
            let start = cursor.position() as usize;
            let size_usize = usize::try_from(size)
                .map_err(|_| MuxError::Malformed("cluster child size overflows usize".into()))?;
            let end = start
                .checked_add(size_usize)
                .ok_or_else(|| MuxError::Malformed("cluster child size overflow".into()))?;
            if end > payload.len() {
                return Err(MuxError::Malformed("cluster child exceeds cluster".into()));
            }
            let child_payload = &payload[start..end];
            match id {
                ID_TIMECODE => {
                    let raw = parse_uint(child_payload)?;
                    self.cluster_timecode = i64::try_from(raw)
                        .map_err(|_| MuxError::Malformed("cluster timecode overflow".into()))?;
                    saw_timecode = true;
                }
                ID_SIMPLE_BLOCK | ID_BLOCK_GROUP => {
                    if saw_timecode {
                        match id {
                            ID_SIMPLE_BLOCK => {
                                if let Some(block) =
                                    self.parse_block(child_payload, BlockKind::Simple, Vec::new())?
                                {
                                    self.queued_blocks.push_back(block);
                                }
                            }
                            ID_BLOCK_GROUP => {
                                self.parse_block_group(child_payload)?;
                            }
                            _ => {}
                        }
                    } else {
                        items.push((id, child_payload.to_vec()));
                    }
                }
                _ => {}
            }
            cursor.seek(SeekFrom::Start(end as u64))?;
        }
        // Preserve original relative order for any blocks that preceded Timecode.
        for (id, child_payload) in items {
            match id {
                ID_SIMPLE_BLOCK => {
                    if let Some(block) =
                        self.parse_block(&child_payload, BlockKind::Simple, Vec::new())?
                    {
                        self.queued_blocks.push_back(block);
                    }
                }
                ID_BLOCK_GROUP => {
                    self.parse_block_group(&child_payload)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn parse_block_group(&mut self, payload: &[u8]) -> Result<(), MuxError> {
        let mut cursor = io::Cursor::new(payload);
        let mut block_payload: Option<Vec<u8>> = None;
        let mut extras = Vec::new();
        while (cursor.position() as usize) < payload.len() {
            let id = read_element_id(&mut cursor)?;
            let (size, unknown) = read_element_size(&mut cursor)?;
            if unknown {
                return Err(MuxError::Unsupported(
                    "unknown-size BlockGroup child".into(),
                ));
            }
            let start = cursor.position() as usize;
            let size_usize = usize::try_from(size)
                .map_err(|_| MuxError::Malformed("BlockGroup child size overflows usize".into()))?;
            let end = start
                .checked_add(size_usize)
                .ok_or_else(|| MuxError::Malformed("BlockGroup child size overflow".into()))?;
            if end > payload.len() {
                return Err(MuxError::Malformed(
                    "BlockGroup child exceeds BlockGroup".into(),
                ));
            }
            let child = &payload[start..end];
            if id == ID_BLOCK {
                block_payload = Some(child.to_vec());
            } else {
                // Reject BlockGroup extras that depend on TimecodeScale when input scale != 1ms.
                if (id == 0x9B || id == 0xFB) && self.timecode_scale != DEFAULT_TIMECODE_SCALE {
                    return Err(MuxError::Unsupported(
                        "non-1ms TimecodeScale with BlockDuration/ReferenceBlock".into(),
                    ));
                }
                // Preserve other BlockGroup children verbatim (re-serialized with id/size).
                let mut elem = Vec::new();
                write_element(&mut elem, id, child)?;
                extras.extend_from_slice(&elem);
            }
            cursor.seek(SeekFrom::Start(end as u64))?;
        }
        let Some(block_payload) = block_payload else {
            return Ok(());
        };
        if let Some(block) = self.parse_block(&block_payload, BlockKind::Group, extras)? {
            self.queued_blocks.push_back(block);
        }
        Ok(())
    }

    fn parse_block(
        &self,
        payload: &[u8],
        kind: BlockKind,
        group_extras: Vec<u8>,
    ) -> Result<Option<Block>, MuxError> {
        let mut cursor = io::Cursor::new(payload);
        let track_number = read_track_vint(&mut cursor)?;
        let mut rel_bytes = [0u8; 2];
        cursor.read_exact(&mut rel_bytes)?;
        let rel = i16::from_be_bytes(rel_bytes);
        let mut flags_buf = [0u8; 1];
        cursor.read_exact(&mut flags_buf)?;
        let flags = flags_buf[0];
        if flags & 0x06 != 0 {
            return Err(MuxError::Unsupported(
                "laced blocks are not supported".into(),
            ));
        }
        if track_number != self.track_number {
            return Ok(None);
        }
        let pos = cursor.position() as usize;
        if pos > payload.len() {
            return Err(MuxError::Malformed("truncated block header".into()));
        }
        let abs_ticks = self
            .cluster_timecode
            .checked_add(i64::from(rel))
            .ok_or_else(|| MuxError::Malformed("block timestamp overflow".into()))?;
        if abs_ticks < 0 {
            return Err(MuxError::Malformed("negative block timestamp".into()));
        }
        let abs_ns = (abs_ticks as u128)
            .checked_mul(u128::from(self.timecode_scale))
            .ok_or_else(|| MuxError::Malformed("block timestamp overflow".into()))?;
        let time_ms = i64::try_from(abs_ns / u128::from(NANOS_PER_MS))
            .map_err(|_| MuxError::Malformed("block timestamp exceeds i64 ms".into()))?;
        Ok(Some(Block {
            time_ms,
            flags,
            payload: payload[pos..].to_vec(),
            kind,
            group_extras,
        }))
    }

    fn next_block(&mut self) -> Result<Option<Block>, MuxError> {
        loop {
            if let Some(block) = self.queued_blocks.pop_front() {
                return Ok(Some(block));
            }
            if self.eof {
                return Ok(None);
            }
            if self.segment_remaining == Some(0) {
                self.eof = true;
                return Ok(None);
            }
            let elem_start = self.reader.stream_position()?;
            let id = match read_element_id(&mut self.reader) {
                Ok(id) => id,
                Err(MuxError::Io(err)) if err.kind() == io::ErrorKind::UnexpectedEof => {
                    self.eof = true;
                    return Ok(None);
                }
                Err(err) => return Err(err),
            };
            let (size, unknown) = read_element_size(&mut self.reader)?;
            if unknown {
                return Err(MuxError::Unsupported(
                    "unknown-size top-level Segment child".into(),
                ));
            }
            let header_len = self.reader.stream_position()?.saturating_sub(elem_start);
            if let Some(rem) = self.segment_remaining.as_mut() {
                let total = header_len
                    .checked_add(size)
                    .ok_or_else(|| MuxError::Malformed("Segment child size overflow".into()))?;
                *rem = rem
                    .checked_sub(total)
                    .ok_or_else(|| MuxError::Malformed("Segment child overruns Segment".into()))?;
            }
            if id == ID_CLUSTER {
                self.read_cluster_payload(size)?;
            } else {
                skip_bytes(&mut self.reader, size)?;
            }
        }
    }
}

fn read_track_vint<R: Read>(r: &mut R) -> Result<u64, MuxError> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first)?;
    let b = first[0];
    if b == 0 {
        return Err(MuxError::Malformed("invalid block track number".into()));
    }
    let len = b.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(MuxError::Malformed("block track number too long".into()));
    }
    let marker = 0x80u8 >> (len - 1);
    let mut value = u64::from(b & (marker - 1));
    for _ in 1..len {
        let mut next = [0u8; 1];
        r.read_exact(&mut next)?;
        value = (value << 8) | u64::from(next[0]);
    }
    Ok(value)
}

fn write_track_vint<W: Write>(w: &mut W, track: u64) -> io::Result<()> {
    write_size(w, track)
}

fn skip_bytes<R: Read + Seek>(r: &mut R, size: u64) -> Result<(), MuxError> {
    let cur = r.stream_position()?;
    let end = cur
        .checked_add(size)
        .ok_or_else(|| MuxError::Malformed("skip offset overflow".into()))?;
    let file_len = r.seek(SeekFrom::End(0))?;
    if end > file_len {
        return Err(MuxError::Malformed("unexpected EOF while skipping".into()));
    }
    r.seek(SeekFrom::Start(end))?;
    Ok(())
}

fn read_payload<R: Read>(r: &mut R, size: u64) -> Result<Vec<u8>, MuxError> {
    if size > 256 * 1024 * 1024 {
        return Err(MuxError::Unsupported(
            "element payload exceeds 256 MiB limit".into(),
        ));
    }
    // Read incrementally so a tiny crafted file claiming a 256 MiB element hits EOF
    // without allocating 256 MiB up front.
    let mut target = usize::try_from(size)
        .map_err(|_| MuxError::Unsupported("element payload exceeds usize limit".into()))?;
    let mut buf = Vec::with_capacity(target.min(64 * 1024));
    let mut chunk = [0u8; 64 * 1024];
    while target > 0 {
        let want = target.min(chunk.len());
        let n = r.read(&mut chunk[..want])?;
        if n == 0 {
            return Err(MuxError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF reading EBML element payload",
            )));
        }
        buf.extend_from_slice(&chunk[..n]);
        target -= n;
    }
    Ok(buf)
}

/// Merges a video track from `video_path` and an audio track from `audio_path`
/// into a single WebM written to `output_path`.
pub fn merge_webm(
    video_path: &Path,
    audio_path: &Path,
    output_path: &Path,
) -> Result<(), MuxError> {
    let mut video = WebmInput::open(video_path, TRACK_TYPE_VIDEO)?;
    let mut audio = WebmInput::open(audio_path, TRACK_TYPE_AUDIO)?;

    let file = File::create(output_path)?;
    let mut out = BufWriter::new(file);

    write_ebml_header(&mut out)?;
    // Segment with unknown size (valid WebM; avoids buffering the whole output).
    write_element_id(&mut out, ID_SEGMENT)?;
    out.write_all(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF])?;
    let segment_data_start = out.stream_position()?;

    // Reserve fixed space for SeekHead (patched once Cues position is known).
    let seek_head_file_offset = out.stream_position()?;
    write_void_exact(&mut out, SEEK_HEAD_RESERVE_BYTES)?;

    let info_rel_pos = out.stream_position()?.saturating_sub(segment_data_start);
    let duration_value_offset = write_info_with_duration_slot(&mut out)?;

    let tracks_rel_pos = out.stream_position()?.saturating_sub(segment_data_start);
    write_tracks(&mut out, &video.track_entry, &audio.track_entry)?;

    let mut cluster = ClusterWriter::new(segment_data_start);
    let mut next_video = video.next_block()?;
    let mut next_audio = audio.next_block()?;
    let mut max_time_ms: Option<i64> = None;
    let mut last_video_ms: Option<i64> = None;
    let mut last_video_delta: i64 = 0;
    let mut last_audio_ms: Option<i64> = None;
    let mut last_audio_delta: i64 = 0;

    loop {
        let (block, new_track) = match (&next_video, &next_audio) {
            (None, None) => break,
            (Some(_), None) => {
                let b = next_video
                    .take()
                    .ok_or_else(|| MuxError::Malformed("missing video block".into()))?;
                next_video = video.next_block()?;
                (b, 1u64)
            }
            (None, Some(_)) => {
                let b = next_audio
                    .take()
                    .ok_or_else(|| MuxError::Malformed("missing audio block".into()))?;
                next_audio = audio.next_block()?;
                (b, 2u64)
            }
            (Some(v), Some(a)) => {
                if v.time_ms <= a.time_ms {
                    let b = next_video
                        .take()
                        .ok_or_else(|| MuxError::Malformed("missing video block".into()))?;
                    next_video = video.next_block()?;
                    (b, 1u64)
                } else {
                    let b = next_audio
                        .take()
                        .ok_or_else(|| MuxError::Malformed("missing audio block".into()))?;
                    next_audio = audio.next_block()?;
                    (b, 2u64)
                }
            }
        };
        if new_track == 1 {
            if let Some(prev) = last_video_ms {
                let d = block.time_ms.saturating_sub(prev);
                if d > 0 {
                    last_video_delta = d;
                }
            }
            last_video_ms = Some(block.time_ms);
        } else {
            if let Some(prev) = last_audio_ms {
                let d = block.time_ms.saturating_sub(prev);
                if d > 0 {
                    last_audio_delta = d;
                }
            }
            last_audio_ms = Some(block.time_ms);
        }
        max_time_ms = Some(max_time_ms.map_or(block.time_ms, |m| m.max(block.time_ms)));
        cluster.push(&mut out, &block, new_track)?;
    }
    cluster.finish(&mut out)?;

    let cues_rel_pos = if !cluster.cues.is_empty() {
        let pos = out.stream_position()?.saturating_sub(segment_data_start);
        write_cues(&mut out, &cluster.cues)?;
        Some(pos)
    } else {
        None
    };

    // Compute final duration in ms (prefer max of source header durations and
    // observed stream end + last frame duration).
    let tail_delta = last_video_delta.max(last_audio_delta).clamp(1, 1_000);
    let computed_ms = max_time_ms.map_or(0.0, |m| (m.max(0) + tail_delta) as f64);
    let mut final_duration_ms = computed_ms;
    for src_dur in [video.source_duration_ms, audio.source_duration_ms]
        .into_iter()
        .flatten()
    {
        if src_dur > final_duration_ms {
            final_duration_ms = src_dur;
        }
    }

    // Patch Duration inside Info in-place.
    out.flush()?;
    out.seek(SeekFrom::Start(duration_value_offset))?;
    out.write_all(&final_duration_ms.to_be_bytes())?;

    // Patch SeekHead at start of Segment pointing to Info, Tracks, and Cues.
    let seek_head = build_seek_head(info_rel_pos, tracks_rel_pos, cues_rel_pos)?;
    if seek_head.len() <= SEEK_HEAD_RESERVE_BYTES {
        let pad = SEEK_HEAD_RESERVE_BYTES - seek_head.len();
        if pad == 0 || pad >= 2 {
            out.seek(SeekFrom::Start(seek_head_file_offset))?;
            out.write_all(&seek_head)?;
            if pad >= 2 {
                write_void_exact(&mut out, pad)?;
            }
        }
    }

    out.flush()?;
    Ok(())
}

fn write_void_exact<W: Write>(w: &mut W, total_bytes: usize) -> io::Result<()> {
    if total_bytes < 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "EBML Void requires at least 2 bytes",
        ));
    }
    // ID_VOID is 1 byte (0xEC). For payload <= 126 bytes, size VINT is 1 byte.
    let payload_len = total_bytes - 2;
    if payload_len <= 126 {
        write_element_id(w, ID_VOID)?;
        write_size(w, payload_len as u64)?;
        w.write_all(&vec![0u8; payload_len])
    } else {
        let payload_len = total_bytes - 3;
        write_element_id(w, ID_VOID)?;
        let encoded = 0x4000u16 | (payload_len as u16);
        w.write_all(&encoded.to_be_bytes())?;
        w.write_all(&vec![0u8; payload_len])
    }
}

fn build_seek_head(
    info_rel_pos: u64,
    tracks_rel_pos: u64,
    cues_rel_pos: Option<u64>,
) -> io::Result<Vec<u8>> {
    let mut payload = Vec::new();
    let mut push_seek = |id: u64, pos: u64| -> io::Result<()> {
        let mut seek_payload = Vec::new();
        let mut id_bytes = Vec::new();
        write_element_id(&mut id_bytes, id)?;
        write_element(&mut seek_payload, ID_SEEK_ID, &id_bytes)?;
        write_uint_element(&mut seek_payload, ID_SEEK_POSITION, pos)?;
        write_master(&mut payload, ID_SEEK, &seek_payload)
    };
    push_seek(ID_INFO, info_rel_pos)?;
    push_seek(ID_TRACKS, tracks_rel_pos)?;
    if let Some(cues_pos) = cues_rel_pos {
        push_seek(ID_CUES, cues_pos)?;
    }
    let mut elem = Vec::new();
    write_master(&mut elem, ID_SEEK_HEAD, &payload)?;
    Ok(elem)
}

fn write_ebml_header<W: Write>(w: &mut W) -> io::Result<()> {
    let mut payload = Vec::new();
    write_uint_element(&mut payload, 0x4286, 1)?; // EBMLVersion
    write_uint_element(&mut payload, 0x42F7, 1)?; // EBMLReadVersion
    write_uint_element(&mut payload, 0x42F2, 4)?; // EBMLMaxIDLength
    write_uint_element(&mut payload, 0x42F3, 8)?; // EBMLMaxSizeLength
    write_string_element(&mut payload, 0x4282, "webm")?; // DocType
    write_uint_element(&mut payload, 0x4287, 4)?; // DocTypeVersion
    write_uint_element(&mut payload, 0x4285, 2)?; // DocTypeReadVersion
    write_master(w, ID_EBML, &payload)
}

/// Writes `Info` including an 8-byte `Duration` (`0x4489`) float slot and
/// returns the absolute file offset of the 8-byte IEEE-754 value for in-place
/// patching once all clusters are written.
fn write_info_with_duration_slot<W: Write + Seek>(w: &mut W) -> io::Result<u64> {
    let mut payload = Vec::new();
    write_uint_element(&mut payload, ID_TIMECODE_SCALE, DEFAULT_TIMECODE_SCALE)?;
    write_element_id(&mut payload, ID_DURATION)?;
    write_size(&mut payload, 8)?;
    let duration_in_payload = payload.len();
    payload.extend_from_slice(&0.0f64.to_be_bytes());
    write_string_element(&mut payload, 0x4D80, "mediahub-rs")?; // MuxingApp
    write_string_element(&mut payload, 0x5741, "mediahub-rs")?; // WritingApp

    write_element_id(w, ID_INFO)?;
    write_size(w, payload.len() as u64)?;
    let payload_file_start = w.stream_position()?;
    w.write_all(&payload)?;
    Ok(payload_file_start + duration_in_payload as u64)
}

#[cfg(test)]
fn write_info<W: Write>(w: &mut W) -> io::Result<()> {
    let mut payload = Vec::new();
    write_uint_element(&mut payload, ID_TIMECODE_SCALE, DEFAULT_TIMECODE_SCALE)?;
    write_string_element(&mut payload, 0x4D80, "mediahub-rs")?; // MuxingApp
    write_string_element(&mut payload, 0x5741, "mediahub-rs")?; // WritingApp
    write_master(w, ID_INFO, &payload)
}

fn write_tracks<W: Write>(w: &mut W, video: &TrackEntry, audio: &TrackEntry) -> io::Result<()> {
    let mut payload = Vec::new();
    let video_entry = video.serialize(1);
    write_element(&mut payload, ID_TRACK_ENTRY, &video_entry)?;
    let audio_entry = audio.serialize(2);
    write_element(&mut payload, ID_TRACK_ENTRY, &audio_entry)?;
    write_master(w, ID_TRACKS, &payload)
}

#[derive(Debug, Clone, Copy)]
struct CueEntry {
    time_ms: u64,
    track: u64,
    cluster_rel_pos: u64,
}

fn write_cues<W: Write>(w: &mut W, cues: &[CueEntry]) -> io::Result<()> {
    let mut payload = Vec::new();
    for cue in cues {
        let mut pos_payload = Vec::new();
        write_uint_element(&mut pos_payload, ID_CUE_TRACK, cue.track)?;
        write_uint_element(
            &mut pos_payload,
            ID_CUE_CLUSTER_POSITION,
            cue.cluster_rel_pos,
        )?;

        let mut point_payload = Vec::new();
        write_uint_element(&mut point_payload, ID_CUE_TIME, cue.time_ms)?;
        write_master(&mut point_payload, ID_CUE_TRACK_POSITIONS, &pos_payload)?;
        write_master(&mut payload, ID_CUE_POINT, &point_payload)?;
    }
    write_master(w, ID_CUES, &payload)
}

struct ClusterWriter {
    segment_data_start: u64,
    payload: Vec<u8>,
    start_ms: Option<i64>,
    first_video_keyframe_ms: Option<i64>,
    cues: Vec<CueEntry>,
}

impl ClusterWriter {
    fn new(segment_data_start: u64) -> Self {
        Self {
            segment_data_start,
            payload: Vec::new(),
            start_ms: None,
            first_video_keyframe_ms: None,
            cues: Vec::new(),
        }
    }

    fn push<W: Write + Seek>(
        &mut self,
        out: &mut W,
        block: &Block,
        new_track: u64,
    ) -> io::Result<()> {
        let is_video_keyframe = new_track == 1 && (block.flags & 0x80) != 0;
        let needs_new = match self.start_ms {
            None => true,
            Some(start) => {
                block.time_ms - start > MAX_CLUSTER_SPAN_MS
                    || self.payload.len() > MAX_CLUSTER_BYTES
                    || block.time_ms < start
                    || (is_video_keyframe
                        && self.first_video_keyframe_ms.is_some()
                        && (block.time_ms - start >= 1_000 || self.payload.len() > 64 * 1024))
            }
        };
        if needs_new {
            self.finish(out)?;
            self.start_ms = Some(block.time_ms);
            let mut ts_payload = Vec::new();
            write_uint_payload(&mut ts_payload, block.time_ms.max(0) as u64)?;
            write_element(&mut self.payload, ID_TIMECODE, &ts_payload)?;
        }
        if is_video_keyframe && self.first_video_keyframe_ms.is_none() {
            self.first_video_keyframe_ms = Some(block.time_ms);
        }
        let start = self.start_ms.unwrap_or(block.time_ms);
        let rel = (block.time_ms - start).clamp(0, i64::from(i16::MAX)) as i16;
        let mut block_header = Vec::with_capacity(12 + block.payload.len());
        write_track_vint(&mut block_header, new_track)?;
        block_header.extend_from_slice(&rel.to_be_bytes());
        block_header.push(block.flags);
        block_header.extend_from_slice(&block.payload);

        match block.kind {
            BlockKind::Simple => {
                write_element(&mut self.payload, ID_SIMPLE_BLOCK, &block_header)?;
            }
            BlockKind::Group => {
                let mut group = Vec::new();
                write_element(&mut group, ID_BLOCK, &block_header)?;
                group.extend_from_slice(&block.group_extras);
                write_element(&mut self.payload, ID_BLOCK_GROUP, &group)?;
            }
        }
        Ok(())
    }

    fn finish<W: Write + Seek>(&mut self, out: &mut W) -> io::Result<()> {
        if let Some(start) = self.start_ms {
            if !self.payload.is_empty() {
                let cluster_rel_pos = out
                    .stream_position()?
                    .saturating_sub(self.segment_data_start);
                if let Some(kf_ms) = self.first_video_keyframe_ms {
                    self.cues.push(CueEntry {
                        time_ms: kf_ms.max(0) as u64,
                        track: 1,
                        cluster_rel_pos,
                    });
                } else if self.cues.is_empty() {
                    self.cues.push(CueEntry {
                        time_ms: start.max(0) as u64,
                        track: 1,
                        cluster_rel_pos,
                    });
                }
                write_master(out, ID_CLUSTER, &self.payload)?;
            }
        }
        self.payload.clear();
        self.start_ms = None;
        self.first_video_keyframe_ms = None;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "mh-mux-test-{tag}-{}-{}.webm",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ))
    }

    fn track_entry(number: u64, track_type: u64, codec_id: &str, extra: &[u8]) -> Vec<u8> {
        let mut payload = Vec::new();
        write_uint_element(&mut payload, ID_TRACK_NUMBER, number).unwrap();
        write_uint_element(&mut payload, 0x73C5, number).unwrap(); // TrackUID
        write_uint_element(&mut payload, ID_TRACK_TYPE, track_type).unwrap();
        write_element(&mut payload, 0x63A2, &[0xDE, 0xAD, 0xBE, 0xEF]).unwrap(); // CodecPrivate
        write_string_element(&mut payload, 0x86, codec_id).unwrap(); // CodecID
        payload.extend_from_slice(extra);
        payload
    }

    fn write_webm_fixture(
        path: &Path,
        track_type: u64,
        track_number: u64,
        codec_id: &str,
        extra_track: &[u8],
        blocks: &[(i64, u8, &[u8])],
    ) -> Result<(), MuxError> {
        let mut out = Vec::new();
        write_ebml_header(&mut out)?;
        write_element_id(&mut out, ID_SEGMENT)?;
        out.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        write_info(&mut out)?;
        let entry = track_entry(track_number, track_type, codec_id, extra_track);
        let mut tracks_payload = Vec::new();
        write_element(&mut tracks_payload, ID_TRACK_ENTRY, &entry)?;
        write_master(&mut out, ID_TRACKS, &tracks_payload)?;
        if !blocks.is_empty() {
            let mut cluster = Vec::new();
            let start = blocks[0].0;
            let mut ts = Vec::new();
            write_uint_payload(&mut ts, start as u64)?;
            write_element(&mut cluster, ID_TIMECODE, &ts)?;
            for (time, flags, payload) in blocks {
                let mut hdr = Vec::new();
                write_track_vint(&mut hdr, track_number)?;
                let rel = (*time - start) as i16;
                hdr.extend_from_slice(&rel.to_be_bytes());
                hdr.push(*flags);
                hdr.extend_from_slice(payload);
                write_element(&mut cluster, ID_SIMPLE_BLOCK, &hdr)?;
            }
            write_master(&mut out, ID_CLUSTER, &cluster)?;
        }
        std::fs::write(path, &out)?;
        Ok(())
    }

    #[test]
    fn merges_video_and_audio_tracks_in_timestamp_order() -> Result<(), MuxError> {
        let video = temp_path("video");
        let audio = temp_path("audio");
        let out = temp_path("out");
        let video_extra = {
            let mut v = Vec::new();
            write_uint_element(&mut v, 0xB0, 320).unwrap();
            write_uint_element(&mut v, 0xBA, 240).unwrap();
            let mut video = Vec::new();
            write_master(&mut video, 0xE0, &v).unwrap();
            video
        };
        let audio_extra = {
            let mut a = Vec::new();
            write_float_element(&mut a, 0xB5, 48_000.0).unwrap();
            write_uint_element(&mut a, 0x9F, 2).unwrap();
            let mut audio = Vec::new();
            write_master(&mut audio, 0xE1, &a).unwrap();
            audio
        };
        write_webm_fixture(
            &video,
            TRACK_TYPE_VIDEO,
            7,
            "V_VP9",
            &video_extra,
            &[(0, 0x80, b"V0"), (1000, 0x80, b"V1")],
        )?;
        write_webm_fixture(
            &audio,
            TRACK_TYPE_AUDIO,
            9,
            "A_OPUS",
            &audio_extra,
            &[(0, 0x80, b"A0"), (500, 0x80, b"A1"), (1500, 0x80, b"A2")],
        )?;

        merge_webm(&video, &audio, &out)?;

        let bytes = std::fs::read(&out)?;
        assert_eq!(&bytes[0..4], &[0x1A, 0x45, 0xDF, 0xA3]);
        // Parse merged output with our reader path: video track must be renumbered to 1,
        // audio to 2, and timestamps must interleave (0, 0, 500, 1000, 1500).
        let mut input = WebmInput::open(&out, TRACK_TYPE_VIDEO)?;
        assert_eq!(input.track_number, 1);
        let mut video_times = Vec::new();
        while let Some(block) = input.next_block()? {
            video_times.push(block.time_ms);
            let payload = block.payload;
            assert!(payload.len() == 2 && payload[0] == b'V');
        }
        assert_eq!(video_times, vec![0, 1000]);

        // Audio blocks in merged output are numbered 2; open selecting audio.
        let mut audio_in = WebmInput::open(&out, TRACK_TYPE_AUDIO)?;
        assert_eq!(audio_in.track_number, 2);
        let mut audio_times = Vec::new();
        while let Some(block) = audio_in.next_block()? {
            audio_times.push(block.time_ms);
        }
        assert_eq!(audio_times, vec![0, 500, 1500]);

        // Check track entries in output carry both codec IDs.
        assert!(bytes.windows(6).any(|w| w == b"A_OPUS"));
        assert!(bytes.windows(5).any(|w| w == b"V_VP9"));

        let _ = std::fs::remove_file(&video);
        let _ = std::fs::remove_file(&audio);
        let _ = std::fs::remove_file(&out);
        Ok(())
    }

    #[test]
    fn rejects_malformed_and_non_webm_inputs() {
        let bad = temp_path("bad");
        std::fs::write(&bad, b"not an ebml file at all").unwrap();
        let out = temp_path("reject-out");
        assert!(matches!(
            merge_webm(&bad, &bad, &out),
            Err(MuxError::Unsupported(_))
        ));
        let _ = std::fs::remove_file(&bad);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn write_size_never_emits_reserved_all_ones_vint() {
        let mut buf = Vec::new();
        write_size(&mut buf, 126).unwrap();
        assert_eq!(buf, vec![0xFE]); // max 1-byte known size
        buf.clear();
        write_size(&mut buf, 127).unwrap();
        assert_eq!(buf, vec![0x40, 0x7F]); // must expand to 2 bytes, NOT 0xFF!
        let (decoded, unknown) = read_element_size(&mut io::Cursor::new(&buf)).unwrap();
        assert_eq!(decoded, 127);
        assert!(!unknown);
    }

    #[test]
    fn merges_real_ffmpeg_webm_with_duration_cues_and_seek(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let ffmpeg_ok = std::process::Command::new("ffmpeg")
            .arg("-version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        let ffprobe_ok = std::process::Command::new("ffprobe")
            .arg("-version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ffmpeg_ok || !ffprobe_ok {
            return Ok(());
        }
        let video = temp_path("real-v");
        let audio = temp_path("real-a");
        let out = temp_path("real-out");
        let run = |args: &[&str]| -> Result<(), Box<dyn std::error::Error>> {
            let status = std::process::Command::new("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-y"])
                .args(args)
                .status()?;
            if !status.success() {
                return Err(format!("ffmpeg failed: {args:?}").into());
            }
            Ok(())
        };
        run(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x120:rate=10:duration=2",
            "-c:v",
            "libvpx",
            "-g",
            "10",
            video.to_str().unwrap(),
        ])?;
        run(&[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-c:a",
            "libopus",
            "-b:a",
            "64k",
            audio.to_str().unwrap(),
        ])?;

        merge_webm(&video, &audio, &out)?;

        // Verify Cues element (0x1C53BB6B) and Duration element (0x4489) exist in output.
        let bytes = std::fs::read(&out)?;
        assert!(
            bytes.windows(4).any(|w| w == [0x1C, 0x53, 0xBB, 0x6B]),
            "merged WebM missing Cues element"
        );
        assert!(
            bytes.windows(2).any(|w| w == [0x44, 0x89]),
            "merged WebM missing Duration element"
        );

        let probe = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration:stream=codec_type,codec_name",
                "-of",
                "default=noprint_wrappers=1",
            ])
            .arg(&out)
            .output()?;
        assert!(
            probe.status.success(),
            "ffprobe failed: {}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let stdout = String::from_utf8_lossy(&probe.stdout);
        let dur_line = stdout
            .lines()
            .find(|l| l.starts_with("duration="))
            .unwrap_or("");
        let dur: f64 = dur_line
            .trim_start_matches("duration=")
            .parse()
            .unwrap_or(0.0);
        assert!(
            (1.5..=2.5).contains(&dur),
            "expected ~2.0s WebM duration, got {dur} ({stdout})"
        );

        // Seek to 1.0s and decode cleanly with ffmpeg.
        let decode = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-ss", "1.0", "-i"])
            .arg(&out)
            .args(["-f", "null", "-"])
            .output()?;
        assert!(
            decode.status.success(),
            "ffmpeg WebM seek/decode failed: {}",
            String::from_utf8_lossy(&decode.stderr)
        );

        let _ = std::fs::remove_file(&video);
        let _ = std::fs::remove_file(&audio);
        let _ = std::fs::remove_file(&out);
        Ok(())
    }

    #[test]
    fn read_payload_hits_eof_without_preallocating_huge_buffer() {
        let mut tiny = io::Cursor::new(vec![0xAA; 16]);
        let err = read_payload(&mut tiny, 256 * 1024 * 1024).unwrap_err();
        assert!(matches!(err, MuxError::Io(_)));
    }
}
