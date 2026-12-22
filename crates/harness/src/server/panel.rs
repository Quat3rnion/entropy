use super::http_header;
use percent_encoding::percent_decode_str;
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};
use tiny_http::{Method, Request, Response};

/// The panel shows agent and plugin pages only in `srcdoc` frames, which this
/// policy does not affect. It stops such a frame from opening any address, and
/// other sites from showing the panel in a frame.
const FRAME_POLICY: &str = "frame-src 'none'; frame-ancestors 'none'";

pub(super) struct Panel(PathBuf);

impl Panel {
    pub(super) fn open(root: &Path) -> io::Result<Self> {
        let panel = Self(root.canonicalize()?);
        panel.file("index.html")?;
        Ok(panel)
    }

    fn file(&self, relative: &str) -> io::Result<(File, u64)> {
        let path = self.0.join(relative).canonicalize()?;
        if !path.starts_with(&self.0) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let metadata = fs::metadata(&path)?;
        if !metadata.is_file() {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok((File::open(path)?, metadata.len()))
    }

    pub(super) fn respond(&self, request: Request, route: &str) {
        if !matches!(request.method(), Method::Get | Method::Head) {
            let _ = request
                .respond(Response::empty(405).with_header(http_header("Allow", "GET, HEAD")));
            return;
        }
        let Ok(decoded) = percent_decode_str(route).decode_utf8() else {
            let _ = request.respond(Response::empty(400));
            return;
        };
        if !decoded.starts_with('/')
            || decoded.starts_with("//")
            || decoded.contains(['\\', '%'])
            || decoded.chars().any(char::is_control)
            || decoded.split('/').any(|part| part.starts_with('.'))
        {
            let _ = request.respond(Response::empty(400));
            return;
        }
        let relative = decoded.trim_matches('/');
        // Encoded spellings of the reserved API prefix are not panel routes.
        if relative.split('/').next() == Some("api") {
            let _ = request.respond(Response::empty(404));
            return;
        }
        let mut name = if relative.is_empty() {
            "index.html"
        } else {
            relative
        };
        let mut file = self.file(name);
        if matches!(&file, Err(error) if error.kind() == io::ErrorKind::NotFound)
            && Path::new(name).extension().is_none()
            && name != "assets"
            && !name.starts_with("assets/")
            && request.headers().iter().any(|header| {
                header.field.equiv("Accept")
                    && header.value.as_str().split(',').any(|entry| {
                        entry
                            .split(';')
                            .next()
                            .is_some_and(|mime| mime.trim() == "text/html")
                    })
            })
        {
            name = "index.html";
            file = self.file(name);
        }
        let Ok((file, size)) = file else {
            let _ = request.respond(Response::empty(404));
            return;
        };
        let (media, cache) = metadata(name);
        let mut headers = vec![
            http_header("Content-Type", media),
            http_header("Cache-Control", cache),
            http_header("X-Content-Type-Options", "nosniff"),
            http_header("Vary", "Accept"),
        ];
        if media.starts_with("text/html") {
            headers.push(http_header("Content-Security-Policy", FRAME_POLICY));
        }
        let response = Response::new(200.into(), headers, file, usize::try_from(size).ok(), None);
        let _ = request.respond(response);
    }
}

fn metadata(name: &str) -> (&'static str, &'static str) {
    let (stem, suffix) = name.rsplit_once('.').unwrap_or((name, ""));
    let hashed = stem.strip_prefix("assets/").is_some_and(|s| {
        let bytes = s.as_bytes();
        bytes.len() > 9
            && bytes[bytes.len() - 9] == b'-'
            && bytes[bytes.len() - 8..]
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    });
    let media = match suffix {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    };
    let cache = if hashed && suffix != "html" {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (media, cache)
}
