/*
 * Copyright (c) 2026 Craig Hamilton and Contributors.
 * Licensed under either of
 *  - Apache License, Version 2.0 <http://www.apache.org/licenses/LICENSE-2.0> OR
 *  - MIT license <http://opensource.org/licenses/MIT>
 *  at your option.
 */

//! Local fake-server tests for uploads, replacements, pagination, error outcomes, and
//! streamed verified archive downloads.  No live SmugMug calls are made.
#![cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]

use base64::prelude::*;
use futures::{StreamExt, pin_mut};
use md_5::{Digest, Md5};
use serde_json::json;
use smugmug::v2::{
    Client, ClientOrigins, Creds, Image, RequestOutcome, SmugMugError, UploadMetadata,
    UploadRequest, User,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Debug)]
struct CapturedRequest {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

enum FakeReply {
    Http {
        status: &'static str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    DropAfterBody,
}

impl FakeReply {
    fn json(body: serde_json::Value) -> Self {
        Self::Http {
            status: "200 OK",
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: serde_json::to_vec(&body).unwrap(),
        }
    }

    fn status_with_headers(
        status: &'static str,
        headers: Vec<(String, String)>,
        body: impl Into<Vec<u8>>,
    ) -> Self {
        Self::Http {
            status,
            headers,
            body: body.into(),
        }
    }
}

async fn read_http_request(stream: &mut TcpStream) -> CapturedRequest {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut buf).await.unwrap();
        assert!(n > 0, "unexpected EOF before HTTP headers");
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };

    let header_text = std::str::from_utf8(&raw[..header_end - 4]).unwrap();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap().to_string();
    let target = parts.next().unwrap().to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = raw[header_end..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
    }
    body.truncate(content_length);

    CapturedRequest {
        method,
        target,
        headers,
        body,
    }
}

async fn spawn_fake_server<F>(
    handler: F,
) -> (
    String,
    Arc<Mutex<Vec<CapturedRequest>>>,
    tokio::task::JoinHandle<()>,
)
where
    F: Fn(&CapturedRequest) -> FakeReply + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_bg = captured.clone();
    let handler = Arc::new(handler);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let captured = captured_bg.clone();
            let handler = handler.clone();
            tokio::spawn(async move {
                let req = read_http_request(&mut stream).await;
                captured.lock().unwrap().push(req.clone());
                match handler(&req) {
                    FakeReply::Http {
                        status,
                        headers,
                        body,
                    } => {
                        let mut resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
                            body.len()
                        );
                        for (k, v) in headers {
                            resp.push_str(&format!("{k}: {v}\r\n"));
                        }
                        resp.push_str("\r\n");
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.write_all(&body).await;
                        let _ = stream.shutdown().await;
                    }
                    FakeReply::DropAfterBody => {
                        drop(stream);
                    }
                }
            });
        }
    });

    (format!("http://{addr}"), captured, handle)
}

fn test_client(origin: &str) -> Client {
    Client::builder(Creds::from_tokens(
        "ckey",
        Some("csec"),
        Some("atok"),
        Some("asec"),
    ))
    .origins(ClientOrigins {
        api: origin.to_string(),
        upload: origin.to_string(),
    })
    .user_agent("smugmug-test/1.0")
    .build()
    .unwrap()
}

fn album_json(key: &str, name: &str) -> serde_json::Value {
    json!({
        "Uri": format!("/api/v2/album/{key}"),
        "AlbumKey": key,
        "AllowDownloads": true,
        "Name": name,
        "UrlName": name,
        "WebUri": format!("https://member.smugmug.com/{key}"),
        "ImageCount": 0,
        "ImagesLastUpdated": "2026-01-01T00:00:00Z",
        "LastUpdated": "2026-01-01T00:00:00Z",
        "Uris": {}
    })
}

fn image_json(archived_uri: &str, size: u64, md5_hex: &str, file_name: &str) -> serde_json::Value {
    json!({
        "Uri": "/api/v2/image/ImgKey1-0",
        "Title": "Sunset",
        "Altitude": 0,
        "Format": "JPG",
        "FileName": file_name,
        "ImageKey": "ImgKey1",
        "KeywordArray": [],
        "ArchivedUri": archived_uri,
        "ArchivedMD5": md5_hex,
        "ArchivedSize": size,
        "Processing": false,
        "IsVideo": false,
        "Hidden": false,
        "Watermarked": false,
        "DateTimeUploaded": "2026-01-01T00:00:00Z",
        "LastUpdated": "2026-01-01T00:00:00Z"
    })
}

#[tokio::test]
async fn user_albums_paginates_via_next_page_and_restores_verbosity() {
    let (origin, captured, handle) = spawn_fake_server(|req| {
        if req.target.starts_with("/api/v2!authuser") {
            FakeReply::json(json!({
                "Code": 200,
                "Message": "Ok",
                "Response": {
                    "User": {
                        "Uri": "/api/v2/user/nick",
                        "Name": "Nick",
                        "NickName": "nick",
                        "WebUri": "https://nick.smugmug.com",
                        "Uris": {
                            "Node": "/api/v2/node/root",
                            "UserAlbums": "/api/v2/user/nick!albums"
                        }
                    }
                }
            }))
        } else if req.target.starts_with("/api/v2/user/nick!albums")
            && !req.target.contains("start=2")
        {
            FakeReply::json(json!({
                "Code": 200,
                "Message": "Ok",
                "Response": {
                    "Album": [album_json("A1", "First")],
                    "Pages": {
                        "NextPage": "/api/v2/user/nick!albums?start=2&count=1"
                    }
                }
            }))
        } else {
            FakeReply::json(json!({
                "Code": 200,
                "Message": "Ok",
                "Response": {
                    "Album": [album_json("A2", "Second")],
                    "Pages": {}
                }
            }))
        }
    })
    .await;

    let client = test_client(&origin);
    let user = User::authenticated_user_info(client).await.unwrap();
    let stream = user.albums().unwrap();
    pin_mut!(stream);
    let mut names = Vec::new();
    while let Some(album) = stream.next().await {
        names.push(album.unwrap().name);
    }
    assert_eq!(names, vec!["First", "Second"]);

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    // NextPage omitted _verbosity=1; the client must re-apply it.
    assert!(reqs[2].target.contains("start=2"));
    assert!(reqs[2].target.contains("_verbosity=1"));
    assert_eq!(
        reqs[0].headers.get("user-agent").unwrap(),
        "smugmug-test/1.0"
    );

    handle.abort();
}

#[tokio::test]
async fn upload_file_streams_headers_md5_and_replace_omits_metadata() {
    let (origin, captured, handle) = spawn_fake_server(|_req| {
        FakeReply::json(json!({
            "stat": "ok",
            "method": "smugmug.images.upload",
            "Image": {
                "ImageUri": "/api/v2/image/WxRHNQD-0",
                "AlbumImageUri": "/api/v2/album/Alb1/image/WxRHNQD-0",
                "URL": "https://nick.smugmug.com/Photos/i-WxRHNQD"
            }
        }))
    })
    .await;

    let dir = std::env::temp_dir().join(format!("smugmug-rs-upload-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file_path = dir.join("sample.jpg");
    let payload: Vec<u8> = (0..150_000).map(|i| (i % 251) as u8).collect();
    std::fs::write(&file_path, &payload).unwrap();
    let expected_md5 = BASE64_STANDARD.encode(Md5::digest(&payload));

    let client = test_client(&origin);
    let upload_req =
        UploadRequest::to_album("/api/v2/album/Alb1", "sample.jpg").with_metadata(UploadMetadata {
            title: Some("Title".into()),
            ..Default::default()
        });
    let uploaded = client.upload_file(&upload_req, &file_path).await.unwrap();
    assert_eq!(uploaded.canonical_image_uri(), "/api/v2/image/WxRHNQD");

    let replace_req = UploadRequest::replace_image("/api/v2/image/WxRHNQD", "sample.jpg");
    let replaced = client.upload_file(&replace_req, &file_path).await.unwrap();
    assert_eq!(replaced.canonical_image_uri(), "/api/v2/image/WxRHNQD");

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 2);

    let r0 = &reqs[0];
    assert_eq!(r0.method, "POST");
    assert_eq!(r0.body, payload);
    assert_eq!(r0.headers.get("content-md5").unwrap(), &expected_md5);
    assert_eq!(
        r0.headers.get("content-length").unwrap(),
        &payload.len().to_string()
    );
    assert_eq!(r0.headers.get("x-smug-version").unwrap(), "v2");
    assert_eq!(r0.headers.get("x-smug-responsetype").unwrap(), "JSON");
    assert_eq!(r0.headers.get("x-smug-filename").unwrap(), "sample.jpg");
    assert_eq!(
        r0.headers.get("x-smug-albumuri").unwrap(),
        "/api/v2/album/Alb1"
    );
    assert_eq!(r0.headers.get("x-smug-title").unwrap(), "Title");
    assert!(
        r0.headers
            .get("authorization")
            .unwrap()
            .starts_with("OAuth ")
    );

    let r1 = &reqs[1];
    assert_eq!(
        r1.headers.get("x-smug-imageuri").unwrap(),
        "/api/v2/image/WxRHNQD"
    );
    assert!(!r1.headers.contains_key("x-smug-albumuri"));
    assert!(!r1.headers.contains_key("x-smug-title"));
    assert!(!r1.headers.contains_key("x-smug-caption"));
    assert!(!r1.headers.contains_key("x-smug-keywords"));

    let _ = std::fs::remove_dir_all(&dir);
    handle.abort();
}

#[tokio::test]
async fn upload_error_outcomes_separate_declined_uncertain_and_never_sent() {
    // 1) HTTP 200 with stat: "fail" -> Declined
    let (origin_fail, _, h1) = spawn_fake_server(|_| {
        FakeReply::json(json!({
            "stat": "fail",
            "method": "smugmug.images.upload",
            "code": 64,
            "message": "unknown file type"
        }))
    })
    .await;
    let client = test_client(&origin_fail);
    let err = client
        .upload_bytes(
            &UploadRequest::to_album("/api/v2/album/A", "bad.bin"),
            bytes::Bytes::from_static(b"nope"),
        )
        .await
        .unwrap_err();
    assert_eq!(err.outcome(), RequestOutcome::Declined);
    assert!(matches!(
        err,
        SmugMugError::UploadDeclined { code: Some(64), .. }
    ));
    h1.abort();

    // 2) Connection dropped after body -> Uncertain
    let (origin_drop, captured_drop, h2) = spawn_fake_server(|_| FakeReply::DropAfterBody).await;
    let client = test_client(&origin_drop);
    let dir = std::env::temp_dir().join(format!("smugmug-rs-drop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file_path = dir.join("photo.jpg");
    std::fs::write(&file_path, b"jpeg-bytes").unwrap();
    let err = client
        .upload_file(
            &UploadRequest::to_album("/api/v2/album/A", "photo.jpg"),
            &file_path,
        )
        .await
        .unwrap_err();
    assert_eq!(err.outcome(), RequestOutcome::Uncertain);
    assert!(matches!(err, SmugMugError::Uncertain(_)));
    assert_eq!(captured_drop.lock().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
    h2.abort();

    // 3) 503 with Retry-After -> NeverSent with retry_after_seconds
    let (origin_503, _, h3) = spawn_fake_server(|_| {
        FakeReply::status_with_headers(
            "503 Service Unavailable",
            vec![("Retry-After".into(), "7".into())],
            b"busy".to_vec(),
        )
    })
    .await;
    let client = test_client(&origin_503);
    let err = client
        .upload_bytes(
            &UploadRequest::to_album("/api/v2/album/A", "a.jpg"),
            bytes::Bytes::from_static(b"abc"),
        )
        .await
        .unwrap_err();
    assert_eq!(err.outcome(), RequestOutcome::NeverSent);
    assert_eq!(err.retry_after_seconds(), Some(7));
    h3.abort();
}

#[tokio::test]
async fn archive_download_verifies_size_and_md5_and_strips_oauth_on_external_redirect() {
    let payload = b"original-raw-image-payload-bytes".to_vec();
    let good_md5: String = Md5::digest(&payload)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();

    // Second server on a different port acts as an external CDN (not a SmugMug host).
    let payload_cdn = payload.clone();
    let (cdn_origin, cdn_captured, h_cdn) = spawn_fake_server(move |_| {
        FakeReply::status_with_headers("200 OK", vec![], payload_cdn.clone())
    })
    .await;

    let cdn_url = format!("{cdn_origin}/archive.jpg");
    let cdn_url_clone = cdn_url.clone();
    let md5_clone = good_md5.clone();
    let payload_len = payload.len() as u64;
    let (api_origin, api_captured, h_api) = spawn_fake_server(move |req| {
        if req.target.starts_with("/api/v2/image/ImgKey1") {
            FakeReply::json(json!({
                "Code": 200,
                "Message": "Ok",
                "Response": {
                    "Image": image_json(
                        "/archive-redirect",
                        payload_len,
                        &md5_clone,
                        "photo.jpg"
                    )
                }
            }))
        } else if req.target == "/archive-redirect" {
            FakeReply::status_with_headers(
                "302 Found",
                vec![("Location".into(), cdn_url_clone.clone())],
                Vec::new(),
            )
        } else {
            FakeReply::status_with_headers("404 Not Found", vec![], Vec::new())
        }
    })
    .await;

    // Make ArchivedUri an absolute URL on api_origin that redirects to cdn_origin.
    let client = test_client(&api_origin);
    let mut img = Image::from_uri(client, "/api/v2/image/ImgKey1")
        .await
        .unwrap();
    img.archived_uri = Some(format!("{api_origin}/archive-redirect"));

    let mut out = Vec::new();
    let downloaded = img.download_archive_to_writer(&mut out).await.unwrap();
    assert_eq!(out, payload);
    assert_eq!(downloaded.bytes, payload.len() as u64);
    assert_eq!(downloaded.md5, good_md5);

    // API server received OAuth; external CDN did NOT receive Authorization header.
    assert!(
        api_captured
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.headers.contains_key("authorization"))
    );
    {
        let cdn_reqs = cdn_captured.lock().unwrap();
        assert_eq!(cdn_reqs.len(), 1);
        assert!(!cdn_reqs[0].headers.contains_key("authorization"));
    }

    // Wrong MD5 fails with ChecksumMismatch.
    img.archived_md5 = Some("00000000000000000000000000000000".to_string());
    let mut bad_out = Vec::new();
    let err = img
        .download_archive_to_writer(&mut bad_out)
        .await
        .unwrap_err();
    assert!(matches!(err, SmugMugError::ChecksumMismatch { .. }));

    // Wrong size fails with SizeMismatch.
    img.archived_md5 = Some(good_md5);
    img.archived_size = Some(payload_len + 10);
    let mut bad_out = Vec::new();
    let err = img
        .download_archive_to_writer(&mut bad_out)
        .await
        .unwrap_err();
    assert!(matches!(err, SmugMugError::SizeMismatch { .. }));

    h_api.abort();
    h_cdn.abort();
}
