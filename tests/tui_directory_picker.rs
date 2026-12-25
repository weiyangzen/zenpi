use std::fs;
use tempfile::tempdir;
use zenpi::synergy::RemoteWorkspaceSpec;
use zenpi::tui::navigator::{
    NavigatorAction, NavigatorMode, NavigatorState, list_subdirectories, visible_path,
};

#[test]
fn parses_ssh_config_alias_and_explicit_forms() {
    let spec = RemoteWorkspaceSpec::parse("ssh://alice@example.com:2222/srv/work").unwrap();
    assert_eq!(spec.user.as_deref(), Some("alice"));
    assert_eq!(spec.host, "example.com");
    assert_eq!(spec.port, Some(2222));
    assert_eq!(spec.path, "/srv/work");

    let spec = RemoteWorkspaceSpec::parse("bob@10.0.0.5:/home/bob/proj").unwrap();
    assert_eq!(spec.user.as_deref(), Some("bob"));
    assert_eq!(spec.host, "10.0.0.5");
    assert_eq!(spec.port, None);
    assert_eq!(spec.path, "/home/bob/proj");

    let spec = RemoteWorkspaceSpec::parse("gpu-box:/data/proj").unwrap();
    assert_eq!(spec.host, "gpu-box");
    assert_eq!(spec.user, None);
    assert_eq!(spec.path, "/data/proj");

    assert!(RemoteWorkspaceSpec::looks_remote("gpu-box:/data/proj"));
    assert!(!RemoteWorkspaceSpec::looks_remote("/local/path"));
    assert!(RemoteWorkspaceSpec::parse("").is_err());
    assert!(RemoteWorkspaceSpec::parse("host-only").is_err());
}

#[test]
fn local_subdirectory_listing_is_sorted_and_visible_path_truncates_from_start() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("beta")).unwrap();
    fs::create_dir(dir.path().join("alpha")).unwrap();
    fs::write(dir.path().join("file.txt"), "x").unwrap();

    let listed = list_subdirectories(dir.path());
    let names: Vec<String> = listed
        .entries
        .iter()
        .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(str::to_owned))
        .collect();
    assert_eq!(names, vec!["alpha", "beta"]);
    assert!(visible_path("/very/long/nested/project/path", 14).starts_with('…'));
}

#[test]
fn navigator_directory_mode_type_ahead_jumps_to_matching_folder() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let root = tempdir().unwrap();
    for name in ["alpha", "beta", "gamma"] {
        fs::create_dir(root.path().join(name)).unwrap();
    }
    let mut nav = NavigatorState::new(Vec::new(), root.path().to_path_buf());
    nav.set_mode(NavigatorMode::Directory);
    // Clear prefilled path so type-ahead filters subdirectories inside `root`.
    nav.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    for ch in "ga".chars() {
        assert_eq!(
            nav.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
            NavigatorAction::None
        );
    }
    assert_eq!(
        nav.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        NavigatorAction::OpenDirectory(root.path().join("gamma"))
    );
}
