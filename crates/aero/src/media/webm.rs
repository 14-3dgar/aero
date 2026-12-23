//! A WebM (Matroska) demuxer for Media Source Extensions: initialization
//! segments (EBML header, Segment Info and Tracks) and media segments
//! (Clusters of SimpleBlocks and BlockGroups). Segments and Clusters may be
//! of unknown size and appended bytes may split elements anywhere: master
//! elements are entered as soon as their header is complete, other elements
//! are parsed once complete.
//! References: https://www.matroska.org/technical/elements.html,
//! https://www.w3.org/TR/mse-byte-stream-format-webm/.
use super::demux::{
    CodecConfig, Event, Frame, Nanos, Reader, Track, TrackKind, opus_head_info,
    opus_packet_duration,
};
use std::{collections::HashMap, sync::Arc};

/// Maximum buffered bytes awaiting element completion (64 MiB).
const MAX_BUFFER_BYTES: usize = 64 << 20;
/// Maximum nested master element stack depth.
const MAX_STACK_DEPTH: usize = 64;

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_A966;
const TIMECODE_SCALE: u32 = 0x2A_D7B1;
const DURATION: u32 = 0x4489;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const CLUSTER: u32 = 0x1F43_B675;
const TIMECODE: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const BLOCK_DURATION: u32 = 0x9B;
const REFERENCE_BLOCK: u32 = 0xFB;
/// Elements that may only appear at the Segment's level: one of them ends
/// an unknown-size Cluster.
const SEGMENT_CHILDREN: [u32; 8] = [
    0x114D_9B74,
    INFO,
    TRACKS,
    CLUSTER,
    0x1C53_BB6B,
    0x1941_A469,
    0x1043_A770,
    0x1254_C367,
];

struct TrackState {
    kind: TrackKind,
    codec: &'static str,
    default_duration: Option<Nanos>,
    /// The last frame, held until the next one gives its duration.
    held: Option<Frame>,
    /// The longest duration seen, for a frame nothing follows.
    last_duration: Nanos,
}

/// An open master element: its ID and where it ends (None: unknown size).
struct Open {
    id: u32,
    end: Option<u64>,
}

pub struct WebmDemuxer {
    buffer: Vec<u8>,
    /// Stream offset of `buffer[0]`.
    offset: u64,
    stack: Vec<Open>,
    timecode_scale: u64,
    cluster_time: i64,
    duration: Option<f64>,
    tracks: HashMap<u64, TrackState>,
}

impl Default for WebmDemuxer {
    fn default() -> Self {
        Self {
            buffer: Vec::new(),
            offset: 0,
            stack: Vec::new(),
            timecode_scale: 1_000_000,
            cluster_time: 0,
            duration: None,
            tracks: HashMap::new(),
        }
    }
}

/// An EBML variable-length integer: (value with the marker removed, length,
/// all value bits set).
fn vint(data: &[u8]) -> Option<(u64, usize, bool)> {
    let first = *data.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || data.len() < len {
        return None;
    }
    let mut value = u64::from(first) & (0xff >> len);
    for &b in &data[1..len] {
        value = (value << 8) | u64::from(b);
    }
    let all_ones = value == (1u64 << (7 * len)) - 1;
    Some((value, len, all_ones))
}

/// An element ID (the marker bits kept, as specifications write them).
fn element_id(data: &[u8]) -> Option<(u32, usize)> {
    let first = *data.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 4 || data.len() < len {
        return None;
    }
    let mut id = 0u32;
    for &b in &data[..len] {
        id = (id << 8) | u32::from(b);
    }
    Some((id, len))
}

/// An element header: (ID, header length, body size; None = unknown).
fn element_header(data: &[u8]) -> Option<(u32, usize, Option<u64>)> {
    let (id, id_len) = element_id(data)?;
    let (size, size_len, unknown) = vint(data.get(id_len..)?)?;
    let head = id_len.checked_add(size_len)?;
    Some((id, head, (!unknown).then_some(size)))
}

fn uint(body: &[u8]) -> u64 {
    body.iter().take(8).fold(0, |v, &b| (v << 8) | u64::from(b))
}

fn float(body: &[u8]) -> Option<f64> {
    match body.len() {
        4 => Some(f64::from(f32::from_be_bytes(body.try_into().ok()?))),
        8 => Some(f64::from_be_bytes(body.try_into().ok()?)),
        _ => None,
    }
}

/// The complete child elements of a master element's body.
fn elements(data: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        let (id, head, size) = element_header(data.get(pos..)?)?;
        let size = usize::try_from(size?).ok()?;
        let body_start = pos.checked_add(head)?;
        let end = body_start.checked_add(size)?;
        let body = data.get(body_start..end)?;
        pos = end;
        Some((id, body))
    })
}

impl WebmDemuxer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets a partial element (SourceBuffer.abort(), resetParserState):
    /// parsing resumes at the next element header at the Segment's level.
    pub fn reset(&mut self) {
        self.offset = self.offset.saturating_add(self.buffer.len() as u64);
        self.buffer.clear();
        self.stack.retain(|open| open.id == SEGMENT);
        for open in &mut self.stack {
            open.end = None;
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Event>, String> {
        if self
            .buffer
            .len()
            .checked_add(bytes.len())
            .is_none_or(|len| len > MAX_BUFFER_BYTES)
        {
            self.buffer.clear();
            return Err("WebM buffer limit exceeded".into());
        }
        let mut buffer = std::mem::take(&mut self.buffer);
        buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut pos = 0usize;
        loop {
            let here = self.offset.saturating_add(pos as u64);
            // Leave masters whose end was reached.
            while let Some(open) = self.stack.last()
                && open.end.is_some_and(|end| here >= end)
            {
                let id = open.id;
                self.stack.pop();
                if id == CLUSTER {
                    self.flush(&mut events);
                }
            }
            let Some(data) = buffer.get(pos..) else {
                break;
            };
            let Some((id, head, size)) = element_header(data) else {
                break;
            };
            // A new stream (initialization segment) or a Segment-level
            // element ends an unknown-size Cluster.
            if id == EBML {
                self.flush(&mut events);
                self.stack.clear();
            } else if SEGMENT_CHILDREN.contains(&id)
                && self.stack.last().is_some_and(|open| open.id == CLUSTER)
            {
                self.flush(&mut events);
                self.stack.pop();
            }
            match id {
                SEGMENT | CLUSTER => {
                    if id == CLUSTER {
                        self.flush(&mut events);
                    }
                    if self.stack.len() >= MAX_STACK_DEPTH {
                        return Err("WebM nesting depth exceeded".into());
                    }
                    self.stack.push(Open {
                        id,
                        end: size.and_then(|size| here.checked_add(head as u64)?.checked_add(size)),
                    });
                    pos = pos.checked_add(head).ok_or("WebM offset overflow")?;
                    continue;
                }
                _ => {}
            }
            let Some(size) = size.and_then(|size| usize::try_from(size).ok()) else {
                return Err(format!("unknown-size element {id:#x}"));
            };
            let total = head.checked_add(size).ok_or("WebM element size overflow")?;
            if data.len() < total {
                break;
            }
            let body = data.get(head..total).ok_or("WebM element out of bounds")?;
            match id {
                INFO => self.parse_info(body),
                TRACKS => {
                    let tracks = self.parse_tracks(body);
                    events.push(Event::Init {
                        tracks,
                        duration: self.duration,
                    });
                }
                TIMECODE => self.cluster_time = i64::try_from(uint(body)).unwrap_or(i64::MAX),
                SIMPLE_BLOCK => self.parse_block(body, None, None, &mut events)?,
                BLOCK_GROUP => {
                    let mut block = None;
                    let mut duration = None;
                    let mut key = true;
                    for (id, body) in elements(body) {
                        match id {
                            BLOCK => block = Some(body),
                            BLOCK_DURATION => duration = Some(uint(body)),
                            REFERENCE_BLOCK => key = false,
                            _ => {}
                        }
                    }
                    if let Some(block) = block {
                        self.parse_block(block, duration, Some(key), &mut events)?;
                    }
                }
                _ => {}
            }
            pos = pos.checked_add(total).ok_or("WebM offset overflow")?;
        }
        self.offset = self.offset.saturating_add(pos as u64);
        buffer.drain(..pos.min(buffer.len()));
        self.buffer = buffer;
        // Frames held for their duration are released at the end of each
        // append when nothing else is buffered (a segment ended).
        if self.buffer.is_empty() {
            self.flush(&mut events);
        }
        Ok(events)
    }

    /// Releases held frames with their estimated duration.
    fn flush(&mut self, events: &mut Vec<Event>) {
        let mut held: Vec<Frame> = self
            .tracks
            .values_mut()
            .filter_map(|track| {
                let mut frame = track.held.take()?;
                if frame.duration <= 0 {
                    frame.duration = track.default_duration.unwrap_or(track.last_duration);
                }
                Some(frame)
            })
            .collect();
        held.sort_by_key(|frame| frame.dts);
        events.extend(held.into_iter().map(Event::Frame));
    }

    fn scale(&self, ticks: i64) -> Nanos {
        ticks.saturating_mul(self.timecode_scale as i64)
    }

    fn parse_info(&mut self, body: &[u8]) {
        let mut duration = None;
        for (id, body) in elements(body) {
            match id {
                TIMECODE_SCALE => self.timecode_scale = uint(body).max(1),
                DURATION => duration = float(body),
                _ => {}
            }
        }
        self.duration = duration
            .filter(|d| d.is_finite() && *d > 0.)
            .map(|d| d * self.timecode_scale as f64 / 1e9);
    }

    fn parse_tracks(&mut self, body: &[u8]) -> Vec<Track> {
        self.tracks.clear();
        let mut tracks = Vec::new();
        for (id, entry) in elements(body) {
            if id != TRACK_ENTRY {
                continue;
            }
            let mut number = 0;
            let mut kind = None;
            let mut codec_id = String::new();
            let mut private = None;
            let mut default_duration = None;
            let (mut width, mut height, mut rate, mut channels) = (0, 0, 0., 1);
            for (id, body) in elements(entry) {
                match id {
                    0xD7 => number = uint(body),
                    0x83 => {
                        kind = match uint(body) {
                            1 => Some(TrackKind::Video),
                            2 => Some(TrackKind::Audio),
                            _ => None,
                        }
                    }
                    0x86 => codec_id = String::from_utf8_lossy(body).into_owned(),
                    0x63A2 => private = Some(body.to_vec()),
                    0x23E383 => {
                        default_duration = Some(i64::try_from(uint(body)).unwrap_or(i64::MAX))
                    }
                    0xE0 => {
                        for (id, body) in elements(body) {
                            match id {
                                0xB0 => width = uint(body) as u32,
                                0xBA => height = uint(body) as u32,
                                _ => {}
                            }
                        }
                    }
                    0xE1 => {
                        for (id, body) in elements(body) {
                            match id {
                                0xB5 => rate = float(body).unwrap_or(0.),
                                0x9F => channels = uint(body) as u32,
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            let Some(kind) = kind else { continue };
            let codec = match codec_id.as_str() {
                "V_VP8" => "vp8",
                "V_VP9" => "vp9",
                "V_AV1" => "av1",
                "V_MPEG4/ISO/AVC" => "h264",
                "V_MPEGH/ISO/HEVC" => "hevc",
                "A_OPUS" => "opus",
                "A_VORBIS" => "vorbis",
                "A_AAC" => "aac",
                "A_FLAC" => "flac",
                _ => "",
            };
            self.tracks.insert(
                number,
                TrackState {
                    kind,
                    codec,
                    default_duration,
                    held: None,
                    last_duration: 0,
                },
            );
            if codec.is_empty() {
                continue;
            }
            let mut rate = rate as u32;
            if codec == "opus"
                && let Some((c, _)) = private.as_deref().and_then(opus_head_info)
            {
                channels = c;
                rate = 48000;
            }
            tracks.push(Track {
                id: number,
                config: Arc::new(CodecConfig {
                    kind,
                    codec,
                    codec_data: private,
                    width,
                    height,
                    rate,
                    channels,
                }),
            });
        }
        tracks
    }

    fn parse_block(
        &mut self,
        block: &[u8],
        duration: Option<u64>,
        // A BlockGroup's (no ReferenceBlock); None: a SimpleBlock's flag.
        group_key: Option<bool>,
        events: &mut Vec<Event>,
    ) -> Result<(), String> {
        let (track, len, _) = vint(block).ok_or("short block")?;
        let mut r = Reader::new(block.get(len..).ok_or("short block")?);
        let relative = r.u16().ok_or("short block")? as i16;
        let flags = r.u8().ok_or("short block")?;
        let key = group_key.unwrap_or(flags & 0x80 != 0);
        let frames = laced_frames(flags, r.rest())?;
        let time = self.scale(self.cluster_time.saturating_add(i64::from(relative)));
        let block_duration = duration.map(|d| self.scale(i64::try_from(d).unwrap_or(i64::MAX)));
        let Some(state) = self.tracks.get_mut(&track) else {
            return Ok(());
        };
        if state.codec.is_empty() {
            return Ok(());
        }
        let count = frames.len() as i64;
        let mut at = time;
        for data in frames {
            // Each laced frame's duration: the codec's, else a share of the block's.
            let own = if state.codec == "opus" {
                opus_packet_duration(data)
            } else {
                None
            };
            let frame_duration = own
                .or(block_duration.map(|d| d / count.max(1)))
                .or(state.default_duration)
                .unwrap_or(0);
            if let Some(mut prior) = state.held.take() {
                if prior.duration <= 0 {
                    prior.duration = at.saturating_sub(prior.pts).max(0);
                }
                if prior.duration > 0 {
                    state.last_duration = prior.duration;
                }
                events.push(Event::Frame(prior));
            }
            state.held = Some(Frame {
                track,
                pts: at,
                dts: at,
                duration: frame_duration,
                key: key || state.kind == TrackKind::Audio,
                data: data.into(),
            });
            at = at.saturating_add(frame_duration);
        }
        Ok(())
    }
}

/// The frames of a block's data under its lacing (Matroska §10.3).
fn laced_frames(flags: u8, data: &[u8]) -> Result<Vec<&[u8]>, String> {
    let lacing = (flags >> 1) & 3;
    if lacing == 0 {
        return Ok(vec![data]);
    }
    let mut r = Reader::new(data);
    let count = usize::from(r.u8().ok_or("short lacing")?) + 1;
    let mut sizes = Vec::with_capacity(count);
    match lacing {
        // Xiph: sizes as runs of 255 plus a final byte.
        1 => {
            for _ in 0..count - 1 {
                let mut size = 0usize;
                loop {
                    let b = r.u8().ok_or("short lacing")?;
                    size = size
                        .checked_add(usize::from(b))
                        .ok_or("laced size overflow")?;
                    if b != 255 {
                        break;
                    }
                }
                sizes.push(size);
            }
        }
        // EBML: the first size, then signed differences.
        3 => {
            let rest = data.get(r.pos..).ok_or("short lacing")?;
            let (first, len, _) = vint(rest).ok_or("short lacing")?;
            r.skip(len).ok_or("short lacing")?;
            let mut size = i64::try_from(first).map_err(|_| "laced size overflow")?;
            sizes.push(usize::try_from(size).map_err(|_| "laced size overflow")?);
            for _ in 1..count - 1 {
                let rest = data.get(r.pos..).ok_or("short lacing")?;
                let (raw, len, _) = vint(rest).ok_or("short lacing")?;
                r.skip(len).ok_or("short lacing")?;
                let bias = (1i64 << (7 * len - 1)) - 1;
                let raw = i64::try_from(raw).map_err(|_| "laced size overflow")?;
                let delta = raw.checked_sub(bias).ok_or("laced size overflow")?;
                size = size.checked_add(delta).ok_or("laced size overflow")?;
                if size < 0 {
                    return Err("negative laced size".into());
                }
                sizes.push(usize::try_from(size).map_err(|_| "laced size overflow")?);
            }
        }
        // Fixed: equal sizes.
        _ => {
            let each = r.left() / count;
            sizes.extend(std::iter::repeat_n(each, count - 1));
        }
    }
    let mut frames = Vec::with_capacity(count);
    for size in sizes {
        frames.push(r.bytes(size).ok_or("laced frame past the block")?);
    }
    frames.push(r.rest());
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_nesting_exceeding_stack_cap_returns_error() {
        let mut demuxer = WebmDemuxer::new();
        // Repeat unknown-size SEGMENT headers (4-byte ID 0x18538067 + 1-byte unknown size 0xFF).
        // SEGMENT is not in SEGMENT_CHILDREN so each pushes onto `stack`.
        let mut nested = Vec::new();
        for _ in 0..=MAX_STACK_DEPTH {
            nested.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0xFF]);
        }
        let err = demuxer
            .push(&nested)
            .expect_err("deeply nested segments must be rejected");
        assert!(err.contains("nesting depth"), "unexpected error: {err}");
    }

    #[test]
    fn elements_with_huge_size_does_not_panic() {
        // Valid 3-byte element (ID 0xEC Void, size 1, 1 byte) followed by an element
        // claiming size 2^56 - 2.
        let data = [
            0xEC, 0x81, 0x00, // Void(1 byte)
            0xEC, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE, // Void(2^56 - 2)
        ];
        let parsed: Vec<_> = elements(&data).collect();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, 0xEC);
        assert_eq!(parsed[0].1, &[0x00]);
    }

    #[test]
    fn buffer_limit_rejects_oversized_input() {
        let mut demuxer = WebmDemuxer::new();
        let mut partial = Vec::with_capacity(MAX_BUFFER_BYTES + 1);
        // Void element claiming size > 64 MiB so bytes stay buffered.
        partial.extend_from_slice(&[0xEC, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE]);
        partial.resize(MAX_BUFFER_BYTES + 1, 0);

        let err = demuxer
            .push(&partial)
            .expect_err("buffer cap must reject >64 MiB");
        assert!(err.contains("buffer limit"), "unexpected error: {err}");
        assert!(demuxer.buffer.is_empty());
    }
}
