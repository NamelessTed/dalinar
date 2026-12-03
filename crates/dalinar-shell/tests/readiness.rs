//! Ticket 37: which page the window opens on when nothing answers at the
//! service address, and where that same window goes when a service comes
//! up after the checks began. No desktop session is needed: the rules
//! take the address and the clock, so a fake address, the test service
//! and a test clock answer them.

use std::net::TcpListener;
use std::time::Duration;

use dalinar_shell::readiness;
use dalinar_shell::readiness::Check;
use dalinar_testkit::TestHarness;

/// Milliseconds, for the clock a test hands the readiness rules.
fn ms(count: u64) -> Duration {
    Duration::from_millis(count)
}

/// A loopback port no service will ever use: bound for its number and
/// released right away, so a GET there is refused.
fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The address the checks ask, for `port`.
fn base_for(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

#[test]
fn the_page_names_the_service_the_checks_how_to_start_it_and_retry() {
    // The page is bundled in the shell, so it shows with no service
    // running to serve anything: it has to stand on its own words.
    let page = readiness::SERVICE_DOWN_HTML;
    assert!(
        page.contains("The Dalinar service isn't running"),
        "the page says the service isn't running"
    );
    assert!(
        page.contains("systemctl --user status dalinar.service"),
        "the page gives the status check"
    );
    assert!(
        page.contains("journalctl --user -u dalinar.service -b"),
        "the page gives the log check",
    );
    assert!(
        page.contains("systemctl --user start dalinar.service"),
        "the page says how to start it",
    );
    assert!(page.contains("Retry"), "the page has a Retry button");
    assert!(
        page.contains("never starts"),
        "the page says the shell does not start the service"
    );
}

#[test]
fn the_shell_serves_its_own_pages_under_the_registered_scheme() {
    // The page and its Retry target come from the shell, not from the
    // service: with the service down there is nothing else to serve them.
    let down = readiness::page_at("/service-down");
    assert!(down.0, "the readiness page is served");
    assert!(
        down.1.contains("The Dalinar service isn't running"),
        "with the words of the page"
    );

    let retry = readiness::page_at("/retry");
    assert!(retry.0, "Retry has a page to reload");

    let other = readiness::page_at("/elsewhere");
    assert!(!other.0, "and nothing else under the scheme");
}

#[tokio::test]
async fn nothing_listening_opens_the_not_running_page_within_the_budget() {
    // A fake base URL: a port with nothing bound to it.
    let base = base_for(free_port());
    let check = Check::quick(&base, ms(150), ms(600), ms(100), ms(100));
    assert_eq!(
        readiness::wait_for_service(&check).await.url(),
        readiness::SERVICE_DOWN_URL,
        "nothing listens at {base}, so the page is what the window opens on",
    );

    // Nothing answers, so there is nothing to switch to: the reconnect
    // keeps asking rather than handing back an address.
    let asked = tokio::time::timeout(ms(300), readiness::await_service(&check));
    assert!(
        !asked.await.is_ok(),
        "no service answered, so there is nothing to switch to"
    );

    // The budget is a wall-clock promise, not a hope: on the shell's
    // own clock (5 s, every try timing out) the page is chosen inside
    // the budget rather than after an unbounded wait.
    let shell_clock = Check::shell(&base);
    let in_budget = tokio::time::timeout(
        shell_clock.budget + ms(1500),
        readiness::wait_for_service(&shell_clock),
    );
    assert!(
        in_budget.await.is_ok(),
        "the page was not chosen within the 5 s budget"
    );
}

#[tokio::test]
async fn a_service_that_answers_opens_the_web_ui() {
    // The same rules against the test service: it answers, so the
    // window opens on the web UI, not on the page.
    let svc = TestHarness::builder().start().await;
    let base = svc.base_url();
    let check = Check::quick(base, ms(1000), ms(2000), ms(100), ms(100));
    assert_eq!(
        readiness::wait_for_service(&check).await.url(),
        base,
        "{base} answers, so the window opens on the web UI",
    );
    svc.stop().await;
}

#[tokio::test]
async fn a_service_started_after_the_checks_began_switches_the_window_without_a_restart() {
    // The checks begin against an address whose service has died: the
    // page is up. The service is put on a port the test chose, so the
    // same address can be served again later.
    let port = free_port();
    let base = base_for(port);
    let svc = TestHarness::builder()
        .config(|c| {
            c.listen.set_port(port);
        })
        .start()
        .await;
    assert_eq!(
        svc.base_url(),
        base,
        "the test service is where the checks will ask"
    );
    svc.stop().await;

    let check = Check::quick(&base, ms(150), ms(600), ms(100), ms(100));
    assert_eq!(
        readiness::wait_for_service(&check).await.url(),
        readiness::SERVICE_DOWN_URL,
        "{base} went quiet, so the page is up",
    );

    // Only now does a service come up again, on that same address: the
    // reconnect, still asking every `interval`, ends at the service URL.
    // That URL is what the window navigates to — no shell restart.
    let revived = TestHarness::builder()
        .config(|c| {
            c.listen.set_port(port);
        })
        .start()
        .await;
    let at = tokio::time::timeout(ms(2000), readiness::await_service(&check));
    assert_eq!(
        at.await.unwrap(),
        base,
        "the reconnect did not end at the service URL"
    );
    revived.stop().await;
}
