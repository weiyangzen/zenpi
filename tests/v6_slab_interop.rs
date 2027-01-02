//! Cross-repo `SlabABI v1` differential equivalence (`>= 10,000` fuzzed + golden frames)
//! between pure-Rust `src/slab/abi.rs` and `src/slab/ffi.rs` (`raisin_slab_kernel.o` when
//! `--features raisin-slab` links natively), plus CLI end-to-end tests for
//! `zenpi profile list|show|set` and `zenpi btw --parent <sid> <prompt>`.

use std::path::Path;
use std::process::Command;

use tempfile::tempdir;
use zenpi::slab::abi::{
    CONTENT_ATOM_LEN, FRAME_MAGIC, SPINE_ENTRY_LEN, TURN_FRAME_HEADER_LEN, crc32c_update,
    scan_spine_abi_count, scatter_plan_abi, verify_frame_abi_code,
};
use zenpi::slab::ffi::{
    SLAB_OK, backend_name, crc32c_ffi, is_native_ffi_active, scan_spine, scatter_plan, verify_frame,
};
use zenpi::slab::{LineageWriter, RecordKind};

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2));
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn build_valid_turn_frame(seed: u64, atom_count: usize) -> Vec<u8> {
    let mut rng = seed ^ 0x9E37_79B9_7F4A_7C15;
    let payload_text_len = ((xorshift64(&mut rng) % 96) as usize) + 16;
    let atoms_bytes = atom_count * CONTENT_ATOM_LEN;
    let tid_off = TURN_FRAME_HEADER_LEN + atoms_bytes;
    let tid_len = 8usize;
    let utf_off = tid_off + tid_len;
    let utf_len = payload_text_len;
    let meta_off = utf_off + utf_len;
    let meta_len = 2usize;
    let payload_len = atoms_bytes + tid_len + utf_len + meta_len;
    let total_padded = (TURN_FRAME_HEADER_LEN + payload_len + 63) & !63;

    let mut buf = vec![0u8; total_padded];
    buf[0..4].copy_from_slice(&FRAME_MAGIC.to_le_bytes());
    buf[4..6].copy_from_slice(&((1 + (xorshift64(&mut rng) % 8)) as u16).to_le_bytes());
    buf[6..8].copy_from_slice(&0x0011u16.to_le_bytes());
    buf[8..12].copy_from_slice(&(total_padded as u32).to_le_bytes());
    buf[12..16].copy_from_slice(&(payload_len as u32).to_le_bytes());
    buf[16..20].copy_from_slice(&(atom_count as u32).to_le_bytes());
    buf[20..24].copy_from_slice(&(tid_off as u32).to_le_bytes());
    buf[24..28].copy_from_slice(&(tid_len as u32).to_le_bytes());
    buf[36..40].copy_from_slice(&(utf_off as u32).to_le_bytes());
    buf[40..44].copy_from_slice(&(utf_len as u32).to_le_bytes());
    buf[44..48].copy_from_slice(&(meta_off as u32).to_le_bytes());
    buf[48..52].copy_from_slice(&(meta_len as u32).to_le_bytes());

    for i in 0..atom_count {
        let aoff = TURN_FRAME_HEADER_LEN + i * CONTENT_ATOM_LEN;
        let flags = (1u16 | (((i % 2) as u16) << 1)).to_le_bytes();
        buf[aoff..aoff + 2].copy_from_slice(&1u16.to_le_bytes());
        buf[aoff + 2..aoff + 4].copy_from_slice(&flags);
        buf[aoff + 4..aoff + 8].copy_from_slice(&(utf_off as u32).to_le_bytes());
        buf[aoff + 8..aoff + 12].copy_from_slice(&(utf_len as u32).to_le_bytes());
    }
    for b in &mut buf[tid_off..tid_off + tid_len] {
        *b = b't';
    }
    for b in &mut buf[utf_off..utf_off + utf_len] {
        *b = b'a' + (xorshift64(&mut rng) % 26) as u8;
    }
    buf[meta_off..meta_off + 2].copy_from_slice(b"{}");

    let pcrc = crc32c_update(
        0,
        &buf[TURN_FRAME_HEADER_LEN..TURN_FRAME_HEADER_LEN + payload_len],
    );
    buf[56..60].copy_from_slice(&pcrc.to_le_bytes());
    let hcrc = crc32c_update(0, &buf[0..60]);
    buf[60..64].copy_from_slice(&hcrc.to_le_bytes());
    buf
}

#[test]
fn differential_10000_frames_crc_spine_and_scatter_zero_byte_divergence() {
    // 1. Standard RFC 3720 CRC32C check value
    assert_eq!(crc32c_ffi(0, b"123456789"), 0xE306_9283);
    assert_eq!(crc32c_ffi(0, b""), 0);

    // 2. 10,000+ valid and mutated/corrupt-tail frames: exact 0-byte parity
    let mut rng = 0x5A50_5636_CAFE_BABEu64;
    let mut valid_seen = 0usize;
    let mut corrupt_seen = 0usize;
    let mut spans_ffi = [0u64; 8];
    let mut spans_ref = [0u64; 8];

    for iter in 0..10_240u64 {
        let atoms = (iter % 4) as usize;
        let mut frame = build_valid_turn_frame(iter + 1, atoms);
        let corrupt_mode = iter % 5;
        if corrupt_mode != 0 {
            let flip_idx = (xorshift64(&mut rng) as usize) % frame.len();
            frame[flip_idx] ^= 1 << ((xorshift64(&mut rng) % 8) as u8);
            if corrupt_mode == 4 && frame.len() > 70 {
                frame.truncate(frame.len() - 7); // torn tail!
            }
            corrupt_seen += 1;
        } else {
            valid_seen += 1;
        }

        let seed = xorshift64(&mut rng) as u32;
        assert_eq!(crc32c_ffi(seed, &frame), crc32c_update(seed, &frame));

        let st_ffi = verify_frame(&frame, 0, frame.len() as u32);
        let st_ref = verify_frame_abi_code(&frame, 0, frame.len() as u32);
        assert_eq!(
            st_ffi,
            st_ref,
            "verify_frame divergence at iter={iter} backend={}",
            backend_name()
        );
        if corrupt_mode == 0 {
            assert_eq!(st_ffi, SLAB_OK);
        }

        spans_ffi.fill(0);
        spans_ref.fill(0);
        let mask = if iter % 2 == 0 { 0 } else { 2 };
        let n_ffi = scatter_plan(&frame, mask, &mut spans_ffi);
        let n_ref = scatter_plan_abi(&frame, mask, &mut spans_ref);
        assert_eq!(n_ffi, n_ref, "scatter_plan count divergence at iter={iter}");
        assert_eq!(
            spans_ffi, spans_ref,
            "scatter_plan span divergence at iter={iter}"
        );
    }
    assert!(valid_seen >= 2_000 && corrupt_seen >= 8_000);

    // 3. Shared Lean 4 slab_abi_v1.tsv conformance vectors
    let local_tsv =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("verify/conformance/slab_abi_v1.tsv");
    let tsv = if local_tsv.is_file() {
        local_tsv
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../raisin/verify/conformance/slab_abi_v1.tsv")
    };
    if tsv.is_file() {
        let mut checked = 0usize;
        for line in std::fs::read_to_string(&tsv).unwrap().lines() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 4 {
                continue;
            }
            match cols[1] {
                "crc32c" => {
                    let expected = u32::from_str_radix(cols[2], 16).unwrap();
                    let payload = decode_hex(cols[3]);
                    assert_eq!(crc32c_ffi(0, &payload), expected);
                    checked += 1;
                }
                "turn_frame_v1" => {
                    let payload = decode_hex(cols[3]);
                    let st_ffi = verify_frame(&payload, 0, payload.len() as u32);
                    let st_ref = verify_frame_abi_code(&payload, 0, payload.len() as u32);
                    assert_eq!(st_ffi, st_ref);
                    if cols[2] == "ok" {
                        assert_eq!(st_ffi, SLAB_OK);
                    } else {
                        assert_ne!(st_ffi, SLAB_OK);
                    }
                    checked += 1;
                }
                "spine_torn_recover" => {
                    let payload = decode_hex(cols[3]);
                    let ext_sizes = [4096u64; 8];
                    let cnt_ffi = scan_spine(&payload, &ext_sizes);
                    let cnt_ref = scan_spine_abi_count(&payload, &ext_sizes);
                    assert_eq!(cnt_ffi, cnt_ref);
                    assert_eq!(cnt_ffi, 2);
                    assert!(!payload.len().is_multiple_of(SPINE_ENTRY_LEN));
                    checked += 1;
                }
                _ => {}
            }
        }
        assert!(
            checked >= 7,
            "expected >= 7 TSV FFI vectors checked, got {checked}"
        );
    }

    // Print backend receipt for test logs
    eprintln!(
        "v6_slab_interop OK: backend={} native_ffi={}",
        backend_name(),
        is_native_ffi_active()
    );
}

#[test]
fn cli_profile_and_btw_subcommands_work_end_to_end() {
    let dir = tempdir().unwrap();

    // 1. zenpi profile list
    let out_list = Command::new(env!("CARGO_BIN_EXE_zenpi"))
        .args(["profile", "list", "--config"])
        .arg(dir.path().join("nonexistent.toml"))
        .output()
        .unwrap();
    assert!(
        out_list.status.success(),
        "{}",
        String::from_utf8_lossy(&out_list.stderr)
    );
    let list_json: serde_json::Value = serde_json::from_slice(&out_list.stdout).unwrap();
    assert_eq!(list_json["ok"], true);

    // 2. zenpi profile show enforces non-escalation without --confirm
    let out_show = Command::new(env!("CARGO_BIN_EXE_zenpi"))
        .args([
            "profile",
            "show",
            "--tab-approval",
            "readOnly",
            "--page-approval",
            "fullAccess",
        ])
        .output()
        .unwrap();
    assert!(
        out_show.status.success(),
        "{}",
        String::from_utf8_lossy(&out_show.stderr)
    );
    let show_json: serde_json::Value = serde_json::from_slice(&out_show.stdout).unwrap();
    assert_eq!(show_json["ok"], true);
    assert_eq!(show_json["approval_clamped"], true);
    assert_eq!(show_json["effective"]["approval_mode"], "readOnly");

    // 3. zenpi profile set writes validated TabPageProfileSpec v1
    let profile_out = dir.path().join("tab_profile.json");
    let out_set = Command::new(env!("CARGO_BIN_EXE_zenpi"))
        .args([
            "profile",
            "set",
            "--scope",
            "tab",
            "--model",
            "gpt-5.4",
            "--approval",
            "readOnly",
            "--out",
        ])
        .arg(&profile_out)
        .output()
        .unwrap();
    assert!(
        out_set.status.success(),
        "{}",
        String::from_utf8_lossy(&out_set.stderr)
    );
    assert!(profile_out.is_file());

    // 4. zenpi btw --parent <sid> --session-dir <slab_dir> <prompt>
    let slab_dir = dir.path().join("sess-parent");
    let mut writer = LineageWriter::create(&slab_dir, "sess-parent", 1_735_488_000_000).unwrap();
    let _ = writer
        .append_record(
            RecordKind::Turn,
            1_735_488_000_001,
            "turn-1",
            None,
            "hello shared prefix",
            None,
        )
        .unwrap();
    drop(writer);

    let out_btw = Command::new(env!("CARGO_BIN_EXE_zenpi"))
        .args(["btw", "--parent", "sess-parent", "--session-dir"])
        .arg(&slab_dir)
        .args(["what", "is", "the", "prefix?"])
        .output()
        .unwrap();
    assert!(
        out_btw.status.success(),
        "{}",
        String::from_utf8_lossy(&out_btw.stderr)
    );
    let btw_json: serde_json::Value = serde_json::from_slice(&out_btw.stdout).unwrap();
    assert_eq!(btw_json["ok"], true);
    assert_eq!(btw_json["prefix_entries"], 1);
    assert_eq!(btw_json["extent_count"], 1);
    assert_eq!(btw_json["read_only"], true);

    // 5. zenpi btw --remote ssh://host/proj routes via LF-JSONL with zero local mmap
    let out_remote = Command::new(env!("CARGO_BIN_EXE_zenpi"))
        .args([
            "btw",
            "--parent",
            "sess-remote",
            "--remote",
            "ssh://dev@box.example/repo",
            "summarize",
            "diff",
        ])
        .output()
        .unwrap();
    assert!(
        out_remote.status.success(),
        "{}",
        String::from_utf8_lossy(&out_remote.stderr)
    );
    let remote_json: serde_json::Value = serde_json::from_slice(&out_remote.stdout).unwrap();
    assert_eq!(remote_json["ok"], true);
    assert_eq!(remote_json["local_mmap_attempted"], false);
}
