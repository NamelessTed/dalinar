//! The real Container Runtime adapter (Podman's libpod REST API).
//!
//! Default tests run it against a small libpod-shaped server on a Unix
//! socket in a temp dir. The `#[ignore]`d tests use the real Podman on this
//! Host (`cargo test -p dalinar --test podman_runtime -- --ignored`):
//! a tiny image by default (`DALINAR_PODMAN_SMOKE_IMAGE` to override), and
//! the ~0.3 GB llama.cpp Vulkan image through the whole service. Neither
//! touches the 7.7 GB ROCm image.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use dalinar::containers::podman::Podman;
use dalinar::containers::{ContainerRuntime, PullProgress, RuntimeErrorKind};
use serde_json::{Value, json};

const REF: &str = "ghcr.io/example/engine:1.0";
const IMAGE_ID: &str = "30ecbe1509090b38ef3260f3609d64d8261230464eaa4d235901db496e9647fb";
const INDEX_DIGEST: &str =
    "sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";
const PLATFORM_DIGEST: &str =
    "sha256:66a6306db78bf2dbf3487f293aa8d6990d8e506fdffab9cc43fe422becf886e4";

/// What the fake libpod server serves and saw.
#[derive(Default)]
struct Libpod {
    /// Lines of the pull stream (JSON objects), or an HTTP error.
    pull: Option<Result<Vec<Value>, (u16, Value)>>,
    images: Vec<String>,
    requests: Vec<String>,
    /// `RepoDigests` to report instead of the default two.
    repo_digests: Option<Vec<String>>,
}

type Shared = Arc<Mutex<Libpod>>;

struct Server {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    state: Shared,
    _task: tokio::task::JoinHandle<()>,
}

async fn libpod_server(state: Libpod) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("podman.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let state: Shared = Arc::new(Mutex::new(state));
    let app = Router::new()
        .route("/v5.0.0/libpod/images/pull", post(pull))
        .route("/v5.0.0/libpod/system/df", get(df))
        .route("/v5.0.0/libpod/images/{*name}", get(inspect).delete(remove))
        .with_state(state.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Server {
        _dir: dir,
        socket,
        state,
        _task: task,
    }
}

async fn pull(
    State(s): State<Shared>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let mut s = s.lock().unwrap();
    s.requests.push(format!(
        "pull {} progress={}",
        q.get("reference").cloned().unwrap_or_default(),
        q.get("pullProgress").cloned().unwrap_or_default()
    ));
    match s.pull.clone().expect("test set a pull reply") {
        Ok(lines) => {
            if lines.iter().any(|l| l["status"] == "success") {
                s.images.push(q["reference"].clone());
            }
            let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
            (StatusCode::OK, body).into_response()
        }
        Err((status, body)) => {
            (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
        }
    }
}

async fn inspect(State(s): State<Shared>, Path(name): Path<String>) -> Response {
    let name = name.strip_suffix("/json").unwrap_or(&name).to_owned();
    let s = s.lock().unwrap();
    if !s.images.contains(&name) {
        return not_known(&name);
    }
    axum::Json(json!({
        "Id": IMAGE_ID,
        "Digest": PLATFORM_DIGEST,
        "RepoDigests": s.repo_digests.clone().unwrap_or_else(|| vec![
            format!("ghcr.io/example/engine@{PLATFORM_DIGEST}"),
            format!("ghcr.io/example/engine@{INDEX_DIGEST}"),
        ]),
        "RepoTags": [name],
        "Size": 4670414,
        "Labels": { "radiance.gpu-targets": "gfx1201;gfx11-generic;gfx1151" },
    }))
    .into_response()
}

async fn df(State(s): State<Shared>) -> Response {
    let s = s.lock().unwrap();
    let images: Vec<Value> = s
        .images
        .iter()
        .map(|_| json!({ "ImageID": IMAGE_ID, "Size": 4670414, "SharedSize": 670414, "UniqueSize": 4000000 }))
        .collect();
    axum::Json(json!({ "ImagesSize": 0, "Images": images, "Containers": [], "Volumes": [] }))
        .into_response()
}

async fn remove(State(s): State<Shared>, Path(name): Path<String>) -> Response {
    let mut s = s.lock().unwrap();
    s.requests.push(format!("remove {name}"));
    let Some(i) = s.images.iter().position(|n| *n == name) else {
        return not_known(&name);
    };
    s.images.remove(i);
    axum::Json(json!({ "Deleted": [IMAGE_ID], "Untagged": [name], "ExitCode": 0, "Errors": [] }))
        .into_response()
}

fn not_known(name: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        axum::Json(json!({
            "cause": "image not known",
            "message": format!("{name}: image not known"),
            "response": 404,
        })),
    )
        .into_response()
}

fn blob(id: &str, status: &str, current: Option<u64>, total: u64) -> Value {
    let mut p = json!({ "status": status, "total": total, "progressComponentID": id });
    if let Some(c) = current {
        p["current"] = c.into();
    }
    json!({ "status": "pulling", "stream": "Starting to pull artifact", "pullProgress": p })
}

fn stream(text: &str) -> Value {
    json!({ "status": "pulling", "stream": format!("{text}\n") })
}

#[tokio::test]
async fn pull_sums_layer_progress_and_returns_the_image_with_all_its_digests() {
    let lines = vec![
        stream(&format!("Trying to pull {REF}...")),
        stream("Copying blob sha256:aaa"),
        blob("sha256:aaa", "pulling", None, 1000),
        stream("Copying blob sha256:bbb"),
        blob("sha256:bbb", "pulling", Some(100), 3000),
        blob("sha256:aaa", "pulling", Some(500), 1000),
        blob("sha256:ccc", "skipped", None, 200),
        blob("sha256:aaa", "success", Some(1000), 1000),
        blob("sha256:bbb", "success", Some(3000), 3000),
        stream("Writing manifest to image destination"),
        json!({ "status": "success", "images": [IMAGE_ID], "id": IMAGE_ID }),
    ];
    let server = libpod_server(Libpod {
        pull: Some(Ok(lines)),
        ..Default::default()
    })
    .await;
    let podman = Podman::with_socket(&server.socket);

    let seen: Mutex<Vec<PullProgress>> = Mutex::default();
    let record = |p: PullProgress| seen.lock().unwrap().push(p);
    let image = podman.pull_image(REF, &record).await.expect("pull works");

    assert_eq!(image.id, IMAGE_ID);
    assert_eq!(image.size_bytes, 4670414);
    assert!(
        image.digests.contains(&INDEX_DIGEST.to_owned()),
        "{image:?}"
    );
    assert!(image.digests.contains(&PLATFORM_DIGEST.to_owned()));
    let seen = seen.into_inner().unwrap();
    let last = seen.last().expect("progress was reported");
    assert_eq!(last.downloaded_bytes, 4200);
    assert_eq!(last.total_bytes, 4200);
    let mid = seen
        .iter()
        .find(|p| p.downloaded_bytes == 600)
        .expect("aaa at 500 plus bbb at 100");
    assert_eq!(mid.total_bytes, 4000);
    assert_eq!(mid.message.as_deref(), Some("Copying blob sha256:bbb"));
    assert_eq!(
        server.state.lock().unwrap().requests,
        [format!("pull {REF} progress=true")]
    );
}

/// A multi-arch image (Unsloth's `ubuntu:24.04`, 2026-11-26): `Digest` is
/// the platform manifest Podman picked, while the digest a pin names is the
/// tag's index digest, which only `RepoDigests` carries. The image's
/// digests are its RepoDigests, so an index pin matches and the platform
/// digest is not mistaken for what the registry published.
#[tokio::test]
async fn an_image_pulled_by_digest_is_known_by_its_repo_digests() {
    let pinned = format!("{REF}@{INDEX_DIGEST}");
    let server = libpod_server(Libpod {
        pull: Some(Ok(vec![
            json!({ "status": "success", "images": [IMAGE_ID], "id": IMAGE_ID }),
        ])),
        repo_digests: Some(vec![format!("ghcr.io/example/engine@{INDEX_DIGEST}")]),
        ..Default::default()
    })
    .await;
    let podman = Podman::with_socket(&server.socket);

    let image = podman.pull_image(&pinned, &|_| {}).await.expect("pull");
    assert_eq!(image.digests, [INDEX_DIGEST]);
    assert_eq!(
        server.state.lock().unwrap().requests,
        [format!("pull {pinned} progress=true")]
    );
    let found = podman.image(&pinned).await.unwrap().expect("stored");
    assert_eq!(found.digests, [INDEX_DIGEST]);
}

#[tokio::test]
async fn an_unknown_image_is_not_found() {
    let server = libpod_server(Libpod {
        pull: Some(Err((
            404,
            json!({ "cause": "manifest unknown", "message": "reading manifest 1.0 in ghcr.io/example/engine: manifest unknown", "response": 404 }),
        ))),
        ..Default::default()
    })
    .await;
    let podman = Podman::with_socket(&server.socket);
    let err = podman.pull_image(REF, &|_| {}).await.unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::NotFound);
    assert!(err.message.contains("manifest unknown"), "{err:?}");
}

#[tokio::test]
async fn an_error_in_the_pull_stream_fails_the_pull_with_its_message() {
    let lines = vec![
        stream("Copying blob sha256:aaa"),
        blob("sha256:aaa", "pulling", Some(10), 1000),
        json!({ "status": "error", "error": "writing blob: storage: no space left on device" }),
    ];
    let server = libpod_server(Libpod {
        pull: Some(Ok(lines)),
        ..Default::default()
    })
    .await;
    let podman = Podman::with_socket(&server.socket);
    let err = podman.pull_image(REF, &|_| {}).await.unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::Failed);
    assert!(err.message.contains("no space left on device"), "{err:?}");
}

#[tokio::test]
async fn a_stream_that_ends_without_success_is_a_failed_pull() {
    let lines = vec![blob("sha256:aaa", "pulling", Some(10), 1000)];
    let server = libpod_server(Libpod {
        pull: Some(Ok(lines)),
        ..Default::default()
    })
    .await;
    let podman = Podman::with_socket(&server.socket);
    let err = podman.pull_image(REF, &|_| {}).await.unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::Failed);
}

#[tokio::test]
async fn image_lookup_and_removal_report_what_is_stored_and_freed() {
    let server = libpod_server(Libpod {
        images: vec![REF.to_owned()],
        ..Default::default()
    })
    .await;
    let podman = Podman::with_socket(&server.socket);

    let image = podman.image(REF).await.unwrap().expect("stored");
    assert_eq!(
        image.labels.get("radiance.gpu-targets").map(String::as_str),
        Some("gfx1201;gfx11-generic;gfx1151"),
        "the image's labels are read (28)"
    );
    assert_eq!(podman.image("ghcr.io/example/other:1").await.unwrap(), None);

    let removed = podman.remove_image(REF).await.unwrap();
    assert_eq!(
        removed.freed_bytes, 4000000,
        "the unique size, not the shared part"
    );
    assert_eq!(podman.image(REF).await.unwrap(), None);
    let again = podman.remove_image(REF).await.unwrap_err();
    assert_eq!(again.kind, RuntimeErrorKind::NotFound);
}

#[tokio::test]
async fn a_socket_nobody_listens_on_means_podman_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let podman = Podman::with_socket(dir.path().join("none.sock"));
    let err = podman.image(REF).await.unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::Unavailable);
}

// ---- Real Podman (opt-in) ----

#[tokio::test]
#[ignore = "needs real Podman and the network; pulls a ~2 MB image"]
async fn real_podman_pulls_inspects_and_removes_a_small_image() {
    let image = std::env::var("DALINAR_PODMAN_SMOKE_IMAGE")
        .unwrap_or_else(|_| "docker.io/library/busybox:1.37".into());
    let podman = Podman::new();
    let seen: Mutex<Vec<PullProgress>> = Mutex::default();
    let record = |p: PullProgress| seen.lock().unwrap().push(p);

    let pulled = podman.pull_image(&image, &record).await.expect("pull");
    let last = seen.lock().unwrap().last().cloned().expect("progress");
    println!("pulled {image}: {pulled:?}, last progress {last:?}");
    assert!(pulled.size_bytes > 0);
    assert!(last.total_bytes > 0 && last.downloaded_bytes == last.total_bytes);
    assert!(pulled.digests.iter().all(|d| d.starts_with("sha256:")));

    let found = podman
        .image(&image)
        .await
        .expect("inspect")
        .expect("stored");
    assert_eq!(found.id, pulled.id);
    let removed = podman.remove_image(&image).await.expect("remove");
    println!("removed, freed {} bytes", removed.freed_bytes);
    assert!(removed.freed_bytes > 0);
    assert_eq!(podman.image(&image).await.expect("inspect"), None);

    let missing = podman
        .pull_image("ghcr.io/ggml-org/llama.cpp:server-vulkan-b1", &|_| {})
        .await
        .unwrap_err();
    assert_eq!(missing.kind, RuntimeErrorKind::NotFound, "{missing:?}");
}

/// A multi-arch image pulled by its index digest (as the Installer pulls a
/// pinned Build) is found again under that reference and known by the
/// pinned digest (`real_podman_pulls_a_multi_arch` to run just this).
#[tokio::test]
#[ignore = "needs real Podman and the network; pulls alpine 3.21 (~4 MB)"]
async fn real_podman_pulls_a_multi_arch_image_by_its_index_digest() {
    const INDEX: &str = "sha256:bc21487101ae47172509130ee1092cc273a831968d64b617776d1f69c81e42ab";
    let pinned = format!("docker.io/library/alpine:3.21@{INDEX}");
    let podman = Podman::new();
    let pulled = podman.pull_image(&pinned, &|_| {}).await.expect("pull");
    println!("pulled {pinned}: {pulled:?}");
    assert!(pulled.digests.contains(&INDEX.to_owned()), "{pulled:?}");
    let found = podman
        .image(&pinned)
        .await
        .expect("inspect")
        .expect("stored under the pinned reference");
    assert_eq!(found.id, pulled.id);
    podman.remove_image(&pinned).await.expect("remove");
    assert_eq!(podman.image(&pinned).await.expect("inspect"), None);
}

#[tokio::test]
#[ignore = "needs real Podman and the network; pulls the ~0.3 GB llama.cpp Vulkan image"]
async fn real_podman_installs_and_uninstalls_the_llama_cpp_vulkan_build() {
    use dalinar_testkit::TestHarness;
    let svc = TestHarness::builder()
        .container_runtime(Podman::new())
        .start()
        .await;
    let mut events = svc.events().await;
    let path = "/api/engines/llama-cpp/builds/vulkan/install";
    let resp = svc.post(path, &json!({})).await;
    assert_eq!(resp.status(), 202);
    let mut max_seen = 0u64;
    let installed = loop {
        let list = events.next_of("engines").await;
        let b = list["engines"][0]["builds"][0].clone();
        if let Some(n) = b["install"]["progress"]["downloaded_bytes"].as_u64() {
            if n > max_seen + 50_000_000 || max_seen == 0 {
                println!("{} / {}", n, b["install"]["progress"]["total_bytes"]);
            }
            max_seen = max_seen.max(n);
        }
        match b["install"]["state"].as_str() {
            Some("installed") => break b,
            Some("not_installed") if b["install"]["error"].is_object() => {
                panic!("install failed: {:#}", b["install"]["error"])
            }
            _ => {}
        }
    };
    println!("installed: {installed:#}");
    assert!(max_seen > 0, "progress was streamed");
    let reply: Value = svc.delete(path).await.json().await.unwrap();
    println!("uninstalled: {reply:#}");
    assert!(reply["freed_bytes"].as_u64().unwrap() > 0);
}
