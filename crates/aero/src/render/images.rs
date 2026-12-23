//! Images for one render, keyed by the element that displays them. Raster images
//! decode lazily: layout needs only their header dimensions, background threads
//! decode them while styling and layout run, and raster waits only for images it
//! paints.
use crate::dom::{Document, NodeId};
use crate::style::DomElement;
use crate::subresource::Subresources;
use aero_style::Element as _;
use image::RgbaImage;
/// Keyed by node ids and small tuples: no DoS-resistant hashing needed.
type HashMap<K, V> = aero_style::FxHashMap<K, V>;
use std::sync::{Arc, OnceLock};

/// An image whose dimensions are known and whose pixels decode on first use.
pub struct ImageData {
    width: u32,
    height: u32,
    /// What the pixels come from, until they are decoded.
    source: std::sync::Mutex<Option<Source>>,
    pixels: OnceLock<Option<RgbaImage>>,
}

enum Source {
    Encoded(Arc<[u8]>),
    Svg(Box<resvg::usvg::Tree>),
    /// An inline `<svg>` drawn with `transform`: parsing and raster wait until
    /// paint needs the pixels (layout and geometry reads only need the size).
    Inline(Arc<InlineSvg>, resvg::tiny_skia::Transform),
    /// Pixels another thread produces (a canvas bitmap still being drawn).
    Pending(Box<dyn FnOnce() -> Option<RgbaImage> + Send>),
}

/// Serialized inline SVG markup and its tree, parsed on first use.
struct InlineSvg {
    xml: Box<str>,
    tree: OnceLock<Option<Arc<resvg::usvg::Tree>>>,
}

impl InlineSvg {
    fn tree(&self) -> Option<&resvg::usvg::Tree> {
        self.tree
            .get_or_init(|| parse_inline_svg(&self.xml))
            .as_deref()
    }
}

impl ImageData {
    /// A `width` x `height` image whose pixels `pixels` produces on first use.
    pub(crate) fn pending(
        width: u32,
        height: u32,
        pixels: Box<dyn FnOnce() -> Option<RgbaImage> + Send>,
    ) -> Self {
        Self {
            width,
            height,
            source: std::sync::Mutex::new(Some(Source::Pending(pixels))),
            pixels: OnceLock::new(),
        }
    }

    pub fn decoded(image: RgbaImage) -> Self {
        Self {
            width: image.width(),
            height: image.height(),
            source: Default::default(),
            pixels: OnceLock::from(Some(image)),
        }
    }

    /// Reads the dimensions from the header, or parses an SVG document for its size;
    /// `None` for unsupported, malformed or oversized images.
    pub(crate) fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (width, height, source) = if looks_like_svg(bytes) {
            let tree = resvg::usvg::Tree::from_data(bytes, svg_options_for(bytes)).ok()?;
            let size = tree.size();
            let (w, h) = (size.width().ceil() as u32, size.height().ceil() as u32);
            (w, h, Source::Svg(Box::new(tree)))
        } else {
            let (w, h) = image::ImageReader::new(std::io::Cursor::new(bytes))
                .with_guessed_format()
                .ok()?
                .into_dimensions()
                .ok()?;
            (w, h, Source::Encoded(bytes.into()))
        };
        within_limits(width, height).then(|| Self {
            width,
            height,
            source: std::sync::Mutex::new(Some(source)),
            pixels: OnceLock::new(),
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// The pixels, decoding them first if no other thread has (a concurrent decode is
    /// waited for). `None` if the data turns out not to decode.
    pub fn pixels(&self) -> Option<&RgbaImage> {
        self.pixels
            .get_or_init(|| {
                let image = match self.source.lock().ok()?.take()? {
                    Source::Encoded(bytes) => decode(&bytes)?,
                    Source::Svg(tree) => render_svg(
                        &tree,
                        resvg::tiny_skia::Transform::identity(),
                        self.width,
                        self.height,
                    )?,
                    Source::Inline(svg, transform) => {
                        render_svg(svg.tree()?, transform, self.width, self.height)?
                    }
                    Source::Pending(pixels) => pixels()?,
                };
                (image.dimensions() == (self.width, self.height)).then_some(image)
            })
            .as_ref()
    }

    #[cfg(test)]
    pub(crate) fn is_decoded(&self) -> bool {
        self.pixels.get().is_some()
    }

    /// Decoded size in bytes, for cache accounting.
    fn size(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }
}

impl std::fmt::Debug for ImageData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ImageData({}x{})", self.width, self.height)
    }
}

fn within_limits(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_DIMENSION
        && height <= MAX_DIMENSION
        && u64::from(width) * u64::from(height) <= MAX_PIXELS
}

/// Decodes `images` on background threads, so they are ready (or under way) when
/// raster needs them.
fn decode_in_background(images: Vec<Arc<ImageData>>) {
    if images.is_empty() {
        return;
    }
    // Detached, so the caller goes on with style and layout meanwhile.
    let spawned = std::thread::Builder::new()
        .name("aero-image-decode".into())
        .spawn(move || {
            super::parallel_map(&images, |image| {
                image.pixels();
            });
        });
    // Without threads, images decode when painted.
    drop(spawned);
}

/// Decoding limits for untrusted image data.
const MAX_DIMENSION: u32 = 16_384;
const MAX_PIXELS: u64 = 64 * 1024 * 1024;

#[derive(Default)]
pub struct ImageCache {
    by_node: Arc<HashMap<NodeId, Arc<ImageData>>>,
    /// CSS images keyed by the URL string as it appears in computed styles.
    by_url: Arc<HashMap<String, Arc<ImageData>>>,
    /// Inline `<svg>` roots and their rasterizations by used size.
    svgs: Arc<HashMap<NodeId, SvgImage>>,
    rasterized: std::sync::Mutex<HashMap<(NodeId, u32, u32), Arc<ImageData>>>,
    /// Elements whose image failed to load or decode (they render as broken images).
    pub broken: Vec<NodeId>,
}

impl ImageCache {
    pub fn get(&self, node: NodeId) -> Option<&Arc<ImageData>> {
        self.by_node.get(&node)
    }

    pub(crate) fn seed_urls(&mut self, urls: &Arc<HashMap<String, Arc<ImageData>>>) {
        self.by_url = Arc::clone(urls);
    }

    pub(crate) fn clone_urls(&self) -> Arc<HashMap<String, Arc<ImageData>>> {
        Arc::clone(&self.by_url)
    }

    pub fn css(&self, url: &str) -> Option<&Arc<ImageData>> {
        self.by_url.get(url)
    }
}

/// Loads `url()` background images referenced by computed styles.
pub fn load_css_images(
    cache: &mut ImageCache,
    styled: &crate::style::StyledDocument<'_>,
    resources: &mut Subresources<'_>,
) {
    load_css_images_impl(cache, None, styled, resources, false);
}

/// Incremental `load_css_images`: when `seeded` is true (prior CSS image URLs
/// were seeded at the same resource generation) and `styled` has an incremental
/// `StyleTable`, only inspects the newly-styled elements in `styled.tree`.
pub(crate) fn load_css_images_kept(
    cache: &mut ImageCache,
    doc: &Document,
    styled: &crate::style::StyledDocument<'_>,
    resources: &mut Subresources<'_>,
    seeded: bool,
) {
    load_css_images_impl(cache, Some(doc), styled, resources, seeded);
}

fn load_css_images_impl(
    cache: &mut ImageCache,
    doc: Option<&Document>,
    styled: &crate::style::StyledDocument<'_>,
    resources: &mut Subresources<'_>,
    seeded: bool,
) {
    let mut urls: Vec<String> = Vec::new();
    let mut bytes = Vec::new();
    let mut visit = |style: &Arc<aero_style::ComputedStyle>| {
        if style.background_image.is_empty()
            && style.mask_image.is_empty()
            && style.list_style_image.is_none()
        {
            return;
        }
        for image in style
            .background_image
            .iter()
            .chain(style.mask_image.iter())
            .chain(style.list_style_image.iter())
        {
            let aero_style::ComputedImage::Url(raw) = image else {
                continue;
            };
            if cache.by_url.contains_key(&**raw) || urls.iter().any(|u| **u == **raw) {
                continue;
            }
            let Some(url) = resources.resolve(raw, None) else {
                continue;
            };
            if let Some(data) = resources.get(&url) {
                urls.push(raw.to_string());
                bytes.push(data);
            }
        }
    };
    if seeded && styled.has_table() {
        for style in styled
            .tree
            .styles
            .values()
            .chain(styled.tree.pseudo_styles.values())
        {
            visit(style);
        }
    } else if let Some(doc) = doc {
        styled.for_each_style(doc, visit);
    } else {
        for style in styled
            .tree
            .styles
            .values()
            .chain(styled.tree.pseudo_styles.values())
        {
            visit(style);
        }
    }
    if !urls.is_empty() {
        let inputs: Vec<&[u8]> = bytes.iter().map(|b| &**b).collect();
        let decoded = load_all_cached(&inputs);
        if decoded.iter().any(Option::is_some) {
            let map = Arc::make_mut(&mut cache.by_url);
            for (url, image) in urls.into_iter().zip(decoded) {
                if let Some(image) = image {
                    map.insert(url, image);
                }
            }
        }
    }
}

/// SVG parsing options with the bundled fonts for `<text>` (no system font access).
/// The options for parsing `data`: documents without `<text` never consult the
/// font database, so they parse with options that skip loading the bundled fonts.
fn svg_options_for(data: &[u8]) -> &'static resvg::usvg::Options<'static> {
    static PLAIN: std::sync::OnceLock<resvg::usvg::Options<'static>> = std::sync::OnceLock::new();
    let compressed = data.starts_with(&[0x1f, 0x8b]);
    if compressed || memchr::memmem::find(data, b"<text").is_some() {
        return svg_options();
    }
    PLAIN.get_or_init(resvg::usvg::Options::default)
}

fn svg_options() -> &'static resvg::usvg::Options<'static> {
    static OPTIONS: std::sync::OnceLock<resvg::usvg::Options<'static>> = std::sync::OnceLock::new();
    OPTIONS.get_or_init(|| {
        let mut options = resvg::usvg::Options::default();
        let db = options.fontdb_mut();
        for data in super::text::bundled_font_data() {
            db.load_font_data(data.to_vec());
        }
        db.set_sans_serif_family("DejaVu Sans");
        db.set_serif_family("DejaVu Serif");
        db.set_monospace_family("DejaVu Sans Mono");
        options.font_family = "DejaVu Sans".into();
        options
    })
}

/// Rasterizes a parsed SVG document at its intrinsic `width`×`height`.
fn render_svg(
    tree: &resvg::usvg::Tree,
    transform: resvg::tiny_skia::Transform,
    width: u32,
    height: u32,
) -> Option<RgbaImage> {
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)?;
    resvg::render(tree, transform, &mut pixmap.as_mut());
    // tiny-skia pixels are premultiplied; images here are straight alpha.
    let mut data = pixmap.take();
    for px in data.chunks_exact_mut(4) {
        let a = u32::from(px[3]);
        if a > 0 && a < 255 {
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    RgbaImage::from_raw(width, height, data)
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_ascii_lowercase();
    head.contains("<svg") || (head.trim_start().starts_with("<?xml") && head.contains("svg"))
}

/// Decodes a raster image or rasterizes an SVG document at its intrinsic size.
pub fn decode(bytes: &[u8]) -> Option<RgbaImage> {
    if looks_like_svg(bytes) {
        let data = ImageData::from_bytes(bytes)?;
        return data.pixels().cloned();
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_PIXELS * 4);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    within_limits(image.width(), image.height()).then(|| image.into_rgba8())
}

/// [`ImageData`] for each input, reusing earlier results for identical bytes: resource
/// discovery rounds and re-renders in a persistent renderer would otherwise decode
/// every image again. New images start decoding in the background. The cache is per
/// thread, bounded by decoded size (cleared when full); failures are cached too.
fn load_all_cached(inputs: &[&[u8]]) -> Vec<Option<Arc<ImageData>>> {
    use std::hash::{Hash, Hasher};
    const MAX_CACHED_BYTES: usize = 256 << 20;
    /// Images by (byte hash, length), and their total decoded size in bytes.
    type Cache = (HashMap<(u64, usize), Option<Arc<ImageData>>>, usize);
    thread_local! {
        static CACHE: std::cell::RefCell<Cache> = Default::default();
    }
    let keys: Vec<(u64, usize)> = inputs
        .iter()
        .map(|bytes| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            bytes.hash(&mut hasher);
            (hasher.finish(), bytes.len())
        })
        .collect();
    let misses: Vec<usize> = CACHE.with(|c| {
        let (map, _) = &*c.borrow();
        (0..inputs.len())
            .filter(|&i| !map.contains_key(&keys[i]) && !keys[..i].contains(&keys[i]))
            .collect()
    });
    // Probing is cheap for raster images, but SVG documents are parsed for their size.
    let probed = super::parallel_map(&misses, |&i| ImageData::from_bytes(inputs[i]).map(Arc::new));
    let mut fresh = Vec::new();
    let results = CACHE.with(|c| {
        let (map, total) = &mut *c.borrow_mut();
        let mut found: HashMap<(u64, usize), Option<Arc<ImageData>>> = HashMap::default();
        for (&i, image) in misses.iter().zip(probed) {
            fresh.extend(image.clone());
            let size = image.as_ref().map_or(0, |i| i.size());
            if size <= MAX_CACHED_BYTES / 4 {
                if *total + size > MAX_CACHED_BYTES {
                    map.clear();
                    *total = 0;
                }
                map.insert(keys[i], image.clone());
                *total += size;
            }
            found.insert(keys[i], image);
        }
        keys.iter()
            .map(|k| found.get(k).or_else(|| map.get(k)).cloned().flatten())
            .collect()
    });
    decode_in_background(fresh);
    results
}

/// Kept document image lookup results for incremental layouts.
pub(crate) struct DocImagesMemo {
    image_epoch: u64,
    viewport_width: u32,
    /// Image-bearing nodes whose resolved URL was not yet in `resources`.
    missing: Vec<(NodeId, url::Url)>,
    by_node: Arc<HashMap<NodeId, Arc<ImageData>>>,
    broken: Vec<NodeId>,
}

impl DocImagesMemo {
    /// True when every node untouched since `since_version` has the exact same
    /// decoded image (by `Arc::ptr_eq`) and broken state in both memos.
    pub(crate) fn unchanged_since(&self, other: &Self, doc: &Document, since_version: u64) -> bool {
        if Arc::ptr_eq(&self.by_node, &other.by_node) && self.broken == other.broken {
            return true;
        }
        for (&id, img) in self.by_node.iter() {
            if doc.touched(id) <= since_version
                && !other.by_node.get(&id).is_some_and(|o| Arc::ptr_eq(img, o))
            {
                return false;
            }
        }
        for &id in other.by_node.keys() {
            if doc.touched(id) <= since_version && !self.by_node.contains_key(&id) {
                return false;
            }
        }
        for &id in &self.broken {
            if doc.touched(id) <= since_version && !other.broken.contains(&id) {
                return false;
            }
        }
        for &id in &other.broken {
            if doc.touched(id) <= since_version && !self.broken.contains(&id) {
                return false;
            }
        }
        true
    }
}

/// `load_document_images_for` reusing `prior` when image-bearing DOM nodes and
/// viewport width have not changed; only previously missing URLs are re-checked.
pub(crate) fn load_document_images_kept(
    doc: &Document,
    resources: &mut Subresources<'_>,
    viewport_width: f32,
    prior: Option<&DocImagesMemo>,
    keep: bool,
) -> (ImageCache, Option<DocImagesMemo>) {
    let image_epoch = doc.image_epoch();
    let width_bits = viewport_width.to_bits();
    if keep
        && let Some(prior) = prior
        && prior.image_epoch == image_epoch
        && prior.viewport_width == width_bits
    {
        let mut cache = ImageCache {
            by_node: Arc::clone(&prior.by_node),
            broken: prior.broken.clone(),
            ..ImageCache::default()
        };
        let mut next_missing: Vec<(NodeId, url::Url)> = Vec::new();
        if !prior.missing.is_empty() {
            let mut uses: Vec<(NodeId, usize)> = Vec::new();
            let mut urls: HashMap<String, usize> = HashMap::default();
            let mut bytes = Vec::new();
            for (id, url) in &prior.missing {
                let key = url.to_string();
                let index = match urls.get(&key) {
                    Some(&index) => Some(index),
                    None => resources.get(url).map(|data| {
                        bytes.push(data);
                        urls.insert(key, bytes.len() - 1);
                        bytes.len() - 1
                    }),
                };
                match index {
                    Some(index) => uses.push((*id, index)),
                    None => next_missing.push((*id, url.clone())),
                }
            }
            if !uses.is_empty() {
                let inputs: Vec<&[u8]> = bytes.iter().map(|b| &**b).collect();
                let decoded = load_all_cached(&inputs);
                let map = Arc::make_mut(&mut cache.by_node);
                for (id, index) in uses {
                    match &decoded[index] {
                        Some(image) => {
                            map.insert(id, image.clone());
                        }
                        None => cache.broken.push(id),
                    }
                }
            }
        }
        let memo = DocImagesMemo {
            image_epoch,
            viewport_width: width_bits,
            missing: next_missing,
            by_node: Arc::clone(&cache.by_node),
            broken: cache.broken.clone(),
        };
        return (cache, Some(memo));
    }
    let (cache, missing) = load_document_images_with_missing(doc, resources, viewport_width);
    let memo = keep.then(|| DocImagesMemo {
        image_epoch,
        viewport_width: width_bits,
        missing,
        by_node: Arc::clone(&cache.by_node),
        broken: cache.broken.clone(),
    });
    (cache, memo)
}

/// Loads document images for a 1280px-wide viewport; see [`load_document_images_for`].
pub fn load_document_images(doc: &Document, resources: &mut Subresources<'_>) -> ImageCache {
    load_document_images_for(doc, resources, 1280.)
}

/// Loads `<img>` (choosing among `srcset`/`<picture>` sources for `viewport_width`) and
/// `<video poster>` images available in `resources`; others are recorded as missing there.
pub fn load_document_images_for(
    doc: &Document,
    resources: &mut Subresources<'_>,
    viewport_width: f32,
) -> ImageCache {
    load_document_images_with_missing(doc, resources, viewport_width).0
}

fn load_document_images_with_missing(
    doc: &Document,
    resources: &mut Subresources<'_>,
    viewport_width: f32,
) -> (ImageCache, Vec<(NodeId, url::Url)>) {
    let device = aero_style::Device {
        viewport_width,
        ..aero_style::Device::default()
    };
    // Find every image first, then decode them together.
    let mut uses: Vec<(NodeId, usize)> = Vec::new();
    let mut missing: Vec<(NodeId, url::Url)> = Vec::new();
    let mut urls: HashMap<String, usize> = HashMap::default();
    let mut bytes = Vec::new();
    let mut visit = |id: NodeId| {
        if let Some(e) = DomElement::new(doc, id)
            && e.is_html()
            && let Some(src) = match e.local_name() {
                "img" => select_image_source(doc, id, e, &device),
                // The poster frame stands in for video until media playback exists.
                "video" => e.attr("poster").map(str::to_owned),
                _ => None,
            }
            .filter(|s| !s.trim().is_empty())
            && let Some(url) = resources.resolve(&src, None)
        {
            let key = url.to_string();
            let index = match urls.get(&key) {
                Some(&index) => Some(index),
                None => resources.get(&url).map(|data| {
                    bytes.push(data);
                    urls.insert(key, bytes.len() - 1);
                    bytes.len() - 1
                }),
            };
            match index {
                Some(index) => uses.push((id, index)),
                None => missing.push((id, url)),
            }
        }
    };
    for &id in doc.media_image_nodes() {
        if doc.is_connected(id) {
            visit(id);
        }
    }
    // Images script loads without rendering them (`new Image()`).
    #[cfg(feature = "script")]
    for &id in doc.detached_images() {
        visit(id);
    }
    let inputs: Vec<&[u8]> = bytes.iter().map(|b| &**b).collect();
    let decoded = load_all_cached(&inputs);
    let mut cache = ImageCache::default();
    for (id, index) in uses {
        match &decoded[index] {
            Some(image) => {
                Arc::make_mut(&mut cache.by_node).insert(id, image.clone());
            }
            None => cache.broken.push(id),
        }
    }
    (cache, missing)
}

/// How an `<img>`'s load stands, for script (`complete`, `naturalWidth`, load
/// and error events).
#[derive(Debug, PartialEq, Clone)]
pub enum ImageLoad {
    /// No source to load.
    None,
    /// The URL whose bytes have not arrived yet.
    Pending(String),
    /// The URL and its natural size.
    Loaded(String, u32, u32),
    /// The URL, which failed to load or decode.
    Broken(String),
}

/// The load state of the `<img>` `id`: the source it selects (as layout does),
/// resolved against the document's base URL, looked up in the fetched
/// `resources` (a missing entry is still loading; one without bytes failed).
pub fn image_load(
    doc: &Document,
    id: NodeId,
    resources: &[crate::protocol::Resource],
    document_url: Option<&str>,
    viewport_width: f32,
) -> ImageLoad {
    let device = aero_style::Device {
        viewport_width,
        ..aero_style::Device::default()
    };
    let Some(img) = DomElement::new(doc, id) else {
        return ImageLoad::None;
    };
    let Some(src) = select_image_source(doc, id, img, &device).filter(|s| !s.trim().is_empty())
    else {
        return ImageLoad::None;
    };
    let document_url = document_url.and_then(|u| url::Url::parse(u).ok());
    let base = doc
        .base_href(doc.root)
        .and_then(|href| match &document_url {
            Some(url) => url.join(href).ok(),
            None => url::Url::parse(href).ok(),
        })
        .or(document_url);
    let resolved = match &base {
        Some(base) => base.join(src.trim()).ok(),
        None => url::Url::parse(src.trim()).ok(),
    };
    let Some(url) = resolved else {
        return ImageLoad::Broken(src);
    };
    let owned;
    let bytes: Option<&[u8]> = if url.scheme() == "data" {
        owned = crate::subresource::decode_data_url(url.as_str());
        owned.as_deref()
    } else {
        match resources.iter().find(|r| r.url == url.as_str()) {
            None => return ImageLoad::Pending(url.into()),
            Some(resource) => resource.bytes.as_deref(),
        }
    };
    match bytes.and_then(natural_size) {
        Some((width, height)) => ImageLoad::Loaded(url.into(), width, height),
        None => ImageLoad::Broken(url.into()),
    }
}

/// The natural size of encoded image bytes, read from the header where the
/// format allows (an SVG is parsed for its intrinsic size).
fn natural_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if looks_like_svg(bytes) {
        let data = ImageData::from_bytes(bytes)?;
        return Some((data.width(), data.height()));
    }
    let (width, height) = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    within_limits(width, height).then_some((width, height))
}

/// The URL an `<img>` loads (HTML §4.8.4.3): the first matching `<source>` of an
/// enclosing `<picture>`, else the image's own `srcset`/`src`.
fn select_image_source(
    doc: &Document,
    id: NodeId,
    img: DomElement<'_>,
    device: &aero_style::Device,
) -> Option<String> {
    if let Some(parent) = doc.node(id).parent
        && DomElement::new(doc, parent).is_some_and(|p| p.local_name() == "picture")
    {
        for source in doc.children(parent) {
            if source == id {
                break;
            }
            let Some(s) = DomElement::new(doc, source).filter(|s| s.local_name() == "source")
            else {
                continue;
            };
            let media_ok = s
                .attr("media")
                .is_none_or(|m| aero_style::stylesheet::media_matches(m, device));
            // Formats Aero cannot decode are skipped, as browsers skip unsupported types.
            let type_ok = s.attr("type").is_none_or(|t| {
                !matches!(
                    t.trim().to_ascii_lowercase().as_str(),
                    "image/jxl" | "image/heic"
                )
            });
            if media_ok
                && type_ok
                && let Some(url) = s
                    .attr("srcset")
                    .and_then(|set| choose_candidate(set, None, s.attr("sizes"), device))
            {
                return Some(url);
            }
        }
    }
    match img.attr("srcset") {
        Some(set) => choose_candidate(set, img.attr("src"), img.attr("sizes"), device),
        None => img.attr("src").map(str::to_owned),
    }
}

/// Picks from a `srcset` (plus `src` as a 1x candidate) the smallest image whose
/// density is at least the device pixel ratio, or else the densest one.
fn choose_candidate(
    srcset: &str,
    src: Option<&str>,
    sizes: Option<&str>,
    device: &aero_style::Device,
) -> Option<String> {
    let slot = sizes.map_or(device.viewport_width, |s| source_size(s, device));
    let mut candidates: Vec<(String, f32)> = parse_srcset(srcset)
        .into_iter()
        .map(|(url, descriptor)| {
            let density = match descriptor {
                Descriptor::Width(w) => w / slot.max(1.),
                Descriptor::Density(x) => x,
            };
            (url, density)
        })
        .collect();
    if let Some(src) = src.filter(|s| !s.trim().is_empty())
        && !candidates.iter().any(|(_, d)| *d == 1.)
    {
        candidates.push((src.to_owned(), 1.));
    }
    let ratio = device.device_pixel_ratio;
    candidates
        .iter()
        .filter(|(_, d)| *d >= ratio)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .or_else(|| candidates.iter().max_by(|a, b| a.1.total_cmp(&b.1)))
        .map(|(url, _)| url.clone())
}

enum Descriptor {
    Width(f32),
    Density(f32),
}

/// Splits a `srcset` into URLs and descriptors (HTML §4.8.4.3.10, without the
/// height descriptor); invalid candidates are dropped.
fn parse_srcset(srcset: &str) -> Vec<(String, Descriptor)> {
    let mut out = Vec::new();
    let mut rest = srcset;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        if rest.is_empty() {
            return out;
        }
        let end = rest
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(rest.len());
        let (mut url, after) = rest.split_at(end);
        // A URL ending in commas has no descriptors.
        let descriptors = if url.ends_with(',') {
            url = url.trim_end_matches(',');
            rest = after;
            ""
        } else {
            let stop = after.find(',').unwrap_or(after.len());
            rest = &after[stop..];
            &after[..stop]
        };
        let mut descriptor = Some(Descriptor::Density(1.));
        for d in descriptors.split_ascii_whitespace() {
            let (number, unit) = d.split_at(d.len() - 1);
            descriptor = match (unit, number.parse::<f32>()) {
                ("w", Ok(w)) if w > 0. => Some(Descriptor::Width(w)),
                ("x", Ok(x)) if x > 0. => Some(Descriptor::Density(x)),
                ("h", Ok(_)) => descriptor,
                _ => None,
            };
        }
        if let Some(descriptor) = descriptor
            && !url.is_empty()
        {
            out.push((url.to_owned(), descriptor));
        }
    }
}

/// The source size from a `sizes` attribute: the first entry whose media condition
/// matches (the last entry has none). Lengths in px, vw, em/rem (16px); `auto` and
/// anything else is 100vw.
fn source_size(sizes: &str, device: &aero_style::Device) -> f32 {
    for entry in sizes.split(',') {
        let entry = entry.trim();
        let (condition, length) = match entry.rfind(')') {
            Some(close) => (Some(&entry[..=close]), entry[close + 1..].trim()),
            None => (None, entry),
        };
        if condition.is_some_and(|c| !aero_style::stylesheet::media_matches(c, device)) {
            continue;
        }
        let number = |suffix: &str| length.strip_suffix(suffix)?.trim().parse::<f32>().ok();
        return number("px")
            .or_else(|| number("vw").map(|v| v * device.viewport_width / 100.))
            .or_else(|| number("rem").map(|v| v * 16.))
            .or_else(|| number("em").map(|v| v * 16.))
            .unwrap_or(device.viewport_width);
    }
    device.viewport_width
}

/// An inline `<svg>` element kept as a parsed tree so it can be rasterized at its used size.
#[derive(Clone)]
pub struct SvgImage {
    svg: Arc<InlineSvg>,
    /// Intrinsic size from the `width`/`height` attributes and `viewBox` (300×150 default,
    /// keeping the `viewBox` ratio).
    pub size: (f32, f32),
    /// Whether the width is natural (attributes), not a default; without one, an
    /// auto-width SVG with a ratio fills the available width like browsers do.
    natural_width: bool,
    /// How the `viewBox` maps onto the used box; `None` without a `viewBox`, when the tree
    /// is in CSS pixels and is drawn unscaled (clipped to the box).
    fit: Option<ViewBoxFit>,
}

/// `preserveAspectRatio` (SVG 2 §8.6) of an outer `<svg>`. The tree is parsed once in
/// `viewBox` units and mapped onto each used size at raster time.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ViewBoxFit {
    width: f32,
    height: f32,
    /// Alignment fractions (0, 0.5 or 1) along x and y; `None` for `none` (stretch).
    align: Option<(f32, f32)>,
    slice: bool,
}

impl ViewBoxFit {
    fn parse(width: f32, height: f32, value: Option<&str>) -> Self {
        let mut words = value.unwrap_or("").split_ascii_whitespace();
        let align = words.next().unwrap_or("xMidYMid");
        let slice = words.next() == Some("slice");
        let frac = |s: &str| match s {
            "Min" => 0.,
            "Max" => 1.,
            _ => 0.5,
        };
        let align = (align != "none" && align.len() == 8 && align.starts_with('x'))
            .then(|| (frac(&align[1..4]), frac(&align[5..8])))
            .or((align != "none").then_some((0.5, 0.5)));
        Self {
            width,
            height,
            align,
            slice,
        }
    }

    /// The transform from `viewBox` units (origin at the box's min corner) to a `w`×`h` box.
    fn transform(&self, w: f32, h: f32) -> resvg::tiny_skia::Transform {
        let (sx, sy) = (w / self.width, h / self.height);
        let Some((ax, ay)) = self.align else {
            return resvg::tiny_skia::Transform::from_scale(sx, sy);
        };
        let s = if self.slice { sx.max(sy) } else { sx.min(sy) };
        resvg::tiny_skia::Transform::from_row(
            s,
            0.,
            0.,
            s,
            (w - self.width * s) * ax,
            (h - self.height * s) * ay,
        )
    }
}

const SVG_NS: &str = "http://www.w3.org/2000/svg";

fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
}

/// CSS declarations for the SVG painting properties of `style` that differ from
/// `parent` (all of them for a root). Values equal to the parent's are left to SVG
/// inheritance, so `<use>`d content still inherits from the referencing element.
fn svg_paint_css(
    style: &aero_style::ComputedStyle,
    parent: Option<&aero_style::ComputedStyle>,
) -> String {
    use aero_style::properties::Paint;
    let paint = |p: &Paint| match p {
        Paint::Color(aero_style::values::Color::CurrentColor) => {
            let c = style.color;
            format!("rgba({},{},{},{})", c.r, c.g, c.b, c.a as f32 / 255.)
        }
        Paint::Color(aero_style::values::Color::Rgba(c)) => {
            format!("rgba({},{},{},{})", c.r, c.g, c.b, c.a as f32 / 255.)
        }
        Paint::None => "none".into(),
        Paint::Url(u) => format!("url({u})"),
    };
    let mut css = String::new();
    let differs = |f: &dyn Fn(&aero_style::ComputedStyle) -> String| {
        let value = f(style);
        (parent.map(f).as_ref() != Some(&value)).then_some(value)
    };
    for (name, value) in [
        ("fill", differs(&|s| paint(&s.fill))),
        ("stroke", differs(&|s| paint(&s.stroke))),
        ("stroke-width", differs(&|s| s.stroke_width.to_string())),
        ("fill-opacity", differs(&|s| s.fill_opacity.to_string())),
        ("stroke-opacity", differs(&|s| s.stroke_opacity.to_string())),
        (
            "dominant-baseline",
            differs(&|s| s.dominant_baseline.as_str().to_owned()),
        ),
        ("font-size", differs(&|s| format!("{}px", s.font_size))),
    ] {
        if let Some(value) = value {
            css.push_str(&format!("{name}:{value};"));
        }
    }
    if (style.opacity - 1.0).abs() > 1e-6 {
        css.push_str(&format!("opacity:{};", style.opacity));
    }
    css
}

/// Serializes an SVG subtree to XML (for the resvg rasterizer), with the computed
/// painting properties from `styled` (author CSS such as `fill: currentColor`).
fn serialize_svg(
    doc: &Document,
    styled: &crate::style::StyledDocument<'_>,
    id: NodeId,
    root_extra: &str,
    out: &mut String,
    depth: usize,
) {
    use crate::dom::NodeKind;
    if depth > 256 {
        return;
    }
    match &doc.node(id).kind {
        NodeKind::Element(e) => {
            out.push('<');
            out.push_str(&e.name.local);
            if depth == 0 {
                out.push_str(" xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\"");
                out.push_str(root_extra);
            }
            let mut paint_css = DomElement::new(doc, id)
                .and_then(|el| {
                    let style = styled.style_for(el)?;
                    let parent = (depth > 0)
                        .then(|| {
                            el.parent_element()
                                .and_then(|p| styled.style_for(p).map(|s| &**s))
                        })
                        .flatten();
                    Some(svg_paint_css(style, parent))
                })
                .unwrap_or_default();
            for a in &e.attrs {
                if depth == 0
                    && matches!(
                        &*a.name.local,
                        "xmlns" | "color" | "width" | "height" | "preserveAspectRatio"
                    )
                {
                    // The root's viewport comes from `root_extra` (see `load_inline_svgs`).
                    continue;
                }
                if a.name.ns.is_empty() && &*a.name.local == "style" && !paint_css.is_empty() {
                    // The cascade already applied this; the computed values follow it.
                    out.push_str(" style=\"");
                    escape(&a.value, out);
                    out.push(';');
                    escape(&std::mem::take(&mut paint_css), out);
                    out.push('"');
                    continue;
                }
                out.push(' ');
                match &*a.name.ns {
                    "http://www.w3.org/1999/xlink" => out.push_str("xlink:"),
                    "http://www.w3.org/XML/1998/namespace" => out.push_str("xml:"),
                    _ => {}
                }
                out.push_str(&a.name.local);
                out.push_str("=\"");
                escape(&a.value, out);
                out.push('"');
            }
            if !paint_css.is_empty() {
                out.push_str(" style=\"");
                escape(&paint_css, out);
                out.push('"');
            }
            out.push('>');
            let mut child = doc.node(id).first_child;
            while let Some(c) = child {
                serialize_svg(doc, styled, c, "", out, depth + 1);
                child = doc.node(c).next_sibling;
            }
            out.push_str("</");
            out.push_str(&e.name.local);
            out.push('>');
        }
        NodeKind::Text(t) => escape(t, out),
        _ => {}
    }
}

fn svg_length(value: Option<&str>) -> Option<f32> {
    let v = value?.trim();
    let v = v.strip_suffix("px").unwrap_or(v);
    v.parse::<f32>().ok().filter(|n| *n > 0.)
}

/// Parses inline `<svg>` elements that are children of HTML content.
pub fn load_inline_svgs(
    cache: &mut ImageCache,
    doc: &Document,
    styled: &crate::style::StyledDocument<'_>,
) {
    load_inline_svgs_kept(cache, doc, styled, None);
}

/// Inline SVG images of a layout kept for the next one: an `<svg>` whose
/// subtree was not touched since `version` and whose elements have the very
/// same computed style objects serializes to the same markup, so its image
/// (and its parsed tree) is reused.
#[derive(Clone)]
pub(crate) struct SvgMemo {
    version: u64,
    /// The render generation of the cascade the memo was built after.
    generation: u32,
    /// Document `svg_epoch` when `svg_nodes` was collected.
    svg_epoch: u64,
    /// Document `id_epoch` when sprite references were resolved.
    id_epoch: u64,
    /// All connected inline `<svg>` elements in the document.
    svg_nodes: Arc<Vec<NodeId>>,
    /// Every inline SVG got an entry.
    complete: bool,
    entries: Arc<HashMap<NodeId, SvgEntry>>,
    images: Arc<HashMap<NodeId, SvgImage>>,
}

impl SvgMemo {
    /// True when every `<svg>` untouched since `since_version` has the exact
    /// same rasterized image (by `Arc::ptr_eq`) in both memos.
    pub(crate) fn unchanged_since(&self, other: &Self, doc: &Document, since_version: u64) -> bool {
        if Arc::ptr_eq(&self.images, &other.images) {
            return true;
        }
        for (&id, img) in self.images.iter() {
            if doc.touched(id) <= since_version
                && !other
                    .images
                    .get(&id)
                    .is_some_and(|o| Arc::ptr_eq(&img.svg, &o.svg))
            {
                return false;
            }
        }
        for &id in other.images.keys() {
            if doc.touched(id) <= since_version && !self.images.contains_key(&id) {
                return false;
            }
        }
        true
    }
}

/// The computed styles of an SVG subtree's elements, in tree order.
type SubtreeStyles = Arc<[Arc<aero_style::ComputedStyle>]>;

#[derive(Clone)]
struct SvgDep {
    target_id: Box<str>,
    node: Option<NodeId>,
    /// Subtree styles of an external sprite target (`None` when unresolved or
    /// inside the `<svg>` itself, whose styles are already in `SvgEntry::styles`).
    styles: Option<SubtreeStyles>,
}

#[derive(Clone)]
struct SvgEntry {
    styles: SubtreeStyles,
    deps: Arc<[SvgDep]>,
    has_sprites: bool,
    image: SvgImage,
}

fn collect_subtree_styles(
    doc: &Document,
    styled: &crate::style::StyledDocument<'_>,
    root: NodeId,
    walk: &mut Vec<NodeId>,
) -> SubtreeStyles {
    let mut styles: Vec<Arc<aero_style::ComputedStyle>> = Vec::new();
    walk.clear();
    walk.push(root);
    while let Some(n) = walk.pop() {
        if let Some(el) = DomElement::new(doc, n)
            && let Some(style) = styled.style_for(el)
        {
            styles.push(style.clone());
        }
        let mut child = doc.node(n).first_child;
        while let Some(c) = child {
            walk.push(c);
            child = doc.node(c).next_sibling;
        }
    }
    styles.into()
}

fn subtree_styles_match(
    doc: &Document,
    styled: &crate::style::StyledDocument<'_>,
    root: NodeId,
    max_touched: Option<u64>,
    kept: &[Arc<aero_style::ComputedStyle>],
    walk: &mut Vec<NodeId>,
) -> bool {
    walk.clear();
    walk.push(root);
    let mut k = 0usize;
    while let Some(n) = walk.pop() {
        if let Some(limit) = max_touched
            && doc.touched(n) > limit
        {
            return false;
        }
        if let Some(el) = DomElement::new(doc, n)
            && let Some(style) = styled.style_for(el)
        {
            match kept.get(k) {
                Some(a) if Arc::ptr_eq(a, style) || **a == **style => k += 1,
                _ => return false,
            }
        }
        let mut child = doc.node(n).first_child;
        while let Some(c) = child {
            walk.push(c);
            child = doc.node(c).next_sibling;
        }
    }
    k == kept.len()
}

fn entry_deps_match(
    entry: &SvgEntry,
    prior: &SvgMemo,
    id_epoch: u64,
    doc: &Document,
    styled: &crate::style::StyledDocument<'_>,
    max_touched: Option<u64>,
    walk: &mut Vec<NodeId>,
) -> bool {
    if !entry.has_sprites {
        return true;
    }
    let id_changed = prior.id_epoch != id_epoch;
    entry.deps.iter().all(|dep| {
        if id_changed && doc.indexed_ids_under(doc.root, &dep.target_id) != Some(dep.node) {
            return false;
        }
        let (Some(node), Some(dep_styles)) = (dep.node, dep.styles.as_ref()) else {
            return true;
        };
        if doc.get(node).is_none() {
            return false;
        }
        if max_touched.is_none() && doc.subtree_generation(node) > prior.generation {
            return false;
        }
        subtree_styles_match(doc, styled, node, max_touched, dep_styles, walk)
    })
}

fn entry_can_prune(
    entry: &SvgEntry,
    prior: &SvgMemo,
    id_epoch: u64,
    doc: &Document,
    styled: &crate::style::StyledDocument<'_>,
) -> bool {
    if !entry.has_sprites {
        return true;
    }
    let id_changed = prior.id_epoch != id_epoch;
    entry.deps.iter().all(|dep| {
        if id_changed && doc.indexed_ids_under(doc.root, &dep.target_id) != Some(dep.node) {
            return false;
        }
        match (dep.node, dep.styles.as_ref()) {
            (Some(node), Some(_)) => doc.get(node).is_some() && styled.is_unchanged(doc, node),
            _ => true,
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn resolve_inline_svg(
    cache: &mut ImageCache,
    memo: &mut SvgMemo,
    doc: &Document,
    styled: &crate::style::StyledDocument<'_>,
    prior: Option<&SvgMemo>,
    id: NodeId,
    id_epoch: u64,
    verify: bool,
    by_id: &mut Option<HashMap<String, NodeId>>,
    walk: &mut Vec<NodeId>,
) {
    let Some(e) = DomElement::new(doc, id) else {
        return;
    };
    // Fast path: if this `<svg>` and any external `<use>` sprite dependencies
    // had no DOM mutations since `prior.generation`, verify computed styles without allocating.
    if !verify
        && let Some(prior) = prior
        && doc.subtree_generation(id) <= prior.generation
        && let Some(entry) = prior.entries.get(&id)
        && subtree_styles_match(doc, styled, id, None, &entry.styles, walk)
        && entry_deps_match(entry, prior, id_epoch, doc, styled, None, walk)
    {
        Arc::make_mut(&mut cache.svgs).insert(id, entry.image.clone());
        Arc::make_mut(&mut memo.entries).insert(id, entry.clone());
        return;
    }

    // Collect subtree styles, touch generation, and `<use href="#...">` references.
    let mut defs = String::new();
    let mut stack = vec![id];
    let mut inside_nodes: Vec<NodeId> = Vec::new();
    let mut wanted = Vec::new();
    let mut touched = 0;
    let mut styles: Vec<&Arc<aero_style::ComputedStyle>> = Vec::new();
    while let Some(n) = stack.pop() {
        inside_nodes.push(n);
        touched = touched.max(doc.touched(n));
        if let Some(el) = DomElement::new(doc, n) {
            if let Some(style) = styled.style_for(el) {
                styles.push(style);
            }
            if el.local_name() == "use"
                && let Some(href) = el.attr("href").or_else(|| xlink_href(doc, n))
                && let Some(target) = href.strip_prefix('#')
            {
                wanted.push(target.to_owned());
            }
        }
        let mut child = doc.node(n).first_child;
        while let Some(c) = child {
            stack.push(c);
            child = doc.node(c).next_sibling;
        }
    }
    if let Some(prior) = prior
        && touched <= prior.version
        && let Some(entry) = prior.entries.get(&id)
        && entry.styles.len() == styles.len()
        && entry
            .styles
            .iter()
            .zip(&styles)
            .all(|(a, b)| Arc::ptr_eq(a, b) || **a == ***b)
        && entry_deps_match(
            entry,
            prior,
            id_epoch,
            doc,
            styled,
            Some(prior.version),
            walk,
        )
    {
        // AERO_VERIFY_MEMO: the kept markup must equal a fresh serialization.
        if verify {
            let fresh = load_inline_svgs_kept(&mut ImageCache::default(), doc, styled, None);
            super::memo_check::checked();
            if fresh.entries.get(&id).map(|f| &f.image.svg.xml) != Some(&entry.image.svg.xml) {
                super::memo_check::mismatch();
                eprintln!("svg memo mismatch: {id:?}");
            }
        }
        Arc::make_mut(&mut cache.svgs).insert(id, entry.image.clone());
        Arc::make_mut(&mut memo.entries).insert(id, entry.clone());
        return;
    }

    let has_sprites = !wanted.is_empty();
    let mut deps: Vec<SvgDep> = Vec::new();
    if has_sprites {
        let inside: aero_style::FxHashSet<NodeId> = inside_nodes.into_iter().collect();
        for target in wanted {
            let found = match doc.indexed_ids_under(doc.root, &target) {
                Some(hit) => hit,
                None => by_id.get_or_insert_with(|| ids(doc)).get(&target).copied(),
            };
            let is_external = found.is_some_and(|node| !inside.contains(&node));
            if !deps.iter().any(|d| &*d.target_id == target.as_str()) {
                let dep_styles = if is_external {
                    Some(collect_subtree_styles(
                        doc,
                        styled,
                        found.expect("external"),
                        walk,
                    ))
                } else {
                    None
                };
                deps.push(SvgDep {
                    target_id: target.into_boxed_str(),
                    node: found,
                    styles: dep_styles,
                });
            }
            if is_external {
                serialize_svg(doc, styled, found.expect("external"), "", &mut defs, 1);
            }
        }
    }
    let color = styled
        .tree
        .get(e)
        .map(|s| s.color)
        .unwrap_or(aero_style::Rgba::BLACK);
    let width = svg_length(e.attr("width"));
    let height = svg_length(e.attr("height"));
    let view_box: Option<Vec<f32>> = e.attr("viewBox").map(|v| {
        v.split([' ', ','])
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse().ok())
            .collect()
    });
    let ratio = view_box
        .as_ref()
        .filter(|v| v.len() == 4 && v[3] > 0.)
        .map(|v| v[2] / v[3]);
    let size = match (width, height, ratio) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(r)) => (w, w / r),
        (None, Some(h), Some(r)) => (h * r, h),
        (Some(w), None, None) => (w, 150.),
        (None, Some(h), None) => (300., h),
        (None, None, Some(r)) => (300., 300. / r),
        (None, None, None) => (300., 150.),
    };
    let natural_width = width.is_some() || (height.is_some() && ratio.is_some());
    // With a viewBox the tree is parsed at the viewBox size (an identity mapping
    // apart from its origin), and `ViewBoxFit` maps it to whatever box layout picks.
    let fit = view_box
        .as_ref()
        .filter(|v| v.len() == 4 && v[2] > 0. && v[3] > 0.)
        .map(|v| ViewBoxFit::parse(v[2], v[3], e.attr("preserveAspectRatio")));
    let (vw, vh) = fit.map_or(size, |f| (f.width, f.height));
    let extra = format!(
        " width=\"{vw}\" height=\"{vh}\" color=\"rgb({},{},{})\"",
        color.r, color.g, color.b
    );
    let mut xml = String::new();
    serialize_svg(doc, styled, id, &extra, &mut xml, 0);
    if !defs.is_empty()
        && let Some(close) = xml.rfind("</svg>")
    {
        xml.insert_str(close, &format!("<defs>{defs}</defs>"));
    }
    // Markup that does not parse paints nothing (the box keeps its size).
    let image = SvgImage {
        svg: Arc::new(InlineSvg {
            xml: xml.into(),
            tree: OnceLock::new(),
        }),
        size,
        natural_width,
        fit,
    };
    let entry = SvgEntry {
        styles: styles.into_iter().cloned().collect(),
        deps: deps.into(),
        has_sprites,
        image: image.clone(),
    };
    Arc::make_mut(&mut memo.entries).insert(id, entry);
    Arc::make_mut(&mut cache.svgs).insert(id, image);
}

/// Lightweight inline `<svg>` sizing pass for non-paint geometry observations:
/// populates `cache.svgs` with intrinsic `(size, natural_width)` from each
/// connected `<svg>` element's `width`, `height`, and `viewBox` attributes
/// without serializing XML, walking styles, or resolving `<use>` sprites.
pub(crate) fn load_inline_svg_sizes(cache: &mut ImageCache, doc: &Document) {
    use crate::dom::NodeKind;
    let empty_svg = || {
        static EMPTY: OnceLock<Arc<InlineSvg>> = OnceLock::new();
        Arc::clone(EMPTY.get_or_init(|| {
            Arc::new(InlineSvg {
                xml: Box::from(""),
                tree: OnceLock::new(),
            })
        }))
    };
    let in_svg_ancestor = |id: NodeId| -> bool {
        let mut cur = doc.get(id).and_then(|n| n.parent);
        while let Some(p) = cur {
            if let Some(node) = doc.get(p) {
                if let NodeKind::Element(e) = &node.kind
                    && &*e.name.ns == SVG_NS
                {
                    return true;
                }
                cur = node.parent;
            } else {
                break;
            }
        }
        false
    };
    let svgs = doc.svg_root_nodes();
    if svgs.is_empty() {
        return;
    }
    let map = Arc::make_mut(&mut cache.svgs);
    map.reserve(svgs.len());
    for &id in svgs {
        if !doc.is_connected(id) || in_svg_ancestor(id) {
            continue;
        }
        let Some(e) = DomElement::new(doc, id) else {
            continue;
        };
        let width = svg_length(e.attr("width"));
        let height = svg_length(e.attr("height"));
        let mut vb = [0.0f32; 4];
        let mut vb_len = 0usize;
        if let Some(v) = e.attr("viewBox") {
            for part in v.split([' ', ',']) {
                if part.is_empty() {
                    continue;
                }
                if let Ok(n) = part.parse::<f32>()
                    && vb_len < 4
                {
                    vb[vb_len] = n;
                    vb_len += 1;
                }
            }
        }
        let ratio = (vb_len == 4 && vb[3] > 0.).then(|| vb[2] / vb[3]);
        let size = match (width, height, ratio) {
            (Some(w), Some(h), _) => (w, h),
            (Some(w), None, Some(r)) => (w, w / r),
            (None, Some(h), Some(r)) => (h * r, h),
            (Some(w), None, None) => (w, 150.),
            (None, Some(h), None) => (300., h),
            (None, None, Some(r)) => (300., 300. / r),
            (None, None, None) => (300., 150.),
        };
        let natural_width = width.is_some() || (height.is_some() && ratio.is_some());
        map.insert(
            id,
            SvgImage {
                svg: empty_svg(),
                size,
                natural_width,
                fit: None,
            },
        );
    }
}

/// `load_inline_svgs` reusing `prior`'s images where they still hold; returns
/// this layout's memo.
pub(crate) fn load_inline_svgs_kept(
    cache: &mut ImageCache,
    doc: &Document,
    styled: &crate::style::StyledDocument<'_>,
    prior: Option<&SvgMemo>,
) -> SvgMemo {
    use crate::dom::NodeKind;
    let svg_epoch = doc.svg_epoch();
    let id_epoch = doc.id_epoch();
    let reuse_nodes = prior.filter(|p| p.svg_epoch == svg_epoch);
    let verify = prior.is_some() && std::env::var_os("AERO_VERIFY_MEMO").is_some();
    // Subtrees the cascade found unchanged since the cascade `prior` was built
    // after (no node changed, every style kept) keep all their entries, so the
    // walk skips them (rechecking sprite users whose target changed).
    let pruned =
        prior.filter(|prior| prior.complete && styled.prior_generation == Some(prior.generation));
    let mut by_id: Option<HashMap<String, NodeId>> = None;
    let mut walk: Vec<NodeId> = Vec::new();

    if let Some(p) = reuse_nodes {
        if !verify && let Some(prior) = pruned {
            // Copy-on-write: start from `prior`'s maps and only re-resolve
            // the few SVGs whose subtree or style actually changed.
            cache.svgs = Arc::clone(&prior.images);
            let mut memo = SvgMemo {
                version: doc.version(),
                generation: styled.generation,
                svg_epoch,
                id_epoch,
                svg_nodes: Arc::clone(&p.svg_nodes),
                complete: true,
                entries: Arc::clone(&prior.entries),
                images: Arc::clone(&prior.images),
            };
            let mut any_changed = false;
            for &id in p.svg_nodes.iter() {
                if styled.is_unchanged(doc, id)
                    && prior
                        .entries
                        .get(&id)
                        .is_some_and(|e| entry_can_prune(e, prior, id_epoch, doc, styled))
                {
                    continue;
                }
                any_changed = true;
                if DomElement::new(doc, id).is_some() {
                    resolve_inline_svg(
                        cache,
                        &mut memo,
                        doc,
                        styled,
                        Some(prior),
                        id,
                        id_epoch,
                        false,
                        &mut by_id,
                        &mut walk,
                    );
                } else {
                    Arc::make_mut(&mut cache.svgs).remove(&id);
                    Arc::make_mut(&mut memo.entries).remove(&id);
                }
            }
            if any_changed {
                memo.images = Arc::clone(&cache.svgs);
            }
            return memo;
        }
        let mut memo = SvgMemo {
            version: doc.version(),
            generation: styled.generation,
            svg_epoch,
            id_epoch,
            svg_nodes: Arc::clone(&p.svg_nodes),
            complete: true,
            entries: Arc::new(HashMap::with_capacity_and_hasher(
                p.svg_nodes.len(),
                Default::default(),
            )),
            images: Arc::new(HashMap::default()),
        };
        if !p.svg_nodes.is_empty() {
            Arc::make_mut(&mut cache.svgs).reserve(p.svg_nodes.len());
            for &id in p.svg_nodes.iter() {
                if let Some(prior) = pruned
                    && styled.is_unchanged(doc, id)
                    && let Some(entry) = prior.entries.get(&id)
                    && entry_can_prune(entry, prior, id_epoch, doc, styled)
                {
                    Arc::make_mut(&mut cache.svgs).insert(id, entry.image.clone());
                    Arc::make_mut(&mut memo.entries).insert(id, entry.clone());
                    continue;
                }
                if DomElement::new(doc, id).is_some() {
                    resolve_inline_svg(
                        cache, &mut memo, doc, styled, prior, id, id_epoch, verify, &mut by_id,
                        &mut walk,
                    );
                }
            }
        }
        memo.images = Arc::clone(&cache.svgs);
        if verify {
            let mut fresh_cache = ImageCache::default();
            let fresh = load_inline_svgs_kept(&mut fresh_cache, doc, styled, None);
            let xml = |c: &ImageCache| {
                let mut v: Vec<_> = c
                    .svgs
                    .iter()
                    .map(|(id, i)| (*id, i.svg.xml.clone()))
                    .collect();
                v.sort_by_key(|(id, _)| (id.arena_index(), id.generation()));
                v
            };
            super::memo_check::checked();
            if xml(&fresh_cache) != xml(cache) || fresh.entries.len() != memo.entries.len() {
                super::memo_check::mismatch();
                eprintln!("svg prune mismatch");
            }
        }
        return memo;
    }

    let mut discovered_nodes: Vec<NodeId> = Vec::new();
    let mut memo = SvgMemo {
        version: doc.version(),
        generation: styled.generation,
        svg_epoch,
        id_epoch,
        svg_nodes: Arc::new(Vec::new()),
        complete: true,
        entries: Arc::new(HashMap::default()),
        images: Arc::new(HashMap::default()),
    };
    let in_svg_ancestor = |id: NodeId| -> bool {
        let mut cur = doc.get(id).and_then(|n| n.parent);
        while let Some(p) = cur {
            if let Some(node) = doc.get(p) {
                if let NodeKind::Element(e) = &node.kind
                    && &*e.name.ns == SVG_NS
                {
                    return true;
                }
                cur = node.parent;
            } else {
                break;
            }
        }
        false
    };
    for &id in doc.svg_root_nodes() {
        if !doc.is_connected(id) || in_svg_ancestor(id) {
            continue;
        }
        discovered_nodes.push(id);
        if let Some(prior) = pruned
            && styled.is_unchanged(doc, id)
            && let Some(entry) = prior.entries.get(&id)
            && entry_can_prune(entry, prior, id_epoch, doc, styled)
        {
            Arc::make_mut(&mut cache.svgs).insert(id, entry.image.clone());
            Arc::make_mut(&mut memo.entries).insert(id, entry.clone());
            continue;
        }
        if DomElement::new(doc, id).is_some() {
            resolve_inline_svg(
                cache, &mut memo, doc, styled, prior, id, id_epoch, verify, &mut by_id, &mut walk,
            );
        }
    }
    if verify && pruned.is_some() {
        // AERO_VERIFY_MEMO: the same images as a full walk.
        let mut fresh_cache = ImageCache::default();
        let fresh = load_inline_svgs_kept(&mut fresh_cache, doc, styled, None);
        let xml = |c: &ImageCache| {
            let mut v: Vec<_> = c
                .svgs
                .iter()
                .map(|(id, i)| (*id, i.svg.xml.clone()))
                .collect();
            v.sort_by_key(|(id, _)| (id.arena_index(), id.generation()));
            v
        };
        super::memo_check::checked();
        if xml(&fresh_cache) != xml(cache) || fresh.entries.len() != memo.entries.len() {
            super::memo_check::mismatch();
            eprintln!("svg prune mismatch");
        }
    }
    memo.svg_nodes = Arc::new(discovered_nodes);
    memo.images = Arc::clone(&cache.svgs);
    memo
}

/// Parses serialized inline SVG, reusing trees across renders: script turns and
/// container-query passes re-render documents whose SVG icons have not changed.
/// Hits are confirmed by comparing the markup.
fn parse_inline_svg(xml: &str) -> Option<Arc<resvg::usvg::Tree>> {
    use std::hash::BuildHasher;
    type Cache = aero_style::FxHashMap<u64, Vec<(Box<str>, Arc<resvg::usvg::Tree>)>>;
    thread_local! {
        static CACHE: std::cell::RefCell<(Cache, usize)> = Default::default();
    }
    let key = aero_style::FxBuildHasher.hash_one(xml);
    let hit = CACHE.with(|c| {
        c.borrow()
            .0
            .get(&key)
            .and_then(|bucket| bucket.iter().find(|(text, _)| **text == *xml))
            .map(|(_, tree)| tree.clone())
    });
    if hit.is_some() {
        return hit;
    }
    let tree = Arc::new(resvg::usvg::Tree::from_str(xml, svg_options_for(xml.as_bytes())).ok()?);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let (map, len) = &mut *c;
        if *len >= 2_000 {
            map.clear();
            *len = 0;
        }
        map.entry(key).or_default().push((xml.into(), tree.clone()));
        *len += 1;
    });
    Some(tree)
}

fn xlink_href(doc: &Document, id: NodeId) -> Option<&str> {
    match &doc.node(id).kind {
        crate::dom::NodeKind::Element(e) => e
            .attrs
            .iter()
            .find(|a| &*a.name.local == "href")
            .map(|a| a.value.as_ref()),
        _ => None,
    }
}

fn ids(doc: &Document) -> HashMap<String, NodeId> {
    let mut map = HashMap::default();
    let mut pending = vec![doc.root];
    while let Some(id) = pending.pop() {
        if let Some(e) = DomElement::new(doc, id)
            && let Some(v) = e.attr("id")
        {
            map.entry(v.to_owned()).or_insert(id);
        }
        let mut child = doc.node(id).last_child;
        while let Some(c) = child {
            pending.push(c);
            child = doc.node(c).previous_sibling;
        }
    }
    map
}

impl ImageCache {
    pub fn svg_size(&self, node: NodeId) -> Option<(f32, f32)> {
        self.svgs.get(&node).map(|s| s.size)
    }

    /// Whether an inline SVG has a natural width (see [`SvgImage::natural_width`]).
    pub fn svg_natural_width(&self, node: NodeId) -> bool {
        self.svgs.get(&node).is_none_or(|s| s.natural_width)
    }

    /// The inline SVG rasterized at `width`×`height` px (cached).
    pub fn svg_bitmap(&self, node: NodeId, width: f32, height: f32) -> Option<Arc<ImageData>> {
        let svg = self.svgs.get(&node)?;
        let (w, h) = (width.round().max(1.) as u32, height.round().max(1.) as u32);
        if w > MAX_DIMENSION || h > MAX_DIMENSION || u64::from(w) * u64::from(h) > MAX_PIXELS {
            return None;
        }
        let key = (node, w, h);
        if let Some(hit) = self.rasterized.lock().ok()?.get(&key) {
            return Some(hit.clone());
        }
        // Without a viewBox, user units are CSS pixels: no scaling, the box clips.
        let transform = svg
            .fit
            .map_or(resvg::tiny_skia::Transform::identity(), |f| {
                f.transform(w as f32, h as f32)
            });
        let image = Arc::new(ImageData {
            width: w,
            height: h,
            source: std::sync::Mutex::new(Some(Source::Inline(svg.svg.clone(), transform))),
            pixels: OnceLock::new(),
        });
        self.rasterized.lock().ok()?.insert(key, image.clone());
        Some(image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "script")]
    fn kept_inline_svgs_are_reused_until_their_subtree_or_styles_change() {
        type Svgs = HashMap<NodeId, (usize, Box<str>)>;
        let run = |doc: &Document,
                   prior: Option<&(crate::style::StylePrior, SvgMemo)>|
         -> ((crate::style::StylePrior, SvgMemo), Svgs) {
            let (styled, kept) = crate::style::style_document_kept(
                doc,
                aero_style::Device::default(),
                &mut crate::subresource::Subresources::none(),
                prior.map(|(styles, _)| styles),
                true,
            )
            .unwrap();
            let mut cache = ImageCache::default();
            let memo = load_inline_svgs_kept(&mut cache, doc, &styled, prior.map(|(_, svgs)| svgs));
            let svgs = cache
                .svgs
                .iter()
                .map(|(id, image)| {
                    (
                        *id,
                        (Arc::as_ptr(&image.svg) as usize, image.svg.xml.clone()),
                    )
                })
                .collect();
            ((kept.unwrap(), memo), svgs)
        };
        let mut doc = crate::parser::parse(
            br#"<style>.hot circle { fill: red }</style><svg id=b width=5 height=5><rect width=5 height=5></rect></svg><div id=d><svg id=a width=10 height=10><circle r=4></circle></svg></div>"#,
        )
        .unwrap();
        let a = doc.get_element_by_id("a").unwrap();
        let b = doc.get_element_by_id("b").unwrap();
        let (kept, first) = run(&doc, None);
        let (kept, again) = run(&doc, Some(&kept));
        assert_eq!(again, first, "nothing changed: the same images");
        // A style change inside `a` (through an ancestor class) re-serializes `a`
        // only (`b` precedes the changed element, so its styles are kept).
        let d = doc.get_element_by_id("d").unwrap();
        doc.set_attribute(d, "class", "hot").unwrap();
        let (kept, styled) = run(&doc, Some(&kept));
        assert_ne!(styled[&a], again[&a]);
        assert!(
            styled[&a].1.contains("red") || styled[&a].1.contains("255"),
            "{}",
            styled[&a].1
        );
        assert_eq!(styled[&b], again[&b]);
        // An attribute change in `b`'s subtree re-serializes `b`.
        let rect = doc.node(b).first_child.unwrap();
        doc.set_attribute(rect, "width", "3").unwrap();
        let (_, changed) = run(&doc, Some(&kept));
        assert_ne!(changed[&b], styled[&b]);
        assert_eq!(changed[&a], styled[&a]);
        assert!(changed[&b].1.contains("width=\"3\""), "{}", changed[&b].1);
    }

    #[test]
    fn view_box_fit_follows_preserve_aspect_ratio() {
        let map = |par: Option<&str>| {
            let t = ViewBoxFit::parse(32., 32., par).transform(60., 30.);
            (t.sx, t.sy, t.tx, t.ty)
        };
        // Default `xMidYMid meet`: uniform scale, centred along the spare axis.
        assert_eq!(map(None), (30. / 32., 30. / 32., 15., 0.));
        assert_eq!(map(Some("none")), (60. / 32., 30. / 32., 0., 0.));
        assert_eq!(map(Some("xMaxYMax meet")), (30. / 32., 30. / 32., 30., 0.));
        assert_eq!(
            map(Some("xMinYMid slice")),
            (60. / 32., 60. / 32., 0., -15.)
        );
    }

    #[test]
    fn srcset_candidates_follow_sizes_and_density() {
        let device = aero_style::Device {
            viewport_width: 1000.,
            ..aero_style::Device::default()
        };
        let set = "a.jpg 240w, b.jpg 480w,c.jpg 640w, d.jpg 1024w";
        // A 50vw slot (500px) needs at least 500w.
        let pick = |sizes| choose_candidate(set, None, sizes, &device);
        assert_eq!(
            pick(Some("(min-width: 768px) 50vw, 100vw")).as_deref(),
            Some("c.jpg")
        );
        assert_eq!(
            pick(Some("(max-width: 600px) 200px, 100vw")).as_deref(),
            Some("d.jpg")
        );
        assert_eq!(pick(Some("200px")).as_deref(), Some("a.jpg"));
        assert_eq!(
            choose_candidate("x2.png 2x, x1.png", Some("src.png"), None, &device).as_deref(),
            Some("x1.png")
        );
        assert_eq!(
            choose_candidate("data:image/png;base64,AAAA, z.png 3x", None, None, &device)
                .as_deref(),
            Some("data:image/png;base64,AAAA")
        );
    }

    #[test]
    fn decodes_avif() {
        // An 8x4 rgb(200, 40, 40) AVIF (avifenc -q 100).
        const RED: &[u8] = &[
            0x00, 0x00, 0x00, 0x20, 0x66, 0x74, 0x79, 0x70, 0x61, 0x76, 0x69, 0x66, 0x00, 0x00,
            0x00, 0x00, 0x61, 0x76, 0x69, 0x66, 0x6d, 0x69, 0x66, 0x31, 0x6d, 0x69, 0x61, 0x66,
            0x4d, 0x41, 0x31, 0x41, 0x00, 0x00, 0x00, 0xeb, 0x6d, 0x65, 0x74, 0x61, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x68, 0x64, 0x6c, 0x72, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x70, 0x69, 0x63, 0x74, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0e, 0x70, 0x69, 0x74,
            0x6d, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x1e, 0x69, 0x6c, 0x6f,
            0x63, 0x00, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00,
            0x01, 0x00, 0x00, 0x01, 0x13, 0x00, 0x00, 0x00, 0x21, 0x00, 0x00, 0x00, 0x28, 0x69,
            0x69, 0x6e, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x1a, 0x69,
            0x6e, 0x66, 0x65, 0x02, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x61, 0x76, 0x30,
            0x31, 0x43, 0x6f, 0x6c, 0x6f, 0x72, 0x00, 0x00, 0x00, 0x00, 0x6a, 0x69, 0x70, 0x72,
            0x70, 0x00, 0x00, 0x00, 0x4b, 0x69, 0x70, 0x63, 0x6f, 0x00, 0x00, 0x00, 0x14, 0x69,
            0x73, 0x70, 0x65, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
            0x04, 0x00, 0x00, 0x00, 0x10, 0x70, 0x69, 0x78, 0x69, 0x00, 0x00, 0x00, 0x00, 0x03,
            0x08, 0x08, 0x08, 0x00, 0x00, 0x00, 0x0c, 0x61, 0x76, 0x31, 0x43, 0x81, 0x20, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x13, 0x63, 0x6f, 0x6c, 0x72, 0x6e, 0x63, 0x6c, 0x78, 0x00,
            0x01, 0x00, 0x02, 0x00, 0x06, 0x80, 0x00, 0x00, 0x00, 0x17, 0x69, 0x70, 0x6d, 0x61,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x04, 0x01, 0x02, 0x83,
            0x04, 0x00, 0x00, 0x00, 0x29, 0x6d, 0x64, 0x61, 0x74, 0x12, 0x00, 0x0a, 0x08, 0x38,
            0x08, 0x7e, 0xc2, 0x02, 0x04, 0x0d, 0x20, 0x32, 0x13, 0x10, 0x00, 0x00, 0x46, 0x67,
            0xad, 0x1c, 0x95, 0xb3, 0xae, 0xb6, 0x41, 0x97, 0xc8, 0x3d, 0x67, 0xb5, 0xbc, 0x40,
        ];
        let image = decode(RED).expect("AVIF decodes");
        assert_eq!(image.dimensions(), (8, 4));
        let [r, g, b, a] = image.get_pixel(3, 2).0;
        assert!(
            r.abs_diff(200) < 6 && g.abs_diff(40) < 6 && b.abs_diff(40) < 6 && a == 255,
            "{r} {g} {b} {a}"
        );
    }

    #[test]
    fn picture_sources_match_media_and_type() {
        let doc = crate::parser::parse(
            b"<picture><source type=image/jxl srcset=a.jxl><source media='(max-width: 500px)' srcset=small.jpg>\
              <source srcset='big.webp 1x'><img src=fallback.jpg></picture>",
        )
        .unwrap();
        let img = doc.find_element("img").unwrap();
        let e = DomElement::new(&doc, img).unwrap();
        let device = aero_style::Device {
            viewport_width: 1000.,
            ..aero_style::Device::default()
        };
        assert_eq!(
            select_image_source(&doc, img, e, &device).as_deref(),
            Some("big.webp")
        );
    }

    #[test]
    fn shadow_tree_images_load() {
        let doc = crate::parser::parse(
            b"<div id=host><template shadowrootmode=closed><img src='data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAADCAYAAAC56t6BAAAAEUlEQVR4nGP4z8DwH4QZMBgAoXkL9U3EmgcAAAAASUVORK5CYII='></template></div>",
        )
        .unwrap();
        let host = doc.get_element_by_id("host").unwrap();
        let root = doc.shadow_root(host).unwrap();
        let img = doc.children(root).next().unwrap();
        let cache = load_document_images(&doc, &mut Subresources::none());
        let image = cache
            .by_node
            .get(&img)
            .expect("the shadow tree image loads");
        assert_eq!((image.width, image.height), (2, 3));
    }
}
