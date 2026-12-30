//! ZPP-017 integration tests:
//! - Zero-Tokio intra-process `/btw` (`Condvar(16)` permit limiter + `128 KiB` stack
//!   + shared `Arc<LineageSnapshot>` + `ureq::Agent` keep-alive + instant `Esc` cancel)
//! - Two-tier routing (`IntraProcessReadOnly` / `ProcessIsolatedDag` / `RemoteHeadlessJsonl`)
//! - Lazy `CatalogROSlab v1` (`0600`, `O_NOFOLLOW`, `PROT_READ | MAP_SHARED`, zero idle
//!   startup map, dynamic profiles + `skills/` index + provider SPKI SHA-256 pins)
//! - Post-turn `post_turn_memory_trim()` & zero-Tokio `Cargo.toml` dependency guard

use std::io::Read;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use zenpi::config::{ConfigFile, ProviderProfile};
use zenpi::core::btw::{BtwEngine, BtwRunnerFn};
use zenpi::core::{Turn, TurnRole};
use zenpi::session::SessionStore;
use zenpi::slab::roslab::{
    LazyCatalogRoslab, MappedCatalogRoslab, post_turn_memory_trim, write_catalog_roslab,
};
use zenpi::synergy::btw_contract::{
    BTW_MAX_CONCURRENT_PERMITS, BTW_WORKER_STACK_BYTES, BtwContractError, BtwExecutionTier,
    BtwRequest, BtwStatus,
};
use zenpi::synergy::profile::ApprovalLevel;
use zenpi::synergy::roslab_abi::SpkiPinEntryV1;

#[test]
fn zero_tokio_btw_enforces_condvar_16_permits_128k_stack_and_shared_mmap_prefix() {
    let dir = TempDir::new().unwrap();
    let slab_dir = dir.path().join("main-sess");
    let mut session = SessionStore::create_slab(&slab_dir, dir.path()).unwrap();

    // Seed a shared prefix.
    let prefix_text = "P".repeat(64 * 1024);
    session
        .append_turn(Turn::new("u-root", TurnRole::User, &prefix_text))
        .unwrap();
    let (snapshot, spine) = session.lineage_snapshot().unwrap();
    let expected_mmap_addr = snapshot.extents[0].segment().as_ptr_addr();

    let engine = BtwEngine::new(BTW_MAX_CONCURRENT_PERMITS);
    assert_eq!(engine.stack_size_bytes(), BTW_WORKER_STACK_BYTES);
    assert_eq!(BTW_WORKER_STACK_BYTES, 128 * 1024);

    // Verify two-tier routing and read-only guard.
    assert_eq!(
        BtwEngine::select_tier(false, false),
        BtwExecutionTier::IntraProcessReadOnly
    );
    assert_eq!(
        BtwEngine::select_tier(false, true),
        BtwExecutionTier::ProcessIsolatedDag
    );
    assert_eq!(
        BtwEngine::select_tier(true, false),
        BtwExecutionTier::RemoteHeadlessJsonl
    );

    let mut bad_req = BtwRequest::new("btw-bad", "sid-1", "attempt write?");
    bad_req.approval_level = ApprovalLevel::WorkspaceWrite;
    assert!(matches!(
        engine.spawn_read_only(
            bad_req,
            Arc::clone(&snapshot),
            Arc::clone(&spine),
            Arc::new(|_, _, _, _, _, _| Ok("nope".into())),
            None,
        ),
        Err(BtwContractError::NonReadOnlyRefused(
            ApprovalLevel::WorkspaceWrite
        ))
    ));

    // Launch 20 concurrent `/btw` requests against the 16-permit `Condvar` limiter.
    let active_counter = Arc::new(AtomicUsize::new(0));
    let observed_peak = Arc::new(AtomicUsize::new(0));
    let active_ref = Arc::clone(&active_counter);
    let peak_ref = Arc::clone(&observed_peak);

    let runner: BtwRunnerFn = Arc::new(move |req, snap, sp, _agent, _cancelled, _emit| {
        let now = active_ref.fetch_add(1, Ordering::AcqRel) + 1;
        peak_ref.fetch_max(now, Ordering::AcqRel);
        // Verify zero-copy pointer identity to parent PROT_READ mmap segment!
        assert_eq!(snap.extents[0].segment().as_ptr_addr(), expected_mmap_addr);
        let turn_view = snap
            .frame_view(&sp[sp.len() - 1])
            .map_err(|e| e.to_string())?;
        assert_eq!(turn_view.content_utf8().len(), 64 * 1024);
        thread::sleep(Duration::from_millis(40));
        active_ref.fetch_sub(1, Ordering::AcqRel);
        Ok(format!("answered: {}", req.question))
    });

    let mut handles = Vec::with_capacity(20);
    for i in 0..20 {
        let req = BtwRequest::new(format!("btw-{i}"), "sid-main", format!("question {i}"));
        handles.push(
            engine
                .spawn_read_only(
                    req,
                    Arc::clone(&snapshot),
                    Arc::clone(&spine),
                    Arc::clone(&runner),
                    None,
                )
                .unwrap(),
        );
    }

    for (i, handle) in handles.into_iter().enumerate() {
        let receipt = handle.join();
        assert_eq!(receipt.status, BtwStatus::Completed);
        assert_eq!(receipt.answer, format!("answered: question {i}"));
        assert_eq!(receipt.metrics.tier, BtwExecutionTier::IntraProcessReadOnly);
        assert_eq!(receipt.metrics.stack_size_bytes, 128 * 1024);
        assert_eq!(receipt.metrics.shared_prefix_extents, 1);
        assert!(!receipt.metrics.cancelled);
    }

    let peak = observed_peak.load(Ordering::Acquire);
    assert!(
        peak <= BTW_MAX_CONCURRENT_PERMITS,
        "Condvar(16) permit cap exceeded: observed peak={peak}"
    );
    assert!(
        engine.permit_pool().peak_concurrent() <= BTW_MAX_CONCURRENT_PERMITS,
        "permit pool reported peak > 16"
    );
    assert_eq!(engine.permit_pool().in_flight(), 0);
}

#[test]
fn btw_instant_esc_cancel_aborts_blocking_http_socket_via_with_cancellation() {
    let dir = TempDir::new().unwrap();
    let slab_dir = dir.path().join("cancel-sess");
    let mut session = SessionStore::create_slab(&slab_dir, dir.path()).unwrap();
    session
        .append_turn(Turn::new("u1", TurnRole::User, "hi"))
        .unwrap();
    let (snapshot, spine) = session.lineage_snapshot().unwrap();

    // Bind a silent TCP server that accepts a connection and stalls forever (never sends headers).
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0_u8; 256];
            let _ = stream.read(&mut buf);
            thread::sleep(Duration::from_secs(5));
        }
    });

    let engine = BtwEngine::default();
    let url = format!("http://{addr}/slow-btw");
    let runner: BtwRunnerFn = Arc::new(move |_req, _snap, _sp, agent, cancelled, _emit| {
        let _ = BtwEngine::post_json_cancelable(agent, &url, br#"{"q":"hi"}"#, cancelled)?;
        Ok("unexpected".into())
    });

    let handle = engine
        .spawn_read_only(
            BtwRequest::new("btw-cancel", "sid-c", "cancel me"),
            snapshot,
            spine,
            runner,
            None,
        )
        .unwrap();

    thread::sleep(Duration::from_millis(60));
    let t_cancel = Instant::now();
    handle.cancel();
    let receipt = handle.join();
    let abort_ms = t_cancel.elapsed().as_millis();

    assert_eq!(receipt.status, BtwStatus::Cancelled);
    assert!(receipt.metrics.cancelled);
    assert!(
        abort_ms < 1500,
        "Esc cancellation took {abort_ms}ms (expected <1500ms via transport::with_cancellation)"
    );
    let _ = server;
}

#[test]
fn lazy_catalog_roslab_maps_on_demand_verifies_spki_pins_and_rejects_bad_perms() {
    let dir = TempDir::new().unwrap();
    let skills_dir = dir.path().join("skills");
    std::fs::create_dir_all(skills_dir.join("code-review")).unwrap();
    std::fs::write(skills_dir.join("code-review/SKILL.md"), "# Review").unwrap();
    std::fs::write(skills_dir.join("quick.md"), "# Quick").unwrap();

    let mut cfg = ConfigFile::default();
    cfg.profiles.insert(
        "openai-fast".into(),
        ProviderProfile {
            provider: Some("openai".into()),
            model: Some("gpt-5.4".into()),
            ..ProviderProfile::default()
        },
    );

    let pin_bytes = [0x42_u8; 32];
    let pins = vec![
        SpkiPinEntryV1::new("api.openai.com", pin_bytes).unwrap(),
        SpkiPinEntryV1::new("api.anthropic.com", [0x99_u8; 32]).unwrap(),
    ];

    let roslab_path = dir.path().join("catalog.roslab");
    let mapped = write_catalog_roslab(&roslab_path, &cfg, Some(&skills_dir), &pins).unwrap();
    assert!(mapped.byte_len() >= 64);

    // LazyCatalogRoslab MUST NOT map on construction (zero idle VmRSS tax!).
    let lazy = LazyCatalogRoslab::for_path(&roslab_path);
    assert!(!lazy.is_mapped());
    let loaded = lazy.get().expect("lazy catalog roslab must map on demand");
    assert!(lazy.is_mapped());

    let view = loaded.view().unwrap();
    assert!(view.profiles_json().contains("openai-fast"));
    assert!(view.skills_json().contains("code-review/SKILL.md"));
    assert!(view.skills_json().contains("quick.md"));
    assert_eq!(view.spki_pins().unwrap().len(), 2);
    assert!(view.verify_spki_pin("api.openai.com", &pin_bytes));
    assert!(view.verify_spki_pin("API.OPENAI.COM", &pin_bytes));
    assert!(!view.verify_spki_pin("api.openai.com", &[0x00_u8; 32]));
    assert!(!view.verify_spki_pin("evil.example", &pin_bytes));

    // Reject insecure world-readable permissions on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&roslab_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(MappedCatalogRoslab::open(&roslab_path).is_err());
        std::fs::set_permissions(&roslab_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(MappedCatalogRoslab::open(&roslab_path).is_ok());

        // Reject symlink.
        let sym = dir.path().join("catalog-link.roslab");
        std::os::unix::fs::symlink(&roslab_path, &sym).unwrap();
        assert!(MappedCatalogRoslab::open(&sym).is_err());
    }

    // Post-turn memory trim is safe to invoke.
    post_turn_memory_trim();
}

#[test]
fn cargo_toml_preserves_zero_tokio_and_zero_new_dependencies() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cargo_toml = std::fs::read_to_string(manifest_dir.join("Cargo.toml")).unwrap();
    assert!(!cargo_toml.contains("tokio"), "tokio is strictly forbidden");
    assert!(
        !cargo_toml.contains("memmap2"),
        "memmap2 is strictly forbidden (use src/slab/vm.rs)"
    );
}
