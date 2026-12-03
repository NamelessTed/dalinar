//! Devices and Host RAM through the control API (`GET /api/host`).

use dalinar::devices::Device;
use dalinar_testkit::fakes::devices::{GIB, MIB, fake_host, r9700, radeon_610m, rx9060xt};
use dalinar_testkit::{FakeDeviceProbe, TestHarness};
use serde_json::Value;

async fn host_with(devices: Vec<Device>) -> Value {
    let probe = FakeDeviceProbe::new(fake_host(devices));
    let svc = TestHarness::builder().device_probe(probe).start().await;
    svc.get_json("/api/host").await
}

#[tokio::test]
async fn lists_two_r9700_devices_from_the_fake_device_probe() {
    let host = host_with(vec![r9700(0), r9700(1)]).await;

    let devices = host["devices"].as_array().expect("devices array");
    assert_eq!(devices.len(), 2);
    for d in devices {
        assert_eq!(d["name"], "AMD Radeon AI PRO R9700");
        assert_eq!(d["kind"], "discrete");
        assert_eq!(d["vram_total_bytes"], 32 * GIB);
    }
    assert_ne!(devices[0]["id"], devices[1]["id"]);
}

#[tokio::test]
async fn supports_zero_one_two_and_four_devices() {
    for n in [0usize, 1, 2, 4] {
        let host = host_with((0..n).map(r9700).collect()).await;
        let devices = host["devices"].as_array().expect("devices array");
        assert_eq!(devices.len(), n, "with {n} fake Devices");
        let indexes: Vec<u64> = devices
            .iter()
            .map(|d| d["index"].as_u64().unwrap())
            .collect();
        assert_eq!(indexes, (0..n as u64).collect::<Vec<_>>());
    }
}

#[tokio::test]
async fn reports_vram_free_as_total_minus_used() {
    let busy = Device {
        vram_used_bytes: 12 * GIB,
        ..r9700(1)
    };
    let host = host_with(vec![r9700(0), busy]).await;

    let d = &host["devices"][1];
    assert_eq!(d["vram_used_bytes"], 12 * GIB);
    assert_eq!(d["vram_free_bytes"], 20 * GIB);
}

#[tokio::test]
async fn marks_an_integrated_gpu_as_integrated() {
    let host = host_with(vec![rx9060xt(0), radeon_610m(0)]).await;

    let d = &host["devices"];
    assert_eq!(d[0]["name"], "AMD Radeon RX 9060 XT");
    assert_eq!(d[0]["kind"], "discrete");
    assert_eq!(d[1]["name"], "AMD Radeon 610M");
    assert_eq!(d[1]["kind"], "integrated");
    assert_eq!(d[1]["vram_total_bytes"], 512 * MIB);
}

#[tokio::test]
async fn reports_host_ram_and_hostname() {
    let host = host_with(vec![]).await;

    assert_eq!(host["hostname"], "test-host");
    assert_eq!(host["ram"]["total_bytes"], 64 * GIB);
    assert_eq!(host["ram"]["free_bytes"], 48 * GIB);
}

#[tokio::test]
async fn a_failing_device_probe_is_a_json_error_not_a_crash() {
    let probe = FakeDeviceProbe::new(fake_host(vec![]));
    probe.fail("sysfs unreadable");
    let svc = TestHarness::builder()
        .device_probe(probe.clone())
        .start()
        .await;

    let resp = svc.get("/api/host").await;
    assert_eq!(resp.status(), 500);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "device_probe_failed");

    // The service keeps serving once the probe recovers.
    probe.set(fake_host(vec![r9700(0)]));
    let host: Value = svc.get_json("/api/host").await;
    assert_eq!(host["devices"].as_array().unwrap().len(), 1);
}
