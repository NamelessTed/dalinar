//! Self-Update's real adapters (23): the directory and HTTPS Release
//! Sources, and the `systemd-run` + `pkexec` Package Installer, against
//! temp dirs, a local HTTP server and fake `systemd-run` / `pkexec`
//! programs. The last test (opt-in) uses the real systemd user manager to
//! show that an install survives the service's own unit being stopped.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::routing::get;
use dalinar::config::SelfUpdateSetting;
use dalinar::self_update::install::{InstallFailure, PackageInstaller, SystemdPkexec};
use dalinar::self_update::source::{HttpsReleases, ReleaseErrorKind, ReleaseSource};
use dalinar_release::{PackageFile, UpdateConfig};
use dalinar_testkit::fakes::releases::{package_bytes, package_name, release_signer};
use dalinar_testkit::{FakePackageInstaller, TestHarness};
use futures_util::StreamExt;
use serde_json::{Value, json};

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/bash\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A release directory holding a signed `version`.
fn release_dir(dir: &Path, version: &str) -> String {
    let name = package_name(version);
    let bytes = package_bytes(version);
    std::fs::write(dir.join(&name), &bytes).unwrap();
    std::fs::write(
        dir.join(format!("{name}.minisig")),
        release_signer().sign(&name, &bytes),
    )
    .unwrap();
    std::fs::write(dir.join("latest"), format!("{name}\n")).unwrap();
    name
}

async fn wait_state_is(svc: &TestHarness, state: &str) -> Value {
    let mut events = svc.events().await;
    loop {
        let v = events.next_of("self_update").await;
        if v["state"] == state {
            return v;
        }
    }
}

// ------------------------------------------------------- directory source

#[tokio::test]
async fn a_local_release_directory_is_checked_downloaded_and_installed() {
    let releases = tempfile::tempdir().unwrap();
    let name = release_dir(releases.path(), "0.2.0-1");
    let config = format!(
        "location = \"{}\"\npublic_key = \"{}\"\n",
        releases.path().display(),
        release_signer().public_key()
    );
    let installer = FakePackageInstaller::new();
    // No fake Release Source: the real one for the configured directory.
    let svc = TestHarness::builder()
        .config(|c| {
            c.self_update =
                SelfUpdateSetting::Configured(Box::new(UpdateConfig::parse(&config).unwrap()))
        })
        .package_installer(installer.clone())
        .start()
        .await;
    let v = wait_state_is(&svc, "update_available").await;
    assert_eq!(v["available"]["file"], name.as_str());
    assert_eq!(v["location"], releases.path().display().to_string());

    svc.post("/api/self-update/install", &json!({ "version": "0.2.0-1" }))
        .await;
    wait_state_is(&svc, "installed").await;
    assert_eq!(installer.calls()[0].bytes, package_bytes("0.2.0-1"));
}

#[tokio::test]
async fn a_release_directory_without_latest_is_reported() {
    let releases = tempfile::tempdir().unwrap();
    let config = format!(
        "location = \"{}\"\npublic_key = \"{}\"\n",
        releases.path().display(),
        release_signer().public_key()
    );
    let svc = TestHarness::builder()
        .config(|c| {
            c.self_update =
                SelfUpdateSetting::Configured(Box::new(UpdateConfig::parse(&config).unwrap()))
        })
        .start()
        .await;
    let v = wait_state_is(&svc, "check_failed").await;
    assert_eq!(v["error"]["code"], "release_not_found", "{v}");
}

#[test]
fn the_location_must_be_https_or_an_absolute_directory() {
    let key = release_signer().public_key();
    for bad in [
        "http://example.com/r/",
        "ftp://x/",
        "releases",
        "https:///x",
    ] {
        let text = format!("location = \"{bad}\"\npublic_key = \"{key}\"\n");
        assert!(UpdateConfig::parse(&text).is_err(), "{bad} accepted");
    }
    let text = format!("location = \"https://r.lan/dalinar\"\npublic_key = \"{key}\"\n");
    let c = UpdateConfig::parse(&text).unwrap();
    assert_eq!(c.location.to_string(), "https://r.lan/dalinar/");
    assert!(UpdateConfig::parse("location = \"/srv\"\npublic_key = \"RWQnope\"\n").is_err());
}

/// The example the package ships (`install.sh` copies it to
/// `/etc/dalinar/self-update.toml` on a fresh install).
fn shipped_example() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/arch/self-update.toml.example"),
    )
    .unwrap()
}

/// Ticket 02, ADR-0012: the packaged example is the canonical config — the
/// Release Location URL of the GitHub Release Repo (trailing `/`) and the
/// release public key, not placeholders.
#[test]
fn the_example_shipped_in_the_package_is_the_canonical_config() {
    let text = shipped_example();
    assert!(
        !text.contains("/srv/dalinar-releases") && !text.contains("RW..."),
        "the example still has placeholders"
    );
    let c = UpdateConfig::parse(&text).unwrap();
    assert_eq!(
        c.location.to_string(),
        "https://raw.githubusercontent.com/NamelessTed/dalinar-releases/main/releases/"
    );
    assert_eq!(c.public_key.key_id_hex(), "252FA2114689C4A0");
}

/// Ticket 02, box 3's mechanism: `GET /api/self-update` reports the
/// configured location (not `not_configured`), and a Check against a local
/// stub Release Location finds the signed release and shows the notice.
/// (The box itself needs a fresh install with the root-owned `/etc`
/// config, which only the user can run.)
#[tokio::test]
async fn api_self_update_reports_the_configured_location_and_the_notice() {
    let releases = tempfile::tempdir().unwrap();
    let name = release_dir(releases.path(), "0.2.0-1");
    let config = format!(
        "location = \"{}\"\npublic_key = \"{}\"\n",
        releases.path().display(),
        release_signer().public_key()
    );
    let svc = TestHarness::builder()
        .config(|c| {
            c.self_update =
                SelfUpdateSetting::Configured(Box::new(UpdateConfig::parse(&config).unwrap()))
        })
        .start()
        .await;
    let v = wait_state_is(&svc, "update_available").await;
    assert_eq!(v["available"]["file"], name.as_str(), "{v}");
    let v: Value = svc.get_json("/api/self-update").await;
    assert_eq!(v["state"], "update_available", "{v}");
    assert_eq!(v["location"], releases.path().display().to_string());
    assert_eq!(v["available"]["file"], name.as_str());
}

/// Ticket 02, box 2's mechanism: `install.sh` copies the canonical example
/// to the config path on a fresh install, mode 644, and never touches an
/// existing config on a re-install. `sudo`, `pacman`, `loginctl` and
/// `systemctl` are stubs in a temp PATH, and `DALINAR_ETC_DIR` stands in
/// for the root-owned `/etc/dalinar`, so the real script's copy rule and
/// modes run here; root ownership needs a real install (the user's box).
#[test]
fn install_sh_copies_the_config_on_a_fresh_install_and_never_touches_it_after() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let etc = d.join("etc-dalinar");
    script(&d.join("sudo"), "\"$@\"");
    script(&d.join("pacman"), "exit 0");
    script(&d.join("loginctl"), "echo Linger=yes");
    script(&d.join("systemctl"), "exit 0");
    let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/arch");
    std::fs::copy(shipped.join("install.sh"), d.join("install.sh")).unwrap();
    std::fs::copy(
        shipped.join("self-update.toml.example"),
        d.join("self-update.toml.example"),
    )
    .unwrap();
    // Ticket 53: local mode now re-verifies the picked package against the
    // release key before installing, so the fixture needs a real signature
    // and `DALINAR_RELEASE_KEY` pointed at the signer that made it (same
    // seam bootstrap mode's tests use; see install_script.rs).
    let signer = release_signer();
    let pkg_name = "dalinar-0.9-1-x86_64.pkg.tar.zst";
    let pkg_bytes = b"pkg".to_vec();
    std::fs::write(d.join(pkg_name), &pkg_bytes).unwrap();
    std::fs::write(
        d.join(format!("{pkg_name}.minisig")),
        signer.sign(pkg_name, &pkg_bytes),
    )
    .unwrap();

    let run = || {
        let out = std::process::Command::new("bash")
            .arg(d.join("install.sh"))
            .current_dir(d)
            .env(
                "PATH",
                format!("{}:{}", d.display(), std::env::var("PATH").unwrap()),
            )
            .env("DALINAR_ETC_DIR", &etc)
            .env("DALINAR_EXAMPLE_DIR", d)
            .env("DALINAR_RELEASE_KEY", signer.public_key())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "install.sh failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    run(); // fresh install: the config is created, mode 644, from the example
    let cfg = etc.join("self-update.toml");
    assert_eq!(
        std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777,
        0o644,
        "the copied config must be mode 644 (ADR-0010)"
    );
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), shipped_example());

    // Re-install: the config is the Host's own; copy-on-absent leaves it.
    let mine = "location = \"/srv/my-releases\"\npublic_key = \"RWSgxIlGEaIvJVn5Yf4I46lPC4DNhvv5qgcVmJkCVl5EdyJ/VhW7/9qO\"\n";
    std::fs::write(&cfg, mine).unwrap();
    run();
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), mine);
}

#[test]
fn a_broken_config_file_shows_as_misconfigured() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("self-update.toml");
    assert!(matches!(
        SelfUpdateSetting::read(&path),
        SelfUpdateSetting::NotConfigured
    ));
    std::fs::write(&path, "location = 3\n").unwrap();
    assert!(matches!(
        SelfUpdateSetting::read(&path),
        SelfUpdateSetting::Invalid(_)
    ));
}

// ------------------------------------------------------------ https source

async fn serve(dir: PathBuf) -> String {
    async fn file(
        State(dir): State<PathBuf>,
        UrlPath(name): UrlPath<String>,
    ) -> (StatusCode, Vec<u8>) {
        match std::fs::read(dir.join(&name)) {
            Ok(b) => (StatusCode::OK, b),
            Err(_) => (StatusCode::NOT_FOUND, Vec::new()),
        }
    }
    let app = Router::new()
        .route("/rel/{name}", get(file))
        .with_state(dir);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/rel/")
}

#[tokio::test]
async fn the_https_source_reads_latest_signatures_and_packages() {
    let dir = tempfile::tempdir().unwrap();
    let name = release_dir(dir.path(), "0.3.0-2");
    let base = serve(dir.path().to_owned()).await;
    // Plain HTTP only because this is a local test server.
    let source = HttpsReleases::with_client(base, reqwest::Client::new());

    assert_eq!(source.latest().await.unwrap().trim(), name);
    let package = PackageFile::parse(&name).unwrap();
    assert!(
        source
            .signature(&package)
            .await
            .unwrap()
            .contains(&format!("file:{name}"))
    );
    let download = source.package(&package).await.unwrap();
    assert_eq!(download.size, Some(package_bytes("0.3.0-2").len() as u64));
    let mut bytes = Vec::new();
    let mut stream = download.bytes;
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(bytes, package_bytes("0.3.0-2"));

    let missing = PackageFile::parse(&package_name("9.0-1")).unwrap();
    let err = source.signature(&missing).await.unwrap_err();
    assert_eq!(err.kind, ReleaseErrorKind::NotFound);
}

#[tokio::test]
async fn the_real_https_source_refuses_plain_http() {
    let dir = tempfile::tempdir().unwrap();
    release_dir(dir.path(), "0.3.0-2");
    let base = serve(dir.path().to_owned()).await;
    let err = HttpsReleases::new(base).latest().await.unwrap_err();
    assert_eq!(err.kind, ReleaseErrorKind::Unavailable, "{err}");
}

// ------------------------------------------------- systemd-run + pkexec

/// A fake `systemd-run` that records its argv, then runs what follows `--`
/// with output appended to the `StandardOutput=append:` file, like the
/// real one (minus the transient unit).
fn fake_systemd_run(dir: &Path) -> PathBuf {
    let path = dir.join("systemd-run");
    script(
        &path,
        &format!(
            "printf '%s\\n' \"$@\" > '{}'\n\
             log=''\n\
             while [ $# -gt 0 ]; do\n\
               case \"$1\" in\n\
                 --property=StandardOutput=append:*) log=\"${{1#--property=StandardOutput=append:}}\";;\n\
                 --) shift; break;;\n\
               esac\n\
               shift\n\
             done\n\
             \"$@\" >> \"$log\" 2>&1\n",
            dir.join("argv").display()
        ),
    );
    path
}

async fn run_installer(
    installer: &SystemdPkexec,
    package: &Path,
    log: &Path,
) -> (Result<String, InstallFailure>, Vec<String>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let result = installer.install(package, log, tx).await;
    let mut lines = Vec::new();
    while let Ok(l) = rx.try_recv() {
        lines.push(l);
    }
    (result, lines)
}

#[tokio::test]
async fn the_installer_runs_pkexec_helper_in_a_transient_unit_with_one_path_argument() {
    let dir = tempfile::tempdir().unwrap();
    let helper = dir.path().join("helper");
    script(
        &helper,
        "echo \"dalinar-update: verifying $(basename \"$1\")\"\n\
         echo \"args: $#\"\n\
         echo '(1/1) upgrading dalinar'\n\
         echo 'dalinar-update: installed 0.2.0-1'\n",
    );
    let installer = SystemdPkexec {
        systemd_run: fake_systemd_run(dir.path()),
        pkexec: "/usr/bin/env".into(), // passes straight through
        helper: helper.clone(),
    };
    // A path with a space and a `;`: it must arrive as one argument.
    let downloads = dir.path().join("my downloads;x");
    std::fs::create_dir(&downloads).unwrap();
    let package = downloads.join(package_name("0.2.0-1"));
    std::fs::write(&package, b"pkg").unwrap();
    let log = dir.path().join("install.log");

    let (result, lines) = run_installer(&installer, &package, &log).await;
    assert_eq!(result, Ok("0.2.0-1".to_owned()));
    assert!(lines.contains(&"args: 1".to_owned()), "{lines:?}");
    assert!(
        lines.contains(&"(1/1) upgrading dalinar".to_owned()),
        "{lines:?}"
    );

    let argv = std::fs::read_to_string(dir.path().join("argv")).unwrap();
    let argv: Vec<&str> = argv.lines().collect();
    let unit = argv.iter().find_map(|a| a.strip_prefix("--unit=")).unwrap();
    assert!(unit.starts_with("dalinar-self-update-"), "{unit}");
    for flag in ["--user", "--wait", "--collect", "--quiet"] {
        assert!(argv.contains(&flag), "{flag} missing: {argv:?}");
    }
    let log_s = log.display().to_string();
    assert!(argv.contains(&format!("--property=StandardOutput=append:{log_s}").as_str()));
    assert!(argv.contains(&format!("--property=StandardError=append:{log_s}").as_str()));
    let tail = &argv[argv.iter().position(|a| *a == "--").unwrap() + 1..];
    let package_s = package.display().to_string();
    assert_eq!(
        tail,
        [
            "/usr/bin/env",
            helper.display().to_string().as_str(),
            package_s.as_str()
        ]
    );
}

#[tokio::test]
async fn the_installer_reports_refusals_and_pkexec_failures() {
    let dir = tempfile::tempdir().unwrap();
    let package = dir.path().join(package_name("0.2.0-1"));
    let log = dir.path().join("install.log");
    let case = |pkexec_body: &str| {
        let pkexec = dir.path().join(format!("pkexec-{}", pkexec_body.len()));
        script(&pkexec, pkexec_body);
        SystemdPkexec {
            systemd_run: fake_systemd_run(dir.path()),
            pkexec,
            helper: "/usr/lib/dalinar/dalinar-update-helper".into(),
        }
    };

    let refused = case("echo 'dalinar-update: refused not_newer: 0.2.0-1 is not newer'; exit 2\n");
    let (r, _) = run_installer(&refused, &package, &log).await;
    assert_eq!(
        r,
        Err(InstallFailure::new("not_newer", "0.2.0-1 is not newer"))
    );

    let dismissed =
        case("echo 'Error executing command as another user: Request dismissed'; exit 126\n");
    let (r, _) = run_installer(&dismissed, &package, &log).await;
    assert_eq!(r.unwrap_err().code, "authorization_dismissed");

    let no_agent = case(
        "echo 'Error executing command as another user: No authentication agent found.'; exit 127\n",
    );
    let (r, _) = run_installer(&no_agent, &package, &log).await;
    assert_eq!(r.unwrap_err().code, "authorization_failed");

    let missing = SystemdPkexec {
        systemd_run: dir.path().join("no-such-systemd-run"),
        ..SystemdPkexec::default()
    };
    let (r, _) = run_installer(&missing, &package, &log).await;
    assert_eq!(r.unwrap_err().code, "installer_unavailable");
}

// ------------------------------------- real systemd: survives the restart

const STANDIN_ENV: &str = "DALINAR_T23_STANDIN_DIR";

/// Not a test on its own: the "service" the next test runs inside a
/// transient unit with `KillMode=mixed`, like `dalinar.service`. It starts
/// a real install through `SystemdPkexec` (pkexec replaced by `env`, the
/// helper by a slow script) and then waits to be stopped.
#[tokio::test]
#[ignore = "helper process for install_survives_the_service_unit_stopping"]
async fn standin_service_runs_the_real_installer() {
    let Ok(dir) = std::env::var(STANDIN_ENV) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let installer = SystemdPkexec {
        pkexec: "/usr/bin/env".into(),
        helper: dir.join("helper"),
        ..SystemdPkexec::default()
    };
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let result = installer
        .install(&dir.join("pkg"), &dir.join("install.log"), tx)
        .await;
    std::fs::write(dir.join("standin.returned"), format!("{result:?}")).unwrap();
    tokio::time::sleep(Duration::from_secs(120)).await;
}

fn systemctl(args: &[&str]) -> std::process::Output {
    std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .unwrap()
}

async fn wait_for(path: &Path, within: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < within {
        if path.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
#[ignore = "needs the real systemd user manager (systemd-run --user)"]
async fn install_survives_the_service_unit_stopping() {
    // Under $HOME, not a private /tmp: the transient units must see it.
    let dir = tempfile::tempdir_in(std::env::var("HOME").unwrap()).unwrap();
    let d = dir.path();
    std::fs::write(d.join("pkg"), b"pkg").unwrap();
    // The "helper": notes its cgroup, takes 3 s (pacman), then finishes.
    script(
        &d.join("helper"),
        &format!(
            "echo 'dalinar-update: installing 9.9.9-1'\n\
             cat /proc/self/cgroup > '{d}/helper.cgroup'\n\
             sleep 3\n\
             echo 'dalinar-update: installed 9.9.9-1'\n\
             touch '{d}/helper.done'\n",
            d = d.display()
        ),
    );
    let standin = format!("dalinar-t23-standin-{}", std::process::id());
    let exe = std::env::current_exe().unwrap();
    let started = std::process::Command::new("systemd-run")
        .args(["--user", "--collect", "--quiet"])
        .arg(format!("--unit={standin}"))
        .args(["-p", "KillMode=mixed", "-p", "TimeoutStopSec=15"])
        .arg(format!("--setenv={STANDIN_ENV}={}", d.display()))
        .arg("--")
        .arg(&exe)
        .args([
            "--exact",
            "standin_service_runs_the_real_installer",
            "--ignored",
            "--nocapture",
        ])
        .status()
        .unwrap();
    assert!(started.success());

    // The install is under way (pacman would be mid-transaction)...
    assert!(
        wait_for(&d.join("helper.cgroup"), Duration::from_secs(20)).await,
        "helper never ran"
    );
    // ...when the upgrade's `try-restart` stops the service's unit.
    let stop = systemctl(&["stop", &standin]);
    assert!(stop.status.success(), "{stop:?}");
    let active = systemctl(&["is-active", &standin]);
    assert_ne!(String::from_utf8_lossy(&active.stdout).trim(), "active");
    assert!(
        !d.join("helper.done").exists(),
        "the stand-in stopped too late to prove anything"
    );

    // The install finishes anyway, in its own transient unit.
    assert!(
        wait_for(&d.join("helper.done"), Duration::from_secs(15)).await,
        "the install died with the service"
    );
    let cgroup = std::fs::read_to_string(d.join("helper.cgroup")).unwrap();
    assert!(cgroup.contains("dalinar-self-update-"), "{cgroup}");
    assert!(!cgroup.contains(&standin), "{cgroup}");
    let log = std::fs::read_to_string(d.join("install.log")).unwrap();
    assert!(log.contains("dalinar-update: installed 9.9.9-1"), "{log}");
    // The stand-in never saw the result: it was gone before the install ended.
    assert!(!d.join("standin.returned").exists());
    let _ = systemctl(&["reset-failed", &standin]);
}
