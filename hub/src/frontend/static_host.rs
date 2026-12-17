//! HTTP asset delivery, ETag revalidation, icon stamping, and CSP sandboxing.

use std::{borrow::Cow, io::Read};

use axum::{body::Bytes, http::{HeaderValue, Uri}, response::Redirect};
use base64::{engine::general_purpose::STANDARD, Engine};

use super::theme_pkg::{external_theme_dist, ThemeDir};
use crate::api::{accepts, answer, endpoint::*};

// A dev build can have empty tables; the payload type and generated
// indexes are private to the lookup. Even a plain asset borrows its bytes.
mod packed_assets {
    #[allow(dead_code)]
    pub(super) enum Body {
        Raw(&'static [u8]),
        Compressed { br: &'static [u8], gzip: &'static [u8] },
    }

    pub(super) type Table = &'static [(&'static str, Body)];
    include!(concat!(env!("OUT_DIR"), "/packed.rs"));

    pub(super) fn lookup<'a>(table: &'a [(&str, Body)], path: &str) -> Option<&'a Body> {
        table.binary_search_by_key(&path, |entry| entry.0).ok().map(|index| &table[index].1)
    }
}

use packed_assets::Body;

const SANDBOX_SHIM: &str = concat!("<script>", include_str!("sandbox.js"), "</script>");

const CSP_SANDBOX_DOC: &str = "sandbox allow-scripts allow-popups allow-forms; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";
const CSP_SANDBOX_SUB: &str = "sandbox; frame-ancestors 'none'";
const CSP_TRUSTED: &str = "frame-ancestors 'none'";
const CSP_ICON: &str = "default-src 'none'; style-src 'unsafe-inline'; sandbox";

const FALLBACK_SW: &str = r#"self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()));
self.addEventListener('push', (e) => {
  let d = { title: 'RustProbe', body: '', url: '/' };
  try { if (e.data) Object.assign(d, e.data.json()); } catch (_) {}
  e.waitUntil(self.registration.showNotification(d.title || 'RustProbe', {
    body: d.body || '',
    icon: '/apple-touch-icon.png',
    badge: '/favicon.svg',
    data: { url: d.url || '/' }
  }));
});
self.addEventListener('notificationclick', (e) => {
  e.notification.close();
  const url = (e.notification.data && e.notification.data.url) || '/';
  e.waitUntil(self.clients.openWindow(url));
});
"#;

// Paths which appear in HTML are versioned; legacy URL aliases are served but not stamped.
const ICONS: [(&str, [&str; 2], &str); 2] = [
    ("favicon", ["favicon.svg", "admin/favicon.svg"], "favicon.ico"),
    ("touch_icon", ["apple-touch-icon.png", "admin/apple-touch-icon.png"], "apple-touch-icon-precomposed.png"),
];

fn icon_key(path: &str) -> Option<&'static str> {
    ICONS.iter().find_map(|(key, html, alias)| (html.contains(&path) || path == *alias).then_some(*key))
}

const MAX_ICON_BYTES: usize = 20 * 1024;
type HtmlRewriter<'a> = &'a dyn Fn(Vec<u8>) -> Vec<u8>;

pub async fn serve((State(app), headers): SiteRequest, uri: Uri) -> Response {
    let rel = uri.path().trim_start_matches('/');
    AssetRequest::new(&headers).dispatch(&app, rel, uri.query(), &|doc| stamp_icons(&app, doc))
}

pub fn site_icon(raw: &str) -> Result<(&'static str, Vec<u8>), &'static str> {
    const BAD_FORMAT: &str = "站点图标只支持 PNG、ICO、SVG、WebP、JPEG、GIF";

    let (_, b64) = raw.strip_prefix("data:image/")
        .and_then(|image| image.split_once(";base64,"))
        .ok_or(BAD_FORMAT)?;
    let decoded = STANDARD
        .decode(b64)
        .map_err(|_| BAD_FORMAT)?;
    const TOO_LARGE: &str = "站点图标不能超过 20 KiB";
    if decoded.len() > MAX_ICON_BYTES {
        return Err(TOO_LARGE);
    }
    let mime = sniff_icon_mime(&decoded).ok_or(BAD_FORMAT)?;
    Ok((mime, decoded))
}

fn sniff_icon_mime(buf: &[u8]) -> Option<&'static str> {
    match buf {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0, 0, 1, 0, ..] => Some("image/x-icon"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ if std::str::from_utf8(buf).is_ok_and(|s| s.contains("<svg")) => Some("image/svg+xml"),
        _other => Option::None,
    }
}

fn extract_host_domain(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::HOST)?.to_str().ok()?.trim();
    let bare = match raw.strip_prefix('[') {
        Some(v6) => v6.split_once(']')?.0,
        None => raw.rsplit_once(':').filter(|(host, _)| !host.contains(':')).map_or(raw, |(host, _)| host),
    };
    let norm = bare.trim().trim_end_matches('.').to_ascii_lowercase();
    (!norm.is_empty()).then_some(norm)
}

fn insert_after_head_tag(html: Vec<u8>, snippet: &str, script_fallback: bool) -> Vec<u8> {
    let mut bytes = html;
    let Ok(text) = std::str::from_utf8(&bytes) else { return bytes };
    // Only inspect possible tag starts. Keep the original UTF-8 bytes and
    // remember the first script in case the document has no usable head.
    let mut fallback = (!script_fallback).then_some(0);
    let head = text.match_indices('<').find_map(|(idx, _)| {
        let tail = &text.as_bytes()[idx..];
        if fallback.is_none() && tail.get(..7).is_some_and(|s| s.eq_ignore_ascii_case(b"<script")) {
            fallback = Some(idx);
        }
        if tail.get(..5).is_some_and(|s| s.eq_ignore_ascii_case(b"<head"))
            && matches!(tail.get(5).copied(), Some(b'>' | b' ' | b'\t' | b'\r' | b'\n'))
        {
            return tail.iter().position(|&b| b == b'>').map(|end| idx + end + 1);
        }
        None
    });
    if let Some(idx) = head.or(fallback) {
        bytes.splice(idx..idx, snippet.bytes());
    }
    bytes
}

fn attach_status_slug(slug: &str, html: Vec<u8>) -> Vec<u8> {
    if !slug
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return html;
    }
    let tag = format!("<meta name=\"rustprobe-status-slug\" content=\"{slug}\">");
    insert_after_head_tag(html, &tag, false)
}

enum AssetPolicy {
    Panel,
    Public,
    Sandbox { document: bool },
    Icon,
}

fn asset_headers(mut res: Response, policy: AssetPolicy) -> Response {
    let hdrs = res.headers_mut();
    hdrs.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    hdrs.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if !matches!(policy, AssetPolicy::Panel) {
        hdrs.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    }
    let csp = match policy {
        AssetPolicy::Sandbox { document: true } => CSP_SANDBOX_DOC,
        AssetPolicy::Sandbox { document: false } => CSP_SANDBOX_SUB,
        AssetPolicy::Icon => CSP_ICON,
        AssetPolicy::Panel | AssetPolicy::Public => {
            if hdrs.contains_key(header::CONTENT_SECURITY_POLICY) {
                return res;
            }
            CSP_TRUSTED
        }
    };
    hdrs.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(csp));
    res
}

fn render_manifest(app: &App) -> Response {
    let title = app
        .db
        .get("site_name")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "RustProbe".into());
    let doc = serde_json::json!({
        "name": title,
        "short_name": title,
        "start_url": "/",
        "display": "standalone",
        "background_color": "#090d16",
        "theme_color": "#090d16",
        "icons": [
            { "src": "/apple-touch-icon.png", "sizes": "180x180", "type": "image/png" },
            { "src": "/favicon.svg", "sizes": "any", "type": "image/svg+xml" }
        ]
    });
    public_resource("application/manifest+json; charset=utf-8", doc.to_string().into())
}

fn public_resource(mime: &'static str, body: Bytes) -> Response {
    let headers = [(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "no-cache")];
    asset_headers((headers, body).into_response(), AssetPolicy::Public)
}

fn embedded_bytes(bytes: Cow<'static, [u8]>) -> Bytes {
    match bytes {
        Cow::Borrowed(raw) => Bytes::from_static(raw),
        Cow::Owned(raw) => Bytes::from(raw),
    }
}

fn render_service_worker() -> Response {
    let script = ThemeBundle::get("sw.js")
        .map(|f| embedded_bytes(f.data))
        .unwrap_or_else(|| Bytes::from_static(FALLBACK_SW.as_bytes()));
    let mut script = public_resource("application/javascript; charset=utf-8", script);
    script.headers_mut().insert("service-worker-allowed", HeaderValue::from_static("/"));
    script
}

struct AssetRequest<'a> {
    headers: &'a HeaderMap,
    known: Option<&'a str>,
}

impl<'a> AssetRequest<'a> {
    fn new(headers: &'a HeaderMap) -> Self {
        let etag = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok());
        Self { headers, known: etag }
    }

    fn dispatch(&self, app: &App, path: &str, query: Option<&str>, rewrite: HtmlRewriter) -> Response {
        match path {
            "manifest.webmanifest" => return render_manifest(app),
            "sw.js" => return render_service_worker(),
            _ if path == "api" || path.starts_with("api/") => {
                return answer(StatusCode::NOT_FOUND, format!("没有这个接口：/{path}"))
            }
            "admin" | "admin/" => {
                let dest = query.map_or_else(|| "/admin/nodes".into(), |q| format!("/admin/nodes?{q}"));
                return asset_headers(Redirect::to(&dest).into_response(), AssetPolicy::Panel);
            }
            _other => {}
        }
        let custom_icon = || {
            let key = icon_key(path)?;
            let setting = app.db.get(key).filter(|value| !value.is_empty())?;
            site_icon(&setting).ok()
        };
        if let Some((mime, bytes)) = (query != Some("theme")).then(custom_icon).flatten() {
            return icon_response(path, mime, bytes, self.known);
        }

        if let Some(sub) = path.strip_prefix("admin/") {
            return self.embedded::<AdminBundle>(sub, rewrite);
        }

        let builtin = |name: &str, transform: HtmlRewriter| self.embedded::<ThemeBundle>(name, transform);
        if (path == "s" || path.starts_with("s/")) && !path.contains('.') {
            return builtin("index.html", rewrite);
        }
        if let Some(sp) = extract_host_domain(self.headers)
            .and_then(|h| app.db.status_page_by_domain(&h).ok().flatten())
        {
            return builtin(path, &|html| attach_status_slug(&sp.slug, rewrite(html)));
        }

        let selected = app.db.get("theme").unwrap_or_default();
        external_theme_dist(&app.web.themes, &selected)
            .and_then(|dir| self.disk_theme(&dir, path, rewrite))
            .unwrap_or_else(|| builtin(path, rewrite))
    }
}

fn stamp_icons(hub: &App, html: Vec<u8>) -> Vec<u8> {
    let mut doc = match String::from_utf8(html) {
        Ok(s) => s,
        Err(err) => return err.into_bytes(),
    };
    let empty_hdrs = HeaderMap::new();
    let local = AssetRequest::new(&empty_hdrs);
    for target in ICONS.into_iter().flat_map(|(_, paths, _)| paths) {
        let needle = format!("\"/{target}\"");
        if doc.contains(&needle) {
            let probe = local.dispatch(hub, target, None, &|b| b);
            if let Some(etag) = probe.headers().get(header::ETAG).and_then(|v| v.to_str().ok()) {
                let tag = etag.trim_matches('"');
                let ver = tag.get(..8).unwrap_or(tag);
                doc = doc.replace(&needle, &format!("\"/{target}?v={ver}\""));
            }
        }
    }
    doc.into_bytes()
}

fn icon_response(path: &str, mime: &'static str, data: Vec<u8>, known: Option<&str>) -> Response {
    let mut res = build_file_response(path, data, known);
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    asset_headers(res, AssetPolicy::Icon)
}

fn is_hashed_asset(rel: &str) -> bool {
    rel.starts_with("assets/")
}

fn is_html_doc(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm")
    })
}

const INDEX: &str = "index.html";

fn asset_path(requested: &str) -> &str {
    match requested.is_empty() {
        true => INDEX,
        false => requested,
    }
}

// Only navigations fall back to the SPA. Missing icons on disk must pass
// through to the embedded bundle, which handles its own icon fallback.
fn resolve_asset<T>(
    path: &str,
    external: bool,
    read: impl Fn(&str) -> Option<T>,
) -> Option<(&str, T)> {
    read(path).map(|asset| (path, asset)).or_else(|| {
        match (is_hashed_asset(path), external && icon_key(path).is_some()) {
            (false, false) => read(INDEX).map(|index| (INDEX, index)),
            _other => Option::None,
        }
    })
}

trait Bundle: rust_embed::RustEmbed {
    const TABLE: packed_assets::Table;
    const MISSING: &'static str;
    const POLICY: AssetPolicy;
}

// Keep the on-disk root, precompressed table and response policy together.
macro_rules! bundle {
    ($name:ident, $root:tt, $table:ident, $policy:ident, $missing:literal) => {
        #[derive(rust_embed::RustEmbed)]
        #[folder = $root]
        #[cfg_attr(packed_assets, exclude = "assets/*")]
        struct $name;

        impl Bundle for $name {
            const TABLE: packed_assets::Table = packed_assets::$table;
            const MISSING: &'static str = $missing;
            const POLICY: AssetPolicy = AssetPolicy::$policy;
        }
    };
}

bundle!(AdminBundle, "../web-admin/dist", ADMIN, Panel, "面板没有构建，在 web-admin/ 下运行 npm run build");
bundle!(ThemeBundle, "../web-theme/dist", THEME, Public, "默认主题没有构建，在 web-theme/ 下运行 npm run build");

impl AssetRequest<'_> {
    fn embedded<B: Bundle>(&self, requested: &str, rewrite: HtmlRewriter) -> Response {
        let path = asset_path(requested);
        let resp = serve_precompressed(B::TABLE, path, self.headers).unwrap_or_else(|| {
            match resolve_asset(path, false, B::get) {
                Some((name, file)) => {
                    let body = match name {
                        INDEX => Bytes::from(rewrite(file.data.into_owned())),
                        _ => embedded_bytes(file.data),
                    };
                    build_file_response(name, body, self.known)
                }
                None if is_hashed_asset(path) => answer(StatusCode::NOT_FOUND, format!("没有这个文件：/{path}")),
                None => answer(StatusCode::NOT_FOUND, B::MISSING),
            }
        });
        asset_headers(resp, B::POLICY)
    }

    fn disk_theme(&self, dist: &ThemeDir, requested: &str, rewrite: HtmlRewriter) -> Option<Response> {
        let path = asset_path(requested);
        if is_hashed_asset(path) && !path.ends_with(".gz") {
            // A sidecar never stands in for a missing or out-of-root original.
            let raw = dist.file(path)?;
            let sidecar = dist.file(&format!("{path}.gz"));
            let gzip = sidecar
                .as_ref()
                .filter(|_| accepts(self.headers, "gzip"))
                .and_then(|file| std::fs::read(file).ok());
            let res = match gzip {
                Some(data) => negotiated_response(path, data, Some("gzip")),
                None if sidecar.is_some() => negotiated_response(path, std::fs::read(raw).ok()?, None),
                None => build_file_response(path, std::fs::read(raw).ok()?, self.known),
            };
            return Some(asset_headers(res, AssetPolicy::Sandbox { document: false }));
        }

        let (path, raw) = resolve_asset(path, true, |key| dist.read(key))?;
        let document = is_html_doc(path);
        let body = match (document, path) {
            (true, INDEX) => insert_after_head_tag(rewrite(raw), SANDBOX_SHIM, true),
            (true, _) => insert_after_head_tag(raw, SANDBOX_SHIM, true),
            (false, _) => raw,
        };
        Some(asset_headers(build_file_response(path, body, self.known), AssetPolicy::Sandbox { document }))
    }
}

fn serve_precompressed(
    table: &[(&str, Body)],
    path: &str,
    req_headers: &HeaderMap,
) -> Option<Response> {
    let (br, gzip) = match *packed_assets::lookup(table, path)? {
        Body::Raw(bytes) => return Some(build_file_response(path, Bytes::from_static(bytes), None)),
        Body::Compressed { br, gzip } => (br, gzip),
    };
    for (coding, payload) in [("br", br), ("gzip", gzip)] {
        if accepts(req_headers, coding) {
            return Some(negotiated_response(path, Bytes::from_static(payload), Some(coding)));
        }
    }
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(gzip).read_to_end(&mut raw).ok()?;
    Some(negotiated_response(path, raw, None))
}

// Identity also varies by Accept-Encoding when the resource has a sidecar.
fn negotiated_response(path: &str, payload: impl Into<Bytes>, encoding: Option<&'static str>) -> Response {
    let mut res = build_file_response(path, payload, None);
    let hdrs = res.headers_mut();
    if let Some(coding) = encoding {
        hdrs.insert(header::CONTENT_ENCODING, HeaderValue::from_static(coding));
    }
    hdrs.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    res
}

fn build_file_response(rel: &str, data: impl Into<Bytes>, known: Option<&str>) -> Response {
    let body: Bytes = data.into();
    let guessed = mime_guess::from_path(rel).first_or_octet_stream();
    let content = (header::CONTENT_TYPE, guessed.as_ref());
    if is_hashed_asset(rel) {
        let immutable = (header::CACHE_CONTROL, "public, max-age=31536000, immutable");
        return ([content, immutable], body).into_response();
    }

    let digest = crate::crypto::sha256_bytes(&body);
    let etag = format!("\"{}\"", hex::encode(&digest[..16]));
    let headers = [content, (header::CACHE_CONTROL, "no-cache"), (header::ETAG, etag.as_str())];
    match known {
        Some(tag) if tag == etag => (StatusCode::NOT_MODIFIED, headers).into_response(),
        _ => (headers, body).into_response(),
    }
}

scenarios! {
    shared {
        use crate::frontend::fixture::{app_at, manifest, Package};
        use crate::frontend::theme_pkg::{install, themes};

        fn accept(encoding: &'static str) -> HeaderMap {
            let mut hdrs = HeaderMap::new();
            if !encoding.is_empty() {
                hdrs.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(encoding));
            }
            hdrs
        }

        fn header_value(res: &Response, key: header::HeaderName) -> Option<String> {
            res.headers().get(key).map(|v| v.to_str().unwrap().to_owned())
        }

        async fn response_bytes(res: Response) -> Bytes {
            axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap()
        }
    }

    @task {
        precompressed_asset_negotiates_encoding {
            let plain_js = b"console.log('packed');".repeat(40);
            static SCRIPT: std::sync::OnceLock<Bytes> = std::sync::OnceLock::new();
            let gzip = SCRIPT.get_or_init(|| crate::api::gzip_bytes(&plain_js).expect("gzip fixture")).as_ref();
            let br = b"brotli bytes".as_slice();
            let tbl = &[
                ("assets/a.js", Body::Compressed { br, gzip }),
                ("assets/b.png", Body::Raw(b"png bytes")),
            ];

            for (offer, encoding, payload) in [
                ("gzip, deflate, br, zstd", Some("br"), br),
                ("gzip, deflate", Some("gzip"), gzip),
                ("br;q=0, x-gzip", Some("gzip"), gzip),
                ("", None, plain_js.as_slice()),
                ("identity", None, &plain_js),
                ("br;q=0, gzip;q=0", None, &plain_js),
                ("*", None, &plain_js),
            ] {
                let response = serve_precompressed(tbl, "assets/a.js", &accept(offer)).unwrap();
                let actual = header_value(&response, header::CONTENT_ENCODING);
                assert_eq!(actual.as_deref(), encoding, "offer={offer}");
                assert_eq!(response.headers()[header::VARY], "accept-encoding");
                assert_eq!(response.headers()[header::CONTENT_TYPE], "text/javascript");
                assert_eq!(response_bytes(response).await.as_ref(), payload, "offer={offer}");
            }

            let png = serve_precompressed(tbl, "assets/b.png", &HeaderMap::new()).unwrap();
            assert!(png.headers().get(header::CONTENT_ENCODING).is_none());
            assert!(serve_precompressed(tbl, "assets/none.js", &HeaderMap::new()).is_none());
        }
    }

    @check {
        etag_revalidation_and_icon_validation_and_stamping {
            let etag_of = |res: &Response| header_value(res, header::ETAG);
            let r1 = build_file_response("index.html", b"<html>default</html>".to_vec(), None);
            let tag = etag_of(&r1).unwrap();
            assert_eq!(build_file_response("index.html", b"<html>default</html>".to_vec(), Some(&tag)).status(), StatusCode::NOT_MODIFIED);
            let r2 = build_file_response("index.html", b"<html>other</html>".to_vec(), Some(&tag));
            assert_eq!(r2.status(), StatusCode::OK);
            assert_ne!(etag_of(&r2), Some(tag));

            let hashed = build_file_response("assets/main-abc.js", b"1".to_vec(), None);
            assert_eq!(etag_of(&hashed), None);

            let data_url = |kind: &str, raw: &[u8]| {
                format!("data:image/{kind};base64,{}", STANDARD.encode(raw))
            };
            let png_bytes = b"\x89PNG\r\n\x1a\n....";
            let icons: [(&str, &[u8], &str); 6] = [
                ("png", png_bytes, "image/png"),
                ("x-icon", b"\0\0\x01\0rest", "image/x-icon"),
                ("png", b"<svg xmlns='http://www.w3.org/2000/svg'/>", "image/svg+xml"),
                ("webp", b"RIFF\0\0\0\0WEBPVP8 ", "image/webp"),
                ("png", b"\xff\xd8\xff\xe0\0\x10JFIF", "image/jpeg"),
                ("png", b"GIF89a\x01\0\x01\0", "image/gif"),
            ];
            for (declared, body, detected) in icons {
                let (mime, bytes) = site_icon(&data_url(declared, body)).unwrap();
                assert_eq!(mime, detected);
                assert_eq!(bytes, body);
            }
            assert!(site_icon(&data_url("png", b"<html><script>")).is_err());
            assert!(site_icon(&data_url("png", &[png_bytes.as_slice(), &[0; MAX_ICON_BYTES]].concat())).is_err());

            let app = App::isolated();
            let tpl = br#"<link rel="icon" href="/favicon.svg" /><link rel="apple-touch-icon" href="/apple-touch-icon.png" />"#;
            let render = || String::from_utf8(stamp_icons(&app, tpl.to_vec())).unwrap();
            let before = render();
            assert!(before.contains("href=\"/favicon.svg?v=") && before.contains("href=\"/apple-touch-icon.png?v="));
            app.db.set("favicon", "data:image/png;base64,iVBORw0KGgo=")?;
            let stamped = render();
            assert_ne!(stamped, before);
            let after_tail = stamped.split("apple-touch-icon.png").nth(1);
            assert_eq!(after_tail, before.split("apple-touch-icon.png").nth(1));
        }
    }

    @task(tmp = crate::TempDir::new("sandbox-theme")) {
        sandbox_shim_csp_and_sidecar_gzip_for_external_theme {
            let base = &tmp.0;
            let html = b"<!doctype html><html><head><title>RustProbe</title></head><body>ok</body></html>";
            let js = b"console.log('sample theme bundle');".repeat(32);

            let mut archive = Package::theme(&manifest("RustProbe", "sample", "1"), html, 0o644);
            archive.file("dist/assets/app-123.js", &js, 0o644);
            install(base, archive.finish().as_slice(), None).unwrap();
            assert!(base.join("sample/dist/assets/app-123.js.gz").is_file());

            let shared = app_at(base);
            shared.db.set("theme", "sample")?;
            let get = |path: &str, headers| serve((State(shared.clone()), headers), path.parse().unwrap());
            let doc_res = get("/", HeaderMap::new()).await;
            let csp = doc_res.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
            assert!(csp.contains("sandbox allow-scripts") && !csp.contains("allow-same-origin"));
            assert!(csp.contains("object-src 'none'") && csp.contains("base-uri 'none'") && !csp.contains("connect-src"));
            assert_eq!(doc_res.headers()[header::X_FRAME_OPTIONS], "DENY");
            assert_eq!(doc_res.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            assert_eq!(doc_res.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
            let doc_bytes = response_bytes(doc_res).await;
            let doc_text = String::from_utf8(doc_bytes.to_vec()).unwrap();
            assert!(doc_text.contains("<head><script>(function(){"));
            assert!(doc_text.contains("__RUSTPROBE_SANDBOX__"));
            assert!(doc_text.contains("localStorage") && doc_text.contains("pushState"));

            let js_res = get("/assets/app-123.js", accept("gzip")).await;
            assert_eq!(js_res.headers()[header::CONTENT_ENCODING], "gzip");
            assert_eq!(js_res.headers()[header::VARY], "accept-encoding");
            let js_gz = response_bytes(js_res).await;
            let mut inflated = Vec::new();
            flate2::read::GzDecoder::new(&js_gz[..]).read_to_end(&mut inflated).unwrap();
            assert_eq!(inflated, js);

            let admin_resp = get("/admin/nodes", HeaderMap::new()).await;
            assert_eq!(admin_resp.headers()[header::CONTENT_SECURITY_POLICY], CSP_TRUSTED);
        }
    }

    @task(tmp = crate::TempDir::new("ext-fallback")) {
        external_theme_fallback_and_symlink_escape_rejection {
            let theme_root = tmp.0.join("themes");
            let mk_manifest = |short: &str| manifest(short, short, "1");
            tmp.write("themes/sample/theme.json", mk_manifest("sample"));
            tmp.write(
                "themes/sample/dist/index.html",
                br#"<html>sample<link rel="icon" href="/favicon.svg" /><link rel="apple-touch-icon" href="/apple-touch-icon.png" /></html>"#,
            );
            tmp.write("themes/sample/dist/assets/app-1.js", br#"icon("/favicon.svg")"#);
            tmp.write("themes/sample/dist/apple-touch-icon.png", b"sample icon");
            tmp.write("themes/broken/theme.json", mk_manifest("broken"));
            tmp.write("outside/escape/theme.json", mk_manifest("escape"));
            tmp.write("outside/escape/dist/index.html", b"<html>escape</html>");
            tmp.write("themes/inner/theme.json", mk_manifest("inner"));
            tmp.write("outside/dist/index.html", b"<html>inner</html>");
            #[cfg(target_family = "unix")]
            {
                for (src, dest) in [("escape", "escape"), ("dist", "inner/dist")] {
                    std::os::unix::fs::symlink(tmp.0.join("outside").join(src), theme_root.join(dest))?;
                }
            }

            let shared = app_at(&theme_root);
            let fetch = async |path: &str| {
                let request = (State(shared.clone()), HeaderMap::new());
                let response = serve(request, path.parse().unwrap()).await;
                let code = response.status();
                let body = response_bytes(response).await;
                (code, String::from_utf8_lossy(&body).into_owned(), body)
            };
            let builtin_html = fetch("/").await.1;
            let builtin_ico = fetch("/favicon.svg").await.2;

            shared.db.set("theme", "sample")?;
            assert_eq!(fetch("/apple-touch-icon.png").await.1, "sample icon");
            assert_eq!(fetch("/favicon.svg").await.2, builtin_ico);
            assert!(fetch("/node/7").await.1.starts_with("<html>sample"));
            assert_eq!(fetch("/assets/app-1.js").await.1, r#"icon("/favicon.svg")"#);
            assert_eq!(fetch("/assets/stale.js").await.0, StatusCode::NOT_FOUND);

            let shorts: Vec<_> = themes(&shared).unwrap().into_iter().map(|t| t.short).collect();
            assert_eq!(shorts, ["default", "sample"]);
            for bad in ["broken", "escape", "inner"] {
                shared.db.set("theme", bad)?;
                assert_eq!(fetch("/").await.1, builtin_html);
                assert!(themes(&shared).unwrap()[0].selected);
            }
        }
    }
}
