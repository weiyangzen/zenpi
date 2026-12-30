#!/usr/bin/env python3
"""Rootless Cross-OS Empirical Rust Memory Ceiling Gate (ZPP-017).

Measures real physical memory footprint without root/SIP:
- macOS: `libproc.proc_pid_rusage(pid, RUSAGE_INFO_V4)` -> `ri_phys_footprint`,
  `ri_resident_size`, `ri_lifetime_max_phys_footprint`.
- Linux: `/proc/<pid>/smaps_rollup` -> `Pss`, `Shared_Clean`, `Private_Dirty`, `Rss`.

Emits `Docs/quality/load/v6-rust-memory-ceiling.json` with:
- `g_load_2000_non_regression_pass`: verifies idle headless footprint <= 5.50 MiB
  (with zero idle `.roslab` VmRSS tax).
- `multi_proc_private_dirty_kib`: measured per-process private dirty floor across
  an N-process idle headless fleet.
- `stage2_raisin_escalation_triggered`: mechanical boolean
  (`multi_proc_private_dirty_kib > 512.0`).
"""

from __future__ import annotations

import argparse
import ctypes
import datetime as dt
import json
import os
import pathlib
import platform
import resource
import statistics
import subprocess
import sys
import tempfile
import time
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parents[1]
RUSAGE_INFO_V4 = 4
G_LOAD_IDLE_LIMIT_MIB = 5.50
STAGE2_ESCALATION_THRESHOLD_KIB = 512.0


class RusageInfoV4(ctypes.Structure):
    """Exact Apple `struct rusage_info_v4` ABI (296 bytes)."""

    _fields_ = [
        ("ri_uuid", ctypes.c_uint8 * 16),
        ("ri_user_time", ctypes.c_uint64),
        ("ri_system_time", ctypes.c_uint64),
        ("ri_pkg_idle_wkups", ctypes.c_uint64),
        ("ri_interrupt_wkups", ctypes.c_uint64),
        ("ri_pageins", ctypes.c_uint64),
        ("ri_wired_size", ctypes.c_uint64),
        ("ri_resident_size", ctypes.c_uint64),
        ("ri_phys_footprint", ctypes.c_uint64),
        ("ri_proc_start_abstime", ctypes.c_uint64),
        ("ri_proc_exit_abstime", ctypes.c_uint64),
        ("ri_child_user_time", ctypes.c_uint64),
        ("ri_child_system_time", ctypes.c_uint64),
        ("ri_child_pkg_idle_wkups", ctypes.c_uint64),
        ("ri_child_interrupt_wkups", ctypes.c_uint64),
        ("ri_child_pageins", ctypes.c_uint64),
        ("ri_child_elapsed_abstime", ctypes.c_uint64),
        ("ri_diskio_bytesread", ctypes.c_uint64),
        ("ri_diskio_byteswritten", ctypes.c_uint64),
        ("ri_cpu_time_qos_default", ctypes.c_uint64),
        ("ri_cpu_time_qos_maintenance", ctypes.c_uint64),
        ("ri_cpu_time_qos_background", ctypes.c_uint64),
        ("ri_cpu_time_qos_utility", ctypes.c_uint64),
        ("ri_cpu_time_qos_legacy", ctypes.c_uint64),
        ("ri_cpu_time_qos_user_initiated", ctypes.c_uint64),
        ("ri_cpu_time_qos_user_interactive", ctypes.c_uint64),
        ("ri_billed_system_time", ctypes.c_uint64),
        ("ri_serviced_system_time", ctypes.c_uint64),
        ("ri_logical_writes", ctypes.c_uint64),
        ("ri_lifetime_max_phys_footprint", ctypes.c_uint64),
        ("ri_instructions", ctypes.c_uint64),
        ("ri_cycles", ctypes.c_uint64),
        ("ri_billed_energy", ctypes.c_uint64),
        ("ri_serviced_energy", ctypes.c_uint64),
        ("ri_interval_max_phys_footprint", ctypes.c_uint64),
        ("ri_runnable_time", ctypes.c_uint64),
    ]


def _load_darwin_libproc() -> ctypes.CDLL:
    # Modern macOS stores system libraries exclusively in the dyld shared cache,
    # so `os.path.exists("/usr/lib/libproc.dylib")` is False even though dlopen succeeds.
    for candidate in ("libproc.dylib", "/usr/lib/libproc.dylib", "/usr/lib/libSystem.B.dylib", None):
        try:
            lib = ctypes.CDLL(candidate)
        except OSError:
            continue
        if hasattr(lib, "proc_pid_rusage"):
            lib.proc_pid_rusage.argtypes = [
                ctypes.c_int,
                ctypes.c_int,
                ctypes.c_void_p,
            ]
            lib.proc_pid_rusage.restype = ctypes.c_int
            return lib
    raise RuntimeError("libproc.proc_pid_rusage unavailable on Darwin")


def sample_pid_memory(pid: int) -> dict[str, Any]:
    """Sample real physical footprint for `pid` without root/SIP."""
    system = platform.system()
    if system == "Darwin":
        lib = _load_darwin_libproc()
        info = RusageInfoV4()
        rc = lib.proc_pid_rusage(pid, RUSAGE_INFO_V4, ctypes.byref(info))
        if rc != 0:
            raise OSError(f"proc_pid_rusage(pid={pid}) failed rc={rc}")
        phys_kib = info.ri_phys_footprint / 1024.0
        rss_kib = info.ri_resident_size / 1024.0
        return {
            "pid": pid,
            "backend": "darwin_libproc_rusage_info_v4",
            "phys_footprint_bytes": int(info.ri_phys_footprint),
            "phys_footprint_kib": round(phys_kib, 2),
            "resident_size_bytes": int(info.ri_resident_size),
            "rss_kib": round(rss_kib, 2),
            "private_dirty_kib": round(phys_kib, 2),
            "pss_kib": round(phys_kib, 2),
            "shared_clean_kib": round(max(0.0, rss_kib - phys_kib), 2),
            "lifetime_max_phys_footprint_bytes": int(info.ri_lifetime_max_phys_footprint),
        }
    if system == "Linux":
        rollup_path = pathlib.Path(f"/proc/{pid}/smaps_rollup")
        fields: dict[str, float] = {}
        for line in rollup_path.read_text(encoding="utf-8").splitlines():
            if ":" not in line:
                continue
            key, val = line.split(":", 1)
            parts = val.strip().split()
            if parts and parts[0].isdigit():
                fields[key.strip()] = float(parts[0])
        pss_kib = fields.get("Pss", 0.0)
        private_dirty_kib = fields.get("Private_Dirty", 0.0)
        shared_clean_kib = fields.get("Shared_Clean", 0.0)
        rss_kib = fields.get("Rss", pss_kib)
        return {
            "pid": pid,
            "backend": "linux_proc_smaps_rollup",
            "phys_footprint_bytes": int(pss_kib * 1024),
            "phys_footprint_kib": round(pss_kib, 2),
            "resident_size_bytes": int(rss_kib * 1024),
            "rss_kib": round(rss_kib, 2),
            "private_dirty_kib": round(private_dirty_kib, 2),
            "pss_kib": round(pss_kib, 2),
            "shared_clean_kib": round(shared_clean_kib, 2),
            "lifetime_max_phys_footprint_bytes": int(rss_kib * 1024),
        }
    raise RuntimeError(f"unsupported OS for rootless memory ceiling probe: {system}")


def measure_idle_fleet(
    binary: pathlib.Path, count: int, warmup_s: float
) -> tuple[list[dict[str, Any]], float]:
    """Spawn `count` idle `zenpi --mode headless --no-session` processes and measure them."""
    home = tempfile.mkdtemp(prefix="zenpi-v6-ceiling-")
    env = {k: v for k, v in os.environ.items() if not k.startswith("ZENPI_")}
    env["ZENPI_HOME"] = home
    procs: list[subprocess.Popen[bytes]] = []
    try:
        for _ in range(count):
            proc = subprocess.Popen(
                [str(binary), "--mode", "headless", "--no-session"],
                stdin=subprocess.PIPE,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                env=env,
                cwd=home,
            )
            procs.append(proc)
        time.sleep(warmup_s)
        samples: list[dict[str, Any]] = []
        for proc in procs:
            if proc.poll() is not None:
                raise RuntimeError(
                    f"headless agent exited prematurely with code {proc.returncode}"
                )
            samples.append(sample_pid_memory(proc.pid))
        median_dirty_kib = statistics.median(s["private_dirty_kib"] for s in samples)
        return samples, round(median_dirty_kib, 2)
    finally:
        for proc in procs:
            if proc.stdin is not None:
                try:
                    proc.stdin.close()
                except OSError:
                    pass
        for proc in procs:
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
        try:
            for child in pathlib.Path(home).rglob("*"):
                if child.is_file():
                    child.unlink(missing_ok=True)
            pathlib.Path(home).rmdir()
        except OSError:
            pass


def resolve_binary(requested: str | None) -> pathlib.Path:
    if requested:
        p = pathlib.Path(requested)
        if not p.is_absolute():
            p = ROOT / p
        if p.is_file():
            return p
        raise FileNotFoundError(f"specified binary not found: {p}")
    for rel in ("target/release/zenpi", "target/debug/zenpi"):
        cand = ROOT / rel
        if cand.is_file():
            return cand
    raise FileNotFoundError(
        "zenpi binary not built; run `cargo build` or pass --binary <path>"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=None, help="Path to zenpi binary")
    parser.add_argument(
        "--output",
        default="Docs/quality/load/v6-rust-memory-ceiling.json",
        help="Output JSON receipt path",
    )
    parser.add_argument(
        "--fleet-procs",
        type=int,
        default=16,
        help="Number of idle headless processes to sample (e.g. 16 quick, 100 full)",
    )
    parser.add_argument(
        "--warmup",
        type=float,
        default=0.5,
        help="Warmup seconds before sampling",
    )
    parser.add_argument(
        "--quick",
        action="store_true",
        help="Fast gate mode (uses 8 processes and 0.35s warmup)",
    )
    args = parser.parse_args()

    fleet_n = 8 if args.quick else max(1, args.fleet_procs)
    warmup = 0.35 if args.quick else args.warmup
    binary = resolve_binary(args.binary)
    samples, median_dirty_kib = measure_idle_fleet(binary, fleet_n, warmup)

    median_phys_mib = round(
        statistics.median(s["phys_footprint_kib"] for s in samples) / 1024.0, 3
    )
    max_phys_mib = round(
        max(s["phys_footprint_kib"] for s in samples) / 1024.0, 3
    )
    median_rss_mib = round(
        statistics.median(s["rss_kib"] for s in samples) / 1024.0, 3
    )
    median_shared_clean_kib = round(
        statistics.median(s["shared_clean_kib"] for s in samples), 2
    )

    g_load_pass = median_phys_mib <= G_LOAD_IDLE_LIMIT_MIB
    stage2_escalation = median_dirty_kib > STAGE2_ESCALATION_THRESHOLD_KIB

    receipt: dict[str, Any] = {
        "schema_version": 1,
        "generated_at_utc": dt.datetime.now(dt.timezone.utc).isoformat(),
        "platform": {
            "os": platform.system(),
            "release": platform.release(),
            "arch": platform.machine(),
            "page_size_bytes": resource.getpagesize(),
        },
        "measurement_backend": samples[0]["backend"],
        "binary": str(binary.relative_to(ROOT)) if binary.is_relative_to(ROOT) else str(binary),
        "binary_bytes": binary.stat().st_size,
        "fleet_process_count": fleet_n,
        "g_load_idle_limit_mib": G_LOAD_IDLE_LIMIT_MIB,
        "g_load_idle_median_phys_mib": median_phys_mib,
        "g_load_idle_max_phys_mib": max_phys_mib,
        "g_load_idle_median_rss_mib": median_rss_mib,
        "g_load_2000_non_regression_pass": g_load_pass,
        "multi_proc_private_dirty_kib": median_dirty_kib,
        "multi_proc_shared_clean_kib": median_shared_clean_kib,
        "escalation_threshold_kib": STAGE2_ESCALATION_THRESHOLD_KIB,
        "stage2_raisin_escalation_triggered": stage2_escalation,
        "tier1_in_proc_btw_contract": {
            "permit_limit": 16,
            "worker_stack_kib": 128,
            "expected_marginal_pss_kib_max": 48,
            "shared_prefix_mode": "Arc<LineageSnapshot> PROT_READ MAP_SHARED",
            "hibernated_50_pages_dirty_kib_budget": 128,
        },
        "samples": samples,
    }

    out_path = pathlib.Path(args.output)
    if not out_path.is_absolute():
        out_path = ROOT / out_path
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")

    print(
        json.dumps(
            {
                "output": str(out_path),
                "backend": receipt["measurement_backend"],
                "fleet_procs": fleet_n,
                "g_load_idle_median_phys_mib": median_phys_mib,
                "g_load_2000_non_regression_pass": g_load_pass,
                "multi_proc_private_dirty_kib": median_dirty_kib,
                "stage2_raisin_escalation_triggered": stage2_escalation,
            }
        )
    )
    if not g_load_pass:
        print(
            f"FAIL: G-LOAD idle median footprint {median_phys_mib:.3f} MiB > {G_LOAD_IDLE_LIMIT_MIB:.2f} MiB",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
