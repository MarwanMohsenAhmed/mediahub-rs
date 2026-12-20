//! Pure-Rust MP4 copy-merge for a video track from an MP4 and an audio track
//! from an M4A/MP4, without re-encoding or an external `ffmpeg`.
//!
//! Supports both non-fragmented ISO-BMFF inputs (`stsd`/`stts`/`stsc`/`stsz`/`stco`/`co64`,
//! optional `ctts`/`stss`/`elst`) and fragmented MP4 / DASH inputs (`mvex`/`trex` +
//! `moof`/`traf`/`tfhd`/`trun`), rewriting them into a standard faststart (`ftyp` +
//! `moov` + `mdat`) MP4. Encrypted inputs (`encv`/`enca`/`sinf`/`senc`/`saiz`/`saio`)
//! or unusual layouts return [`MuxError::Unsupported`] so callers can fall back to `ffmpeg`.

use crate::webm::MuxError;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

const MAX_MOOV_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MOOF_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SAMPLES: usize = 5_000_000;
const OUTPUT_MOVIE_TIMESCALE: u32 = 1_000;

const BOX_FTYP: [u8; 4] = *b"ftyp";
const BOX_MOOV: [u8; 4] = *b"moov";
const BOX_MOOF: [u8; 4] = *b"moof";
const BOX_MVHD: [u8; 4] = *b"mvhd";
const BOX_TRAK: [u8; 4] = *b"trak";
const BOX_TKHD: [u8; 4] = *b"tkhd";
const BOX_EDTS: [u8; 4] = *b"edts";
const BOX_ELST: [u8; 4] = *b"elst";
const BOX_MDIA: [u8; 4] = *b"mdia";
const BOX_MDHD: [u8; 4] = *b"mdhd";
const BOX_HDLR: [u8; 4] = *b"hdlr";
const BOX_MINF: [u8; 4] = *b"minf";
const BOX_STBL: [u8; 4] = *b"stbl";
const BOX_STSD: [u8; 4] = *b"stsd";
const BOX_STTS: [u8; 4] = *b"stts";
const BOX_CTTS: [u8; 4] = *b"ctts";
const BOX_STSS: [u8; 4] = *b"stss";
const BOX_STSC: [u8; 4] = *b"stsc";
const BOX_STSZ: [u8; 4] = *b"stsz";
const BOX_STZ2: [u8; 4] = *b"stz2";
const BOX_STCO: [u8; 4] = *b"stco";
const BOX_CO64: [u8; 4] = *b"co64";
const BOX_SENC: [u8; 4] = *b"senc";
const BOX_SAIZ: [u8; 4] = *b"saiz";
const BOX_SAIO: [u8; 4] = *b"saio";
const BOX_SINF: [u8; 4] = *b"sinf";
const BOX_ENCV: [u8; 4] = *b"encv";
const BOX_ENCA: [u8; 4] = *b"enca";
const BOX_MVEX: [u8; 4] = *b"mvex";
const BOX_TREX: [u8; 4] = *b"trex";
const BOX_TRAF: [u8; 4] = *b"traf";
const BOX_TFHD: [u8; 4] = *b"tfhd";
const BOX_TRUN: [u8; 4] = *b"trun";

const HANDLER_VIDEO: [u8; 4] = *b"vide";
const HANDLER_AUDIO: [u8; 4] = *b"soun";

type BoxResult<T> = Result<T, MuxError>;

#[derive(Debug, Clone, Copy)]
struct SampleRef {
    offset: u64,
    size: u32,
}

#[derive(Debug, Clone, Copy)]
struct ElstEntry {
    segment_duration: u64,
    media_time: i64,
    rate_int: i16,
    rate_frac: i16,
}

struct SourceTrack {
    handler: [u8; 4],
    timescale: u32,
    language: u16,
    media_duration: u64,
    sample_count: u64,
    samples: Vec<SampleRef>,
    stsd: Vec<u8>,
    stts: Vec<u8>,
    ctts: Option<Vec<u8>>,
    stss: Option<Vec<u8>>,
    stsz: Vec<u8>,
    hdlr: Vec<u8>,
    width_fixed: u32,
    height_fixed: u32,
    matrix: [u32; 9],
    elst: Vec<ElstEntry>,
}

const IDENTITY_MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

struct SourceInput {
    movie_timescale: u32,
    track: SourceTrack,
}

fn read_u32(bytes: &[u8], offset: usize) -> BoxResult<u32> {
    bytes
        .get(offset..offset + 4)
        .ok_or_else(|| MuxError::Malformed("truncated MP4 field".into()))
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_u64(bytes: &[u8], offset: usize) -> BoxResult<u64> {
    bytes
        .get(offset..offset + 8)
        .ok_or_else(|| MuxError::Malformed("truncated MP4 field".into()))
        .map(|s| u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

fn read_u16(bytes: &[u8], offset: usize) -> BoxResult<u16> {
    bytes
        .get(offset..offset + 2)
        .ok_or_else(|| MuxError::Malformed("truncated MP4 field".into()))
        .map(|s| u16::from_be_bytes([s[0], s[1]]))
}

fn read_i64(bytes: &[u8], offset: usize) -> BoxResult<i64> {
    read_u64(bytes, offset).map(|v| v as i64)
}

/// Parses the child boxes of a payload slice into `(type, payload)` pairs.
fn iter_boxes(mut data: &[u8]) -> BoxResult<Vec<([u8; 4], &[u8])>> {
    let mut out = Vec::new();
    while !data.is_empty() {
        if data.len() < 8 {
            return Err(MuxError::Malformed("truncated MP4 box header".into()));
        }
        let size32 = read_u32(data, 0)?;
        let typ = [data[4], data[5], data[6], data[7]];
        let (header_len, size) = if size32 == 1 {
            if data.len() < 16 {
                return Err(MuxError::Malformed(
                    "truncated large-size MP4 box header".into(),
                ));
            }
            let size64 = read_u64(data, 8)?;
            (16usize, size64)
        } else if size32 == 0 {
            (8usize, data.len() as u64)
        } else {
            (8usize, u64::from(size32))
        };
        if size < header_len as u64 || size > data.len() as u64 {
            return Err(MuxError::Malformed(format!(
                "MP4 box size {} exceeds parent payload",
                size
            )));
        }
        let end = size as usize;
        out.push((typ, &data[header_len..end]));
        data = &data[end..];
    }
    Ok(out)
}

fn find_box<'a>(children: &[([u8; 4], &'a [u8])], typ: &[u8; 4]) -> Option<&'a [u8]> {
    children
        .iter()
        .find(|(t, _)| t == typ)
        .map(|(_, payload)| *payload)
}

fn required_box<'a>(
    children: &[([u8; 4], &'a [u8])],
    typ: &[u8; 4],
    context: &str,
) -> BoxResult<&'a [u8]> {
    find_box(children, typ)
        .ok_or_else(|| MuxError::Malformed(format!("MP4 {context} missing box {:?}", typ)))
}

fn parse_mvhd_timescale(payload: &[u8]) -> BoxResult<u32> {
    if payload.len() < 4 {
        return Err(MuxError::Malformed("truncated mvhd".into()));
    }
    let version = payload[0];
    let ts = match version {
        0 => read_u32(payload, 12)?,
        1 => read_u32(payload, 20)?,
        _ => return Err(MuxError::Unsupported(format!("mvhd version {version}"))),
    };
    if ts == 0 {
        return Err(MuxError::Malformed("mvhd timescale is zero".into()));
    }
    Ok(ts)
}

fn parse_mdhd(payload: &[u8]) -> BoxResult<(u32, u16)> {
    if payload.len() < 4 {
        return Err(MuxError::Malformed("truncated mdhd".into()));
    }
    let version = payload[0];
    let (timescale, language) = match version {
        0 => {
            if payload.len() < 24 {
                return Err(MuxError::Malformed("truncated mdhd v0".into()));
            }
            (read_u32(payload, 12)?, read_u16(payload, 20)?)
        }
        1 => {
            if payload.len() < 36 {
                return Err(MuxError::Malformed("truncated mdhd v1".into()));
            }
            (read_u32(payload, 20)?, read_u16(payload, 32)?)
        }
        _ => return Err(MuxError::Unsupported(format!("mdhd version {version}"))),
    };
    if timescale == 0 {
        return Err(MuxError::Malformed("mdhd timescale is zero".into()));
    }
    Ok((timescale, language))
}

fn parse_tkhd_geometry(payload: &[u8]) -> BoxResult<(u32, u32, u32, [u32; 9])> {
    if payload.len() < 4 {
        return Err(MuxError::Malformed("truncated tkhd".into()));
    }
    let version = payload[0];
    let (id_off, matrix_off, w_off, h_off) = match version {
        0 => (12usize, 40usize, 76usize, 80usize),
        1 => (20usize, 52usize, 88usize, 92usize),
        _ => return Err(MuxError::Unsupported(format!("tkhd version {version}"))),
    };
    if payload.len() < h_off + 4 {
        return Err(MuxError::Malformed("truncated tkhd dimensions".into()));
    }
    let track_id = read_u32(payload, id_off)?;
    let mut matrix = [0u32; 9];
    for (i, slot) in matrix.iter_mut().enumerate() {
        *slot = read_u32(payload, matrix_off + i * 4)?;
    }
    Ok((
        track_id,
        read_u32(payload, w_off)?,
        read_u32(payload, h_off)?,
        matrix,
    ))
}

fn parse_hdlr_type(payload: &[u8]) -> BoxResult<[u8; 4]> {
    if payload.len() < 12 {
        return Err(MuxError::Malformed("truncated hdlr".into()));
    }
    Ok([payload[8], payload[9], payload[10], payload[11]])
}

fn checked_table_len(header: usize, count: usize, entry_size: usize) -> BoxResult<usize> {
    count
        .checked_mul(entry_size)
        .and_then(|bytes| header.checked_add(bytes))
        .ok_or_else(|| MuxError::Malformed("sample table size overflow".into()))
}

fn parse_elst(payload: &[u8]) -> BoxResult<Vec<ElstEntry>> {
    if payload.len() < 8 {
        return Err(MuxError::Malformed("truncated elst".into()));
    }
    let version = payload[0];
    let count = read_u32(payload, 4)? as usize;
    let entry_size = match version {
        0 => 12usize,
        1 => 20usize,
        _ => return Err(MuxError::Unsupported(format!("elst version {version}"))),
    };
    if payload.len() < checked_table_len(8, count, entry_size)? {
        return Err(MuxError::Malformed("truncated elst entries".into()));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = 8 + i * entry_size;
        let (segment_duration, media_time, rate_int, rate_frac) = if version == 0 {
            (
                u64::from(read_u32(payload, base)?),
                i64::from(read_u32(payload, base + 4)? as i32),
                read_u16(payload, base + 8)? as i16,
                read_u16(payload, base + 10)? as i16,
            )
        } else {
            (
                read_u64(payload, base)?,
                read_i64(payload, base + 8)?,
                read_u16(payload, base + 16)? as i16,
                read_u16(payload, base + 18)? as i16,
            )
        };
        out.push(ElstEntry {
            segment_duration,
            media_time,
            rate_int,
            rate_frac,
        });
    }
    Ok(out)
}

fn parse_stts(payload: &[u8]) -> BoxResult<(u64, u64)> {
    if payload.len() < 8 {
        return Err(MuxError::Malformed("truncated stts".into()));
    }
    let count = read_u32(payload, 4)? as usize;
    if payload.len() < checked_table_len(8, count, 8)? {
        return Err(MuxError::Malformed("truncated stts entries".into()));
    }
    let mut samples = 0u64;
    let mut duration = 0u64;
    for i in 0..count {
        let base = 8 + i * 8;
        let sample_count = u64::from(read_u32(payload, base)?);
        let sample_delta = u64::from(read_u32(payload, base + 4)?);
        samples = samples
            .checked_add(sample_count)
            .ok_or_else(|| MuxError::Malformed("stts sample count overflow".into()))?;
        let delta_total = sample_count
            .checked_mul(sample_delta)
            .ok_or_else(|| MuxError::Malformed("stts duration overflow".into()))?;
        duration = duration
            .checked_add(delta_total)
            .ok_or_else(|| MuxError::Malformed("stts duration overflow".into()))?;
    }
    Ok((samples, duration))
}

enum SampleSizes {
    Uniform { size: u32, count: u64 },
    Table(Vec<u32>),
}

impl SampleSizes {
    fn count(&self) -> u64 {
        match self {
            Self::Uniform { count, .. } => *count,
            Self::Table(sizes) => sizes.len() as u64,
        }
    }

    fn get(&self, index: usize) -> BoxResult<u32> {
        match self {
            Self::Uniform { size, .. } => Ok(*size),
            Self::Table(sizes) => sizes
                .get(index)
                .copied()
                .ok_or_else(|| MuxError::Malformed("stsz sample index out of range".into())),
        }
    }
}

fn parse_stsz(payload: &[u8]) -> BoxResult<SampleSizes> {
    if payload.len() < 12 {
        return Err(MuxError::Malformed("truncated stsz".into()));
    }
    let uniform = read_u32(payload, 4)?;
    let count = u64::from(read_u32(payload, 8)?);
    if count as usize > MAX_SAMPLES {
        return Err(MuxError::Unsupported(format!(
            "sample count {count} exceeds supported limit {MAX_SAMPLES}"
        )));
    }
    if uniform != 0 {
        return Ok(SampleSizes::Uniform {
            size: uniform,
            count,
        });
    }
    let count_usize = count as usize;
    if payload.len() < 12 + count_usize * 4 {
        return Err(MuxError::Malformed("truncated stsz sample sizes".into()));
    }
    let mut sizes = Vec::with_capacity(count_usize);
    for i in 0..count_usize {
        sizes.push(read_u32(payload, 12 + i * 4)?);
    }
    Ok(SampleSizes::Table(sizes))
}

struct StscEntry {
    first_chunk: u64,
    samples_per_chunk: u64,
    sample_description_index: u32,
}

fn parse_stsc(payload: &[u8]) -> BoxResult<Vec<StscEntry>> {
    if payload.len() < 8 {
        return Err(MuxError::Malformed("truncated stsc".into()));
    }
    let count = read_u32(payload, 4)? as usize;
    if payload.len() < checked_table_len(8, count, 12)? {
        return Err(MuxError::Malformed("truncated stsc entries".into()));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = 8 + i * 12;
        out.push(StscEntry {
            first_chunk: u64::from(read_u32(payload, base)?),
            samples_per_chunk: u64::from(read_u32(payload, base + 4)?),
            sample_description_index: read_u32(payload, base + 8)?,
        });
    }
    Ok(out)
}

fn parse_chunk_offsets(stco: Option<&[u8]>, co64: Option<&[u8]>) -> BoxResult<Vec<u64>> {
    if let Some(payload) = stco {
        if payload.len() < 8 {
            return Err(MuxError::Malformed("truncated stco".into()));
        }
        let count = read_u32(payload, 4)? as usize;
        if payload.len() < checked_table_len(8, count, 4)? {
            return Err(MuxError::Malformed("truncated stco entries".into()));
        }
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            out.push(u64::from(read_u32(payload, 8 + i * 4)?));
        }
        return Ok(out);
    }
    if let Some(payload) = co64 {
        if payload.len() < 8 {
            return Err(MuxError::Malformed("truncated co64".into()));
        }
        let count = read_u32(payload, 4)? as usize;
        if payload.len() < checked_table_len(8, count, 8)? {
            return Err(MuxError::Malformed("truncated co64 entries".into()));
        }
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            out.push(read_u64(payload, 8 + i * 8)?);
        }
        return Ok(out);
    }
    Err(MuxError::Unsupported(
        "sample table has neither stco nor co64".into(),
    ))
}

fn validate_samples(
    sizes: &SampleSizes,
    stts_count: u64,
    stsc: &[StscEntry],
    chunk_offsets: &[u64],
    file_len: u64,
) -> BoxResult<Vec<SampleRef>> {
    let total = sizes.count();
    if total != stts_count {
        return Err(MuxError::Malformed(format!(
            "sample count mismatch: stsz={total}, stts={stts_count}"
        )));
    }
    if stsc.is_empty() {
        return Err(MuxError::Malformed("empty stsc".into()));
    }
    for (idx, entry) in stsc.iter().enumerate() {
        if entry.first_chunk == 0 || entry.samples_per_chunk == 0 {
            return Err(MuxError::Malformed(
                "stsc entries must have first_chunk>=1 and samples_per_chunk>=1".into(),
            ));
        }
        if idx > 0 && entry.first_chunk <= stsc[idx - 1].first_chunk {
            return Err(MuxError::Malformed(
                "stsc first_chunk values must be strictly increasing".into(),
            ));
        }
        if entry.sample_description_index != 1 {
            return Err(MuxError::Unsupported(format!(
                "stsc references sample description {} (only 1 is supported)",
                entry.sample_description_index
            )));
        }
    }
    let mut samples = Vec::with_capacity(total as usize);
    let mut sample_index = 0usize;
    let total_usize = total as usize;
    let mut stsc_idx = 0usize;
    for (chunk_idx, chunk_offset) in chunk_offsets.iter().enumerate() {
        let chunk_number = chunk_idx as u64 + 1;
        while stsc_idx + 1 < stsc.len() && stsc[stsc_idx + 1].first_chunk <= chunk_number {
            stsc_idx += 1;
        }
        let entry = &stsc[stsc_idx];
        if entry.first_chunk > chunk_number {
            return Err(MuxError::Malformed(
                "stsc does not cover first chunk".into(),
            ));
        }
        let mut offset = *chunk_offset;
        for _ in 0..entry.samples_per_chunk {
            if sample_index >= total_usize {
                return Err(MuxError::Malformed(
                    "stsc describes more samples than stsz".into(),
                ));
            }
            let size = sizes.get(sample_index)?;
            let end = offset
                .checked_add(u64::from(size))
                .ok_or_else(|| MuxError::Malformed("sample offset overflow".into()))?;
            if end > file_len {
                return Err(MuxError::Malformed(
                    "sample data extends beyond end of file".into(),
                ));
            }
            samples.push(SampleRef { offset, size });
            offset = end;
            sample_index += 1;
        }
    }
    if sample_index != total_usize {
        return Err(MuxError::Malformed(format!(
            "stsc covers {sample_index} samples but stsz has {total_usize}"
        )));
    }
    Ok(samples)
}

#[derive(Debug, Clone, Copy, Default)]
struct TrexDefaults {
    track_id: u32,
    default_sample_description_index: u32,
    default_sample_duration: u32,
    default_sample_size: u32,
    default_sample_flags: u32,
}

fn parse_mvex_trex(mvex_payload: &[u8]) -> BoxResult<Vec<TrexDefaults>> {
    let mut out = Vec::new();
    for (typ, payload) in iter_boxes(mvex_payload)? {
        if typ != BOX_TREX {
            continue;
        }
        if payload.len() < 24 {
            return Err(MuxError::Malformed("truncated trex box".into()));
        }
        out.push(TrexDefaults {
            track_id: read_u32(payload, 4)?,
            default_sample_description_index: read_u32(payload, 8)?,
            default_sample_duration: read_u32(payload, 12)?,
            default_sample_size: read_u32(payload, 16)?,
            default_sample_flags: read_u32(payload, 20)?,
        });
    }
    Ok(out)
}

fn synthesize_stts(durations: &[u32]) -> BoxResult<(Vec<u8>, u64)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    let mut total_duration = 0u64;
    for &d in durations {
        total_duration = total_duration
            .checked_add(u64::from(d))
            .ok_or_else(|| MuxError::Malformed("fMP4 duration overflow".into()))?;
        if let Some(last) = runs.last_mut() {
            if last.1 == d && last.0 < u32::MAX {
                last.0 += 1;
                continue;
            }
        }
        runs.push((1, d));
    }
    let mut payload = Vec::with_capacity(8 + runs.len() * 8);
    payload.extend_from_slice(&[0, 0, 0, 0]);
    push_fullbox_u32(&mut payload, runs.len() as u32);
    for (count, delta) in runs {
        push_fullbox_u32(&mut payload, count);
        push_fullbox_u32(&mut payload, delta);
    }
    Ok((payload, total_duration))
}

fn synthesize_stsz(sizes: &[u32]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(12 + sizes.len() * 4);
    payload.extend_from_slice(&[0, 0, 0, 0]);
    push_fullbox_u32(&mut payload, 0); // variable sample sizes
    push_fullbox_u32(&mut payload, sizes.len() as u32);
    for &s in sizes {
        push_fullbox_u32(&mut payload, s);
    }
    payload
}

fn synthesize_ctts(offsets: &[i64]) -> Option<Vec<u8>> {
    if offsets.is_empty() || offsets.iter().all(|&o| o == 0) {
        return None;
    }
    let has_negative = offsets.iter().any(|&o| o < 0);
    let mut runs: Vec<(u32, i64)> = Vec::new();
    for &o in offsets {
        if let Some(last) = runs.last_mut() {
            if last.1 == o && last.0 < u32::MAX {
                last.0 += 1;
                continue;
            }
        }
        runs.push((1, o));
    }
    let mut payload = Vec::with_capacity(8 + runs.len() * 8);
    payload.extend_from_slice(&[u8::from(has_negative), 0, 0, 0]);
    push_fullbox_u32(&mut payload, runs.len() as u32);
    for (count, off) in runs {
        push_fullbox_u32(&mut payload, count);
        if has_negative {
            payload.extend_from_slice(&(off as i32).to_be_bytes());
        } else {
            push_fullbox_u32(&mut payload, off as u32);
        }
    }
    Some(payload)
}

fn synthesize_stss(sync_samples: &[u32], total_samples: usize) -> Option<Vec<u8>> {
    if sync_samples.is_empty() || sync_samples.len() == total_samples {
        return None;
    }
    let mut payload = Vec::with_capacity(8 + sync_samples.len() * 4);
    payload.extend_from_slice(&[0, 0, 0, 0]);
    push_fullbox_u32(&mut payload, sync_samples.len() as u32);
    for &idx in sync_samples {
        push_fullbox_u32(&mut payload, idx);
    }
    Some(payload)
}

struct FragmentedSampleTables {
    samples: Vec<SampleRef>,
    media_duration: u64,
    stts: Vec<u8>,
    stsz: Vec<u8>,
    ctts: Option<Vec<u8>>,
    stss: Option<Vec<u8>>,
}

fn collect_fragmented_samples(
    track_id: u32,
    handler: [u8; 4],
    trex: Option<TrexDefaults>,
    moofs: &[(u64, Vec<u8>)],
    file_len: u64,
) -> BoxResult<FragmentedSampleTables> {
    let trex = trex.unwrap_or_default();
    let mut samples = Vec::new();
    let mut durations = Vec::new();
    let mut sizes = Vec::new();
    let mut comp_offsets = Vec::new();
    let mut any_ctts = false;
    let mut sync_samples = Vec::new();

    for (moof_offset, moof_payload) in moofs {
        for (typ, traf_payload) in iter_boxes(moof_payload)? {
            if typ != BOX_TRAF {
                continue;
            }
            let traf_children = iter_boxes(traf_payload)?;
            for encrypted in [&BOX_SENC, &BOX_SAIZ, &BOX_SAIO] {
                if find_box(&traf_children, encrypted).is_some() {
                    return Err(MuxError::Unsupported(format!(
                        "encrypted fMP4 fragment box {:?} is not supported",
                        encrypted
                    )));
                }
            }
            let tfhd = required_box(&traf_children, &BOX_TFHD, "traf")?;
            if tfhd.len() < 8 {
                return Err(MuxError::Malformed("truncated tfhd box".into()));
            }
            let tfhd_flags =
                (u32::from(tfhd[1]) << 16) | (u32::from(tfhd[2]) << 8) | u32::from(tfhd[3]);
            let traf_track_id = read_u32(tfhd, 4)?;
            if traf_track_id != track_id {
                continue;
            }
            let mut cur = 8usize;
            let base_data_offset = if tfhd_flags & 0x0000_0001 != 0 {
                let off = read_u64(tfhd, cur)?;
                cur += 8;
                Some(off)
            } else {
                None
            };
            let sample_desc_index = if tfhd_flags & 0x0000_0002 != 0 {
                let idx = read_u32(tfhd, cur)?;
                cur += 4;
                idx
            } else {
                trex.default_sample_description_index
            };
            if sample_desc_index != 0 && sample_desc_index != 1 {
                return Err(MuxError::Unsupported(format!(
                    "tfhd references sample description {sample_desc_index} (only 1 is supported)"
                )));
            }
            let default_duration = if tfhd_flags & 0x0000_0008 != 0 {
                let d = read_u32(tfhd, cur)?;
                cur += 4;
                d
            } else {
                trex.default_sample_duration
            };
            let default_size = if tfhd_flags & 0x0000_0010 != 0 {
                let s = read_u32(tfhd, cur)?;
                cur += 4;
                s
            } else {
                trex.default_sample_size
            };
            let default_flags = if tfhd_flags & 0x0000_0020 != 0 {
                let f = read_u32(tfhd, cur)?;
                cur += 4;
                f
            } else {
                trex.default_sample_flags
            };
            let _ = cur;

            let base_offset = base_data_offset.unwrap_or(*moof_offset);
            let mut running_offset = base_offset;

            for (child_typ, trun) in &traf_children {
                if *child_typ != BOX_TRUN {
                    continue;
                }
                if trun.len() < 8 {
                    return Err(MuxError::Malformed("truncated trun box".into()));
                }
                let trun_ver = trun[0];
                let trun_flags =
                    (u32::from(trun[1]) << 16) | (u32::from(trun[2]) << 8) | u32::from(trun[3]);
                let sample_count = read_u32(trun, 4)? as usize;
                if samples.len().saturating_add(sample_count) > MAX_SAMPLES {
                    return Err(MuxError::Unsupported(format!(
                        "fMP4 sample count exceeds supported limit {MAX_SAMPLES}"
                    )));
                }
                let mut tcur = 8usize;
                let mut sample_pos = if trun_flags & 0x0000_0001 != 0 {
                    let data_off = read_u32(trun, tcur)? as i32;
                    tcur += 4;
                    base_offset
                        .checked_add_signed(i64::from(data_off))
                        .ok_or_else(|| {
                            MuxError::Malformed("trun data_offset underflow/overflow".into())
                        })?
                } else {
                    running_offset
                };
                let first_sample_flags = if trun_flags & 0x0000_0004 != 0 {
                    let f = read_u32(trun, tcur)?;
                    tcur += 4;
                    Some(f)
                } else {
                    None
                };

                let has_dur = trun_flags & 0x0000_0100 != 0;
                let has_size = trun_flags & 0x0000_0200 != 0;
                let has_flags = trun_flags & 0x0000_0400 != 0;
                let has_ctts = trun_flags & 0x0000_0800 != 0;
                if has_ctts {
                    any_ctts = true;
                }

                for i in 0..sample_count {
                    let dur = if has_dur {
                        let d = read_u32(trun, tcur)?;
                        tcur += 4;
                        d
                    } else {
                        default_duration
                    };
                    let size = if has_size {
                        let s = read_u32(trun, tcur)?;
                        tcur += 4;
                        s
                    } else {
                        default_size
                    };
                    let sflags = if has_flags {
                        let f = read_u32(trun, tcur)?;
                        tcur += 4;
                        f
                    } else if i == 0 {
                        first_sample_flags.unwrap_or(default_flags)
                    } else {
                        default_flags
                    };
                    let ctts_off = if has_ctts {
                        let raw = read_u32(trun, tcur)?;
                        tcur += 4;
                        if trun_ver == 0 {
                            i64::from(raw)
                        } else {
                            i64::from(raw as i32)
                        }
                    } else {
                        0
                    };

                    let end = sample_pos
                        .checked_add(u64::from(size))
                        .ok_or_else(|| MuxError::Malformed("fMP4 sample offset overflow".into()))?;
                    if end > file_len {
                        return Err(MuxError::Malformed(
                            "fMP4 sample data extends beyond end of file".into(),
                        ));
                    }
                    samples.push(SampleRef {
                        offset: sample_pos,
                        size,
                    });
                    durations.push(dur);
                    sizes.push(size);
                    comp_offsets.push(ctts_off);
                    // ISO-BMFF §8.8.3.1: bit 16 = sample_is_non_sync_sample (0 => sync/keyframe).
                    if handler == HANDLER_VIDEO && (sflags & 0x0001_0000) == 0 {
                        sync_samples.push(samples.len() as u32);
                    }
                    sample_pos = end;
                }
                running_offset = sample_pos;
            }
        }
    }

    if samples.is_empty() {
        return Err(MuxError::Malformed(
            "fragmented MP4 contains no samples for target track".into(),
        ));
    }
    let (stts, media_duration) = synthesize_stts(&durations)?;
    let stsz = synthesize_stsz(&sizes);
    let ctts = if any_ctts {
        synthesize_ctts(&comp_offsets)
    } else {
        None
    };
    let stss = if handler == HANDLER_VIDEO {
        synthesize_stss(&sync_samples, samples.len())
    } else {
        None
    };
    Ok(FragmentedSampleTables {
        samples,
        media_duration,
        stts,
        stsz,
        ctts,
        stss,
    })
}

fn parse_track(
    trak_payload: &[u8],
    file_len: u64,
    wanted_handler: [u8; 4],
    trex_list: &[TrexDefaults],
    moofs: &[(u64, Vec<u8>)],
) -> BoxResult<Option<SourceTrack>> {
    let trak_children = iter_boxes(trak_payload)?;
    let mdia = match find_box(&trak_children, &BOX_MDIA) {
        Some(m) => m,
        None => return Ok(None),
    };
    let mdia_children = iter_boxes(mdia)?;
    let hdlr_payload = required_box(&mdia_children, &BOX_HDLR, "mdia")?;
    let handler = parse_hdlr_type(hdlr_payload)?;
    if handler != wanted_handler {
        return Ok(None);
    }

    let tkhd_payload = find_box(&trak_children, &BOX_TKHD);
    let (track_id, width_fixed, height_fixed, matrix) = match tkhd_payload {
        Some(p) => parse_tkhd_geometry(p)?,
        None => (1, 0, 0, IDENTITY_MATRIX),
    };

    let mdhd_payload = required_box(&mdia_children, &BOX_MDHD, "mdia")?;
    let (timescale, language) = parse_mdhd(mdhd_payload)?;

    let minf = required_box(&mdia_children, &BOX_MINF, "mdia")?;
    let minf_children = iter_boxes(minf)?;
    let stbl = required_box(&minf_children, &BOX_STBL, "minf")?;
    let stbl_children = iter_boxes(stbl)?;

    for encrypted in [&BOX_SENC, &BOX_SAIZ, &BOX_SAIO, &BOX_STZ2] {
        if find_box(&stbl_children, encrypted).is_some() {
            return Err(MuxError::Unsupported(format!(
                "unsupported sample table box {:?}",
                encrypted
            )));
        }
    }

    let stsd = required_box(&stbl_children, &BOX_STSD, "stbl")?.to_vec();
    if read_u32(&stsd, 4)? == 0 {
        return Err(MuxError::Unsupported(
            "stsd has no sample description entries".into(),
        ));
    }
    if stsd
        .windows(4)
        .any(|w| w == BOX_ENCV || w == BOX_ENCA || w == BOX_SINF)
    {
        return Err(MuxError::Unsupported(
            "encrypted sample description (encv/enca/sinf) is not supported".into(),
        ));
    }

    let elst = match find_box(&trak_children, &BOX_EDTS) {
        Some(edts_payload) => {
            let edts_children = iter_boxes(edts_payload)?;
            match find_box(&edts_children, &BOX_ELST) {
                Some(elst_payload) => parse_elst(elst_payload)?,
                None => Vec::new(),
            }
        }
        None => Vec::new(),
    };

    if !moofs.is_empty() {
        let trex = trex_list.iter().copied().find(|t| t.track_id == track_id);
        let frag = collect_fragmented_samples(track_id, handler, trex, moofs, file_len)?;
        return Ok(Some(SourceTrack {
            handler,
            timescale,
            language,
            media_duration: frag.media_duration,
            sample_count: frag.samples.len() as u64,
            samples: frag.samples,
            stsd,
            stts: frag.stts,
            ctts: frag.ctts,
            stss: frag.stss,
            stsz: frag.stsz,
            hdlr: hdlr_payload.to_vec(),
            width_fixed,
            height_fixed,
            matrix,
            elst,
        }));
    }

    let stts_payload = required_box(&stbl_children, &BOX_STTS, "stbl")?;
    let (stts_count, media_duration) = parse_stts(stts_payload)?;
    let stsz_payload = required_box(&stbl_children, &BOX_STSZ, "stbl")?;
    let sizes = parse_stsz(stsz_payload)?;
    let stsc_payload = required_box(&stbl_children, &BOX_STSC, "stbl")?;
    let stsc = parse_stsc(stsc_payload)?;
    let chunk_offsets = parse_chunk_offsets(
        find_box(&stbl_children, &BOX_STCO),
        find_box(&stbl_children, &BOX_CO64),
    )?;
    let samples = validate_samples(&sizes, stts_count, &stsc, &chunk_offsets, file_len)?;

    Ok(Some(SourceTrack {
        handler,
        timescale,
        language,
        media_duration,
        sample_count: stts_count,
        samples,
        stsd,
        stts: stts_payload.to_vec(),
        ctts: find_box(&stbl_children, &BOX_CTTS).map(|p| p.to_vec()),
        stss: find_box(&stbl_children, &BOX_STSS).map(|p| p.to_vec()),
        stsz: stsz_payload.to_vec(),
        hdlr: hdlr_payload.to_vec(),
        width_fixed,
        height_fixed,
        matrix,
        elst,
    }))
}

struct TopLevelBoxes {
    has_ftyp: bool,
    moov: Option<Vec<u8>>,
    moofs: Vec<(u64, Vec<u8>)>,
}

fn read_top_level_boxes(file: &mut File, file_len: u64) -> BoxResult<TopLevelBoxes> {
    let mut pos = 0u64;
    let mut has_ftyp = false;
    let mut moov = None;
    let mut moofs = Vec::new();
    let mut total_moof_bytes = 0u64;
    while pos < file_len {
        if pos + 8 > file_len {
            return Err(MuxError::Malformed("truncated top-level MP4 box".into()));
        }
        file.seek(SeekFrom::Start(pos))?;
        let mut hdr = [0u8; 8];
        file.read_exact(&mut hdr)?;
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let typ = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let (header_len, size) = if size32 == 1 {
            if pos + 16 > file_len {
                return Err(MuxError::Malformed("truncated top-level large box".into()));
            }
            let mut ext = [0u8; 8];
            file.read_exact(&mut ext)?;
            (16u64, u64::from_be_bytes(ext))
        } else if size32 == 0 {
            (8u64, file_len - pos)
        } else {
            (8u64, u64::from(size32))
        };
        if size < header_len || pos.checked_add(size).map_or(true, |e| e > file_len) {
            return Err(MuxError::Malformed(
                "top-level MP4 box exceeds file length".into(),
            ));
        }
        let payload_start = pos + header_len;
        let payload_len = size - header_len;
        if typ == BOX_FTYP {
            has_ftyp = true;
        } else if typ == BOX_MOOF {
            total_moof_bytes = total_moof_bytes.saturating_add(payload_len);
            if total_moof_bytes > MAX_MOOF_TOTAL_BYTES {
                return Err(MuxError::Unsupported(format!(
                    "total moof metadata ({total_moof_bytes} bytes) exceeds cap {MAX_MOOF_TOTAL_BYTES}"
                )));
            }
            file.seek(SeekFrom::Start(payload_start))?;
            let mut buf = vec![0u8; payload_len as usize];
            file.read_exact(&mut buf)?;
            moofs.push((pos, buf));
        } else if typ == BOX_MOOV {
            if payload_len > MAX_MOOV_BYTES {
                return Err(MuxError::Unsupported(format!(
                    "moov box of {payload_len} bytes exceeds cap {MAX_MOOV_BYTES}"
                )));
            }
            file.seek(SeekFrom::Start(payload_start))?;
            let mut buf = vec![0u8; payload_len as usize];
            file.read_exact(&mut buf)?;
            moov = Some(buf);
        }
        pos += size;
    }
    Ok(TopLevelBoxes {
        has_ftyp,
        moov,
        moofs,
    })
}

fn open_source(path: &Path, wanted_handler: [u8; 4]) -> BoxResult<SourceInput> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let top = read_top_level_boxes(&mut file, file_len)?;
    if !top.has_ftyp {
        return Err(MuxError::Unsupported("missing ftyp box".into()));
    }
    let moov = top
        .moov
        .ok_or_else(|| MuxError::Malformed("missing moov box".into()))?;
    let moov_children = iter_boxes(&moov)?;
    let trex_list = match find_box(&moov_children, &BOX_MVEX) {
        Some(mvex) => parse_mvex_trex(mvex)?,
        None => Vec::new(),
    };
    let mvhd = required_box(&moov_children, &BOX_MVHD, "moov")?;
    let movie_timescale = parse_mvhd_timescale(mvhd)?;

    for (typ, payload) in &moov_children {
        if *typ != BOX_TRAK {
            continue;
        }
        if let Some(track) = parse_track(payload, file_len, wanted_handler, &trex_list, &top.moofs)?
        {
            return Ok(SourceInput {
                movie_timescale,
                track,
            });
        }
    }
    Err(MuxError::Unsupported(format!(
        "no {:?} track found",
        wanted_handler
    )))
}

fn box_bytes(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&(payload.len() as u32 + 8).to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(payload);
    out
}

fn push_box(out: &mut Vec<u8>, typ: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32 + 8).to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(payload);
}

fn push_fullbox_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn scale_duration(value: u64, from: u32, to: u32) -> u64 {
    if from == 0 {
        return 0;
    }
    let scaled = (u128::from(value) * u128::from(to) + u128::from(from) / 2) / u128::from(from);
    scaled.min(u128::from(u64::MAX)) as u64
}

fn build_ftyp() -> Vec<u8> {
    let mut payload = Vec::with_capacity(20);
    payload.extend_from_slice(b"isom");
    payload.extend_from_slice(&0x0000_0200u32.to_be_bytes());
    for brand in [b"isom", b"iso2", b"avc1", b"mp41"] {
        payload.extend_from_slice(brand);
    }
    box_bytes(&BOX_FTYP, &payload)
}

fn build_edts(
    src: &SourceTrack,
    src_movie_timescale: u32,
    out_movie_timescale: u32,
) -> Option<Vec<u8>> {
    if src.elst.is_empty() {
        return None;
    }
    let scaled: Vec<ElstEntry> = src
        .elst
        .iter()
        .map(|entry| ElstEntry {
            segment_duration: if entry.segment_duration == 0 && entry.media_time >= 0 {
                scale_duration(src.media_duration, src.timescale, out_movie_timescale)
            } else {
                scale_duration(
                    entry.segment_duration,
                    src_movie_timescale,
                    out_movie_timescale,
                )
            },
            media_time: entry.media_time,
            rate_int: entry.rate_int,
            rate_frac: entry.rate_frac,
        })
        .collect();
    let need_v1 = scaled.iter().any(|e| {
        e.segment_duration > u64::from(u32::MAX)
            || e.media_time < i64::from(i32::MIN)
            || e.media_time > i64::from(i32::MAX)
    });
    let mut payload = Vec::new();
    if need_v1 {
        payload.extend_from_slice(&[1, 0, 0, 0]);
        push_fullbox_u32(&mut payload, scaled.len() as u32);
        for entry in &scaled {
            payload.extend_from_slice(&entry.segment_duration.to_be_bytes());
            payload.extend_from_slice(&entry.media_time.to_be_bytes());
            payload.extend_from_slice(&entry.rate_int.to_be_bytes());
            payload.extend_from_slice(&entry.rate_frac.to_be_bytes());
        }
    } else {
        payload.extend_from_slice(&[0, 0, 0, 0]);
        push_fullbox_u32(&mut payload, scaled.len() as u32);
        for entry in &scaled {
            payload.extend_from_slice(&(entry.segment_duration as u32).to_be_bytes());
            payload.extend_from_slice(&(entry.media_time as i32).to_be_bytes());
            payload.extend_from_slice(&entry.rate_int.to_be_bytes());
            payload.extend_from_slice(&entry.rate_frac.to_be_bytes());
        }
    }
    let elst = box_bytes(&BOX_ELST, &payload);
    Some(box_bytes(&BOX_EDTS, &elst))
}

fn build_stbl(track: &SourceTrack, chunk_offset: u64, use_co64: bool) -> BoxResult<Vec<u8>> {
    if track.sample_count > u64::from(u32::MAX) {
        return Err(MuxError::Unsupported(
            "sample count exceeds stsc 32-bit limit".into(),
        ));
    }
    let mut stbl_payload = Vec::new();
    push_box(&mut stbl_payload, &BOX_STSD, &track.stsd);
    push_box(&mut stbl_payload, &BOX_STTS, &track.stts);
    if let Some(ctts) = &track.ctts {
        push_box(&mut stbl_payload, &BOX_CTTS, ctts);
    }
    if let Some(stss) = &track.stss {
        push_box(&mut stbl_payload, &BOX_STSS, stss);
    }
    // Single chunk covering every sample in order.
    let mut stsc_payload = vec![0u8; 4];
    push_fullbox_u32(&mut stsc_payload, 1);
    push_fullbox_u32(&mut stsc_payload, 1); // first_chunk
    push_fullbox_u32(&mut stsc_payload, track.sample_count as u32); // samples_per_chunk
    push_fullbox_u32(&mut stsc_payload, 1); // sample_description_index
    push_box(&mut stbl_payload, &BOX_STSC, &stsc_payload);
    push_box(&mut stbl_payload, &BOX_STSZ, &track.stsz);

    let mut offset_payload = vec![0u8; 4];
    push_fullbox_u32(&mut offset_payload, 1);
    if use_co64 {
        offset_payload.extend_from_slice(&chunk_offset.to_be_bytes());
        push_box(&mut stbl_payload, &BOX_CO64, &offset_payload);
    } else {
        let off = u32::try_from(chunk_offset)
            .map_err(|_| MuxError::Malformed("chunk offset exceeds 32-bit stco limit".into()))?;
        offset_payload.extend_from_slice(&off.to_be_bytes());
        push_box(&mut stbl_payload, &BOX_STCO, &offset_payload);
    }
    Ok(box_bytes(&BOX_STBL, &stbl_payload))
}

fn build_minf(track: &SourceTrack, chunk_offset: u64, use_co64: bool) -> BoxResult<Vec<u8>> {
    let mut minf_payload = Vec::new();
    if track.handler == HANDLER_VIDEO {
        // vmhd: FullBox version 0, flags 1, graphicsmode 0, opcolor 0/0/0
        let mut vmhd = vec![0u8; 12];
        vmhd[3] = 1;
        push_box(&mut minf_payload, b"vmhd", &vmhd);
    } else {
        // smhd: FullBox version 0, flags 0, balance 0, reserved 0
        let smhd = [0u8; 8];
        push_box(&mut minf_payload, b"smhd", &smhd);
    }
    // dinf -> dref -> one self-contained url entry.
    let url_payload = [0u8, 0, 0, 1];
    let url_box = box_bytes(b"url ", &url_payload);
    let mut dref_payload = vec![0u8; 4];
    push_fullbox_u32(&mut dref_payload, 1);
    dref_payload.extend_from_slice(&url_box);
    let dref = box_bytes(b"dref", &dref_payload);
    let dinf = box_bytes(b"dinf", &dref);
    minf_payload.extend_from_slice(&dinf);

    let stbl = build_stbl(track, chunk_offset, use_co64)?;
    minf_payload.extend_from_slice(&stbl);
    Ok(box_bytes(&BOX_MINF, &minf_payload))
}

struct OutputTrack<'a> {
    src: &'a SourceTrack,
    src_movie_timescale: u32,
    movie_timescale: u32,
    track_id: u32,
    media_duration: u64,
    chunk_offset: u64,
    use_co64: bool,
}

fn build_trak(track: &OutputTrack<'_>) -> BoxResult<Vec<u8>> {
    let src = track.src;
    let movie_duration = scale_duration(track.media_duration, src.timescale, track.movie_timescale);
    let movie_duration_u32 = u32::try_from(movie_duration)
        .map_err(|_| MuxError::Unsupported("track duration exceeds 32-bit tkhd limit".into()))?;
    let mut trak_payload = Vec::new();

    // tkhd (version 0, flags enabled|in_movie|in_preview = 7)
    let mut tkhd = Vec::with_capacity(84);
    tkhd.extend_from_slice(&[0, 0, 0, 7]);
    push_fullbox_u32(&mut tkhd, 0); // creation_time
    push_fullbox_u32(&mut tkhd, 0); // modification_time
    push_fullbox_u32(&mut tkhd, track.track_id);
    push_fullbox_u32(&mut tkhd, 0); // reserved
    push_fullbox_u32(&mut tkhd, movie_duration_u32);
    tkhd.extend_from_slice(&[0u8; 8]); // reserved
    tkhd.extend_from_slice(&[0u8; 2]); // layer
    tkhd.extend_from_slice(&[0u8; 2]); // alternate_group
    if src.handler == HANDLER_AUDIO {
        tkhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
    } else {
        tkhd.extend_from_slice(&[0u8; 2]);
    }
    tkhd.extend_from_slice(&[0u8; 2]); // reserved
                                       // Preserve source tkhd matrix (e.g., mobile video rotation).
    for value in src.matrix {
        push_fullbox_u32(&mut tkhd, value);
    }
    if src.handler == HANDLER_VIDEO {
        push_fullbox_u32(&mut tkhd, src.width_fixed);
        push_fullbox_u32(&mut tkhd, src.height_fixed);
    } else {
        push_fullbox_u32(&mut tkhd, 0);
        push_fullbox_u32(&mut tkhd, 0);
    }
    push_box(&mut trak_payload, &BOX_TKHD, &tkhd);

    if let Some(edts) = build_edts(src, track.src_movie_timescale, track.movie_timescale) {
        trak_payload.extend_from_slice(&edts);
    }

    // mdia
    let mut mdia_payload = Vec::new();
    let media_duration_u32 = u32::try_from(track.media_duration).map_err(|_| {
        MuxError::Unsupported("track media duration exceeds 32-bit mdhd limit".into())
    })?;
    let mut mdhd = Vec::with_capacity(24);
    mdhd.extend_from_slice(&[0, 0, 0, 0]);
    push_fullbox_u32(&mut mdhd, 0);
    push_fullbox_u32(&mut mdhd, 0);
    push_fullbox_u32(&mut mdhd, src.timescale);
    push_fullbox_u32(&mut mdhd, media_duration_u32);
    let language = if src.language == 0 {
        0x55C4u16
    } else {
        src.language
    };
    mdhd.extend_from_slice(&language.to_be_bytes());
    mdhd.extend_from_slice(&[0u8; 2]);
    push_box(&mut mdia_payload, &BOX_MDHD, &mdhd);
    push_box(&mut mdia_payload, &BOX_HDLR, &src.hdlr);
    let minf = build_minf(src, track.chunk_offset, track.use_co64)?;
    mdia_payload.extend_from_slice(&minf);
    push_box(&mut trak_payload, &BOX_MDIA, &mdia_payload);

    Ok(box_bytes(&BOX_TRAK, &trak_payload))
}

fn build_mvhd(duration: u64) -> BoxResult<Vec<u8>> {
    let duration_u32 = u32::try_from(duration)
        .map_err(|_| MuxError::Unsupported("movie duration exceeds 32-bit mvhd limit".into()))?;
    let mut payload = Vec::with_capacity(100);
    payload.extend_from_slice(&[0, 0, 0, 0]);
    push_fullbox_u32(&mut payload, 0);
    push_fullbox_u32(&mut payload, 0);
    push_fullbox_u32(&mut payload, OUTPUT_MOVIE_TIMESCALE);
    push_fullbox_u32(&mut payload, duration_u32);
    push_fullbox_u32(&mut payload, 0x0001_0000); // rate 1.0
    payload.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
    payload.extend_from_slice(&[0u8; 2]); // reserved
    payload.extend_from_slice(&[0u8; 8]); // reserved
    for value in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        push_fullbox_u32(&mut payload, value);
    }
    payload.extend_from_slice(&[0u8; 24]); // pre_defined
    push_fullbox_u32(&mut payload, 3); // next_track_ID
    Ok(box_bytes(&BOX_MVHD, &payload))
}

fn build_moov(
    video: &OutputTrack<'_>,
    audio: &OutputTrack<'_>,
    video_offset: u64,
    audio_offset: u64,
    use_co64: bool,
) -> BoxResult<Vec<u8>> {
    let video_trak = build_trak(&OutputTrack {
        src: video.src,
        src_movie_timescale: video.src_movie_timescale,
        movie_timescale: video.movie_timescale,
        track_id: video.track_id,
        media_duration: video.media_duration,
        chunk_offset: video_offset,
        use_co64,
    })?;
    let audio_trak = build_trak(&OutputTrack {
        src: audio.src,
        src_movie_timescale: audio.src_movie_timescale,
        movie_timescale: audio.movie_timescale,
        track_id: audio.track_id,
        media_duration: audio.media_duration,
        chunk_offset: audio_offset,
        use_co64,
    })?;
    let video_duration = scale_duration(
        video.media_duration,
        video.src.timescale,
        video.movie_timescale,
    );
    let audio_duration = scale_duration(
        audio.media_duration,
        audio.src.timescale,
        audio.movie_timescale,
    );
    let duration = video_duration.max(audio_duration);
    let mvhd = build_mvhd(duration)?;

    let mut moov_payload = Vec::with_capacity(mvhd.len() + video_trak.len() + audio_trak.len());
    moov_payload.extend_from_slice(&mvhd);
    moov_payload.extend_from_slice(&video_trak);
    moov_payload.extend_from_slice(&audio_trak);
    Ok(box_bytes(&BOX_MOOV, &moov_payload))
}

fn samples_total_bytes(samples: &[SampleRef]) -> BoxResult<u64> {
    let mut total = 0u64;
    for s in samples {
        total = total
            .checked_add(u64::from(s.size))
            .ok_or_else(|| MuxError::Malformed("sample byte total overflow".into()))?;
    }
    Ok(total)
}

fn contiguous_ranges(samples: &[SampleRef]) -> Vec<(u64, u64)> {
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    for sample in samples {
        if sample.size == 0 {
            continue;
        }
        if let Some(last) = ranges.last_mut() {
            if let Some(end) = last.0.checked_add(last.1) {
                if end == sample.offset {
                    last.1 += u64::from(sample.size);
                    continue;
                }
            }
        }
        ranges.push((sample.offset, u64::from(sample.size)));
    }
    ranges
}

fn copy_samples(path: &Path, samples: &[SampleRef], out: &mut BufWriter<File>) -> BoxResult<()> {
    let mut src = File::open(path)?;
    let mut buf = vec![0u8; 256 * 1024];
    for (offset, len) in contiguous_ranges(samples) {
        src.seek(SeekFrom::Start(offset))?;
        let mut remaining = len;
        while remaining > 0 {
            let take = remaining.min(buf.len() as u64) as usize;
            src.read_exact(&mut buf[..take])?;
            out.write_all(&buf[..take])?;
            remaining -= take as u64;
        }
    }
    Ok(())
}

/// Merges a video track from `video_path` and an audio track from `audio_path`
/// (MP4/M4A, non-fragmented) into a single MP4 written to `output_path`.
pub fn merge_mp4(video_path: &Path, audio_path: &Path, output_path: &Path) -> Result<(), MuxError> {
    let video = open_source(video_path, HANDLER_VIDEO)?;
    let audio = open_source(audio_path, HANDLER_AUDIO)?;

    let video_bytes = samples_total_bytes(&video.track.samples)?;
    let audio_bytes = samples_total_bytes(&audio.track.samples)?;
    let payload_total = video_bytes
        .checked_add(audio_bytes)
        .ok_or_else(|| MuxError::Malformed("media payload size overflow".into()))?;
    let mdat_header_len: u64 = if payload_total
        .checked_add(8)
        .is_some_and(|v| v <= u64::from(u32::MAX))
    {
        8
    } else {
        16
    };

    let ftyp = build_ftyp();
    let video_ot = |chunk_offset, use_co64| OutputTrack {
        src: &video.track,
        src_movie_timescale: video.movie_timescale,
        movie_timescale: OUTPUT_MOVIE_TIMESCALE,
        track_id: 1,
        media_duration: video.track.media_duration,
        chunk_offset,
        use_co64,
    };
    let audio_ot = |chunk_offset, use_co64| OutputTrack {
        src: &audio.track,
        src_movie_timescale: audio.movie_timescale,
        movie_timescale: OUTPUT_MOVIE_TIMESCALE,
        track_id: 2,
        media_duration: audio.track.media_duration,
        chunk_offset,
        use_co64,
    };

    let mut use_co64 = payload_total > u64::from(u32::MAX);
    let mut final_moov = None;
    let mut final_offsets = (0u64, 0u64);
    for _ in 0..3 {
        let skeleton = build_moov(
            &video_ot(0, use_co64),
            &audio_ot(0, use_co64),
            0,
            0,
            use_co64,
        )?;
        let data_start = (ftyp.len() as u64)
            .checked_add(skeleton.len() as u64)
            .and_then(|v| v.checked_add(mdat_header_len))
            .ok_or_else(|| MuxError::Malformed("output offset overflow".into()))?;
        let video_offset = data_start;
        let audio_offset = data_start
            .checked_add(video_bytes)
            .ok_or_else(|| MuxError::Malformed("output offset overflow".into()))?;
        let fits_stco = video_offset <= u64::from(u32::MAX) && audio_offset <= u64::from(u32::MAX);
        let needed_co64 = !fits_stco;
        if needed_co64 != use_co64 {
            use_co64 = needed_co64;
            continue;
        }
        let moov = build_moov(
            &video_ot(video_offset, use_co64),
            &audio_ot(audio_offset, use_co64),
            video_offset,
            audio_offset,
            use_co64,
        )?;
        if moov.len() != skeleton.len() {
            continue;
        }
        final_moov = Some(moov);
        final_offsets = (video_offset, audio_offset);
        break;
    }
    let moov =
        final_moov.ok_or_else(|| MuxError::Malformed("failed to converge MP4 layout".into()))?;
    let (video_offset, audio_offset) = final_offsets;
    debug_assert!(video_offset + video_bytes == audio_offset);

    let write_res = (|| -> Result<(), MuxError> {
        let file = File::create(output_path)?;
        let mut out = BufWriter::new(file);
        out.write_all(&ftyp)?;
        out.write_all(&moov)?;
        if mdat_header_len == 8 {
            let size = u32::try_from(
                payload_total
                    .checked_add(8)
                    .ok_or_else(|| MuxError::Malformed("mdat size overflow".into()))?,
            )
            .map_err(|_| MuxError::Malformed("mdat size exceeds 32 bits".into()))?;
            out.write_all(&size.to_be_bytes())?;
            out.write_all(b"mdat")?;
        } else {
            let total = payload_total
                .checked_add(16)
                .ok_or_else(|| MuxError::Malformed("mdat size overflow".into()))?;
            out.write_all(&1u32.to_be_bytes())?;
            out.write_all(b"mdat")?;
            out.write_all(&total.to_be_bytes())?;
        }
        copy_samples(video_path, &video.track.samples, &mut out)?;
        copy_samples(audio_path, &audio.track.samples, &mut out)?;
        out.flush()?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(output_path);
    }
    write_res
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_path(tag: &str, ext: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "mh-mux-mp4-{tag}-{}-{}.{ext}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ))
    }

    /// Builds a minimal single-track upload MP4 with one chunk.
    fn write_source_mp4(
        path: &Path,
        handler: [u8; 4],
        timescale: u32,
        deltas: &[u32],
        samples: &[&[u8]],
        width: u16,
        height: u16,
    ) -> BoxResult<()> {
        let ftyp = build_ftyp();
        // stts
        let mut stts_payload = vec![0u8; 4];
        stts_payload.extend_from_slice(&1u32.to_be_bytes());
        stts_payload.extend_from_slice(&(samples.len() as u32).to_be_bytes());
        stts_payload.extend_from_slice(&deltas[0].to_be_bytes());
        let stts = box_bytes(&BOX_STTS, &stts_payload);

        // stsz
        let mut stsz_payload = vec![0u8; 4];
        stsz_payload.extend_from_slice(&0u32.to_be_bytes());
        stsz_payload.extend_from_slice(&(samples.len() as u32).to_be_bytes());
        for sample in samples {
            stsz_payload.extend_from_slice(&(sample.len() as u32).to_be_bytes());
        }
        let stsz = box_bytes(&BOX_STSZ, &stsz_payload);

        // stsc: one entry mapping chunk 1 -> N samples
        let mut stsc_payload = vec![0u8; 4];
        stsc_payload.extend_from_slice(&1u32.to_be_bytes());
        stsc_payload.extend_from_slice(&1u32.to_be_bytes());
        stsc_payload.extend_from_slice(&(samples.len() as u32).to_be_bytes());
        stsc_payload.extend_from_slice(&1u32.to_be_bytes());
        let stsc = box_bytes(&BOX_STSC, &stsc_payload);

        // sample entry (opaque; copied as-is by the merger)
        let sample_entry = if handler == HANDLER_VIDEO {
            let mut entry = vec![0u8; 78];
            entry[0..4].copy_from_slice(&1u32.to_be_bytes());
            entry[4..8].copy_from_slice(b"avc1");
            let mut p = Vec::new();
            push_fullbox_u32(&mut p, 1);
            p.extend_from_slice(&entry);
            box_bytes(&BOX_STSD, &p)
        } else {
            let mut entry = vec![0u8; 28];
            entry[0..4].copy_from_slice(&1u32.to_be_bytes());
            entry[4..8].copy_from_slice(b"mp4a");
            let mut p = Vec::new();
            push_fullbox_u32(&mut p, 1);
            p.extend_from_slice(&entry);
            box_bytes(&BOX_STSD, &p)
        };

        // Placeholder stco; patched after we know moov size.
        let make_stbl = |offset: u32| {
            let mut stbl_payload = Vec::new();
            stbl_payload.extend_from_slice(&sample_entry);
            stbl_payload.extend_from_slice(&stts);
            stbl_payload.extend_from_slice(&stsc);
            stbl_payload.extend_from_slice(&stsz);
            let mut stco_payload = vec![0u8; 4];
            stco_payload.extend_from_slice(&1u32.to_be_bytes());
            stco_payload.extend_from_slice(&offset.to_be_bytes());
            stbl_payload.extend_from_slice(&box_bytes(&BOX_STCO, &stco_payload));
            box_bytes(&BOX_STBL, &stbl_payload)
        };

        let build_moov_with_offset = |chunk_offset: u32| -> Vec<u8> {
            let mut tkhd = vec![0u8; 84];
            // flags = 7
            tkhd[3] = 7;
            tkhd[12..16].copy_from_slice(&1u32.to_be_bytes()); // track_id
            let movie_duration =
                scale_duration(u64::from(timescale), timescale, OUTPUT_MOVIE_TIMESCALE) as u32;
            tkhd[20..24].copy_from_slice(&movie_duration.to_be_bytes());
            let width_fixed = u32::from(width) << 16;
            let height_fixed = u32::from(height) << 16;
            tkhd[76..80].copy_from_slice(&width_fixed.to_be_bytes());
            tkhd[80..84].copy_from_slice(&height_fixed.to_be_bytes());

            let mut mdhd = vec![0u8; 24];
            mdhd[12..16].copy_from_slice(&timescale.to_be_bytes());
            mdhd[16..20].copy_from_slice(&timescale.to_be_bytes());
            mdhd[20..22].copy_from_slice(&0x55C4u16.to_be_bytes());

            let mut hdlr = vec![0u8; 24];
            hdlr[8..12].copy_from_slice(&handler);
            hdlr[16..22].copy_from_slice(b"test\0\0");

            let mut minf_payload = Vec::new();
            if handler == HANDLER_VIDEO {
                minf_payload
                    .extend_from_slice(&box_bytes(b"vmhd", &[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]));
            } else {
                minf_payload.extend_from_slice(&box_bytes(b"smhd", &[0u8; 8]));
            }
            let url = box_bytes(b"url ", &[0, 0, 0, 1]);
            let mut dref_payload = vec![0u8; 4];
            push_fullbox_u32(&mut dref_payload, 1);
            dref_payload.extend_from_slice(&url);
            let dinf = box_bytes(b"dinf", &box_bytes(b"dref", &dref_payload));
            minf_payload.extend_from_slice(&dinf);
            minf_payload.extend_from_slice(&make_stbl(chunk_offset));

            let mut mdia_payload = Vec::new();
            mdia_payload.extend_from_slice(&box_bytes(&BOX_MDHD, &mdhd));
            mdia_payload.extend_from_slice(&box_bytes(&BOX_HDLR, &hdlr));
            mdia_payload.extend_from_slice(&box_bytes(&BOX_MINF, &minf_payload));

            let mut trak_payload = Vec::new();
            trak_payload.extend_from_slice(&box_bytes(&BOX_TKHD, &tkhd));
            trak_payload.extend_from_slice(&box_bytes(&BOX_MDIA, &mdia_payload));

            let mvhd = build_mvhd(scale_duration(
                u64::from(timescale),
                timescale,
                OUTPUT_MOVIE_TIMESCALE,
            ))
            .unwrap();
            let mut moov_payload = Vec::new();
            moov_payload.extend_from_slice(&mvhd);
            moov_payload.extend_from_slice(&box_bytes(&BOX_TRAK, &trak_payload));
            box_bytes(&BOX_MOOV, &moov_payload)
        };

        let skeleton = build_moov_with_offset(0);
        let data_start = (ftyp.len() + skeleton.len() + 8) as u32;
        let moov = build_moov_with_offset(data_start);
        assert_eq!(moov.len(), skeleton.len());

        let mut bytes = Vec::new();
        bytes.extend_from_slice(&ftyp);
        bytes.extend_from_slice(&moov);
        let payload_total: usize = samples.iter().map(|s| s.len()).sum();
        bytes.extend_from_slice(&((payload_total + 8) as u32).to_be_bytes());
        bytes.extend_from_slice(b"mdat");
        for sample in samples {
            bytes.extend_from_slice(sample);
        }
        std::fs::write(path, bytes)?;
        Ok(())
    }

    fn read_source(path: &Path, handler: [u8; 4]) -> SourceInput {
        open_source(path, handler).unwrap()
    }

    fn sample_bytes(path: &Path, samples: &[SampleRef]) -> Vec<u8> {
        let mut file = File::open(path).unwrap();
        let mut out = Vec::new();
        for s in samples {
            let mut buf = vec![0u8; s.size as usize];
            file.seek(SeekFrom::Start(s.offset)).unwrap();
            file.read_exact(&mut buf).unwrap();
            out.extend_from_slice(&buf);
        }
        out
    }

    #[test]
    fn merges_mp4_video_and_m4a_audio_into_valid_mp4() -> Result<(), MuxError> {
        let video = temp_path("video", "mp4");
        let audio = temp_path("audio", "m4a");
        let out = temp_path("out", "mp4");
        write_source_mp4(
            &video,
            HANDLER_VIDEO,
            90_000,
            &[3_000],
            &[b"V0-", b"V1!"],
            192,
            144,
        )?;
        write_source_mp4(
            &audio,
            HANDLER_AUDIO,
            48_000,
            &[1_024],
            &[b"A0", b"A1", b"A22"],
            0,
            0,
        )?;

        merge_mp4(&video, &audio, &out)?;

        let out_video = read_source(&out, HANDLER_VIDEO);
        let out_audio = read_source(&out, HANDLER_AUDIO);
        assert_eq!(sample_bytes(&out, &out_video.track.samples), b"V0-V1!");
        assert_eq!(sample_bytes(&out, &out_audio.track.samples), b"A0A1A22");
        assert_eq!(out_video.track.sample_count, 2);
        assert_eq!(out_audio.track.sample_count, 3);
        assert_eq!(out_video.track.width_fixed >> 16, 192);
        assert_eq!(out_video.track.height_fixed >> 16, 144);
        assert_eq!(out_video.track.timescale, 90_000);
        assert_eq!(out_audio.track.timescale, 48_000);
        assert_eq!(out_video.track.media_duration, 6_000);
        assert_eq!(out_audio.track.media_duration, 3_072);
        // stsd sample entries were copied unchanged.
        assert!(out_video.track.stsd.windows(4).any(|w| w == b"avc1"));
        assert!(out_audio.track.stsd.windows(4).any(|w| w == b"mp4a"));
        // moov precedes mdat (faststart layout).
        let bytes = std::fs::read(&out)?;
        let ftyp_len = build_ftyp().len();
        assert_eq!(&bytes[ftyp_len + 4..ftyp_len + 8], b"moov");

        let _ = std::fs::remove_file(&video);
        let _ = std::fs::remove_file(&audio);
        let _ = std::fs::remove_file(&out);
        Ok(())
    }

    #[test]
    fn rejects_non_mp4_and_missing_moov_inputs() {
        let bad = temp_path("bad", "mp4");
        std::fs::write(&bad, b"not an mp4 file").unwrap();
        let out = temp_path("reject-out", "mp4");
        assert!(matches!(
            merge_mp4(&bad, &bad, &out),
            Err(MuxError::Unsupported(_) | MuxError::Malformed(_))
        ));
        // ftyp + moof without moov is malformed.
        let orphan_moof = temp_path("orphan-moof", "mp4");
        let mut bytes = build_ftyp();
        bytes.extend_from_slice(&box_bytes(&BOX_MOOF, &[0u8; 8]));
        std::fs::write(&orphan_moof, bytes).unwrap();
        assert!(matches!(
            merge_mp4(&orphan_moof, &orphan_moof, &out),
            Err(MuxError::Unsupported(_) | MuxError::Malformed(_))
        ));
        let _ = std::fs::remove_file(&bad);
        let _ = std::fs::remove_file(&orphan_moof);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn merges_real_ffmpeg_fragmented_mp4_dash_streams() -> Result<(), Box<dyn std::error::Error>> {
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
        let video = temp_path("fmp4-v", "mp4");
        let audio = temp_path("fmp4-a", "m4a");
        let out = temp_path("fmp4-out", "mp4");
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
            "testsrc=size=160x120:rate=15:duration=2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "frag_keyframe+empty_moov+default_base_moof",
            video.to_str().unwrap(),
        ])?;
        run(&[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
            "-movflags",
            "frag_keyframe+empty_moov+default_base_moof",
            audio.to_str().unwrap(),
        ])?;

        merge_mp4(&video, &audio, &out)?;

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
        assert!(stdout.contains("codec_name=h264"), "ffprobe: {stdout}");
        assert!(stdout.contains("codec_name=aac"), "ffprobe: {stdout}");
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
            "expected ~2.0s duration, got {dur} ({stdout})"
        );

        // Full decode + seek check with ffmpeg.
        let decode = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-ss", "1.0", "-i"])
            .arg(&out)
            .args(["-f", "null", "-"])
            .output()?;
        assert!(
            decode.status.success(),
            "ffmpeg decode/seek failed: {}",
            String::from_utf8_lossy(&decode.stderr)
        );

        let _ = std::fs::remove_file(&video);
        let _ = std::fs::remove_file(&audio);
        let _ = std::fs::remove_file(&out);
        Ok(())
    }

    #[test]
    fn merges_real_ffmpeg_generated_mp4_when_available() -> Result<(), Box<dyn std::error::Error>> {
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
        let video = temp_path("real-v", "mp4");
        let audio = temp_path("real-a", "m4a");
        let out = temp_path("real-out", "mp4");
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
            "testsrc=size=160x120:rate=10:duration=1",
            "-c:v",
            "mpeg4",
            "-pix_fmt",
            "yuv420p",
            video.to_str().unwrap(),
        ])?;
        run(&[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
            audio.to_str().unwrap(),
        ])?;
        merge_mp4(&video, &audio, &out)?;
        let probe = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,codec_name",
                "-of",
                "csv=p=0",
            ])
            .arg(&out)
            .output()?;
        assert!(
            probe.status.success(),
            "ffprobe failed: {}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let stdout = String::from_utf8_lossy(&probe.stdout);
        assert!(stdout.contains("mpeg4,video"), "ffprobe: {stdout}");
        assert!(stdout.contains("aac,audio"), "ffprobe: {stdout}");

        let _ = std::fs::remove_file(&video);
        let _ = std::fs::remove_file(&audio);
        let _ = std::fs::remove_file(&out);
        Ok(())
    }

    #[test]
    fn parses_valid_36_byte_mdhd_v1() {
        let mut payload = vec![0u8; 36];
        payload[0] = 1; // version 1
        payload[20..24].copy_from_slice(&48_000u32.to_be_bytes()); // timescale
        payload[32..34].copy_from_slice(&0x55C4u16.to_be_bytes()); // language 'und'
        let (ts, lang) = parse_mdhd(&payload).unwrap();
        assert_eq!(ts, 48_000);
        assert_eq!(lang, 0x55C4);
    }

    #[test]
    fn checked_table_len_rejects_32bit_overflow() {
        assert!(checked_table_len(8, usize::MAX / 4, 8).is_err());
    }
}
