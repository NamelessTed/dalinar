//! Publish — the one deliberate command, run on the NAS (ticket 05,
//! ADR-0012): the real `packaging/nas/publish.sh` runs against a stubbed
//! GitHub Contents API (token as env, no real commits in this run) and signs
//! with a real minisign key pair. The tests assert the enforced upload order
//! package→signature→latest, the resulting repo content served to a Host,
//! the four refusals, and the Self-Update install path on a test Host
//! pointed at the published stub location.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use dalinar::config::SelfUpdateSetting;
use dalinar_release::UpdateConfig;
use dalinar_testkit::FakePackageInstaller;
use dalinar_testkit::TestHarness;
use dalinar_testkit::fakes::releases::{package_bytes, package_name};
use serde_json::{Value, json};

/// The stub repo: a folder of committed files plus the PUT paths, in order.
struct Stub {
    repo: PathBuf,
    puts: Vec<String>,
    deletes: Vec<String>,
    delete_should_fail: Arc<AtomicBool>,
}

#[derive(Clone)]
struct StubState(Arc<Mutex<Stub>>);

impl StubState {
    fn new(repo: PathBuf) -> Self {
        std::fs::create_dir_all(repo.join("releases")).unwrap();
        StubState(Arc::new(Mutex::new(Stub {
            repo,
            puts: Vec::new(),
            deletes: Vec::new(),
            delete_should_fail: Arc::new(AtomicBool::new(false)),
        })))
    }
    fn puts(&self) -> Vec<String> {
        self.0.lock().unwrap().puts.clone()
    }
    fn deletes(&self) -> Vec<String> {
        self.0.lock().unwrap().deletes.clone()
    }
    fn fail_deletes(&self) {
        self.0
            .lock()
            .unwrap()
            .delete_should_fail
            .store(true, Ordering::SeqCst);
    }
    /// Put a file in the repo without recording a PUT (pre-existing state).
    fn seed(&self, name: &str, bytes: Vec<u8>) {
        std::fs::write(self.repo_dir().join(name), bytes).unwrap();
    }
    fn repo_dir(&self) -> PathBuf {
        self.0.lock().unwrap().repo.join("releases")
    }
}

fn stub_sha(bytes: &[u8]) -> String {
    format!("{:040x}", bytes.len())
}

/// The stubbed GitHub Contents API: GET answers with the file's base64
/// content + a sha, PUT records the upload order and commits the bytes.
async fn serve_api(stub: StubState) -> String {
    async fn get_contents(
        State(st): State<StubState>,
        UrlPath((_owner, _repo, name)): UrlPath<(String, String, String)>,
    ) -> (StatusCode, axum::Json<Value>) {
        match std::fs::read(st.repo_dir().join(&name)) {
            Ok(b) => (
                StatusCode::OK,
                json!({
                    "path": format!("releases/{name}"),
                    "sha": stub_sha(&b),
                    "content": STANDARD.encode(&b),
                    "type": "file",
                })
                .into(),
            ),
            Err(_) => (
                StatusCode::NOT_FOUND,
                json!({"message": "Not Found"}).into(),
            ),
        }
    }
    async fn put_contents(
        State(st): State<StubState>,
        UrlPath((_owner, _repo, name)): UrlPath<(String, String, String)>,
        headers: HeaderMap,
        body: axum::Json<Value>,
    ) -> (StatusCode, axum::Json<Value>) {
        assert!(
            headers.contains_key("authorization"),
            "Publish must send the token on every PUT",
        );
        let mut s = st.0.lock().unwrap();
        let content = body
            .get("content")
            .and_then(|c| c.as_str())
            .unwrap_or_default();
        let sha = body.get("sha").and_then(|c| c.as_str());
        let path = s.repo.join("releases").join(&name);
        let exists = path.exists();
        if exists && sha.is_none() {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"message": "updating a file requires its current sha"}).into(),
            );
        }
        if !exists && sha.is_some() {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"message": "creating a file must not pass a sha"}).into(),
            );
        }
        let bytes = STANDARD.decode(content).expect("PUT content is base64");
        std::fs::write(&path, bytes).unwrap();
        s.puts.push(name.clone());
        let code = if exists {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        };
        (
            code,
            json!({"commit": {"sha": stub_sha(name.as_bytes())},
                    "content": {"path": format!("releases/{name}")}})
            .into(),
        )
    }
    async fn delete_contents(
        State(st): State<StubState>,
        UrlPath((_owner, _repo, name)): UrlPath<(String, String, String)>,
    ) -> (StatusCode, axum::Json<Value>) {
        let mut s = st.0.lock().unwrap();
        let path = s.repo.join("releases").join(&name);
        if !path.exists() {
            return (
                StatusCode::NOT_FOUND,
                json!({"message": "Not Found"}).into(),
            );
        }
        if s.delete_should_fail.load(Ordering::SeqCst) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"message": "delete exploded"}).into(),
            );
        }
        std::fs::remove_file(&path).unwrap();
        s.deletes.push(name.clone());
        (StatusCode::NO_CONTENT, json!({}).into())
    }
    let app = Router::new()
        .route(
            "/repos/{owner}/{repo}/contents/releases/{name}",
            get(get_contents).put(put_contents).delete(delete_contents),
        )
        .with_state(stub);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// A stub Release Location serving the stub repo folder, exactly as raw
/// serves `releases/` (clean 404 on a missing name).
async fn serve_location(stub: StubState) -> String {
    async fn file(
        State(st): State<StubState>,
        UrlPath(name): UrlPath<String>,
    ) -> (StatusCode, Vec<u8>) {
        match std::fs::read(st.repo_dir().join(&name)) {
            Ok(b) => (StatusCode::OK, b),
            Err(_) => (StatusCode::NOT_FOUND, Vec::new()),
        }
    }
    let app = Router::new()
        .route("/releases/{name}", get(file))
        .with_state(stub);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/releases/")
}

/// Generate a stub key pair (the NAS signing kit in the test world); the
/// password is piped as if typed at the interactive prompt.
fn make_key(dir: &Path, password: &str) -> String {
    let mut child = std::process::Command::new("minisign")
        .args(["-G", "-p"])
        .arg(dir.join("minisign.pub"))
        .args(["-s", "minisign.key"])
        .current_dir(dir)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{password}\n{password}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "keygen failed: {out:?}");
    std::fs::read_to_string(dir.join("minisign.pub"))
        .unwrap()
        .lines()
        .nth(1)
        .unwrap()
        .to_owned()
}

/// Run the real Publish command with the NAS kit seams pointed at stubs;
/// `Some(p)` pipes the password to the getpass prompt as the user types it,
/// `None` runs with no terminal input (the missing-password case).
fn run_publish(
    api_base: &str,
    staged: &Path,
    key_dir: &Path,
    password: Option<&str>,
) -> std::process::Output {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/nas/publish.sh");
    assert!(
        script.exists(),
        "the Publish command is at {}",
        script.display()
    );
    let mut cmd = std::process::Command::new("bash");
    cmd.arg(&script)
        .arg(staged)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env("DALINAR_API_BASE", api_base)
        .env("DALINAR_REPO", "testowner/dalinar-releases")
        .env("DALINAR_GH_TOKEN", "stub-token-never-a-real-one")
        .env("DALINAR_KEY_FILE", key_dir.join("minisign.key"))
        .env("DALINAR_MINISIGN", "/usr/bin/minisign");
    if let Some(p) = password {
        let mut child = cmd.stdin(std::process::Stdio::piped()).spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{p}\n").as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    } else {
        cmd.stdin(std::process::Stdio::null()).output().unwrap()
    }
}

fn staged_package(dir: &Path, version: &str) -> PathBuf {
    let staged = dir.join("staging");
    std::fs::create_dir_all(&staged).unwrap();
    let pkg = staged.join(package_name(version));
    std::fs::write(&pkg, package_bytes(version)).unwrap();
    pkg
}

// ---------------------------------------------------------- box 2: the act

#[tokio::test(flavor = "multi_thread")]
async fn publish_updates_an_existing_latest_passing_its_sha() {
    // The second Publish: `latest` already exists (names an older package),
    // so its PUT must carry the file's current sha — the live r698 Publish
    // died exactly here (line 67 expanded the shell $s, not jq's).
    let dir = tempfile::tempdir().unwrap();
    let key_dir = dir.path().join("keys");
    std::fs::create_dir_all(&key_dir).unwrap();
    make_key(&key_dir, "testpw");

    let old = "0.1.0-1";
    let new = "0.2.0-1";
    let old_name = package_name(old);
    let new_name = package_name(new);

    let stub = StubState::new(dir.path().join("repo"));
    stub.seed(&old_name, package_bytes(old));
    stub.seed(&format!("{old_name}.minisig"), b"old sig".to_vec());
    stub.seed("latest", format!("{old_name}\n").into_bytes());
    let base = serve_api(stub.clone()).await;

    let staged_pkg = staged_package(dir.path(), new);
    let out = run_publish(&base, &staged_pkg, &key_dir, Some("testpw"));
    assert!(
        out.status.success(),
        "second Publish failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Package, signature, then latest flipped last — latest UPDATED, not created.
    assert_eq!(
        stub.puts(),
        [new_name.as_str(), &format!("{new_name}.minisig"), "latest"]
    );
    assert_eq!(
        std::fs::read(stub.repo_dir().join("latest")).unwrap(),
        format!("{new_name}\n").into_bytes(),
    );
    // The published version printed at the end names the new package.
    assert!(
        String::from_utf8_lossy(&out.stdout).contains(new),
        "Publish must print the published version, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn publish_signs_and_uploads_package_then_signature_then_latest_in_that_order() {
    let dir = tempfile::tempdir().unwrap();
    let key_dir = dir.path().join("keys");
    std::fs::create_dir_all(&key_dir).unwrap();
    let pubkey = make_key(&key_dir, "testpw");
    let version = "0.2.0-1";
    let name = package_name(version);
    let staged_pkg = staged_package(dir.path(), version);

    let stub = StubState::new(dir.path().join("repo"));
    let base = serve_api(stub.clone()).await;
    let out = run_publish(&base, &staged_pkg, &key_dir, Some("testpw"));
    assert!(
        out.status.success(),
        "Publish failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // The order is enforced by code: package, then signature, then latest.
    assert_eq!(
        stub.puts(),
        [name.as_str(), &format!("{name}.minisig"), "latest"]
    );

    // The resulting repo serves all three with the expected content.
    let repo = stub.repo_dir();
    assert_eq!(
        std::fs::read(repo.join(&name)).unwrap(),
        package_bytes(version)
    );
    assert_eq!(
        std::fs::read(repo.join("latest")).unwrap(),
        format!("{name}\n").into_bytes()
    );
    // The signature Publish makes verifies with the shipped public key.
    let v = std::process::Command::new("minisign")
        .args(["-V", "-m"])
        .arg(repo.join(&name))
        .args(["-x"])
        .arg(repo.join(format!("{name}.minisig")))
        .args(["-P", &pubkey])
        .output()
        .unwrap();
    assert!(
        v.status.success(),
        "minisign -V failed: {}",
        String::from_utf8_lossy(&v.stderr)
    );

    // Publish prints the published version.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!("published {name}")) && stdout.contains(version),
        "stdout: {stdout}"
    );
}

// ------------------------------------------------------------ box 3: refusals

/// Runs Publish on `staged` and asserts the refusal: exit 2, the message,
/// and that nothing was uploaded and nothing was signed.
async fn refused(stub: &StubState, base: &str, staged: &Path, key_dir: &Path, message: &str) {
    let out = run_publish(base, staged, key_dir, Some("testpw"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains(message), "stderr: {stderr}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("Signing"), "the key was touched: {stdout}");
    assert_eq!(stub.puts(), Vec::<String>::new(), "something was uploaded");
}

#[tokio::test(flavor = "multi_thread")]
async fn publish_refuses_a_name_that_is_not_a_dalinar_package_file_name() {
    let dir = tempfile::tempdir().unwrap();
    let key_dir = dir.path().join("keys");
    std::fs::create_dir_all(&key_dir).unwrap();
    make_key(&key_dir, "testpw");
    let stub = StubState::new(dir.path().join("repo"));
    let base = serve_api(stub.clone()).await;

    std::fs::write(dir.path().join("notes.txt"), b"not a package").unwrap();
    refused(
        &stub,
        &base,
        &dir.path().join("notes.txt"),
        &key_dir,
        "not a dalinar package file name",
    )
    .await;

    // A near-miss name (no pkgrel number) is refused too.
    std::fs::write(dir.path().join("dalinar-1.0-x86_64.pkg.tar.zst"), b"pkg").unwrap();
    refused(
        &stub,
        &base,
        &dir.path().join("dalinar-1.0-x86_64.pkg.tar.zst"),
        &key_dir,
        "not a dalinar package file name",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn publish_refuses_a_name_already_published_in_the_repo() {
    let dir = tempfile::tempdir().unwrap();
    let key_dir = dir.path().join("keys");
    std::fs::create_dir_all(&key_dir).unwrap();
    make_key(&key_dir, "testpw");
    let version = "0.2.0-1";
    let name = package_name(version);
    let staged_pkg = staged_package(dir.path(), version);

    let stub = StubState::new(dir.path().join("repo"));
    stub.seed(&name, package_bytes(version));
    let base = serve_api(stub.clone()).await;
    refused(
        &stub,
        &base,
        &staged_pkg,
        &key_dir,
        "already published in the Release Repo",
    )
    .await;

    // The published package is untouched.
    assert_eq!(
        std::fs::read(stub.repo_dir().join(&name)).unwrap(),
        package_bytes(version)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn publish_refuses_a_staged_file_that_is_already_signed() {
    let dir = tempfile::tempdir().unwrap();
    let key_dir = dir.path().join("keys");
    std::fs::create_dir_all(&key_dir).unwrap();
    make_key(&key_dir, "testpw");
    let version = "0.2.0-1";
    let staged_pkg = staged_package(dir.path(), version);
    std::fs::write(
        Path::new(&format!("{}.minisig", staged_pkg.display())),
        b"a signature from an earlier Publish",
    )
    .unwrap();

    let stub = StubState::new(dir.path().join("repo"));
    let base = serve_api(stub.clone()).await;
    refused(&stub, &base, &staged_pkg, &key_dir, "already signed").await;

    // The pre-existing signature file is untouched, not overwritten.
    let sig_path = format!("{}.minisig", staged_pkg.display());
    assert_eq!(
        std::fs::read(&sig_path).unwrap(),
        b"a signature from an earlier Publish"
    );
}

// ------------------------------------------------------ box 3: key password

#[tokio::test(flavor = "multi_thread")]
async fn publish_aborts_and_uploads_nothing_when_the_key_password_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let key_dir = dir.path().join("keys");
    std::fs::create_dir_all(&key_dir).unwrap();
    make_key(&key_dir, "testpw");
    let version = "0.2.0-1";
    let name = package_name(version);
    let staged_pkg = staged_package(dir.path(), version);

    let stub = StubState::new(dir.path().join("repo"));
    let base = serve_api(stub.clone()).await;
    // No terminal input: the getpass prompt gets nothing.
    let out = run_publish(&base, &staged_pkg, &key_dir, None);
    let stderr = String::from_utf8_lossy(&out.stderr);
    refute_success(&out.status, &stderr);
    assert!(stderr.contains("nothing uploaded"), "stderr: {stderr}");
    assert_eq!(stub.puts(), Vec::<String>::new(), "something was uploaded");
    let sig_path = format!("{}.minisig", staged_pkg.display());
    let sig = Path::new(&sig_path);
    assert!(!sig.exists(), "a signature was made");
    assert!(
        !stub.repo_dir().join("latest").exists(),
        "latest was flipped"
    );
    assert!(
        !stub.repo_dir().join(&name).exists(),
        "the package landed in the repo"
    );
}

fn refute_success(status: &std::process::ExitStatus, stderr: &str) {
    assert!(!status.success(), "Publish succeeded: {stderr}");
}

// ------------------------------------------------------------- box 1: invisibility

async fn fetch_out(base: &str, pubkey: &Path, source: &Path) -> std::process::Output {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packaging/arch/fetch-from-release-repo.sh");
    std::process::Command::new("bash")
        .arg(script)
        .arg(base)
        .args(["--pubkey"])
        .arg(pubkey)
        .args(["--source"])
        .arg(source)
        .output()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_staged_unsigned_package_is_invisible_to_a_host_check() {
    let dir = tempfile::tempdir().unwrap();
    let key_dir = dir.path().join("keys");
    std::fs::create_dir_all(&key_dir).unwrap();
    make_key(&key_dir, "testpw");
    let version = "0.2.0-1";
    let staged_pkg = staged_package(dir.path(), version);

    // Staging a package publishes nothing: the stub repo stays empty.
    let stub = StubState::new(dir.path().join("repo"));
    let base = serve_location(stub.clone()).await;
    let out = fetch_out(&base, &key_dir.join("minisign.pub"), &staged_pkg).await;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(3), "host check output: {text}");
    assert!(
        text.contains("nothing published"),
        "host check output: {text}"
    );
    assert_eq!(stub.puts(), Vec::<String>::new());
    let files: Vec<String> = std::fs::read_dir(stub.repo_dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        files,
        Vec::<String>::new(),
        "staging left files in the repo"
    );
}

// --------------------------------------------- box 4: install as newest release

async fn wait_state_is(svc: &TestHarness, state: &str) -> serde_json::Value {
    let mut events = svc.events().await;
    loop {
        let v = events.next_of("self_update").await;
        if v["state"] == state {
            return v;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_published_package_installs_as_the_newest_release_on_a_host_at_the_stub_location() {
    let dir = tempfile::tempdir().unwrap();
    let key_dir = dir.path().join("keys");
    std::fs::create_dir_all(&key_dir).unwrap();
    let pubkey = make_key(&key_dir, "testpw");
    let version = "0.2.0-1";
    let name = package_name(version);
    let staged_pkg = staged_package(dir.path(), version);

    let stub = StubState::new(dir.path().join("repo"));
    let api = serve_api(stub.clone()).await;
    let out = run_publish(&api, &staged_pkg, &key_dir, Some("testpw"));
    assert!(
        out.status.success(),
        "Publish failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // The Host checks the stub Release Location with the shipped public key:
    // all three files fetch, the signature verifies, byte-identity holds.
    let base = serve_location(stub.clone()).await;
    let out = fetch_out(&base, &key_dir.join("minisign.pub"), &staged_pkg).await;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.status.code(), Some(0), "host check output: {text}");
    assert!(text.contains("signature OK"), "host check output: {text}");
    assert!(
        text.contains("byte-identity OK"),
        "host check output: {text}"
    );

    // Self-Update on a test Host pointed at the same location installs it.
    let config = format!(
        "location = \"{}\"\npublic_key = \"{pubkey}\"\n",
        stub.repo_dir().display()
    );
    let installer = FakePackageInstaller::new();
    let svc = TestHarness::builder()
        .config(|c| {
            c.self_update =
                SelfUpdateSetting::Configured(Box::new(UpdateConfig::parse(&config).unwrap()))
        })
        .package_installer(installer.clone())
        .start()
        .await;
    let v = wait_state_is(&svc, "update_available").await;
    assert_eq!(v["available"]["file"], name.as_str(), "{v}");
    assert_eq!(v["available"]["version"], "0.2.0-1");

    svc.post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    wait_state_is(&svc, "installed").await;
    assert_eq!(installer.calls()[0].bytes, package_bytes(version));
}

// -------------------------------------------- box 03: delete previous release

#[tokio::test(flavor = "multi_thread")]
async fn publish_deletes_the_previous_release_after_latest_flips_to_the_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let key_dir = dir.path().join("keys");
    std::fs::create_dir_all(&key_dir).unwrap();
    make_key(&key_dir, "testpw");

    let old = "0.1.0-1";
    let new = "0.2.0-1";
    let old_name = package_name(old);
    let new_name = package_name(new);

    let stub = StubState::new(dir.path().join("repo"));
    stub.seed(&old_name, package_bytes(old));
    stub.seed(&format!("{old_name}.minisig"), b"old sig".to_vec());
    stub.seed("latest", format!("{old_name}\n").into_bytes());
    let base = serve_api(stub.clone()).await;

    let staged_pkg = staged_package(dir.path(), new);
    let out = run_publish(&base, &staged_pkg, &key_dir, Some("testpw"));
    assert!(
        out.status.success(),
        "Publish failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Upload order unchanged: package, signature, latest.
    assert_eq!(
        stub.puts(),
        [new_name.as_str(), &format!("{new_name}.minisig"), "latest"]
    );
    // Deletes happen after latest flipped, in the same package→signature order.
    assert_eq!(
        stub.deletes(),
        [old_name.as_str(), &format!("{old_name}.minisig")]
    );

    // latest names the new package; the old files are gone.
    let repo = stub.repo_dir();
    assert_eq!(
        std::fs::read(repo.join("latest")).unwrap(),
        format!("{new_name}\n").into_bytes()
    );
    assert!(!repo.join(&old_name).exists(), "old package lingered");
    assert!(
        !repo.join(format!("{old_name}.minisig")).exists(),
        "old signature lingered"
    );
    assert!(repo.join(&new_name).exists(), "new package missing");
}

#[tokio::test(flavor = "multi_thread")]
async fn publish_reports_a_failed_delete_without_rolling_back_the_publish() {
    let dir = tempfile::tempdir().unwrap();
    let key_dir = dir.path().join("keys");
    std::fs::create_dir_all(&key_dir).unwrap();
    make_key(&key_dir, "testpw");

    let old = "0.1.0-1";
    let new = "0.2.0-1";
    let old_name = package_name(old);
    let new_name = package_name(new);

    let stub = StubState::new(dir.path().join("repo"));
    stub.seed(&old_name, package_bytes(old));
    stub.seed(&format!("{old_name}.minisig"), b"old sig".to_vec());
    stub.seed("latest", format!("{old_name}\n").into_bytes());
    stub.fail_deletes();
    let base = serve_api(stub.clone()).await;

    let staged_pkg = staged_package(dir.path(), new);
    let out = run_publish(&base, &staged_pkg, &key_dir, Some("testpw"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "Publish must succeed despite delete failure: {stderr}"
    );

    // The new release is fully live.
    let repo = stub.repo_dir();
    assert_eq!(
        std::fs::read(repo.join("latest")).unwrap(),
        format!("{new_name}\n").into_bytes()
    );
    assert!(repo.join(&new_name).exists(), "new package missing");

    // The delete failure is reported, not hidden.
    let stdout = String::from_utf8_lossy(&out.stdout);
    let text = format!("{stdout}{stderr}");
    assert!(
        text.contains("delete") || text.contains("cleanup") || text.contains("failed"),
        "delete failure must be reported: {text}"
    );

    // The old files linger for the next publish to retry.
    assert!(repo.join(&old_name).exists(), "old package was deleted");
    assert!(
        repo.join(format!("{old_name}.minisig")).exists(),
        "old signature was deleted"
    );
}
