//! Versioned, length-delimited messages for the first browser/renderer boundary.
//! Process separation here is crash isolation, not yet an OS security sandbox.
use crate::{parser, render};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    io::{Cursor, Read, Write},
    time::Instant,
};

pub const VERSION: u32 = 1;
pub const MAX_MESSAGE: usize = 96 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct RenderRequest {
    pub version: u32,
    pub request_id: u64,
    #[serde(with = "base64_vec")]
    pub html: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub scroll_y: f32,
    /// The document URL; relative subresource URLs resolve against it.
    #[serde(default)]
    pub url: Option<String>,
    /// Subresources the browser fetched on the renderer's behalf (see `Frame::missing_resources`).
    #[serde(default)]
    pub resources: Vec<Resource>,
    /// When resources are still missing, stop after discovering them (no layout or paint);
    /// the browser fetches them and asks again.
    #[serde(default)]
    pub discovery_only: bool,
    /// Include expensive computed-style diagnostics only when requested.
    #[serde(default)]
    pub diagnostics: bool,
}

/// A subresource answered by the browser process. The renderer never reads files or the network itself.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Resource {
    pub url: String,
    /// `None` when the browser refused or failed to load it. Base64 on the wire.
    #[serde(with = "base64_bytes")]
    pub bytes: Option<Vec<u8>>,
}

/// Compact JSON encoding for binary payloads (JSON arrays of numbers are ~4x larger).
pub(crate) mod base64_bytes {
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match bytes {
            Some(b) => s.serialize_some(&base64::engine::general_purpose::STANDARD.encode(b)),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        Option::<String>::deserialize(d)?
            .map(|text| {
                base64::engine::general_purpose::STANDARD
                    .decode(text)
                    .map_err(serde::de::Error::custom)
            })
            .transpose()
    }
}

/// Base64 on the wire for a required binary payload.
pub(crate) mod base64_vec {
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD
            .decode(text)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Timings {
    pub parse_us: u64,
    /// Style resolution (included in `layout_us`).
    #[serde(default)]
    pub style_us: u64,
    pub layout_us: u64,
    pub raster_us: u64,
    pub encode_us: u64,
    pub nodes: usize,
    pub display_items: usize,
}

#[derive(Serialize, Deserialize)]
pub struct Frame {
    /// Base64 on the wire.
    #[serde(with = "base64_vec")]
    pub png: Vec<u8>,
    pub dom: String,
    /// Computed-style dump (non-initial values) and stylesheet diagnostics.
    #[serde(default)]
    pub styles: String,
    pub display_list: render::DisplayList,
    pub timings: Timings,
    pub parse_errors: Vec<String>,
    /// Absolute URLs the page needs that were not in `RenderRequest::resources`.
    #[serde(default)]
    pub missing_resources: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct RenderResponse {
    pub version: u32,
    pub request_id: u64,
    pub result: Result<Frame, String>,
}

pub fn write_message<T: Serialize>(writer: &mut impl Write, message: &T) -> Result<()> {
    let bytes = serde_json::to_vec(message)?;
    anyhow::ensure!(bytes.len() <= MAX_MESSAGE, "IPC message exceeds limit");
    writer.write_all(&(bytes.len() as u32).to_le_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

pub fn read_message<T: DeserializeOwned>(reader: &mut impl Read) -> Result<T> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header).context("read IPC header")?;
    let size = u32::from_le_bytes(header) as usize;
    anyhow::ensure!(size <= MAX_MESSAGE, "IPC message exceeds limit");
    let mut bytes = vec![0; size];
    reader
        .read_exact(&mut bytes)
        .context("truncated IPC payload")?;
    serde_json::from_slice(&bytes).context("invalid IPC payload")
}

pub fn render_request(request: RenderRequest) -> RenderResponse {
    let result = render_frame(&request).map_err(|e| format!("{e:#}"));
    RenderResponse {
        version: VERSION,
        request_id: request.request_id,
        result,
    }
}

pub(crate) fn validate_request(request: &RenderRequest) -> Result<()> {
    anyhow::ensure!(request.version == VERSION, "unsupported protocol version");
    anyhow::ensure!(
        (64..=4096).contains(&request.width) && (1..=4096).contains(&request.height),
        "invalid viewport dimensions"
    );
    anyhow::ensure!(
        request.scroll_y.is_finite() && request.scroll_y >= 0.,
        "invalid scroll offset"
    );
    Ok(())
}

fn render_frame(request: &RenderRequest) -> Result<Frame> {
    validate_request(request)?;
    let start = Instant::now();
    let doc = parser::parse(&request.html)?;
    let parse_us = start.elapsed().as_micros() as u64;
    let mut frame = render_document_frame(&doc, request)?;
    frame.timings.parse_us = parse_us;
    Ok(frame)
}

/// Native style/resource/layout output shared by frame paint and synchronous
/// script observations. The borrow ends before an observation enters the cache.
pub(crate) struct PreparedLayout<'a> {
    pub display_list: render::DisplayList,
    pub styled: Option<crate::style::StyledDocument<'a>>,
    pub missing_resources: Vec<String>,
    pub style_us: u64,
    pub layout_us: u64,
    pub discovery_skipped: bool,
    /// The document's cascade has `@container` rules: its final styles
    /// (`styled`, restyled with container sizes) depend on layout.
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    pub container_rules: bool,
}

pub(crate) fn prepare_document_layout<'a>(
    doc: &'a crate::dom::Document,
    request: &RenderRequest,
) -> Result<PreparedLayout<'a>> {
    validate_request(request)?;
    prepare_layout(
        doc,
        request.width,
        request.height,
        request.url.as_deref(),
        &request.resources,
        request.discovery_only,
    )
}

/// `render::load_web_fonts`, without its walk over every text node and
/// computed style when the document has no `@font-face` rule: it then has no
/// web faces, and the faces are cleared only when another document set some
/// since, so the face resolution cache (keyed on the faces' generation)
/// stays warm across the layouts of one document.
fn load_web_fonts(
    doc: &crate::dom::Document,
    styled: &crate::style::StyledDocument<'_>,
    resources: &mut crate::subresource::Subresources<'_>,
) {
    thread_local! {
        /// The web faces generation right after they were last cleared here.
        static CLEARED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    }
    if !styled.font_faces.is_empty() {
        render::load_web_fonts(doc, styled, resources);
        return;
    }
    let generation = render::text::web_faces_generation();
    if CLEARED.get() != Some(generation) {
        render::text::set_web_faces(Vec::new());
        CLEARED.set(Some(render::text::web_faces_generation()));
    }
}

fn observation_device(width: u32, height: u32) -> Result<aero_style::Device> {
    anyhow::ensure!(
        (64..=4096).contains(&width) && (1..=4096).contains(&height),
        "invalid viewport dimensions"
    );
    Ok(aero_style::Device {
        viewport_width: width as f32,
        viewport_height: height as f32,
        ..aero_style::Device::default()
    })
}

/// The first cascade of `prepare_layout` alone, for observations that need
/// no box metrics: no image, font or CSS image discovery, layout or paint.
/// These are the final styles unless `has_container_rules` (container
/// queries restyle with sizes measured by layout).
#[cfg(feature = "script")]
pub(crate) fn prepare_styles<'a>(
    doc: &'a crate::dom::Document,
    width: u32,
    height: u32,
    url: Option<&str>,
    approved: &[Resource],
    previous: Option<&KeptLayout>,
) -> Result<Option<crate::style::StyledDocument<'a>>> {
    let device = observation_device(width, height)?;
    let mut resources = crate::subresource::Subresources::new(url, approved);
    let prior = previous
        .filter(|kept| kept.inputs.0 == doc.root)
        .and_then(|kept| kept.styles.as_ref());
    Ok(
        crate::style::style_document_kept(doc, device, &mut resources, prior, false)
            .map(|(styled, _)| styled),
    )
}

/// Borrow approved bytes for an observation instead of cloning the resource
/// snapshot each time a mutation forces layout. This never calls a host loader.
pub(crate) fn prepare_layout<'a>(
    doc: &'a crate::dom::Document,
    width: u32,
    height: u32,
    url: Option<&str>,
    approved: &[Resource],
    discovery_only: bool,
) -> Result<PreparedLayout<'a>> {
    prepare_layout_kept(
        doc,
        width,
        height,
        url,
        approved,
        discovery_only,
        true,
        None,
    )
    .map(|(prepared, _)| prepared)
}

type CachedCssImages = (
    u64,
    std::sync::Arc<aero_style::FxHashMap<String, std::sync::Arc<render::ImageData>>>,
);

/// A document's layout results kept for its next observation (see
/// `render::LayoutMemo`), with the inputs they hold for.
#[cfg_attr(not(feature = "script"), allow(dead_code))]
pub(crate) struct KeptLayout {
    /// `None` when the layout restyled for changed query container sizes.
    memo: Option<std::sync::Arc<render::LayoutMemo>>,
    /// The cascade's styles (`None` when they may not be reused).
    styles: Option<crate::style::StylePrior>,
    doc_images: Option<render::DocImagesMemo>,
    css_images: Option<CachedCssImages>,
    svgs: Option<render::SvgMemo>,
    web_fonts: Option<render::WebFontsMemo>,
    /// (document root, width, height, resource generation, web face generation).
    inputs: (crate::dom::NodeId, u32, u32, u64, u64),
    /// Whether `memo` was built with full paint images/SVGs (`for_paint = true`).
    for_paint: bool,
}

#[cfg(feature = "script")]
impl KeptLayout {
    pub(crate) fn style_prior(&self) -> Option<&crate::style::StylePrior> {
        self.styles.as_ref()
    }
    pub(crate) fn has_interaction_cursor_rules(&self) -> bool {
        self.styles
            .as_ref()
            .is_none_or(crate::style::StylePrior::has_interaction_cursor_rules)
    }
}

/// `AERO_LAYOUT_TIMINGS` set: each layout prints its phase times on stderr.
fn phase_timings() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("AERO_LAYOUT_TIMINGS").is_some();
        aero_style::cascade::STYLE_STATS_ON.store(on, std::sync::atomic::Ordering::Relaxed);
        on
    })
}

/// `prepare_layout` that, given `keep` (the previous kept layout, if any, and
/// the view's resource generation), replays the unchanged parts of the
/// previous layout when it was made under the same inputs and returns this
/// layout's results to keep.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_layout_kept<'a>(
    doc: &'a crate::dom::Document,
    width: u32,
    height: u32,
    url: Option<&str>,
    approved: &[Resource],
    discovery_only: bool,
    for_paint: bool,
    keep: Option<(Option<&KeptLayout>, u64)>,
) -> Result<(PreparedLayout<'a>, Option<KeptLayout>)> {
    let device = observation_device(width, height)?;
    let start = Instant::now();
    phase_timings();
    let mut resources = crate::subresource::Subresources::new(url, approved);
    let prior = keep
        .and_then(|(kept, _)| kept)
        .filter(|kept| kept.inputs.0 == doc.root)
        .and_then(|kept| kept.styles.as_ref());
    let (mut styled, kept_styles) =
        match crate::style::style_document_kept(doc, device, &mut resources, prior, keep.is_some())
        {
            Some((styled, kept)) => (Some(styled), kept),
            None => (None, None),
        };
    let cascade_us = start.elapsed().as_micros() as u64;
    let container_rules = styled
        .as_ref()
        .is_some_and(|styled| styled.has_container_rules);
    let prior_kept = keep
        .and_then(|(kept, _)| kept)
        .filter(|kept| kept.inputs.0 == doc.root);
    let t_img0 = std::time::Instant::now();
    let (mut images, kept_doc_images) = render::load_document_images_kept(
        doc,
        &mut resources,
        width as f32,
        prior_kept.and_then(|kept| kept.doc_images.as_ref()),
        keep.is_some(),
    );
    let t_doc_img = t_img0.elapsed().as_micros() as u64;
    let mut kept_svgs = None;
    let mut kept_css_images = None;
    let mut kept_web_fonts = None;
    let mut t_fonts = 0u64;
    let mut t_css_img = 0u64;
    let mut t_svg = 0u64;
    if let Some(styled) = &styled {
        let tf0 = std::time::Instant::now();
        if !styled.font_faces.is_empty() {
            if let Some((_, res_gen)) = keep {
                let prior_fonts = prior_kept.and_then(|k| k.web_fonts.as_ref());
                kept_web_fonts = Some(render::load_web_fonts_kept(
                    doc,
                    styled,
                    &mut resources,
                    res_gen,
                    prior_fonts,
                ));
            } else {
                load_web_fonts(doc, styled, &mut resources);
            }
        } else {
            load_web_fonts(doc, styled, &mut resources);
        }
        t_fonts = tf0.elapsed().as_micros() as u64;
        if for_paint {
            let tc0 = std::time::Instant::now();
            let mut css_seeded = false;
            if let Some((_, res_gen)) = keep
                && let Some((css_gen, prior_urls)) = prior_kept.and_then(|k| k.css_images.as_ref())
                && *css_gen == res_gen
            {
                images.seed_urls(prior_urls);
                css_seeded = true;
            }
            render::load_css_images_kept(&mut images, doc, styled, &mut resources, css_seeded);
            if let Some((_, res_gen)) = keep {
                kept_css_images = Some((res_gen, images.clone_urls()));
            }
            t_css_img = tc0.elapsed().as_micros() as u64;
            let ts0 = std::time::Instant::now();
            let prior = prior_kept.and_then(|kept| kept.svgs.as_ref());
            kept_svgs = Some(render::load_inline_svgs_kept(
                &mut images,
                doc,
                styled,
                prior,
            ));
            t_svg = ts0.elapsed().as_micros() as u64;
        } else {
            // Non-paint geometry observation: skip CSS background images and
            // SVG XML serialization; layout only needs `<svg>` intrinsic sizes.
            kept_css_images = prior_kept.and_then(|k| k.css_images.clone());
            kept_svgs = prior_kept.and_then(|k| k.svgs.clone());
            let ts0 = std::time::Instant::now();
            render::load_inline_svg_sizes(&mut images, doc);
            t_svg = ts0.elapsed().as_micros() as u64;
        }
    }
    let style_us = start.elapsed().as_micros() as u64;
    let missing_resources = resources.into_missing();
    if discovery_only && !missing_resources.is_empty() {
        // Intermediate round: the browser will supply these and ask again.
        return Ok((
            PreparedLayout {
                display_list: render::DisplayList {
                    items: Vec::new(),
                    boxes: Vec::new(),
                    content_height: 0.,
                    width,
                    images: Vec::new(),
                },
                styled,
                missing_resources,
                style_us,
                layout_us: 0,
                discovery_skipped: true,
                container_rules,
            },
            None,
        ));
    }

    let mut next_kept = None;
    let mut display_list = if let Some(current) = &styled {
        let faces = render::text::web_faces_generation();
        let inputs = |resources| (doc.root, width, height, resources, faces);
        let memo = keep
            .and_then(|(kept, resources)| {
                kept.filter(|kept| {
                    if kept.inputs.0 != doc.root
                        || kept.inputs.1 != width
                        || kept.inputs.2 != height
                        || kept.inputs.4 != faces
                        || (for_paint && !kept.for_paint)
                    {
                        return false;
                    }
                    if kept.inputs.3 == resources {
                        return true;
                    }
                    // Unrelated subresources (scripts, XHRs, fonts, etc.) bump
                    // `res_gen`. Keep the layout memo when no untouched node's
                    // decoded image changed.
                    let Some(memo) = kept.memo.as_ref() else {
                        return false;
                    };
                    let since = memo.version();
                    let doc_ok = match (&kept.doc_images, &kept_doc_images) {
                        (Some(a), Some(b)) => a.unchanged_since(b, doc, since),
                        (None, None) => true,
                        _ => false,
                    };
                    if !doc_ok {
                        return false;
                    }
                    if for_paint {
                        let css_ok = match (&kept.css_images, &kept_css_images) {
                            (Some((_, a)), Some((_, b))) => {
                                std::sync::Arc::ptr_eq(a, b)
                                    || (a.len() == b.len()
                                        && a.iter().all(|(k, v)| {
                                            b.get(k).is_some_and(|o| std::sync::Arc::ptr_eq(v, o))
                                        }))
                            }
                            (None, None) => true,
                            _ => false,
                        };
                        if !css_ok {
                            return false;
                        }
                        let svg_ok = match (&kept.svgs, &kept_svgs) {
                            (Some(a), Some(b)) => a.unchanged_since(b, doc, since),
                            (None, None) => true,
                            _ => false,
                        };
                        if !svg_ok {
                            return false;
                        }
                    }
                    true
                })
            })
            .and_then(|kept| kept.memo.clone());
        let (list, restyled, memo, measured) = render::layout_document_memo(
            doc,
            current,
            width,
            height,
            &images,
            memo,
            keep.is_some(),
        )?;
        if let Some((_, resources)) = keep {
            // The next cascade styles query containers at the sizes measured now.
            let mut kept_styles = kept_styles;
            if let (Some(kept), Some(measured)) = (&mut kept_styles, measured) {
                if let Some(restyled_doc) = &restyled {
                    kept.update_after_container_restyle(doc, restyled_doc, measured);
                } else {
                    kept.set_measured(measured);
                }
            }
            next_kept = Some(KeptLayout {
                memo: memo.map(std::sync::Arc::new),
                styles: kept_styles,
                doc_images: kept_doc_images,
                css_images: kept_css_images,
                svgs: kept_svgs,
                web_fonts: kept_web_fonts,
                inputs: inputs(resources),
                for_paint,
            });
        }
        if let Some(restyled) = restyled {
            styled = Some(restyled);
        }
        list
    } else {
        render::layout_viewport(doc, width, height)?
    };
    // Native input targets elements. Resolve text-fragment hits while we have
    // the DOM, so replacing a button's text does not invalidate queued input
    // against the same still-connected element in the browser's painted frame.
    // A kept layout's items still hold groups: its observer resolves them
    // when it expands them (`render::flatten_kept_list`).
    if keep.is_none() {
        render::resolve_hit_regions(doc, &mut display_list.items);
    }
    let layout_us = start.elapsed().as_micros() as u64;
    if phase_timings() {
        let stats = aero_style::cascade::STYLE_STATS
            .each_ref()
            .map(|n| n.swap(0, std::sync::atomic::Ordering::Relaxed));
        eprintln!(
            "aero-layout nodes {} cascade {cascade_us}us images+svg {}us (doc={t_doc_img} font={t_fonts} css={t_css_img} svg={t_svg} paint={for_paint}) layout {}us items {} styles reused/shared/cascaded/rule-hits {:?}",
            doc.len(),
            style_us - cascade_us,
            layout_us - style_us,
            display_list.items.len(),
            stats
        );
    }
    if std::env::var_os("AERO_TRACE").is_some() {
        use std::sync::atomic::Ordering::Relaxed;
        eprintln!(
            "block calls: {} shape: {} calls, {} misses",
            render::layout_block_calls(),
            render::text::SHAPE_CALLS.load(Relaxed),
            render::text::SHAPE_MISSES.load(Relaxed),
        );
    }
    Ok((
        PreparedLayout {
            display_list,
            styled,
            missing_resources,
            style_us,
            layout_us,
            discovery_skipped: false,
            container_rules,
        },
        next_kept,
    ))
}

/// Render an existing DOM without reparsing or reexecuting scripts.
/// Resource discovery can call this repeatedly with the same document.
pub fn render_document_frame(doc: &crate::dom::Document, request: &RenderRequest) -> Result<Frame> {
    render_document_frame_with(doc, request, &mut |_| {})
}

/// As `render_document_frame`; `compose` adds paint (e.g. iframe documents)
/// to the laid-out display list before it is rasterized.
pub(crate) fn render_document_frame_with(
    doc: &crate::dom::Document,
    request: &RenderRequest,
    compose: &mut dyn FnMut(&mut render::DisplayList),
) -> Result<Frame> {
    let PreparedLayout {
        mut display_list,
        styled,
        missing_resources,
        style_us,
        mut layout_us,
        discovery_skipped,
        ..
    } = prepare_document_layout(doc, request)?;
    let parse_us = 0;
    if discovery_skipped {
        return Ok(Frame {
            png: Vec::new(),
            dom: String::new(),
            styles: String::new(),
            display_list,
            timings: Timings {
                parse_us,
                style_us,
                layout_us: 0,
                raster_us: 0,
                encode_us: 0,
                nodes: doc.len(),
                display_items: 0,
            },
            parse_errors: Vec::new(),
            missing_resources,
        });
    }
    compose(&mut display_list);
    let diagnostics_start = Instant::now();
    let styles = styled
        .as_ref()
        .filter(|_| request.diagnostics)
        .map(|styled| crate::style::dump_styles(doc, styled))
        .unwrap_or_default();
    layout_us += diagnostics_start.elapsed().as_micros() as u64;
    let start = Instant::now();
    let image = render::rasterize(&display_list, request.height, request.scroll_y)?;
    let raster_us = start.elapsed().as_micros() as u64;
    let start = Instant::now();
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png)?;
    let encode_us = start.elapsed().as_micros() as u64;
    let timings = Timings {
        parse_us,
        style_us,
        layout_us,
        raster_us,
        encode_us,
        nodes: doc.len(),
        display_items: display_list.items.len(),
    };
    Ok(Frame {
        png: png.into_inner(),
        dom: doc.dump(),
        styles,
        display_list,
        timings,
        parse_errors: doc.parse_errors.clone(),
        missing_resources,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout_preparation_matches_frame_geometry_and_keeps_discovery_frames_empty() {
        let document = parser::parse(
            br#"<!doctype html><link rel=stylesheet href=site.css><div id=box></div>"#,
        )
        .unwrap();
        let mut request = RenderRequest {
            version: VERSION,
            request_id: 1,
            html: Vec::new(),
            width: 320,
            height: 200,
            scroll_y: 0.,
            url: Some("file:///test/index.html".into()),
            resources: Vec::new(),
            discovery_only: true,
            diagnostics: true,
        };
        let prepared = prepare_document_layout(&document, &request).unwrap();
        assert!(prepared.discovery_skipped);
        assert!(prepared.display_list.boxes.is_empty());
        assert_eq!(prepared.missing_resources, ["file:///test/site.css"]);
        let frame = render_document_frame(&document, &request).unwrap();
        assert!(frame.png.is_empty() && frame.dom.is_empty() && frame.styles.is_empty());
        assert_eq!(frame.timings.layout_us, 0);
        request.resources.push(Resource {
            url: "file:///test/site.css".into(),
            bytes: Some(b"body{margin:0} #box{width:77px;height:20px}".to_vec()),
        });
        let prepared = prepare_document_layout(&document, &request).unwrap();
        assert!(!prepared.discovery_skipped);
        assert!(prepared.missing_resources.is_empty());
        let node = document.get_element_by_id("box").unwrap();
        let geometry = prepared.display_list.box_rects(node, None, 0., 200.);
        let frame = render_document_frame(&document, &request).unwrap();
        assert_eq!(geometry, frame.display_list.box_rects(node, None, 0., 200.));
        assert_eq!(geometry[0].width, 77.);
        assert!(!frame.png.is_empty());
        assert!(frame.styles.contains("width: 77px"));
    }

    #[test]
    fn truncated_and_oversized_messages_fail() {
        assert!(read_message::<RenderRequest>(&mut Cursor::new([255; 4])).is_err());
        assert!(read_message::<RenderRequest>(&mut Cursor::new([10, 0, 0, 0, b'{'])).is_err());
    }
    #[test]
    fn inline_svg_renders_at_its_used_size() {
        let html = br#"<style>body{margin:0} svg{width:96px}</style><svg viewBox="0 0 100 50"><rect width="100" height="50" fill="red"/></svg>"#;
        let request = RenderRequest {
            version: VERSION,
            request_id: 1,
            html: html.to_vec(),
            width: 200,
            height: 100,
            scroll_y: 0.,
            url: None,
            resources: Vec::new(),
            discovery_only: false,
            diagnostics: false,
        };
        let frame = render_request(request).result.unwrap();
        let rects: Vec<_> = frame
            .display_list
            .items
            .iter()
            .filter_map(|i| match i {
                render::DisplayItem::Image { rect, .. } => Some((rect.width, rect.height)),
                _ => None,
            })
            .collect();
        assert_eq!(rects, [(96., 48.)]);
        let png = image::load_from_memory(&frame.png).unwrap().into_rgba8();
        assert_eq!(png.get_pixel(40, 20).0, [255, 0, 0, 255]);
    }

    #[test]
    fn wrong_version_and_bad_viewport_produce_errors() {
        let request = RenderRequest {
            version: 999,
            request_id: 7,
            html: vec![],
            width: 800,
            height: 600,
            scroll_y: 0.,
            url: None,
            resources: Vec::new(),
            discovery_only: false,
            diagnostics: false,
        };
        let response = render_request(request);
        assert_eq!(response.request_id, 7);
        assert!(response.result.is_err());
        let request = RenderRequest {
            version: VERSION,
            request_id: 8,
            html: vec![],
            width: u32::MAX,
            height: 600,
            scroll_y: 0.,
            url: None,
            resources: Vec::new(),
            discovery_only: false,
            diagnostics: false,
        };
        assert!(render_request(request).result.is_err());
    }
}
