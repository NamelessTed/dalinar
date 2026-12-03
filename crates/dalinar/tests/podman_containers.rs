//! The real Container Runtime adapter's container calls (create/start,
//! logs, wait, stop, remove, list by label) against a small libpod-shaped
//! server on a Unix socket. Real Podman runs are in `instance_smoke.rs`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use dalinar::catalog::manifest::GpuStack;
use dalinar::containers::podman::Podman;
use dalinar::containers::{
    ContainerExit, ContainerOptions, ContainerRuntime, ContainerSpec, GpuAccess, GpuDevice,
    LogLine, LogSource, Mount, RuntimeErrorKind,
};
use futures_util::StreamExt;
use serde_json::{Value, json};

const ID: &str = "89d7b1167a0934c9c9b4b2ab967d01ec73316581da395c91980d89392c5b846f";

#[derive(Default)]
struct Libpod {
    /// HTTP status + body for `containers/create`.
    create: Option<(u16, Value)>,
    start_status: u16,
    /// The log body (already framed).
    log: Vec<u8>,
    exit_code: i32,
    oom_killed: bool,
    stop_status: u16,
    created: Vec<Value>,
    requests: Vec<String>,
}

type Shared = Arc<Mutex<Libpod>>;

struct Server {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    state: Shared,
    _task: tokio::task::JoinHandle<()>,
}

impl Server {
    fn podman(&self) -> Podman {
        Podman::with_socket(&self.socket)
    }

    fn requests(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }

    fn created(&self) -> Value {
        self.state
            .lock()
            .unwrap()
            .created
            .last()
            .cloned()
            .expect("a create request")
    }
}

async fn libpod(state: Libpod) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("podman.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let state: Shared = Arc::new(Mutex::new(Libpod {
        start_status: if state.start_status == 0 {
            204
        } else {
            state.start_status
        },
        stop_status: if state.stop_status == 0 {
            204
        } else {
            state.stop_status
        },
        ..state
    }));
    let c = "/v5.0.0/libpod/containers";
    let app = Router::new()
        .route(&format!("{c}/create"), post(create))
        .route(&format!("{c}/json"), get(list))
        .route(&format!("{c}/{{id}}/start"), post(start))
        .route(&format!("{c}/{{id}}/json"), get(inspect))
        .route(&format!("{c}/{{id}}/logs"), get(logs))
        .route(&format!("{c}/{{id}}/wait"), post(wait))
        .route(&format!("{c}/{{id}}/stop"), post(stop))
        .route(&format!("{c}/{{id}}"), delete(remove))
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

type Q = Query<BTreeMap<String, String>>;

async fn create(State(s): State<Shared>, body: String) -> Response {
    let mut s = s.lock().unwrap();
    s.requests.push("create".into());
    s.created.push(serde_json::from_str(&body).unwrap());
    let (status, reply) = s
        .create
        .clone()
        .unwrap_or((201, json!({ "Id": ID, "Warnings": null })));
    (StatusCode::from_u16(status).unwrap(), axum::Json(reply)).into_response()
}

async fn start(State(s): State<Shared>, Path(id): Path<String>) -> Response {
    let mut s = s.lock().unwrap();
    s.requests.push(format!("start {id}"));
    // Podman prefixes `RLIMIT_` to each `r_limits` type itself, so a type
    // that already has it reaches the OCI runtime doubled, and runc refuses
    // the container at start (Podman 6.2 + runc 1.5, 2026-11-26).
    let doubled = s.created.last().and_then(|b| {
        b["r_limits"]
            .as_array()?
            .iter()
            .filter_map(|r| r["type"].as_str())
            .find(|t| t.to_uppercase().starts_with("RLIMIT_"))
            .map(str::to_uppercase)
    });
    if let Some(t) = doubled {
        let message =
            format!("runc: runc create failed: wrong rlimit value: RLIMIT_{t}: OCI runtime error");
        let body = json!({ "cause": "OCI runtime error", "message": message, "response": 500 });
        return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(body)).into_response();
    }
    let status = StatusCode::from_u16(s.start_status).unwrap();
    if status.is_success() {
        status.into_response()
    } else {
        let body = json!({ "cause": "crun", "message": "crun: open /dev/dri/renderD129: No such file or directory", "response": 500 });
        (status, axum::Json(body)).into_response()
    }
}

async fn inspect(State(s): State<Shared>, Path(id): Path<String>) -> Response {
    let mut s = s.lock().unwrap();
    s.requests.push(format!("inspect {id}"));
    axum::Json(json!({
        "Id": ID,
        "State": { "Status": "running", "ExitCode": s.exit_code, "OOMKilled": s.oom_killed },
        "NetworkSettings": { "Ports": { "8080/tcp": [{ "HostIp": "127.0.0.1", "HostPort": "42027" }] } },
    }))
    .into_response()
}

async fn logs(State(s): State<Shared>, Path(id): Path<String>, Query(q): Q) -> Response {
    let mut s = s.lock().unwrap();
    s.requests.push(format!(
        "logs {id} follow={} stdout={} stderr={}",
        q["follow"], q["stdout"], q["stderr"]
    ));
    // Deliver in awkward pieces, as a network would.
    let log = s.log.clone();
    let chunks: Vec<Result<Vec<u8>, std::io::Error>> =
        log.chunks(5).map(|c| Ok(c.to_vec())).collect();
    Response::new(Body::from_stream(futures_util::stream::iter(chunks)))
}

async fn wait(State(s): State<Shared>, Path(id): Path<String>, RawQuery(q): RawQuery) -> Response {
    let mut s = s.lock().unwrap();
    s.requests
        .push(format!("wait {id} {}", q.unwrap_or_default()));
    s.exit_code.to_string().into_response()
}

async fn stop(State(s): State<Shared>, Path(id): Path<String>, Query(q): Q) -> Response {
    let mut s = s.lock().unwrap();
    s.requests
        .push(format!("stop {id} timeout={}", q["timeout"]));
    match s.stop_status {
        404 => (
            StatusCode::NOT_FOUND,
            axum::Json(json!({ "cause": "no such container", "message": format!("no container with name or ID \"{id}\" found: no such container"), "response": 404 })),
        )
            .into_response(),
        code => StatusCode::from_u16(code).unwrap().into_response(),
    }
}

async fn remove(State(s): State<Shared>, Path(id): Path<String>, Query(q): Q) -> Response {
    let mut s = s.lock().unwrap();
    s.requests
        .push(format!("remove {id} force={} v={}", q["force"], q["v"]));
    axum::Json(json!([{ "Id": id }])).into_response()
}

async fn list(State(s): State<Shared>, Query(q): Q) -> Response {
    let mut s = s.lock().unwrap();
    s.requests
        .push(format!("list all={} filters={}", q["all"], q["filters"]));
    axum::Json(json!([{ "Id": ID, "Names": ["dalinar-i-1"] }, { "Id": "other" }])).into_response()
}

fn spec(stack: GpuStack) -> ContainerSpec {
    ContainerSpec {
        name: "dalinar-i-1234".into(),
        image: "ghcr.io/ggml-org/llama.cpp:server-vulkan-b12679".into(),
        entrypoint: None,
        args: vec!["--model".into(), "/models/a/b.gguf".into()],
        env: BTreeMap::from([("A".into(), "1".into())]),
        gpu: GpuAccess {
            stack: Some(stack),
            devices: vec![GpuDevice {
                id: "0000:04:00.0".into(),
                render_node: "/dev/dri/renderD129".into(),
                render_minor: Some(129),
                unique_id: None,
            }],
        },
        mounts: vec![Mount {
            host_path: "/srv/models".into(),
            container_path: "/models".into(),
            read_only: true,
        }],
        port: Some(8080),
        labels: BTreeMap::from([("dalinar.instance".into(), "i-1234".into())]),
        options: ContainerOptions::default(),
    }
}

#[tokio::test]
async fn filesystems_mounted_inside_a_read_only_mount_are_read_only_too() {
    // SPEC-A-9: `ro` on a recursive bind covers only the top mount (checked
    // on Podman 6.2 + crun: a tmpfs under the Library stayed writable), and
    // Podman refuses `rro`. So each filesystem mounted below a read-only
    // mount gets its own read-only bind at the same place in the container.
    let server = libpod(Libpod::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mountinfo = dir.path().join("mountinfo");
    std::fs::write(
        &mountinfo,
        "22 1 0:21 / / rw - btrfs /dev/a rw\n\
         30 22 0:30 / /srv/models rw - ext4 /dev/b rw\n\
         31 30 0:31 / /srv/models/big\\040disk rw - ext4 /dev/c rw\n\
         32 31 0:32 / /srv/models/big\\040disk/more rw - tmpfs none rw\n\
         33 22 0:33 / /srv/models-old rw - ext4 /dev/d rw\n",
    )
    .unwrap();
    server
        .podman()
        .with_mountinfo(&mountinfo)
        .start_container(&spec(GpuStack::Vulkan))
        .await
        .unwrap();
    let bind = |src: &str, dst: &str| json!({ "type": "bind", "source": src, "destination": dst, "options": ["ro", "rbind"] });
    assert_eq!(
        server.created()["mounts"],
        json!([
            bind("/srv/models", "/models"),
            bind("/srv/models/big disk", "/models/big disk"),
            bind("/srv/models/big disk/more", "/models/big disk/more"),
        ])
    );
}

/// One multiplexed log frame.
fn frame(source: u8, text: &str) -> Vec<u8> {
    let mut f = vec![source, 0, 0, 0];
    f.extend_from_slice(&(text.len() as u32).to_be_bytes());
    f.extend_from_slice(text.as_bytes());
    f
}

#[tokio::test]
async fn a_container_gets_only_the_given_render_nodes_the_mounts_and_a_loopback_port() {
    let server = libpod(Libpod::default()).await;

    let started = server
        .podman()
        .start_container(&spec(GpuStack::Vulkan))
        .await
        .unwrap();

    assert_eq!(started.id, ID);
    assert_eq!(started.host_port, 42027);
    let body = server.created();
    assert_eq!(body["name"], "dalinar-i-1234");
    assert_eq!(
        body["image"],
        "ghcr.io/ggml-org/llama.cpp:server-vulkan-b12679"
    );
    assert!(
        body.get("entrypoint").is_none(),
        "keeps the image's entrypoint"
    );
    assert_eq!(body["command"], json!(["--model", "/models/a/b.gguf"]));
    assert_eq!(body["env"], json!({ "A": "1" }));
    // Vulkan: the one render node, and no /dev/kfd.
    assert_eq!(body["devices"], json!([{ "path": "/dev/dri/renderD129" }]));
    assert_eq!(
        body["mounts"],
        json!([{ "type": "bind", "source": "/srv/models", "destination": "/models", "options": ["ro", "rbind"] }])
    );
    assert_eq!(
        body["portmappings"],
        json!([{ "host_ip": "127.0.0.1", "container_port": 8080, "protocol": "tcp" }])
    );
    assert_eq!(body["annotations"]["run.oci.keep_original_groups"], "1");
    assert_eq!(body["labels"], json!({ "dalinar.instance": "i-1234" }));
    assert_eq!(body["log_configuration"]["driver"], "k8s-file");
    assert_eq!(
        server.requests(),
        ["create", &format!("start {ID}"), &format!("inspect {ID}")]
    );
}

/// A fake sysfs tree: `sys/class/drm/renderD<minor>/device/vendor` for each
/// render node and the KFD topology (`sys/class/kfd/kfd/topology/nodes`),
/// node 0 being the CPU. `gpus` are (render minor, vendor, KFD `unique_id`),
/// in KFD node order; a non-AMD node gets no KFD node.
fn fake_sysfs(gpus: &[(u32, &str, u64)]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let write = |rel: String, text: String| {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let nodes = "sys/class/kfd/kfd/topology/nodes";
    write(
        format!("{nodes}/0/properties"),
        "cpu_cores_count 16\nsimd_count 0\ndrm_render_minor 0\n".into(),
    );
    let mut k = 0;
    for &(minor, vendor, unique_id) in gpus {
        write(
            format!("sys/class/drm/renderD{minor}/device/vendor"),
            format!("{vendor}\n"),
        );
        if vendor == "0x1002" {
            k += 1;
            let uid = if unique_id == 0 {
                String::new()
            } else {
                format!("unique_id {unique_id}\n")
            };
            write(
                format!("{nodes}/{k}/properties"),
                format!("cpu_cores_count 0\nsimd_count 64\ndrm_render_minor {minor}\n{uid}"),
            );
        }
    }
    root
}

/// The desktop Host: the RX 9060 XT (`renderD128`, KFD `unique_id`
/// 12230068713968684094 = 0xa9b9eeb29ab8cc3e) and the Radeon 610M iGPU
/// (`renderD129`, no `unique_id`), as read on 2026-11-26.
fn desktop_sysfs() -> tempfile::TempDir {
    fake_sysfs(&[(128, "0x1002", 12230068713968684094), (129, "0x1002", 0)])
}

fn rx9060xt() -> GpuDevice {
    GpuDevice {
        id: "0000:03:00.0".into(),
        render_node: "/dev/dri/renderD128".into(),
        render_minor: Some(128),
        unique_id: Some(0xa9b9_eeb2_9ab8_cc3e),
    }
}

fn radeon_610m() -> GpuDevice {
    GpuDevice {
        id: "0000:6d:00.0".into(),
        render_node: "/dev/dri/renderD129".into(),
        render_minor: Some(129),
        unique_id: None,
    }
}

/// A ROCm spec on a Device ROCm can actually use (the 9060 XT), plus the
/// fake desktop sysfs it is read from: for tests about everything except
/// GPU passthrough, so they don't depend on the Host's own KFD topology.
fn rocm_spec_on_a_usable_device() -> (ContainerSpec, tempfile::TempDir) {
    let mut s = spec(GpuStack::Rocm);
    s.gpu.devices = vec![rx9060xt()];
    (s, desktop_sysfs())
}

/// ROCm walks the whole KFD topology and finds no GPU unless the render
/// node of every GPU there is in the container (ticket 40: with only the
/// 9060 XT's node, ROCm said "no ROCm-capable device is detected"). So a
/// ROCm Build gets `/dev/kfd` and every AMD render node, and
/// `ROCR_VISIBLE_DEVICES` names the chosen Device by its GPU UUID.
#[tokio::test]
async fn a_rocm_container_gets_every_amd_render_node_and_sees_only_the_chosen_device() {
    let server = libpod(Libpod::default()).await;
    let sysfs = desktop_sysfs();
    let mut s = spec(GpuStack::Rocm);
    s.gpu.devices = vec![rx9060xt()];
    server
        .podman()
        .with_sysfs_root(sysfs.path())
        .start_container(&s)
        .await
        .unwrap();
    let body = server.created();
    assert_eq!(
        body["devices"],
        json!([
            { "path": "/dev/dri/renderD128" },
            { "path": "/dev/dri/renderD129" },
            { "path": "/dev/kfd" },
        ])
    );
    assert_eq!(
        body["env"],
        json!({ "A": "1", "ROCR_VISIBLE_DEVICES": "GPU-a9b9eeb29ab8cc3e" })
    );
}

/// 2x R9700 with one chosen (and an NVIDIA card, which ROCm never sees):
/// both AMD nodes are passed, only the chosen card is visible. A Build's
/// own `ROCR_VISIBLE_DEVICES` can't widen that.
#[tokio::test]
async fn a_rocm_container_on_one_of_two_cards_sees_only_that_card() {
    let server = libpod(Libpod::default()).await;
    let sysfs = fake_sysfs(&[
        (128, "0x1002", 0x1111_2222_3333_4444),
        (129, "0x1002", 0x0abc),
        (130, "0x10de", 0),
    ]);
    let mut s = spec(GpuStack::Rocm);
    s.env.insert("ROCR_VISIBLE_DEVICES".into(), "0,1".into());
    s.gpu.devices = vec![GpuDevice {
        id: "0000:04:00.0".into(),
        render_node: "/dev/dri/renderD129".into(),
        // Carried values mirror this test's fake tree (node 129, `unique_id 0x0abc`).
        render_minor: Some(129),
        unique_id: Some(0x0abc),
    }];
    server
        .podman()
        .with_sysfs_root(sysfs.path())
        .start_container(&s)
        .await
        .unwrap();
    let body = server.created();
    assert_eq!(
        body["devices"],
        json!([
            { "path": "/dev/dri/renderD129" },
            { "path": "/dev/dri/renderD128" },
            { "path": "/dev/kfd" },
        ])
    );
    // ROCm writes the UUID as 16 hex digits.
    assert_eq!(body["env"]["ROCR_VISIBLE_DEVICES"], "GPU-0000000000000abc");
}

/// `ROCR_VISIBLE_DEVICES` takes indices or `GPU-<uuid>` and nothing else
/// (43), and an index shifts whenever a node is hidden — the failure mode
/// ticket 40 exists to kill. A Device with no KFD `unique_id` (the 610M
/// iGPU) therefore has no stable name, so ROCm refuses it rather than
/// name it `1`.
#[tokio::test]
async fn a_rocm_device_without_a_kfd_unique_id_is_refused_not_named_by_index() {
    let server = libpod(Libpod::default()).await;
    let sysfs = desktop_sysfs();
    let mut s = spec(GpuStack::Rocm);
    s.gpu.devices = vec![radeon_610m(), rx9060xt()];
    let err = server
        .podman()
        .with_sysfs_root(sysfs.path())
        .start_container(&s)
        .await
        .unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::Failed);
    assert!(err.message.contains("0000:6d:00.0"), "{err}");
    assert!(err.message.contains("unique_id"), "{err}");
    assert!(server.requests().is_empty(), "{:?}", server.requests());
}

/// The list keeps the Profile's order, which is the order ROCm numbers the
/// GPUs (`ROCm0` first), and every entry is a UUID: never an index, never
/// a mix of the two forms (43).
#[tokio::test]
async fn the_rocm_visible_list_is_all_uuids_in_the_profile_order() {
    let server = libpod(Libpod::default()).await;
    let sysfs = fake_sysfs(&[
        (128, "0x1002", 0xa9b9_eeb2_9ab8_cc3e),
        (129, "0x1002", 0x0abc),
    ]);
    let mut s = spec(GpuStack::Rocm);
    s.gpu.devices = vec![radeon_610m(), rx9060xt()];
    server
        .podman()
        .with_sysfs_root(sysfs.path())
        .start_container(&s)
        .await
        .unwrap();
    let body = server.created();
    assert_eq!(
        body["devices"],
        json!([
            { "path": "/dev/dri/renderD129" },
            { "path": "/dev/dri/renderD128" },
            { "path": "/dev/kfd" },
        ])
    );
    assert_eq!(
        body["env"]["ROCR_VISIBLE_DEVICES"],
        "GPU-0000000000000abc,GPU-a9b9eeb29ab8cc3e"
    );
}

/// A ROCm Build with no chosen Device must still get
/// `ROCR_VISIBLE_DEVICES` (43): there is no start where the variable is
/// unset, so an Engine's "use every visible GPU" can never pick one up.
/// With nothing chosen the list is empty, which hides every GPU.
#[tokio::test]
async fn a_rocm_container_with_no_chosen_device_still_gets_rocr_visible_devices() {
    let server = libpod(Libpod::default()).await;
    let sysfs = desktop_sysfs();
    let mut s = spec(GpuStack::Rocm);
    s.gpu.devices = vec![];
    s.env.insert("ROCR_VISIBLE_DEVICES".into(), "0,1".into());
    server
        .podman()
        .with_sysfs_root(sysfs.path())
        .start_container(&s)
        .await
        .unwrap();
    let body = server.created();
    assert_eq!(body["devices"], json!([{ "path": "/dev/kfd" }]));
    assert_eq!(body["env"]["ROCR_VISIBLE_DEVICES"], "");
}

/// A Device the KFD topology doesn't list can't be picked for ROCm, and
/// starting without the pick would hand the Engine every GPU: refused,
/// nothing created.
#[tokio::test]
async fn a_rocm_device_missing_from_the_kfd_topology_is_refused() {
    let server = libpod(Libpod::default()).await;
    let sysfs = fake_sysfs(&[(128, "0x1002", 7)]);
    let mut s = spec(GpuStack::Rocm);
    s.gpu.devices = vec![radeon_610m()];
    let err = server
        .podman()
        .with_sysfs_root(sysfs.path())
        .start_container(&s)
        .await
        .unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::Failed);
    assert!(err.message.contains("0000:6d:00.0"), "{err}");
    assert!(err.message.contains("renderD129"), "{err}");
    assert!(server.requests().is_empty(), "{:?}", server.requests());
}

/// Several Devices (10): every chosen render node, nothing else, and no
/// user-namespace override (container root is the service's own user, so
/// the Engine's GPU memory accounting stays readable; see ARCHITECTURE).
#[tokio::test]
async fn a_container_on_several_devices_gets_exactly_their_render_nodes() {
    let server = libpod(Libpod::default()).await;
    let mut s = spec(GpuStack::Vulkan);
    s.gpu.devices = vec![
        GpuDevice {
            id: "0000:6d:00.0".into(),
            render_node: "/dev/dri/renderD129".into(),
            // Carried values mirror this test's fake tree (node 129, no `unique_id`).
            render_minor: Some(129),
            unique_id: None,
        },
        GpuDevice {
            id: "0000:03:00.0".into(),
            render_node: "/dev/dri/renderD128".into(),
            // Carried values mirror this test's fake tree (node 128, `unique_id 1`).
            render_minor: Some(128),
            unique_id: Some(1),
        },
    ];
    // A Host with a third AMD GPU: Vulkan still gets only the chosen two
    // (llama.cpp Vulkan sees its one GPU with only that node, ticket 40).
    let sysfs = fake_sysfs(&[(128, "0x1002", 1), (129, "0x1002", 0), (130, "0x1002", 2)]);
    server
        .podman()
        .with_sysfs_root(sysfs.path())
        .start_container(&s)
        .await
        .unwrap();
    let body = server.created();
    assert_eq!(
        body["devices"],
        json!([{ "path": "/dev/dri/renderD129" }, { "path": "/dev/dri/renderD128" }])
    );
    assert_eq!(body["env"], json!({ "A": "1" }), "no ROCm variables");
    assert_eq!(body.get("userns"), None);
}

/// The Container Runtime parses no sysfs of its own (51 box 2): the host-wide
/// AMD node list is the Device Probe's read, rooted by `with_sysfs_root`. The
/// wire equals what the Probe reports — the chosen one first, then the rest
/// by minor (ARCHITECTURE "ROCm Devices (40)") — including a node the
/// Launch Profile never chose (130), which ROCm walks too.
#[tokio::test]
async fn the_host_wide_amd_list_arrives_from_the_device_probe_not_a_sysfs_walk_of_the_runtoms_own()
{
    use dalinar::devices::sysfs::SysfsDeviceProbe;
    let server = libpod(Libpod::default()).await;
    let sysfs = fake_sysfs(&[
        (128, "0x1002", 0xa9b9_eeb2_9ab8_cc3e),
        (129, "0x1002", 0),
        (130, "0x1002", 0x5eed),
    ]);
    // The supplier: the Device Probe's host-wide read over the same root.
    let probe = SysfsDeviceProbe::with_root(sysfs.path());
    let host_wide = probe.amd_topology();
    assert_eq!(host_wide.amd_minors, [128, 129, 130]);
    assert_eq!(
        host_wide
            .gpus
            .iter()
            .map(|gpu| (gpu.render_minor, gpu.unique_id))
            .collect::<Vec<_>>(),
        [
            (Some(128), Some(0xa9b9_eeb2_9ab8_cc3e)),
            (Some(129), None),
            (Some(130), Some(0x5eed)),
        ]
    );
    // The same root drives the wire through the documented seam — the
    // chosen one first, then the rest by minor, nothing the runtime
    // walked for itself.
    let mut s = spec(GpuStack::Rocm);
    s.gpu.devices = vec![rx9060xt()];
    server
        .podman()
        .with_sysfs_root(sysfs.path())
        .start_container(&s)
        .await
        .unwrap();
    let body = server.created();
    assert_eq!(
        body["devices"],
        json!([
            { "path": "/dev/dri/renderD128" },
            { "path": "/dev/dri/renderD129" },
            { "path": "/dev/dri/renderD130" },
            { "path": "/dev/kfd" },
        ])
    );
    assert_eq!(
        body["env"],
        json!({ "A": "1", "ROCR_VISIBLE_DEVICES": "GPU-a9b9eeb29ab8cc3e" })
    );
}

/// What an Engine's upstream run command adds (Radiance, 28): `--init`,
/// `--security-opt seccomp=unconfined`, `--ulimit memlock=-1` and a longer
/// stop timeout. None of it is sent unless the manifest asks.
#[tokio::test]
async fn container_options_from_the_manifest_are_sent_only_when_asked() {
    let server = libpod(Libpod::default()).await;
    let (s, sysfs) = rocm_spec_on_a_usable_device();
    server
        .podman()
        .with_sysfs_root(sysfs.path())
        .start_container(&s)
        .await
        .unwrap();
    let plain = server.created();
    assert_eq!(plain.get("init"), None);
    assert_eq!(plain.get("seccomp_profile_path"), None);
    assert_eq!(plain.get("r_limits"), None);
    assert_eq!(plain.get("shm_size"), None);
    assert_eq!(plain["stop_timeout"], 10);

    let server = libpod(Libpod::default()).await;
    let (mut s, sysfs) = rocm_spec_on_a_usable_device();
    s.options = ContainerOptions {
        init: true,
        unconfined_seccomp: true,
        unlimited_memlock: true,
        stop_grace: Some(Duration::from_secs(60)),
        shm_size_bytes: Some(8 << 30),
    };
    server
        .podman()
        .with_sysfs_root(sysfs.path())
        .start_container(&s)
        .await
        .unwrap();
    let body = server.created();
    assert_eq!(body["init"], true);
    assert_eq!(body["seccomp_profile_path"], "unconfined");
    // `--ulimit memlock=-1`: Podman's own name for the limit (it adds the
    // `RLIMIT_` prefix), and -1 as the largest value.
    assert_eq!(
        body["r_limits"],
        json!([{ "type": "memlock", "hard": u64::MAX, "soft": u64::MAX }])
    );
    assert_eq!(body["stop_timeout"], 60);
    // `--shm-size 8g` (SPEC-C-4).
    assert_eq!(body["shm_size"], 8u64 << 30);
}

/// A one-off job (a conversion, 28) publishes no port.
#[tokio::test]
async fn a_container_without_a_port_publishes_none() {
    let server = libpod(Libpod::default()).await;
    let (mut s, sysfs) = rocm_spec_on_a_usable_device();
    s.port = None;
    let started = server
        .podman()
        .with_sysfs_root(sysfs.path())
        .start_container(&s)
        .await
        .unwrap();
    assert_eq!(server.created().get("portmappings"), None);
    assert_eq!(started.host_port, 0);
}

#[tokio::test]
async fn an_entrypoint_override_is_sent() {
    let server = libpod(Libpod::default()).await;
    let (mut s, sysfs) = rocm_spec_on_a_usable_device();
    s.entrypoint = Some(vec!["/opt/engine/server".into()]);
    server
        .podman()
        .with_sysfs_root(sysfs.path())
        .start_container(&s)
        .await
        .unwrap();
    assert_eq!(
        server.created()["entrypoint"],
        json!(["/opt/engine/server"])
    );
}

#[tokio::test]
async fn an_image_that_is_not_stored_is_not_found() {
    let server = libpod(Libpod {
        create: Some((
            404,
            json!({ "cause": "image not known", "message": "ghcr.io/x: image not known", "response": 404 }),
        )),
        ..Default::default()
    })
    .await;
    let err = server
        .podman()
        .start_container(&spec(GpuStack::Vulkan))
        .await
        .unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::NotFound);
    assert!(err.message.contains("image not known"), "{err}");
}

#[tokio::test]
async fn a_container_that_fails_to_start_is_removed_again() {
    let server = libpod(Libpod {
        start_status: 500,
        ..Default::default()
    })
    .await;
    let err = server
        .podman()
        .start_container(&spec(GpuStack::Vulkan))
        .await
        .unwrap_err();
    assert!(err.message.contains("renderD129"), "{err}");
    assert!(
        server
            .requests()
            .contains(&format!("remove {ID} force=true v=true"))
    );
}

#[tokio::test]
async fn the_log_is_followed_and_split_into_lines_per_source() {
    let mut log = frame(1, "loading model\nmodel loa");
    log.extend(frame(2, "warning: low VRAM\n"));
    log.extend(frame(1, "ded\nlistening"));
    let server = libpod(Libpod {
        log,
        ..Default::default()
    })
    .await;

    let lines: Vec<LogLine> = server
        .podman()
        .container_logs(ID)
        .await
        .unwrap()
        .collect()
        .await;

    let out = |t: &str| LogLine {
        source: LogSource::Stdout,
        text: t.into(),
    };
    assert_eq!(
        lines,
        [
            out("loading model"),
            LogLine {
                source: LogSource::Stderr,
                text: "warning: low VRAM".into(),
            },
            out("model loaded"),
            out("listening"), // unterminated last line still arrives
        ]
    );
    assert_eq!(
        server.requests(),
        [format!("logs {ID} follow=true stdout=true stderr=true")]
    );
}

#[tokio::test]
async fn waiting_reports_the_exit_code_and_an_oom_kill() {
    let server = libpod(Libpod {
        exit_code: 137,
        oom_killed: true,
        ..Default::default()
    })
    .await;
    let exit = server.podman().wait_container(ID).await.unwrap();
    assert_eq!(
        exit,
        ContainerExit {
            code: 137,
            oom_killed: true
        }
    );
    assert_eq!(
        server.requests()[0],
        format!("wait {ID} condition=stopped&condition=exited")
    );
}

#[tokio::test]
async fn stopping_and_removing() {
    let server = libpod(Libpod::default()).await;
    let podman = server.podman();
    podman
        .stop_container(ID, Duration::from_secs(10))
        .await
        .unwrap();
    podman.remove_container(ID).await.unwrap();
    assert_eq!(
        server.requests(),
        [
            format!("stop {ID} timeout=10"),
            format!("remove {ID} force=true v=true")
        ]
    );

    // Already stopped (304) is fine; gone (404) is NotFound.
    server.state.lock().unwrap().stop_status = 304;
    podman
        .stop_container(ID, Duration::from_secs(1))
        .await
        .unwrap();
    server.state.lock().unwrap().stop_status = 404;
    let err = podman
        .stop_container(ID, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::NotFound);
}

#[tokio::test]
async fn a_stop_without_grace_kills_at_once() {
    let server = libpod(Libpod::default()).await;
    server
        .podman()
        .stop_container(ID, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(server.requests(), [format!("stop {ID} timeout=0")]);
}

#[tokio::test]
async fn containers_are_found_by_label() {
    let server = libpod(Libpod::default()).await;
    let ids = server
        .podman()
        .containers_labelled("dalinar.owner", "/data/dalinar")
        .await
        .unwrap();
    assert_eq!(ids, [ID, "other"]);
    assert_eq!(
        server.requests(),
        [r#"list all=true filters={"label":["dalinar.owner=/data/dalinar"]}"#]
    );
}

// ---- Real Podman (opt-in) ----

/// busybox 1.37 by its multi-arch index digest (~2 MB).
const SMOKE_IMAGE: &str = "docker.io/library/busybox:1.37@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";

/// The Strata/Radiance start failure (2026-11-26): with runc, a
/// `RLIMIT_MEMLOCK` type became `RLIMIT_RLIMIT_MEMLOCK` and no container
/// started. A container asking for unlimited locked memory must start and
/// see it (`cargo test -p dalinar --test podman_containers real_podman
/// -- --ignored --nocapture`).
#[tokio::test]
#[ignore = "needs real Podman (pulls busybox, ~2 MB, if missing)"]
async fn real_podman_gives_a_container_unlimited_locked_memory() {
    let runtime = std::process::Command::new("podman")
        .args(["info", "--format", "{{.Host.OCIRuntime.Name}}"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default();
    println!("OCI runtime: {runtime}");
    // Lower this process's soft limit to 64 KiB (the hard limit stays), so
    // the private Podman service and its containers start from a cap and
    // only the requested `memlock=-1` can lift it.
    let lowered = std::process::Command::new("prlimit")
        .args([
            format!("--pid={}", std::process::id()),
            "--memlock=65536:".into(),
        ])
        .status()
        .expect("prlimit (util-linux)");
    assert!(lowered.success());
    let podman = Podman::new();
    if let Some(cap) = podman.locked_memory_limit() {
        panic!(
            "this process may lock only {cap} bytes, so no container can get unlimited \
             locked memory; run the test from a shell with `ulimit -Hl unlimited`"
        );
    }
    if podman.image(SMOKE_IMAGE).await.unwrap().is_none() {
        podman.pull_image(SMOKE_IMAGE, &|_| {}).await.expect("pull");
    }
    let run = async |unlimited_memlock: bool| {
        let spec = memlock_probe(unlimited_memlock);
        let started = podman
            .start_container(&spec)
            .await
            .expect("the container starts");
        let lines: Vec<String> = podman
            .container_logs(&started.id)
            .await
            .unwrap()
            .map(|l| l.text)
            .collect()
            .await;
        let exit = podman.wait_container(&started.id).await.unwrap();
        podman.remove_container(&started.id).await.unwrap();
        println!("{runtime}, unlimited_memlock={unlimited_memlock}: exit {exit:?}, log {lines:?}");
        assert_eq!(exit.code, 0);
        lines
    };
    assert_eq!(
        run(false).await,
        ["memlock=64"],
        "the control run keeps the cap"
    );
    assert_eq!(run(true).await, ["memlock=unlimited"]);
}

/// A busybox container that prints its locked-memory limit (KiB).
fn memlock_probe(unlimited_memlock: bool) -> ContainerSpec {
    ContainerSpec {
        name: format!(
            "dalinar-memlock-smoke-{}-{unlimited_memlock}",
            std::process::id()
        ),
        image: SMOKE_IMAGE.into(),
        entrypoint: Some(vec!["sh".into(), "-c".into()]),
        args: vec!["echo memlock=$(ulimit -l)".into()],
        env: BTreeMap::new(),
        gpu: GpuAccess {
            stack: None,
            devices: vec![],
        },
        mounts: vec![],
        port: None,
        labels: BTreeMap::from([("dalinar.smoke".into(), "memlock".into())]),
        options: ContainerOptions {
            unlimited_memlock,
            ..ContainerOptions::default()
        },
    }
}

/// The installed Strata image and the llama.cpp ROCm image (both pulled on
/// the desktop Host; this test never pulls them).
const STRATA_IMAGE: &str = "ghcr.io/niko1221/strata:0.2.22-rocm-gfx120x";
/// The inkling shape engine's path inside the 0.2.21 image (engine 0.1.67);
/// re-check the version segment before a real run on 0.2.22.
const STRATA_INKLING: &str =
    "/opt/strata/components/shapes/inkling2/engine/0.1.67-linux-x86_64-hip-rx9070/strata-inkling";
const LLAMA_ROCM_IMAGE: &str = "ghcr.io/ggml-org/llama.cpp:server-rocm-b12808";

/// Ticket 40 on the desktop Host (RX 9060 XT + Radeon 610M), real Podman:
/// a ROCm container the adapter starts for the 9060 XT alone passes
/// Strata Inkling's ROCm self-check (with only the 9060 XT's render node it
/// said "no ROCm-capable device is detected") and `rocminfo` lists exactly
/// one GPU, the 9060 XT. Still the check for 43 (UUID-only
/// `ROCR_VISIBLE_DEVICES`): the 9060 XT has a KFD `unique_id`, so its token
/// is unchanged and this is what proves the UUID form alone works. Run with
/// `DALINAR_REAL_GPU=1 cargo test -p dalinar --test podman_containers
/// real_rocm -- --ignored --nocapture` while the GPU is free.
#[tokio::test]
#[ignore = "real GPU: ROCm containers on the Host's RX 9060 XT (DALINAR_REAL_GPU=1)"]
async fn real_rocm_container_sees_exactly_the_chosen_gpu() {
    use dalinar::devices::DeviceProbe;
    use dalinar::devices::sysfs::SysfsDeviceProbe;
    if std::env::var("DALINAR_REAL_GPU").as_deref() != Ok("1") {
        eprintln!("skipped: set DALINAR_REAL_GPU=1");
        return;
    }
    let host = SysfsDeviceProbe::default().snapshot().unwrap();
    let gpu = host
        .devices
        .iter()
        .find(|d| d.id == "0000:03:00.0")
        .expect("the RX 9060 XT at 0000:03:00.0");
    assert!(
        gpu.vram_used_bytes < 2 << 30,
        "the GPU is busy ({} bytes of VRAM in use)",
        gpu.vram_used_bytes
    );
    let node = gpu.render_node.clone().expect("a render node");
    let device = GpuDevice {
        id: gpu.id.clone(),
        // Carried from the real Probe's Device, not re-derived here.
        render_minor: node.split("renderD").nth(1).and_then(|m| m.parse().ok()),
        render_node: node.into(),
        unique_id: gpu.unique_id,
    };
    let podman = Podman::new();
    let run = async |image: &str, entrypoint: Vec<String>, args: Vec<String>| {
        let spec = ContainerSpec {
            name: format!("dalinar-rocm-smoke-{}", std::process::id()),
            image: image.into(),
            entrypoint: Some(entrypoint),
            args,
            env: BTreeMap::new(),
            gpu: GpuAccess {
                stack: Some(GpuStack::Rocm),
                devices: vec![device.clone()],
            },
            mounts: vec![],
            port: None,
            labels: BTreeMap::from([("dalinar.smoke".into(), "rocm".into())]),
            options: ContainerOptions::default(),
        };
        let started = podman.start_container(&spec).await.expect("starts");
        let lines: Vec<String> = podman
            .container_logs(&started.id)
            .await
            .unwrap()
            .map(|l| l.text)
            .collect()
            .await;
        let exit = podman.wait_container(&started.id).await.unwrap();
        podman.remove_container(&started.id).await.unwrap();
        println!("{image}: exit {exit:?}");
        for l in &lines {
            println!("  {l}");
        }
        lines
    };
    let selfcheck = run(
        STRATA_IMAGE,
        vec![STRATA_INKLING.into()],
        vec!["--selfcheck".into()],
    )
    .await;
    assert!(
        selfcheck.iter().any(|l| l.starts_with("[selfcheck] PASS")),
        "{selfcheck:?}"
    );
    let info = run(
        LLAMA_ROCM_IMAGE,
        vec!["sh".into(), "-c".into()],
        vec!["rocminfo | grep -E 'Uuid: +GPU-'".into()],
    )
    .await;
    let uuids: Vec<&str> = info
        .iter()
        .filter_map(|l| l.split_whitespace().nth(1))
        .collect();
    assert_eq!(uuids, ["GPU-a9b9eeb29ab8cc3e"], "exactly the 9060 XT");
}
