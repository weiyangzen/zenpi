# Zenpi v6 — Tab/Page Layered Profiles, Asymmetric `PROT_READ` Physical-Memory Engine, Frozen `well-v1` Rubric & Cross-Repo `RaisinLang` Multi-Instance Specification

> **Authority**: Authoritative v6 Master Canon extending `blueprints/ZENPI_V5_REFACTOR_SPEC.md` for **`zenpi v0.6.0`**.
> **Master Entrypoint**: `blueprints/00_Zenpi_Master_Blueprint.md#ZPM-011` (`blueprints/federated_raisin_zenpi_stack.json`).
> **Subordinate Cross-Repo Stack**: `../raisin` (isolated branch **`zenpi`**, `main` untouched) — `../raisin/docs/V11_ZENPI_SHARED_MEM_BLUEPRINT.md` (`M-022..027`, `PLT-022..027`, `X86-022..024`, `ARM-001..003`, `VER-022..025`).
> **Frozen `well-v1` Rubric**: `verify/rubrics/v6_rubric.json` (`21` criteria, `17` hard vetoes, `target_score: 94.0`, pinned `rubric_sha256: bac169ce01037d4ba83c5b1c995e3bb9aa62de59df421dc3605aed6e1795b452`).
> **Forensic Audit Lock-In**: Every `[P0-TRAP]` (`13/13`), `[P1-ADJUST]` (`4/4`), and `[P2-OPTIMIZE]` (`2/2`) caught by non-author **Gemini Carbon (High)** (`Docs/learn/v6-carbon-grill/V6_CARBON_GRILL_RECEIPT.md`) is locked into this canon prior to execution.

---

## 1. Three-Stage Strategic Plan (Rust-to-Limit -> Raisin Shared-Overhead -> Honest Occam Issue Closure)

1. **Stage 1 — Push Zero-Tokio Rust `zenpi` to Its Physical-Memory & `PROT_READ` Ceiling + L1/L2 Layered Profiles (`ZPM-011`, `ZPP-014..017`, `ZPO-006`, `ZPT-014`)**:
   - Give `zenpi` Zenterm-parity **L1 Tab (Workspace) & L2 Page (SubTab) Layered Profile Management** (`src/synergy/profile.rs`) paired with **3-State `PageResidency::{Active, BusyBackground, Hibernated}`** (`CHR-018`-aligned, zero live-turn/approval/`/btw` data loss) and fail-closed SSH reconnect profile preservation (`ZPO-006`).
   - Redesign `zenpi`'s session storage around an **Asymmetric Non-Shrinking WORM `PROT_READ` Physical-Memory Engine (`SlabABI v1`)**: `pwrite(64B-aligned TurnFrame)` → `pwrite(exact 32B zero-padding SpineEntryV1)` commit ordering, `Arc<MmapSegment>` dynamic growth remap, `fs::hard_link` `st_nlink` atomic refcounting (+ `EXDEV` fallback), `MAX_EXTENT_CHAIN = 8` tiny-tail coalescing, `0` `ftruncate` on live slabs (eliminating the macOS `flock`-on-`close` `SIGBUS` race), `0` `SYS_mseal` on dynamic VMAs, full 8-`RecordKind` + `MediaBlobStore::gc` compatibility, lazy `TurnView<'_>` consumer migration (`ZPP-016`), and zero-Tokio intra-process `/btw` (`Condvar(16)` + `128 KiB`-stack worker threads + shared `ureq::Agent` keep-alive + `transport::with_cancellation`, `ZPP-017`).
   - Keep static `ModelRegistry`/prompts in kernel-shared binary `.rodata`; lazily map `~/.zenpi/catalog.roslab` ONLY for dynamic user config/skills and pre-extracted provider SPKI SHA-256 pins (`0` idle `VmRSS` regression on `G-LOAD(2000)` `<= 5.50 MiB`).
   - Measure empirically via `tools/bench_memory_ceiling.py` (Linux `/proc/<pid>/smaps_rollup` `Pss`/`Private_Dirty` + macOS `libproc::proc_pid_rusage(RUSAGE_INFO_V4).ri_phys_footprint`, zero root/SIP) where Rust hits its irreducible multi-process dirty floor (`~3.5–5.3 MiB/proc` from `ureq`/`rustls`/`ring` + allocator arenas + multi-threaded `fork()` hazard).
2. **Stage 2 — RaisinLang Multi-Instance Shared-Overhead Engine, Lean-4-Certified FFI & Native ARM64 / MikroTik 128 MB Flash Target (`../raisin` branch `zenpi` Wave-22..24 + `ZPM-012`)**:
   - Triggered mechanically whenever multi-process Rust `Private_Dirty` floor exceeds `512 KiB/proc` **OR** on flash-constrained ARM64 targets such as **MikroTik RouterOS ARM64 (`128 MB` on-board flash, where `4.5 MB` Rust binary + rootfs/dirty RSS is prohibitive!)** (runs **concurrently** with Stage 1 once `SlabABI v1` freezes in `ZPM-011` / `M-022`!).
   - Delivers Lean-4-certified `raisin_slab_kernel.o` + `--emit header` `raisin_slab_kernel.h` (`<= 6` GPRs/export) across **Linux `x86_64` (`X86-023`), Linux `aarch64` (`ARM-001`/`ARM-002`), AND macOS Apple Silicon `aarch64` Mach-O (`ARM-003`)**, PLUS freestanding pure-`.rsn` `tools/raisin_pi/` using `ExtentPool` + `Arena.freeze()` + zero-CoW Zygote `os::fork()`:
     - **MikroTik ARM64 (`ARMv8.0-A` LL/SC baseline, `0-SIGILL` on RB5009 / CCR2004 / CCR2116 / CCR2216 / hAP ax³)**: freestanding static `aarch64` ELF64 `raisin-pi` **`<= 256 KiB`** (target `<= 192 KiB` — **`>= 18×–23×` smaller than `4.5 MB` Rust!**), `raisin-pi-attach <= 64 KiB`, complete `FROM scratch` RouterOS container tar **`<= 512 KiB` (`< 0.4%` of 128 MB flash!)**, `<= 450 KiB` marginal PSS/proc.
3. **Stage 3 — Honest Occam's Razor Closure of 12/13 Residual Raisin Open Issues (`../raisin` branch `zenpi` Wave-21..24)**:
   - Closes **100% of documented sub-requirements** for **`#52`, `#49`, `#50`, `#51`, `#53`, `#56`, `#55`, `#54`** (Wave-21), **`#8` `[T; N]`** + **`#25`** (incl. `rt_sigprocmask`, `UDP_SEGMENT`/`UDP_GRO`, `recvmsg_scm_rights`, Wave-22), **`#7`** (incl. `AES-NI` + 4-block `VAES` + `PCLMULQDQ`/`VPCLMULQDQ` `--cpu dispatch` + 16B-key `TLS_AES_128_GCM_SHA256`, Wave-23), AND **`#24` Native AArch64 Backend** (all 3 phases: Linux `aarch64` ELF64 + NEON/ARMv8 Crypto + Apple Silicon Mach-O `.o`, Wave-24), transparently keeping **ONLY `#9` (`ET_DYN`/`.eh_frame`)** OPEN/deferred until `zenpi -> main` safe-merge passes `M-027.sh`.

---

## 2. Pillar 1 — L1 Tab & L2 Page Layered Profiles + 3-State Hibernation (`ZPP-014`, `ZPO-006`, `ZPT-014`)

### 2.1 Sparse 3-Layer Profile Cascade (`Global -> L1 Tab -> L2 Page`)
Canonical schema `TabPageProfileSpec v1` lives in `src/synergy/profile.rs` (`#![forbid(unsafe_code)]`, mirrored to `zenterm` `Workspace.meta["agent_profile"]` / `Tab.meta["agent_profile"]` with zero SQLite migration):

| Layer | Authoritative Owner | Scope & Storage | Overridable Fields (`Option<T>` Sparse Cascade) |
| :--- | :--- | :--- | :--- |
| **L0 Global** | `ProviderProfile` (`src/config.rs`, `~/.zenpi/config.toml`) | All workspaces; credentials strictly in `0600` `~/.zenpi/auth.json` | Default provider, model, reasoning effort, approval mode, tool policy, theme |
| **L1 Tab (Workspace)** | `ProjectTabProfile` (`src/project_workspace/`, `ProjectTabMetadata`) | One project/repo tab; persisted in workspace checkpoint (`0` plaintext secrets) | `provider_profile`, `model`, `reasoning_effort`, `approval_mode`, `tools_policy`, `accent` (`Sage\|Cobalt\|Amber\|Orchid\|Teal\|Coral`), `env_refs` (**allowlisted variable/auth-slot names ONLY**), `default_memory_tier` |
| **L2 Page (SubTab)** | `PageProfileOverride` (`src/worktree/subtab.rs::HostSubtab`) | One page/worktree/side-session inside an L1 Tab | `provider_profile`, `model`, `reasoning_effort`, `approval_mode`, `memory_tier` (`Resident \| LazyHibernate \| EphemeralBtw`), `layout_template` (`Freeform \| PresetTemplate(kind)` — `Solo` & workspace-global `Dashboard` strictly excluded per `zenterm` `V182` Flaw `F1`!), `pin_prefix` |

**Hard Security & Lifecycle Invariants (`P0-TRAP-09` Locked)**:
1. **Non-Escalation Guard (Local + SSH Reconnect)**: `EffectiveProfile::resolve(global, tab, page, explicit_confirm)` enforces `approval_rank(effective) <= approval_rank(tab)` whenever `explicit_confirm == false` (formally proved in Lean 4 `ProfileCascadeV1`!). `SessionRecoverySnapshot` (`src/synergy/mod.rs` + `src/ssh/recovery.rs`) persists the effective `ApprovalMode` & `tools_policy` across SSH disconnect/reconnect (`ZPO-006`).
2. **Zero-Value Allowlisted `env_refs`**: Checkpoints store **variable/auth-slot names ONLY (`0` literal values!)** and hard-reject dangerous loader/shell keys (`LD_*`, `DYLD_*`, `PATH`, `HOME`, `SSH_*`, `GIT_SSH*`).
3. **3-State `PageResidency::{Active, BusyBackground, Hibernated}`**:
   - Switching away from a page with an active streaming turn, pending approval (`pending_approvals > 0`), or pinned ephemeral `/btw` transitions to **`BusyBackground`** (pauses UI layout repaint only; NEVER drops active scratch/stream/approval state!).
   - Switching away from a quiescent page (`phase == Idle && pending_approvals == 0 && pinned_btw == 0`) transitions to **`Hibernated`**: drops markdown/transcript render caches (`shrink_to(0)`), keeping ONLY `32B × N` `SpineEntryV1` + `PROT_READ | MAP_SHARED` `.slab` mappings (`<= 3 KiB` dirty/page, `< 2.0 ms` wake).

---

## 3. Pillar 2 — Byte-Exact `SlabABI v1` & Asymmetric Non-Shrinking WORM `PROT_READ` Engine (`ZPP-015`, `ZPP-016`)

Every integer is **Little-Endian (LE)** with **zero implicit C padding** and **zero absolute pointers** (`RelSpan32 { off: u32, len: u32 }` relative to frame start), decoded identically by `zenpi/src/slab/abi.rs`, `raisin/stdlib/extent.rsn`, and Lean 4 `V20_22Contracts.lean`:

### 3.1 Byte-Exact Binary Structures (`P0-TRAP-01` Locked)
1. **`SlabHeaderV1` (`64` Bytes, offset `0..64` of every `.slab`, immutable)**:
   `magic: [u8; 8] = *b"ZPSLAB01"` (`0..8`), `abi_version: u32 = 1` (`8..12`), `page_align_log2: u32` (`12..16`), `slab_uuid: [u8; 16]` (`16..32`), `parent_slab_uuid: [u8; 16]` (`32..48`), `created_at_ms: u64` (`48..56`), `parent_cutoff_bytes: u32` (`56..60`), `header_crc32c: u32` (`60..64`).
2. **`TurnFrameHeaderV1` (`64` Bytes, `64B`-aligned offset `>= 64`)**:
   `frame_magic: u32 = 0x5A50_4631 ("ZPF1")` (`0..4`), `record_kind: u16` (`4..6`: `1=Turn, 2=Event, 3=OpStart, 4=OpFinish, 5=Compaction, 6=Budget, 7=Handoff, 8=TreeMeta`), `role_and_flags: u16` (`6..8`: bits `0..2=TurnRole`, `3=has_blobs`, `4=pre_escaped_atoms`, `5=encrypted_reasoning`), `total_padded_bytes: u32` (`8..12`, multiple of `64`), `payload_len: u32` (`12..16`), `atom_count: u32` (`16..20`), `turn_id_span: RelSpan32` (`20..28`), `parent_turn_id_span: RelSpan32` (`28..36`), `content_utf8_span: RelSpan32` (`36..44`), `canon_meta_json_span: RelSpan32` (`44..52`, BTreeMap-sorted, zero `session_id`/`seq`/`ts`), `blob_ref_count: u32` (`52..56`, `64B` ASCII hex SHA-256 `BlobRef` table for `O(1)` `MediaBlobStore::gc`), `payload_crc32c: u32` (`56..60`), `header_crc32c: u32` (`60..64`).
   - Followed immediately at byte `64` by `atom_count × 16B` **`ContentAtomV1`** `{ kind: u16, flags: u16, rel_off: u32, rel_len: u32, atom_crc32c: u32 }`.
3. **`SpineHeaderV1` (`64` Bytes) + Exact `32`-Byte Zero-Padding `SpineEntryV1` (`64 + 32*i`)**:
   - `SpineHeaderV1`: `magic = *b"ZPSPIN01"` (`0..8`), `abi_version = 1` (`8..12`), `extent_count: u16` (`12..14`, `1..=8`), `reserved: u16 = 0` (`14..16`), `session_id_hash128: [u8; 16]` (`16..32`), `base_seq: u64` (`32..40`), `created_at_ms: u64` (`40..48`), `reserved2: [u8; 12] = [0; 12]` (`48..60`), `header_crc32c: u32` (`60..64`).
   - **`SpineEntryV1` (`32` Bytes exact, zero padding!)**:
     `ts_tag: u64` (`0..8`: `0..48=ts_ms`, `48..52=ext_id (0..7)`, `52..56=record_kind (1..8)`, `56..64=flags`), `seq_delta: u32` (`8..12`), `node_id: u32` (`12..16`), `parent_id: u32` (`16..20`), `off: u32` (`20..24`), `len: u32` (`24..28`), `entry_crc32c: u32` (`28..32`: CRC32C over `0..28` XOR `frame.payload_crc32c`).
4. **`BranchManifestV1` (`256` Bytes exact, `<sid>/branch.manifest`)**:
   `magic = *b"ZPBRCH01"` (`8B`), `abi_version = 1` (`4B`), `extent_count: u32` (`1..=8`, `4B`), `8 × ExtentDescriptorV1` (`8 × 24B = 192B`: `{ slab_uuid: [u8; 16], cutoff_bytes: u32, flags: u32 }`), `reserved: [u8; 44] = [0; 44]`, `manifest_crc32c: u32` (`4B`).

### 3.2 Five Non-Negotiable Physical-Memory Laws (`P0-TRAP-02`, `03`, `07` Locked)
1. **Strict Non-Shrinking WORM Inode Law**: A published `.slab` inode is **NEVER shrunk via `ftruncate`** (`st_size(t1) <= st_size(t2)` forever). Readers verify `O_NOFOLLOW`, `S_IFREG`, `st_size >= len`, map `PROT_READ | MAP_SHARED`, and **immediately `close(fd)`** (`0` lingering FDs, `0` reader `flock`, immune to macOS `flock`-drop-on-`close` `SIGBUS`!). `zenpi session gc` reclaims ONLY via `unlink()` (safe while mapped!) or copy-compacting `[0..max_cutoff)` into a new UUID `.slab` + atomic manifest rename + `unlink(old)`.
2. **Zero `SYS_mseal` on Dynamic Session VMAs**: `SYS_mseal` permanently blocks `SYS_munmap` (`-EPERM`), causing VMA leaks on tab close / depth-8 coalesce. `SYS_mseal` is forbidden on session slabs and `ArenaFreeze` (reserved solely for process-lifetime Zygote singletons in `raisin-pi`).
3. **Crash-Atomic Cross-Process Ordering & Dynamic Growth Remap**:
   - Writer wraps `head.slab` in `Arc<MmapSegment>` (`mapped_len`), remapping a fresh `Arc` whenever `off + len > mapped_len` while keeping old `Arc`s valid for in-flight `/btw` readers.
   - Writer preallocates (`fallocate` Linux; `fcntl(F_PREALLOCATE, F_PEOFPOSMODE, fst_offset=0)` macOS), `pwrite()`s the complete `64B`-padded `TurnFrame` to `head.slab` FIRST (advancing `st_size`), THEN `pwrite()`s the `32B` `SpineEntryV1` to `.spine` (the cross-process commit point!). Any cross-process reader halts cleanly at the first entry with invalid `entry_crc32c` or `off + len > st_size` (`0` torn reads, `0-SIGBUS`).
4. **Hard-Link `st_nlink` Fork + `EXDEV` Fallback + Depth-8 Coalescing**:
   - `fork_at_tree_leaf` creates `deps/<parent_uuid>.slab` via `fs::hard_link` (or range-copy/`clonefile` fallback on `EXDEV` across filesystems) + `256B` `BranchManifestV1` (`115 MiB -> 0.25 KiB` write). Only when chain depth reaches `8` (or parent delta `< 32 KiB`) coalesce tiny tail deltas (`< 256 KiB` total) — never copying heavy `>= 256 KiB` root prefixes.
5. **Audited Unsafe Boundary & Lazy `TurnView<'_>` Consumer Migration (`ZPP-016`)**:
   - All OS VM syscalls stay isolated in `src/slab/vm.rs` (`<= 240 LOC`; dynamic `4K`/`16K` page size; Linux `MADV_DONTNEED`, macOS `MADV_FREE_REUSABLE`/`MADV_FREE_REUSE`) and `cfg(linux+x86_64)` FFI shim in `src/slab/ffi.rs` (`<= 120 LOC`). Rest of crate stays `#![forbid(unsafe_code)]`.
   - `ZPP-016` replaces eager `Vec<Turn>` materialization across `src/core/`, `src/context.rs`, `src/trajectory.rs`, `src/headless/` with lazy `TurnView<'_>` + zero-copy `ContentAtomV1` scatter-gather streaming into `src/protocols/{anthropic,openai*}.rs` & `src/backend/transport.rs`, keeping legacy `.jsonl` auto-detect and `MediaBlobStore::gc` `.slab` `HAS_BLOBS` ref scanning 100% intact.

---

## 4. Pillar 3 — Zero-Tokio Two-Tier `/btw`, Lazy `.roslab` & Empirical Rust Ceiling Gate (`ZPP-017`, `ZPM-012`)

1. **Honest Zero-Tokio Intra-Process `/btw` (`P0-TRAP-06` Locked)**:
   - Preserves `zenpi`'s zero-Tokio rule (`CORE_FORBIDDEN_CRATES` in `tools/bench_runtime.py:55`, `normal_dependencies_max = 17`).
   - Read-only `/btw <question>` inside `--solo` and `--mode tui` runs on bounded custom-stack OS threads (`thread::Builder::new().stack_size(128 * 1024)` → `~24–32 KiB` faulted PSS) gated by a `Condvar(16)` permit limiter, sharing `Arc<LineageSnapshot>` + `Arc<[SpineEntryV1]>` + shared `ureq::Agent` keep-alive pool + `transport::with_cancellation` instant socket abort on `Esc`.
   - Mutating `dag_spawn` workers remain real OS processes (`src/dag.rs`) sharing `100%` of parent `PROT_READ` extents; remote `ssh://` workspaces route `/btw` over LF-JSONL headless transport (`ZPO-006`, `0` local `mmap`).
2. **Occam `.rodata` + Lazy `CatalogROSlab v1` (`P1-ADJUST-01` & `P2-OPTIMIZE-01` Locked)**:
   - Static built-in `ModelRegistry` & prompt literals stay in binary `.rodata` (`__TEXT,__const`, already 100% kernel-shared, `0 B` overhead).
   - `~/.zenpi/catalog.roslab` (`0600`, `PROT_READ | MAP_SHARED`, lazily mapped so `G-LOAD(2000)` `VmRSS` stays `<= 5.50 MiB`) stores ONLY dynamic user `config.toml` profiles, `skills/` index, and pre-extracted provider SPKI SHA-256 pins (shared directly with `raisin-pi`, eliminating `~2,600 LOC` of pure-`.rsn` TOML/ASN.1 WebPKI bloat!).
3. **Rootless Cross-OS Empirical Ceiling Gate (`tools/bench_memory_ceiling.py`)**:
   - Measures real Linux `/proc/<pid>/smaps_rollup` (`Pss`, `Shared_Clean`, `Private_Dirty`) and macOS `libproc::proc_pid_rusage(pid, RUSAGE_INFO_V4).ri_phys_footprint` (`0` root/SIP issues) across `1 Main (100 MiB) + 20 /btw + 50 Idle` and `100`-process fleets.
   - Emits `Docs/quality/load/v6-rust-memory-ceiling.json`: mechanically triggers Stage 2/3 Raisin escalation iff multi-process Rust `Private_Dirty` floor `> 512 KiB/proc`.
4. **Multi-Arch `cfg`-Gated Native FFI (`ZPM-012`, `P0-TRAP-10` + `#24` Locked)**:
   - `--features raisin-slab` links `../raisin`'s Lean-4-certified `raisin_slab_kernel.o` (`<= 6`-GPR C-ABI: `raisin_slab_verify_frame`, `raisin_slab_scan_spine`, `raisin_slab_crc32c`, `raisin_slab_scatter_plan`) natively on **Linux `x86_64` (`ET_REL`, `X86-023`), Linux `aarch64` (`ET_REL`, `ARM-001`/`ARM-002` MikroTik), AND macOS `aarch64` Apple Silicon (`Mach-O MH_OBJECT`, `ARM-003`)** via `build.rs` + audited `src/slab/ffi.rs` (`<= 120 LOC`), falling back cleanly to pure-Rust `src/slab/` on unsupported targets (e.g., Windows) with `0` warnings!

---

## 5. Three-Repo Platform (`中台`) Reuse Matrix (`k + M + N` vs `M * N`)

| Shared Platform Asset (`中台`) | Single Canonical Owner | Consumers | Net Compression (`k + M + N` vs `M * N`) |
| :--- | :--- | :--- | :--- |
| **`TabPageProfileSpec v1` & `PageResidencyState v1`** | `zenpi/src/synergy/profile.rs` (mirrored in `zenterm` `MetaMap`) | `tui`, `--solo`, `headless`/`dag`, `ssh` reconnect (`ZPO-006`), `zenterm` L1/L2 `MetaMap` | `340 + 5×70 = 690 LOC` vs `5×320 = 1,600 LOC` (**`-910 LOC`**, `0` SQLite migration, `0` `V182` F1 drift) |
| **`SlabABI v1` Wire Format** (`32B` `SpineEntryV1`, `64B` headers, `256B` manifest) | `zenpi/src/slab/abi.rs` (`re-exported via src/synergy/`) ↔ `raisin/stdlib/extent.rsn` | `zenpi` TUI/Solo/Headless, `dag_spawn`/`/btw`, `raisin_slab_kernel.o`, `tools/raisin_pi/`, `MediaBlobStore::gc` | `1` wire format serves `5` runtimes (`0` session conversion between `zenpi` and `raisin-pi`) |
| **Lazy `CatalogROSlab v1` + Provider SPKI Pins** | `zenpi/src/synergy/roslab_abi.rs` → `zenpi/src/slab/roslab.rs` & `raisin/stdlib/extent.rsn` | `zenpi` fleet, freestanding `tools/raisin_pi/` | Static builtins stay in `.rodata` (`k = 0`); SPKI pin table saves `~2,600 LOC` of `.rsn` TOML/ASN.1 WebPKI bloat |
| **Shared Lean 4 Spec & TSV Conformance Corpus** | `../raisin/formal/Specs/Contracts/V20_22Contracts.lean` + `verify/conformance/slab_abi_v1.tsv` | `raisin` `VER-022..024` (`leanchecker` + `ConformanceRunner`), `zenpi` `tests/slab_prefix_cache.rs` & `v6_slab_interop.rs` | `1` executable Lean 4 spec (`360 + 80 + 80 = 520 LOC` vs `2×480 = 960 LOC`) formally certifies BOTH Rust and `.rsn` |
| **Frozen `well-v1` Cartesian Rubric** | `zenpi/verify/rubrics/v6_rubric.json` (`sha256: bac169ce...`) | Stage-1 `zenpi` closure (`ZPM-012`) & Stage-2/3 `raisin` Wave-24 ARM64 safe-merge (`M-027`) | `21` unified criteria (`17` hard vetoes, `well-v1` quadratic well) prevent silent regression across all 3 repos + MikroTik 128 MB flash budget |
| **Rule-of-Two `codegen_common.rs`** | `raisin/platform/raisin_core/src/codegen_common.rs` (`PLT-027`) | `x86` leaf (`targets/x86_backend/`) & `arm` leaf (`targets/arm64_backend/`) | `1` arch-neutral ELF64/C99-header/DWARF/ArenaFreeze-exclusion layer (`~860 LOC`) eliminates `~1,400 LOC` of cross-arch duplication with `0` `x86 <-> arm` sibling imports |

---

## 6. Unified Grand Architecture Comparison Table (`W`: `1` Main `100 MiB` + `20` `/btw` + `50` Idle, Depth `64` + MikroTik 128 MB Flash)

| Architecture / Runtime | OS / Arch | No-Daemon | Binary Size (KiB) ↓ | Marginal `/btw` PSS (KiB) ↓ | 100 MiB Prefix RAM ×21 (MiB) ↓ | 50 Idle Sessions RAM (MiB) ↓ | Total Physical RAM (MiB) ↓ | Durable `/fork` Write (KiB) ↓ | `/btw` Spawn-to-Wire (ms) ↓ | Prefix RAM Hit (%) ↑ | Depth-64 VMAs ↓ | Crash Blast (Sessions) ↓ | Ship Time (Weeks) ↓ |
| :--- | :--- | :---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `agy v1.5.31` (Go + LS + SQLite Copy) | macOS, Linux | No (N LS) | `98,000` | `399,360` | `4,620.0` | `21,700.00` | `34,523.0` | `256,000.00` | `650.00` | `0.0%` | `21` | 🏅 `1` | — |
| `zenpi v5` Today (Rust + `Vec<Turn>` + Copy Fork) | macOS, Linux | Yes | 🥉 `4,608` | `5,939` | `4,620.0` | `2,490.00` | `7,244.8` | `115,000.00` | `240.00` | `0.0%` | 🏅 `1` | 🏅 `1` | 🏅 `0.0` |
| POSIX `fork()` Anon CoW (Rust Heap Fork) | Linux, macOS* | Yes | `4,650` | `2,662` | `1,440.0` | `2,250.00` | `3,760.8` | `115,000.00` | `95.00` | `75.0%` | 🏅 `1` | 🏅 `1` | `3.0` |
| `zenpi` + Multi-Proc `LineageExtent` (No Daemon) | macOS, Linux | Yes | `4,720` | `5,325` | 🏅 `100.0` | `260.00` | `482.2` | 🏅 `0.25` | `105.00` | 🏅 `100.0%` | 🥉 `8` | 🏅 `1` | 🥈 `1.5` |
| `raisin` + Multi-Proc `LineageExtent` (No Daemon) | Linux x86-64 / ARM64 | Yes | 🏅 `160` | `424` | 🏅 `100.0` | `20.70` | 🥉 `142.4` | 🏅 `0.25` | `92.00` | 🏅 `100.0%` | 🥉 `8` | 🏅 `1` | `14.0` |
| `zenpi` Two-Tier Zero-Tokio (`128K` Stack + Depth-8 `mmap`) | macOS, Linux | Yes | `4,780` | 🥈 `32` | 🏅 `100.0` | 🥉 `0.10` | `144.9` | 🏅 `0.25` | 🥉 `0.12` | 🏅 `100.0%` | 🥉 `8` | 🏅 `1` | 🥈 `1.5` |
| `zenpi` Two-Tier + `raisin` `.o` FFI (`x86_64` + `arm64` ELF/Mach-O) | Linux x86/ARM64, macOS ARM64 | Yes | `4,810` | 🏅 `28` | 🏅 `100.0` | 🥈 `0.08` | `143.2` | 🏅 `0.25` | 🥈 `0.09` | 🏅 `100.0%` | 🥉 `8` | 🏅 `1` | `3.5` |
| `zenpid` Global UDS Daemon + Thin Rust Clients | macOS, Linux | No | `5,120` | `660` | 🏅 `100.0` | 🥉 `0.10` | 🥈 `132.5` | 🏅 `0.25` | `0.35` | 🏅 `100.0%` | 🥉 `8` | `21` | `2.5` |
| `raisin-pi` Pure-Raisin Zygote/`epoll` (x86-64 & MikroTik ARM64 128M Flash) | Linux x86-64 & ARM64 (`<=512K` tar) | No | 🥈 `192` | 🥉 `88` | 🏅 `100.0` | 🏅 `0.04` | 🏅 `115.3` | 🏅 `0.25` | 🏅 `0.08` | 🏅 `100.0%` | 🥉 `8` | `21` | `16.0` |

---

## 7. Cross-Repo Concurrent `b3ehive v3.3` Wave DAG (`8` ZenPi Items × `22` Raisin Items)

```mermaid
flowchart TD
    ZPM010["zpm#ZPM-010 [x] L4"] --> ZPM011["zpm#ZPM-011 [ ] L5\nFreeze v6 Canon, SlabABI v1,\nwell-v1 Rubric & b3elean"]
    ZPM011 --> ZPP014["zpp#ZPP-014 [ ] L6\nTabPageProfileSpec v1, 3-State\nPageResidency & Subtab Checkpoint"]
    ZPM011 --> ZPP015["zpp#ZPP-015 [ ] L6\nSlabABI v1 (32B Spine), Non-Shrinking\nWORM vm.rs & Hard-Link Lineage GC"]
    ZPP015 --> ZPP016["zpp#ZPP-016 [ ] L7\nLazy TurnView Migration Across\nCore/Headless + Scatter-Gather Wire"]
    ZPP014 --> ZPP017["zpp#ZPP-017 [ ] L7\nZero-Tokio /btw, Lazy .roslab\n& ri_phys_footprint Ceiling Bench"]
    ZPP016 --> ZPP017
    ZPP014 --> ZPO006["zpo#ZPO-006 [ ] L8\nSSH Profile Reconnect Guard\n& Remote Headless /btw Routing"]
    ZPP017 --> ZPO006
    ZPP017 --> ZPT014["zpt#ZPT-014 [ ] L8\nTUI L1/L2 Profile Chrome,\n3-State Hibernation & /btw UX"]

    ZPM011 -.->|"Concurrent after SlabABI v1 Freeze\n(../raisin branch: zenpi)"| R21["raisin Wave-21 [ ] L54-L57\nM-022 Contracts + PLT/X86/VER-022 -> M-023 (8/13)"]
    R21 -.-> R22["raisin Wave-22 [ ] L58-L61\nPLT-023/024 + X86/VER-023 -> M-024 (10/13 + x86 .o)"]
    R22 -.-> R23["raisin Wave-23 [ ] L62-L65\nPLT-025/026 + X86/VER-024 -> M-025 (11/13 + x86 pi)"]
    R23 -.-> R24["raisin Wave-24 [ ] L66-L70\nPLT-027 + ARM-001..003 + VER-025 -> M-027\n(12/13 + MikroTik <=256K ELF + Mac Mach-O .o)"]

    ZPO006 --> ZPM012["zpm#ZPM-012 [ ] L9\nMulti-Arch raisin-slab FFI (x86/ARM64/Mac),\nRubric Score & v0.6.0 Closure"]
    ZPT014 --> ZPM012
    R22 -.->|"Linux x86_64 ET_REL .o + .h"| ZPM012
    R24 -.->|"Linux aarch64 ET_REL + macOS arm64 Mach-O .o"| ZPM012
```
