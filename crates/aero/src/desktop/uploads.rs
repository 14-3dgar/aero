//! Files the user chose for a page's file input: read whole and handed to
//! the renderer, which makes `File` objects of them.

use std::path::{Path, PathBuf};

use aero::script::process::ChosenFile;
use base64::Engine;

/// The most one choice may hold in total; past it the choice fails (as if
/// canceled), since every byte crosses to the renderer.
const LIMIT: u64 = 256 << 20;

/// Reads `paths`; `None` when one cannot be read or they are too large.
pub(super) fn read(paths: &[PathBuf]) -> Option<Vec<ChosenFile>> {
    let mut total = 0u64;
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let metadata = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
        total += metadata.len();
        if total > LIMIT {
            eprintln!("aero: the chosen files are over {} MiB", LIMIT >> 20);
            return None;
        }
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) => {
                eprintln!("aero: cannot read {}: {error}", path.display());
                return None;
            }
        };
        let last_modified_ms = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0., |since| since.as_millis() as f64);
        files.push(ChosenFile {
            name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            mime: mime(path).into(),
            last_modified_ms,
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        });
    }
    Some(files)
}

/// The MIME type of common file kinds, by extension ("" when unknown, as
/// browsers report it).
fn mime(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "ico" => "image/vnd.microsoft.icon",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "json" => "application/json",
        "xml" => "application/xml",
        "txt" | "text" | "log" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "md" => "text/markdown",
        "mp3" => "audio/mpeg",
        "ogg" | "oga" => "audio/ogg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "odt" => "application/vnd.oasis.opendocument.text",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_files_with_type_and_content() {
        let dir = std::env::temp_dir().join(format!("aero-uploads-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Notes.TXT");
        std::fs::write(&path, b"hi\0there").unwrap();
        let files = super::read(&[path]).unwrap();
        assert_eq!(files[0].name, "Notes.TXT");
        assert_eq!(files[0].mime, "text/plain");
        assert_eq!(files[0].data, "aGkAdGhlcmU=");
        assert!(super::read(&[dir.join("missing")]).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
