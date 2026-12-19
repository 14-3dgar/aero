//! Media Source Extensions source buffers: the byte stream parser of one
//! SourceBuffer and the track buffers its coded frames go to (coded frame
//! processing, removal and eviction, buffered ranges). Track buffers are
//! shared with the media element's player, which feeds their frames to the
//! decoders from its own thread.
//! Reference: https://w3c.github.io/media-source/ (§3.5 algorithms).
use super::demux::{CodecConfig, Event, Frame, Nanos, SECOND, TrackKind};
use super::{mp4::Mp4Demuxer, webm::WebmDemuxer};
use std::{
    collections::BTreeMap,
    sync::{Arc, Condvar, Mutex, MutexGuard},
};

/// Bytes a source buffer may hold before eviction (Chromium's defaults).
const VIDEO_LIMIT: usize = 150 << 20;
const AUDIO_LIMIT: usize = 12 << 20;
/// Frames are looked up by decode time; presentation times stay within this
/// of it (reordering depth), which bounds removal scans.
const REORDER: Nanos = 2 * SECOND;

/// One coded frame in a track buffer (keyed by its decode timestamp).
#[derive(Clone, Debug)]
pub struct Coded {
    pub pts: Nanos,
    pub duration: Nanos,
    pub key: bool,
    pub data: Arc<[u8]>,
    pub config: Arc<CodecConfig>,
}

#[derive(Default)]
pub struct TrackBuffer {
    frames: BTreeMap<Nanos, Coded>,
    bytes: usize,
    /// Bumped on every change; the player re-reads after it moves.
    pub generation: u64,
    /// No more frames will be appended (MediaSource.endOfStream()).
    pub ended: bool,
}

impl TrackBuffer {
    fn insert(&mut self, dts: Nanos, frame: Coded) {
        self.bytes = self.bytes.saturating_add(frame.data.len());
        if let Some(old) = self.frames.insert(dts, frame) {
            self.bytes = self.bytes.saturating_sub(old.data.len());
        }
    }

    /// Removes frames presented in [start, end), then the frames that
    /// depend on them up to the next random access point (§3.5.9 step 3).
    fn remove(&mut self, start: Nanos, end: Nanos) -> bool {
        if start >= end {
            return false;
        }
        let lo = start.saturating_sub(REORDER);
        let hi = end.saturating_add(REORDER);
        if lo >= hi {
            return false;
        }
        let doomed: Vec<Nanos> = self
            .frames
            .range(lo..hi)
            .filter(|(_, f)| f.pts >= start && f.pts < end)
            .map(|(dts, _)| *dts)
            .collect();
        let Some(&last) = doomed.last() else {
            return false;
        };
        for dts in &doomed {
            if let Some(old) = self.frames.remove(dts) {
                self.bytes = self.bytes.saturating_sub(old.data.len());
            }
        }
        let dependents: Vec<Nanos> = self
            .frames
            .range(last..)
            .take_while(|(_, f)| !f.key)
            .map(|(dts, _)| *dts)
            .collect();
        for dts in dependents {
            if let Some(old) = self.frames.remove(&dts) {
                self.bytes = self.bytes.saturating_sub(old.data.len());
            }
        }
        true
    }

    /// Removes the frame at `dts` and any immediately following non-key
    /// dependents (used when evicting a GOP whose PTS is `Nanos::MAX`).
    fn remove_from_dts(&mut self, dts: Nanos) -> bool {
        let Some(old) = self.frames.remove(&dts) else {
            return false;
        };
        self.bytes = self.bytes.saturating_sub(old.data.len());
        let dependents: Vec<Nanos> = self
            .frames
            .range(dts..)
            .take_while(|(_, f)| !f.key)
            .map(|(d, _)| *d)
            .collect();
        for dep in dependents {
            if let Some(old) = self.frames.remove(&dep) {
                self.bytes = self.bytes.saturating_sub(old.data.len());
            }
        }
        true
    }

    /// The buffered time ranges (ns): frames whose gaps are under twice
    /// their duration form one range.
    pub fn ranges(&self) -> Vec<(Nanos, Nanos)> {
        let mut spans: Vec<(Nanos, Nanos)> = self
            .frames
            .values()
            .map(|f| (f.pts, f.pts.saturating_add(f.duration.max(1))))
            .collect();
        spans.sort_unstable();
        let mut ranges: Vec<(Nanos, Nanos)> = Vec::new();
        for (start, end) in spans {
            let slack = end
                .saturating_sub(start)
                .max(SECOND / 100)
                .saturating_mul(2);
            match ranges.last_mut() {
                Some(last) if start <= last.1.saturating_add(slack) => last.1 = last.1.max(end),
                _ => ranges.push((start, end)),
            }
        }
        ranges
    }

    /// The frame decoded after `after` (or the first one).
    pub fn next(&self, after: Option<Nanos>) -> Option<(Nanos, Coded)> {
        use std::ops::Bound;
        let mut range = match after {
            Some(after) => self
                .frames
                .range((Bound::Excluded(after), Bound::Unbounded)),
            None => self.frames.range(..),
        };
        range.next().map(|(dts, f)| (*dts, f.clone()))
    }

    /// Where decoding starts to present time `t`: the decode time of the
    /// last random access point presented at or before it, when `t` is
    /// buffered.
    pub fn seek_point(&self, t: Nanos) -> Option<Nanos> {
        let ranges = self.ranges();
        let range = ranges
            .iter()
            .find(|(s, e)| t >= s.saturating_sub(SECOND / 10) && t < *e)?;
        let t = t.max(range.0);
        self.frames
            .range(..=t.saturating_add(REORDER))
            .rev()
            .filter(|(_, f)| f.key && f.pts <= t && f.pts >= range.0)
            .map(|(dts, _)| *dts)
            .next()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn last_end(&self) -> Option<Nanos> {
        self.ranges().last().map(|r| r.1)
    }
}

/// A track buffer shared with the player: the condvar wakes a feeder
/// waiting for frames.
#[derive(Default)]
pub struct SharedTrack {
    buffer: Mutex<TrackBuffer>,
    pub changed: Condvar,
}

impl SharedTrack {
    pub fn lock(&self) -> MutexGuard<'_, TrackBuffer> {
        self.buffer.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn touch(&self, buffer: &mut TrackBuffer) {
        buffer.generation += 1;
        self.changed.notify_all();
    }
}

enum Parser {
    Mp4(Mp4Demuxer),
    Webm(WebmDemuxer),
}

/// Per-track coded frame processing state (§3.5.8).
#[derive(Default)]
struct TrackState {
    last_dts: Option<Nanos>,
    last_duration: Nanos,
    highest_end: Option<Nanos>,
    need_random_access: bool,
}

/// What an append found, for the script side.
#[derive(Default, Debug)]
pub struct Appended {
    /// An initialization segment was parsed: the kinds of its tracks and
    /// the duration it declares (first one only).
    pub init: Option<(Vec<TrackKind>, Option<f64>)>,
    /// The highest presentation end timestamp appended (seconds).
    pub end: Option<f64>,
}

pub struct SourceBuffer {
    parser: Parser,
    /// The track of each kind (the first one an initialization segment
    /// declared) and the container track number feeding it.
    pub tracks: Vec<(TrackKind, u64, Arc<SharedTrack>, Arc<CodecConfig>)>,
    states: Vec<TrackState>,
    pub timestamp_offset: f64,
    pub window_start: f64,
    pub window_end: f64,
    pub sequence: bool,
    group_start: Option<f64>,
    group_end: f64,
    first_init: bool,
}

/// The container of a MIME type MSE accepts (`video/mp4` etc.).
pub fn container(mime: &str) -> Option<&'static str> {
    let essence = mime.split(';').next()?.trim().to_ascii_lowercase();
    match essence.as_str() {
        "video/mp4" | "audio/mp4" => Some("mp4"),
        "video/webm" | "audio/webm" => Some("webm"),
        _ => None,
    }
}

impl SourceBuffer {
    pub fn new(mime: &str) -> Option<Self> {
        let parser = match container(mime)? {
            "mp4" => Parser::Mp4(Mp4Demuxer::new()),
            _ => Parser::Webm(WebmDemuxer::new()),
        };
        Some(Self {
            parser,
            tracks: Vec::new(),
            states: Vec::new(),
            timestamp_offset: 0.,
            window_start: 0.,
            window_end: f64::INFINITY,
            sequence: false,
            group_start: None,
            group_end: 0.,
            first_init: false,
        })
    }

    /// Bytes held by this buffer's tracks.
    pub fn bytes(&self) -> usize {
        self.tracks.iter().map(|t| t.2.lock().bytes()).sum()
    }

    /// Makes room for `incoming` bytes before an append (§3.5.13): drops
    /// whole groups of pictures before `now` (seconds), then from the
    /// end. False when the buffer is still too full.
    pub fn evict(&mut self, now: f64, incoming: usize) -> bool {
        let limit = if self.tracks.iter().any(|t| t.0 == TrackKind::Video) {
            VIDEO_LIMIT
        } else {
            AUDIO_LIMIT
        };
        if self.bytes().saturating_add(incoming) <= limit {
            return true;
        }
        let now = if now.is_finite() {
            (now * SECOND as f64) as Nanos
        } else {
            0
        };
        for (_, _, shared, _) in &self.tracks {
            let mut buffer = shared.lock();
            // Everything presented before the random access point of the
            // current position.
            if let Some(point) = buffer.seek_point(now)
                && let Some(pts) = buffer.frames.get(&point).map(|f| f.pts)
            {
                buffer.remove(Nanos::MIN, pts);
            } else {
                buffer.remove(Nanos::MIN, now.saturating_sub(5 * SECOND));
            }
            shared.touch(&mut buffer);
        }
        if self.bytes().saturating_add(incoming) <= limit {
            return true;
        }
        // Then the furthest media ahead (at least 10 s past now).
        let per_track_limit = limit / self.tracks.len().max(1);
        for (_, _, shared, _) in &self.tracks {
            let mut buffer = shared.lock();
            while buffer.bytes().saturating_add(incoming) > per_track_limit {
                let Some((last_dts, last_pts)) = buffer
                    .frames
                    .iter()
                    .rev()
                    .find(|(_, f)| f.key)
                    .map(|(&dts, f)| (dts, f.pts))
                else {
                    break;
                };
                if last_pts <= now.saturating_add(10 * SECOND) {
                    break;
                }
                let before = buffer.bytes();
                let removed = if last_pts == Nanos::MAX {
                    buffer.remove_from_dts(last_dts)
                } else {
                    buffer.remove(last_pts, Nanos::MAX)
                };
                if !removed || buffer.bytes() >= before {
                    break;
                }
            }
            shared.touch(&mut buffer);
        }
        self.bytes().saturating_add(incoming) <= limit
    }

    /// SourceBuffer.abort() / resetParserState: drops a partial segment.
    pub fn reset_parser(&mut self) {
        match &mut self.parser {
            Parser::Mp4(p) => p.reset(),
            Parser::Webm(p) => p.reset(),
        }
        for state in &mut self.states {
            state.need_random_access = true;
            state.last_dts = None;
            state.highest_end = None;
        }
        if self.sequence {
            self.group_start = Some(self.group_end);
        }
    }

    /// Runs the segment parser loop over appended bytes (§3.5.1).
    pub fn append(&mut self, bytes: &[u8]) -> Result<Appended, String> {
        let events = match &mut self.parser {
            Parser::Mp4(p) => p.push(bytes)?,
            Parser::Webm(p) => p.push(bytes)?,
        };
        let mut result = Appended::default();
        for event in events {
            match event {
                Event::Init { tracks, duration } => {
                    self.init(&tracks)?;
                    if !self.first_init {
                        self.first_init = true;
                        result.init =
                            Some((tracks.iter().map(|t| t.config.kind).collect(), duration));
                    }
                }
                Event::Frame(frame) => {
                    if !self.first_init {
                        return Err("media segment before an initialization segment".into());
                    }
                    if let Some(end) = self.process(frame) {
                        result.end = Some(result.end.map_or(end, |e: f64| e.max(end)));
                    }
                }
            }
        }
        Ok(result)
    }

    /// Initialization segment received (§3.5.7): the first one creates the
    /// track buffers; later ones must have the same kinds of tracks and
    /// replace their codec configuration.
    fn init(&mut self, tracks: &[super::demux::Track]) -> Result<(), String> {
        if self.tracks.is_empty() {
            for kind in [TrackKind::Video, TrackKind::Audio] {
                if let Some(track) = tracks.iter().find(|t| t.config.kind == kind) {
                    self.tracks
                        .push((kind, track.id, Arc::default(), track.config.clone()));
                    self.states.push(TrackState {
                        need_random_access: true,
                        ..TrackState::default()
                    });
                }
            }
            if self.tracks.is_empty() {
                return Err("initialization segment without audio or video".into());
            }
            return Ok(());
        }
        for (kind, id, _, config) in &mut self.tracks {
            let track = tracks
                .iter()
                .find(|t| t.config.kind == *kind)
                .ok_or("initialization segment changed its tracks")?;
            *id = track.id;
            *config = track.config.clone();
        }
        for state in &mut self.states {
            state.need_random_access = true;
        }
        Ok(())
    }

    /// Coded frame processing for one frame (§3.5.8); the frame's end in
    /// seconds when it was added.
    fn process(&mut self, frame: Frame) -> Option<f64> {
        let index = self.tracks.iter().position(|t| t.1 == frame.track)?;
        let secs = |s: f64| -> Nanos {
            if s.is_nan() {
                0
            } else {
                (s * SECOND as f64).round() as Nanos
            }
        };
        loop {
            if self.sequence
                && let Some(start) = self.group_start.take()
            {
                self.timestamp_offset = start - frame.pts as f64 / SECOND as f64;
                self.group_end = start;
                for state in &mut self.states {
                    state.need_random_access = true;
                    state.last_dts = None;
                    state.highest_end = None;
                }
            }
            let offset = secs(self.timestamp_offset);
            let pts = frame.pts.saturating_add(offset);
            let dts = frame.dts.saturating_add(offset);
            let state = &self.states[index];
            // A discontinuity: decode time went back or jumped ahead.
            if let Some(last) = state.last_dts
                && (dts < last
                    || dts.saturating_sub(last) > state.last_duration.max(1).saturating_mul(2))
            {
                if self.sequence {
                    self.group_start = Some(self.group_end);
                } else {
                    self.group_end = pts as f64 / SECOND as f64;
                }
                for state in &mut self.states {
                    state.last_dts = None;
                    state.last_duration = 0;
                    state.highest_end = None;
                    state.need_random_access = true;
                }
                if self.sequence {
                    continue;
                }
            }
            let end = pts.saturating_add(frame.duration);
            let state = &mut self.states[index];
            if pts < secs(self.window_start)
                || (self.window_end.is_finite() && end > secs(self.window_end))
            {
                state.need_random_access = true;
                return None;
            }
            if state.need_random_access {
                if !frame.key {
                    return None;
                }
                state.need_random_access = false;
            }
            let (_, _, shared, config) = &self.tracks[index];
            let mut buffer = shared.lock();
            let remove_end = end.max(pts.saturating_add(1));
            match state.highest_end {
                None => {
                    buffer.remove(pts, remove_end);
                }
                Some(highest) if highest <= pts => {
                    buffer.remove(highest, remove_end);
                }
                Some(_) => {}
            }
            buffer.insert(
                dts,
                Coded {
                    pts,
                    duration: frame.duration,
                    key: frame.key,
                    data: frame.data,
                    config: config.clone(),
                },
            );
            shared.touch(&mut buffer);
            state.last_dts = Some(dts);
            state.last_duration = frame.duration;
            state.highest_end = Some(state.highest_end.map_or(end, |h| h.max(end)));
            let end_secs = end as f64 / SECOND as f64;
            self.group_end = self.group_end.max(end_secs);
            return Some(end_secs);
        }
    }

    /// SourceBuffer.remove(start, end) on every track (seconds).
    pub fn remove(&mut self, start: f64, end: f64) {
        if start.is_nan() || end.is_nan() || start >= end {
            return;
        }
        let start = (start * SECOND as f64) as Nanos;
        let end = if end.is_finite() {
            (end * SECOND as f64) as Nanos
        } else {
            Nanos::MAX
        };
        for (_, _, shared, _) in &self.tracks {
            let mut buffer = shared.lock();
            if buffer.remove(start, end) {
                shared.touch(&mut buffer);
            }
        }
        for state in &mut self.states {
            state.need_random_access = true;
            state.highest_end = None;
            state.last_dts = None;
        }
    }

    /// The intersection of the tracks' buffered ranges (seconds).
    pub fn buffered(&self, ended: bool) -> Vec<(f64, f64)> {
        let per_track: Vec<Vec<(Nanos, Nanos)>> =
            self.tracks.iter().map(|t| t.2.lock().ranges()).collect();
        intersect(&per_track, ended)
            .into_iter()
            .map(|(s, e)| (s as f64 / SECOND as f64, e as f64 / SECOND as f64))
            .collect()
    }

    /// The group end timestamp (for sequence-mode timestampOffset reads).
    pub fn group_end(&self) -> f64 {
        self.group_end
    }

    /// Sets the mode; sequence mode starts a new coded frame group.
    pub fn set_sequence(&mut self, sequence: bool) {
        self.sequence = sequence;
        if sequence {
            self.group_start = Some(self.group_end);
        }
    }

    /// timestampOffset was set: sequence mode continues from it.
    pub fn set_timestamp_offset(&mut self, offset: f64) {
        self.timestamp_offset = offset;
        if self.sequence {
            self.group_start = Some(offset);
        }
    }
}

/// The intersection of several range lists; with `ended`, each list's
/// last range extends to the highest end of all (§2.4.1 buffered).
pub fn intersect(lists: &[Vec<(Nanos, Nanos)>], ended: bool) -> Vec<(Nanos, Nanos)> {
    let Some(first) = lists.first() else {
        return Vec::new();
    };
    let highest = lists
        .iter()
        .filter_map(|l| l.last().map(|r| r.1))
        .max()
        .unwrap_or(0);
    let extend = |list: &Vec<(Nanos, Nanos)>| {
        let mut list = list.clone();
        if ended && let Some(last) = list.last_mut() {
            last.1 = last.1.max(highest);
        }
        list
    };
    let mut result = extend(first);
    for list in &lists[1..] {
        let other = extend(list);
        let mut next = Vec::new();
        for &(a0, a1) in &result {
            for &(b0, b1) in &other {
                let (s, e) = (a0.max(b0), a1.min(b1));
                if s < e {
                    next.push((s, e));
                }
            }
        }
        result = next;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{demux::Event, mp4::Mp4Demuxer, webm::WebmDemuxer};

    const MP4: &[u8] = include_bytes!("../../../../fixtures/media/frag.mp4");
    const WEBM: &[u8] = include_bytes!("../../../../fixtures/media/clip.webm");

    /// (init codecs, frames per kind index) from feeding `data` in chunks.
    fn demux(
        data: &[u8],
        chunk: usize,
        webm: bool,
    ) -> (Vec<&'static str>, Vec<crate::media::demux::Frame>) {
        let (mut mp4, mut wm) = (Mp4Demuxer::new(), WebmDemuxer::new());
        let mut codecs = Vec::new();
        let mut frames = Vec::new();
        for part in data.chunks(chunk) {
            let events = if webm { wm.push(part) } else { mp4.push(part) }.expect("parses");
            for event in events {
                match event {
                    Event::Init { tracks, .. } => {
                        codecs = tracks.iter().map(|t| t.config.codec).collect()
                    }
                    Event::Frame(frame) => frames.push(frame),
                }
            }
        }
        (codecs, frames)
    }

    #[test]
    fn fragmented_mp4_frames_survive_any_split() {
        let (codecs, whole) = demux(MP4, MP4.len(), false);
        assert_eq!(codecs, ["h264", "aac"]);
        let (_, split) = demux(MP4, 7, false);
        assert_eq!(whole.len(), split.len());
        let video: Vec<_> = whole.iter().filter(|f| f.track == 1).collect();
        assert_eq!(video.len(), 10);
        assert_eq!(video.iter().filter(|f| f.key).count(), 2);
        assert!(video.windows(2).all(|w| w[1].dts > w[0].dts));
        assert!(whole.iter().filter(|f| f.track == 2).count() > 40);
    }

    #[test]
    fn webm_frames_survive_any_split() {
        let (codecs, whole) = demux(WEBM, WEBM.len(), true);
        assert_eq!(codecs, ["vp9", "opus"]);
        let (_, split) = demux(WEBM, 5, true);
        assert_eq!(whole.len(), split.len());
        let video: Vec<_> = whole.iter().filter(|f| f.track == 1).collect();
        assert_eq!(video.len(), 10);
        assert!(video[0].key);
        // Durations come from the next frame (video) or the Opus TOC (audio).
        assert!(video[..9].iter().all(|f| f.duration == 100_000_000));
        assert!(
            whole
                .iter()
                .filter(|f| f.track == 2)
                .all(|f| f.duration == 20_000_000)
        );
    }

    fn ranges(buffer: &SourceBuffer) -> Vec<(f64, f64)> {
        buffer
            .buffered(false)
            .into_iter()
            .map(|(s, e)| ((s * 10.).round() / 10., (e * 10.).round() / 10.))
            .collect()
    }

    #[test]
    fn source_buffer_tracks_ranges_through_removal_and_offsets() {
        for (mime, data) in [("video/mp4", MP4), ("video/webm", WEBM)] {
            let mut buffer = SourceBuffer::new(mime).expect("supported");
            let appended = buffer.append(data).expect("appends");
            assert!(appended.init.is_some(), "{mime}");
            assert_eq!(ranges(&buffer), [(0., 1.)], "{mime}");
            // Removing the second half also drops the frames depending on it.
            buffer.remove(0.5, f64::INFINITY);
            assert_eq!(ranges(&buffer), [(0., 0.5)], "{mime}");
            // The same media again at +10 s is a second range.
            buffer.reset_parser();
            buffer.set_timestamp_offset(10.);
            let mut again = SourceBuffer::new(mime).unwrap();
            again.set_timestamp_offset(10.);
            again.append(data).unwrap();
            assert_eq!(ranges(&again), [(10., 11.)], "{mime}");
            // Frames ending after the append window are dropped.
            let mut window = SourceBuffer::new(mime).unwrap();
            window.window_end = 0.55;
            window.append(data).unwrap();
            assert_eq!(ranges(&window), [(0., 0.5)], "{mime}");
        }
    }

    #[test]
    fn seek_points_start_at_the_previous_key_frame() {
        let mut buffer = SourceBuffer::new("video/mp4").unwrap();
        buffer.append(MP4).unwrap();
        let video = buffer
            .tracks
            .iter()
            .find(|t| t.0 == TrackKind::Video)
            .unwrap();
        let track = video.2.lock();
        // Key frames every 0.5 s (the encoder starts video ~21 ms late).
        let point = track.seek_point(700_000_000).expect("buffered");
        assert!((500_000_000..550_000_000).contains(&point), "{point}");
        assert!(track.seek_point(300_000_000).expect("buffered") < 50_000_000);
        assert_eq!(track.seek_point(5 * SECOND), None);
    }

    #[test]
    fn intersection_extends_ended_tracks() {
        let a = vec![(0, 10), (20, 30)];
        let b = vec![(5, 25)];
        assert_eq!(
            intersect(&[a.clone(), b.clone()], false),
            [(5, 10), (20, 25)]
        );
        assert_eq!(intersect(&[a, b], true), [(5, 10), (20, 30)]);
    }

    fn dummy_config(kind: TrackKind) -> Arc<CodecConfig> {
        Arc::new(CodecConfig {
            kind,
            codec: "aac",
            codec_data: None,
            width: 0,
            height: 0,
            rate: 48_000,
            channels: 2,
        })
    }

    #[test]
    fn track_buffer_remove_inverted_bounds_does_not_panic() {
        let mut track = TrackBuffer::default();
        track.insert(
            5,
            Coded {
                pts: 5,
                duration: SECOND,
                key: true,
                data: Arc::from([1u8, 2, 3, 4]),
                config: dummy_config(TrackKind::Audio),
            },
        );
        assert!(!track.remove(10, 0));
        assert!(!track.remove(10 * SECOND, 0));
        assert!(!track.remove(Nanos::MAX, Nanos::MIN));
        assert!(!track.remove(5, 5));
        assert_eq!(track.bytes(), 4);
    }

    #[test]
    fn source_buffer_process_and_evict_with_pts_max_do_not_overflow_or_hang() {
        let mut buffer = SourceBuffer::new("audio/mp4").unwrap();
        let config = dummy_config(TrackKind::Audio);
        buffer
            .init(&[crate::media::demux::Track {
                id: 1,
                config: config.clone(),
            }])
            .unwrap();
        buffer.first_init = true;

        // Process a frame at Nanos::MAX with Nanos::MAX duration (must not panic/wrap).
        let end = buffer.process(Frame {
            track: 1,
            pts: Nanos::MAX,
            dts: Nanos::MAX,
            duration: Nanos::MAX,
            key: true,
            data: Arc::from(vec![0u8; 64]),
        });
        assert!(end.is_some());
        {
            let track = buffer.tracks[0].2.lock();
            assert_eq!(track.bytes(), 64);
            assert!(track.next(Some(Nanos::MAX)).is_none());
            assert!(!track.ranges().is_empty());
        }

        // Evict when the only keyframe has pts == Nanos::MAX and incoming exceeds quota.
        // Previously `buffer.remove(Nanos::MAX, Nanos::MAX)` returned false and spun forever.
        assert!(buffer.evict(0., AUDIO_LIMIT));
        assert_eq!(buffer.bytes(), 0);

        // Even with a 0-byte frame at Nanos::MAX and usize::MAX incoming, evict terminates cleanly.
        buffer.process(Frame {
            track: 1,
            pts: Nanos::MAX,
            dts: Nanos::MAX,
            duration: 1,
            key: true,
            data: Arc::from([]),
        });
        assert!(!buffer.evict(0., usize::MAX));
    }
}
