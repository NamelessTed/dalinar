//! SPEC-C-16 (27): the `Mainline_Support` copies of the Inkling quants are
//! byte-identical to the root files (same LFS oid), so the Library's sha256
//! dedupe refuses them as already present and the Family shows ONE Model
//! on disk. The Engine Manifest still lists them as separate Models — they
//! are separate *offers* (own id, own `save_as` name, runnable on mainline
//! llama.cpp) that fold into the root Model when downloaded.

use dalinar_testkit::TestHarness;
use dalinar_testkit::fakes::model_source::sample_source;
use serde_json::{Value, json};

#[tokio::test]
async fn a_mainline_copy_folds_into_the_root_model() {
    let svc = TestHarness::builder()
        .fake_engine()
        .model_source(sample_source())
        .start()
        .await;
    // The catalog offers the mainline copy as its own Model of the Family.
    let detail: Value = svc.get_json("/api/engines/unsloth").await;
    let paired: Vec<String> = detail["paired_models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        paired.iter().any(|x| x == "inkling-2-mini-ud-q4-k-xl"),
        "{paired:?}"
    );
    assert!(
        paired
            .iter()
            .any(|x| x == "inkling-2-mini-mainline-ud-q4-k-xl"),
        "{paired:?}"
    );

    let root = download_paired(
        &svc,
        json!({
            "engine_id": "unsloth",
            "paired_model_id": "inkling-2-mini-ud-q4-k-xl",
        }),
    )
    .await;
    assert_eq!(root["state"], "completed", "{root:#}");
    let root_model = root["model_id"].as_str().unwrap().to_owned();

    // The copy is byte-identical, so the queue refuses it as already in
    // the Library, naming the Model that is already there.
    let resp = svc
        .post(
            "/api/downloads",
            &json!({
                "engine_id": "unsloth",
                "paired_model_id": "inkling-2-mini-mainline-ud-q4-k-xl",
            }),
        )
        .await;
    assert_eq!(resp.status().as_u16(), 409, "the copy is the same bytes");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "already_in_library", "{body:#}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains(&root_model),
        "{body:#} names {root_model}",
    );

    // One Model on disk in the Family, not two.
    let lib: Value = svc.get_json("/api/library").await;
    let families = lib["families"].as_array().unwrap();
    let in_family = families
        .iter()
        .filter(|f| f["id"] == "Inkling-2-Mini")
        .flat_map(|f| f["models"].as_array().unwrap().iter().cloned())
        .collect::<Vec<Value>>();
    assert_eq!(in_family.len(), 1, "{lib:#}");
    assert_eq!(in_family[0]["id"].as_str().unwrap(), root_model);
}

/// `POST /api/downloads` for a Paired Model and wait for it to finish.
async fn download_paired(svc: &TestHarness, body: Value) -> Value {
    let mut events = svc.events().await;
    let resp = svc.post("/api/downloads", &body).await;
    assert_eq!(resp.status().as_u16(), 202, "POST /api/downloads");
    let started: Value = resp.json().await.unwrap();
    let id = started["id"].as_str().unwrap().to_owned();
    loop {
        let all = events.next_of("downloads").await;
        let Some(d) = all["downloads"]
            .as_array()
            .and_then(|ds| ds.iter().find(|d| d["id"] == id))
        else {
            continue;
        };
        if d["state"] == "completed" || d["state"] == "failed" {
            return d.clone();
        }
    }
}
