//! Live data over the streaming channel (`GET /api/events`, Server-Sent Events).

use dalinar::devices::Device;
use dalinar_testkit::fakes::devices::{GIB, fake_host, r9700};
use dalinar_testkit::{FakeDeviceProbe, TestHarness};

#[tokio::test]
async fn a_new_subscriber_immediately_receives_the_current_devices() {
    let probe = FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)]));
    let svc = TestHarness::builder().device_probe(probe).start().await;

    let mut events = svc.events().await;
    let host = events.next_of("host").await;

    assert_eq!(host["devices"].as_array().unwrap().len(), 2);
    assert_eq!(host["ram"]["total_bytes"], 64 * GIB);
}

#[tokio::test]
async fn device_changes_are_pushed_without_polling() {
    let probe = FakeDeviceProbe::new(fake_host(vec![r9700(0)]));
    let svc = TestHarness::builder()
        .device_probe(probe.clone())
        .start()
        .await;
    let mut events = svc.events().await;
    let first = events.next_of("host").await;
    assert_eq!(
        first["devices"][0]["vram_free_bytes"],
        32 * GIB - 300 * 1024 * 1024
    );

    probe.update(|h| h.devices[0].vram_used_bytes = 12 * GIB);
    let changed = events.next_of("host").await;
    assert_eq!(changed["devices"][0]["vram_free_bytes"], 20 * GIB);

    // A Device appearing is pushed too.
    probe.update(|h| {
        h.devices.push(Device {
            vram_used_bytes: 0,
            ..r9700(1)
        })
    });
    let grown = events.next_of("host").await;
    assert_eq!(grown["devices"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn the_events_endpoint_is_an_sse_stream() {
    let svc = TestHarness::start().await;
    let resp = svc.get("/api/events").await;
    assert_eq!(resp.status(), 200);
    let ct = resp.headers()["content-type"].to_str().unwrap().to_owned();
    assert!(ct.starts_with("text/event-stream"), "content-type was {ct}");
}

#[tokio::test]
async fn events_carry_a_monotonically_increasing_ordering_token() {
    let probe = FakeDeviceProbe::new(fake_host(vec![r9700(0)]));
    let svc = TestHarness::builder()
        .device_probe(probe.clone())
        .start()
        .await;
    let mut events = svc.events().await;
    let first = events.next().await;
    probe.update(|h| h.devices[0].vram_used_bytes = 12 * GIB);
    let second = events.next().await;

    assert!(
        second.generation > first.generation,
        "ordering token should strictly increase: {} -> {}",
        first.generation,
        second.generation
    );
}
