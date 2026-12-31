/*
 * Copyright (c) 2026 Craig Hamilton and Contributors.
 * Licensed under either of
 *  - Apache License, Version 2.0 <http://www.apache.org/licenses/LICENSE-2.0> OR
 *  - MIT license <http://opensource.org/licenses/MIT>
 *  at your option.
 */

//! Uploading new images and replacing existing images through `upload.smugmug.com`.

use crate::v2::Client;
use crate::v2::client::retry_after_header;
use crate::v2::errors::{SmugMugError, sanitize_error_message};
use base64::prelude::*;
use bytes::Bytes;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};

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
}

/// Parameters for uploading a file or byte stream to `upload.smugmug.com`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadRequest {
    pub target: UploadTarget,
    /// File name reported in `X-Smug-FileName`.
    pub file_name: String,
    /// Optional metadata headers. Empty by default so nothing is overwritten unexpectedly.
    pub metadata: UploadMetadata,
}

impl UploadRequest {
    /// Creates an upload request targeting an album as a new image with no extra metadata.
    pub fn to_album(album_uri: impl Into<String>, file_name: impl Into<String>) -> Self {
        Self {
            target: UploadTarget::Album(album_uri.into()),
            file_name: file_name.into(),
            metadata: UploadMetadata::default(),
        }
    }

    /// Creates an upload request replacing an existing image with no extra metadata headers.
    pub fn replace_image(image_uri: impl Into<String>, file_name: impl Into<String>) -> Self {
        Self {
            target: UploadTarget::ReplaceImage(image_uri.into()),
            file_name: file_name.into(),
            metadata: UploadMetadata::default(),
        }
    }

    /// Attaches optional metadata headers.
    pub fn with_metadata(mut self, metadata: UploadMetadata) -> Self {
        self.metadata = metadata;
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
    let content_length_str = content_length.to_string();
    let content_md5 = BASE64_STANDARD.encode(md5_digest);
    for (name, value) in [
        ("accept", "application/json"),
        ("content-type", "application/octet-stream"),
        ("content-length", content_length_str.as_str()),
        ("content-md5", content_md5.as_str()),
        ("x-smug-version", "v2"),
        ("x-smug-responsetype", "JSON"),
        ("x-smug-filename", request.file_name.as_str()),
    ] {
        push_header(&mut headers, name, value)?;
    }

    let (target_header, target_uri, label) = match &request.target {
        UploadTarget::Album(uri) => ("x-smug-albumuri", uri.as_str(), "album"),
        UploadTarget::ReplaceImage(uri) => ("x-smug-imageuri", uri.as_str(), "image"),
    };
    if target_uri.is_empty() {
        return Err(SmugMugError::InvalidInput(format!(
            "{label} URI cannot be empty"
        )));
    }
    push_header(&mut headers, target_header, target_uri)?;

    let m = &request.metadata;
    for (name, value) in [
        ("x-smug-title", &m.title),
        ("x-smug-caption", &m.caption),
        ("x-smug-keywords", &m.keywords),
        ("x-smug-altitude", &m.altitude),
        ("x-smug-latitude", &m.latitude),
        ("x-smug-longitude", &m.longitude),
    ] {
        if let Some(v) = value {
            push_header(&mut headers, name, v)?;
        }
    }
    if let Some(hidden) = m.hidden {
        push_header(
            &mut headers,
            "x-smug-hidden",
            if hidden { "true" } else { "false" },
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
    let code = status.as_u16();
    match code {
        429 => {
            return Err(SmugMugError::ApiResponseTooManyRequests(
                retry_after_header(headers).unwrap_or(0),
            ));
        }
        503 => {
            return Err(SmugMugError::ServiceUnavailable {
                retry_after: retry_after_header(headers),
            });
        }
        401 | 403 => {
            let msg = extract_upload_message(body)
                .map(|(_, m)| format!("HTTP {code}: {m}"))
                .unwrap_or_else(|| format!("HTTP {code}: unauthorized"));
            return Err(SmugMugError::Auth(msg));
        }
        400..=499 => {
            let (err_code, message) = match extract_upload_message(body) {
                Some((err_code, msg)) => (err_code.or(Some(u32::from(code))), msg),
                None => (
                    Some(u32::from(code)),
                    format!("HTTP {code}: upload declined"),
                ),
            };
            return Err(SmugMugError::UploadDeclined {
                code: err_code,
                message,
            });
        }
        200..=299 => {}
        _ => {
            let msg = extract_upload_message(body)
                .map(|(_, m)| format!("HTTP {code}: {m}"))
                .unwrap_or_else(|| format!("HTTP {code}: upload server error"));
            return Err(SmugMugError::Uncertain(msg));
        }
    }

    let env: UploadResponseEnvelope = serde_json::from_slice(body)
        .map_err(|err| SmugMugError::Uncertain(format!("invalid upload response JSON: {err}")))?;

    match env.stat.as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("ok") => {
            let img = env.image.or_else(|| {
                env.image_uri
                    .filter(|s| !s.is_empty())
                    .map(|image_uri| UploadedImage {
                        image_uri,
                        album_image_uri: env.album_image_uri,
                        status_image_replace_uri: env.status_image_replace_uri,
                        url: env.url,
                    })
            });
            match img {
                Some(img) if !img.image_uri.is_empty() => Ok(img),
                _ => Err(SmugMugError::Uncertain(
                    "upload response ok but missing ImageUri".to_string(),
                )),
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

impl Client {
    /// Uploads an in-memory byte payload to SmugMug (`upload.smugmug.com`).
    pub async fn upload_bytes(
        &self,
        request: &UploadRequest,
        data: Bytes,
    ) -> Result<UploadedImage, SmugMugError> {
        let headers = build_upload_headers(request, data.len() as u64, md5::compute(&data).0)?;
        self.send_upload_request(headers, reqwest::Body::from(data), None)
            .await
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod native {
    use super::*;
    use futures::Stream;
    use std::io;
    use std::path::Path;
    use std::pin::Pin;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::task::{Context, Poll};
    use tokio::io::AsyncReadExt;

    const STREAM_CHUNK_SIZE: usize = 64 * 1024;

    struct TrackedStream<S> {
        inner: Pin<Box<S>>,
        started: Arc<AtomicBool>,
    }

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

    async fn hash_file_streaming(path: &Path) -> Result<(u64, [u8; 16]), SmugMugError> {
        let mut file = tokio::fs::File::open(path).await?;
        let mut hasher = md5::Context::new();
        let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
        let mut total: u64 = 0;
        loop {
            let n = file.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            hasher.consume(&buf[..n]);
            total += n as u64;
        }
        Ok((total, hasher.finalize().0))
    }

    impl Client {
        /// Streams an upload body to SmugMug (`upload.smugmug.com`) without buffering it in memory.
        ///
        /// `content_length` must match the exact number of bytes yielded by `stream`, and
        /// `md5_digest` must be its 16-byte MD5 hash.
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
            let body = reqwest::Body::wrap_stream(TrackedStream {
                inner: Box::pin(stream),
                started: started.clone(),
            });
            self.send_upload_request(headers, body, Some(started)).await
        }

        /// Streams a local file to SmugMug (`upload.smugmug.com`) without buffering it in memory.
        ///
        /// Reads the file once in chunks to compute `Content-Length` and `Content-MD5`, then
        /// streams the file from disk.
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v2::RequestOutcome;

    #[test]
    fn replace_request_omits_metadata_headers() {
        let req = UploadRequest::replace_image("/api/v2/image/abc123", "photo.jpg");
        let headers = build_upload_headers(&req, 5, md5::compute(b"hello").0).unwrap();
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
        assert!(headers.get("x-smug-hidden").is_none());
    }

    #[test]
    fn parses_upload_responses_and_redacts_raw_error_bodies() {
        let ok_body = br#"{"stat":"ok","Image":{"ImageUri":"/api/v2/image/WxRHNQD-0","URL":"https://user.smugmug.com/Photos/i-WxRHNQD"}}"#;
        let img =
            parse_upload_response(reqwest::StatusCode::OK, &HeaderMap::new(), ok_body).unwrap();
        assert_eq!(img.image_uri, "/api/v2/image/WxRHNQD-0");
        assert_eq!(
            img.url.as_deref(),
            Some("https://user.smugmug.com/Photos/i-WxRHNQD")
        );

        let fail_body = format!(
            r#"{{"stat":"fail","code":64,"message":"line1\nline2 {}"}}"#,
            "x".repeat(300)
        );
        let err = parse_upload_response(
            reqwest::StatusCode::OK,
            &HeaderMap::new(),
            fail_body.as_bytes(),
        )
        .unwrap_err();
        assert_eq!(err.outcome(), RequestOutcome::Declined);
        match err {
            SmugMugError::UploadDeclined {
                code: Some(64),
                message,
            } => {
                assert!(!message.contains('\n'));
                assert!(message.chars().count() <= 200);
            }
            other => panic!("expected UploadDeclined, got {other:?}"),
        }

        for (status, raw) in [
            (reqwest::StatusCode::UNAUTHORIZED, b"SECRET_401".as_slice()),
            (
                reqwest::StatusCode::INTERNAL_SERVER_ERROR,
                b"STACK_500".as_slice(),
            ),
        ] {
            let err = parse_upload_response(status, &HeaderMap::new(), raw).unwrap_err();
            assert!(!err.to_string().contains("SECRET_401"));
            assert!(!err.to_string().contains("STACK_500"));
        }

        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("7"));
        let err =
            parse_upload_response(reqwest::StatusCode::SERVICE_UNAVAILABLE, &headers, b"busy")
                .unwrap_err();
        assert_eq!(err.outcome(), RequestOutcome::NeverSent);
        assert_eq!(err.retry_after_seconds(), Some(7));
    }
}
