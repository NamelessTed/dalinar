//! The real Hugging Face Model Source adapter.
//!
//! Hermetic tests run the whole service against a local server that answers
//! like the Hub (response shapes copied from live probes of
//! `ggml-org/tiny-llamas`, 2026-11). One opt-in test talks to the real Hub:
//!
//! ```sh
//! cargo test -p dalinar --test huggingface_source -- --ignored --nocapture
//! ```

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use dalinar::model_source::huggingface::HuggingFace;
use dalinar_testkit::TestHarness;
use dalinar_testkit::fakes::gguf::gguf;
use dalinar_testkit::fakes::model_source::sha256_hex;
use dalinar_testkit::sse::EventStream;
use futures_util::StreamExt;
use serde_json::{Value, json};

const REVISION: &str = "99dd1a73db5a37100bd4ae633f4cfce6560e1567";

/// A request path and the `Authorization` header it carried.
type AuthSeen = (String, Option<String>);

#[derive(Clone)]
struct Hub {
    model: Arc<Vec<u8>>,
    /// Serve bytes that don't match the published sha256.
    tamper: bool,
    requests: Arc<Mutex<Vec<String>>>,
    /// Every request's path and its `Authorization` header.
    auth: Arc<Mutex<Vec<AuthSeen>>>,
    /// `Range` headers the CDN got, in order.
    ranges: Arc<Mutex<Vec<Option<String>>>>,
    /// The next CDN transfer drops the connection after this many bytes.
    drop_cdn_at: Arc<Mutex<Option<usize>>>,
    /// The CDN answers 200 with the whole file even when asked for a range.
    ignore_range: Arc<Mutex<bool>>,
    /// Base URL of the CDN (a second listener: another origin).
    cdn_url: Arc<Mutex<String>>,
}

/// Tokens the local Hub knows: one whose account accepted the gated repo's
/// licence, one whose account didn't.
const LICENSED: &str = "hf_Licensed123";
const UNLICENSED: &str = "hf_NoLicence456";

async fn start_hub(tamper: bool) -> (String, Hub, tokio::task::JoinHandle<()>) {
    let hub = Hub {
        model: Arc::new(gguf("llama").name("llama").filler(20_000).bytes()),
        tamper,
        requests: Arc::default(),
        auth: Arc::default(),
        ranges: Arc::default(),
        drop_cdn_at: Arc::default(),
        ignore_range: Arc::default(),
        cdn_url: Arc::default(),
    };
    let app = Router::new()
        .route("/api/models", get(search))
        .route("/api/models/{owner}/{name}", get(repo_info))
        .route("/{owner}/{name}/resolve/{rev}/{*path}", get(resolve))
        .route("/cdn/{*path}", get(cdn))
        .route("/releases/download/{tag}/{file}", get(release_asset))
        .with_state(hub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    // The CDN is another origin, as in production (`cdn-lfs.hf.co` etc.).
    let cdn_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    *hub.cdn_url.lock().unwrap() = format!("http://{}", cdn_listener.local_addr().unwrap());
    let cdn_app = app.clone();
    let task = tokio::spawn(async move {
        let cdn = tokio::spawn(async move { axum::serve(cdn_listener, cdn_app).await.unwrap() });
        axum::serve(listener, app).await.unwrap();
        cdn.abort();
    });
    (url, hub, task)
}

fn record(hub: &Hub, path: &str, query: &Option<String>, headers: &HeaderMap) {
    let q = query
        .as_deref()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    hub.requests.lock().unwrap().push(format!("{path}{q}"));
    let auth = headers
        .get(header::AUTHORIZATION)
        .map(|v| v.to_str().unwrap().to_owned());
    hub.auth.lock().unwrap().push((path.to_owned(), auth));
}

async fn search(State(hub): State<Hub>, RawQuery(q): RawQuery, headers: HeaderMap) -> Response {
    record(&hub, "/api/models", &q, &headers);
    // Shape of `GET /api/models?search=...` (no file sizes in it).
    axum::Json(json!([
        { "_id": "664def996933307b2066cbbd", "id": "ggml-org/tiny-llamas", "likes": 4,
          "trendingScore": 0, "private": false, "downloads": 22927,
          "tags": ["gguf", "endpoints_compatible", "region:us"],
          "createdAt": "2024-05-22T13:14:01.000Z", "modelId": "ggml-org/tiny-llamas" },
        { "_id": "681a7471f403e658abe3f32f", "id": "ggml-org/gone-missing", "likes": 0,
          "downloads": 1, "tags": ["gguf"], "modelId": "ggml-org/gone-missing" }
    ]))
    .into_response()
}

async fn repo_info(
    State(hub): State<Hub>,
    Path((owner, name)): Path<(String, String)>,
    RawQuery(q): RawQuery,
    headers: HeaderMap,
) -> Response {
    record(&hub, &format!("/api/models/{owner}/{name}"), &q, &headers);
    if name == "gone-missing" {
        return (
            StatusCode::UNAUTHORIZED,
            [("x-error-message", "Invalid username or password.")],
            "Invalid username or password.",
        )
            .into_response();
    }
    let gated: Value = if name.starts_with("gated") {
        json!("manual")
    } else {
        json!(false)
    };
    // Shape of `GET /api/models/ggml-org/tiny-llamas?blobs=true`.
    axum::Json(json!({
        "_id": "664def996933307b2066cbbd",
        "id": format!("{owner}/{name}"),
        "private": false,
        "tags": ["gguf", "endpoints_compatible", "region:us"],
        "downloads": 22927, "likes": 4,
        "modelId": format!("{owner}/{name}"), "author": owner,
        "sha": REVISION,
        "lastModified": "2024-05-22T13:15:20.000Z",
        "gated": gated, "disabled": false, "config": {},
        "gguf": { "total": 24407712, "architecture": "llama", "context_length": 128,
                  "bos_token": "<s>", "eos_token": "</s>", "totalFileSize": 19077344 },
        "siblings": [
            { "rfilename": ".gitattributes", "blobId": "81fb7afc90f1eb587f3167889b3209213dd14223", "size": 1738 },
            { "rfilename": "README.md", "blobId": "15459fe1754ebc2245b5e71bdaa3d38e7f599656", "size": 29 },
            { "rfilename": "stories260K.gguf", "blobId": "3e863edbce12f72b420dabd7fc15beb5d3557bb9",
              "size": hub.model.len(),
              "lfs": { "sha256": sha256_hex(&hub.model), "size": hub.model.len(), "pointerSize": 132 } }
        ],
        "spaces": [], "createdAt": "2024-05-22T13:14:01.000Z", "usedStorage": 145292000
    }))
    .into_response()
}

async fn resolve(
    State(hub): State<Hub>,
    Path((owner, name, rev, path)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Response {
    record(
        &hub,
        &format!("/{owner}/{name}/resolve/{rev}/{path}"),
        &None,
        &headers,
    );
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if name.starts_with("gated") && auth != Some(&format!("Bearer {LICENSED}")) {
        // Like the Hub: a known token without access is 403, anything
        // else (no token, unknown token) 401.
        let status = if auth == Some(&format!("Bearer {UNLICENSED}")) {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::UNAUTHORIZED
        };
        return (
            status,
            [
                ("x-error-code", "GatedRepo"),
                (
                    "x-error-message",
                    "Access to model is restricted. Please log in.",
                ),
            ],
            "Access to model is restricted.",
        )
            .into_response();
    }
    if rev != REVISION {
        return (
            StatusCode::NOT_FOUND,
            [("x-error-code", "RevisionNotFound")],
            "",
        )
            .into_response();
    }
    // Like the Hub: a 302 to a signed CDN URL on another path.
    let mut headers = HeaderMap::new();
    headers.insert(
        header::LOCATION,
        format!(
            "{}/cdn/{path}?X-Amz-Signature=abc",
            hub.cdn_url.lock().unwrap()
        )
        .parse()
        .unwrap(),
    );
    headers.insert(
        "x-linked-etag",
        format!("\"{}\"", sha256_hex(&hub.model)).parse().unwrap(),
    );
    (StatusCode::FOUND, headers).into_response()
}

async fn cdn(State(hub): State<Hub>, Path(path): Path<String>, headers: HeaderMap) -> Response {
    record(&hub, &format!("/cdn/{path}"), &None, &headers);
    let range = headers
        .get(header::RANGE)
        .map(|v| v.to_str().unwrap().to_owned());
    hub.ranges.lock().unwrap().push(range.clone());
    let mut body = hub.model.to_vec();
    if hub.tamper {
        body[100] ^= 1;
    }
    let len = body.len();
    let start = match range.as_deref() {
        Some(r) if !*hub.ignore_range.lock().unwrap() => r
            .strip_prefix("bytes=")
            .and_then(|r| r.strip_suffix('-'))
            .and_then(|n| n.parse::<usize>().ok()),
        _ => None,
    };
    let mut resp = Response::new(axum::body::Body::empty());
    let rest = match start {
        Some(start) => {
            *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
            resp.headers_mut().insert(
                header::CONTENT_RANGE,
                format!("bytes {start}-{}/{len}", len - 1).parse().unwrap(),
            );
            body[start..].to_vec()
        }
        None => body,
    };
    resp.headers_mut()
        .insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
    match hub.drop_cdn_at.lock().unwrap().take() {
        Some(at) => {
            // Send `at` bytes, then break the connection.
            let first = bytes::Bytes::copy_from_slice(&rest[..at.min(rest.len())]);
            let broken = futures_util::stream::iter([Ok::<_, std::io::Error>(first)]).chain(
                futures_util::stream::once(async {
                    // Let the bytes reach the client before the break.
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    Err(std::io::Error::other("connection reset"))
                }),
            );
            *resp.body_mut() = axum::body::Body::from_stream(broken);
        }
        None => *resp.body_mut() = axum::body::Body::from(rest),
    }
    resp
}

/// Like a forge's release asset: a redirect to the CDN.
async fn release_asset(
    State(hub): State<Hub>,
    Path((tag, file)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    record(
        &hub,
        &format!("/releases/download/{tag}/{file}"),
        &None,
        &headers,
    );
    let to = format!("{}/cdn/{file}", hub.cdn_url.lock().unwrap());
    (StatusCode::FOUND, [(header::LOCATION, to)]).into_response()
}

async fn finished(events: &mut EventStream, id: &str) -> Value {
    loop {
        let all = events.next_of("downloads").await;
        if let Some(d) = all["downloads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == id)
            && (d["state"] == "completed" || d["state"] == "failed")
        {
            return d.clone();
        }
    }
}

async fn download(svc: &TestHarness, repo_id: &str, file: &str) -> Value {
    let mut events = svc.events().await;
    let started: Value = svc
        .post_json(
            "/api/downloads",
            &json!({ "repo_id": repo_id, "file": file }),
        )
        .await;
    finished(&mut events, started["id"].as_str().unwrap()).await
}

/// A file kept in git (not LFS) has no published SHA-256; its git blob id
/// is what verifies it (28: a checkpoint's configs and tokenizer files).
#[tokio::test]
async fn non_lfs_files_carry_their_git_blob_id() {
    use dalinar::model_source::ModelSource;
    let (url, _hub, _task) = start_hub(false).await;
    let repo = HuggingFace::with_base_url(&url)
        .repo("ggml-org/tiny-llamas")
        .await
        .unwrap();
    let file = |p: &str| repo.files.iter().find(|f| f.path == p).unwrap().clone();
    let readme = file("README.md");
    assert_eq!(readme.sha256, None);
    assert_eq!(
        readme.git_sha1.as_deref(),
        Some("15459fe1754ebc2245b5e71bdaa3d38e7f599656")
    );
    let model = file("stories260K.gguf");
    assert!(model.sha256.is_some());
    assert_eq!(
        model.git_sha1, None,
        "an LFS blob id is the pointer's, not the file's"
    );
}

#[tokio::test]
async fn search_asks_the_hub_for_gguf_repos_and_lists_their_files_with_sizes() {
    let (url, hub, _task) = start_hub(false).await;
    let svc = TestHarness::builder()
        .model_source(HuggingFace::with_base_url(&url))
        .start()
        .await;

    let results: Value = svc
        .get_json("/api/sources/huggingface/search?q=tiny%20llamas")
        .await;

    let requests = hub.requests.lock().unwrap().clone();
    let search = requests
        .iter()
        .find(|r| r.starts_with("/api/models?"))
        .unwrap();
    assert!(search.contains("search=tiny+llamas"), "{search}");
    assert!(search.contains("filter=gguf"), "{search}");
    assert!(requests.contains(&"/api/models/ggml-org/tiny-llamas?blobs=true".to_owned()));

    // The repo that vanished between search and listing is skipped.
    assert_eq!(
        results["families"].as_array().unwrap().len(),
        1,
        "{results:#}"
    );
    let family = &results["families"][0];
    assert_eq!(family["id"], "ggml-org/tiny-llamas");
    let m = &family["models"][0];
    assert_eq!(m["name"], "stories260K");
    assert_eq!(m["format"], "gguf");
    assert_eq!(m["architecture"], "llama");
    assert_eq!(m["size_bytes"], hub.model.len());
    assert_eq!(m["gated"], false);
}

#[tokio::test]
async fn download_follows_the_cdn_redirect_at_the_pinned_revision_and_verifies_the_lfs_sha256() {
    let (url, hub, _task) = start_hub(false).await;
    let svc = TestHarness::builder()
        .model_source(HuggingFace::with_base_url(&url))
        .start()
        .await;

    let done = download(&svc, "ggml-org/tiny-llamas", "stories260K.gguf").await;
    assert_eq!(done["state"], "completed", "{done:#}");

    let requests = hub.requests.lock().unwrap().clone();
    assert!(requests.contains(&format!(
        "/ggml-org/tiny-llamas/resolve/{REVISION}/stories260K.gguf"
    )));
    assert!(requests.contains(&"/cdn/stories260K.gguf".to_owned()));
    let library: Value = svc.get_json("/api/library").await;
    let m = &library["families"][0]["models"][0];
    assert_eq!(m["files"][0]["sha256"], sha256_hex(&hub.model));
    assert_eq!(m["architecture"], "llama");
}

#[tokio::test]
async fn bytes_that_do_not_match_the_hub_checksum_never_enter_the_library() {
    let (url, _hub, _task) = start_hub(true).await;
    let svc = TestHarness::builder()
        .model_source(HuggingFace::with_base_url(&url))
        .start()
        .await;

    let done = download(&svc, "ggml-org/tiny-llamas", "stories260K.gguf").await;
    assert_eq!(done["error"]["code"], "checksum_mismatch");
    let library: Value = svc.get_json("/api/library").await;
    assert_eq!(library["model_count"], 0);
}

#[tokio::test]
async fn a_gated_hub_repo_is_reported_as_gated() {
    let (url, _hub, _task) = start_hub(false).await;
    let svc = TestHarness::builder()
        .model_source(HuggingFace::with_base_url(&url))
        .start()
        .await;

    let results: Value = svc.get_json("/api/sources/huggingface/search?q=x").await;
    assert_eq!(results["families"][0]["models"][0]["gated"], false);

    let done = download(&svc, "meta/gated-llama", "stories260K.gguf").await;
    assert_eq!(done["state"], "failed");
    assert_eq!(done["error"]["code"], "gated_token_required");
}

async fn hub_service(url: &str) -> TestHarness {
    TestHarness::builder()
        .model_source(HuggingFace::with_base_url(url))
        .start()
        .await
}

async fn set_token(svc: &TestHarness, token: &str) {
    let resp = svc
        .put(
            "/api/settings/huggingface-token",
            &json!({ "token": token }),
        )
        .await;
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn gated_hub_answers_tell_a_missing_token_a_rejected_token_and_a_missing_licence_apart() {
    let (url, _hub, _task) = start_hub(false).await;
    let svc = hub_service(&url).await;

    let missing = download(&svc, "meta/gated-llama", "stories260K.gguf").await;
    assert_eq!(missing["error"]["code"], "gated_token_required");

    set_token(&svc, "hf_Unknown789").await;
    svc.delete(&format!(
        "/api/downloads/{}",
        missing["id"].as_str().unwrap()
    ))
    .await;
    let rejected = download(&svc, "meta/gated-llama", "stories260K.gguf").await;
    assert_eq!(rejected["error"]["code"], "gated_token_rejected");

    set_token(&svc, UNLICENSED).await;
    svc.delete(&format!(
        "/api/downloads/{}",
        rejected["id"].as_str().unwrap()
    ))
    .await;
    let licence = download(&svc, "meta/gated-llama", "stories260K.gguf").await;
    assert_eq!(licence["error"]["code"], "gated_license_required");
    assert!(
        licence["error"]["message"]
            .as_str()
            .unwrap()
            .contains("https://huggingface.co/meta/gated-llama")
    );
}

#[tokio::test]
async fn the_token_goes_to_the_hub_for_the_download_but_never_to_the_cdn_or_the_api() {
    let (url, hub, _task) = start_hub(false).await;
    let svc = hub_service(&url).await;
    set_token(&svc, LICENSED).await;

    let results: Value = svc.get_json("/api/sources/huggingface/search?q=x").await;
    assert_eq!(results["families"].as_array().unwrap().len(), 1);
    let done = download(&svc, "meta/gated-llama", "stories260K.gguf").await;
    assert_eq!(done["state"], "completed", "{done:#}");

    let bearer = format!("Bearer {LICENSED}");
    for (path, auth) in hub.auth.lock().unwrap().iter() {
        if path.contains("/resolve/") {
            assert_eq!(auth.as_deref(), Some(bearer.as_str()), "{path}");
        } else {
            assert_eq!(auth, &None, "{path} must not get the token");
        }
    }
    let requests = hub.requests.lock().unwrap().clone();
    assert!(requests.iter().any(|r| r.starts_with("/cdn/")));
}

#[tokio::test]
async fn a_broken_cdn_transfer_resumes_with_a_range_request_and_is_verified() {
    let (url, hub, _task) = start_hub(false).await;
    *hub.drop_cdn_at.lock().unwrap() = Some(5000);
    let svc = hub_service(&url).await;

    let done = download(&svc, "ggml-org/tiny-llamas", "stories260K.gguf").await;
    assert_eq!(done["state"], "completed", "{done:#}");
    assert_eq!(
        hub.ranges.lock().unwrap().clone(),
        [None, Some("bytes=5000-".to_owned())]
    );
    // Back through the Hub each time (signed CDN URLs expire).
    let resolves = hub
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.contains("/resolve/"))
        .count();
    assert_eq!(resolves, 2);
    let library: Value = svc.get_json("/api/library").await;
    let m = &library["families"][0]["models"][0];
    assert_eq!(m["files"][0]["sha256"], sha256_hex(&hub.model));
    let stored = std::path::Path::new(library["root"].as_str().unwrap())
        .join(m["path"].as_str().unwrap())
        .join("stories260K.gguf");
    assert_eq!(std::fs::read(stored).unwrap(), *hub.model);
}

#[tokio::test]
async fn a_server_that_ignores_the_range_gets_the_file_restarted_cleanly() {
    let (url, hub, _task) = start_hub(false).await;
    *hub.drop_cdn_at.lock().unwrap() = Some(5000);
    *hub.ignore_range.lock().unwrap() = true;
    let svc = hub_service(&url).await;

    let done = download(&svc, "ggml-org/tiny-llamas", "stories260K.gguf").await;
    assert_eq!(done["state"], "completed", "{done:#}");
    assert_eq!(hub.ranges.lock().unwrap().len(), 2);
    let library: Value = svc.get_json("/api/library").await;
    assert_eq!(library["model_count"], 1);
}

/// A Paired Model at a direct URL (a release asset that redirects to a
/// CDN, 16), through the adapter itself (manifests only take https URLs, so
/// the service can't be pointed at this local server): the size comes from
/// the server, a resumed transfer starts at the asked byte, and no
/// `Authorization` header is ever sent.
#[tokio::test]
async fn a_release_asset_is_sized_and_resumed_without_any_token() {
    use dalinar::model_source::ModelSource;
    let (url, hub, _task) = start_hub(false).await;
    let source = HuggingFace::with_base_url(&url);
    let asset = format!("{url}/releases/download/v1/stories260K.gguf");

    let file = source.url_file(&asset).await.unwrap();
    assert_eq!(file.size_bytes, hub.model.len() as u64);
    assert_eq!(file.sha256, None);

    let stream = source.download_url(&asset, 5000).await.unwrap();
    assert_eq!(stream.offset, 5000);
    let bytes: Vec<u8> = stream.bytes.map(|b| b.unwrap().to_vec()).concat().await;
    assert_eq!(bytes, hub.model[5000..]);
    assert_eq!(
        hub.ranges
            .lock()
            .unwrap()
            .last()
            .cloned()
            .flatten()
            .as_deref(),
        Some("bytes=5000-")
    );
    for (path, auth) in hub.auth.lock().unwrap().iter() {
        assert_eq!(auth, &None, "{path} must not get a token");
    }

    let missing = source
        .url_file(&format!("{url}/nowhere/nope.gguf"))
        .await
        .unwrap_err();
    assert_eq!(
        missing.kind,
        dalinar::model_source::SourceErrorKind::NotFound,
        "{missing}"
    );
}

#[tokio::test]
async fn an_unknown_hub_repo_is_404() {
    let (url, _hub, _task) = start_hub(false).await;
    let svc = TestHarness::builder()
        .model_source(HuggingFace::with_base_url(&url))
        .start()
        .await;
    let resp = svc
        .post(
            "/api/downloads",
            &json!({ "repo_id": "ggml-org/gone-missing", "file": "x.gguf" }),
        )
        .await;
    assert_eq!(resp.status(), 404);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "not_found_at_source");
}

/// Real network: searches the Hub and downloads `stories260K.gguf`
/// (1.2 MB) from `ggml-org/tiny-llamas`.
#[tokio::test]
#[ignore = "talks to huggingface.co"]
async fn live_search_and_download_of_a_tiny_public_model() {
    let svc = TestHarness::builder()
        .model_source(HuggingFace::new())
        .start()
        .await;

    let results: Value = svc
        .get_json("/api/sources/huggingface/search?q=ggml-org/tiny-llamas")
        .await;
    println!("{}", serde_json::to_string_pretty(&results).unwrap());
    let found = results["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["models"].as_array().unwrap())
        .find(|m| m["repo_id"] == "ggml-org/tiny-llamas" && m["name"] == "stories260K")
        .expect("stories260K in the search results")
        .clone();
    assert_eq!(found["size_bytes"], 1_185_376);

    let done = download(&svc, "ggml-org/tiny-llamas", "stories260K.gguf").await;
    assert_eq!(done["state"], "completed", "{done:#}");

    let library: Value = svc.get_json("/api/library").await;
    println!("{}", serde_json::to_string_pretty(&library).unwrap());
    let m = &library["families"][0]["models"][0];
    assert_eq!(m["architecture"], "llama");
    assert_eq!(m["size_bytes"], 1_185_376);
    assert_eq!(
        m["files"][0]["sha256"],
        "047bf46455a544931cff6fef14d7910154c56afbc23ab1c5e56a72e69912c04b"
    );
}

/// Real network: a gated repo on huggingface.co (Gemma's licence) without a
/// token, then with a made-up one. Nothing is downloaded.
#[tokio::test]
#[ignore = "talks to huggingface.co"]
async fn live_gated_repo_says_a_token_is_needed_then_that_a_bad_one_was_rejected() {
    let svc = TestHarness::builder()
        .model_source(HuggingFace::new())
        .start()
        .await;
    let repo = "google/gemma-3-1b-it-qat-q4_0-gguf";
    let file = "gemma-3-1b-it-q4_0.gguf";

    let done = download(&svc, repo, file).await;
    println!("{done:#}");
    assert_eq!(done["error"]["code"], "gated_token_required");

    set_token(&svc, "hf_DalinarTestNotARealToken").await;
    let resumed: Value = svc
        .post_json(
            &format!("/api/downloads/{}/resume", done["id"].as_str().unwrap()),
            &json!({}),
        )
        .await;
    let mut events = svc.events().await;
    let again = loop {
        let all = events.next_of("downloads").await;
        let d = all["downloads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == resumed["id"])
            .cloned()
            .unwrap();
        if d["state"] == "failed" {
            break d;
        }
    };
    println!("{again:#}");
    assert_eq!(again["error"]["code"], "gated_token_rejected");
}

#[tokio::test]
async fn a_safetensors_search_asks_the_hub_for_safetensors_repos() {
    let (url, hub, _task) = start_hub(false).await;
    let svc = TestHarness::builder()
        .model_source(HuggingFace::with_base_url(&url))
        .start()
        .await;
    let _ = svc
        .get("/api/sources/huggingface/search?q=tiny&format=safetensors")
        .await;
    let requests = hub.requests.lock().unwrap().clone();
    let search = requests
        .iter()
        .find(|r| r.starts_with("/api/models?"))
        .unwrap();
    assert!(search.contains("filter=safetensors"), "{search}");
    assert!(!search.contains("filter=gguf"), "{search}");
}
