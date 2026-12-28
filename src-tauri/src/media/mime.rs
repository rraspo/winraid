//! Content types of remote files, by extension (`MIME_BY_EXT` and
//! `mimeForPath` in `electron/main.js`).

/// The content type for a path, by its last extension, case-insensitive:
///
/// | extension | type |
/// |---|---|
/// | jpg, jpeg | image/jpeg |
/// | png | image/png |
/// | gif | image/gif |
/// | webp | image/webp |
/// | svg | image/svg+xml |
/// | bmp | image/bmp |
/// | mp4, m4v | video/mp4 |
/// | webm | video/webm |
/// | mov | video/quicktime |
/// | mkv | video/x-matroska |
/// | mp3 | audio/mpeg |
/// | flac | audio/flac |
/// | wav | audio/wav |
/// | aac | audio/aac |
/// | ogg | audio/ogg |
/// | m4a | audio/mp4 |
/// | opus | audio/ogg; codecs=opus |
/// | pdf | application/pdf |
/// | txt | text/plain; charset=utf-8 |
/// | json | application/json |
/// | xml | application/xml |
/// | avif, heic, heif | image/avif, image/heic, image/heif |
/// | ico | image/x-icon |
/// | tif, tiff | image/tiff |
/// | avi, wmv, flv | video/x-msvideo, video/x-ms-wmv, video/x-flv |
/// | mpg, mpeg | video/mpeg |
/// | ogv, 3gp | video/ogg, video/3gpp |
/// | oga, weba, wma | audio/ogg, audio/webm, audio/x-ms-wma |
/// | aif, aiff | audio/aiff |
/// | mka | audio/x-matroska |
/// | md, log, yml, yaml, ini, conf, toml | text/plain; charset=utf-8 |
/// | csv | text/csv; charset=utf-8 |
///
/// Anything else, and a path without a dot, is `application/octet-stream`.
/// The extension is what follows the last `.` of the whole path, so a dot in
/// a folder name never counts: `/a.mp4/readme` is octet-stream.
pub fn mime_for_path(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path);
    let Some((_, extension)) = name.rsplit_once('.') else { return "application/octet-stream" };
    match extension.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "aac" => "audio/aac",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "opus" => "audio/ogg; codecs=opus",
        "pdf" => "application/pdf",
        "txt" => "text/plain; charset=utf-8",
        "json" => "application/json",
        "xml" => "application/xml",
        "avif" => "image/avif",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "ico" => "image/x-icon",
        "tif" | "tiff" => "image/tiff",
        "avi" => "video/x-msvideo",
        "wmv" => "video/x-ms-wmv",
        "flv" => "video/x-flv",
        "mpg" | "mpeg" => "video/mpeg",
        "ogv" => "video/ogg",
        "3gp" => "video/3gpp",
        "oga" => "audio/ogg",
        "weba" => "audio/webm",
        "wma" => "audio/x-ms-wma",
        "aif" | "aiff" => "audio/aiff",
        "mka" => "audio/x-matroska",
        "md" | "log" | "yml" | "yaml" | "ini" | "conf" | "toml" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        _ => "application/octet-stream",
    }
}
