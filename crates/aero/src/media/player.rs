//! Playback of one media element with GStreamer: a pipeline per element
//! whose decoded video frames land in a shared slot that paint reads
//! (`super::frame`), with audio played by the system's audio sink.
//! Media Source Extensions streams feed each track's coded frames from its
//! track buffer (source.rs) into an app source on a feeder thread; plain
//! media URLs play through playbin.
use super::demux::{CodecConfig, Nanos, TrackKind};
use super::source::SharedTrack;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

/// Bytes an app source may queue ahead of the decoder.
const VIDEO_QUEUE: u64 = 4 << 20;
const AUDIO_QUEUE: u64 = 512 << 10;
/// Maximum accepted video frame width or height in pixels.
const MAX_VIDEO_DIMENSION: u32 = 8192;
/// Maximum concurrent `Player` instances per renderer process.
const MAX_PLAYERS: usize = 16;

static ACTIVE_PLAYERS: AtomicUsize = AtomicUsize::new(0);

/// RAII reservation of one concurrent player slot.
struct PlayerSlot;

impl PlayerSlot {
    fn acquire() -> Result<Self, String> {
        let mut current = ACTIVE_PLAYERS.load(Ordering::Relaxed);
        loop {
            if current >= MAX_PLAYERS {
                return Err(format!("too many active media players (max {MAX_PLAYERS})"));
            }
            match ACTIVE_PLAYERS.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(Self),
                Err(actual) => current = actual,
            }
        }
    }
}

impl Drop for PlayerSlot {
    fn drop(&mut self) {
        ACTIVE_PLAYERS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Validates that a media URL uses only `http` or `https`, preventing untrusted
/// pages from invoking `file://`, `rtsp://`, `fd://`, or other GStreamer URI handlers.
fn validate_media_url(raw: &str) -> Result<String, String> {
    let parsed = url::Url::parse(raw).map_err(|_| "invalid media URL".to_owned())?;
    match parsed.scheme() {
        "http" | "https" => Ok(parsed.into()),
        scheme => Err(format!("disallowed media URL scheme: {scheme}")),
    }
}

/// Validates decoded video dimensions and computes `(width, height, row_bytes, total_bytes)`
/// using checked multiplication.
fn video_buffer_layout(width: i32, height: i32) -> Option<(u32, u32, usize, usize)> {
    let width = u32::try_from(width).ok()?;
    let height = u32::try_from(height).ok()?;
    if width == 0 || height == 0 || width > MAX_VIDEO_DIMENSION || height > MAX_VIDEO_DIMENSION {
        return None;
    }
    let row = (width as usize).checked_mul(4)?;
    let total = row.checked_mul(height as usize)?;
    Some((width, height, row, total))
}

/// Initializes GStreamer once; false when it is unavailable.
pub fn available() -> bool {
    static READY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *READY.get_or_init(|| match gst::init() {
        Ok(()) => true,
        Err(error) => {
            eprintln!("aero: media playback unavailable: {error}");
            false
        }
    })
}

/// GStreamer caps for a track configuration (what the decoders accept).
pub fn caps(config: &CodecConfig) -> Option<gst::Caps> {
    let data = || {
        config
            .codec_data
            .as_ref()
            .map(|d| gst::Buffer::from_slice(d.clone()))
    };
    let mut builder = match config.codec {
        "h264" => gst::Caps::builder("video/x-h264")
            .field(
                "stream-format",
                if data().is_some() {
                    "avc"
                } else {
                    "byte-stream"
                },
            )
            .field("alignment", "au"),
        "hevc" => gst::Caps::builder("video/x-h265")
            .field(
                "stream-format",
                if data().is_some() {
                    "hvc1"
                } else {
                    "byte-stream"
                },
            )
            .field("alignment", "au"),
        "vp8" => gst::Caps::builder("video/x-vp8"),
        "vp9" => gst::Caps::builder("video/x-vp9"),
        "av1" => gst::Caps::builder("video/x-av1")
            .field("stream-format", "obu-stream")
            .field("alignment", "tu"),
        "aac" => gst::Caps::builder("audio/mpeg")
            .field("mpegversion", 4i32)
            .field(
                "stream-format",
                if data().is_some() { "raw" } else { "adts" },
            ),
        "mp3" => gst::Caps::builder("audio/mpeg")
            .field("mpegversion", 1i32)
            .field("layer", 3i32),
        "opus" => {
            let head = config.codec_data.as_deref().unwrap_or(&[]);
            let family = head.get(18).copied().unwrap_or(0);
            let mut b = gst::Caps::builder("audio/x-opus")
                .field("channel-mapping-family", i32::from(family));
            if family != 0 && head.len() >= 21 + usize::from(head[9]) {
                b = b
                    .field("stream-count", i32::from(head[19]))
                    .field("coupled-count", i32::from(head[20]))
                    .field(
                        "channel-mapping",
                        gst::Array::new(
                            head[21..21 + usize::from(head[9])]
                                .iter()
                                .map(|&c| i32::from(c)),
                        ),
                    );
            }
            b.field(
                "streamheader",
                gst::Array::new([gst::Buffer::from_slice(head.to_vec())]),
            )
        }
        "vorbis" | "flac" => return None,
        _ => return None,
    };
    if let Some(data) = data()
        && config.codec != "opus"
    {
        builder = builder.field("codec_data", data);
    }
    match config.kind {
        TrackKind::Video if config.width > 0 && config.height > 0 => {
            builder = builder
                .field("width", config.width as i32)
                .field("height", config.height as i32);
        }
        TrackKind::Audio if config.rate > 0 && config.channels > 0 => {
            builder = builder
                .field("rate", config.rate as i32)
                .field("channels", config.channels as i32);
        }
        _ => {}
    }
    Some(builder.build())
}

/// Whether an installed decoder accepts `caps`.
pub fn decodable(caps: &gst::Caps) -> bool {
    if !available() {
        return false;
    }
    gst::ElementFactory::factories_with_type(gst::ElementFactoryType::DECODER, gst::Rank::MARGINAL)
        .iter()
        .any(|factory| factory.can_sink_any_caps(caps))
}

type Shared = super::Pictures;

fn store_sample(shared: &Shared, sample: &gst::Sample) {
    let (Some(buffer), Some(caps)) = (sample.buffer(), sample.caps()) else {
        return;
    };
    let Some(s) = caps.structure(0) else { return };
    let (Ok(width), Ok(height)) = (s.get::<i32>("width"), s.get::<i32>("height")) else {
        return;
    };
    let Some((width, height, row, total)) = video_buffer_layout(width, height) else {
        return;
    };
    let Ok(map) = buffer.map_readable() else {
        return;
    };
    let data = map.as_slice();
    // Rows may be padded: the stride is the buffer size per row.
    let stride = (data.len() / height as usize).max(row);
    let pixels = if stride == row && data.len() >= total {
        data[..total].to_vec()
    } else {
        let mut pixels = Vec::with_capacity(total);
        for y in 0..height as usize {
            let Some(start) = y.checked_mul(stride) else {
                return;
            };
            let Some(end) = start.checked_add(row) else {
                return;
            };
            let Some(line) = data.get(start..end) else {
                return;
            };
            pixels.extend_from_slice(line);
        }
        pixels
    };
    let Some(image) = image::RgbaImage::from_raw(width, height, pixels) else {
        return;
    };
    shared.publish(Arc::new(crate::render::ImageData::decoded(image)));
}

fn video_sink(shared: &Arc<Shared>) -> gst_app::AppSink {
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", "RGBA")
        .build();
    let sink = gst_app::AppSink::builder()
        .caps(&caps)
        .sync(true)
        .max_buffers(2)
        .drop(true)
        .build();
    let (a, b) = (shared.clone(), shared.clone());
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                store_sample(&a, &sample);
                Ok(gst::FlowSuccess::Ok)
            })
            .new_preroll(move |sink| {
                let sample = sink.pull_preroll().map_err(|_| gst::FlowError::Eos)?;
                store_sample(&b, &sample);
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    sink
}

/// Feeds one track buffer into an app source.
struct Feeder {
    stop: Arc<AtomicBool>,
    /// A position to restart from (a seek), and whether a seek is under way
    /// (nothing is pushed then: it would be flushed).
    control: Arc<Mutex<(Option<Nanos>, bool)>>,
    track: Arc<SharedTrack>,
    thread: Option<JoinHandle<()>>,
}

impl Feeder {
    fn start(src: gst_app::AppSrc, track: Arc<SharedTrack>, limit: u64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let control = Arc::new(Mutex::new((None::<Nanos>, false)));
        let (thread_stop, thread_control, thread_track) =
            (stop.clone(), control.clone(), track.clone());
        let thread = std::thread::Builder::new()
            .name("aero-media-feed".into())
            .spawn(move || feed(src, thread_track, thread_stop, thread_control, limit))
            .ok();
        Self {
            stop,
            control,
            track,
            thread,
        }
    }
}

impl Drop for Feeder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        {
            let _guard = self.track.lock();
        }
        self.track.changed.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn feed(
    src: gst_app::AppSrc,
    track: Arc<SharedTrack>,
    stop: Arc<AtomicBool>,
    control: Arc<Mutex<(Option<Nanos>, bool)>>,
    limit: u64,
) {
    let mut after: Option<Nanos> = None;
    let mut pending: Option<Nanos> = None;
    let mut config: Option<Arc<CodecConfig>> = None;
    let mut ended = false;
    let wait = Duration::from_millis(50);
    while !stop.load(Ordering::Acquire) {
        {
            let mut control = control.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(t) = control.0.take() {
                pending = Some(t);
                ended = false;
            }
            if control.1 {
                drop(control);
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
        }
        if src.current_level_bytes() >= limit {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let next = {
            let buffer = track.lock();
            if stop.load(Ordering::Acquire) {
                break;
            }
            if let Some(t) = pending {
                match buffer.seek_point(t) {
                    Some(dts) => {
                        pending = None;
                        after = dts.checked_sub(1);
                    }
                    None => {
                        let _ = track.changed.wait_timeout(buffer, wait);
                        continue;
                    }
                }
            }
            match buffer.next(after) {
                Some(next) => next,
                None => {
                    if buffer.ended && !ended {
                        ended = true;
                        let _ = src.end_of_stream();
                    }
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = track.changed.wait_timeout(buffer, wait);
                    continue;
                }
            }
        };
        let (dts, frame) = next;
        // A new initialization segment's configuration (a quality switch).
        if config
            .as_ref()
            .is_none_or(|c| !Arc::ptr_eq(c, &frame.config) && **c != *frame.config)
            && let Some(caps) = caps(&frame.config)
        {
            src.set_caps(Some(&caps));
        }
        config = Some(frame.config.clone());
        let mut buffer = gst::Buffer::from_slice(frame.data.clone());
        {
            let buffer = buffer.get_mut().expect("new buffer is writable");
            buffer.set_pts(gst::ClockTime::from_nseconds(frame.pts.max(0) as u64));
            buffer.set_dts(gst::ClockTime::from_nseconds(dts.max(0) as u64));
            buffer.set_duration(gst::ClockTime::from_nseconds(frame.duration.max(0) as u64));
            if !frame.key {
                buffer.set_flags(gst::BufferFlags::DELTA_UNIT);
            }
        }
        // A seek that started meanwhile restarts elsewhere: drop this frame.
        let control = control.lock().unwrap_or_else(|e| e.into_inner());
        if control.0.is_some() || control.1 {
            continue;
        }
        let _ = src.push_buffer(buffer);
        drop(control);
        after = Some(dts);
    }
}

pub struct Player {
    pipeline: gst::Pipeline,
    pub shared: Arc<super::Pictures>,
    feeders: Vec<Feeder>,
    volume: Option<gst::Element>,
    playing: bool,
    rate: f64,
    pub ended: bool,
    pub error: Option<String>,
    duration: Option<f64>,
    position: f64,
    _slot: PlayerSlot,
}

impl Player {
    /// A player for a media URL (`http` or `https` only).
    pub fn url(url: &str) -> Result<Self, String> {
        let url = validate_media_url(url)?;
        if !available() {
            return Err("media playback unavailable".into());
        }
        let slot = PlayerSlot::acquire()?;
        let shared = Arc::new(Shared::default());
        let playbin = gst::ElementFactory::make("playbin")
            .property("uri", &url)
            .build()
            .map_err(|e| e.to_string())?;
        playbin.set_property("video-sink", video_sink(&shared).upcast::<gst::Element>());
        let audio = gst::parse::bin_from_description(
            "audioconvert ! audioresample ! volume name=volume ! autoaudiosink",
            true,
        )
        .map_err(|e| e.to_string())?;
        let volume = audio.by_name("volume");
        playbin.set_property("audio-sink", audio.upcast::<gst::Element>());
        let pipeline = playbin
            .downcast::<gst::Pipeline>()
            .map_err(|_| "playbin is not a pipeline")?;
        Ok(Self::with(pipeline, shared, Vec::new(), volume, slot))
    }

    /// A player for Media Source Extensions tracks.
    pub fn tracks(tracks: &[(Arc<SharedTrack>, Arc<CodecConfig>)]) -> Result<Self, String> {
        if !available() {
            return Err("media playback unavailable".into());
        }
        let slot = PlayerSlot::acquire()?;
        let shared = Arc::new(Shared::default());
        let pipeline = gst::Pipeline::new();
        let mut feeders = Vec::new();
        let mut volume = None;
        for (track, config) in tracks {
            let caps = caps(config).ok_or("unsupported codec")?;
            let src = gst_app::AppSrc::builder()
                .caps(&caps)
                .format(gst::Format::Time)
                .stream_type(gst_app::AppStreamType::Seekable)
                .block(false)
                .build();
            src.set_callbacks(
                gst_app::AppSrcCallbacks::builder()
                    .seek_data(|_, _| true)
                    .build(),
            );
            let decode = gst::ElementFactory::make("decodebin")
                .build()
                .map_err(|e| e.to_string())?;
            let tail: gst::Element = match config.kind {
                TrackKind::Video => gst::parse::bin_from_description(
                    "queue max-size-buffers=3 max-size-bytes=0 max-size-time=0 ! videoconvert",
                    true,
                )
                .map_err(|e| e.to_string())?
                .upcast(),
                TrackKind::Audio => gst::parse::bin_from_description(
                    "queue ! audioconvert ! audioresample ! volume name=volume",
                    true,
                )
                .map_err(|e| e.to_string())?
                .upcast(),
            };
            let sink: gst::Element = match config.kind {
                TrackKind::Video => video_sink(&shared).upcast(),
                TrackKind::Audio => {
                    volume = tail
                        .downcast_ref::<gst::Bin>()
                        .and_then(|b| b.by_name("volume"));
                    gst::ElementFactory::make("autoaudiosink")
                        .build()
                        .map_err(|e| e.to_string())?
                }
            };
            pipeline
                .add_many([src.upcast_ref(), &decode, &tail, &sink])
                .map_err(|e| e.to_string())?;
            src.link(&decode).map_err(|e| e.to_string())?;
            tail.link(&sink).map_err(|e| e.to_string())?;
            let tail_sink = tail.static_pad("sink").ok_or("no sink pad")?;
            decode.connect_pad_added(move |_, pad| {
                if !tail_sink.is_linked() {
                    let _ = pad.link(&tail_sink);
                }
            });
            let limit = match config.kind {
                TrackKind::Video => VIDEO_QUEUE,
                TrackKind::Audio => AUDIO_QUEUE,
            };
            feeders.push(Feeder::start(src, track.clone(), limit));
        }
        Ok(Self::with(pipeline, shared, feeders, volume, slot))
    }

    fn with(
        pipeline: gst::Pipeline,
        shared: Arc<Shared>,
        feeders: Vec<Feeder>,
        volume: Option<gst::Element>,
        slot: PlayerSlot,
    ) -> Self {
        let _ = pipeline.set_state(gst::State::Paused);
        Self {
            pipeline,
            shared,
            feeders,
            volume,
            playing: false,
            rate: 1.,
            ended: false,
            error: None,
            duration: None,
            position: 0.,
            _slot: slot,
        }
    }

    pub fn set_playing(&mut self, playing: bool) {
        if self.playing != playing {
            super::set_playing(playing, self.playing);
            self.playing = playing;
            let state = if playing {
                gst::State::Playing
            } else {
                gst::State::Paused
            };
            let _ = self.pipeline.set_state(state);
        }
    }

    pub fn playing(&self) -> bool {
        self.playing
    }

    /// Seeks to `time` seconds (and applies the playback rate).
    pub fn seek(&mut self, time: f64) {
        if !time.is_finite() || time < 0. {
            return;
        }
        let target = (time * 1e9) as Nanos;
        self.ended = false;
        self.position = time;
        for feeder in &self.feeders {
            let mut control = feeder.control.lock().unwrap_or_else(|e| e.into_inner());
            *control = (Some(target), true);
        }
        let _ = self.pipeline.seek(
            self.rate,
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            gst::SeekType::Set,
            gst::ClockTime::from_nseconds(target as u64),
            gst::SeekType::None,
            gst::ClockTime::NONE,
        );
        for feeder in &self.feeders {
            let mut control = feeder.control.lock().unwrap_or_else(|e| e.into_inner());
            control.0 = Some(target);
            control.1 = false;
            drop(control);
            feeder.track.changed.notify_all();
        }
    }

    pub fn set_rate(&mut self, rate: f64) {
        if rate.is_finite() && rate > 0. && rate != self.rate {
            self.rate = rate;
            let position = self.position();
            self.seek(position);
        }
    }

    pub fn set_volume(&self, volume: f64, muted: bool) {
        if !volume.is_finite() {
            return;
        }
        if let Some(element) = &self.volume {
            element.set_property("volume", volume.clamp(0., 1.));
            element.set_property("mute", muted);
        }
    }

    /// The current playback position (seconds).
    pub fn position(&mut self) -> f64 {
        if let Some(position) = self.pipeline.query_position::<gst::ClockTime>() {
            self.position = position.nseconds() as f64 / 1e9;
        }
        self.position
    }

    /// The media's duration when the pipeline knows it (URL playback).
    pub fn duration(&mut self) -> Option<f64> {
        if self.duration.is_none()
            && let Some(duration) = self.pipeline.query_duration::<gst::ClockTime>()
        {
            self.duration = Some(duration.nseconds() as f64 / 1e9);
        }
        self.duration
    }

    /// Takes the pipeline's bus messages: end of stream and errors.
    pub fn poll(&mut self) {
        let Some(bus) = self.pipeline.bus() else {
            return;
        };
        while let Some(message) = bus.pop() {
            match message.view() {
                gst::MessageView::Eos(_) => self.ended = true,
                gst::MessageView::Error(error) => {
                    self.error = Some(error.error().to_string());
                }
                gst::MessageView::DurationChanged(_) => self.duration = None,
                _ => {}
            }
        }
    }

    /// Size of the newest picture.
    pub fn video_size(&self) -> (u32, u32) {
        self.shared.size().unwrap_or((0, 0))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Stop and join all feeder threads before transitioning the pipeline
        // to State::Null, so no thread touches the app sources during teardown.
        super::set_playing(false, self.playing);
        for feeder in &self.feeders {
            feeder.stop.store(true, Ordering::Release);
            {
                let _guard = feeder.track.lock();
            }
            feeder.track.changed.notify_all();
        }
        for feeder in &mut self.feeders {
            if let Some(thread) = feeder.thread.take() {
                let _ = thread.join();
            }
        }
        self.feeders.clear();
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_url_rejects_file_and_non_http_schemes() {
        for bad in [
            "file:///etc/passwd",
            "file:///tmp/video.mp4",
            "rtsp://example.com/stream",
            "fd://0",
            "data:video/mp4,AAAA",
            "javascript:alert(1)",
            "ftp://example.com/movie.mp4",
            "not a valid url",
            "",
        ] {
            let err = Player::url(bad)
                .err()
                .unwrap_or_else(|| panic!("expected rejection for {bad:?}"));
            assert!(
                err.contains("disallowed media URL scheme") || err.contains("invalid media URL"),
                "unexpected error for {bad:?}: {err}"
            );
        }

        assert!(validate_media_url("http://example.com/video.mp4").is_ok());
        assert!(validate_media_url("https://example.com/video.mp4").is_ok());
        assert!(validate_media_url("HTTPS://example.com/video.mp4").is_ok());
    }

    #[test]
    fn video_buffer_layout_enforces_dimension_limits() {
        assert_eq!(video_buffer_layout(0, 100), None);
        assert_eq!(video_buffer_layout(100, 0), None);
        assert_eq!(video_buffer_layout(-16, 16), None);
        assert_eq!(video_buffer_layout(16, -16), None);
        assert_eq!(
            video_buffer_layout(MAX_VIDEO_DIMENSION as i32 + 1, 16),
            None
        );
        assert_eq!(
            video_buffer_layout(16, MAX_VIDEO_DIMENSION as i32 + 1),
            None
        );
        assert_eq!(video_buffer_layout(i32::MAX, i32::MAX), None);

        assert_eq!(video_buffer_layout(1, 1), Some((1, 1, 4, 4)));
        assert_eq!(
            video_buffer_layout(1920, 1080),
            Some((1920, 1080, 1920 * 4, 1920 * 1080 * 4))
        );
        assert_eq!(
            video_buffer_layout(MAX_VIDEO_DIMENSION as i32, MAX_VIDEO_DIMENSION as i32),
            Some((
                MAX_VIDEO_DIMENSION,
                MAX_VIDEO_DIMENSION,
                MAX_VIDEO_DIMENSION as usize * 4,
                MAX_VIDEO_DIMENSION as usize * MAX_VIDEO_DIMENSION as usize * 4,
            ))
        );
    }

    #[test]
    fn player_slot_enforces_concurrent_limit() {
        let mut slots = Vec::new();
        while let Ok(slot) = PlayerSlot::acquire() {
            slots.push(slot);
            assert!(slots.len() <= MAX_PLAYERS);
        }
        assert!(PlayerSlot::acquire().is_err());
        slots.pop();
        assert!(PlayerSlot::acquire().is_ok());
    }
}
