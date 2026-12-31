/*
 * Copyright (c) 2026 Craig Hamilton and Contributors.
 * Licensed under either of
 *  - Apache License, Version 2.0 <http://www.apache.org/licenses/LICENSE-2.0> OR
 *  - MIT license <http://opensource.org/licenses/MIT>
 *  at your option.
 */

//! Local fake-server tests for client configuration and API flows without live SmugMug calls.
#![cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]

use futures::{StreamExt, pin_mut};
use serde_json::json;
use smugmug::v2::{Client, ClientOrigins, Creds, NodeTypeFilters, SortDirection, SortMethod, User};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Debug)]
struct CapturedRequest {
    target: String,
    headers: HashMap<String, String>,
}

struct FakeReply {
    status: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl FakeReply {
    fn json(body: serde_json::Value) -> Self {
        Self {
            status: "200 OK",
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: serde_json::to_vec(&body).unwrap(),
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
    let target = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .to_string();
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    CapturedRequest { target, headers }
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
                let reply = handler(&req);
                let mut resp = format!(
                    "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    reply.status,
                    reply.body.len()
                );
                for (k, v) in reply.headers {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str("\r\n");
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.write_all(&reply.body).await;
                let _ = stream.shutdown().await;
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
