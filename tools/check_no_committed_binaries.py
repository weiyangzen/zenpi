#!/usr/bin/env python3
"""Fail CI if compiled native binaries, large files, or archive bundles under Docs/quality/ are committed."""
from __future__ import annotations

import pathlib
import subprocess
import sys

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent

# Tracked non-source binaries explicitly permitted by repository policy.
ALLOWLIST = {
    "android/gradle/wrapper/gradle-wrapper.jar",
}

NATIVE_BINARY_MAGICS = (
    (b"\xcf\xfa\xed\xfe", "Mach-O 64-bit LE"),
    (b"\xfe\xed\xfa\xcf", "Mach-O 64-bit BE"),
    (b"\xce\xfa\xed\xfe", "Mach-O 32-bit LE"),
    (b"\xfe\xed\xfa\xce", "Mach-O 32-bit BE"),
    (b"\xca\xfe\xba\xbe", "Mach-O Fat / Java class"),
    (b"\x7fELF", "ELF binary"),
    (b"MZ", "PE/MZ executable"),
    (b"!<arch>\n", "static archive (.a)"),
)

ARCHIVE_MAGICS = (
    (b"\x1f\x8b", "gzip archive"),
    (b"PK\x03\x04", "zip archive"),
    (b"\xfd7zXZ\x00", "xz archive"),
    (b"(\xb5/\xfd", "zstd archive"),
    (b"BZh", "bzip2 archive"),
)

ARCHIVE_EXTS = (
    ".tar.gz",
    ".tgz",
    ".gz",
    ".tar",
    ".zip",
    ".xz",
    ".bz2",
    ".zst",
    ".7z",
)

NATIVE_EXTS = (
    ".dylib",
    ".so",
    ".dll",
    ".exe",
    ".a",
    ".o",
)

MAX_TRACKED_BYTES = 5 * 1024 * 1024  # 5 MiB hard ceiling


def main() -> int:
    raw = subprocess.check_output(["git", "-C", str(REPO_ROOT), "ls-files", "-z"])
    paths = [p.decode("utf-8", errors="surrogateescape") for p in raw.split(b"\0") if p]

    violations: list[str] = []
    for rel in paths:
        if rel in ALLOWLIST:
            continue
        p = REPO_ROOT / rel
        if not p.is_file() or p.is_symlink():
            continue
        size = p.stat().st_size
        with p.open("rb") as fh:
            head = fh.read(16)

        matched_native = None
        for sig, label in NATIVE_BINARY_MAGICS:
            if head.startswith(sig):
                matched_native = label
                break
        if matched_native is None and rel.lower().endswith(NATIVE_EXTS):
            matched_native = f"native binary extension ({p.suffix})"
        if matched_native is not None:
            violations.append(f"native binary ({matched_native}, {size} bytes): {rel}")
            continue

        if rel.startswith("Docs/quality/"):
            matched_archive = None
            for sig, label in ARCHIVE_MAGICS:
                if head.startswith(sig):
                    matched_archive = label
                    break
            if matched_archive is None and rel.lower().endswith(ARCHIVE_EXTS):
                matched_archive = f"archive extension ({p.suffix})"
            if matched_archive is not None:
                violations.append(f"quality archive ({matched_archive}, {size} bytes): {rel}")
                continue

        if size > MAX_TRACKED_BYTES:
            violations.append(
                f"oversized tracked file ({size / 1048576:.2f} MiB > {MAX_TRACKED_BYTES / 1048576:.0f} MiB): {rel}"
            )

    if violations:
        print("ERROR: forbidden committed binaries/archives/oversized files detected:", file=sys.stderr)
        for v in violations[:50]:
            print(f"  - {v}", file=sys.stderr)
        if len(violations) > 50:
            print(f"  ... and {len(violations) - 50} more", file=sys.stderr)
        return 1

    print(f"OK: scanned {len(paths)} tracked files; 0 forbidden binaries, quality archives, or >5 MiB files.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
