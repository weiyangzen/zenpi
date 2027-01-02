//! ZPP-015 integration tests:
//! - ALL 28 golden conformance vectors from `../raisin/verify/conformance/slab_abi_v1.tsv`
//! - All 8 `RecordKind`s round-trip through WORM `PROT_READ` slab engine
//! - `Arc<MmapSegment>` live-growth remap keeping older snapshots alive
//! - Parent-delete-while-child-reads via `fs::hard_link` `st_nlink` refcounting
//! - `EXDEV` range-copy fallback (`LinkMode::ForceRangeCopy`)
//! - Depth-64 fork chain bounded to `<= 8` extents (heavy root prefix hard-linked, tiny tails coalesced)
//! - Torn-tail `.spine` recovery
//! - Non-shrinking WORM GC (`compact_extent_for_gc` + `gc_unreferenced_deps`, zero `ftruncate`)
//! - `MediaBlobStore::gc_with_slab_roots` retaining `.slab` `HAS_BLOBS` digests
//! - `SessionStore` slab-backed & legacy `.jsonl` round-trip compatibility

use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

use serde_json::json;
use tempfile::TempDir;
use zenpi::backend::{DEFAULT_BLOB_TTL_MS, DEFAULT_MAX_BLOB_STORE_BYTES, MediaBlobStore};
use zenpi::core::{Turn, TurnRole};
use zenpi::session::SessionStore;
use zenpi::slab::{
    BranchManifestV1, LineageReader, LineageWriter, LinkMode, MAX_EXTENT_CHAIN, RecordKind,
    SESSION_SPINE_FILE, SlabHeaderV1, SpineEntryV1, TINY_TAIL_COALESCE_BYTES, TurnFrameHeaderV1,
    compact_extent_for_gc, count_valid_standalone_spine_entries, crc32c, gc_unreferenced_deps,
    page_align_log2, page_size,
};
use zenpi::synergy::profile::{ApprovalLevel, resolve_effective_approval};

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2));
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

#[test]
fn all_28_shared_raisin_slab_abi_v1_conformance_vectors_pass() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let local_tsv = manifest_dir.join("verify/conformance/slab_abi_v1.tsv");
    let tsv_path = if local_tsv.is_file() {
        local_tsv
    } else {
        manifest_dir.join("../raisin/verify/conformance/slab_abi_v1.tsv")
    };
    let text = std::fs::read_to_string(&tsv_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", tsv_path.display()));

    let mut total = 0_usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').collect();
        assert!(cols.len() >= 4, "malformed TSV row: {line}");
        let (vid, kind, expected, payload) = (cols[0], cols[1], cols[2], cols[3]);
        total += 1;

        match kind {
            "crc32c" => {
                let bytes = decode_hex(payload);
                let got = format!("{:08x}", crc32c(&bytes));
                assert_eq!(got, expected, "{vid}: crc32c mismatch");
            }
            "slab_header_v1" => {
                let bytes = decode_hex(payload);
                match (expected, SlabHeaderV1::decode(&bytes)) {
                    ("ok", Ok(hdr)) => {
                        assert_eq!(
                            hdr.encode().as_slice(),
                            bytes.as_slice(),
                            "{vid}: roundtrip"
                        );
                    }
                    (tag, Err(err)) => {
                        assert_eq!(err.verdict_tag(), tag, "{vid}: unexpected error {err}");
                    }
                    (exp, other) => panic!("{vid}: expected {exp}, got {other:?}"),
                }
            }
            "spine_entry_v1" => {
                let bytes = decode_hex(payload);
                match (expected, SpineEntryV1::decode_standalone(&bytes)) {
                    ("ok", Ok(entry)) => {
                        assert_eq!(
                            entry.encode_raw().as_slice(),
                            bytes.as_slice(),
                            "{vid}: exact 32B roundtrip"
                        );
                    }
                    (tag, Err(err)) => {
                        assert_eq!(err.verdict_tag(), tag, "{vid}: unexpected error {err}");
                    }
                    (exp, other) => panic!("{vid}: expected {exp}, got {other:?}"),
                }
            }
            "spine_torn_recover" => {
                let bytes = decode_hex(payload);
                let expected_count: usize = expected
                    .strip_prefix("count=")
                    .expect("count=N")
                    .parse()
                    .expect("valid count");
                let got = count_valid_standalone_spine_entries(&bytes);
                assert_eq!(got, expected_count, "{vid}: torn recovery count mismatch");
            }
            "turn_frame_v1" => {
                let bytes = decode_hex(payload);
                match (expected, TurnFrameHeaderV1::decode(&bytes)) {
                    ("ok", Ok(hdr)) => {
                        assert_eq!(
                            hdr.encode().as_slice(),
                            bytes.as_slice(),
                            "{vid}: roundtrip"
                        );
                    }
                    (tag, Err(err)) => {
                        assert_eq!(err.verdict_tag(), tag, "{vid}: unexpected error {err}");
                    }
                    (exp, other) => panic!("{vid}: expected {exp}, got {other:?}"),
                }
            }
            "branch_manifest_v1" => {
                let bytes = decode_hex(payload);
                match (expected, BranchManifestV1::decode(&bytes)) {
                    ("ok", Ok(m)) => {
                        assert_eq!(m.encode().as_slice(), bytes.as_slice(), "{vid}: roundtrip");
                    }
                    (tag, Err(err)) => {
                        assert_eq!(err.verdict_tag(), tag, "{vid}: unexpected error {err}");
                    }
                    (exp, other) => panic!("{vid}: expected {exp}, got {other:?}"),
                }
            }
            "profile_cascade_v1" => {
                let parts: Vec<&str> = payload.split(',').collect();
                let g = ApprovalLevel::parse(parts[0]).unwrap();
                let t = if parts[1] == "none" {
                    None
                } else {
                    Some(ApprovalLevel::parse(parts[1]).unwrap())
                };
                let p = if parts[2] == "none" {
                    None
                } else {
                    Some(ApprovalLevel::parse(parts[2]).unwrap())
                };
                let confirm: bool = parts[3].parse().unwrap();
                let got = resolve_effective_approval(g, t, p, confirm);
                assert_eq!(got.as_str(), expected, "{vid}: profile cascade mismatch");
            }
            other => panic!("unexpected vector kind {other}"),
        }
    }
    assert_eq!(total, 28, "must verify all 28 vectors in slab_abi_v1.tsv");
    assert!(page_size() >= 4096 && page_size().is_power_of_two());
    assert!(page_align_log2() >= 12);
}

#[test]
fn all_8_record_kinds_and_arc_mmap_live_growth_remap() {
    let dir = TempDir::new().unwrap();
    let sess_dir = dir.path().join("sess-all-kinds");
    let mut writer = LineageWriter::create(&sess_dir, "sid-all-8", 1_735_000_000_000).unwrap();

    for (idx, &rk) in RecordKind::ALL.iter().enumerate() {
        if rk == RecordKind::Turn {
            let mut turn = Turn::new("turn-1", TurnRole::User, "hello world");
            turn.created_at_ms = 1_735_000_000_010;
            turn.metadata =
                Some(json!({"z_key": 1, "a_key": 2, "session_id": "strip-me", "seq": 9}));
            writer.append_turn(&turn, None).unwrap();
        } else {
            writer
                .append_record(
                    rk,
                    1_735_000_000_010 + idx as u64,
                    &format!("rec-{idx}"),
                    Some(1),
                    &format!("payload for {}", rk.as_str()),
                    Some(&json!({"kind_tag": rk.as_str()})),
                )
                .unwrap();
        }
    }

    // Capture an immutable Arc<LineageSnapshot> BEFORE growing the head extent by 128 KiB.
    let (early_snap, early_spine) = writer.snapshot();
    assert_eq!(early_spine.len(), 8);
    let early_head_ptr = early_snap.extents[0].segment().as_ptr_addr();

    // Grow head.slab well past multiple OS pages, forcing dynamic `Arc<MmapSegment>` remap.
    let big_body = "A".repeat(48 * 1024);
    for i in 0..4 {
        let mut t = Turn::new(format!("big-{i}"), TurnRole::Assistant, &big_body);
        t.created_at_ms = 1_735_000_001_000 + i as u64;
        writer.append_turn(&t, Some(1)).unwrap();
    }
    writer.sync_all().unwrap();

    // Old Arc snapshot MUST remain completely valid and readable!
    for entry in early_spine.iter() {
        let view = early_snap.frame_view(entry).unwrap();
        assert_eq!(view.record_kind(), entry.record_kind().unwrap());
    }
    assert_eq!(
        early_snap.extents[0].segment().as_ptr_addr(),
        early_head_ptr
    );

    // First turn metadata must be BTreeMap-sorted and stripped of ephemeral `session_id`/`seq`.
    let first_view = early_snap.frame_view(&early_spine[0]).unwrap();
    let meta = first_view.canon_meta_json().unwrap();
    assert_eq!(meta, r#"{"a_key":2,"z_key":1}"#);

    // Cross-process LineageReader sees all 12 records cleanly.
    let reader = LineageReader::open(&sess_dir).unwrap();
    assert_eq!(reader.spine.len(), 12);
    assert_eq!(reader.torn_tail_bytes, 0);
}

#[test]
fn parent_delete_while_child_reads_and_exdev_fallback() {
    let dir = TempDir::new().unwrap();
    let parent_dir = dir.path().join("parent");
    let child_hardlink_dir = dir.path().join("child-hl");
    let child_exdev_dir = dir.path().join("child-exdev");

    let mut parent = LineageWriter::create(&parent_dir, "sid-parent", 1_735_000_000_000).unwrap();
    for i in 0..5 {
        let mut t = Turn::new(format!("p-{i}"), TurnRole::User, format!("parent turn {i}"));
        t.created_at_ms = 1_735_000_000_100 + i as u64;
        parent.append_turn(&t, None).unwrap();
    }
    parent.sync_all().unwrap();

    let mut child_hl = parent
        .fork_to(
            &child_hardlink_dir,
            "sid-child-hl",
            None,
            LinkMode::HardLinkWithExdevFallback,
        )
        .unwrap();
    let child_exdev = parent
        .fork_to(
            &child_exdev_dir,
            "sid-child-exdev",
            None,
            LinkMode::ForceRangeCopy,
        )
        .unwrap();

    // Append child-only turn to hardlink branch.
    let mut ct = Turn::new("child-only", TurnRole::Assistant, "child answer");
    ct.created_at_ms = 1_735_000_000_999;
    child_hl.append_turn(&ct, None).unwrap();
    child_hl.sync_all().unwrap();

    // Delete the ENTIRE parent directory while children stay live!
    drop(parent);
    std::fs::remove_dir_all(&parent_dir).unwrap();
    assert!(!parent_dir.exists());

    // Both children must still read all parent frames cleanly via st_nlink / EXDEV copy!
    let hl_reader = LineageReader::open(&child_hardlink_dir).unwrap();
    let hl_turns: Vec<String> = hl_reader
        .iter_turns()
        .map(|(_, f)| f.content_utf8().to_owned())
        .collect();
    assert_eq!(hl_turns.len(), 6);
    assert_eq!(hl_turns[0], "parent turn 0");
    assert_eq!(hl_turns[5], "child answer");

    let exdev_reader = LineageReader::open(&child_exdev_dir).unwrap();
    assert_eq!(exdev_reader.iter_turns().count(), 5);
    drop(child_exdev);
}

#[test]
fn depth_64_fork_chain_bounded_to_max_8_extents_preserving_heavy_root() {
    let dir = TempDir::new().unwrap();
    let root_dir = dir.path().join("branch-0");
    let mut cur = LineageWriter::create(&root_dir, "sid-0", 1_735_000_000_000).unwrap();

    // Seed a heavy >= 256 KiB root prefix so tiny-tail coalescing MUST keep it hard-linked!
    let heavy_payload = "R".repeat(TINY_TAIL_COALESCE_BYTES as usize + 4096);
    let mut root_turn = Turn::new("root-heavy", TurnRole::User, &heavy_payload);
    root_turn.created_at_ms = 1_735_000_000_001;
    cur.append_turn(&root_turn, None).unwrap();
    cur.sync_all().unwrap();

    #[cfg(unix)]
    let root_ino = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(root_dir.join("head.slab")).unwrap().ino()
    };

    // Perform 64 chained forks, each adding a tiny 64B-class turn.
    for depth in 1..=64 {
        let next_dir = dir.path().join(format!("branch-{depth}"));
        let mut next = cur
            .fork_to(
                &next_dir,
                &format!("sid-{depth}"),
                None,
                LinkMode::HardLinkWithExdevFallback,
            )
            .unwrap();
        let mut t = Turn::new(
            format!("d-{depth}"),
            TurnRole::Assistant,
            format!("delta {depth}"),
        );
        t.created_at_ms = 1_735_000_000_001 + depth as u64;
        next.append_turn(&t, None).unwrap();
        next.sync_all().unwrap();
        assert!(
            next.extent_count() <= MAX_EXTENT_CHAIN,
            "depth {depth} exceeded MAX_EXTENT_CHAIN={MAX_EXTENT_CHAIN}: got {}",
            next.extent_count()
        );
        cur = next;
    }

    // Final branch at depth 64 has <= 8 extents, all 65 turns intact, and shares the
    // exact same root inode via hard_link (never copied the heavy >= 256 KiB root prefix!).
    let final_dir = dir.path().join("branch-64");
    let reader = LineageReader::open(&final_dir).unwrap();
    assert!(reader.snapshot.extent_count() <= MAX_EXTENT_CHAIN);
    assert_eq!(reader.iter_turns().count(), 65);
    let first_turn = reader.iter_turns().next().unwrap().1;
    assert_eq!(first_turn.content_utf8().len(), heavy_payload.len());

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let child_root_ino = std::fs::metadata(&reader.snapshot.extents[0].path)
            .unwrap()
            .ino();
        assert_eq!(
            child_root_ino, root_ino,
            "heavy >= 256 KiB root prefix must stay hard-linked without copying"
        );
    }
}

#[test]
fn torn_tail_spine_recovery_and_worm_gc_compaction_zero_sigbus() {
    let dir = TempDir::new().unwrap();
    let sess_dir = dir.path().join("torn-and-gc");
    let mut parent = LineageWriter::create(&sess_dir, "sid-parent", 1_735_000_000_000).unwrap();
    for i in 0..4 {
        let mut t = Turn::new(format!("t-{i}"), TurnRole::User, format!("message {i}"));
        t.created_at_ms = 1_735_000_000_010 + i as u64;
        parent.append_turn(&t, None).unwrap();
    }
    parent.sync_all().unwrap();

    // Fork at entry 2 (keeping only first 2 turns of parent's extent!).
    let child_dir = dir.path().join("child-gc");
    let mut child = parent
        .fork_to(
            &child_dir,
            "sid-child",
            Some(2),
            LinkMode::HardLinkWithExdevFallback,
        )
        .unwrap();
    let mut ct = Turn::new("t-child", TurnRole::Assistant, "child reply");
    ct.created_at_ms = 1_735_000_000_500;
    child.append_turn(&ct, None).unwrap();
    child.sync_all().unwrap();

    // Simulate a crash leaving 17 bytes of torn tail at the end of `session.spine`.
    {
        let mut spine_f = OpenOptions::new()
            .append(true)
            .open(child_dir.join(SESSION_SPINE_FILE))
            .unwrap();
        spine_f.write_all(&[0xAA; 17]).unwrap();
    }
    let recovered = LineageReader::open(&child_dir).unwrap();
    assert_eq!(recovered.spine.len(), 3);
    assert_eq!(recovered.torn_tail_bytes, 17);

    // Keep an existing mmap snapshot alive across WORM copy-compact GC + unlink(old)!
    let live_snap = recovered.snapshot.clone();
    let old_dep_uuid = live_snap.manifest.extents[0].slab_uuid;
    let max_cutoff = recovered.spine.entries()[1].off + recovered.spine.entries()[1].len;
    let gc_report = compact_extent_for_gc(&child_dir, old_dep_uuid, max_cutoff).unwrap();
    assert_ne!(gc_report.old_uuid, gc_report.new_uuid);
    assert_eq!(gc_report.copied_bytes, max_cutoff);

    // Old reader snapshot MUST still read cleanly without SIGBUS after unlink(old)!
    for entry in recovered.spine.entries() {
        let view = live_snap.frame_view(entry).unwrap();
        assert!(!view.content_utf8().is_empty());
    }
    // New reader reads the compacted manifest cleanly.
    let after_gc = LineageReader::open(&child_dir).unwrap();
    assert_eq!(after_gc.iter_turns().count(), 3);
    assert_eq!(
        after_gc.snapshot.manifest.extents[0].slab_uuid,
        gc_report.new_uuid
    );

    // Orphan dep cleanup unlinks unreferenced deps safely.
    let orphan = child_dir
        .join("deps")
        .join("ffffffffffffffffffffffffffffffff.slab");
    std::fs::write(&orphan, b"orphan").unwrap();
    let dep_gc = gc_unreferenced_deps(&child_dir).unwrap();
    assert_eq!(dep_gc.unlinked_deps, 1);
    assert!(!orphan.exists());
}

#[test]
fn media_blob_store_gc_retains_slab_has_blobs_refs_and_legacy_jsonl_works() {
    let dir = TempDir::new().unwrap();
    let blob_store = MediaBlobStore::new(dir.path().join("blobs"));

    let live_blob = blob_store
        .put_bytes(b"active multimodal image bytes", Some("image/png"))
        .unwrap();
    let dead_blob = blob_store
        .put_bytes(b"stale unreferenced bytes", Some("image/png"))
        .unwrap();

    // Store a turn referencing `live_blob.sha256` inside a slab-backed SessionStore.
    let slab_session_dir = dir.path().join("sessions").join("slab-s1");
    let mut slab_session = SessionStore::create_slab(&slab_session_dir, dir.path()).unwrap();
    assert!(slab_session.is_slab_backed());
    let mut turn = Turn::new("u-blob", TurnRole::User, "inspect this image");
    turn.metadata = Some(json!({
        "attachments": [{"kind": "image", "sha256": live_blob.sha256}]
    }));
    slab_session.append_turn(turn).unwrap();
    assert_eq!(slab_session.turn_count(), 1);
    assert!(
        slab_session.turns().is_empty(),
        "slab-backed SessionStore must NOT eagerly populate Vec<Turn>"
    );

    // Run MediaBlobStore::gc_with_slab_roots with ttl_ms=0 so all unreferenced blobs reap.
    let report = blob_store
        .gc_with_slab_roots(
            &BTreeSet::new(),
            &[dir.path().join("sessions").as_path()],
            u64::MAX,
            0,
            DEFAULT_MAX_BLOB_STORE_BYTES,
        )
        .unwrap();
    assert_eq!(report.removed, 1);
    assert!(
        blob_store.open_blob(&live_blob.sha256).is_ok(),
        "slab-referenced blob MUST be retained by GC"
    );
    assert!(
        blob_store.open_blob(&dead_blob.sha256).is_err(),
        "unreferenced blob MUST be reclaimed by GC"
    );
    let _ = DEFAULT_BLOB_TTL_MS;

    // Auto-detect on `SessionStore::open` / `open_existing` works for BOTH slab & legacy `.jsonl`!
    let reopened_slab = SessionStore::open_existing(&slab_session_dir).unwrap();
    assert!(reopened_slab.is_slab_backed());
    assert_eq!(reopened_slab.turn_count(), 1);
    assert_eq!(
        reopened_slab.find_turn_view("u-blob").unwrap().content(),
        "inspect this image"
    );

    // Hard-link fork via `fork_at_tree_leaf`.
    let forked_dir = dir.path().join("sessions").join("slab-s1-fork");
    let forked = slab_session
        .fork_at_tree_leaf(Some("u-blob"), &forked_dir, &|| false)
        .unwrap();
    assert!(forked.is_slab_backed());
    assert_eq!(forked.turn_count(), 1);

    // Legacy `.jsonl` round-trip stays 100% intact.
    let jsonl_path = dir.path().join("legacy.jsonl");
    let mut legacy = SessionStore::open(&jsonl_path).unwrap();
    assert!(!legacy.is_slab_backed());
    legacy
        .append_turn(Turn::new("leg-1", TurnRole::User, "legacy jsonl turn"))
        .unwrap();
    let reopened_legacy = SessionStore::open_existing(&jsonl_path).unwrap();
    assert!(!reopened_legacy.is_slab_backed());
    assert_eq!(reopened_legacy.turn_count(), 1);
    assert_eq!(
        reopened_legacy.find_turn_view("leg-1").unwrap().content(),
        "legacy jsonl turn"
    );
}
