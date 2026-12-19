//! Text shaping and font fallback. Bundled DejaVu faces come first; characters
//! they lack fall back to installed system fonts chosen by script (Noto first).
//! Shaped runs are cached so layout measurement and painting agree.
use super::Face;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// Index into the font registry: bundled faces use their `Face` discriminant.
pub type FontId = u16;

pub struct LoadedFont {
    shaper: rustybuzz::Face<'static>,
    units_per_em: f32,
    /// The font file, for loading variation instances.
    data: &'static [u8],
    index: u32,
    /// Bit `b` is set when the font has a glyph for ASCII byte `b` (computed on
    /// first use; whitespace and controls never need one).
    ascii_coverage: OnceLock<u128>,
    /// The same for the Latin and punctuation blocks of [`COMMON_BLOCKS`].
    common_coverage: OnceLock<Box<[u64]>>,
}

/// A rasterized glyph: coverage rows relative to the pen position on the baseline.
pub struct GlyphBitmap {
    pub left: i32,
    /// Offset of the first row from the baseline (negative is above).
    pub top: i32,
    pub width: usize,
    pub height: usize,
    pub coverage: Vec<u8>,
    /// A color glyph (emoji): premultiplied RGBA rows, painted as they are
    /// instead of in the text color; `coverage` is then its alpha.
    pub color: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glyph {
    pub font: FontId,
    pub id: u16,
    /// Pen position of the glyph origin relative to the run start.
    pub x: f32,
    /// Vertical offset (positive is up).
    pub y: f32,
}

#[derive(Debug)]
pub struct Shaped {
    pub width: f32,
    pub glyphs: Vec<Glyph>,
    /// Contains right-to-left text (used for bidi reordering of line fragments).
    pub rtl: bool,
}

const BUNDLED: [(Face, &[u8]); 12] = [
    (
        Face::Sans,
        include_bytes!("../../../../assets/fonts/DejaVuSans.ttf"),
    ),
    (
        Face::SansBold,
        include_bytes!("../../../../assets/fonts/DejaVuSans-Bold.ttf"),
    ),
    (
        Face::SansItalic,
        include_bytes!("../../../../assets/fonts/DejaVuSans-Oblique.ttf"),
    ),
    (
        Face::SansBoldItalic,
        include_bytes!("../../../../assets/fonts/DejaVuSans-BoldOblique.ttf"),
    ),
    (
        Face::Serif,
        include_bytes!("../../../../assets/fonts/DejaVuSerif.ttf"),
    ),
    (
        Face::SerifBold,
        include_bytes!("../../../../assets/fonts/DejaVuSerif-Bold.ttf"),
    ),
    (
        Face::SerifItalic,
        include_bytes!("../../../../assets/fonts/DejaVuSerif-Italic.ttf"),
    ),
    (
        Face::SerifBoldItalic,
        include_bytes!("../../../../assets/fonts/DejaVuSerif-BoldItalic.ttf"),
    ),
    (
        Face::Mono,
        include_bytes!("../../../../assets/fonts/DejaVuSansMono.ttf"),
    ),
    (
        Face::MonoBold,
        include_bytes!("../../../../assets/fonts/DejaVuSansMono-Bold.ttf"),
    ),
    (
        Face::MonoItalic,
        include_bytes!("../../../../assets/fonts/DejaVuSansMono-Oblique.ttf"),
    ),
    (
        Face::MonoBoldItalic,
        include_bytes!("../../../../assets/fonts/DejaVuSansMono-BoldOblique.ttf"),
    ),
];

/// A web font face available to the current document.
#[derive(Clone, Debug, PartialEq)]
pub struct WebFace {
    pub family: String,
    pub weight: (u16, u16),
    pub italic: bool,
    pub unicode_range: Vec<(u32, u32)>,
    pub id: FontId,
}

impl WebFace {
    fn covers_basic_latin(&self) -> bool {
        self.unicode_range.is_empty()
            || self
                .unicode_range
                .iter()
                .any(|(a, b)| *a <= 0x61 && *b >= 0x7A)
    }
}

/// Other web faces of the same family and style as `id` (unicode-range subsets), for
/// fallback. For a variation instance, the siblings' instances at the same weight.
fn web_siblings(registry: &mut Registry, id: FontId) -> Vec<FontId> {
    let (base, weight) = match registry.instance_of.get(&id) {
        Some(&(base, weight)) => (base, Some(weight)),
        None => (id, None),
    };
    let siblings: Vec<FontId> = WEB_FACES.with(|w| {
        let faces = w.borrow();
        let Some(face) = faces.iter().find(|f| f.id == base) else {
            return Vec::new();
        };
        faces
            .iter()
            .filter(|f| {
                f.id != base
                    && f.family.eq_ignore_ascii_case(&face.family)
                    && f.italic == face.italic
                    && f.weight == face.weight
            })
            .map(|f| f.id)
            .collect()
    });
    match weight {
        Some(weight) => siblings
            .into_iter()
            .map(|s| registry.instance(s, weight).unwrap_or(s))
            .collect(),
        None => siblings,
    }
}

thread_local! {
    /// `@font-face` faces of the document being rendered on this thread.
    static WEB_FACES: std::cell::RefCell<Vec<WebFace>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Face sets seen by `set_web_faces`, with their generations (most recent last).
const KNOWN_FACE_SETS: usize = 16;

/// Replaces the current document's web fonts. Documents laid out in turn (a
/// page and its frames) swap their sets back and forth: a set seen before gets
/// its generation back, so caches and kept layouts keyed on it stay valid.
pub fn set_web_faces(faces: Vec<WebFace>) {
    if WEB_FACES.with(|w| *w.borrow() == faces) {
        return;
    }
    let generation = if faces.is_empty() {
        0
    } else {
        KNOWN_SETS.with(|known| {
            let mut known = known.borrow_mut();
            if let Some(i) = known.iter().position(|(set, _)| *set == faces) {
                let entry = known.remove(i);
                let generation = entry.1;
                known.push(entry);
                generation
            } else {
                let generation = NEXT_GENERATION.with(|n| {
                    n.set(n.get() + 1);
                    n.get()
                });
                if known.len() >= KNOWN_FACE_SETS {
                    known.remove(0);
                }
                known.push((faces.clone(), generation));
                generation
            }
        })
    };
    WEB_FACES.with(|w| *w.borrow_mut() = faces);
    WEB_FACES_GENERATION.with(|g| g.set(generation));
}

thread_local! {
    static WEB_FACES_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static NEXT_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static KNOWN_SETS: std::cell::RefCell<Vec<(Vec<WebFace>, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Identifies the current set of web faces (equal sets, equal generations),
/// for caches of family resolution.
pub fn web_faces_generation() -> u64 {
    WEB_FACES_GENERATION.with(|g| g.get())
}

/// CSS Fonts §5.2 (simplified): match family, prefer the requested style, then the closest weight.
pub fn web_face(family: &str, weight: u16, italic: bool) -> Option<FontId> {
    WEB_FACES.with(|w| {
        let faces = w.borrow();
        faces
            .iter()
            .filter(|f| f.family.eq_ignore_ascii_case(family))
            .min_by_key(|f| {
                let style_penalty = if f.italic == italic { 0 } else { 10_000 };
                let distance = if weight < f.weight.0 {
                    f.weight.0 - weight
                } else {
                    weight.saturating_sub(f.weight.1)
                };
                // Prefer the subset with Latin letters as the primary face.
                let subset_penalty = if f.covers_basic_latin() { 0 } else { 1 };
                style_penalty + u32::from(distance) * 2 + subset_penalty
            })
            // A variable font is used at the requested weight clamped to the
            // face's `font-weight` (CSS Fonts 4 §5.2), a single value included:
            // Google Fonts serves one variable file for every weight it lists.
            // Static fonts have no `wght` axis and stay as they are.
            .map(|f| variation_instance(f.id, weight.clamp(f.weight.0, f.weight.1)))
    })
}

/// The instance of variable font `base` at weight `weight` (`wght` axis), registered
/// as its own font; `base` itself when the font has no weight axis.
pub fn variation_instance(base: FontId, weight: u16) -> FontId {
    registry()
        .lock()
        .ok()
        .and_then(|mut r| r.instance(base, weight))
        .unwrap_or(base)
}

/// CSS Fonts 4 §5.2 font matching among one family's faces given as (id, weight, italic):
/// the requested style first, then the weight search order for the desired weight.
fn pick_face<T: Copy>(faces: &[(T, u16, bool)], weight: u16, italic: bool) -> Option<T> {
    let styled: Vec<&(T, u16, bool)> = if faces.iter().any(|f| f.2 == italic) {
        faces.iter().filter(|f| f.2 == italic).collect()
    } else {
        faces.iter().collect()
    };
    // (group, distance): lower groups are tried first.
    let rank = |w: u16| -> (u8, u16) {
        if w == weight {
            (0, 0)
        } else if (400..=500).contains(&weight) {
            // Heavier up to 500, then lighter, then heavier than 500.
            if w > weight && w <= 500 {
                (1, w - weight)
            } else if w < weight {
                (2, weight - w)
            } else {
                (3, w - weight)
            }
        } else if weight < 400 {
            if w < weight {
                (1, weight - w)
            } else {
                (2, w - weight)
            }
        } else if w > weight {
            (1, w - weight)
        } else {
            (2, weight - w)
        }
    };
    styled.into_iter().min_by_key(|f| rank(f.1)).map(|f| f.0)
}

/// Whether a font's GSUB table has the OpenType feature `tag` (e.g. `b"smcp"`).
pub fn has_gsub_feature(id: FontId, tag: &[u8; 4]) -> bool {
    let tag = ttf_parser::Tag::from_bytes(tag);
    font(id)
        .shaper
        .tables()
        .gsub
        .is_some_and(|gsub| gsub.features.into_iter().any(|f| f.tag == tag))
}

/// An installed font of the CSS family `family` (exact family-name match, as browsers
/// accept installed fonts), loaded into the registry. Used for named families and the
/// generic families' default fonts.
pub fn system_face(family: &str, weight: u16, italic: bool) -> Option<FontId> {
    if !system_fonts_enabled() {
        return None;
    }
    registry()
        .lock()
        .expect("font registry")
        .named_face(family, weight, italic)
}

/// Default installed families for the generic families, in order of preference: the
/// fonts Chrome on Linux uses by default, then common metric-compatible or free ones.
pub fn generic_families(generic: &str) -> &'static [&'static str] {
    match generic {
        "serif" => &["Times New Roman", "Liberation Serif", "Tinos", "Noto Serif"],
        "sans-serif" => &["Arial", "Liberation Sans", "Arimo", "Noto Sans"],
        // Chrome on Linux resolves `system-ui` through fontconfig's default sans font,
        // not its `sans-serif` setting.
        "system-ui" => &["Noto Sans", "DejaVu Sans", "Liberation Sans", "Arimo"],
        "monospace" => &[
            "Noto Sans Mono",
            "DejaVu Sans Mono",
            "Liberation Mono",
            "Cousine",
        ],
        _ => &[],
    }
}

/// Whether installed fonts are used for CSS families. Off for unit tests (their expected
/// metrics come from the bundled DejaVu faces) and when `AERO_BUNDLED_FONTS_ONLY` is set.
fn system_fonts_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| !cfg!(test) && std::env::var_os("AERO_BUNDLED_FONTS_ONLY").is_none())
}

/// Decodes WOFF2/WOFF/TrueType/OpenType data and registers it; returns its font id.
pub fn register_font_data(bytes: &[u8]) -> Option<FontId> {
    register_fonts_data(&[bytes])[0]
}

/// [`register_font_data`] for several fonts, decoding new ones on all cores. Ids are
/// assigned in input order.
pub fn register_fonts_data(inputs: &[&[u8]]) -> Vec<Option<FontId>> {
    /// Registered fonts by (hash, length) of their encoded data.
    type Loaded = HashMap<(u64, usize), FontId>;
    static BY_HASH: OnceLock<Mutex<Loaded>> = OnceLock::new();
    let keys: Vec<(u64, usize)> = inputs
        .iter()
        .map(|bytes| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            bytes.hash(&mut h);
            (h.finish(), bytes.len())
        })
        .collect();
    let by_hash = BY_HASH.get_or_init(|| Mutex::new(HashMap::new()));
    let Ok(known) = by_hash.lock().map(|known| {
        keys.iter()
            .map(|k| known.get(k).copied())
            .collect::<Vec<_>>()
    }) else {
        return vec![None; inputs.len()];
    };
    let misses: Vec<usize> = (0..inputs.len())
        .filter(|&i| known[i].is_none() && !keys[..i].contains(&keys[i]))
        .collect();
    let decoded = super::parallel_map(&misses, |&i| {
        let sfnt = decode_font(inputs[i])?;
        load(Box::leak(sfnt.into_boxed_slice()), 0)
    });
    let (Ok(mut registry), Ok(mut by_hash)) = (registry().lock(), by_hash.lock()) else {
        return vec![None; inputs.len()];
    };
    for (&i, loaded) in misses.iter().zip(decoded) {
        if let Some(loaded) = loaded
            && let Ok(id) = FontId::try_from(registry.fonts.len())
        {
            registry.fonts.push(Some(loaded));
            by_hash.insert(keys[i], id);
        }
    }
    keys.iter().map(|k| by_hash.get(k).copied()).collect()
}

/// Converts web font containers to plain sfnt data (size-limited).
fn decode_font(bytes: &[u8]) -> Option<Vec<u8>> {
    const MAX: usize = 32 * 1024 * 1024;
    match bytes.get(..4)? {
        b"wOF2" => {
            let mut buf = bytes;
            woff2_patched::decode::convert_woff2_to_ttf(&mut buf)
                .ok()
                .filter(|v| v.len() <= MAX)
        }
        b"wOFF" => decode_woff1(bytes, MAX),
        [0, 1, 0, 0] | b"OTTO" | b"true" => Some(bytes.to_vec()),
        _ => None,
    }
}

/// WOFF 1.0: zlib-compressed tables rebuilt into an sfnt.
fn decode_woff1(bytes: &[u8], max: usize) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let be16 = |o: usize| -> Option<u16> {
        Some(u16::from_be_bytes(bytes.get(o..o + 2)?.try_into().ok()?))
    };
    let be32 = |o: usize| -> Option<u32> {
        Some(u32::from_be_bytes(bytes.get(o..o + 4)?.try_into().ok()?))
    };
    let flavor = be32(4)?;
    let num_tables = usize::from(be16(12)?);
    if num_tables == 0 || num_tables > 1000 {
        return None;
    }
    let mut tables = Vec::with_capacity(num_tables);
    for i in 0..num_tables {
        let entry = 44 + i * 20;
        let (tag, offset, comp, orig, checksum) = (
            be32(entry)?,
            be32(entry + 4)? as usize,
            be32(entry + 8)? as usize,
            be32(entry + 12)? as usize,
            be32(entry + 16)?,
        );
        if orig > max {
            return None;
        }
        let raw = bytes.get(offset..offset.checked_add(comp)?)?;
        let data = if comp < orig {
            let mut out = Vec::with_capacity(orig);
            flate2::read::ZlibDecoder::new(raw)
                .take(orig as u64)
                .read_to_end(&mut out)
                .ok()?;
            out
        } else {
            raw.to_vec()
        };
        tables.push((tag, checksum, data));
    }
    // sfnt header: version, numTables, searchRange, entrySelector, rangeShift.
    let mut out = Vec::new();
    let entry_selector = (num_tables as f32).log2().floor() as u16;
    let search_range = (1u16 << entry_selector) * 16;
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(num_tables as u16).to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&((num_tables as u16) * 16 - search_range).to_be_bytes());
    let mut offset = 12 + 16 * num_tables;
    let mut records = Vec::new();
    let mut body = Vec::new();
    for (tag, checksum, data) in &tables {
        records.extend_from_slice(&tag.to_be_bytes());
        records.extend_from_slice(&checksum.to_be_bytes());
        records.extend_from_slice(&(offset as u32).to_be_bytes());
        records.extend_from_slice(&(data.len() as u32).to_be_bytes());
        body.extend_from_slice(data);
        while body.len() % 4 != 0 {
            body.push(0);
        }
        offset = 12 + 16 * num_tables + body.len();
        if offset > max {
            return None;
        }
    }
    out.extend_from_slice(&records);
    out.extend_from_slice(&body);
    Some(out)
}

/// The bundled font files (for consumers such as the SVG rasterizer).
pub fn bundled_font_data() -> impl Iterator<Item = &'static [u8]> {
    BUNDLED.iter().map(|(_, data)| *data)
}

struct Registry {
    /// Bundled faces load on first use; system fallbacks are appended after them.
    fonts: Vec<Option<&'static LoadedFont>>,
    /// System font database, loaded on the first fallback lookup.
    db: Option<fontdb::Database>,
    /// Loaded system faces by fontdb id.
    by_db_id: aero_style::FxHashMap<fontdb::ID, FontId>,
    /// Fallback choice per (character, prefer serif); `None` means no installed font has it.
    coverage: aero_style::FxHashMap<(char, bool), Option<FontId>>,
    /// Whether the database holds all system fonts (not just preferred families).
    full_scan: bool,
    /// Installed faces chosen for (lowercase family, weight, italic).
    named: HashMap<(String, u16, bool), Option<FontId>>,
    /// Variation instances by (base font, weight), and the reverse mapping.
    instances: aero_style::FxHashMap<(FontId, u16), FontId>,
    instance_of: HashMap<FontId, (FontId, u16)>,
    /// The installed color emoji face, once looked up.
    emoji: Option<Option<FontId>>,
}

/// Font directories searched for preferred fallback families by file name.
const FONT_DIRS: &[&str] = &["/usr/share/fonts", "/usr/local/share/fonts"];

/// Regular-weight files of the families in `script_families`, found by file name.
fn preferred_font_files() -> Vec<std::path::PathBuf> {
    static FILES: OnceLock<Vec<std::path::PathBuf>> = OnceLock::new();
    FILES
        .get_or_init(|| {
            let wanted: Vec<String> = ALL_PREFERRED.iter().map(|f| f.replace(' ', "")).collect();
            let mut found = Vec::new();
            let mut dirs: Vec<std::path::PathBuf> =
                FONT_DIRS.iter().map(std::path::PathBuf::from).collect();
            if let Some(home) = std::env::var_os("HOME") {
                dirs.push(std::path::Path::new(&home).join(".local/share/fonts"));
            }
            while let Some(dir) = dirs.pop() {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        dirs.push(path);
                        continue;
                    }
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or_default();
                    let stem = name.split(['-', '.']).next().unwrap_or_default();
                    let regular = name.contains("-Regular.") || !name.contains('-');
                    if regular && wanted.iter().any(|w| w == stem) {
                        found.push(path);
                    }
                }
            }
            found
        })
        .clone()
}

const ALL_PREFERRED: &[&str] = &[
    "Noto Sans",
    "Noto Serif",
    "Noto Sans Arabic",
    "Noto Naskh Arabic",
    "Noto Sans Hebrew",
    "Noto Sans Devanagari",
    "Noto Sans Bengali",
    "Noto Sans Tamil",
    "Noto Sans Thai",
    "Noto Sans Georgian",
    "Noto Sans Armenian",
    "Noto Sans CJK",
    "Noto Sans Symbols",
    "Noto Sans Symbols 2",
    "Noto Sans Math",
    "Noto Emoji",
    "Noto Color Emoji",
    "Noto Sans Lao",
    "Noto Sans Myanmar",
    "Noto Sans Khmer",
    "Noto Sans Sinhala",
    "Noto Serif Tibetan",
    "Noto Sans Tibetan",
    "Noto Sans Ethiopic",
    "Noto Sans Gurmukhi",
    "Noto Sans Gujarati",
    "Noto Sans Oriya",
    "Noto Sans Telugu",
    "Noto Sans Kannada",
    "Noto Sans Malayalam",
    "Noto Sans Mongolian",
    "Noto Sans Cherokee",
    "Noto Sans Canadian Aboriginal",
    "Noto Sans Syriac",
    "Noto Sans Thaana",
    "Noto Sans Georgian",
];

fn load(data: &'static [u8], index: u32) -> Option<&'static LoadedFont> {
    // Parsing is lazy: glyph outlines are only read when rasterized.
    let shaper = rustybuzz::Face::from_slice(data, index)?;
    let units_per_em = shaper.units_per_em() as f32;
    Some(Box::leak(Box::new(LoadedFont {
        shaper,
        units_per_em,
        data,
        index,
        ascii_coverage: OnceLock::new(),
        common_coverage: OnceLock::new(),
    })))
}

impl LoadedFont {
    /// (ascent, descent) in px, both positive: the `hhea` values rounded to whole
    /// pixels, as Blink computes them. (Blink moves a pixel from ascent to descent when
    /// rounding cut the descent only for fonts drawn with subpixel positioning, which
    /// Chrome on Linux leaves off at a device pixel ratio of 1.)
    pub fn line_metrics(&self, size: f32) -> (f32, f32) {
        let (ascent, descent, _) = self.metrics(size);
        (ascent, descent)
    }

    /// (ascent, descent, line gap) in pixels; see `line_metrics`.
    pub fn metrics(&self, size: f32) -> (f32, f32, f32) {
        let scale = size / self.units_per_em;
        let hhea = self.shaper.tables().hhea;
        let (raw_ascent, raw_descent, gap) = if hhea.ascender != 0 || hhea.descender != 0 {
            (hhea.ascender, -hhea.descender, hhea.line_gap)
        } else {
            (
                self.shaper.ascender(),
                -self.shaper.descender(),
                self.shaper.line_gap(),
            )
        };
        let (raw_ascent, raw_descent) = (
            f32::from(raw_ascent) * scale,
            f32::from(raw_descent) * scale,
        );
        let (ascent, descent) = (raw_ascent.round(), raw_descent.round());
        (ascent, descent, (f32::from(gap) * scale).round().max(0.))
    }

    /// The x-height at `size` (OS/2 `sxHeight`, else the `x` glyph's height, else half
    /// an em), as Blink uses it for `vertical-align: middle`.
    pub fn x_height(&self, size: f32) -> f32 {
        let scale = size / self.units_per_em;
        if let Some(h) = self.shaper.x_height().filter(|&h| h > 0) {
            return f32::from(h) * scale;
        }
        // Without `sxHeight`, Skia measures the hinted `x` glyph, whose height snaps to
        // the pixel grid (Arial: 8.3px → 9px at 16px); rounding up approximates that.
        self.shaper
            .glyph_index('x')
            .and_then(|g| self.shaper.glyph_bounding_box(g))
            .filter(|b| b.y_max > 0)
            .map_or(size / 2., |b| (f32::from(b.y_max) * scale).ceil())
    }

    /// `line-height: normal`: ascent + descent + line gap (CSS Inline 3 §5.1).
    pub fn normal_line_height(&self, size: f32) -> f32 {
        let (ascent, descent, gap) = self.metrics(size);
        ascent + descent + gap
    }

    fn rasterize(&self, id: u16, size: f32) -> GlyphBitmap {
        use resvg::tiny_skia;
        struct Outline {
            path: tiny_skia::PathBuilder,
            scale: f32,
        }
        impl ttf_parser::OutlineBuilder for Outline {
            fn move_to(&mut self, x: f32, y: f32) {
                self.path.move_to(x * self.scale, -y * self.scale);
            }
            fn line_to(&mut self, x: f32, y: f32) {
                self.path.line_to(x * self.scale, -y * self.scale);
            }
            fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
                let s = self.scale;
                self.path.quad_to(x1 * s, -y1 * s, x * s, -y * s);
            }
            fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
                let s = self.scale;
                self.path
                    .cubic_to(x1 * s, -y1 * s, x2 * s, -y2 * s, x * s, -y * s);
            }
            fn close(&mut self) {
                self.path.close();
            }
        }
        let empty = GlyphBitmap {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
            coverage: Vec::new(),
            color: None,
        };
        let mut outline = Outline {
            path: tiny_skia::PathBuilder::new(),
            scale: size / self.units_per_em,
        };
        let Some(bbox) = self
            .shaper
            .outline_glyph(ttf_parser::GlyphId(id), &mut outline)
        else {
            return self.raster_image(id, size).unwrap_or(empty);
        };
        let Some(path) = outline.path.finish() else {
            return empty;
        };
        let scale = size / self.units_per_em;
        let left = (f32::from(bbox.x_min) * scale).floor() as i32 - 1;
        let top = (-f32::from(bbox.y_max) * scale).floor() as i32 - 1;
        let width = ((f32::from(bbox.x_max) * scale).ceil() as i32 + 1 - left).max(1) as u32;
        let height = ((-f32::from(bbox.y_min) * scale).ceil() as i32 + 1 - top).max(1) as u32;
        if width > 4096 || height > 4096 {
            return empty;
        }
        let Some(mut mask) = tiny_skia::Mask::new(width, height) else {
            return empty;
        };
        let transform = tiny_skia::Transform::from_translate(-left as f32, -top as f32);
        let Some(path) = path.transform(transform) else {
            return empty;
        };
        mask.fill_path(
            &path,
            tiny_skia::FillRule::Winding,
            true,
            tiny_skia::Transform::identity(),
        );
        GlyphBitmap {
            left,
            top,
            width: width as usize,
            height: height as usize,
            coverage: mask.data().to_vec(),
            color: None,
        }
    }

    /// A glyph stored as a PNG image (`CBDT`, `sbix`: color emoji fonts),
    /// scaled from the nearest strike to `size` px.
    fn raster_image(&self, id: u16, size: f32) -> Option<GlyphBitmap> {
        let ppem = size.round().clamp(1., f32::from(u16::MAX)) as u16;
        let image = self
            .shaper
            .glyph_raster_image(ttf_parser::GlyphId(id), ppem)?;
        if image.format != ttf_parser::RasterImageFormat::PNG || image.pixels_per_em == 0 {
            return None;
        }
        let mut pixels = image::load_from_memory_with_format(image.data, image::ImageFormat::Png)
            .ok()?
            .to_rgba8();
        // Premultiplied before scaling, so transparent pixels do not darken edges.
        for pixel in pixels.chunks_exact_mut(4) {
            let alpha = u16::from(pixel[3]);
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
            }
        }
        let scale = size / f32::from(image.pixels_per_em);
        let width = (pixels.width() as f32 * scale).round().max(1.) as u32;
        let height = (pixels.height() as f32 * scale).round().max(1.) as u32;
        if width > 4096 || height > 4096 {
            return None;
        }
        let scaled = image::imageops::resize(
            &pixels,
            width,
            height,
            image::imageops::FilterType::Triangle,
        );
        let color = scaled.into_raw();
        // `y` is the image's bottom edge above the baseline.
        let bottom = f32::from(image.y) * scale;
        Some(GlyphBitmap {
            left: (f32::from(image.x) * scale).round() as i32,
            top: (-bottom).round() as i32 - height as i32,
            width: width as usize,
            height: height as usize,
            coverage: color.chunks_exact(4).map(|pixel| pixel[3]).collect(),
            color: Some(color),
        })
    }
}

/// A cached glyph bitmap for `font` glyph `id` at `size` px.
pub fn glyph(font_id: FontId, id: u16, size: f32) -> Arc<GlyphBitmap> {
    use std::hash::BuildHasher;
    /// Bitmaps and their total coverage bytes: huge font sizes make huge
    /// bitmaps, so the cache is bounded by bytes as well as entries.
    type Key = (FontId, u16, u32);
    type Shard = (aero_style::FxHashMap<Key, Arc<GlyphBitmap>>, usize);
    const SHARDS: usize = 32;
    const MAX_ENTRIES: usize = 20_000 / SHARDS;
    const MAX_BYTES: usize = (64 << 20) / SHARDS;
    const L1_MAX_ENTRIES: usize = 512;
    const L1_MAX_BYTES: usize = 2 << 20;
    const L1_MAX_ENTRY_BYTES: usize = 64 << 10;
    static CACHE: OnceLock<[Mutex<Shard>; SHARDS]> = OnceLock::new();
    thread_local! {
        static L1: std::cell::RefCell<Shard> =
            std::cell::RefCell::new((aero_style::FxHashMap::default(), 0));
    }
    let key = (font_id, id, size.to_bits());
    if let Some(hit) = L1.with_borrow(|(map, _)| map.get(&key).cloned()) {
        return hit;
    }
    let hash = aero_style::FxBuildHasher.hash_one(key);
    let shard_idx = (hash as usize ^ (hash >> 32) as usize) & (SHARDS - 1);
    let cache = &CACHE.get_or_init(|| {
        std::array::from_fn(|_| Mutex::new((aero_style::FxHashMap::default(), 0)))
    })[shard_idx];
    let insert_l1 = |key: Key, bitmap: &Arc<GlyphBitmap>, bytes: usize| {
        if bytes <= L1_MAX_ENTRY_BYTES {
            L1.with_borrow_mut(|(map, total)| {
                if map.len() >= L1_MAX_ENTRIES || *total + bytes > L1_MAX_BYTES {
                    map.clear();
                    *total = 0;
                }
                if map.insert(key, bitmap.clone()).is_none() {
                    *total += bytes;
                }
            });
        }
    };
    if let Some(hit) = cache.lock().expect("glyph cache").0.get(&key).cloned() {
        let bytes = hit.coverage.len() + hit.color.as_ref().map_or(0, Vec::len) + 64;
        insert_l1(key, &hit, bytes);
        return hit;
    }
    let bitmap = Arc::new(font(font_id).rasterize(id, size));
    let bytes = bitmap.coverage.len() + bitmap.color.as_ref().map_or(0, Vec::len) + 64;
    // A bitmap larger than a quarter of a shard's budget is not cached.
    if bytes > MAX_BYTES / 4 {
        return bitmap;
    }
    let bitmap = {
        let mut guard = cache.lock().expect("glyph cache");
        let (map, total) = &mut *guard;
        if let Some(existing) = map.get(&key) {
            existing.clone()
        } else {
            if map.len() >= MAX_ENTRIES || *total + bytes > MAX_BYTES {
                map.clear();
                *total = 0;
            }
            map.insert(key, bitmap.clone());
            *total += bytes;
            bitmap
        }
    };
    insert_l1(key, &bitmap, bytes);
    bitmap
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let fonts = vec![None; BUNDLED.len()];
        Mutex::new(Registry {
            fonts,
            db: None,
            by_db_id: Default::default(),
            coverage: Default::default(),
            full_scan: false,
            named: HashMap::new(),
            instances: Default::default(),
            instance_of: HashMap::new(),
            emoji: None,
        })
    })
}

impl Registry {
    /// See `variation_instance`; `None` when `base` has no `wght` axis or the weight
    /// is the default instance.
    fn instance(&mut self, base: FontId, weight: u16) -> Option<FontId> {
        if let Some(&id) = self.instances.get(&(base, weight)) {
            return Some(id);
        }
        let font = self.get(base);
        let tag = ttf_parser::Tag::from_bytes(b"wght");
        let axis = font
            .shaper
            .variation_axes()
            .into_iter()
            .find(|a| a.tag == tag)?;
        let value = f32::from(weight).clamp(axis.min_value, axis.max_value);
        if (value - axis.def_value).abs() < 0.5 {
            return None;
        }
        let mut shaper = rustybuzz::Face::from_slice(font.data, font.index)?;
        shaper.set_variations(&[rustybuzz::Variation { tag, value }]);
        let loaded: &'static LoadedFont = Box::leak(Box::new(LoadedFont {
            shaper,
            units_per_em: font.units_per_em,
            data: font.data,
            index: font.index,
            ascii_coverage: OnceLock::new(),
            common_coverage: OnceLock::new(),
        }));
        let id = FontId::try_from(self.fonts.len()).ok()?;
        self.fonts.push(Some(loaded));
        self.instances.insert((base, weight), id);
        self.instance_of.insert(id, (base, weight));
        Some(id)
    }

    fn get(&mut self, id: FontId) -> &'static LoadedFont {
        let index = if (id as usize) < self.fonts.len() {
            id as usize
        } else {
            0
        };
        if let Some(font) = self.fonts[index] {
            return font;
        }
        let font = load(BUNDLED[index].1, 0).expect("bundled font parses");
        self.fonts[index] = Some(font);
        font
    }
}

pub fn font(id: FontId) -> &'static LoadedFont {
    // Fonts are never freed or replaced, so each thread keeps the ones it used
    // and layout threads do not contend for the registry lock per word.
    thread_local! {
        static FONTS: std::cell::RefCell<Vec<Option<&'static LoadedFont>>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    let index = id as usize;
    if let Some(font) = FONTS.with(|f| f.borrow().get(index).copied().flatten()) {
        return font;
    }
    let mut registry = registry().lock().expect("font registry");
    let known = index < registry.fonts.len();
    let font = registry.get(id);
    drop(registry);
    // Unknown ids read as the first font; only real ids are kept.
    if known {
        FONTS.with(|f| {
            let mut f = f.borrow_mut();
            if f.len() <= index {
                f.resize(index + 1, None);
            }
            f[index] = Some(font);
        });
    }
    font
}

fn has_glyph(font: &LoadedFont, c: char) -> bool {
    font.shaper.glyph_index(c).is_some()
}

/// Whether `font` can draw all of ASCII `text` by itself, so itemizing it gives one
/// run (whitespace and controls take the primary font anyway).
fn covers_ascii(font: &LoadedFont, text: &str) -> bool {
    if !text.is_ascii() {
        return false;
    }
    let mask = ascii_mask(font);
    text.bytes().all(|b| mask & (1u128 << b) != 0)
}

/// Bit `b` set when ASCII byte `b` needs no glyph from another font.
fn ascii_mask(font: &LoadedFont) -> u128 {
    let coverage = *font.ascii_coverage.get_or_init(|| {
        (0x21u8..0x7F)
            .filter(|&b| has_glyph(font, b as char))
            .fold(0, |mask, b| mask | 1u128 << b)
    });
    // Bytes 0x00..=0x20 and 0x7F are controls or whitespace.
    let free = ((1u128 << 0x21) - 1) | (1u128 << 0x7F);
    free | coverage
}

/// Code point ranges whose coverage is cached per font as a bitset, so text in
/// Latin scripts (accents, typographic quotes, dashes) itemizes without
/// per-character lookups: Latin-1, Latin Extended-A/B, General Punctuation.
const COMMON_BLOCKS: [(u32, u32); 2] = [(0x80, 0x250), (0x2000, 0x2070)];

/// Whether `font` draws every character of `text` by itself (characters that
/// never need a glyph count as covered), for characters in ASCII and
/// [`COMMON_BLOCKS`]; false when `text` has others.
fn covers_common(font: &LoadedFont, text: &str) -> bool {
    let bits = font.common_coverage.get_or_init(|| {
        let total: u32 = COMMON_BLOCKS.iter().map(|(a, b)| b - a).sum();
        let mut bits = vec![0u64; total.div_ceil(64) as usize];
        let mut bit = 0usize;
        for (start, end) in COMMON_BLOCKS {
            for cp in start..end {
                let covered = char::from_u32(cp).is_some_and(|c| {
                    c.is_whitespace() || c.is_control() || is_format(c) || has_glyph(font, c)
                });
                if covered {
                    bits[bit / 64] |= 1 << (bit % 64);
                }
                bit += 1;
            }
        }
        bits.into_boxed_slice()
    });
    let ascii = ascii_mask(font);
    text.chars().all(|c| {
        let cp = c as u32;
        if cp < 0x80 {
            return ascii & (1u128 << cp) != 0;
        }
        let mut offset = 0;
        for (start, end) in COMMON_BLOCKS {
            if (start..end).contains(&cp) {
                let bit = (offset + cp - start) as usize;
                return bits[bit / 64] & (1 << (bit % 64)) != 0;
            }
            offset += end - start;
        }
        false
    })
}

/// Preferred fallback families for a character's script.
fn script_families(c: char) -> &'static [&'static str] {
    match c as u32 {
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => {
            &["Noto Sans Arabic", "Noto Naskh Arabic", "Noto Kufi Arabic"]
        }
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => &["Noto Sans Hebrew", "Noto Serif Hebrew"],
        0x0900..=0x097F => &["Noto Sans Devanagari"],
        0x0980..=0x09FF => &["Noto Sans Bengali"],
        0x0B80..=0x0BFF => &["Noto Sans Tamil"],
        0x0E00..=0x0E7F => &["Noto Sans Thai"],
        0x0E80..=0x0EFF => &["Noto Sans Lao"],
        0x1000..=0x109F => &["Noto Sans Myanmar"],
        0x1780..=0x17FF | 0x19E0..=0x19FF => &["Noto Sans Khmer"],
        0x0D80..=0x0DFF => &["Noto Sans Sinhala"],
        0x0F00..=0x0FFF => &["Noto Serif Tibetan", "Noto Sans Tibetan"],
        0x1200..=0x139F | 0x2D80..=0x2DDF => &["Noto Sans Ethiopic"],
        0x0A00..=0x0A7F => &["Noto Sans Gurmukhi"],
        0x0A80..=0x0AFF => &["Noto Sans Gujarati"],
        0x0B00..=0x0B7F => &["Noto Sans Oriya"],
        0x0C00..=0x0C7F => &["Noto Sans Telugu"],
        0x0C80..=0x0CFF => &["Noto Sans Kannada"],
        0x0D00..=0x0D7F => &["Noto Sans Malayalam"],
        0x1800..=0x18AF => &["Noto Sans Mongolian"],
        0x13A0..=0x13FF => &["Noto Sans Cherokee"],
        0x1400..=0x167F => &["Noto Sans Canadian Aboriginal"],
        0x0700..=0x074F => &["Noto Sans Syriac"],
        0x0780..=0x07BF => &["Noto Sans Thaana"],
        0x10A0..=0x10FF => &["Noto Sans Georgian"],
        0x0530..=0x058F => &["Noto Sans Armenian"],
        0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => {
            &["Noto Sans CJK KR", "Noto Sans KR"]
        }
        0x3040..=0x30FF | 0x31F0..=0x31FF => &["Noto Sans CJK JP", "Noto Sans JP"],
        0x2E80..=0x2FDF
        | 0x3000..=0x303F
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xF900..=0xFAFF
        | 0xFF00..=0xFFEF => &["Noto Sans CJK SC", "Noto Sans SC", "Noto Sans CJK JP"],
        0x2190..=0x2BFF => &["Noto Sans Symbols 2", "Noto Sans Symbols", "Noto Sans Math"],
        0x1F000..=0x1FAFF => &["Noto Color Emoji", "Noto Emoji", "Noto Sans Symbols 2"],
        _ => &["Noto Sans", "Noto Serif"],
    }
}

/// A system font file's bytes for the rest of the process: mapped, so they
/// are shared page cache the kernel can drop and reload, not private memory
/// (fallback faces such as CJK fonts are tens of megabytes). Read into
/// memory when mapping fails.
fn map_font_file(path: &std::path::Path) -> Option<&'static [u8]> {
    let file = std::fs::File::open(path).ok()?;
    // SAFETY: the map is read-only and never unmapped; installed font files
    // are not modified in place while a program uses them (font packages
    // replace files, which keeps the mapped inode alive).
    match unsafe { memmap2::Mmap::map(&file) } {
        Ok(map) => Some(&**Box::leak(Box::new(map))),
        Err(_) => Some(Box::leak(std::fs::read(path).ok()?.into_boxed_slice())),
    }
}

impl Registry {
    fn load_db_face(&mut self, id: fontdb::ID) -> Option<FontId> {
        if let Some(existing) = self.by_db_id.get(&id) {
            return Some(*existing);
        }
        let db = self.db.as_ref()?;
        let (source, index) = db.face_source(id)?;
        let data: &'static [u8] = match source {
            fontdb::Source::File(path) => map_font_file(&path)?,
            // Keep the shared bytes alive instead of copying them.
            fontdb::Source::SharedFile(_, data) | fontdb::Source::Binary(data) => {
                let data: &'static _ = Box::leak(Box::new(data.clone()));
                (**data).as_ref()
            }
        };
        let loaded = load(data, index)?;
        let font_id = FontId::try_from(self.fonts.len()).ok()?;
        self.fonts.push(Some(loaded));
        self.by_db_id.insert(id, font_id);
        Some(font_id)
    }

    /// Replaces the database with every installed font (cached across processes).
    fn load_all_system_fonts(&mut self) {
        if self.full_scan {
            return;
        }
        self.full_scan = true;
        self.db = Some(super::font_cache::system_font_database());
        // Ids from the previous database are not valid in the new one.
        self.by_db_id.clear();
    }

    fn named_face(&mut self, family: &str, weight: u16, italic: bool) -> Option<FontId> {
        let key = (family.to_ascii_lowercase(), weight, italic);
        if let Some(found) = self.named.get(&key) {
            return *found;
        }
        self.load_all_system_fonts();
        let db = self.db.as_ref().expect("loaded above");
        let faces: Vec<&fontdb::FaceInfo> = db
            .faces()
            .filter(|f| {
                f.families
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case(family))
            })
            .collect();
        // font-stretch is matched first (CSS Fonts §5.2); Aero always asks for `normal`,
        // so condensed and expanded faces of the family are used only when alone.
        let stretch_distance =
            |f: &fontdb::FaceInfo| (f.stretch.to_number() as i32 - 5).unsigned_abs();
        let best_stretch = faces.iter().map(|f| stretch_distance(f)).min();
        let candidates: Vec<(fontdb::ID, u16, bool)> = faces
            .iter()
            .filter(|f| Some(stretch_distance(f)) == best_stretch)
            .map(|f| (f.id, f.weight.0, f.style != fontdb::Style::Normal))
            .collect();
        let found = pick_face(&candidates, weight, italic).and_then(|id| self.load_db_face(id));
        self.named.insert(key, found);
        found
    }

    /// The color emoji face, when it has `c`.
    fn emoji_face(&mut self, c: char) -> Option<FontId> {
        const FAMILIES: [&str; 4] = [
            "Noto Color Emoji",
            "Apple Color Emoji",
            "Segoe UI Emoji",
            "Twemoji",
        ];
        let face = match self.emoji {
            Some(face) => face,
            None => {
                let face = FAMILIES
                    .iter()
                    .find_map(|family| self.named_face(family, 400, false));
                self.emoji = Some(face);
                face
            }
        };
        face.filter(|&id| has_glyph(self.get(id), c))
    }

    fn covers(&self, id: fontdb::ID, c: char) -> bool {
        self.db
            .as_ref()
            .and_then(|db| {
                db.with_face_data(id, |data, index| {
                    ttf_parser::Face::parse(data, index)
                        .ok()
                        .and_then(|f| f.glyph_index(c))
                        .is_some_and(|g| f_has_drawable(data, index, g))
                })
            })
            .unwrap_or(false)
    }

    fn fallback_after_scan(&mut self, c: char, serif: bool) -> Option<FontId> {
        self.fallback(c, serif)
    }

    fn fallback(&mut self, c: char, serif: bool) -> Option<FontId> {
        if let Some(found) = self.coverage.get(&(c, serif)) {
            return *found;
        }
        // Private-use code points belong to the page's icon fonts; a system font's
        // glyph there would be unrelated, so never search for one.
        if matches!(c as u32, 0xE000..=0xF8FF | 0xF_0000..=0x10_FFFF) {
            self.coverage.insert((c, serif), None);
            return None;
        }
        if self.db.is_none() {
            // Start with only the files named after the preferred families; a full system
            // scan (hundreds of milliseconds) happens only if those do not cover the character.
            let mut db = fontdb::Database::new();
            for file in preferred_font_files() {
                db.load_font_file(file).ok();
            }
            self.db = Some(db);
        } // Already-loaded fallbacks first, then preferred families, then any regular Noto face.
        let mut found = self.fonts[BUNDLED.len()..]
            .iter()
            .position(|f| f.is_some_and(|f| has_glyph(f, c)))
            .map(|i| (i + BUNDLED.len()) as FontId);
        if found.is_none() {
            let db = self.db.as_ref().expect("loaded above");
            let mut candidates: Vec<fontdb::ID> = Vec::new();
            for family in script_families(c) {
                candidates.extend(
                    db.faces()
                        .filter(|f| {
                            f.families.iter().any(|(name, _)| name == family)
                                && f.weight == fontdb::Weight::NORMAL
                        })
                        .map(|f| f.id),
                );
            }
            let prefix = if serif { "Noto Serif" } else { "Noto Sans" };
            candidates.extend(
                db.faces()
                    .filter(|f| {
                        f.weight == fontdb::Weight::NORMAL
                            && f.style == fontdb::Style::Normal
                            && f.families.iter().any(|(name, _)| name.starts_with(prefix))
                    })
                    .map(|f| f.id),
            );
            let mut id = candidates.into_iter().find(|id| self.covers(*id, c));
            if id.is_none() && !self.full_scan {
                if std::env::var_os("AERO_TRACE").is_some() {
                    eprintln!("font fallback full scan for {c:?} (U+{:04X})", c as u32);
                }
                self.load_all_system_fonts();
                return self.fallback_after_scan(c, serif);
            }
            found = id.take().and_then(|id| self.load_db_face(id));
        }
        self.coverage.insert((c, serif), found);
        found
    }
}

/// Whether the glyph has an outline or a PNG image (color emoji fonts).
fn f_has_drawable(data: &[u8], index: u32, glyph: ttf_parser::GlyphId) -> bool {
    struct Probe(bool);
    impl ttf_parser::OutlineBuilder for Probe {
        fn move_to(&mut self, _: f32, _: f32) {
            self.0 = true;
        }
        fn line_to(&mut self, _: f32, _: f32) {}
        fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {}
        fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {}
        fn close(&mut self) {}
    }
    let Ok(face) = ttf_parser::Face::parse(data, index) else {
        return false;
    };
    let mut probe = Probe(false);
    face.outline_glyph(glyph, &mut probe);
    probe.0
        || face
            .glyph_raster_image(glyph, u16::MAX)
            .is_some_and(|image| image.format == ttf_parser::RasterImageFormat::PNG)
}

/// Invisible format characters (Unicode Cf): bidi marks, zero-width spaces, soft hyphen, BOM.
/// Whether `c` (followed by `next`) is shown as an emoji: variation
/// selector 16 asks for it, 15 asks for text, else the character's default
/// (Emoji_Presentation; the supplementary emoji blocks taken as a whole).
fn wants_emoji(c: char, next: Option<char>) -> bool {
    match next {
        Some('\u{FE0F}') => return true,
        Some('\u{FE0E}') => return false,
        _ => {}
    }
    matches!(c as u32,
        0x231A..=0x231B | 0x23E9..=0x23EC | 0x23F0 | 0x23F3 | 0x25FD..=0x25FE | 0x2614..=0x2615
        | 0x2648..=0x2653 | 0x267F | 0x2693 | 0x26A1 | 0x26AA..=0x26AB | 0x26BD..=0x26BE
        | 0x26C4..=0x26C5 | 0x26CE | 0x26D4 | 0x26EA | 0x26F2..=0x26F3 | 0x26F5 | 0x26FA | 0x26FD
        | 0x2705 | 0x270A..=0x270B | 0x2728 | 0x274C | 0x274E | 0x2753..=0x2755 | 0x2757
        | 0x2795..=0x2797 | 0x27B0 | 0x27BF | 0x2B1B..=0x2B1C | 0x2B50 | 0x2B55
        | 0x1F004 | 0x1F0CF | 0x1F18E | 0x1F191..=0x1F19A | 0x1F1E6..=0x1F1FF | 0x1F201
        | 0x1F21A | 0x1F22F | 0x1F232..=0x1F236 | 0x1F238..=0x1F23A | 0x1F250..=0x1F251
        | 0x1F300..=0x1F64F | 0x1F680..=0x1F6FF | 0x1F7E0..=0x1F7FF | 0x1F900..=0x1FAFF)
}

fn is_format(c: char) -> bool {
    matches!(c as u32, 0x00AD | 0x061C | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF)
}

fn is_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05C7 | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06ED | 0x0900..=0x0903 | 0x093A..=0x094F | 0x200C..=0x200D | 0xFE00..=0xFE0F | 0x1F3FB..=0x1F3FF)
}

fn is_rtl_char(c: char) -> bool {
    // Every R and AL character is at or above U+0590.
    c >= '\u{0590}'
        && matches!(
            unicode_bidi::bidi_class(c),
            unicode_bidi::BidiClass::R | unicode_bidi::BidiClass::AL
        )
}

/// Splits text into runs that each use one font.
fn itemize(text: &str, face: Face) -> Vec<(FontId, std::ops::Range<usize>)> {
    let primary = face.font_id();
    let serif = face.is_serif();
    let primary_font = font(primary);
    if covers_ascii(primary_font, text) || covers_common(primary_font, text) {
        return if text.is_empty() {
            Vec::new()
        } else {
            vec![(primary, 0..text.len())]
        };
    }
    // Locked only for characters the primary font lacks.
    let mut locked = None;
    let mut runs: Vec<(FontId, std::ops::Range<usize>)> = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let end = i + c.len_utf8();
        let next = chars.peek().map(|&(_, next)| next);
        let emoji = wants_emoji(c, next)
            .then(|| {
                locked
                    .get_or_insert_with(|| registry().lock().expect("font registry"))
                    .emoji_face(c)
            })
            .flatten();
        let font = if c.is_whitespace() || c.is_control() || is_format(c) {
            primary
        } else if let Some(emoji) = emoji {
            emoji
        } else if has_glyph(primary_font, c) {
            primary
        } else if is_mark(c) {
            runs.last().map_or(primary, |r| r.0)
        } else {
            let registry = locked.get_or_insert_with(|| registry().lock().expect("font registry"));
            if let Some(id) = web_siblings(registry, primary)
                .into_iter()
                .find(|&id| has_glyph(registry.get(id), c))
            {
                id
            } else {
                registry.fallback(c, serif).unwrap_or(primary)
            }
        };
        match runs.last_mut() {
            Some((f, range)) if *f == font || is_mark(c) => range.end = end,
            _ => runs.push((font, i..end)),
        }
    }
    runs
}

/// Compiled shaping plans are expensive; cache them per font, direction and script.
fn plan(
    font_id: FontId,
    font: &LoadedFont,
    direction: rustybuzz::Direction,
    script: rustybuzz::Script,
) -> Arc<rustybuzz::ShapePlan> {
    type Plans =
        HashMap<(FontId, rustybuzz::Direction, rustybuzz::Script), Arc<rustybuzz::ShapePlan>>;
    static PLANS: OnceLock<Mutex<Plans>> = OnceLock::new();
    thread_local! {
        static RECENT: std::cell::RefCell<Plans> = std::cell::RefCell::new(HashMap::new());
    }
    let key = (font_id, direction, script);
    if let Some(plan) = RECENT.with(|r| r.borrow().get(&key).cloned()) {
        return plan;
    }
    let plans = PLANS.get_or_init(|| Mutex::new(HashMap::new()));
    let shared = plans.lock().expect("plan cache").get(&key).cloned();
    if let Some(plan) = shared {
        RECENT.with(|r| r.borrow_mut().insert(key, plan.clone()));
        return plan;
    }
    let plan = Arc::new(rustybuzz::ShapePlan::new(
        &font.shaper,
        direction,
        Some(script),
        None,
        &[],
    ));
    plans.lock().expect("plan cache").insert(key, plan.clone());
    RECENT.with(|r| r.borrow_mut().insert(key, plan.clone()));
    plan
}

fn shape_uncached(text: &str, face: Face, size: f32) -> Shaped {
    thread_local! {
        static BUFFER: std::cell::RefCell<Option<rustybuzz::UnicodeBuffer>> =
            const { std::cell::RefCell::new(None) };
    }
    const MAX_RECYCLED_RUN: usize = 16_384;
    let mut glyphs = Vec::new();
    let mut pen = 0f32;
    let mut rtl = false;
    for (font_id, range) in itemize(text, face) {
        let font = font(font_id);
        let run_len = range.len();
        let mut buffer = BUFFER
            .with_borrow_mut(Option::take)
            .unwrap_or_default();
        buffer.push_str(&text[range]);
        buffer.guess_segment_properties();
        let direction = buffer.direction();
        rtl |= direction == rustybuzz::Direction::RightToLeft;
        let plan = plan(font_id, font, direction, buffer.script());
        let output = rustybuzz::shape_with_plan(&font.shaper, &plan, buffer);
        let scale = size / font.units_per_em;
        for (info, pos) in output.glyph_infos().iter().zip(output.glyph_positions()) {
            glyphs.push(Glyph {
                font: font_id,
                id: info.glyph_id as u16,
                x: pen + pos.x_offset as f32 * scale,
                y: pos.y_offset as f32 * scale,
            });
            pen += pos.x_advance as f32 * scale;
        }
        if run_len <= MAX_RECYCLED_RUN {
            let recycled = output.clear();
            BUFFER.with_borrow_mut(|slot| *slot = Some(recycled));
        }
    }
    let rtl = rtl || text.chars().any(is_rtl_char);
    Shaped {
        width: pen,
        glyphs,
        rtl,
    }
}

/// Shapes `text` in `face` at `size` px, caching the result.
pub static SHAPE_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static SHAPE_MISSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[inline]
fn shape_stats_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("AERO_TRACE").is_some()
            || std::env::var_os("AERO_LAYOUT_TIMINGS").is_some()
    })
}

pub fn shape(text: &str, face: Face, size: f32) -> Arc<Shaped> {
    if shape_stats_enabled() {
        SHAPE_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    shape_inner(text, face, size)
}

fn shape_inner(text: &str, face: Face, size: f32) -> Arc<Shaped> {
    use std::hash::BuildHasher;
    // Keyed by a hash of the text so lookups do not allocate; entries keep the text to
    // resolve collisions.
    type Key = (u64, Face, u32);
    type Cache = aero_style::FxHashMap<Key, Vec<(Arc<str>, Arc<Shaped>)>>;
    type L1Cache = aero_style::FxHashMap<Key, (Arc<str>, Arc<Shaped>)>;
    // Sharded by the text hash: layout threads shape in parallel.
    const SHARDS: usize = 16;
    const L1_MAX_ENTRIES: usize = 256;
    const L1_MAX_COST: usize = 64 << 10;
    static CACHE: OnceLock<[Mutex<(Cache, usize)>; SHARDS]> = OnceLock::new();
    thread_local! {
        static L1: std::cell::RefCell<L1Cache> =
            std::cell::RefCell::new(aero_style::FxHashMap::default());
    }
    let hash = aero_style::FxBuildHasher.hash_one(text);
    let key = (hash, face, size.to_bits());
    if let Some(hit) = L1.with_borrow(|l1| {
        l1.get(&key)
            .filter(|(t, _)| **t == *text)
            .map(|(_, s)| s.clone())
    }) {
        return hit;
    }
    let cache = &CACHE.get_or_init(Default::default)[(hash >> 32) as usize % SHARDS];
    let cost = 96 + text.len() * 3;
    let insert_l1 = |key: Key, text_arc: Arc<str>, shaped: &Arc<Shaped>| {
        if cost <= L1_MAX_COST {
            L1.with_borrow_mut(|l1| {
                if l1.len() >= L1_MAX_ENTRIES {
                    l1.clear();
                }
                l1.insert(key, (text_arc, shaped.clone()));
            });
        }
    };
    if let Some((hit_text, hit_shaped)) = cache
        .lock()
        .expect("shape cache")
        .0
        .get(&key)
        .and_then(|bucket| bucket.iter().find(|(t, _)| **t == *text))
        .map(|(t, s)| (t.clone(), s.clone()))
    {
        insert_l1(key, hit_text, &hit_shaped);
        return hit_shaped;
    }
    if shape_stats_enabled() {
        SHAPE_MISSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let shaped = Arc::new(shape_uncached(text, face, size));
    // Bounded by approximate bytes (long texts shape into long runs) as
    // well as entries; a very long text is not cached at all.
    const MAX_BYTES: usize = (64 << 20) / SHARDS;
    if cost > MAX_BYTES / 4 {
        return shaped;
    }
    let (text_arc, shaped) = {
        let mut guard = cache.lock().expect("shape cache");
        let (map, bytes) = &mut *guard;
        if let Some((existing_text, existing_shaped)) = map
            .get(&key)
            .and_then(|bucket| bucket.iter().find(|(t, _)| **t == *text))
        {
            (existing_text.clone(), existing_shaped.clone())
        } else {
            if *bytes + cost > MAX_BYTES || map.len() > 50_000 / SHARDS {
                map.clear();
                *bytes = 0;
            }
            let text_arc: Arc<str> = text.into();
            map.entry(key)
                .or_default()
                .push((text_arc.clone(), shaped.clone()));
            *bytes += cost;
            (text_arc, shaped)
        }
    };
    insert_l1(key, text_arc, &shaped);
    shaped
}

/// Whether `text` contains right-to-left characters.
pub fn is_rtl(text: &str) -> bool {
    text.chars().any(is_rtl_char)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_block_coverage_matches_glyph_lookups() {
        for (face, _) in BUNDLED {
            let font = font(face.font_id());
            for (start, end) in COMMON_BLOCKS {
                for c in (start..end).filter_map(char::from_u32) {
                    let direct =
                        c.is_whitespace() || c.is_control() || is_format(c) || has_glyph(font, c);
                    let text = format!("ab{c}cd");
                    assert_eq!(
                        covers_common(font, &text),
                        direct,
                        "{face:?} U+{:04X}",
                        c as u32
                    );
                }
            }
        }
        // Text in Latin scripts is one run of the primary font; other scripts
        // still itemize per character.
        let primary = Face::Sans.font_id();
        let french = "« Déjà vu », dit-elle — l’été où ça a dû être…";
        assert_eq!(
            itemize(french, Face::Sans),
            vec![(primary, 0..french.len())]
        );
        assert!(!covers_common(font(primary), "abc 漢字"));
    }

    #[test]
    fn latin_shapes_with_kerning_and_ligature_free_dejavu() {
        let s = shape("AV", Face::Sans, 32.);
        let unkerned = shape("A", Face::Sans, 32.).width + shape("V", Face::Sans, 32.).width;
        assert!(
            s.width < unkerned,
            "GPOS kerning applies: {} vs {unkerned}",
            s.width
        );
        assert_eq!(s.glyphs.len(), 2);
        assert!(!s.rtl);
    }

    #[test]
    fn arabic_is_rtl_and_joined() {
        let s = shape("سلام", Face::Sans, 20.);
        assert!(s.rtl);
        assert!(s.width > 0.);
        // Contextual forms differ from isolated forms.
        let isolated: f32 = "سلام"
            .chars()
            .map(|c| shape(&c.to_string(), Face::Sans, 20.).width)
            .sum();
        assert!((s.width - isolated).abs() > 0.1);
    }

    /// Wraps an sfnt in an uncompressed WOFF 1.0 container.
    fn to_woff1(sfnt: &[u8]) -> Vec<u8> {
        let num = u16::from_be_bytes([sfnt[4], sfnt[5]]) as usize;
        let mut out = vec![0u8; 44 + 20 * num];
        out[..4].copy_from_slice(b"wOFF");
        out[4..8].copy_from_slice(&sfnt[..4]);
        out[12..14].copy_from_slice(&(num as u16).to_be_bytes());
        for i in 0..num {
            let rec = 12 + 16 * i;
            let tag = &sfnt[rec..rec + 4];
            let checksum = &sfnt[rec + 4..rec + 8];
            let offset = u32::from_be_bytes(sfnt[rec + 8..rec + 12].try_into().unwrap()) as usize;
            let length = u32::from_be_bytes(sfnt[rec + 12..rec + 16].try_into().unwrap()) as usize;
            let entry = 44 + 20 * i;
            let data_offset = out.len();
            out.extend_from_slice(&sfnt[offset..offset + length]);
            while !out.len().is_multiple_of(4) {
                out.push(0);
            }
            out[entry..entry + 4].copy_from_slice(tag);
            out[entry + 4..entry + 8].copy_from_slice(&(data_offset as u32).to_be_bytes());
            out[entry + 8..entry + 12].copy_from_slice(&(length as u32).to_be_bytes());
            out[entry + 12..entry + 16].copy_from_slice(&(length as u32).to_be_bytes());
            out[entry + 16..entry + 20].copy_from_slice(checksum);
        }
        out
    }

    #[test]
    fn single_weight_faces_of_a_variable_font_use_their_weight() {
        // Google Fonts lists one face per weight, all with the same variable file.
        let paths = [
            "/usr/share/fonts/inter/InterVariable.ttf",
            "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
        ];
        let Some(data) = paths.iter().find_map(|path| std::fs::read(path).ok()) else {
            eprintln!("no variable font installed");
            return;
        };
        let id = register_font_data(&data).expect("the font decodes");
        let face = |weight| WebFace {
            family: "Var".into(),
            weight: (weight, weight),
            italic: false,
            unicode_range: vec![],
            id,
        };
        set_web_faces(vec![face(400), face(700)]);
        let regular = web_face("Var", 400, false).expect("a face");
        let bold = web_face("Var", 700, false).expect("a face");
        assert_ne!(regular, bold);
        assert_eq!(bold, variation_instance(id, 700));
        let width = |id| shape("Me at the zoo", Face::Web(id), 20.).width;
        assert!(width(bold) > width(regular));
        set_web_faces(Vec::new());
    }

    #[test]
    fn web_fonts_decode_register_and_match() {
        let mono = BUNDLED[Face::MonoBold.font_id() as usize].1;
        let woff = to_woff1(mono);
        let id = register_font_data(&woff).expect("woff1 decodes");
        assert_eq!(register_font_data(&woff), Some(id), "deduplicated");
        assert!(register_font_data(b"not a font").is_none());
        set_web_faces(vec![
            WebFace {
                family: "Brand".into(),
                weight: (700, 700),
                italic: false,
                unicode_range: vec![],
                id,
            },
            WebFace {
                family: "Brand".into(),
                weight: (400, 400),
                italic: false,
                unicode_range: vec![],
                id: Face::Serif.font_id(),
            },
        ]);
        assert_eq!(web_face("brand", 800, false), Some(id));
        assert_eq!(web_face("Brand", 300, false), Some(Face::Serif.font_id()));
        assert_eq!(web_face("Other", 400, false), None);
        // Text shaped with the web face uses its glyphs and advances (monospace).
        let s = shape("iiii", Face::Web(id), 20.);
        let w = shape("WWWW", Face::Web(id), 20.);
        assert!((s.width - w.width).abs() < 0.01);
        set_web_faces(Vec::new());
    }

    #[test]
    fn missing_glyphs_fall_back_to_system_fonts_when_available() {
        let s = shape("漢字", Face::Sans, 20.);
        assert_eq!(s.glyphs.len(), 2);
        // On machines with a CJK font installed the glyphs come from a fallback font.
        let has_fallback = s.glyphs.iter().all(|g| g.font as usize >= BUNDLED.len());
        let primary_lacks = font(Face::Sans.font_id())
            .shaper
            .glyph_index('漢')
            .is_none();
        assert!(primary_lacks);
        if !has_fallback {
            eprintln!("no CJK fallback font installed; glyphs render as .notdef");
        }
    }

    #[test]
    fn emoji_use_the_color_emoji_font_when_installed() {
        assert!(wants_emoji('😀', None));
        assert!(wants_emoji('❤', Some('\u{FE0F}')));
        assert!(!wants_emoji('❤', None));
        assert!(!wants_emoji('✅', Some('\u{FE0E}')));
        // The primary font has a text heart; VS16 asks for the emoji one.
        let text_heart = shape("❤", Face::Sans, 20.);
        assert_eq!(text_heart.glyphs[0].font, Face::Sans.font_id());
        let emoji = shape("a😀❤\u{FE0F}", Face::Sans, 20.);
        let face = registry().lock().expect("font registry").emoji_face('😀');
        let Some(face) = face else {
            eprintln!("no color emoji font installed");
            return;
        };
        assert_eq!(emoji.glyphs[0].font, Face::Sans.font_id());
        assert!(emoji.glyphs[1..].iter().all(|g| g.font == face));
        let bitmap = glyph(face, emoji.glyphs[1].id, 20.);
        let pixels = bitmap.color.as_ref().expect("a color glyph");
        assert_eq!(pixels.len(), bitmap.width * bitmap.height * 4);
        // About one em square, standing on the baseline.
        assert!((16..=26).contains(&bitmap.width), "{}", bitmap.width);
        assert!(bitmap.top < -10 && bitmap.top + (bitmap.height as i32) > 0);
    }
}
