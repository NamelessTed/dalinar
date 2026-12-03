//! The first Instance: starting a Launch Profile (only its Device passed
//! through, the Model Library mounted read-only, the launch command
//! rendered from the Engine Manifest), the starting → ready → stopping →
//! stopped lifecycle, the live log, the direct port and the test prompt.
//! All against the fake Container Runtime, whose containers run a tiny
//! in-process OpenAI-speaking Engine.

use std::path::PathBuf;
use std::time::Duration;

use dalinar::catalog::manifest::GpuStack;
use dalinar::containers::{ContainerExit, GpuDevice, LogSource, Mount, RuntimeError};
use dalinar_testkit::fakes::container_runtime::{FakeContainer, RuntimeCall};
use dalinar_testkit::fakes::devices::{fake_host, r9700};
use dalinar_testkit::fakes::engines::fake_engine_with;
use dalinar_testkit::fakes::fake_engine::FAKE_REPLY;
use dalinar_testkit::flows::{
    TINY_FILE, TINY_REPO, create_profile, download, install, instance_in, start_instance,
    tiny_source, wait_state,
};
use dalinar_testkit::sse::EventStream;
use dalinar_testkit::{FakeContainerRuntime, FakeDeviceProbe, TestHarness, TestHarnessBuilder};
use serde_json::{Value, json};

const FAKE_VULKAN_IMAGE: &str = "localhost/dalinar-fake-engine:0.1.0-vulkan";

struct Setup {
    svc: TestHarness,
    rt: FakeContainerRuntime,
    profile: Value,
}

fn builder(rt: &FakeContainerRuntime) -> TestHarnessBuilder {
    TestHarness::builder()
        .fake_engine()
        .model_source(tiny_source())
        .container_runtime(rt.clone())
        .device_probe(FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)])))
}

/// Fake Engine (Vulkan) installed, tiny Model downloaded, and a Profile
/// on the *second* R9700 with an 8192 context.
async fn setup_with(b: TestHarnessBuilder, rt: FakeContainerRuntime) -> Setup {
    let svc = b.start().await;
    install(&svc, "fake-engine", "vulkan").await;
    let model = download(&svc, TINY_REPO, TINY_FILE).await;
    let profile = create_profile(
        &svc,
        json!({
            "name": "tiny@fake",
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:04:00.0"],
            "context_length": 8192,
        }),
    )
    .await;
    Setup { svc, rt, profile }
}

async fn setup() -> Setup {
    let rt = FakeContainerRuntime::new();
    setup_with(builder(&rt), rt).await
}

impl Setup {
    fn profile_id(&self) -> &str {
        self.profile["id"].as_str().unwrap()
    }

    /// Start the Profile; returns the Instance id.
    async fn start(&self) -> String {
        let i = start_instance(&self.svc, self.profile_id()).await;
        assert_eq!(i["state"], "starting");
        i["id"].as_str().unwrap().to_owned()
    }

    async fn start_ready(&self, events: &mut EventStream) -> (String, Value) {
        let id = self.start().await;
        let ready = wait_state(events, &id, "ready").await;
        (id, ready)
    }

    fn container(&self) -> FakeContainer {
        let mut all = self.rt.containers();
        assert_eq!(all.len(), 1, "{all:#?}");
        all.remove(0)
    }

    async fn instance(&self, id: &str) -> Value {
        self.svc.get_json(&format!("/api/instances/{id}")).await
    }
}

/// Every `instances` state of `id` until it reaches `last`.
async fn states_until(events: &mut EventStream, id: &str, last: &str) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    loop {
        let list = events.next_of("instances").await;
        if let Some(i) = instance_in(&list, id) {
            let s = i["state"].as_str().unwrap().to_owned();
            if seen.last() != Some(&s) {
                seen.push(s.clone());
            }
            if s == last {
                return seen;
            }
        }
    }
}

#[tokio::test]
async fn the_container_gets_only_the_chosen_device_and_the_library_read_only() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    s.start_ready(&mut events).await;

    let c = s.container();
    assert_eq!(c.spec.image, FAKE_VULKAN_IMAGE);
    assert_eq!(c.spec.gpu.stack, Some(GpuStack::Vulkan));
    // Only the second R9700 (renderD129), never the first.
    assert_eq!(
        c.spec.gpu.devices,
        vec![GpuDevice {
            id: "0000:04:00.0".into(),
            render_node: PathBuf::from("/dev/dri/renderD129"),
            render_minor: Some(129),
            unique_id: None,
        }]
    );
    let library: Value = s.svc.get_json("/api/library").await;
    assert_eq!(
        c.spec.mounts,
        vec![Mount {
            host_path: PathBuf::from(library["root"].as_str().unwrap()),
            container_path: "/models".into(),
            read_only: true,
        }]
    );
    assert_eq!(c.spec.port, Some(8080));
}

#[tokio::test]
async fn the_launch_command_is_rendered_from_the_engine_manifest() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    s.start_ready(&mut events).await;

    let c = s.container();
    // fake-engine.toml: launch.args, then every setting in manifest order
    // with the Profile's context length and the Engine's defaults.
    let expected: Vec<String> = [
        "--model",
        "/models/dalinar-test/Tiny/tiny-Q4_K_M/tiny-Q4_K_M.gguf",
        "--served-model-name",
        "tiny@fake",
        "--port",
        "8080",
        "--ctx",
        "8192",
        "--parallel",
        "1",
        "--cache-type",
        "f16",
        "--temp",
        "0.7",
        "--fast",
    ]
    .map(String::from)
    .to_vec();
    assert_eq!(c.spec.args, expected);
    assert_eq!(c.spec.env["FAKE_ENGINE_MODELS"], "/models");
    assert_eq!(c.spec.entrypoint, None);
}

#[tokio::test]
async fn chosen_settings_change_the_rendered_arguments() {
    let rt = FakeContainerRuntime::new();
    let s = setup_with(builder(&rt), rt).await;
    let model = s.profile["model_id"].clone();
    let p = create_profile(
        &s.svc,
        json!({
            "engine_id": "fake-engine",
            "build_id": "vulkan",
            "model_id": model,
            "devices": ["0000:03:00.0"],
            "context_length": 2048,
            // `auto` renders nothing; the toggle off renders `args_off`.
            "settings": { "cache_type": "auto", "fast_mode": false, "parallel": 4 },
        }),
    )
    .await;
    let mut events = s.svc.events().await;
    let i = start_instance(&s.svc, p["id"].as_str().unwrap()).await;
    wait_state(&mut events, i["id"].as_str().unwrap(), "ready").await;

    let c = s.rt.containers().pop().unwrap();
    let tail: Vec<&str> = c.spec.args[6..].iter().map(String::as_str).collect();
    assert_eq!(
        tail,
        [
            "--ctx",
            "2048",
            "--parallel",
            "4",
            "--temp",
            "0.7",
            "--slow"
        ]
    );
}

#[tokio::test]
async fn an_instance_is_ready_only_after_its_health_check_passes() {
    let s = setup().await;
    s.rt.hold_loading();
    let mut events = s.svc.events().await;
    let id = s.start().await;

    // The container runs and the Engine answers 503 while loading.
    let mut i = s.instance(&id).await;
    for _ in 0..50 {
        if i["port"].is_u64() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        i = s.instance(&id).await;
    }
    assert!(i["port"].is_u64(), "{i:#}");
    tokio::time::sleep(Duration::from_millis(300)).await; // several 50 ms probes
    assert_eq!(s.instance(&id).await["state"], "starting");

    s.rt.finish_loading();
    let ready = wait_state(&mut events, &id, "ready").await;
    assert!(ready["ready_at"].is_u64());
}

#[tokio::test]
async fn stopping_goes_from_ready_through_stopping_to_stopped() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    let id = s.start().await;
    assert_eq!(
        states_until(&mut events, &id, "ready").await,
        ["starting", "ready"]
    );

    let resp = s
        .svc
        .post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;
    assert_eq!(resp.status().as_u16(), 202);
    assert_eq!(resp.json::<Value>().await.unwrap()["state"], "stopping");

    assert_eq!(
        states_until(&mut events, &id, "stopped").await,
        ["stopping", "stopped"]
    );
    let stopped = s.instance(&id).await;
    assert_eq!(stopped["exit"]["code"], 143);
    assert!(stopped["error"].is_null());
    let c = s.container();
    assert!(c.removed, "the stopped container is removed");
    assert!(s.rt.running_containers().is_empty());

    // Stopping an ended Instance is refused.
    let again = s
        .svc
        .post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;
    assert_eq!(again.status().as_u16(), 409);
    assert_eq!(
        again.json::<Value>().await.unwrap()["error"]["code"],
        "not_running"
    );
}

#[tokio::test]
async fn an_instance_can_be_stopped_while_it_is_still_starting() {
    let s = setup().await;
    s.rt.hold_loading();
    let mut events = s.svc.events().await;
    let id = s.start().await;

    s.svc
        .post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;

    wait_state(&mut events, &id, "stopped").await;
    assert!(s.rt.running_containers().is_empty());
}

#[tokio::test]
async fn each_instance_shows_its_direct_port_which_answers() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    let (_, ready) = s.start_ready(&mut events).await;

    let port = ready["port"].as_u64().unwrap();
    assert_eq!(port, u64::from(s.container().host_port));
    assert_eq!(ready["address"], format!("http://127.0.0.1:{port}"));
    let models: Value = reqwest::get(format!("http://127.0.0.1:{port}/v1/models"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"][0]["id"], "tiny@fake");
}

#[tokio::test]
async fn instances_are_listed_with_their_profile_and_devices() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    let (id, _) = s.start_ready(&mut events).await;

    let all: Value = s.svc.get_json("/api/instances").await;
    let i = instance_in(&all, &id).unwrap();
    assert_eq!(i["launch_profile_id"], s.profile["id"]);
    assert_eq!(i["name"], "tiny@fake");
    assert_eq!(i["engine_id"], "fake-engine");
    assert_eq!(i["build_id"], "vulkan");
    assert_eq!(i["build_version"], "0.1.0");
    assert_eq!(i["model_id"], s.profile["model_id"]);
    assert_eq!(i["devices"], json!(["0000:04:00.0"]));
}

#[tokio::test]
async fn the_test_prompt_shows_the_engines_reply() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    let (id, _) = s.start_ready(&mut events).await;

    let reply: Value = s
        .svc
        .post_json(&format!("/api/instances/{id}/test-prompt"), &json!({}))
        .await;

    assert_eq!(reply["ok"], true, "{reply:#}");
    assert_eq!(reply["reply"], FAKE_REPLY);
    assert!(reply["error"].is_null());
    assert!(reply["elapsed_ms"].is_u64());
    let reqs = s.rt.engine_requests();
    let chat = reqs
        .iter()
        .find(|r| r.route == "POST /v1/chat/completions")
        .expect("a chat completion reached the Engine");
    assert_eq!(chat.body["model"], "tiny@fake");
    assert_eq!(chat.body["messages"][0]["role"], "user");
    assert_eq!(chat.body["messages"][0]["content"], reply["prompt"]);
}

#[tokio::test]
async fn the_test_prompt_can_be_chosen() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    let (id, _) = s.start_ready(&mut events).await;

    let reply: Value = s
        .svc
        .post_json(
            &format!("/api/instances/{id}/test-prompt"),
            &json!({ "prompt": "Name a color." }),
        )
        .await;
    assert_eq!(reply["prompt"], "Name a color.");
    let chat = s.rt.engine_requests().pop().unwrap();
    assert_eq!(chat.body["messages"][0]["content"], "Name a color.");
}

#[tokio::test]
async fn the_test_prompt_shows_the_engines_error() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    let (id, _) = s.start_ready(&mut events).await;
    s.rt.fail_chat(500, "the model exploded");

    let reply: Value = s
        .svc
        .post_json(&format!("/api/instances/{id}/test-prompt"), &json!({}))
        .await;

    assert_eq!(reply["ok"], false);
    assert!(reply["reply"].is_null());
    assert_eq!(reply["error"]["code"], "engine_error");
    let message = reply["error"]["message"].as_str().unwrap();
    assert!(message.contains("500"), "{message}");
    assert!(message.contains("the model exploded"), "{message}");
}

#[tokio::test]
async fn a_test_prompt_needs_a_ready_instance() {
    let s = setup().await;
    s.rt.hold_loading();
    let id = s.start().await;

    let resp = s
        .svc
        .post(&format!("/api/instances/{id}/test-prompt"), &json!({}))
        .await;
    assert_eq!(resp.status().as_u16(), 409);
    assert_eq!(
        resp.json::<Value>().await.unwrap()["error"]["code"],
        "instance_not_ready"
    );
}

#[tokio::test]
async fn the_log_streams_live_and_can_be_read_back() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    let (id, _) = s.start_ready(&mut events).await;
    let c = s.container();

    s.rt.emit_log(&c.id, LogSource::Stderr, "slot 0: prompt processed");
    let mut live: Vec<Value> = Vec::new();
    while !live.iter().any(|l| l["text"] == "slot 0: prompt processed") {
        let e = events.next_of("instance_log").await;
        assert_eq!(e["instance_id"], id);
        live.extend(e["lines"].as_array().unwrap().iter().cloned());
    }
    let pushed = live.last().unwrap();
    assert_eq!(pushed["source"], "stderr");

    let log: Value = s.svc.get_json(&format!("/api/instances/{id}/log")).await;
    let lines = log["lines"].as_array().unwrap();
    let texts: Vec<&str> = lines.iter().map(|l| l["text"].as_str().unwrap()).collect();
    assert_eq!(texts[0], "fake engine 0.1.0 starting");
    assert!(
        texts.contains(&"loading model /models/dalinar-test/Tiny/tiny-Q4_K_M/tiny-Q4_K_M.gguf"),
        "{texts:#?}"
    );
    assert_eq!(texts.last(), Some(&"slot 0: prompt processed"));
    let seqs: Vec<u64> = lines.iter().map(|l| l["seq"].as_u64().unwrap()).collect();
    assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>());
    assert_eq!(pushed["seq"], *seqs.last().unwrap());
}

#[tokio::test]
async fn a_crash_while_ready_is_reported_with_the_reason_and_last_log_lines() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    let (id, _) = s.start_ready(&mut events).await;

    s.rt.crash(
        &s.container().id,
        ContainerExit {
            code: 137,
            oom_killed: true,
        },
    );

    let crashed = wait_state(&mut events, &id, "crashed").await;
    assert_eq!(crashed["exit"], json!({ "code": 137, "oom_killed": true }));
    assert_eq!(crashed["error"]["code"], "out_of_memory");
    let tail = crashed["error"]["log_tail"].as_array().unwrap();
    assert_eq!(tail.last().unwrap(), "Killed (out of memory)");
    assert!(s.container().removed);
}

#[tokio::test]
async fn an_engine_that_exits_while_loading_crashes_instead_of_becoming_ready() {
    let s = setup().await;
    s.rt.crash_on_start(ContainerExit {
        code: 1,
        oom_killed: false,
    });
    let mut events = s.svc.events().await;
    let id = s.start().await;

    let crashed = wait_state(&mut events, &id, "crashed").await;
    assert!(crashed["ready_at"].is_null());
    assert_eq!(crashed["exit"]["code"], 1);
    assert_eq!(crashed["error"]["code"], "exited");
    assert!(
        crashed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("code 1")
    );
    let tail = crashed["error"]["log_tail"].as_array().unwrap();
    assert!(tail.contains(&json!("fake engine: error: failed to load model")));
}

#[tokio::test]
async fn a_container_that_fails_to_start_crashes_with_the_reason() {
    let s = setup().await;
    s.rt.fail_starts(RuntimeError::failed(
        "crun: open /dev/dri/renderD129: Permission denied",
    ));
    let mut events = s.svc.events().await;
    let id = s.start().await;

    let crashed = wait_state(&mut events, &id, "crashed").await;
    assert_eq!(crashed["error"]["code"], "container_start_failed");
    assert!(
        crashed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Permission denied")
    );
}

#[tokio::test]
async fn an_engine_that_never_passes_its_health_check_times_out() {
    let rt = FakeContainerRuntime::new();
    let manifest =
        fake_engine_with(|m| m.replace("startup_timeout_s = 30", "startup_timeout_s = 1"));
    let s = setup_with(builder(&rt).engine_manifest(manifest), rt).await;
    s.rt.hold_loading();
    let mut events = s.svc.events().await;
    let id = s.start().await;

    let crashed = wait_state(&mut events, &id, "crashed").await;
    assert_eq!(crashed["error"]["code"], "health_check_timeout");
    assert!(s.rt.running_containers().is_empty());
}

#[tokio::test]
async fn a_profile_runs_as_at_most_one_instance() {
    let s = setup().await;
    let mut events = s.svc.events().await;
    let (id, _) = s.start_ready(&mut events).await;

    let resp = s
        .svc
        .post(
            "/api/instances",
            &json!({ "launch_profile_id": s.profile_id() }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 409);
    let err: Value = resp.json().await.unwrap();
    assert_eq!(err["error"]["code"], "already_running");
    assert!(err["error"]["message"].as_str().unwrap().contains(&id));

    // Once stopped, starting again creates a new Instance and keeps the
    // stopped one in the list (its log survives; ui-polish/02).
    s.svc
        .post(&format!("/api/instances/{id}/stop"), &json!({}))
        .await;
    wait_state(&mut events, &id, "stopped").await;
    let again = s.start().await;
    assert_ne!(again, id);
    let all: Value = s.svc.get_json("/api/instances").await;
    let mut ids: Vec<&str> = all["instances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    ids.sort();
    let mut expected = [id.as_str(), again.as_str()];
    expected.sort();
    assert_eq!(ids, expected);
}

#[tokio::test]
async fn starting_needs_the_build_to_still_be_installed() {
    let s = setup().await;
    // Uninstalling a Build a Launch Profile points at is allowed once the
    // warning is accepted (14) — and the Profile is left marked broken, so
    // the start is refused before the Build is even looked for.
    let resp = s
        .svc
        .delete("/api/engines/fake-engine/builds/vulkan/install?confirm=true")
        .await;
    assert!(resp.status().is_success());

    let resp = s
        .svc
        .post(
            "/api/instances",
            &json!({ "launch_profile_id": s.profile_id() }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 409);
    assert_eq!(
        resp.json::<Value>().await.unwrap()["error"]["code"],
        "profile_broken"
    );
    assert!(s.rt.containers().is_empty());
}

#[tokio::test]
async fn unknown_profiles_and_instances_are_404() {
    let s = setup().await;
    let resp = s
        .svc
        .post("/api/instances", &json!({ "launch_profile_id": "p-nope" }))
        .await;
    assert_eq!(resp.status().as_u16(), 404);
    assert_eq!(
        resp.json::<Value>().await.unwrap()["error"]["code"],
        "profile_not_found"
    );
    for path in ["/api/instances/i-nope", "/api/instances/i-nope/log"] {
        let resp = s.svc.get(path).await;
        assert_eq!(resp.status().as_u16(), 404, "{path}");
    }
}

#[tokio::test]
async fn containers_left_by_a_previous_run_are_removed_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    let rt = FakeContainerRuntime::new();
    let s = setup_with(builder(&rt).data_dir(dir.path()), rt.clone()).await;
    let mut events = s.svc.events().await;
    s.start_ready(&mut events).await;

    drop(events);
    drop(s); // the service dies; its container keeps running
    assert_eq!(rt.running_containers().len(), 1);

    let restarted = builder(&rt).data_dir(dir.path()).start().await;
    for _ in 0..100 {
        if rt.running_containers().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(rt.running_containers().is_empty());
    let all: Value = restarted.get_json("/api/instances").await;
    assert_eq!(all["instances"], json!([]));
}

#[tokio::test]
async fn a_service_that_never_ran_an_instance_does_not_look_for_leftovers() {
    let rt = FakeContainerRuntime::new();
    let _svc = builder(&rt).start().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !rt.calls()
            .iter()
            .any(|c| matches!(c, RuntimeCall::ListContainers(_))),
        "{:?}",
        rt.calls()
    );
}

#[tokio::test]
async fn the_cleanup_leaves_other_services_containers_alone() {
    let rt = FakeContainerRuntime::new();
    let s = setup_with(builder(&rt), rt.clone()).await;
    let mut events = s.svc.events().await;
    s.start_ready(&mut events).await;

    // A second service on the same Podman, with its own data dir.
    let _second = builder(&rt).start().await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(rt.running_containers().len(), 1);
}
