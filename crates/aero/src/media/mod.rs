//! Audio and video: container demuxers and Media Source Extensions source
//! buffers (pure Rust), GStreamer playback (`player`, the `media`
//! feature), and the pictures each `<video>` element shows, which paint
//! reads by node like canvas bitmaps.
pub mod demux;
pub mod mp4;
#[cfg(feature = "media")]
pub mod player;
pub mod source;
pub mod webm;

use crate::dom::NodeId;
use crate::render::ImageData;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

/// The newest decoded picture of a video.
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    /// RGBA, `width * height * 4` bytes.
    pub pixels: Vec<u8>,
}

/// Where a player publishes its pictures.
#[derive(Default)]
pub struct Pictures {
    pub frame: Mutex<Option<Arc<VideoFrame>>>,
    /// Counts published pictures.
    pub count: AtomicU64,
}

impl Pictures {
    pub fn publish(&self, frame: VideoFrame) {
        if let Ok(mut slot) = self.frame.lock() {
            *slot = Some(Arc::new(frame));
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        FRAMES.fetch_add(1, Ordering::Relaxed);
    }
    pub fn size(&self) -> Option<(u32, u32)> {
        let frame = self.frame.lock().ok()?;
        frame.as_ref().map(|f| (f.width, f.height))
    }
}

/// Pictures published by all players (part of the render revision).
static FRAMES: AtomicU64 = AtomicU64::new(0);
/// Players currently playing.
static PLAYING: AtomicUsize = AtomicUsize::new(0);

pub fn generation() -> u64 {
    FRAMES.load(Ordering::Relaxed)
}

/// Whether some player is playing (the page then needs regular turns).
pub fn active() -> bool {
    PLAYING.load(Ordering::Relaxed) > 0
}

pub fn set_playing(now: bool, before: bool) {
    match (before, now) {
        (false, true) => {
            PLAYING.fetch_add(1, Ordering::Relaxed);
        }
        (true, false) => {
            PLAYING.fetch_sub(1, Ordering::Relaxed);
        }
        _ => {}
    }
}

struct Entry {
    pictures: Arc<Pictures>,
    /// The image made from the newest picture, with its count.
    image: Option<(u64, Arc<ImageData>)>,
    /// Earlier images still in use (a layout memo may replay one).
    issued: Vec<std::sync::Weak<ImageData>>,
}

fn videos() -> &'static Mutex<HashMap<NodeId, Entry>> {
    static VIDEOS: OnceLock<Mutex<HashMap<NodeId, Entry>>> = OnceLock::new();
    VIDEOS.get_or_init(Default::default)
}

/// `node` (a video element) shows the pictures of `pictures`.
pub fn attach(node: NodeId, pictures: Arc<Pictures>) {
    if let Ok(mut videos) = videos().lock() {
        videos.insert(
            node,
            Entry {
                pictures,
                image: None,
                issued: Vec::new(),
            },
        );
    }
    FRAMES.fetch_add(1, Ordering::Relaxed);
}

/// `node` no longer shows a player's pictures (when they are `pictures`).
pub fn detach(node: NodeId, pictures: &Arc<Pictures>) {
    if let Ok(mut videos) = videos().lock()
        && videos
            .get(&node)
            .is_some_and(|e| Arc::ptr_eq(&e.pictures, pictures))
    {
        videos.remove(&node);
    }
    FRAMES.fetch_add(1, Ordering::Relaxed);
}

/// Forgets every video (a new document starts).
pub fn reset() {
    if let Ok(mut videos) = videos().lock() {
        videos.clear();
    }
}

/// Whether any element shows video pictures (layout cannot reuse them).
pub fn has_videos() -> bool {
    videos().lock().is_ok_and(|v| !v.is_empty())
}

/// For a display list's images: the indices of video pictures that have a
/// newer picture now, with that picture (paint can swap them in without
/// layout).
pub fn newer_pictures(images: &[Arc<ImageData>]) -> Vec<(usize, Arc<ImageData>)> {
    let nodes: Vec<(NodeId, Vec<std::sync::Weak<ImageData>>)> = match videos().lock() {
        Ok(videos) => videos
            .iter()
            .map(|(node, entry)| (*node, entry.issued.clone()))
            .collect(),
        Err(_) => return Vec::new(),
    };
    let mut newer = Vec::new();
    for (index, image) in images.iter().enumerate() {
        let issued =
            |weak: &std::sync::Weak<ImageData>| std::ptr::eq(weak.as_ptr(), Arc::as_ptr(image));
        if let Some((node, _)) = nodes.iter().find(|(_, list)| list.iter().any(issued))
            && let Some(picture) = snapshot(*node)
            && !Arc::ptr_eq(&picture, image)
        {
            newer.push((index, picture));
        }
    }
    newer
}

/// The picture `node` shows now.
pub fn snapshot(node: NodeId) -> Option<Arc<ImageData>> {
    let mut videos = videos().lock().ok()?;
    let entry = videos.get_mut(&node)?;
    let count = entry.pictures.count.load(Ordering::Relaxed);
    if let Some((seen, image)) = &entry.image
        && *seen == count
    {
        return Some(image.clone());
    }
    let frame = entry.pictures.frame.lock().ok()?.clone()?;
    let image = image::RgbaImage::from_raw(frame.width, frame.height, frame.pixels.clone())?;
    let image = Arc::new(ImageData::decoded(image));
    entry.issued.retain(|weak| weak.strong_count() > 0);
    entry.issued.push(Arc::downgrade(&image));
    entry.image = Some((count, image.clone()));
    Some(image)
}
