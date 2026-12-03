//! The design mockup is a static reference, not rendered by the service,
//! but it should still describe v1 (ticket 58): PolyStrata was dropped from
//! the Catalog (ticket 26, ADR-0004), so the dashboard mockup must not show
//! it, and the Engine id it uses in its place must be a real bundled one.

use std::path::Path;

#[test]
fn mockup_dashboard_does_not_show_polystrata() {
    let html = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/design/mockup-dashboard.html"),
    )
    .unwrap();
    assert!(
        !html.to_ascii_lowercase().contains("polystrata"),
        "the mockup still shows PolyStrata, which is out of v1"
    );
}

#[test]
fn mockup_dashboards_engine_rows_name_bundled_engines() {
    let html = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/design/mockup-dashboard.html"),
    )
    .unwrap();
    let engines_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("engines");
    let bundled: Vec<String> = std::fs::read_dir(&engines_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            e.path()
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
        })
        .collect();
    // Only the Instances table carries `<model>@<engine>` tags; the Google
    // Fonts stylesheet link also has `@`s (`wght@500`), so scope the scan to
    // the table or that line is mistaken for an Engine reference.
    let table_start = html.find("<table>").expect("mockup has an Instances table");
    let table_end = html[table_start..]
        .find("</table>")
        .map(|i| table_start + i)
        .expect("Instances table is closed");
    let table = &html[table_start..table_end];
    let mut any = false;
    for cap in table.split('@').skip(1) {
        let engine: String = cap
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '.')
            .collect();
        if engine.is_empty() {
            continue;
        }
        any = true;
        let normalize = |s: &str| {
            s.chars()
                .filter(char::is_ascii_alphanumeric)
                .collect::<String>()
        };
        let tag = normalize(&engine);
        assert!(
            bundled.iter().any(|b| tag.starts_with(&normalize(b))),
            "mockup references engine `{engine}` which is not a bundled manifest ({bundled:?})"
        );
    }
    assert!(
        any,
        "expected at least one `<model>@<engine>` tag in the mockup"
    );
}
