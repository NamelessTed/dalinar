//! SPEC-C-14 (23): the install helper confines the package path to the
//! invoking user's `~/.local/share/dalinar/self-update/downloads`, while the
//! service honours `XDG_DATA_HOME` / `DALINAR_DATA_DIR`. When the two
//! disagree, Self-Update says so up front — before any system authentication
//! prompt — instead of failing with `path_not_allowed` after the user
//! answered one.

use dalinar_testkit::{FakePackageInstaller, FakeReleases, TestHarness};
use serde_json::{Value, json};

#[tokio::test]
async fn a_data_dir_the_helper_cannot_reach_is_reported_up_front() {
    let installer = FakePackageInstaller::new();
    // A helper confined to the default dir, while this service downloads
    // into its own temp data dir.
    installer.accepts_only("/nonexistent/.local/share/dalinar/self-update/downloads".into());
    let svc = TestHarness::builder()
        .releases(FakeReleases::new())
        .package_installer(installer.clone())
        .start()
        .await;

    let view: Value = svc.get_json("/api/self-update").await;
    assert_eq!(view["state"], "misconfigured", "{view}");
    assert_eq!(view["error"]["code"], "self_update_unavailable", "{view}");
    let message = view["error"]["message"].as_str().unwrap();
    assert!(message.contains("default data dir"), "{message}");

    // Nothing was downloaded or installed: no prompt was ever raised.
    assert!(installer.calls().is_empty());

    // And checking is refused, with the reason.
    let resp = svc.post("/api/self-update/check", &json!(null)).await;
    assert_eq!(resp.status().as_u16(), 409, "check must not start");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(
        body["error"]["code"], "self_update_not_configured",
        "{body}"
    );
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("default data dir"),
        "{body}"
    );
}

#[tokio::test]
async fn an_installer_at_the_services_own_download_dir_stays_idle() {
    let data = tempfile::tempdir().unwrap();
    let installer = FakePackageInstaller::new();
    installer.accepts_only(data.path().join("self-update/downloads").to_path_buf());
    let svc = TestHarness::builder()
        .releases(FakeReleases::new())
        .package_installer(installer.clone())
        .data_dir(data.path())
        .start()
        .await;
    let view: Value = svc.get_json("/api/self-update").await;
    // The startup check ran normally: the dirs agree, so nothing is
    // reported unavailable (the empty release dir is the only complaint).
    assert!(view["state"] != "misconfigured", "{view}");
    assert_eq!(view["error"]["code"], "release_not_found", "{view}");
}

#[tokio::test]
async fn a_data_dir_reached_through_a_symlink_is_the_same_dir() {
    // The helper compares canonical paths, so a data dir that is a symlink
    // to the helper's dir (say `~/.local/share` on another disk) works and
    // must not be reported unavailable.
    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("real");
    std::fs::create_dir_all(&real).unwrap();
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let installer = FakePackageInstaller::new();
    installer.accepts_only(real.join("self-update/downloads"));
    let svc = TestHarness::builder()
        .releases(FakeReleases::new())
        .package_installer(installer.clone())
        .data_dir(&link)
        .start()
        .await;
    let view: Value = svc.get_json("/api/self-update").await;
    assert!(view["state"] != "misconfigured", "{view}");
    assert_eq!(view["error"]["code"], "release_not_found", "{view}");
}
