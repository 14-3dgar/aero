//! A persistent cache of the system font scan. Scanning parses the name tables of
//! every installed font (tens of milliseconds for ~1000 faces), which every renderer
//! process would otherwise repeat on its first text that needs an installed font.
//! Like fontconfig's cache, it is keyed by directory modification times: adding,
//! removing or renaming a font changes its directory's mtime and forces a rescan.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Bump when the format or the scan changes.
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    /// Every directory holding a face, their ancestors, and the fontconfig
    /// configuration, with modification times (`None` when missing).
    stamps: Vec<(PathBuf, Option<(u64, u32)>)>,
    faces: Vec<CachedFace>,
}

#[derive(Serialize, Deserialize)]
struct CachedFace {
    path: PathBuf,
    index: u32,
    /// Family names in fontdb order, and whether each is the US English name.
    families: Vec<(String, bool)>,
    post_script_name: String,
    style: u8,
    weight: u16,
    stretch: u16,
    monospaced: bool,
}

/// Every installed font, from the cache when it is still valid; otherwise scans and
/// rewrites the cache. Faces keep the scan's order, so ids and choices match a scan.
pub(super) fn system_font_database() -> fontdb::Database {
    let path = cache_path();
    if let Some(db) = path.as_deref().and_then(load) {
        return db;
    }
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    if let Some(path) = path {
        store(&path, &db);
    }
    db
}

fn cache_path() -> Option<PathBuf> {
    if std::env::var_os("AERO_NO_FONT_CACHE").is_some() {
        return None;
    }
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".cache")))?;
    Some(
        base.join("aero")
            .join(format!("system-fonts-v{VERSION}.json")),
    )
}

fn stamp(path: &Path) -> Option<(u64, u32)> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let since = modified.duration_since(UNIX_EPOCH).ok()?;
    Some((since.as_secs(), since.subsec_nanos()))
}

/// The fontconfig configuration that decides which directories are scanned.
fn config_paths() -> Vec<PathBuf> {
    let mut paths = vec![
        PathBuf::from("/etc/fonts/fonts.conf"),
        PathBuf::from("/etc/fonts/conf.d"),
        PathBuf::from("/usr/share/fonts"),
        PathBuf::from("/usr/local/share/fonts"),
    ];
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".config")));
    if let Some(config) = config {
        paths.push(config.join("fontconfig/fonts.conf"));
        paths.push(config.join("fontconfig/conf.d"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        paths.push(Path::new(&home).join(".local/share/fonts"));
        paths.push(Path::new(&home).join(".fonts"));
    }
    paths
}

fn load(path: &Path) -> Option<fontdb::Database> {
    let cache: Cache = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    if cache.version != VERSION || cache.stamps.iter().any(|(p, s)| stamp(p) != *s) {
        return None;
    }
    let mut db = fontdb::Database::new();
    for face in cache.faces {
        db.push_face_info(fontdb::FaceInfo {
            id: fontdb::ID::dummy(),
            source: fontdb::Source::File(face.path),
            index: face.index,
            families: face
                .families
                .into_iter()
                .map(|(name, english)| {
                    let language = if english {
                        fontdb::Language::English_UnitedStates
                    } else {
                        fontdb::Language::Unknown
                    };
                    (name, language)
                })
                .collect(),
            post_script_name: face.post_script_name,
            style: match face.style {
                1 => fontdb::Style::Italic,
                2 => fontdb::Style::Oblique,
                _ => fontdb::Style::Normal,
            },
            weight: fontdb::Weight(face.weight),
            stretch: stretch_from_number(face.stretch),
            monospaced: face.monospaced,
        });
    }
    Some(db)
}

fn stretch_from_number(n: u16) -> fontdb::Stretch {
    use fontdb::Stretch::*;
    [
        UltraCondensed,
        ExtraCondensed,
        Condensed,
        SemiCondensed,
        Normal,
        SemiExpanded,
        Expanded,
        ExtraExpanded,
        UltraExpanded,
    ]
    .get(usize::from(n).wrapping_sub(1))
    .copied()
    .unwrap_or(Normal)
}

/// Writes the cache (best effort: an unwritable cache only costs a rescan).
fn store(path: &Path, db: &fontdb::Database) {
    let roots = config_paths();
    let mut faces = Vec::new();
    let mut dirs = std::collections::BTreeSet::new();
    for face in db.faces() {
        // Only file-backed faces can be cached; anything else means a partial cache.
        let fontdb::Source::File(file) = &face.source else {
            return;
        };
        // Directories up to the font root, which is stamped with the configuration: a
        // new subdirectory changes its parent's mtime. Faces outside every known root
        // stamp only their own directory.
        let mut ancestors = file.ancestors().skip(1);
        dirs.extend(ancestors.next());
        for dir in ancestors {
            if roots.iter().any(|r| r == dir) || !roots.iter().any(|r| dir.starts_with(r)) {
                break;
            }
            dirs.insert(dir);
        }
        faces.push(CachedFace {
            path: file.clone(),
            index: face.index,
            families: face
                .families
                .iter()
                .map(|(name, language)| {
                    (
                        name.clone(),
                        *language == fontdb::Language::English_UnitedStates,
                    )
                })
                .collect(),
            post_script_name: face.post_script_name.clone(),
            style: match face.style {
                fontdb::Style::Normal => 0,
                fontdb::Style::Italic => 1,
                fontdb::Style::Oblique => 2,
            },
            weight: face.weight.0,
            stretch: face.stretch.to_number(),
            monospaced: face.monospaced,
        });
    }
    let stamps = dirs
        .into_iter()
        .map(Path::to_path_buf)
        .chain(roots)
        .map(|p| {
            let s = stamp(&p);
            (p, s)
        })
        .collect();
    let cache = Cache {
        version: VERSION,
        stamps,
        faces,
    };
    let Some(dir) = path.parent() else { return };
    let Ok(json) = serde_json::to_vec(&cache) else {
        return;
    };
    // Write then rename, so concurrent renderers never read a partial file.
    let temp = dir.join(format!(".system-fonts-{}.tmp", std::process::id()));
    let written = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&temp, json))
        .and_then(|()| std::fs::rename(&temp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_database_round_trips_and_invalidates() {
        let dir = std::env::temp_dir().join(format!("aero-font-cache-{}", std::process::id()));
        let fonts = dir.join("fonts");
        std::fs::create_dir_all(&fonts).unwrap();
        let font = fonts.join("DejaVuSans.ttf");
        std::fs::write(
            &font,
            super::super::text::bundled_font_data().next().unwrap(),
        )
        .unwrap();
        let mut scanned = fontdb::Database::new();
        scanned.load_fonts_dir(&fonts);
        assert_eq!(scanned.len(), 1);
        let cache = dir.join("cache.json");
        store(&cache, &scanned);
        let loaded = load(&cache).expect("fresh cache loads");
        let summary = |db: &fontdb::Database| {
            db.faces()
                .map(|f| {
                    let fontdb::Source::File(path) = &f.source else {
                        panic!("file source")
                    };
                    format!(
                        "{path:?} {} {:?} {} {:?} {:?} {:?} {}",
                        f.index,
                        f.families,
                        f.post_script_name,
                        f.style,
                        f.weight,
                        f.stretch,
                        f.monospaced
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(summary(&loaded), summary(&scanned));
        // A new file changes the directory's mtime, so the cache no longer applies.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(fonts.join("other.ttf"), b"").unwrap();
        assert!(load(&cache).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
