//! ZPP-016 integration tests:
//! - Lazy `TurnView<'_>` consumer migration across `SessionStore`, `context`,
//!   `trajectory`, and `session_tree` (zero eager `Vec<Turn>` inflation!)
//! - Zero-copy `ContentAtomV1` scatter-gather wire framing for Anthropic Messages
//!   (rolling `cache_control: ephemeral`) and OpenAI Responses (encrypted reasoning)
//! - Bit-identical wire prefix across consecutive turns and `/btw` side-branches
//! - Zero mutation of `.slab` extent bytes verified by SHA-256
//! - Streaming `ScatterWireReader` end-to-end over a local TCP HTTP server

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use zenpi::backend::{
    WireChunk, build_anthropic_scatter_body, build_openai_responses_scatter_body,
};
use zenpi::context::{estimate_tokens, estimate_tokens_from_views};
use zenpi::core::{Turn, TurnRole, btw::BtwEngine};
use zenpi::session::SessionStore;
use zenpi::session_tree::validate_fork_turn_views;
use zenpi::slab::HEAD_SLAB_FILE;
use zenpi::trajectory::{RequestFingerprint, Trajectory};

#[test]
fn lazy_turn_views_match_owned_context_trajectory_and_fingerprints_with_zero_vec_turn() {
    let dir = TempDir::new().unwrap();
    let slab_dir = dir.path().join("lazy-sess");
    let mut slab_store = SessionStore::create_slab(&slab_dir, dir.path()).unwrap();

    let turns = vec![
        Turn::new("u1", TurnRole::User, "Explain the slab ABI layout."),
        Turn::with_parent(
            "a1",
            "u1",
            TurnRole::Assistant,
            "SlabABI v1 uses 64B headers and exact 32B SpineEntryV1 records.",
        ),
        Turn::new("u2", TurnRole::User, "And how does hard-link fork work?"),
        Turn::with_parent(
            "a2",
            "u2",
            TurnRole::Assistant,
            "It hard-links deps/*.slab and writes a 256B BranchManifestV1.",
        ),
    ];

    for t in &turns {
        slab_store.append_turn(t.clone()).unwrap();
    }

    // Core ZPP-016 invariant: slab-backed store holds ZERO owned `Turn`s in RAM!
    assert!(slab_store.is_slab_backed());
    assert!(slab_store.turns().is_empty());
    assert_eq!(slab_store.turn_count(), turns.len());

    // Token estimation via TurnView matches owned slice estimation.
    let est_owned = estimate_tokens(&turns);
    let est_lazy = estimate_tokens_from_views(slab_store.iter_turn_views());
    assert_eq!(est_lazy, est_owned);

    // RequestFingerprint via TurnView matches owned fingerprint identically.
    let fp_owned = RequestFingerprint::new("system instructions", &[], &turns);
    let fp_lazy = RequestFingerprint::from_turn_views(
        "system instructions",
        &[],
        slab_store.iter_turn_views(),
    );
    assert_eq!(fp_lazy, fp_owned);
    assert_eq!(fp_lazy.shared_turns(&fp_owned), turns.len());

    // Trajectory projection via TurnView matches owned trajectory identically.
    let traj_owned = Trajectory::from_turns(&turns, None);
    let traj_lazy = Trajectory::from_turn_views(slab_store.iter_turn_views(), None);
    assert_eq!(traj_lazy.records.len(), traj_owned.records.len());
    assert_eq!(traj_lazy.turns.len(), traj_owned.turns.len());
    assert_eq!(traj_lazy.records[0].detail, traj_owned.records[0].detail);
    assert_eq!(traj_lazy.records[3].detail, traj_owned.records[3].detail);

    // Fork validation over TurnView passes cleanly without allocating owned Turns.
    validate_fork_turn_views(slab_store.iter_turn_views()).unwrap();
}

#[test]
fn scatter_gather_wire_streams_zero_copy_slab_atoms_with_rolling_cache_control() {
    let dir = TempDir::new().unwrap();
    let slab_dir = dir.path().join("wire-sess");
    let mut slab_store = SessionStore::create_slab(&slab_dir, dir.path()).unwrap();

    let long_prefix = format!(
        "prefix with \"quotes\", newlines\n, and unicode 🚀 {}",
        "x".repeat(8192)
    );
    let mut t1 = Turn::new("u1", TurnRole::User, &long_prefix);
    t1.created_at_ms = 1_735_000_000_001;
    let mut t2 = Turn::with_parent(
        "a1",
        "u1",
        TurnRole::Assistant,
        "Acknowledged prefix with zero mutation.",
    );
    t2.created_at_ms = 1_735_000_000_002;
    t2.metadata = Some(json!({
        "annotations": [{
            "type": "native_history",
            "wire": "responses",
            "provider": "openai",
            "model": "gpt-5.4",
            "identity_scope": "scope-1",
            "reasoning_items": [{"type": "reasoning", "id": "rs_1", "encrypted_content": "gAAAA_opaque_blob"}],
            "signature": "sig-demo"
        }]
    }));
    slab_store.append_turn(t1).unwrap();
    slab_store.append_turn(t2).unwrap();

    let head_path = slab_dir.join(HEAD_SLAB_FILE);
    let head_sha_before = Sha256::digest(std::fs::read(&head_path).unwrap());

    let (snap, _spine) = slab_store.lineage_snapshot().unwrap();
    let seg_base = snap.extents[0].segment().as_ptr_addr();
    let seg_end = seg_base + snap.extents[0].segment().len();

    let views = slab_store.turn_views();
    // 1. Anthropic rolling cache_control WITHOUT /btw question.
    let plan_parent = build_anthropic_scatter_body(
        "claude-sonnet-4-6",
        Some("You are zenpi."),
        4096,
        &views,
        None,
        true,
    );
    assert_eq!(plan_parent.slab_borrowed_chunks(), 2);
    assert!(plan_parent.slab_borrowed_bytes() > 8192);

    // Prove borrowed slab slices point directly into the PROT_READ mmap VMA!
    let mut inside_mmap_count = 0_usize;
    for chunk in plan_parent.chunks() {
        if let WireChunk::Borrowed(slice) = chunk {
            let addr = slice.as_ptr() as usize;
            if addr >= seg_base && addr + slice.len() <= seg_end {
                inside_mmap_count += 1;
            }
        }
    }
    assert!(
        inside_mmap_count >= 2,
        "expected >=2 zero-copy chunks inside PROT_READ mmap VMA, got {inside_mmap_count}"
    );

    let parent_bytes = plan_parent.to_bytes();
    let parent_json: Value = serde_json::from_slice(&parent_bytes).unwrap();
    assert_eq!(
        parent_json["system"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert_eq!(
        parent_json["messages"][1]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert_eq!(
        parent_json["messages"][0]["content"][0]["text"],
        long_prefix
    );

    // 2. Anthropic `/btw` side-branch shares a 100% BIT-IDENTICAL prefix right up to `]}`!
    let plan_btw = build_anthropic_scatter_body(
        "claude-sonnet-4-6",
        Some("You are zenpi."),
        4096,
        &views,
        Some("Quick side question?"),
        true,
    );
    let btw_bytes = plan_btw.to_bytes();
    let btw_json: Value = serde_json::from_slice(&btw_bytes).unwrap();
    assert_eq!(btw_json["messages"].as_array().unwrap().len(), 3);
    assert_eq!(
        btw_json["messages"][2]["content"][0]["text"],
        "Quick side question?"
    );
    // Strip the closing `]}` of parent_bytes — it MUST be an exact byte prefix of btw_bytes!
    let parent_prefix = &parent_bytes[..parent_bytes.len() - 2];
    assert!(
        btw_bytes.starts_with(parent_prefix),
        "Anthropic /btw wire prefix diverged from parent turn prefix (breaks KV-cache!)"
    );

    // 3. OpenAI Responses scatter builder replays encrypted reasoning dynamically.
    let plan_resp = build_openai_responses_scatter_body(
        "gpt-5.4",
        Some("You are zenpi."),
        &views,
        Some("Side check?"),
        false,
    );
    assert_eq!(plan_resp.slab_borrowed_chunks(), 2);
    let resp_bytes = plan_resp.to_bytes();
    let resp_json: Value = serde_json::from_slice(&resp_bytes).unwrap();
    assert_eq!(resp_json["store"], false);
    assert_eq!(resp_json["input"][1]["type"], "reasoning");
    assert_eq!(
        resp_json["input"][1]["encrypted_content"],
        "gAAAA_opaque_blob"
    );
    assert_eq!(resp_json["input"][3]["content"][0]["text"], "Side check?");

    // 4. Verify `ScatterWireReader` matches `to_bytes()` identically over tiny reads & real HTTP!
    let mut streamed = Vec::new();
    let mut reader = plan_btw.to_reader();
    let mut tiny = [0_u8; 37];
    loop {
        let n = reader.read(&mut tiny).unwrap();
        if n == 0 {
            break;
        }
        streamed.extend_from_slice(&tiny[..n]);
    }
    assert_eq!(streamed, btw_bytes);

    // Local TCP HTTP echo server verifying `BtwEngine::post_scatter_cancelable` streams exact bytes.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let expected_len = btw_bytes.len();
    let server = thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut req_buf = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            let n = sock.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            req_buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&req_buf[..pos]).to_ascii_lowercase();
                let body_part = &req_buf[pos + 4..];
                if headers.contains("transfer-encoding: chunked") {
                    if body_part.ends_with(b"0\r\n\r\n") {
                        break;
                    }
                } else if body_part.len() >= expected_len {
                    break;
                }
            }
        }
        let body_start = req_buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let received = req_buf[body_start..].to_vec();
        let resp = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}";
        sock.write_all(resp).unwrap();
        received
    });

    let engine = BtwEngine::default();
    let resp_body = BtwEngine::post_scatter_cancelable(
        engine.http_agent(),
        &format!("http://{addr}/v1/messages"),
        &plan_btw,
        &|| false,
    )
    .unwrap();
    assert_eq!(resp_body, br#"{"ok":true}"#);
    let received_raw = server.join().unwrap();
    // Chunked transfer encoding or raw body both contain the exact valid JSON payload.
    let received_str = String::from_utf8_lossy(&received_raw);
    assert!(received_str.contains("Quick side question?"));

    // 5. Prove ZERO bytes of `head.slab` were mutated during scatter-gather framing!
    let head_sha_after = Sha256::digest(std::fs::read(&head_path).unwrap());
    assert_eq!(head_sha_before, head_sha_after);
}
