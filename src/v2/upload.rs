/*
 * Copyright (c) 2025-2026 Craig Hamilton and Contributors.
 * Licensed under either of
 *  - Apache License, Version 2.0 <http://www.apache.org/licenses/LICENSE-2.0> OR
 *  - MIT license <http://opensource.org/licenses/MIT>
 *  at your option.
 */

//! Uploading new images and replacing existing images through `upload.smugmug.com`.

use crate::v2::Client;
use crate::v2::errors::{SmugMugError, sanitize_error_message};
use base64::prelude::*;
use bytes::Bytes;
use md_5::{Digest, Md5};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use {
    futures::Stream,
    std::io,
    std::path::Path,
    std::pin::Pin,
    std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    std::task::{Context, Poll},
    tokio::io::AsyncReadExt,
};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
const STREAM_CHUNK_SIZE: usize = 64 * 1024;

/// Where an upload is sent: into an album as a new image, or replacing an existing image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadTarget {
    /// Adds a new image to an album, e.g. `/api/v2/album/<key>`.
    Album(String),
    /// Replaces an existing image in place, e.g. `/api/v2/image/<key>`.
    ReplaceImage(String),
}

/// Optional metadata headers sent with an upload.
///
/// Leave all fields `None` when replacing an image to preserve its existing title, caption,
/// keywords and visibility on SmugMug.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UploadMetadata {
    pub title: Option<String>,
    pub caption: Option<String>,
    pub keywords: Option<String>,
    pub altitude: Option<String>,
    pub latitude: Option<String>,
    pub longitude: Option<String>,
    pub hidden: Option<bool>,
    pub pretty: Option<bool>,
}

/// Parameters for uploading a file or byte stream to `upload.smugmug.com`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadRequest {
    pub target: UploadTarget,
    /// File name reported in `X-Smug-FileName`.
    pub file_name: String,
    /// Optional metadata headers. Empty by default so nothing is overwritten unexpectedly.
    pub metadata: UploadMetadata,
    /// Optional `Content-Type` header; defaults to `application/octet-stream` if omitted.
    pub content_type: Option<String>,
}

impl UploadRequest {
    /// Creates an upload request targeting an album as a new image with no extra metadata.
    pub fn to_album(album_uri: impl Into<String>, file_name: impl Into<String>) -> Self {
        Self {
            target: UploadTarget::Album(album_uri.into()),
            file_name: file_name.into(),
            metadata: UploadMetadata::default(),
            content_type: None,
        }
    }

    /// Creates an upload request replacing an existing image with no extra metadata headers.
    pub fn replace_image(image_uri: impl Into<String>, file_name: impl Into<String>) -> Self {
        Self {
            target: UploadTarget::ReplaceImage(image_uri.into()),
            file_name: file_name.into(),
            metadata: UploadMetadata::default(),
            content_type: None,
        }
    }

    /// Attaches optional metadata headers.
    pub fn with_metadata(mut self, metadata: UploadMetadata) -> Self {
        self.metadata = metadata;
        self
    }

    /// Sets an explicit `Content-Type` header for the upload.
    pub fn with_content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }
}

/// Image information returned by `upload.smugmug.com` after a successful upload or replace.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct UploadedImage {
    #[serde(rename = "ImageUri")]
    pub image_uri: String,

    #[serde(default, rename = "AlbumImageUri")]
    pub album_image_uri: Option<String>,

    #[serde(default, rename = "StatusImageReplaceUri")]
    pub status_image_replace_uri: Option<String>,

    #[serde(default, rename = "URL")]
    pub url: Option<String>,
}

impl UploadedImage {
    /// Returns [`Self::image_uri`] without any trailing `-<serial>` revision suffix that
    /// SmugMug may append (e.g. `/api/v2/image/WxRHNQD-0` -> `/api/v2/image/WxRHNQD`).
    pub fn canonical_image_uri(&self) -> String {
        strip_image_serial(&self.image_uri)
    }
}

pub(crate) fn strip_image_serial(uri: &str) -> String {
    let Some((prefix, last)) = uri.rsplit_once('/') else {
        return uri.to_string();
    };
    if let Some((key, serial)) = last.rsplit_once('-')
        && !key.is_empty()
        && !serial.is_empty()
        && serial.bytes().all(|b| b.is_ascii_digit())
    {
        return format!("{prefix}/{key}");
    }
    uri.to_string()
}

#[derive(Deserialize, Debug)]
struct UploadResponseEnvelope {
    #[serde(default, alias = "Stat")]
    stat: Option<String>,

    #[serde(default, rename = "Image")]
    image: Option<UploadedImage>,

    #[serde(default, rename = "ImageUri")]
    image_uri: Option<String>,

    #[serde(default, rename = "AlbumImageUri")]
    album_image_uri: Option<String>,

    #[serde(default, rename = "StatusImageReplaceUri")]
    status_image_replace_uri: Option<String>,

    #[serde(default, rename = "URL")]
    url: Option<String>,

    #[serde(default, alias = "Code")]
    code: Option<u32>,

    #[serde(default, alias = "Message")]
    message: Option<String>,
}

fn push_header(
    headers: &mut HeaderMap,
    name: &'static str,
    value: &str,
) -> Result<(), SmugMugError> {
    let header_value = HeaderValue::from_str(value)
        .map_err(|err| SmugMugError::InvalidInput(format!("invalid {name} header: {err}")))?;
    headers.insert(HeaderName::from_static(name), header_value);
    Ok(())
}

pub(crate) fn build_upload_headers(
    request: &UploadRequest,
    content_length: u64,
    md5_digest: [u8; 16],
) -> Result<HeaderMap, SmugMugError> {
    let mut headers = HeaderMap::new();
    push_header(&mut headers, "accept", "application/json")?;
    push_header(
        &mut headers,
        "content-type",
        request
            .content_type
            .as_deref()
            .unwrap_or("application/octet-stream"),
    )?;
    push_header(&mut headers, "content-length", &content_length.to_string())?;
    push_header(
        &mut headers,
        "content-md5",
        &BASE64_STANDARD.encode(md5_digest),
    )?;
    push_header(&mut headers, "x-smug-version", "v2")?;
    push_header(&mut headers, "x-smug-responsetype", "JSON")?;
    push_header(&mut headers, "x-smug-filename", &request.file_name)?;

    match &request.target {
        UploadTarget::Album(uri) => {
            if uri.is_empty() {
                return Err(SmugMugError::InvalidInput(
                    "album URI cannot be empty".to_string(),
                ));
            }
            push_header(&mut headers, "x-smug-albumuri", uri)?;
        }
        UploadTarget::ReplaceImage(uri) => {
            if uri.is_empty() {
                return Err(SmugMugError::InvalidInput(
                    "image URI cannot be empty".to_string(),
                ));
            }
            push_header(&mut headers, "x-smug-imageuri", uri)?;
        }
    }

    let m = &request.metadata;
    if let Some(v) = &m.title {
        push_header(&mut headers, "x-smug-title", v)?;
    }
    if let Some(v) = &m.caption {
        push_header(&mut headers, "x-smug-caption", v)?;
    }
    if let Some(v) = &m.keywords {
        push_header(&mut headers, "x-smug-keywords", v)?;
    }
    if let Some(v) = &m.altitude {
        push_header(&mut headers, "x-smug-altitude", v)?;
    }
    if let Some(v) = &m.latitude {
        push_header(&mut headers, "x-smug-latitude", v)?;
    }
    if let Some(v) = &m.longitude {
        push_header(&mut headers, "x-smug-longitude", v)?;
    }
    if let Some(v) = m.hidden {
        push_header(
            &mut headers,
            "x-smug-hidden",
            if v { "true" } else { "false" },
        )?;
    }
    if let Some(v) = m.pretty {
        push_header(
            &mut headers,
            "x-smug-pretty",
            if v { "true" } else { "false" },
        )?;
    }

    Ok(headers)
}

fn extract_upload_message(body: &[u8]) -> Option<(Option<u32>, String)> {
    let env = serde_json::from_slice::<UploadResponseEnvelope>(body).ok()?;
    let msg = env
        .message
        .as_deref()
        .map(sanitize_error_message)
        .filter(|s| !s.is_empty())?;
    Some((env.code, msg))
}

pub(crate) fn parse_upload_response(
    status: reqwest::StatusCode,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<UploadedImage, SmugMugError> {
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let retry_after = headers
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        return Err(SmugMugError::ApiResponseTooManyRequests(retry_after));
    }
    if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
        let retry_after = headers
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        return Err(SmugMugError::ServiceUnavailable { retry_after });
    }
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        let msg = extract_upload_message(body)
            .map(|(_, m)| format!("HTTP {}: {m}", status.as_u16()))
            .unwrap_or_else(|| format!("HTTP {}: unauthorized", status.as_u16()));
        return Err(SmugMugError::Auth(msg));
    }
    if status.is_client_error() {
        let (code, message) = match extract_upload_message(body) {
            Some((code, msg)) => (code.or(Some(u32::from(status.as_u16()))), msg),
            None => (
                Some(u32::from(status.as_u16())),
                format!("HTTP {}: upload declined", status.as_u16()),
            ),
        };
        return Err(SmugMugError::UploadDeclined { code, message });
    }
    if !status.is_success() {
        let msg = extract_upload_message(body)
            .map(|(_, m)| format!("HTTP {}: {m}", status.as_u16()))
            .unwrap_or_else(|| format!("HTTP {}: upload server error", status.as_u16()));
        return Err(SmugMugError::Uncertain(msg));
    }

    let env: UploadResponseEnvelope = serde_json::from_slice(body)
        .map_err(|err| SmugMugError::Uncertain(format!("invalid upload response JSON: {err}")))?;

    match env.stat.as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("ok") => {
            if let Some(img) = env.image {
                if img.image_uri.is_empty() {
                    return Err(SmugMugError::Uncertain(
                        "upload response missing ImageUri".to_string(),
                    ));
                }
                Ok(img)
            } else if let Some(image_uri) = env.image_uri.filter(|s| !s.is_empty()) {
                Ok(UploadedImage {
                    image_uri,
                    album_image_uri: env.album_image_uri,
                    status_image_replace_uri: env.status_image_replace_uri,
                    url: env.url,
                })
            } else {
                Err(SmugMugError::Uncertain(
                    "upload response ok but missing Image".to_string(),
                ))
            }
        }
        Some("fail") => {
            let message = env
                .message
                .as_deref()
                .map(sanitize_error_message)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "SmugMug upload failed".to_string());
            Err(SmugMugError::UploadDeclined {
                code: env.code,
                message,
            })
        }
        other => Err(SmugMugError::Uncertain(format!(
            "unexpected upload stat: {other:?}"
        ))),
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct TrackedStream<S> {
    inner: Pin<Box<S>>,
    started: Arc<AtomicBool>,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl<S> Stream for TrackedStream<S>
where
    S: Stream<Item = Result<Bytes, io::Error>> + Send,
{
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let poll = self.inner.as_mut().poll_next(cx);
        if matches!(poll, Poll::Ready(Some(Ok(ref chunk))) if !chunk.is_empty()) {
            self.started.store(true, Ordering::SeqCst);
        }
        poll
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
async fn hash_file_streaming(path: &Path) -> Result<(u64, [u8; 16]), SmugMugError> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Md5::new();
    let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let digest: [u8; 16] = hasher.finalize().into();
    Ok((total, digest))
}

impl Client {
    /// Uploads an in-memory byte payload to SmugMug (`upload.smugmug.com`).
    pub async fn upload_bytes(
        &self,
        request: &UploadRequest,
        data: Bytes,
    ) -> Result<UploadedImage, SmugMugError> {
        let content_length = data.len() as u64;
        let digest: [u8; 16] = Md5::digest(&data).into();
        let headers = build_upload_headers(request, content_length, digest)?;
        self.send_upload_request(headers, reqwest::Body::from(data), None)
            .await
    }

    /// Streams an upload body to SmugMug (`upload.smugmug.com`) without buffering it in memory.
    ///
    /// `content_length` must match the exact number of bytes yielded by `stream`, and
    /// `md5_digest` must be its 16-byte MD5 hash.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub async fn upload_stream<S>(
        &self,
        request: &UploadRequest,
        content_length: u64,
        md5_digest: [u8; 16],
        stream: S,
    ) -> Result<UploadedImage, SmugMugError>
    where
        S: Stream<Item = Result<Bytes, io::Error>> + Send + 'static,
    {
        let headers = build_upload_headers(request, content_length, md5_digest)?;
        let started = Arc::new(AtomicBool::new(false));
        let tracked = TrackedStream {
            inner: Box::pin(stream),
            started: started.clone(),
        };
        let body = reqwest::Body::wrap_stream(tracked);
        self.send_upload_request(headers, body, Some(started)).await
    }

    /// Streams a local file to SmugMug (`upload.smugmug.com`) without buffering the whole file
    /// in memory.
    ///
    /// Reads the file once in chunks to compute `Content-Length` and `Content-MD5`, then streams
    /// the file from disk.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub async fn upload_file(
        &self,
        request: &UploadRequest,
        path: &Path,
    ) -> Result<UploadedImage, SmugMugError> {
        let (content_length, md5_digest) = hash_file_streaming(path).await?;
        let mut file = tokio::fs::File::open(path).await?;
        let stream = async_stream::try_stream! {
            let mut remaining = content_length;
            let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
            while remaining > 0 {
                let to_read = (remaining as usize).min(buf.len());
                let n = file.read(&mut buf[..to_read]).await?;
                if n == 0 {
                    Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "file shrank while streaming upload",
                    ))?;
                }
                remaining -= n as u64;
                yield Bytes::copy_from_slice(&buf[..n]);
            }
        };
        self.upload_stream(request, content_length, md5_digest, stream)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v2::RequestOutcome;

    #[test]
    fn strips_serial_suffix_from_image_uri() {
        assert_eq!(
            strip_image_serial("/api/v2/image/WxRHNQD-0"),
            "/api/v2/image/WxRHNQD"
        );
        assert_eq!(
            strip_image_serial("/api/v2/image/WxRHNQD-12"),
            "/api/v2/image/WxRHNQD"
        );
        assert_eq!(
            strip_image_serial("/api/v2/image/WxRHNQD"),
            "/api/v2/image/WxRHNQD"
        );
        assert_eq!(strip_image_serial("/api/v2/image/a-b"), "/api/v2/image/a-b");
    }

    #[test]
    fn replace_request_omits_metadata_headers() {
        let req = UploadRequest::replace_image("/api/v2/image/abc123", "photo.jpg");
        let headers = build_upload_headers(&req, 5, Md5::digest(b"hello").into()).unwrap();
        assert_eq!(headers.get("x-smug-version").unwrap(), "v2");
        assert_eq!(headers.get("x-smug-responsetype").unwrap(), "JSON");
        assert_eq!(headers.get("x-smug-filename").unwrap(), "photo.jpg");
        assert_eq!(
            headers.get("x-smug-imageuri").unwrap(),
            "/api/v2/image/abc123"
        );
        assert_eq!(headers.get("content-length").unwrap(), "5");
        assert_eq!(
            headers.get("content-md5").unwrap(),
            "XUFAKrxLKna5cZ2REBfFkg=="
        );
        assert!(headers.get("x-smug-albumuri").is_none());
        assert!(headers.get("x-smug-title").is_none());
        assert!(headers.get("x-smug-caption").is_none());
        assert!(headers.get("x-smug-keywords").is_none());
        assert!(headers.get("x-smug-hidden").is_none());
    }

    #[test]
    fn parses_200_ok_and_200_fail() {
        let ok_body = br#"{"stat":"ok","method":"smugmug.images.upload","Image":{"ImageUri":"/api/v2/image/WxRHNQD-0","AlbumImageUri":"/api/v2/album/abc/image/WxRHNQD-0","URL":"https://user.smugmug.com/Photos/i-WxRHNQD"}}"#;
        let img =
            parse_upload_response(reqwest::StatusCode::OK, &HeaderMap::new(), ok_body).unwrap();
        assert_eq!(img.image_uri, "/api/v2/image/WxRHNQD-0");
        assert_eq!(img.canonical_image_uri(), "/api/v2/image/WxRHNQD");
        assert_eq!(
            img.url.as_deref(),
            Some("https://user.smugmug.com/Photos/i-WxRHNQD")
        );

        let fail_body =
            br#"{"stat":"fail","method":"smugmug.images.upload","code":64,"message":"unknown file type"}"#;
        let err = parse_upload_response(reqwest::StatusCode::OK, &HeaderMap::new(), fail_body)
            .unwrap_err();
        assert_eq!(err.outcome(), RequestOutcome::Declined);
        assert!(matches!(
            err,
            SmugMugError::UploadDeclined { code: Some(64), .. }
        ));
    }
}
