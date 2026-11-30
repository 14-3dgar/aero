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
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

/// Bytes an app source may queue ahead of the decoder.
const VIDEO_QUEUE: u64 = 4 << 20;
const AUDIO_QUEUE: u64 = 512 << 10;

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
    let (width, height) = (width.max(0) as u32, height.max(0) as u32);
    let Ok(map) = buffer.map_readable() else {
        return;
    };
    let row = width as usize * 4;
    let data = map.as_slice();
    if height == 0 || row == 0 {
        return;
    }
    // Rows may be padded: the stride is the buffer size per row.
    let stride = (data.len() / height as usize).max(row);
    let pixels = if stride == row && data.len() >= row * height as usize {
        data[..row * height as usize].to_vec()
    } else {
        let mut pixels = Vec::with_capacity(row * height as usize);
        for y in 0..height as usize {
            let Some(line) = data.get(y * stride..y * stride + row) else {
                return;
            };
            pixels.extend_from_slice(line);
        }
        pixels
    };
    shared.publish(super::VideoFrame {
        width,
        height,
        pixels,
    });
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
            if let Some(t) = pending {
                match buffer.seek_point(t) {
                    Some(dts) => {
                        pending = None;
                        after = Some(dts - 1);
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
}

impl Player {
    /// A player for a media URL (http(s), file).
    pub fn url(url: &str) -> Result<Self, String> {
        if !available() {
            return Err("media playback unavailable".into());
        }
        let shared = Arc::new(Shared::default());
        let playbin = gst::ElementFactory::make("playbin")
            .property("uri", url)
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
        Ok(Self::with(pipeline, shared, Vec::new(), volume))
    }

    /// A player for Media Source Extensions tracks.
    pub fn tracks(tracks: &[(Arc<SharedTrack>, Arc<CodecConfig>)]) -> Result<Self, String> {
        if !available() {
            return Err("media playback unavailable".into());
        }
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
        Ok(Self::with(pipeline, shared, feeders, volume))
    }

    fn with(
        pipeline: gst::Pipeline,
        shared: Arc<Shared>,
        feeders: Vec<Feeder>,
        volume: Option<gst::Element>,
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
        let target = (time.max(0.) * 1e9) as Nanos;
        self.ended = false;
        self.position = time.max(0.);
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
        if rate > 0. && rate != self.rate {
            self.rate = rate;
            let position = self.position();
            self.seek(position);
        }
    }

    pub fn set_volume(&self, volume: f64, muted: bool) {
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
        // Stop feeding first: the app sources go away with the pipeline.
        super::set_playing(false, self.playing);
        for feeder in &self.feeders {
            feeder.stop.store(true, Ordering::Release);
        }
        let _ = self.pipeline.set_state(gst::State::Null);
        self.feeders.clear();
    }
}
