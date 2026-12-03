//! No invented pins: every image an Engine Manifest pins
//! (`reference` + `digest` in `crates/dalinar/engines/*.toml`) must exist at
//! its registry. Opt-in, it needs the network:
//!
//! ```sh
//! cargo test -p dalinar --test image_pins -- --ignored --nocapture
//! ```
//!
//! Each pin is a `HEAD /v2/<repo>/manifests/<digest>` with an anonymous pull
//! token (Docker Hub, ghcr.io, or any registry that names its token realm in
//! `WWW-Authenticate`). A 404 fails the test. Whether the tag still points
//! at the pinned digest is printed too, for information only: Dalinar pulls
//! by digest, so a moved tag doesn't break an install.

use std::path::Path;

/// One `{ reference, digest }` pin, and the manifest key path it sits at.
#[derive(Debug)]
struct Pin {
    file: String,
    path: String,
    reference: String,
    digest: String,
    /// The same table's `download_bytes`, when it has one: the manifest's
    /// claim about the linux/amd64 layer sum, checked against the registry.
    download_bytes: Option<u64>,
}

/// Every table with string `reference` and `digest` keys, at any depth.
fn pins_in(file: &str, value: &toml::Value, path: &str, out: &mut Vec<Pin>) {
    match value {
        toml::Value::Table(t) => {
            if let (Some(r), Some(d)) = (
                t.get("reference").and_then(|v| v.as_str()),
                t.get("digest").and_then(|v| v.as_str()),
            ) {
                out.push(Pin {
                    file: file.to_owned(),
                    path: path.to_owned(),
                    reference: r.to_owned(),
                    digest: d.to_owned(),
                    download_bytes: t
                        .get("download_bytes")
                        .and_then(|v| v.as_integer())
                        .map(|v| v as u64),
                });
            }
            for (k, v) in t {
                pins_in(file, v, &format!("{path}.{k}"), out);
            }
        }
        toml::Value::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                pins_in(file, v, &format!("{path}[{i}]"), out);
            }
        }
        _ => {}
    }
}

fn bundled_pins() -> Vec<Pin> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("engines");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
        .collect();
    files.sort();
    let mut pins = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        let value: toml::Value = toml::from_str(&text).unwrap();
        let name = f.file_name().unwrap().to_string_lossy().into_owned();
        pins_in(&name, &value, "", &mut pins);
    }
    pins
}

/// `registry/repo:tag` → (API host, repository, tag). Docker Hub's short
/// names get `library/` and its API host.
fn split_reference(reference: &str) -> (String, String, Option<String>) {
    let name = reference.split_once('@').map_or(reference, |(n, _)| n);
    let (registry, rest) = match name.split_once('/') {
        Some((first, rest)) if first.contains('.') || first.contains(':') => {
            (first.to_owned(), rest.to_owned())
        }
        _ => ("docker.io".to_owned(), name.to_owned()),
    };
    let last = rest.rfind('/').map_or(0, |i| i + 1);
    let (repo, tag) = match rest[last..].rfind(':') {
        Some(i) => (
            rest[..last + i].to_owned(),
            Some(rest[last + i + 1..].to_owned()),
        ),
        None => (rest.clone(), None),
    };
    if registry == "docker.io" {
        let repo = if repo.contains('/') {
            repo
        } else {
            format!("library/{repo}")
        };
        ("registry-1.docker.io".to_owned(), repo, tag)
    } else {
        (registry, repo, tag)
    }
}

const ACCEPT: &str = "application/vnd.oci.image.index.v1+json, \
     application/vnd.docker.distribution.manifest.list.v2+json, \
     application/vnd.oci.image.manifest.v1+json, \
     application/vnd.docker.distribution.manifest.v2+json";

/// The value of `key="value"` in a `WWW-Authenticate: Bearer …` header.
fn auth_param(header: &str, key: &str) -> Option<String> {
    let start = header.find(&format!("{key}=\""))? + key.len() + 2;
    let end = header[start..].find('"')? + start;
    Some(header[start..end].to_owned())
}

/// HEAD a manifest, fetching an anonymous pull token when the registry
/// asks for one. Returns the status and the `Docker-Content-Digest`.
async fn head_manifest(
    client: &reqwest::Client,
    host: &str,
    repo: &str,
    what: &str,
) -> (u16, Option<String>) {
    let url = format!("https://{host}/v2/{repo}/manifests/{what}");
    let mut resp = client
        .head(&url)
        .header("Accept", ACCEPT)
        .send()
        .await
        .unwrap();
    if resp.status() == 401 {
        let challenge = resp
            .headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let realm = auth_param(&challenge, "realm").expect("a Bearer realm");
        let mut token_url = reqwest::Url::parse(&realm).unwrap();
        {
            let mut q = token_url.query_pairs_mut();
            if let Some(service) = auth_param(&challenge, "service") {
                q.append_pair("service", &service);
            }
            q.append_pair("scope", &format!("repository:{repo}:pull"));
        }
        let token: serde_json::Value = client
            .get(token_url)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let token = token["token"]
            .as_str()
            .or(token["access_token"].as_str())
            .expect("an anonymous token")
            .to_owned();
        resp = client
            .head(&url)
            .header("Accept", ACCEPT)
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
    }
    let digest = resp
        .headers()
        .get("docker-content-digest")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    (resp.status().as_u16(), digest)
}

#[test]
fn every_bundled_manifest_pin_is_found() {
    // The hermetic half: the walk finds the pins the network test checks.
    let pins = bundled_pins();
    for engine in ["llama-cpp", "strata", "radiance", "vllm", "unsloth"] {
        assert!(
            pins.iter().any(|p| p.file == format!("{engine}.toml")),
            "{engine}: {pins:#?}"
        );
    }
    assert!(pins.iter().all(|p| p.digest.starts_with("sha256:")));
    assert_eq!(
        split_reference("docker.io/library/ubuntu:24.04"),
        (
            "registry-1.docker.io".into(),
            "library/ubuntu".into(),
            Some("24.04".into())
        )
    );
    assert_eq!(
        split_reference("ghcr.io/ggml-org/llama.cpp:server-vulkan-b12808"),
        (
            "ghcr.io".into(),
            "ggml-org/llama.cpp".into(),
            Some("server-vulkan-b12808".into())
        )
    );
}

/// A pull token for `repo`, or `None` when the registry answered without
/// asking for one (already-authenticated/public without a challenge).
async fn pull_token(client: &reqwest::Client, challenge: &str, repo: &str) -> Option<String> {
    let realm = auth_param(challenge, "realm")?;
    let mut token_url = reqwest::Url::parse(&realm).unwrap();
    {
        let mut q = token_url.query_pairs_mut();
        if let Some(service) = auth_param(challenge, "service") {
            q.append_pair("service", &service);
        }
        q.append_pair("scope", &format!("repository:{repo}:pull"));
    }
    let token: serde_json::Value = client
        .get(token_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    Some(
        token["token"]
            .as_str()
            .or(token["access_token"].as_str())
            .expect("an anonymous token")
            .to_owned(),
    )
}

/// `GET` a manifest (not just `HEAD`), fetching an anonymous pull token
/// first when the registry asks for one. Returns the parsed JSON body.
async fn get_manifest(
    client: &reqwest::Client,
    host: &str,
    repo: &str,
    what: &str,
) -> serde_json::Value {
    let url = format!("https://{host}/v2/{repo}/manifests/{what}");
    let mut resp = client
        .get(&url)
        .header("Accept", ACCEPT)
        .send()
        .await
        .unwrap();
    if resp.status() == 401 {
        let challenge = resp
            .headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        if let Some(token) = pull_token(client, &challenge, repo).await {
            resp = client
                .get(&url)
                .header("Accept", ACCEPT)
                .bearer_auth(token)
                .send()
                .await
                .unwrap();
        }
    }
    resp.json().await.unwrap()
}

/// The linux/amd64 layer sum for a pinned digest: if the manifest is a
/// multi-platform index, find the linux/amd64 entry and recurse into its
/// own manifest; otherwise sum `layers[].size` directly.
async fn linux_amd64_layer_bytes(
    client: &reqwest::Client,
    host: &str,
    repo: &str,
    digest: &str,
) -> u64 {
    let manifest = get_manifest(client, host, repo, digest).await;
    if let Some(manifests) = manifest.get("manifests").and_then(|v| v.as_array()) {
        let amd64 = manifests
            .iter()
            .find(|m| m["platform"]["os"] == "linux" && m["platform"]["architecture"] == "amd64")
            .unwrap_or_else(|| panic!("no linux/amd64 entry in index {manifest:#}"));
        let sub_digest = amd64["digest"].as_str().unwrap();
        return Box::pin(linux_amd64_layer_bytes(client, host, repo, sub_digest)).await;
    }
    manifest["layers"]
        .as_array()
        .unwrap_or_else(|| panic!("no layers in manifest {manifest:#}"))
        .iter()
        .map(|l| l["size"].as_u64().expect("layer size"))
        .sum()
}

#[tokio::test]
#[ignore = "needs the network: recomputes every pin's download_bytes from its registry manifest"]
async fn download_bytes_matches_the_linux_amd64_layer_sum() {
    let client = reqwest::Client::new();
    let mut stale = Vec::new();
    for pin in bundled_pins()
        .into_iter()
        .filter(|p| p.download_bytes.is_some())
    {
        let declared = pin.download_bytes.unwrap();
        let (host, repo, _tag) = split_reference(&pin.reference);
        let actual = linux_amd64_layer_bytes(&client, &host, &repo, &pin.digest).await;
        println!(
            "{}{}: {}@{} declared={declared} registry={actual}",
            pin.file, pin.path, pin.reference, pin.digest
        );
        if actual != declared {
            stale.push(format!(
                "{}{}: {}@{} declares download_bytes={declared} but the registry's \
                 linux/amd64 layer sum is {actual}",
                pin.file, pin.path, pin.reference, pin.digest
            ));
        }
    }
    assert!(stale.is_empty(), "stale download_bytes: {stale:#?}");
}

#[tokio::test]
#[ignore = "needs the network: HEADs every pinned image at its registry"]
async fn every_pinned_image_exists_at_its_registry() {
    let client = reqwest::Client::new();
    let mut missing = Vec::new();
    for pin in bundled_pins() {
        let (host, repo, tag) = split_reference(&pin.reference);
        let (status, _) = head_manifest(&client, &host, &repo, &pin.digest).await;
        let tag_note = match &tag {
            Some(t) => match head_manifest(&client, &host, &repo, t).await {
                (200, Some(d)) if d == pin.digest => "tag still points here".to_owned(),
                (200, Some(d)) => format!("tag moved to {d}"),
                (s, _) => format!("tag answers {s}"),
            },
            None => String::new(),
        };
        println!(
            "{status} {}{}: {}@{} ({tag_note})",
            pin.file, pin.path, pin.reference, pin.digest
        );
        if status != 200 {
            missing.push(format!(
                "{}{}: {}@{} answers {status}",
                pin.file, pin.path, pin.reference, pin.digest
            ));
        }
    }
    assert!(missing.is_empty(), "pins that don't exist: {missing:#?}");
}
