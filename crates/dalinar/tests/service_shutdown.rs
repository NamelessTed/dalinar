//! Shutting the service down (what systemd's stop, a package removal or a
//! reboot does: SIGTERM to the `dalinar` process) stops every Instance it
//! owns first, with the usual SIGTERM grace, so no Engine container outlives
//! the service. The next start brings the autostart Profiles back.

use std::time::Duration;

use dalinar_testkit::fakes::devices::{fake_host, r9700};
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, start_instance, tiny_source,
    wait_state,
};
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness, TestHarnessBuilder};
use serde_json::{Value, json};

fn builder(rt: &FakeContainerRuntime, dir: &std::path::Path) -> TestHarnessBuilder {
    TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
        .data_dir(dir)
}

async fn profile(
    svc: &TestHarness,
    model: &str,
    name: &str,
    device: u8,
    autostart: bool,
) -> String {
    let p = create_profile(
        svc,
        json!({
            "name": name,
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": [format!("0000:0{}:00.0", device + 3)],
            "context_length": 8192,
            "autostart": autostart,
        }),
    )
    .await;
    p["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn shutting_down_stops_every_running_instance_gracefully() {
    let dir = tempfile::tempdir().unwrap();
    let rt = FakeContainerRuntime::new();
    let svc = builder(&rt, dir.path()).start().await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let manual = profile(&svc, &model, "manual", 0, false).await;
    let auto = profile(&svc, &model, "auto", 1, true).await;

    let mut events = svc.events().await;
    for p in [&manual, &auto] {
        let i = start_instance(&svc, p).await;
        wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;
    }
    drop(events);
    assert_eq!(rt.running_containers().len(), 2);

    tokio::time::timeout(Duration::from_secs(10), svc.shut_down())
        .await
        .expect("shutdown finished");

    assert!(
        rt.running_containers().is_empty(),
        "{:#?}",
        rt.running_containers()
    );
    // Stopped, not killed: each got the normal SIGTERM grace.
    assert_eq!(rt.stop_graces().len(), 2, "{:?}", rt.stop_graces());
    assert!(rt.stop_graces().iter().all(|g| !g.is_zero()));
    // Removed, not left behind for the next start to clean up.
    assert!(
        rt.containers().iter().all(|c| c.removed),
        "{:#?}",
        rt.containers()
    );
}

#[tokio::test]
async fn shutting_down_with_nothing_running_returns_at_once() {
    let svc = TestHarness::start().await;
    tokio::time::timeout(Duration::from_secs(2), svc.shut_down())
        .await
        .expect("shutdown finished");
}

#[tokio::test]
async fn shutting_down_does_not_restart_an_autostart_instance() {
    let dir = tempfile::tempdir().unwrap();
    let rt = FakeContainerRuntime::new();
    let svc = builder(&rt, dir.path()).start().await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let auto = profile(&svc, &model, "auto", 0, true).await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, &auto).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;
    drop(events);

    svc.shut_down().await;
    tokio::time::sleep(Duration::from_millis(100)).await; // > every restart delay
    assert!(rt.running_containers().is_empty());
}

#[tokio::test]
async fn the_next_start_serves_the_autostart_profiles_again() {
    let dir = tempfile::tempdir().unwrap();
    let rt = FakeContainerRuntime::new();
    let svc = builder(&rt, dir.path()).start().await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let auto = profile(&svc, &model, "auto", 0, true).await;
    profile(&svc, &model, "manual", 1, false).await;
    let mut events = svc.events().await;
    let i = start_instance(&svc, &auto).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;
    drop(events);
    svc.shut_down().await;

    // As after a reboot: the service starts again on the same state.
    let again = builder(&rt, dir.path()).start().await;
    let mut events = again.events().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let models: Value = again.get_json("/v1/models").await;
        let names: Vec<&str> = models["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["id"].as_str())
            .collect();
        if names == ["auto"] {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{models}");
        let _ = tokio::time::timeout(Duration::from_millis(200), events.next_of("instances")).await;
    }
}

#[tokio::test]
async fn shutting_down_closes_the_network_listener_and_its_connections() {
    const PASSWORD: &str = "correct horse battery";
    let svc = TestHarness::start().await;
    let ok = svc
        .put("/api/access/password", &json!({ "password": PASSWORD }))
        .await;
    assert!(ok.status().is_success(), "{}", ok.status());
    let ok = svc
        .put("/api/access/network", &json!({ "enabled": true }))
        .await;
    assert!(ok.status().is_success(), "{}", ok.status());
    let port = svc.addr().port();
    let remote = svc.remote();
    let session = remote.login(PASSWORD).await;
    // An open streaming channel from the network, over TLS.
    let mut stream = session.get("/api/events").await;
    assert_eq!(stream.status(), 200);
    assert!(stream.chunk().await.unwrap().is_some());

    tokio::time::timeout(Duration::from_secs(5), svc.shut_down())
        .await
        .expect("shutdown finished");

    // The open stream is cut...
    let cut = tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(Some(_)) = stream.chunk().await {}
    })
    .await;
    assert!(cut.is_ok(), "the remote event stream stayed open");
    // ...and the port is no longer listened on, for the network or the Host.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_ok()
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "still listening on {port}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(remote.get("/api/session").await.is_err());
}
