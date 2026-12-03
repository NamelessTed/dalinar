//! Instance supervision: the restart policy (manually started Instances
//! stay crashed; autostart Instances restart up to 3 times with growing
//! delays, then fail), autostart Profiles starting with the service, and
//! Kill All. Against the fake Container Runtime, with millisecond restart
//! delays so nothing really waits.

use std::time::Duration;

use dalinar::ServiceConfig;
use dalinar::containers::{ContainerExit, LogSource};
use dalinar_testkit::fakes::container_runtime::FakeContainer;
use dalinar_testkit::fakes::devices::{fake_host, r9700};
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, instance_in, start_instance,
    tiny_source, wait_state,
};
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness, TestHarnessBuilder};
use serde_json::{Value, json};

const CRASH: ContainerExit = ContainerExit {
    code: 1,
    oom_killed: false,
};
const OOM: ContainerExit = ContainerExit {
    code: 137,
    oom_killed: true,
};

fn builder(rt: &FakeContainerRuntime) -> TestHarnessBuilder {
    TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
}

struct Setup {
    svc: TestHarness,
    rt: FakeContainerRuntime,
    model: String,
}

async fn setup_with(b: TestHarnessBuilder, rt: FakeContainerRuntime) -> Setup {
    let svc = b.start().await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    Setup { svc, rt, model }
}

async fn setup() -> Setup {
    let rt = FakeContainerRuntime::new();
    setup_with(builder(&rt), rt).await
}

impl Setup {
    /// A Profile on R9700 #`device`; returns its id.
    async fn profile(&self, name: &str, device: u8, autostart: bool) -> String {
        let p = create_profile(
            &self.svc,
            json!({
                "name": name,
                "engine_id": "fake-engine",
                "build_id": "vulkan",
                "model_id": self.model,
                "devices": [format!("0000:0{}:00.0", device + 3)],
                "context_length": 8192,
                "autostart": autostart,
            }),
        )
        .await;
        p["id"].as_str().unwrap().to_owned()
    }

    async fn start(&self, profile: &str) -> String {
        let i = start_instance(&self.svc, profile).await;
        i["id"].as_str().unwrap().to_owned()
    }

    /// The one running container of Instance `id`.
    fn running(&self, id: &str) -> FakeContainer {
        let mut mine: Vec<_> = self
            .rt
            .running_containers()
            .into_iter()
            .filter(|c| c.spec.labels.get("dalinar.instance").map(String::as_str) == Some(id))
            .collect();
        assert_eq!(mine.len(), 1, "{mine:#?}");
        mine.remove(0)
    }

    fn containers_of(&self, id: &str) -> usize {
        self.rt
            .containers()
            .iter()
            .filter(|c| c.spec.labels.get("dalinar.instance").map(String::as_str) == Some(id))
            .count()
    }

    async fn instance(&self, id: &str) -> Value {
        self.svc.get_json(&format!("/api/instances/{id}")).await
    }
}

/// Every distinct `instances` state of `id` (with the Instance) until
/// it reaches `last`.
async fn states_until(events: &mut EventStream, id: &str, last: &str) -> Vec<(String, Value)> {
    let mut seen: Vec<(String, Value)> = Vec::new();
    loop {
        let list = events.next_of("instances").await;
        if let Some(i) = instance_in(&list, id) {
            let s = i["state"].as_str().unwrap().to_owned();
            if seen.last().map(|(l, _)| l) != Some(&s) {
                seen.push((s.clone(), i));
            }
            if s == last {
                return seen;
            }
        }
    }
}

fn names(states: &[(String, Value)]) -> Vec<&str> {
    states.iter().map(|(s, _)| s.as_str()).collect()
}

// ---------------------------------------------------------------- autostart flag

#[tokio::test]
async fn launch_profiles_are_not_autostart_unless_asked() {
    let s = setup().await;
    let manual = s.profile("manual", 0, false).await;
    let auto = s.profile("auto", 1, true).await;

    let m: Value = s
        .svc
        .get_json(&format!("/api/launch-profiles/{manual}"))
        .await;
    let a: Value = s
        .svc
        .get_json(&format!("/api/launch-profiles/{auto}"))
        .await;
    assert_eq!(m["autostart"], false);
    assert_eq!(a["autostart"], true);

    // Leaving it out means off.
    let p = create_profile(
        &s.svc,
        json!({
            "name": "plain",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": s.model,
            "devices": ["0000:03:00.0"],
        }),
    )
    .await;
    assert_eq!(p["autostart"], false);
}

#[tokio::test]
async fn the_autostart_flag_can_be_switched_and_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let rt = FakeContainerRuntime::new();
    let s = setup_with(builder(&rt).data_dir(dir.path()), rt.clone()).await;
    let id = s.profile("tiny", 0, false).await;
    let mut events = s.svc.events().await;

    let resp = s
        .svc
        .put(
            &format!("/api/launch-profiles/{id}/autostart"),
            &json!({ "autostart": true }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    let updated: Value = resp.json().await.unwrap();
    assert_eq!(updated["autostart"], true);
    assert_eq!(updated["name"], "tiny");

    // Pushed live.
    loop {
        let list = events.next_of("launch_profiles").await;
        let p = list["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id.as_str())
            .cloned()
            .unwrap();
        if p["autostart"] == true {
            break;
        }
    }

    drop(events);
    s.svc.stop().await;
    let again = builder(&rt).data_dir(dir.path()).start().await;
    let p: Value = again.get_json(&format!("/api/launch-profiles/{id}")).await;
    assert_eq!(p["autostart"], true);
}

#[tokio::test]
async fn switching_autostart_on_an_unknown_profile_is_404() {
    let s = setup().await;
    let resp = s
        .svc
        .put(
            "/api/launch-profiles/p-nope/autostart",
            &json!({ "autostart": true }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 404);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "profile_not_found");
}

// ---------------------------------------------------------------- manual: stays crashed

#[tokio::test]
async fn a_manually_started_instance_that_crashes_stays_crashed_with_the_reason_and_log() {
    let s = setup().await;
    let profile = s.profile("manual", 0, false).await;
    let mut events = s.svc.events().await;
    let id = s.start(&profile).await;
    wait_state(&mut events, &id, "ready").await;
    let c = s.running(&id);
    s.rt.emit_log(&c.id, LogSource::Stdout, "serving requests");
    s.rt.crash(&c.id, CRASH);

    let crashed = wait_state(&mut events, &id, "crashed").await;
    assert_eq!(crashed["autostart"], false);
    assert_eq!(crashed["restarts"], 0);
    assert_eq!(crashed["error"]["code"], "exited");
    let tail = crashed["error"]["log_tail"].as_array().unwrap();
    assert_eq!(
        tail[tail.len() - 2..],
        [
            json!("serving requests"),
            json!("fake engine: fatal error, exiting with code 1")
        ]
    );

    // Well past every restart delay: still crashed, never started again.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.instance(&id).await["state"], "crashed");
    assert_eq!(s.containers_of(&id), 1);
    assert!(s.rt.running_containers().is_empty());
}

#[tokio::test]
async fn a_manually_started_instance_killed_for_out_of_memory_says_so_and_stays_crashed() {
    let s = setup().await;
    let profile = s.profile("manual", 0, false).await;
    let mut events = s.svc.events().await;
    let id = s.start(&profile).await;
    wait_state(&mut events, &id, "ready").await;
    s.rt.crash(&s.running(&id).id, OOM);

    let crashed = wait_state(&mut events, &id, "crashed").await;
    assert_eq!(crashed["error"]["code"], "out_of_memory");
    assert_eq!(crashed["exit"], json!({ "code": 137, "oom_killed": true }));
    assert!(
        crashed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("out of system RAM")
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.containers_of(&id), 1);
}

#[tokio::test]
async fn an_engine_that_logs_running_out_of_vram_is_reported_as_out_of_vram() {
    let s = setup().await;
    let profile = s.profile("manual", 0, false).await;
    let mut events = s.svc.events().await;
    let id = s.start(&profile).await;
    wait_state(&mut events, &id, "ready").await;
    let c = s.running(&id);
    s.rt.emit_log(
        &c.id,
        LogSource::Stderr,
        "ggml_vulkan: Device memory allocation of size 4294967296 failed: ErrorOutOfDeviceMemory",
    );
    s.rt.crash(&c.id, CRASH);

    let crashed = wait_state(&mut events, &id, "crashed").await;
    assert_eq!(crashed["error"]["code"], "out_of_vram");
    assert_eq!(crashed["exit"], json!({ "code": 1, "oom_killed": false }));
}

/// STD-1: out-of-VRAM wording is Engine knowledge, so it comes from the
/// Engine Manifest (`launch.vram_oom_markers`), never from Rust. A marker
/// may be a list of fragments that must all be on one line.
#[tokio::test]
async fn out_of_vram_wording_is_whatever_the_engines_manifest_declares() {
    let rt = FakeContainerRuntime::new();
    let manifest = dalinar_testkit::fakes::engines::fake_engine_with(|m| {
        m.replace(
            "vram_oom_markers = [\"ErrorOutOfDeviceMemory\"]",
            "vram_oom_markers = [\"FAKE: device heap exhausted\", [\"cannot place\", \"on the GPU\"]]",
        )
    });
    let s = setup_with(builder(&rt).engine_manifest(manifest), rt).await;
    let profile = s.profile("manual", 0, false).await;
    for (line, code) in [
        ("FAKE: device heap exhausted (4096 MiB)", "out_of_vram"),
        ("cannot place tensor blk.3 on the GPU", "out_of_vram"),
        // Another Engine's wording means nothing for this one.
        ("ggml_vulkan: ErrorOutOfDeviceMemory", "exited"),
    ] {
        let mut events = s.svc.events().await;
        let id = s.start(&profile).await;
        wait_state(&mut events, &id, "ready").await;
        let c = s.running(&id);
        s.rt.emit_log(&c.id, LogSource::Stderr, line);
        s.rt.crash(&c.id, CRASH);
        let crashed = wait_state(&mut events, &id, "crashed").await;
        assert_eq!(crashed["error"]["code"], code, "{line}: {crashed:#}");
    }
}

// ---------------------------------------------------------------- autostart: restarts

#[tokio::test]
async fn an_autostart_instance_that_crashes_is_restarted_and_serves_again() {
    let s = setup().await;
    let profile = s.profile("auto", 0, true).await;
    let mut events = s.svc.events().await;
    let id = s.start(&profile).await;
    let ready = wait_state(&mut events, &id, "ready").await;
    assert_eq!(ready["autostart"], true);
    assert_eq!(ready["max_restarts"], 3);
    let first = s.running(&id);
    s.rt.crash(&first.id, CRASH);

    let seen = states_until(&mut events, &id, "ready").await;
    assert_eq!(names(&seen), ["restarting", "starting", "ready"]);
    let restarting = &seen[0].1;
    assert_eq!(restarting["restarts"], 1);
    assert_eq!(restarting["error"]["code"], "exited");
    assert!(restarting["restart_delay_ms"].as_u64().is_some());
    let again = &seen[2].1;
    assert_eq!(again["id"], id.as_str(), "the same Instance keeps going");
    assert!(again["restart_delay_ms"].is_null());

    // A new container replaced the crashed one, which is gone.
    let second = s.running(&id);
    assert_ne!(second.id, first.id);
    assert_eq!(second.spec.gpu.devices, first.spec.gpu.devices);
    assert_eq!(s.containers_of(&id), 2);
    let direct = reqwest::get(format!("http://127.0.0.1:{}/health", second.host_port))
        .await
        .unwrap();
    assert!(direct.status().is_success());
    assert_eq!(again["port"], second.host_port);
}

#[tokio::test]
async fn an_autostart_instance_is_restarted_after_running_out_of_memory() {
    let s = setup().await;
    let profile = s.profile("auto", 0, true).await;
    let mut events = s.svc.events().await;
    let id = s.start(&profile).await;
    wait_state(&mut events, &id, "ready").await;
    s.rt.crash(&s.running(&id).id, OOM);

    let restarting = wait_state(&mut events, &id, "restarting").await;
    assert_eq!(restarting["error"]["code"], "out_of_memory");
    assert_eq!(
        restarting["exit"],
        json!({ "code": 137, "oom_killed": true })
    );
    let tail = restarting["error"]["log_tail"].as_array().unwrap();
    assert_eq!(tail.last().unwrap(), "Killed (out of memory)");
    wait_state(&mut events, &id, "ready").await;
}

#[tokio::test]
async fn an_autostart_instance_gives_up_after_three_restarts_with_growing_delays() {
    let rt = FakeContainerRuntime::new();
    let b = builder(&rt).config(|c| {
        c.instance_restart_delays = [30, 60, 120].map(Duration::from_millis).to_vec();
    });
    let s = setup_with(b, rt).await;
    let profile = s.profile("auto", 0, true).await;
    s.rt.crash_on_start(OOM);
    let mut events = s.svc.events().await;
    let id = s.start(&profile).await;

    let seen = states_until(&mut events, &id, "failed").await;
    assert_eq!(
        names(&seen),
        [
            "starting",
            "restarting",
            "starting",
            "restarting",
            "starting",
            "restarting",
            "starting",
            "failed"
        ]
    );
    let restarts: Vec<(u64, u64)> = seen
        .iter()
        .filter(|(s, _)| s == "restarting")
        .map(|(_, i)| {
            (
                i["restarts"].as_u64().unwrap(),
                i["restart_delay_ms"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(restarts, [(1, 30), (2, 60), (3, 120)]);

    let failed = &seen.last().unwrap().1;
    assert_eq!(failed["restarts"], 3);
    assert_eq!(failed["error"]["code"], "out_of_memory");
    assert!(!failed["error"]["log_tail"].as_array().unwrap().is_empty());
    assert!(failed["ended_at"].as_u64().is_some());

    // One first start plus three restarts, and then it never loops again.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(s.containers_of(&id), 4);
    assert_eq!(s.instance(&id).await["state"], "failed");
    assert!(s.rt.running_containers().is_empty());
}

#[tokio::test]
async fn the_default_restart_delays_grow_and_allow_three_restarts() {
    let d = ServiceConfig::default().instance_restart_delays;
    assert_eq!(d.len(), 3);
    assert!(d.windows(2).all(|w| w[0] < w[1]), "{d:?}");
}

#[tokio::test]
async fn an_autostart_instance_that_served_long_enough_gets_its_restarts_back() {
    let rt = FakeContainerRuntime::new();
    let b = builder(&rt).config(|c| {
        c.instance_restart_delays = vec![Duration::from_millis(10)];
        c.instance_stable_after = Duration::from_millis(100);
    });
    let s = setup_with(b, rt).await;
    let profile = s.profile("auto", 0, true).await;
    let mut events = s.svc.events().await;
    let id = s.start(&profile).await;
    wait_state(&mut events, &id, "ready").await;

    // Crashes soon after a restart use up the one restart allowed...
    s.rt.crash(&s.running(&id).id, CRASH);
    let r = wait_state(&mut events, &id, "restarting").await;
    assert_eq!(r["restarts"], 1);
    wait_state(&mut events, &id, "ready").await;

    // ...but after serving for longer than `instance_stable_after` the
    // count starts over, so a rare crash never ends in failed.
    tokio::time::sleep(Duration::from_millis(200)).await;
    s.rt.crash(&s.running(&id).id, CRASH);
    let r = wait_state(&mut events, &id, "restarting").await;
    assert_eq!(r["restarts"], 1);
    wait_state(&mut events, &id, "ready").await;

    // A quick crash right after that one exhausts it.
    s.rt.crash(&s.running(&id).id, CRASH);
    let failed = wait_state(&mut events, &id, "failed").await;
    assert_eq!(failed["restarts"], 1);
}

#[tokio::test]
async fn a_profile_switched_off_autostart_is_not_restarted() {
    let s = setup().await;
    let profile = s.profile("auto", 0, true).await;
    let mut events = s.svc.events().await;
    let id = s.start(&profile).await;
    wait_state(&mut events, &id, "ready").await;
    s.svc
        .put(
            &format!("/api/launch-profiles/{profile}/autostart"),
            &json!({ "autostart": false }),
        )
        .await;
    s.rt.crash(&s.running(&id).id, CRASH);

    let crashed = wait_state(&mut events, &id, "crashed").await;
    assert_eq!(crashed["autostart"], false);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.containers_of(&id), 1);
}

#[tokio::test]
async fn stopping_an_instance_waiting_to_restart_cancels_the_restart() {
    let rt = FakeContainerRuntime::new();
    // Restarts that would take an hour: the test never waits for one.
    let b = builder(&rt).config(|c| {
        c.instance_restart_delays = vec![Duration::from_secs(3600); 3];
    });
    let s = setup_with(b, rt).await;
    let profile = s.profile("auto", 0, true).await;
    let mut events = s.svc.events().await;
    let id = s.start(&profile).await;
    wait_state(&mut events, &id, "ready").await;
    s.rt.crash(&s.running(&id).id, CRASH);
    let r = wait_state(&mut events, &id, "restarting").await;
    assert_eq!(r["restart_delay_ms"], 3_600_000);

    // Restarting holds the Profile: it can't be started twice.
    let again = s
        .svc
        .post("/api/instances", &json!({ "launch_profile_id": profile }))
        .await;
    assert_eq!(again.status().as_u16(), 409);

    let resp = s
        .svc
        .post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;
    assert_eq!(resp.status().as_u16(), 202);
    let stopped = wait_state(&mut events, &id, "stopped").await;
    assert!(stopped["restart_delay_ms"].is_null());
    assert_eq!(s.containers_of(&id), 1);
}

#[tokio::test]
async fn a_failed_instance_can_be_started_again_by_hand() {
    let rt = FakeContainerRuntime::new();
    let b = builder(&rt).config(|c| {
        c.instance_restart_delays = vec![Duration::from_millis(10)];
    });
    let s = setup_with(b, rt).await;
    let profile = s.profile("auto", 0, true).await;
    s.rt.crash_on_start(CRASH);
    let mut events = s.svc.events().await;
    let id = s.start(&profile).await;
    wait_state(&mut events, &id, "failed").await;

    let stop = s
        .svc
        .post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;
    assert_eq!(stop.status().as_u16(), 409);
    // A new Instance with a fresh set of restarts.
    let fresh = start_instance(&s.svc, &profile).await;
    assert_ne!(fresh["id"], id.as_str());
    assert_eq!(fresh["restarts"], 0);
    let fresh_id = fresh["id"].as_str().unwrap();
    let r = wait_state(&mut events, fresh_id, "restarting").await;
    assert_eq!(r["restarts"], 1);
}

// ---------------------------------------------------------------- autostart at service start

#[tokio::test]
async fn autostart_profiles_start_when_the_service_starts() {
    let dir = tempfile::tempdir().unwrap();
    let rt = FakeContainerRuntime::new();
    let s = setup_with(builder(&rt).data_dir(dir.path()), rt.clone()).await;
    let auto = s.profile("auto", 0, true).await;
    let manual = s.profile("manual", 1, false).await;
    // Nothing starts on its own while the service keeps running.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(rt.containers().is_empty());
    s.svc.stop().await;

    let again = builder(&rt).data_dir(dir.path()).start().await;
    let mut events = again.events().await;
    let ready = loop {
        let list = events.next_of("instances").await;
        let all = list["instances"].as_array().unwrap();
        assert!(
            all.iter()
                .all(|i| i["launch_profile_id"] != manual.as_str()),
            "{list:#}"
        );
        if let Some(i) = all.iter().find(|i| i["launch_profile_id"] == auto.as_str())
            && i["state"] == "ready"
        {
            break i.clone();
        }
    };
    assert_eq!(ready["autostart"], true);
    assert_eq!(rt.running_containers().len(), 1);
    assert_eq!(
        rt.running_containers()[0].spec.gpu.devices[0].id,
        "0000:03:00.0"
    );
}

#[tokio::test]
async fn an_autostart_profile_that_cannot_launch_does_not_stop_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let rt = FakeContainerRuntime::new();
    let s = setup_with(builder(&rt).data_dir(dir.path()), rt.clone()).await;
    let gone = s.profile("gone", 0, true).await;
    let fine = s.profile("fine", 1, true).await;
    s.svc.stop().await;

    // The first Profile's Device is gone after the restart.
    let probe = FakeDeviceProbe::new(fake_host(vec![r9700(1)]));
    let again = builder(&rt)
        .device_probe(probe)
        .data_dir(dir.path())
        .start()
        .await;
    let mut events = again.events().await;
    loop {
        let list = events.next_of("instances").await;
        let all = list["instances"].as_array().unwrap();
        assert!(all.iter().all(|i| i["launch_profile_id"] != gone.as_str()));
        if all
            .iter()
            .any(|i| i["launch_profile_id"] == fine.as_str() && i["state"] == "ready")
        {
            break;
        }
    }
}

// ---------------------------------------------------------------- Kill All

#[tokio::test]
async fn kill_all_stops_every_instance_and_frees_all_devices() {
    let rt = FakeContainerRuntime::new();
    let b = builder(&rt).config(|c| {
        c.instance_restart_delays = vec![Duration::from_secs(3600); 3];
    });
    let s = setup_with(b, rt).await;
    let mut events = s.svc.events().await;

    // One ready on the first R9700...
    let a = s.profile("a", 0, false).await;
    let ready = s.start(&a).await;
    wait_state(&mut events, &ready, "ready").await;
    // ...one autostart Instance waiting an hour to restart...
    let b = s.profile("b", 1, true).await;
    let restarting = s.start(&b).await;
    wait_state(&mut events, &restarting, "ready").await;
    s.rt.crash(&s.running(&restarting).id, CRASH);
    wait_state(&mut events, &restarting, "restarting").await;
    // ...and one still loading.
    let c = s.profile("c", 0, false).await;
    s.rt.hold_loading();
    // (Two Profiles may share a Device; only one Instance per Profile.)
    let loading = s.start(&c).await;
    loop {
        let i = s.instance(&loading).await;
        if i["port"].is_u64() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(s.rt.running_containers().len(), 2);

    let resp = s.svc.post("/api/instances/kill-all", &json!({})).await;
    assert_eq!(resp.status().as_u16(), 202);
    let body: Value = resp.json().await.unwrap();
    let mut killed: Vec<&str> = body["instance_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    killed.sort();
    let mut expected = vec![ready.as_str(), restarting.as_str(), loading.as_str()];
    expected.sort();
    assert_eq!(killed, expected);

    loop {
        let list = events.next_of("instances").await;
        if list["instances"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["state"] == "stopped")
        {
            break;
        }
    }
    assert!(s.rt.running_containers().is_empty());
    assert!(s.rt.containers().iter().all(|c| c.removed));
    // No restart comes back later.
    let restarting_containers = s.containers_of(&restarting);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(s.containers_of(&restarting), restarting_containers);
}

#[tokio::test]
async fn kill_all_with_nothing_running_does_nothing() {
    let s = setup().await;
    let resp = s.svc.post("/api/instances/kill-all", &json!({})).await;
    assert_eq!(resp.status().as_u16(), 202);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body, json!({ "instance_ids": [] }));
}

#[tokio::test]
async fn kill_all_leaves_ended_instances_as_they_are() {
    let s = setup().await;
    let p = s.profile("manual", 0, false).await;
    let mut events = s.svc.events().await;
    let id = s.start(&p).await;
    wait_state(&mut events, &id, "ready").await;
    s.rt.crash(&s.running(&id).id, OOM);
    wait_state(&mut events, &id, "crashed").await;

    let body: Value = s.svc.post_json("/api/instances/kill-all", &json!({})).await;
    assert_eq!(body["instance_ids"], json!([]));
    let i = s.instance(&id).await;
    assert_eq!(i["state"], "crashed");
    assert_eq!(i["error"]["code"], "out_of_memory");
}

#[tokio::test]
async fn kill_all_does_not_wait_for_the_engines_grace_period() {
    let s = setup().await;
    let p = s.profile("manual", 0, false).await;
    let mut events = s.svc.events().await;
    let id = s.start(&p).await;
    wait_state(&mut events, &id, "ready").await;

    s.svc.post("/api/instances/kill-all", &json!({})).await;
    wait_state(&mut events, &id, "stopped").await;
    assert_eq!(s.rt.stop_graces(), vec![Duration::ZERO]);
}

// ---------------------------------------------------------------- with editing (07) and deletion (14)

#[tokio::test]
async fn editing_a_profile_can_switch_autostart_and_a_rename_keeps_it() {
    let s = setup().await;
    let id = s.profile("tiny", 0, false).await;

    let resp = s
        .svc
        .put(
            &format!("/api/launch-profiles/{id}"),
            &json!({ "autostart": true }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    let p: Value = resp.json().await.unwrap();
    assert_eq!(p["autostart"], true);
    assert_eq!(p["name"], "tiny");
    assert_eq!(p["context_length"], 8192);

    let resp = s
        .svc
        .put(
            &format!("/api/launch-profiles/{id}"),
            &json!({ "name": "renamed" }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 200);
    let p: Value = s.svc.get_json(&format!("/api/launch-profiles/{id}")).await;
    assert_eq!(p["name"], "renamed");
    assert_eq!(p["autostart"], true);
}

#[tokio::test]
async fn a_duplicated_autostart_profile_is_autostart_too() {
    let s = setup().await;
    let id = s.profile("tiny", 0, true).await;
    let resp = s
        .svc
        .post(&format!("/api/launch-profiles/{id}/duplicate"), &json!({}))
        .await;
    assert_eq!(resp.status().as_u16(), 201);
    let copy: Value = resp.json().await.unwrap();
    assert_eq!(copy["autostart"], true);
}

/// An Instance waiting to restart still counts as running: it takes its
/// Devices back in a moment, so what it launches from can't be taken away.
#[tokio::test]
async fn what_an_instance_waiting_to_restart_uses_cannot_be_deleted() {
    let rt = FakeContainerRuntime::new();
    let b = builder(&rt).config(|c| {
        c.instance_restart_delays = vec![Duration::from_secs(3600); 3];
    });
    let s = setup_with(b, rt).await;
    let profile = s.profile("auto", 0, true).await;
    let mut events = s.svc.events().await;
    let id = s.start(&profile).await;
    wait_state(&mut events, &id, "ready").await;
    s.rt.crash(&s.running(&id).id, CRASH);
    wait_state(&mut events, &id, "restarting").await;

    let resp = s
        .svc
        .delete(&format!("/api/launch-profiles/{profile}"))
        .await;
    assert_eq!(resp.status().as_u16(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "profile_in_use");

    let resp = s
        .svc
        .delete(&format!("/api/library/models/{}?confirm=true", s.model))
        .await;
    assert_eq!(resp.status().as_u16(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_in_use");

    // Kill All ends the wait, and then the Profile can go.
    s.svc.post("/api/instances/kill-all", &json!({})).await;
    wait_state(&mut events, &id, "stopped").await;
    let resp = s
        .svc
        .delete(&format!("/api/launch-profiles/{profile}"))
        .await;
    assert_eq!(resp.status().as_u16(), 204);
}

#[tokio::test]
async fn a_broken_autostart_profile_is_not_started_with_the_service() {
    let dir = tempfile::tempdir().unwrap();
    let rt = FakeContainerRuntime::new();
    let s = setup_with(builder(&rt).data_dir(dir.path()), rt.clone()).await;
    let profile = s.profile("auto", 0, true).await;
    let resp = s
        .svc
        .delete(&format!("/api/library/models/{}?confirm=true", s.model))
        .await;
    assert!(resp.status().is_success(), "{}", resp.status());
    s.svc.stop().await;

    let again = builder(&rt).data_dir(dir.path()).start().await;
    let p: Value = again
        .get_json(&format!("/api/launch-profiles/{profile}"))
        .await;
    assert_eq!(p["broken"], true);
    assert_eq!(p["autostart"], true, "kept as the user saved it");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let list: Value = again.get_json("/api/instances").await;
    assert_eq!(list["instances"], json!([]));
    assert!(rt.containers().is_empty());
}
