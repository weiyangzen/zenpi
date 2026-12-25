//! Public backend and synergy contract tests relocated from `src/` (ZPP-009).

use std::time::{Duration, UNIX_EPOCH};

use zenpi::backend::parse_retry_after_at;
use zenpi::synergy::{RemoteSpecError, RemoteWorkspaceSpec};

#[test]
fn rfc7231_retry_after_parses_seconds_imf_rfc850_and_asctime() {
    // 1994-11-06T08:49:37Z == 784111777
    let base = UNIX_EPOCH + Duration::from_secs(784_111_747); // 30s earlier
    assert_eq!(parse_retry_after_at("12", base), Some(12_000));
    assert_eq!(parse_retry_after_at("999", base), Some(60_000));
    assert_eq!(
        parse_retry_after_at("Sun, 06 Nov 1994 08:49:37 GMT", base),
        Some(30_000)
    );
    assert_eq!(
        parse_retry_after_at("Sunday, 06-Nov-94 08:49:37 GMT", base),
        Some(30_000)
    );
    assert_eq!(
        parse_retry_after_at("Sun Nov  6 08:49:37 1994", base),
        Some(30_000)
    );
    // Past date -> None
    let after = UNIX_EPOCH + Duration::from_secs(784_111_800);
    assert_eq!(
        parse_retry_after_at("Sun, 06 Nov 1994 08:49:37 GMT", after),
        None
    );
    // Invalid date (Feb 30) -> None
    assert_eq!(
        parse_retry_after_at("Mon, 30 Feb 2026 08:49:37 GMT", base),
        None
    );
}

#[test]
fn remote_workspace_spec_parses_ssh_scp_ipv6_and_identity() {
    let url = RemoteWorkspaceSpec::parse("ssh://alice@prod.example:2222/srv/app?identity=/keys/id")
        .unwrap();
    assert_eq!(url.user.as_deref(), Some("alice"));
    assert_eq!(url.host, "prod.example");
    assert_eq!(url.port, Some(2222));
    assert_eq!(url.path, "/srv/app");
    assert_eq!(
        url.identity.as_deref(),
        Some(std::path::Path::new("/keys/id"))
    );
    assert_eq!(url.display(), "alice@prod.example:2222:/srv/app");

    let scp = RemoteWorkspaceSpec::parse("devbox:/home/dev/repo").unwrap();
    assert_eq!(scp.host, "devbox");
    assert_eq!(scp.path, "/home/dev/repo");
    assert!(RemoteWorkspaceSpec::looks_remote("devbox:/home/dev/repo"));
    assert!(!RemoteWorkspaceSpec::looks_remote("/local/path/repo"));

    let ipv6 = RemoteWorkspaceSpec::parse("bob@[2001:db8::1]:/work").unwrap();
    assert_eq!(ipv6.host, "2001:db8::1");
    assert_eq!(ipv6.display(), "bob@[2001:db8::1]:/work");

    assert_eq!(
        RemoteWorkspaceSpec::parse(""),
        Err(RemoteSpecError::InvalidSpec)
    );
}
