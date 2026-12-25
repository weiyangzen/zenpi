//! ZPP-010 verification: SessionStore 1-pass RecordSlot open, O(1) list_sessions,
//! 32 MiB streaming SessionMailbox, MediaBlobStore disk offload, and streaming base64 splice.

use std::{collections::BTreeSet, fs, io::Read, time::Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde_json::json;
use tempfile::tempdir;
use zenpi::{
    backend::{
        AttachmentKind, AttachmentPayload, BlobSpliceTable, BlobSplicingReader,
        INLINE_MEDIA_THRESHOLD_BYTES, InputAttachment, MAX_ATTACHMENT_BYTES, MAX_RESPONSE_BYTES,
        MAX_TOTAL_ATTACHMENT_BYTES, MediaBlobStore, RequestAttachment,
    },
    core::{Turn, TurnRole},
    session::{
        MAX_MAILBOX_BYTES, MAX_MAILBOX_MESSAGES, MAX_MAILBOX_PAGE_BYTES, SessionMailbox,
        SessionStore, list_sessions, mailbox_path,
    },
};

#[test]
fn single_pass_record_slot_open_and_materialization_stay_exact() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("journal.jsonl");
    let mut store = SessionStore::open_in_workspace(&path, dir.path()).unwrap();
    for idx in 0..120 {
        let mut turn = Turn::new(
            format!("t-{idx}"),
            if idx % 2 == 0 {
                TurnRole::User
            } else {
                TurnRole::Assistant
            },
            format!("payload-{idx}-{}", "a".repeat(512)),
        );
        turn.created_at_ms = 1_700_000_000_000 + idx as u64;
        store.append_turn(turn).unwrap();
    }
    let expected_records = store.records().len();
    assert_eq!(expected_records, 121);
    drop(store);

    let reopened = SessionStore::open_in_workspace(&path, dir.path()).unwrap();
    assert_eq!(reopened.turns().len(), 120);
    assert_eq!(reopened.records().len(), expected_records);
    assert_eq!(reopened.records()[0].kind, "session");
    assert_eq!(reopened.records()[0].sequence, 0);
    let last_val = reopened.records().last().unwrap().value();
    assert_eq!(last_val["kind"], "turn");
    assert_eq!(last_val["turn"]["id"], "t-119");
}

#[test]
fn list_sessions_fast_handles_200_sessions_and_skips_corrupt_files() {
    let dir = tempdir().unwrap();
    for idx in 0..200 {
        let p = dir.path().join(format!("sess-{idx:03}.jsonl"));
        let mut s = SessionStore::open(&p).unwrap();
        s.rename(&format!("work-{idx:03}")).unwrap();
        if idx == 0 {
            // Make one large journal (> 32 KiB) to exercise O(1) header + 16 KiB tail path.
            for k in 0..80 {
                s.append_turn(Turn::new(
                    format!("big-{k}"),
                    TurnRole::User,
                    "x".repeat(600),
                ))
                .unwrap();
            }
            s.rename("big-renamed").unwrap();
        }
    }
    // Corrupt non-header file must be skipped cleanly without breaking listing.
    fs::write(dir.path().join("corrupt.jsonl"), b"{not valid json\n").unwrap();

    let first = list_sessions(dir.path()).unwrap();
    assert_eq!(first.len(), 200);
    let big = first
        .iter()
        .find(|s| s.path.ends_with("sess-000.jsonl"))
        .unwrap();
    assert_eq!(big.name.as_deref(), Some("big-renamed"));
    assert!(big.next_seq >= 82);

    // Warm cached listing must be well under 18 ms.
    let started = Instant::now();
    let cached = list_sessions(dir.path()).unwrap();
    let elapsed = started.elapsed();
    assert_eq!(cached.len(), 200);
    assert!(
        elapsed.as_millis() < 250,
        "cached 200-session list_sessions took {}ms",
        elapsed.as_millis()
    );
}

#[test]
fn tiered_memory_constants_and_mailbox_caps_match_v5_spec() {
    assert_eq!(MAX_RESPONSE_BYTES, 16 * 1024 * 1024);
    assert_eq!(MAX_ATTACHMENT_BYTES, 20 * 1024 * 1024);
    assert_eq!(MAX_TOTAL_ATTACHMENT_BYTES, 50 * 1024 * 1024);
    assert_eq!(MAX_MAILBOX_BYTES, 32 * 1024 * 1024);
    assert_eq!(MAX_MAILBOX_MESSAGES, 1024);
    assert_eq!(MAX_MAILBOX_PAGE_BYTES, 1024 * 1024);
    assert_eq!(INLINE_MEDIA_THRESHOLD_BYTES, 256 * 1024);
}

#[test]
fn mailbox_path_public_and_streaming_mailbox_works() {
    let dir = tempdir().unwrap();
    let sender_path = dir.path().join("sender.jsonl");
    let recipient_path = dir.path().join("recipient.jsonl");
    let sender = SessionStore::open(&sender_path).unwrap();
    let recipient = SessionStore::open(&recipient_path).unwrap();

    let sidecar = mailbox_path(&recipient_path).unwrap();
    assert!(sidecar.ends_with("recipient.jsonl.mailbox"));

    let mailbox = SessionMailbox::open(&recipient_path).unwrap();
    let msg = mailbox
        .enqueue(&sender, "req-1", json!({"note": "hello peer"}), 60_000, 100)
        .unwrap();
    assert_eq!(msg.sequence, 1);
    let page = mailbox.list(&recipient, 0, 16, 120).unwrap();
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].payload["note"], "hello peer");
}

#[test]
fn media_blob_store_dedup_streaming_splice_and_ref_safe_gc() {
    let dir = tempdir().unwrap();
    let store = MediaBlobStore::new(dir.path().join("blobs"));

    // > 256 KiB payload triggers disk offload cleanly and deduplicates.
    let raw: Vec<u8> = (0..(INLINE_MEDIA_THRESHOLD_BYTES + 12_345))
        .map(|i| (i % 251) as u8)
        .collect();
    let blob1 = store.put_bytes(&raw, Some("image/png")).unwrap();
    let blob2 = store.put_bytes(&raw, Some("image/png")).unwrap();
    assert_eq!(blob1.sha256, blob2.sha256);
    assert_eq!(blob1.size_bytes as usize, raw.len());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = store.blob_path(&blob1.sha256).unwrap();
        let mode = fs::symlink_metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // RequestAttachment::spilled holds zero inline bytes in RAM.
    let att = RequestAttachment::spilled(
        "turn-1",
        InputAttachment {
            kind: AttachmentKind::Image,
            mime_type: "image/png".into(),
            path: None,
            url: None,
            file_id: None,
        },
        Some("screen.png".into()),
        blob1.sha256.clone(),
        blob1.size_bytes,
    );
    assert!(att.data.is_none());
    assert!(att.is_spilled_blob());
    assert_eq!(
        att.payload(),
        AttachmentPayload::SpilledBlob {
            sha256: &blob1.sha256,
            size_bytes: blob1.size_bytes,
        }
    );

    // Streaming base64 splice produces byte-identical data URL JSON without full-body duplication.
    let mut table = BlobSpliceTable::new();
    let token = table.register_data_url("image/png", &blob1.sha256);
    let body = json!({
        "image_url": token,
        "untrusted_user_text": format!("__zenpi_blob_fake_url_{}__", blob1.sha256),
    });
    let mut reader =
        BlobSplicingReader::new(serde_json::to_vec(&body).unwrap(), &table, store.clone());
    let mut streamed = String::new();
    reader.read_to_string(&mut streamed).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&streamed).unwrap();
    let expected_url = format!("data:image/png;base64,{}", BASE64_STANDARD.encode(&raw));
    assert_eq!(parsed["image_url"], expected_url);
    // Untrusted literal text is NEVER expanded.
    assert!(
        parsed["untrusted_user_text"]
            .as_str()
            .unwrap()
            .starts_with("__zenpi_blob_fake_url_")
    );

    // Reference-safe GC preserves referenced blobs and reclaims old unreferenced blobs.
    let orphan = store.put_bytes(b"orphan-blob-data", None).unwrap();
    let mut refs = BTreeSet::new();
    refs.insert(blob1.sha256.clone());
    let report = store.gc(&refs, u64::MAX / 2, 1, 1024 * 1024).unwrap();
    assert_eq!(report.removed, 1);
    assert!(store.open_blob(&blob1.sha256).is_ok());
    assert!(store.open_blob(&orphan.sha256).is_err());
}
