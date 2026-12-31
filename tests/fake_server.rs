/*
 * Copyright (c) 2026 Craig Hamilton and Contributors.
 * Licensed under either of
 *  - Apache License, Version 2.0 <http://www.apache.org/licenses/LICENSE-2.0> OR
 *  - MIT license <http://opensource.org/licenses/MIT>
 *  at your option.
 */

//! Local fake-server tests for client configuration and API flows without live SmugMug calls.
#![cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]

use base64::prelude::*;
use futures::{StreamExt, pin_mut};
use serde_json::json;
use smugmug::v2::{
    Client, ClientOrigins, CreateAlbumProps, Creds, Image, Node, NodeTypeFilters, RequestOutcome,
    SmugMugError, SortDirection, SortMethod, UploadMetadata, UploadRequest, User,
    oauth1_access_token_with_url, oauth1_authorize_url_with_base, oauth1_request_token_with_url,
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

    fn status(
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

async fn read_request(stream: &mut TcpStream) -> CapturedRequest {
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
    let head = std::str::from_utf8(&raw[..header_end - 4]).unwrap();
    let mut lines = head.split("\r\n");
    let mut req_line = lines.next().unwrap().split_whitespace();
    let method = req_line.next().unwrap().to_string();
    let target = req_line.next().unwrap().to_string();
    let headers: HashMap<String, String> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let len = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = raw[header_end..].to_vec();
    while body.len() < len {
        let n = stream.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
    }
    body.truncate(len);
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
        while let Ok((mut stream, _)) = listener.accept().await {
            let (captured, handler) = (captured_bg.clone(), handler.clone());
            tokio::spawn(async move {
                let req = read_request(&mut stream).await;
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
                    FakeReply::DropAfterBody => drop(stream),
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

fn node_json(id: &str, name: &str, children: Option<&str>) -> serde_json::Value {
    json!({
        "Uri": format!("/api/v2/node/{id}"),
        "Name": name,
        "UrlName": name,
        "WebUri": format!("https://member.smugmug.com/{id}"),
        "Privacy": "Public",
        "HasChildren": children.is_some(),
        "IsRoot": id == "root",
        "NodeID": id,
        "Type": "Folder",
        "DateAdded": "2026-01-01T00:00:00Z",
        "DateModified": "2026-01-01T00:00:00Z",
        "Uris": children.map(|c| json!({ "ChildNodes": c })).unwrap_or_else(|| json!({}))
    })
}

#[tokio::test]
async fn custom_origin_and_user_agent_apply_across_requests_and_paging() {
    let (origin, captured, handle) = spawn_fake_server(|req| {
        if req.target.starts_with("/api/v2!authuser") {
            FakeReply::json(json!({
                "Code": 200,
                "Message": "Ok",
                "Response": {
                    "User": {
                        "Uri": "/api/v2/user/member",
                        "Name": "Member",
                        "WebUri": "https://member.smugmug.com",
                        "Uris": { "Node": "/api/v2/node/root" }
                    }
                }
            }))
        } else if req.target.starts_with("/api/v2/node/root!children")
            && !req.target.contains("start=2")
        {
            FakeReply::json(json!({
                "Code": 200,
                "Message": "Ok",
                "Response": {
                    "Node": [node_json("c1", "First", None)],
                    "Pages": { "NextPage": "/api/v2/node/root!children?start=2&count=1" }
                }
            }))
        } else if req.target.starts_with("/api/v2/node/root!children") {
            FakeReply::json(json!({
                "Code": 200,
                "Message": "Ok",
                "Response": { "Node": [node_json("c2", "Second", None)], "Pages": {} }
            }))
        } else {
            FakeReply::json(json!({
                "Code": 200,
                "Message": "Ok",
                "Response": { "Node": node_json("root", "Root", Some("/api/v2/node/root!children")) }
            }))
        }
    })
    .await;

    let client = test_client(&origin);
    assert_eq!(client.origins().api, origin);
    let root = User::authenticated_user_info(client)
        .await
        .unwrap()
        .node()
        .await
        .unwrap();
    let stream = root
        .children(
            NodeTypeFilters::Folder,
            SortDirection::Ascending,
            SortMethod::Name,
        )
        .unwrap();
    pin_mut!(stream);
    let mut names = Vec::new();
    while let Some(child) = stream.next().await {
        names.push(child.unwrap().name);
    }
    assert_eq!(names, vec!["First", "Second"]);

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 4);
    assert!(
        reqs.iter()
            .all(|r| r.headers.get("user-agent").map(String::as_str) == Some("smugmug-test/1.0"))
    );
    assert!(reqs[3].target.contains("start=2"));
    assert!(reqs[3].target.contains("Type=Folder"));
    assert!(reqs[3].target.contains("_verbosity=1"));
    handle.abort();
}

#[tokio::test]
async fn upload_file_streams_with_md5_and_replace_omits_metadata() {
    let (origin, captured, handle) = spawn_fake_server(|_| {
        FakeReply::json(json!({
            "stat": "ok",
            "Image": {
                "ImageUri": "/api/v2/image/WxRHNQD-0",
                "AlbumImageUri": "/api/v2/album/Alb1/image/WxRHNQD-0",
                "URL": "https://member.smugmug.com/Photos/i-WxRHNQD"
            }
        }))
    })
    .await;

    let file_path = std::env::temp_dir().join(format!("smugmug-upload-{}.jpg", std::process::id()));
    let payload: Vec<u8> = (0..150_000).map(|i| (i % 251) as u8).collect();
    std::fs::write(&file_path, &payload).unwrap();
    let expected_md5 = BASE64_STANDARD.encode(md5::compute(&payload).0);

    let client = test_client(&origin);
    let upload_req =
        UploadRequest::to_album("/api/v2/album/Alb1", "sample.jpg").with_metadata(UploadMetadata {
            title: Some("Title".into()),
            ..Default::default()
        });
    let uploaded = client.upload_file(&upload_req, &file_path).await.unwrap();
    assert_eq!(uploaded.image_uri, "/api/v2/image/WxRHNQD-0");

    let replace_req = UploadRequest::replace_image("/api/v2/image/WxRHNQD", "sample.jpg");
    client.upload_file(&replace_req, &file_path).await.unwrap();
    let _ = std::fs::remove_file(&file_path);

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].body, payload);
    assert_eq!(reqs[0].headers["content-md5"], expected_md5);
    assert_eq!(reqs[0].headers["x-smug-albumuri"], "/api/v2/album/Alb1");
    assert_eq!(reqs[0].headers["x-smug-title"], "Title");
    assert!(reqs[0].headers["authorization"].starts_with("OAuth "));

    assert_eq!(reqs[1].headers["x-smug-imageuri"], "/api/v2/image/WxRHNQD");
    assert!(!reqs[1].headers.contains_key("x-smug-albumuri"));
    assert!(!reqs[1].headers.contains_key("x-smug-title"));
    handle.abort();
}

#[tokio::test]
async fn upload_outcomes_distinguish_declined_uncertain_and_never_sent() {
    let (origin_fail, _, h1) = spawn_fake_server(|_| {
        FakeReply::json(json!({"stat": "fail", "code": 64, "message": "unknown file type"}))
    })
    .await;
    let err = test_client(&origin_fail)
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

    let (origin_drop, captured_drop, h2) = spawn_fake_server(|_| FakeReply::DropAfterBody).await;
    let file_path = std::env::temp_dir().join(format!("smugmug-drop-{}.jpg", std::process::id()));
    std::fs::write(&file_path, b"jpeg-bytes").unwrap();
    let err = test_client(&origin_drop)
        .upload_file(
            &UploadRequest::to_album("/api/v2/album/A", "p.jpg"),
            &file_path,
        )
        .await
        .unwrap_err();
    let _ = std::fs::remove_file(&file_path);
    assert_eq!(err.outcome(), RequestOutcome::Uncertain);
    assert!(matches!(err, SmugMugError::Uncertain(_)));
    assert_eq!(captured_drop.lock().unwrap().len(), 1);
    h2.abort();

    let (origin_503, _, h3) = spawn_fake_server(|_| {
        FakeReply::status(
            "503 Service Unavailable",
            vec![("Retry-After".into(), "7".into())],
            b"busy",
        )
    })
    .await;
    let err = test_client(&origin_503)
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
async fn writes_refuse_off_origin_urls_and_sanitize_api_errors() {
    let (other_origin, other_captured, h_other) =
        spawn_fake_server(|_| FakeReply::json(json!({"Code": 200, "Message": "Ok"}))).await;
    let other_child = format!("{other_origin}/steal-post");
    let other_child_bg = other_child.clone();
    let (api_origin, _, h_api) = spawn_fake_server(move |req| {
        if req.target.starts_with("/api/v2/node/root") {
            FakeReply::json(json!({
                "Code": 200,
                "Message": "Ok",
                "Response": { "Node": node_json("root", "Root", Some(&other_child_bg)) }
            }))
        } else {
            FakeReply::json(json!({"Code": 400, "Message": format!("a\nb {}", "x".repeat(300))}))
        }
    })
    .await;

    let client = test_client(&api_origin);
    for res in [
        client
            .post::<serde_json::Value>(&other_child, b"{}".to_vec(), None)
            .await,
        client
            .patch::<serde_json::Value>(&other_child, b"{}".to_vec(), None)
            .await,
    ] {
        let err = res.err().unwrap();
        assert_eq!(err.outcome(), RequestOutcome::Declined);
        assert!(matches!(err, SmugMugError::InvalidInput(_)));
    }

    let root = Node::from_id(client.clone(), "root").await.unwrap();
    let err = root
        .create_album(CreateAlbumProps {
            name: "Trips".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(err, SmugMugError::InvalidInput(_)));
    assert!(other_captured.lock().unwrap().is_empty());

    let err = client
        .get::<serde_json::Value>(&format!("{api_origin}/api/v2/fail"), None)
        .await
        .err()
        .unwrap();
    match err {
        SmugMugError::ApiResponse(400, msg) => {
            assert!(!msg.contains('\n') && msg.chars().count() <= 200);
        }
        other => panic!("expected ApiResponse(400, _), got {other:?}"),
    }

    h_api.abort();
    h_other.abort();
}

#[tokio::test]
async fn archive_download_verifies_size_and_md5_and_strips_oauth_on_external_redirect() {
    let payload = b"original-raw-image-payload-bytes".to_vec();
    let good_md5 = format!("{:x}", md5::compute(&payload));
    let payload_cdn = payload.clone();
    let (cdn_origin, cdn_captured, h_cdn) =
        spawn_fake_server(move |_| FakeReply::status("200 OK", vec![], payload_cdn.clone())).await;

    let cdn_url = format!("{cdn_origin}/archive.jpg");
    let md5_bg = good_md5.clone();
    let payload_len = payload.len() as u64;
    let (api_origin, api_captured, h_api) = spawn_fake_server(move |req| {
        if req.target.starts_with("/api/v2/image/ImgKey1") {
            FakeReply::json(json!({
                "Code": 200,
                "Message": "Ok",
                "Response": {
                    "Image": {
                        "Uri": "/api/v2/image/ImgKey1-0",
                        "Title": "Sunset",
                        "Altitude": 0,
                        "Format": "JPG",
                        "FileName": "photo.jpg",
                        "ImageKey": "ImgKey1",
                        "KeywordArray": [],
                        "ArchivedUri": "/archive-redirect",
                        "ArchivedMD5": md5_bg,
                        "ArchivedSize": payload_len,
                        "Processing": false,
                        "IsVideo": false,
                        "Hidden": false,
                        "Watermarked": false,
                        "DateTimeUploaded": "2026-01-01T00:00:00Z",
                        "LastUpdated": "2026-01-01T00:00:00Z"
                    }
                }
            }))
        } else {
            FakeReply::status("302 Found", vec![("Location".into(), cdn_url.clone())], [])
        }
    })
    .await;

    let mut img = Image::from_uri(test_client(&api_origin), "/api/v2/image/ImgKey1")
        .await
        .unwrap();
    img.archived_uri = Some(format!("{api_origin}/archive-redirect"));

    let mut out = Vec::new();
    let downloaded = img.download_archive_to_writer(&mut out).await.unwrap();
    assert_eq!(out, payload);
    assert_eq!(downloaded.bytes, payload_len);
    assert_eq!(downloaded.md5, good_md5);
    assert!(
        api_captured
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.headers.contains_key("authorization"))
    );
    assert!(
        !cdn_captured.lock().unwrap()[0]
            .headers
            .contains_key("authorization")
    );

    img.archived_md5 = Some("00000000000000000000000000000000".into());
    let err = img
        .download_archive_to_writer(&mut Vec::new())
        .await
        .unwrap_err();
    assert!(matches!(err, SmugMugError::ChecksumMismatch { .. }));

    img.archived_md5 = Some(good_md5);
    img.archived_size = Some(payload_len + 10);
    let err = img
        .download_archive_to_writer(&mut Vec::new())
        .await
        .unwrap_err();
    assert!(matches!(err, SmugMugError::SizeMismatch { .. }));

    h_api.abort();
    h_cdn.abort();
}

#[tokio::test]
async fn oauth_requests_send_header_params_skip_redirects_and_redact_bodies() {
    let (other_origin, other_captured, h_other) = spawn_fake_server(|_| {
        FakeReply::status("200 OK", vec![], b"oauth_token=stolen&oauth_token_secret=s")
    })
    .await;
    let redirect_target = format!("{other_origin}/redirected");
    let (oauth_origin, oauth_captured, h_oauth) =
        spawn_fake_server(move |req| match req.target.as_str() {
            "/req" => FakeReply::status(
                "200 OK",
                vec![],
                b"oauth_token=rtok&oauth_token_secret=rsec&oauth_callback_confirmed=true",
            ),
            "/acc" => FakeReply::status(
                "200 OK",
                vec![],
                b"oauth_token=atok&oauth_token_secret=asec",
            ),
            "/redirect" => FakeReply::status(
                "302 Found",
                vec![("Location".into(), redirect_target.clone())],
                b"SHOULD_NOT_LEAK",
            ),
            "/bad-auth" => FakeReply::status("401 Unauthorized", vec![], b"SUPER_SECRET_BODY"),
            _ => FakeReply::status("200 OK", vec![], b"oauth_token=PARTIAL_SECRET_LEAK"),
        })
        .await;

    let req_tok = oauth1_request_token_with_url(
        &format!("{oauth_origin}/req"),
        "ckey",
        "csec",
        "http://127.0.0.1:9999/",
        Some("smugmug-test/1.0"),
    )
    .await
    .unwrap();
    let auth_url =
        oauth1_authorize_url_with_base(&format!("{oauth_origin}/auth"), &req_tok, "Full", "Modify")
            .unwrap();
    assert!(auth_url.as_str().contains("oauth_token=rtok"));
    let acc_tok = oauth1_access_token_with_url(
        &format!("{oauth_origin}/acc"),
        "ckey",
        "csec",
        &req_tok,
        "123456",
        Some("smugmug-test/1.0"),
    )
    .await
    .unwrap();
    assert_eq!(
        (acc_tok.token.as_str(), acc_tok.secret.as_str()),
        ("atok", "asec")
    );

    {
        let reqs = oauth_captured.lock().unwrap();
        assert!(
            reqs[0].headers["authorization"]
                .contains("oauth_callback=\"http%3A%2F%2F127.0.0.1%3A9999%2F\"")
        );
        assert!(reqs[1].headers["authorization"].contains("oauth_verifier=\"123456\""));
        assert_eq!(reqs[0].headers["user-agent"], "smugmug-test/1.0");
    }

    for (path, secret) in [
        ("/redirect", "SHOULD_NOT_LEAK"),
        ("/bad-auth", "SUPER_SECRET_BODY"),
        ("/partial", "PARTIAL_SECRET_LEAK"),
    ] {
        let err = oauth1_request_token_with_url(
            &format!("{oauth_origin}{path}"),
            "ckey",
            "csec",
            "oob",
            None,
        )
        .await
        .unwrap_err();
        assert!(!err.to_string().contains(secret), "leaked body: {err}");
    }
    assert!(other_captured.lock().unwrap().is_empty());

    h_oauth.abort();
    h_other.abort();
}
