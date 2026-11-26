//! What the container demuxers (mp4.rs, webm.rs) hand to Media Source
//! Extensions: the configuration of each track an initialization segment
//! declares, and the coded frames of media segments with their timestamps.
use std::sync::Arc;

/// Nanoseconds: frame timestamps and durations.
pub type Nanos = i64;
pub const SECOND: Nanos = 1_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Video,
    Audio,
}

/// The decoder configuration of one track.
#[derive(Clone, Debug, PartialEq)]
pub struct CodecConfig {
    pub kind: TrackKind,
    /// "h264", "hevc", "vp8", "vp9", "av1", "aac", "mp3", "opus", "vorbis", "flac".
    pub codec: &'static str,
    /// Codec-specific setup: avcC, hvcC, av1C, an AudioSpecificConfig, an
    /// OpusHead, Vorbis or FLAC headers (as the container carries them).
    pub codec_data: Option<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub rate: u32,
    pub channels: u32,
}

/// One track of an initialization segment.
#[derive(Clone, Debug)]
pub struct Track {
    /// The container's track number (MP4 track_ID, Matroska TrackNumber).
    pub id: u64,
    pub config: Arc<CodecConfig>,
}

/// One coded frame of a media segment.
#[derive(Clone, Debug)]
pub struct Frame {
    pub track: u64,
    pub pts: Nanos,
    pub dts: Nanos,
    pub duration: Nanos,
    pub key: bool,
    pub data: Arc<[u8]>,
}

/// What one parse step found, in stream order.
#[derive(Debug)]
pub enum Event {
    /// An initialization segment: its tracks and the duration it declares.
    Init {
        tracks: Vec<Track>,
        duration: Option<f64>,
    },
    Frame(Frame),
}

/// Converts `value` units of `1 / timescale` seconds to nanoseconds.
pub fn scale(value: i64, timescale: u64) -> Nanos {
    if timescale == 0 {
        return 0;
    }
    (i128::from(value) * i128::from(SECOND) / i128::from(timescale))
        .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// Big-endian reads over a byte slice that fail with `None` past its end.
#[derive(Clone, Copy)]
pub struct Reader<'a> {
    pub data: &'a [u8],
    pub pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    pub fn left(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }
    pub fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }
    pub fn skip(&mut self, n: usize) -> Option<()> {
        self.bytes(n).map(|_| ())
    }
    pub fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }
    pub fn u16(&mut self) -> Option<u16> {
        self.bytes(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }
    pub fn u24(&mut self) -> Option<u32> {
        self.bytes(3)
            .map(|b| u32::from_be_bytes([0, b[0], b[1], b[2]]))
    }
    pub fn u32(&mut self) -> Option<u32> {
        self.bytes(4)
            .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> Option<u64> {
        self.bytes(8)
            .map(|b| u64::from_be_bytes(b.try_into().unwrap()))
    }
    pub fn rest(&mut self) -> &'a [u8] {
        let rest = self.data.get(self.pos..).unwrap_or(&[]);
        self.pos = self.data.len();
        rest
    }
}

/// The duration of one Opus packet from its TOC byte (RFC 6716 §3.1).
pub fn opus_packet_duration(packet: &[u8]) -> Option<Nanos> {
    let toc = *packet.first()?;
    let config = toc >> 3;
    let frame_us: i64 = match config {
        0..=11 => [10_000, 20_000, 40_000, 60_000][usize::from(config & 3)],
        12..=15 => [10_000, 20_000][usize::from(config & 1)],
        _ => [2_500, 5_000, 10_000, 20_000][usize::from(config & 3)],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => i64::from(*packet.get(1)? & 0x3f),
    };
    Some(frame_us * frames * 1000)
}

/// An OpusHead (RFC 7845 §5.1) from MP4's dOps box (the Opus-in-ISOBMFF
/// encapsulation stores the same fields big-endian, without the magic).
pub fn opus_head_from_dops(dops: &[u8]) -> Option<Vec<u8>> {
    let mut r = Reader::new(dops);
    let _version = r.u8()?;
    let channels = r.u8()?;
    let pre_skip = r.u16()?;
    let rate = r.u32()?;
    let gain = r.u16()?;
    let family = r.u8()?;
    let mut head = b"OpusHead".to_vec();
    head.extend([1, channels]);
    head.extend(pre_skip.to_le_bytes());
    head.extend(rate.to_le_bytes());
    head.extend(gain.to_le_bytes());
    head.push(family);
    if family != 0 {
        head.extend(r.bytes(2 + usize::from(channels))?);
    }
    Some(head)
}

/// (channels, input rate) of an OpusHead.
pub fn opus_head_info(head: &[u8]) -> Option<(u32, u32)> {
    if head.len() < 19 || &head[..8] != b"OpusHead" {
        return None;
    }
    let rate = u32::from_le_bytes(head[12..16].try_into().ok()?);
    Some((u32::from(head[9]), rate))
}

/// (sample rate, channels) of an AAC AudioSpecificConfig (ISO 14496-3 §1.6.2.1).
pub fn aac_config_info(config: &[u8]) -> Option<(u32, u32)> {
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    let bits = u32::from_be_bytes([
        *config.first()?,
        *config.get(1)?,
        config.get(2).copied().unwrap_or(0),
        config.get(3).copied().unwrap_or(0),
    ]);
    let mut shift = 32;
    let mut take = |n: u32| {
        shift -= n;
        (bits >> shift) & ((1 << n) - 1)
    };
    let mut object = take(5);
    if object == 31 {
        object = 32 + take(6);
    }
    let _ = object;
    let index = take(4);
    let rate = if index == 15 {
        return None;
    } else {
        *RATES.get(index as usize)?
    };
    let channels = take(4);
    Some((rate, channels))
}
