//! Which service address the shell wraps.

use dalinar_shell::service::base_url_from;

#[test]
fn shell_wraps_the_service_on_its_loopback_port() {
    assert_eq!(
        base_url_from(&|key| std::env::var(key).ok()),
        "http://127.0.0.1:8400"
    );
    assert_eq!(
        base_url_from(&|key| {
            if key == "DALINAR_SHELL_URL" {
                Some("http://127.0.0.1:8410".to_owned())
            } else {
                None
            }
        }),
        "http://127.0.0.1:8410"
    );
}
