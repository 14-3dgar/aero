//! A fragmented MP4 (ISO BMFF) demuxer for Media Source Extensions: the
//! initialization segment's moov (tracks, codec setup, timescales and the
//! fragment defaults) and media segments' moof + mdat pairs. Appended bytes
//! may split boxes anywhere; a box is parsed once it is complete (a moof
//! once its mdat is complete too).
//! References: ISO/IEC 14496-12 §8, https://www.w3.org/TR/mse-byte-stream-format-isobmff/.
use super::demux::{
    CodecConfig, Event, Frame, Reader, Track, TrackKind, aac_config_info, opus_head_from_dops,
    opus_head_info, scale,
};
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Copy, Default)]
struct Defaults {
    description: u32,
    duration: u32,
    size: u32,
    flags: u32,
}

struct TrackState {
    timescale: u64,
    defaults: Defaults,
    /// The decode time after the last parsed sample (when a fragment has no tfdt).
    next_dts: i64,
}

#[derive(Default)]
pub struct Mp4Demuxer {
    buffer: Vec<u8>,
    tracks: HashMap<u64, TrackState>,
}

/// One box header: (type, header length, total length; None = to the end).
fn header(data: &[u8]) -> Option<([u8; 4], usize, Option<usize>)> {
    let mut r = Reader::new(data);
    let size = r.u32()?;
    let kind: [u8; 4] = r.bytes(4)?.try_into().ok()?;
    match size {
        0 => Some((kind, 8, None)),
        1 => {
            let large = r.u64()?;
            Some((kind, 16, Some(usize::try_from(large).ok()?)))
        }
        n => Some((kind, 8, Some(n as usize))),
    }
}

/// The child boxes of a box body: (type, body).
fn children(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut pos = 0;
    std::iter::from_fn(move || {
        let (kind, head, size) = header(data.get(pos..)?)?;
        let size = size.unwrap_or(data.len() - pos);
        if size < head || pos + size > data.len() {
            return None;
        }
        let body = &data[pos + head..pos + size];
        pos += size;
        Some((kind, body))
    })
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    children(data)
        .find(|(k, _)| k == kind)
        .map(|(_, body)| body)
}

/// The version and flags of a full box, and its remaining body.
fn full(data: &[u8]) -> Option<(u8, u32, Reader<'_>)> {
    let mut r = Reader::new(data);
    let version = r.u8()?;
    let flags = r.u24()?;
    Some((version, flags, r))
}

impl Mp4Demuxer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses `bytes` appended to the stream; Err for a malformed stream.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Event>, String> {
        let mut buffer = std::mem::take(&mut self.buffer);
        buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut pos = 0;
        loop {
            let data = &buffer[pos..];
            let Some((kind, head, size)) = header(data) else {
                break;
            };
            // An mdat "to the end of the file" cannot be framed in a stream.
            let Some(size) = size else {
                return Err("unsized box in a media segment".into());
            };
            if size < head {
                return Err("malformed box size".into());
            }
            if data.len() < size {
                break;
            }
            match &kind {
                b"moov" => events.push(self.parse_moov(&data[head..size])?),
                b"moof" => {
                    // The samples are in the mdat after the moof: wait for it.
                    let rest = &data[size..];
                    let Some((next, next_head, next_size)) = header(rest) else {
                        break;
                    };
                    if &next == b"mdat" {
                        let next_size = next_size.ok_or("unsized mdat")?;
                        if rest.len() < next_size {
                            break;
                        }
                        let _ = next_head;
                        let segment = &data[..size + next_size];
                        self.parse_moof(&segment[head..size], segment, &mut events)?;
                        pos += size + next_size;
                        continue;
                    }
                    // Samples placed elsewhere (or a moof without mdat): use what is here.
                    self.parse_moof(&data[head..size], &data[..size], &mut events)?;
                }
                _ => {}
            }
            pos += size;
        }
        buffer.drain(..pos);
        self.buffer = buffer;
        Ok(events)
    }

    /// Forgets a partial box (SourceBuffer.abort(), resetParserState).
    pub fn reset(&mut self) {
        self.buffer.clear();
    }

    fn parse_moov(&mut self, moov: &[u8]) -> Result<Event, String> {
        let mut duration = None;
        if let Some(mvhd) = child(moov, b"mvhd")
            && let Some((version, _, mut r)) = full(mvhd)
        {
            let parsed = if version == 1 {
                r.skip(16)
                    .and_then(|_| Some((u64::from(r.u32()?), r.u64()?)))
            } else {
                r.skip(8)
                    .and_then(|_| Some((u64::from(r.u32()?), u64::from(r.u32()?))))
            };
            if let Some((timescale, value)) = parsed
                && timescale > 0
                && value > 0
                && value != u64::MAX
                && value != u64::from(u32::MAX)
            {
                duration = Some(value as f64 / timescale as f64);
            }
        }
        let mut defaults = HashMap::new();
        if let Some(mvex) = child(moov, b"mvex") {
            for (kind, body) in children(mvex) {
                if &kind == b"trex"
                    && let Some((_, _, mut r)) = full(body)
                    && let Some(id) = r.u32()
                {
                    let d = Defaults {
                        description: r.u32().unwrap_or(1),
                        duration: r.u32().unwrap_or(0),
                        size: r.u32().unwrap_or(0),
                        flags: r.u32().unwrap_or(0),
                    };
                    defaults.insert(u64::from(id), d);
                }
            }
        }
        let mut tracks = Vec::new();
        self.tracks.clear();
        for (kind, trak) in children(moov) {
            if &kind != b"trak" {
                continue;
            }
            let Some((id, timescale, config)) = parse_trak(trak) else {
                continue;
            };
            self.tracks.insert(
                id,
                TrackState {
                    timescale,
                    defaults: defaults.get(&id).copied().unwrap_or_default(),
                    next_dts: 0,
                },
            );
            if let Some(config) = config {
                tracks.push(Track {
                    id,
                    config: Arc::new(config),
                });
            }
        }
        Ok(Event::Init { tracks, duration })
    }

    /// The samples of one moof; `segment` starts at the moof's first byte
    /// (the base of default-base-is-moof data offsets).
    fn parse_moof(
        &mut self,
        moof: &[u8],
        segment: &[u8],
        events: &mut Vec<Event>,
    ) -> Result<(), String> {
        for (kind, traf) in children(moof) {
            if &kind != b"traf" {
                continue;
            }
            let Some(tfhd) = child(traf, b"tfhd") else {
                continue;
            };
            let (_, flags, mut r) = full(tfhd).ok_or("short tfhd")?;
            let id = u64::from(r.u32().ok_or("short tfhd")?);
            let Some(state) = self.tracks.get_mut(&id) else {
                continue;
            };
            let mut defaults = state.defaults;
            // A base data offset counts from the stream's start, which MSE
            // segments do not have: offsets count from the moof instead.
            if flags & 0x1 != 0 {
                r.skip(8);
            }
            if flags & 0x2 != 0 {
                defaults.description = r.u32().unwrap_or(defaults.description);
            }
            if flags & 0x8 != 0 {
                defaults.duration = r.u32().unwrap_or(defaults.duration);
            }
            if flags & 0x10 != 0 {
                defaults.size = r.u32().unwrap_or(defaults.size);
            }
            if flags & 0x20 != 0 {
                defaults.flags = r.u32().unwrap_or(defaults.flags);
            }
            let mut dts = state.next_dts;
            if let Some(tfdt) = child(traf, b"tfdt")
                && let Some((version, _, mut r)) = full(tfdt)
            {
                let base = if version == 1 {
                    r.u64().map(|v| v as i64)
                } else {
                    r.u32().map(i64::from)
                };
                if let Some(base) = base {
                    dts = base;
                }
            }
            let timescale = state.timescale;
            for (kind, trun) in children(traf) {
                if &kind != b"trun" {
                    continue;
                }
                let (version, flags, mut r) = full(trun).ok_or("short trun")?;
                let count = r.u32().ok_or("short trun")?;
                let mut offset = if flags & 0x1 != 0 {
                    i64::from(r.u32().ok_or("short trun")? as i32)
                } else {
                    // Without an offset, samples follow the moof's mdat header.
                    (moof.len() + 8 + 8) as i64
                };
                let first_flags = if flags & 0x4 != 0 { r.u32() } else { None };
                for index in 0..count {
                    let duration = if flags & 0x100 != 0 {
                        r.u32().ok_or("short trun")?
                    } else {
                        defaults.duration
                    };
                    let size = if flags & 0x200 != 0 {
                        r.u32().ok_or("short trun")?
                    } else {
                        defaults.size
                    };
                    let mut sample_flags = if flags & 0x400 != 0 {
                        r.u32().ok_or("short trun")?
                    } else {
                        defaults.flags
                    };
                    if index == 0
                        && let Some(first) = first_flags
                    {
                        sample_flags = first;
                    }
                    let cto = if flags & 0x800 != 0 {
                        let raw = r.u32().ok_or("short trun")?;
                        if version == 0 {
                            i64::from(raw)
                        } else {
                            i64::from(raw as i32)
                        }
                    } else {
                        0
                    };
                    let start = usize::try_from(offset).map_err(|_| "negative data offset")?;
                    let end = start
                        .checked_add(size as usize)
                        .ok_or("data offset overflow")?;
                    let data = segment
                        .get(start..end)
                        .ok_or("sample outside its segment")?;
                    offset += i64::from(size);
                    let pts = dts + cto;
                    events.push(Event::Frame(Frame {
                        track: id,
                        pts: scale(pts, timescale),
                        dts: scale(dts, timescale),
                        duration: scale(i64::from(duration), timescale),
                        // sample_is_non_sync_sample (ISO 14496-12 §8.8.3.1).
                        key: sample_flags & 0x1_0000 == 0,
                        data: data.into(),
                    }));
                    dts += i64::from(duration);
                }
            }
            state.next_dts = dts;
        }
        Ok(())
    }
}

/// (track_ID, media timescale, decoder configuration when supported).
fn parse_trak(trak: &[u8]) -> Option<(u64, u64, Option<CodecConfig>)> {
    let (version, _, mut r) = full(child(trak, b"tkhd")?)?;
    r.skip(if version == 1 { 16 } else { 8 })?;
    let id = u64::from(r.u32()?);
    let mdia = child(trak, b"mdia")?;
    let (version, _, mut r) = full(child(mdia, b"mdhd")?)?;
    r.skip(if version == 1 { 16 } else { 8 })?;
    let timescale = u64::from(r.u32()?);
    let (_, _, mut r) = full(child(mdia, b"hdlr")?)?;
    r.skip(4)?;
    let handler = r.bytes(4)?;
    let kind = match handler {
        b"vide" => TrackKind::Video,
        b"soun" => TrackKind::Audio,
        _ => return Some((id, timescale, None)),
    };
    let stbl = child(child(mdia, b"minf")?, b"stbl")?;
    let (_, _, mut r) = full(child(stbl, b"stsd")?)?;
    let _count = r.u32()?;
    let (format, entry) = children(r.rest()).next()?;
    Some((id, timescale, sample_entry(kind, format, entry)))
}

fn sample_entry(kind: TrackKind, mut format: [u8; 4], entry: &[u8]) -> Option<CodecConfig> {
    let mut r = Reader::new(entry);
    r.skip(8)?; // reserved, data_reference_index
    let mut config = CodecConfig {
        kind,
        codec: "",
        codec_data: None,
        width: 0,
        height: 0,
        rate: 0,
        channels: 0,
    };
    let boxes = match kind {
        TrackKind::Video => {
            r.skip(16)?;
            config.width = u32::from(r.u16()?);
            config.height = u32::from(r.u16()?);
            r.skip(50)?;
            r.rest()
        }
        TrackKind::Audio => {
            let version = r.u16()?;
            r.skip(6)?;
            config.channels = u32::from(r.u16()?);
            r.skip(6)?;
            config.rate = r.u32()? >> 16;
            // QuickTime sound description versions 1 and 2 add fields.
            match version {
                1 => r.skip(16)?,
                2 => r.skip(36)?,
                _ => {}
            }
            r.rest()
        }
    };
    // Encrypted entries name the original format in sinf/frma.
    if (&format == b"encv" || &format == b"enca")
        && let Some(frma) = child(boxes, b"sinf").and_then(|sinf| child(sinf, b"frma"))
    {
        format = frma.get(..4)?.try_into().ok()?;
    }
    let data = |kind: &[u8; 4]| child(boxes, kind).map(<[u8]>::to_vec);
    match &format {
        b"avc1" | b"avc3" => {
            config.codec = "h264";
            config.codec_data = data(b"avcC");
        }
        b"hvc1" | b"hev1" => {
            config.codec = "hevc";
            config.codec_data = data(b"hvcC");
        }
        b"vp08" => config.codec = "vp8",
        b"vp09" => config.codec = "vp9",
        b"av01" => {
            config.codec = "av1";
            config.codec_data = data(b"av1C");
        }
        b"mp4a" => {
            let esds = child(boxes, b"esds")?;
            let (object, specific) = parse_esds(esds)?;
            match object {
                0x40 | 0x66 | 0x67 | 0x68 => {
                    config.codec = "aac";
                    if let Some((rate, channels)) = specific.as_deref().and_then(aac_config_info) {
                        if rate > 0 {
                            config.rate = rate;
                        }
                        if channels > 0 {
                            config.channels = channels;
                        }
                    }
                    config.codec_data = specific;
                }
                0x69 | 0x6b => config.codec = "mp3",
                _ => return None,
            }
        }
        b"Opus" => {
            config.codec = "opus";
            let head = opus_head_from_dops(child(boxes, b"dOps")?)?;
            if let Some((channels, _)) = opus_head_info(&head) {
                config.channels = channels;
            }
            config.rate = 48000;
            config.codec_data = Some(head);
        }
        b"fLaC" => {
            config.codec = "flac";
            config.codec_data = child(boxes, b"dfLa")
                .and_then(|d| d.get(4..))
                .map(<[u8]>::to_vec);
        }
        _ => return None,
    }
    Some(config)
}

/// (objectTypeIndication, DecoderSpecificInfo) of an esds box (ISO 14496-1 §7.2.6).
fn parse_esds(esds: &[u8]) -> Option<(u8, Option<Vec<u8>>)> {
    let (_, _, mut r) = full(esds)?;
    fn descriptor(r: &mut Reader) -> Option<(u8, usize)> {
        let tag = r.u8()?;
        let mut size = 0usize;
        for _ in 0..4 {
            let b = r.u8()?;
            size = (size << 7) | usize::from(b & 0x7f);
            if b & 0x80 == 0 {
                break;
            }
        }
        Some((tag, size))
    }
    let (tag, _) = descriptor(&mut r)?;
    if tag != 3 {
        return None;
    }
    r.skip(2)?;
    let flags = r.u8()?;
    if flags & 0x80 != 0 {
        r.skip(2)?;
    }
    if flags & 0x40 != 0 {
        let len = r.u8()?;
        r.skip(usize::from(len))?;
    }
    if flags & 0x20 != 0 {
        r.skip(2)?;
    }
    let (tag, _) = descriptor(&mut r)?;
    if tag != 4 {
        return None;
    }
    let object = r.u8()?;
    r.skip(12)?;
    let specific = match descriptor(&mut r) {
        Some((5, size)) => r.bytes(size).map(<[u8]>::to_vec),
        _ => None,
    };
    Some((object, specific))
}
