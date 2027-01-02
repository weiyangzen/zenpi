//! Dual Rust / RaisinLang Wave-25 Pi-v3 usage-ledger conformance, 0-byte-diff
//! parity, 80-way concurrency, zero-secret/zero-path hygiene, and CLI tests (`ZPP-024`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use zenpi::backend::Usage;
use zenpi::config::ConfigFile;
use zenpi::core::btw::BtwEngine;
use zenpi::slab::usage_ffi;
use zenpi::usage_ledger::{
    UsageLedger, UsageLedgerMode, UsageTurnRecord, aggregate_usage_dir, encode_turn_rust,
    normalize_rust, normalize_usage, pack_turn_request, sanitize_project_basename,
    sanitize_session_id, scan_jsonl_rust, unix_ms_to_iso8601,
};

#[test]
fn usage_ledger_inline_size_and_shared_tsv_conformance() {
    assert!(
        std::mem::size_of::<UsageLedger>() <= 16,
        "UsageLedger must stay <= 16 bytes inline on Agent"
    );

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let local_tsv = manifest_dir.join("verify/conformance/usage_ledger_pi_v3.tsv");
    let tsv_path = if local_tsv.is_file() {
        local_tsv
    } else {
        manifest_dir.join("../raisin/verify/conformance/usage_ledger_pi_v3.tsv")
    };
    if !tsv_path.is_file() {
        // Standalone checkout without sibling raisin repo: run core Anthropic vector.
        let mut out_rust = [0u64; 6];
        let mut out_ffi = [0u64; 6];
        let raw5 = [25_000, 1_200, 15_000, 4_000, 500];
        assert_eq!(normalize_rust(&raw5, &mut out_rust), 1);
        assert_eq!(usage_ffi::normalize(&raw5, &mut out_ffi), 1);
        assert_eq!(out_rust, [6_000, 1_200, 15_000, 4_000, 500, 700]);
        assert_eq!(out_ffi, out_rust);
        return;
    }

    let raw = std::fs::read_to_string(&tsv_path).expect("read shared Wave-25 TSV");
    let mut checked = 0usize;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').collect();
        assert_eq!(cols.len(), 13, "malformed TSV line: {line}");
        let label = cols[0];
        let raw5 = [
            cols[1].parse::<u64>().unwrap(),
            cols[2].parse::<u64>().unwrap(),
            cols[3].parse::<u64>().unwrap(),
            cols[4].parse::<u64>().unwrap(),
            cols[5].parse::<u64>().unwrap(),
        ];
        let exp_rc = cols[6].parse::<u64>().unwrap();
        let exp_out6 = [
            cols[7].parse::<u64>().unwrap(),
            cols[8].parse::<u64>().unwrap(),
            cols[9].parse::<u64>().unwrap(),
            cols[10].parse::<u64>().unwrap(),
            cols[11].parse::<u64>().unwrap(),
            cols[12].parse::<u64>().unwrap(),
        ];
        let mut out_rust = [0u64; 6];
        let mut out_ffi = [0u64; 6];
        let rc_rust = normalize_rust(&raw5, &mut out_rust);
        let rc_ffi = usage_ffi::normalize(&raw5, &mut out_ffi);
        assert_eq!(rc_rust, exp_rc, "rust rc mismatch on {label}");
        assert_eq!(rc_ffi, exp_rc, "ffi rc mismatch on {label}");
        assert_eq!(out_rust, exp_out6, "rust out6 mismatch on {label}");
        assert_eq!(out_ffi, exp_out6, "ffi out6 mismatch on {label}");

        let usage = Usage {
            input_tokens: raw5[0],
            output_tokens: raw5[1],
            total_tokens: raw5[0] + raw5[1],
            cache_read_tokens: raw5[2],
            cache_write_tokens: raw5[3],
            reasoning_tokens: raw5[4],
        };
        let norm = normalize_usage(usage);
        assert_eq!(norm.is_some(), exp_rc == 1, "normalize_usage rc on {label}");
        checked += 1;
    }
    assert!(
        checked >= 10,
        "expected >= 10 shared TSV vectors, got {checked}"
    );
}

#[test]
fn ten_thousand_turn_zero_byte_diff_parity_rust_vs_raisin_ffi() {
    let mut all_jsonl_rust = Vec::with_capacity(6 * 1024 * 1024);
    let mut all_jsonl_ffi = Vec::with_capacity(6 * 1024 * 1024);
    let mut req_buf = [0u8; 4096];
    let mut out_rust = [0u8; 4096];
    let mut out_ffi = [0u8; 4096];

    let n_turns: u64 = 10_000;
    let base_ms: u64 = 1_798_761_600_000; // 2027-01-01T00:00:00.000Z

    let mut expected_in_nc = 0u64;
    let mut expected_cr = 0u64;
    let mut expected_cw = 0u64;
    let mut expected_out_vis = 0u64;
    let mut expected_reas = 0u64;

    for seq in 1..=n_turns {
        let cr = (seq % 17) * 500;
        let cw = if seq % 3 == 0 { 1000 } else { 0 };
        let in_nc = 500 + (seq % 997);
        let raw_in = in_nc + cr + cw;
        let reas = if seq % 2 == 0 { 200 + (seq % 300) } else { 0 };
        let out_vis = 150 + (seq % 400);
        let raw_out = out_vis + reas;

        expected_in_nc += in_nc;
        expected_cr += cr;
        expected_cw += cw;
        expected_out_vis += out_vis;
        expected_reas += reas;

        let started_ms = base_ms + seq * 1_000;
        let completed_ms = started_ms + 750;
        let started_iso = unix_ms_to_iso8601(started_ms);
        let completed_iso = unix_ms_to_iso8601(completed_ms);
        let sid = if seq == 1 {
            "sess-\"quote\"\\slash"
        } else {
            "sess-parity-10k"
        };
        let model = match seq % 3 {
            0 => "deepseek-v4.1-flash",
            1 => "gpt-5.4",
            _ => "sonnet-4-fixture",
        };
        let usage = Usage {
            input_tokens: raw_in,
            output_tokens: raw_out,
            total_tokens: raw_in + raw_out,
            cache_read_tokens: cr,
            cache_write_tokens: cw,
            reasoning_tokens: reas,
        };
        let req_len = pack_turn_request(
            seq == 1,
            seq,
            sid,
            "zenpi",
            "openai",
            model,
            started_ms,
            completed_ms,
            &started_iso,
            &completed_iso,
            usage,
            &mut req_buf,
        )
        .expect("pack request");

        let len_rust = encode_turn_rust(&req_buf[..req_len], &mut out_rust);
        let len_ffi = usage_ffi::encode_turn(&req_buf[..req_len], &mut out_ffi);
        assert!(len_rust > 150, "encoded turn too short at seq={seq}");
        assert_eq!(len_rust, len_ffi, "length mismatch at seq={seq}");
        assert_eq!(
            &out_rust[..len_rust],
            &out_ffi[..len_ffi],
            "0-byte-diff parity broken at seq={seq}"
        );
        all_jsonl_rust.extend_from_slice(&out_rust[..len_rust]);
        all_jsonl_ffi.extend_from_slice(&out_ffi[..len_ffi]);
    }

    assert_eq!(all_jsonl_rust, all_jsonl_ffi);

    let t0 = Instant::now();
    let mut tot_rust = [0u64; 6];
    let rc_rust = scan_jsonl_rust(&all_jsonl_rust, &mut tot_rust);
    let rust_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let mut tot_ffi = [0u64; 6];
    let rc_ffi = usage_ffi::scan_jsonl(&all_jsonl_ffi, &mut tot_ffi);
    let ffi_ms = t1.elapsed().as_secs_f64() * 1000.0;

    assert_eq!(rc_rust, n_turns);
    assert_eq!(rc_ffi, n_turns);
    assert_eq!(
        tot_rust,
        [
            n_turns,
            expected_in_nc,
            expected_cr,
            expected_cw,
            expected_out_vis,
            expected_reas,
        ]
    );
    assert_eq!(tot_ffi, tot_rust);

    eprintln!(
        "PARITY_BENCH backend={} native={} bytes={} rust_scan_ms={:.3} active_scan_ms={:.3}",
        usage_ffi::backend_name(),
        usage_ffi::is_native_ffi_active(),
        all_jsonl_rust.len(),
        rust_ms,
        ffi_ms
    );
}

#[test]
fn eighty_way_concurrent_sessions_midnight_rollover_privacy_and_cli() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let usage_root = Arc::new(tmp.path().join("usage"));

    // 80 concurrent sessions, 5 turns each -> 400 turns total, zero cross-session contention.
    let mut handles = Vec::with_capacity(80);
    for worker in 0..80u64 {
        let root = Arc::clone(&usage_root);
        handles.push(thread::spawn(move || {
            let mut ledger = UsageLedger::with_root((*root).clone(), UsageLedgerMode::PiV3);
            let sid = format!("../worker-{worker:02}/escape");
            let fake_cwd = Path::new("/Users/secret-owner/private-repo/zenpi");
            for turn in 1..=5u64 {
                // Span UTC midnight between turn 3 and turn 4!
                let completed_ms = if turn <= 3 {
                    1_798_847_999_000 + turn * 100 // 2027-01-01T23:59:59.xxxZ
                } else {
                    1_798_848_001_000 + turn * 100 // 2027-01-02T00:00:01.xxxZ
                };
                let ok = ledger.record_turn(&UsageTurnRecord {
                    session_id: &sid,
                    cwd: fake_cwd,
                    provider: "deepseek",
                    model: "deepseek-v4.1-flash",
                    started_ms: completed_ms - 50,
                    completed_ms,
                    usage: Usage {
                        input_tokens: 1_000,
                        output_tokens: 200,
                        total_tokens: 1_200,
                        cache_read_tokens: 600,
                        cache_write_tokens: 100,
                        reasoning_tokens: 80,
                    },
                });
                assert!(ok, "worker {worker} turn {turn} failed to append");
            }
        }));
    }
    for h in handles {
        h.join().expect("worker join");
    }

    // Record 1 /btw turn as well
    let mut btw_ledger = UsageLedger::with_root((*usage_root).clone(), UsageLedgerMode::PiV3);
    assert!(BtwEngine::record_btw_usage(
        &mut btw_ledger,
        "btw-side-1",
        Path::new("/Users/secret-owner/private-repo/zenpi"),
        "openai",
        "gpt-5.4",
        1_798_848_010_000,
        1_798_848_010_500,
        Usage {
            input_tokens: 500,
            output_tokens: 100,
            total_tokens: 600,
            cache_read_tokens: 200,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
        },
    ));

    // Verify 0600 permissions & zero secret / zero full-path leakage on disk
    let day1 = usage_root.join("sessions/2027-01-01");
    let day2 = usage_root.join("sessions/2027-01-02");
    assert!(day1.is_dir());
    assert!(day2.is_dir());
    let sample_file = day1.join(format!(
        "{}.jsonl",
        sanitize_session_id("../worker-00/escape")
    ));
    assert!(sample_file.is_file());
    let raw_sample = std::fs::read_to_string(&sample_file).expect("read sample");
    assert!(
        !raw_sample.contains("secret-owner"),
        "must never leak full host cwd path"
    );
    assert!(
        raw_sample.contains("\"cwd\":\"zenpi\""),
        "must emit sanitized project basename"
    );
    assert_eq!(
        sanitize_project_basename(Path::new("/a/b/my-proj")),
        "my-proj"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&sample_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "usage ledger file must be mode 0600");
    }

    // Aggregate full range via library
    let full = aggregate_usage_dir(&usage_root, None, None).expect("aggregate full");
    assert_eq!(full.totals.turns, 401);
    assert_eq!(full.totals.input_non_cached, 400 * 300 + 300);
    assert_eq!(full.totals.cache_read, 400 * 600 + 200);
    assert_eq!(full.totals.cache_write, 400 * 100);
    assert_eq!(full.totals.output_non_reasoning, 400 * 120 + 100);
    assert_eq!(full.totals.reasoning, 400 * 80);
    assert_eq!(full.by_day.len(), 2);
    assert_eq!(full.by_model.get("deepseek-v4.1-flash").unwrap().turns, 400);
    assert_eq!(full.by_model.get("gpt-5.4").unwrap().turns, 1);

    // Date filter `--since 2027-01-02`
    let day2_only =
        aggregate_usage_dir(&usage_root, Some("2027-01-02"), Some("2027-01-02")).expect("day2");
    assert_eq!(day2_only.totals.turns, 161); // 80 * 2 + 1 btw

    // CLI `zenpi usage --json --root ...`
    let bin = env!("CARGO_BIN_EXE_zenpi");
    let out = Command::new(bin)
        .args(["usage", "--json", "--root"])
        .arg(usage_root.as_os_str())
        .output()
        .expect("run zenpi usage --json");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("parse zenpi usage --json");
    assert_eq!(parsed["totals"]["turns"], 401);
    assert_eq!(parsed["totals"]["cache_write"], 40_000);

    // ConfigFile validation for `usage_ledger`
    let ok_cfg: ConfigFile = toml::from_str("usage_ledger = \"off\"\n").unwrap();
    ok_cfg.validate().expect("off must validate");
    let bad_cfg: ConfigFile = toml::from_str("usage_ledger = \"bogus\"\n").unwrap();
    assert!(bad_cfg.validate().is_err());
}
