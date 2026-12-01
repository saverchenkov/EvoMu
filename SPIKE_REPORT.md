# Crate Split Phase 0 Trial Split Report (`#1679` / `#1678`)

- **Branch:** `spike/1679-trial-split` (throwaway measurement branch; not merged to `main`)
- **Base commit:** `origin/main` = `fc7d79518`
- **Step A commit:** `8229ddf04` (`crates/eve-server-bin` + `crates/eve-quasar-grpc`)
- **Step B commit:** `c48a2ab84` (`crates/eve-esi`)
- **Host & build settings (identical for every row in the measurement table):**
  - Host: **the Linux build host** (`2 x 24`-core Xeon, 96 hardware threads, 236 GiB RAM)
  - Toolchain: `rustc 1.99.0`, `cargo 1.99.0`, `mold 2.42.1` (`-C link-arg=-fuse-ld=mold`)
  - Flags: `-j 12`, `CARGO_INCREMENTAL=0`, **`sccache` disabled** (replaced during timed runs by a lightweight C `wait4`/`CLOCK_MONOTONIC` `RUSTC_WRAPPER` recording per-compilation-unit `ru_maxrss` and wall time; verified `<0.05s` delta against Cargo `--timings` HTML).
  - Test execution: `cargo test --workspace --no-fail-fast -j 12` with `RUST_TEST_THREADS=8` and local `data/evomu_sde.sqlite`, `data/quasar_descriptors.sqlite`, and `data/quasar_core_golden.json` present.

---

## 1. Answers to the Four Questions

### Q1. Does the `#1678` §5.3 re-export arrangement let a moved family compile with its paths unchanged?

**Yes — with three concrete caveats found empirically:**

1. **Path resolution works verbatim:** Placing `#[allow(unused_imports)] pub(crate) use eve_server::*;` and `pub mod <family>;` at the new crate root resolved every `crate::…` path inside moved files with zero source edits. All **8/8** moved `quasar_grpc` files (plus `quasar_sso_local_dev_jwt_security_tests.rs` and `main_unit_tests.rs`), **64/66** moved `esi/` files, and `domain/parity_tests.rs` stayed **100% byte-identical** (`git mv` renames with 100% similarity).
2. **Do not glob-re-export the moved family at the crate root alongside `pub(crate) use eve_server::*;`:** Writing `pub use esi::*;` in `crates/eve-esi/src/lib.rs` caused **`54` `E0659` (`router is ambiguous`) errors** because `esi` has a submodule `pub mod router` (`crates/eve-esi/src/esi/router.rs`) that collided with `eve_server::router`. Replacing `pub use esi::*;` with explicit non-colliding re-exports (`pub use esi::{EsiHttpRequest, EsiHttpResponse, EsiRouter, OpenApiSpec};`) eliminated all 54 errors immediately.
3. **Typed state fields on `ServerContext` cannot move upward unchanged:** `ServerContext` lives in `eve-server` and holds `pub esi_state: Arc<EsiRuntimeState>`, which both `eve-server` services and `eve-esi` routes mutate directly (43 sites in `esi/`, 50 sites in `tests/it/`). Because Rust requires `ctx.esi_state` to have one concrete type across both crates, `EsiRuntimeState` (plus `EsiRouterSharedState`) had to move down into `eve-server` (`crates/eve-server/src/esi_runtime_state.rs`), requiring **2/66** moved files (`crates/eve-esi/src/esi/runtime_state.rs` and `crates/eve-esi/src/esi/router.rs`) to become re-export shims rather than byte-identical moves.
4. **Silent runtime breakage under byte-identical moves (`tracing` targets):** Moving a file unchanged into a new crate silently changes `module_path!()` — and therefore its default `tracing` target — from `eve_server::…` to `<new_crate>::…`. Compilation succeeded with zero warnings, yet **2 moved tests in `eve-quasar-grpc`** failed at runtime because `quasar_grpc_edges_tests.rs:748,934` filtered `Targets::new().with_target("eve_server", tracing::Level::WARN)`. The same trap hits production logging in `crates/eve-server-bin/src/main.rs:41` (`"eve_server=info,eve_destiny=info"`), which will silently drop all `info`/`warn`/`error` logs emitted by any newly split crate unless updated.

### Q2. Can `tests/it` keep exercising a moved crate from where it is (a development-only dependency on a crate that depends back on `eve-server`)?

**Technically yes — it compiles and runs with zero type-identity issues — but it inflicts a major one-file-edit compile penalty on `eve-server --lib` that will worsen as more crates split out:**

- **What worked:** Cargo permits the `[dev-dependencies]` cycle (`eve-server` dev-depends on `eve-quasar-grpc` and `eve-esi` with `features = ["demo-seed", "testkit"]`; both depend back on `eve-server`). Feature unification linked `tests/it`, `eve-quasar-grpc`, and `eve-esi` against the exact same `libeve_server.rlib` with zero `ServerContext` type mismatches. The only code changes needed in `crates/eve-server/tests/it/` were mechanical path updates:
  - Step A: `eve_server::quasar_grpc` → `eve_quasar_grpc::quasar_grpc` (**6 occurrences across 6 files**).
  - Step B: `eve_server::esi` → `eve_esi::esi` (**151 occurrences across 74 files**).
- **The hidden cost (`#1678` §5.5 warning):** Because `eve-server` already had a self-dev-dependency (`eve-server = { path = ".", features = ["demo-seed", "testkit"] }`) and now also has `eve-quasar-grpc` and `eve-esi` in `[dev-dependencies]`, running `cargo test -p eve-server --lib --no-run` after a one-file edit in `crates/eve-server/src/services/lookup_svc.rs` is forced by Cargo to recompile:
  1. `eve_server` (`lib`, `113.17s`, `9.87 GiB`),
  2. `eve_quasar_grpc` (`lib`, `0.81s`, `0.51 GiB`) and `eve_esi` (`lib`, `3.59s`, `0.75 GiB`) (pipelined once `.rmeta` is ready),
  3. **and only then** `eve_server` (`lib --test`, `398.12s`, `32.63 GiB`) — totaling **`511.61s` (`8m 31s`)**, slightly *slower* than Base's `509.90s` (`8m 29s`) despite shrinking `eve-server` by 57k lines.
- Once larger domain crates (`space`, `social`, `economy`, `pve`, `structures`, `quasar`, `meta`) are added to `eve-server`'s `[dev-dependencies]`, every edit inside `eve-server` will force Cargo to recompile all of those upper crates before `eve-server --lib --test` can even link. Moving `tests/it` into a separate top-level crate (e.g., `crates/eve-it`) and removing `eve-server`'s self-dev-dep eliminates both the upward dev-dep rebuilds and the serialized `110s` `eve_server` (`lib`) pre-build before `eve_server` (`lib --test`).

### Q3. How many items had to be widened from `pub(crate)` to `pub`, how many macros exported, and what else needed hand edits?

| Category | Step A (`eve-server-bin` + `eve-quasar-grpc`) | Step B (`eve-esi`) |
|---|---:|---:|
| `pub(crate)` → `pub` widenings | **0** | **61** across 13 modules (`34` items/mods/re-exports + `27` struct fields; `36` for production, `25` solely for moved unit tests) |
| Macros needing `#[macro_export]` / `$crate::` | **0** | **0** |
| Inherent `impl` blocks moved | **0** | **0** |
| `#[path]` test attributes that stopped resolving | **0** | **0** (all 24 `#[path = "..."]` attributes in `esi/` and 2 in `quasar_grpc/` resolved cleanly because the moved directories remained submodules under `src/<family>/`) |
| `-D dead-code` / `-D unused-imports` triggered in `eve-server` on moved-only callers | **0** | **4** (`fleet_social::update_calendar_response_from_esi`, `mail_notify::{emit_mail_deleted, emit_labels_created_by_external, emit_event_response_by_external}`) — resolved by widening them to `pub` |
| Hand edits outside moved files | `Cargo.toml`, `eve-server/Cargo.toml`, `eve-server/src/lib.rs`, `services/mod.rs`, `main.rs` (1 import + `#![deny(clippy::large_futures)]`), 3 library test files split, 6 `tests/it` lines, 3 new crate manifests/`lib.rs` | `Cargo.toml`, `eve-server/Cargo.toml`, `eve-quasar-grpc/Cargo.toml`, `eve-server-bin/Cargo.toml` + `main.rs`, `eve-server/src/lib.rs`, `domain/mod.rs`, 19 production upward-ref files, 2 new shim/state files (`esi_runtime_state.rs`, `esi_spike_shims.rs`), 10 `esi_runtime_state` test files, 3 library test splits, 1 cross-sibling test import (`eve-quasar-grpc`), 151 `tests/it` lines across 74 files, 2 edited files inside `eve-esi` (`runtime_state.rs`, `router.rs`) |

### Q4. What happens to build time and compiler memory, for a cold build and after a one-file edit?

- **Cold workspace test build (`-j 12`, `CARGO_INCREMENTAL=0`, `sccache` off):** Removing `3.75%` of `eve-server/src` (`57,434` lines across `eve-server-bin`, `eve-quasar-grpc`, and `eve-esi`) cut total cold build wall time by **`18.00s` (`-3.11%`, `578.05s` → `560.05s`)**, cut `eve_server` (`lib --test`) compile time by **`14.53s` (`-3.60%`, `404.20s` → `389.67s`)**, and cut peak single-unit RSS by **`1.23 GiB` (`-3.66%`, `33.50 GiB` → `32.28 GiB`)**. Both `eve_quasar_grpc` (`0.68s` lib / `3.99s` test) and `eve_esi` (`2.99s` lib / `9.03s` test) ran completely off the critical path via `.rmeta` pipelining and parallel test compilation.
- **One-file edit inside a moved crate:** Dramatic speedup and memory drop — editing inside `eve-quasar-grpc` builds its runnable unit-test binary in **`3.57s` / `1.00 GiB`** (**142.8× faster**, **33.0× less RAM** than Base's `509.90s` / `32.96 GiB`), and editing inside the 47k-line `eve-esi` crate builds its 176-test binary in **`8.33s` / `1.37 GiB`** (**61.2× faster**, **24.0× less RAM** than Base).
- **One-file edit inside `services/` of remaining `eve-server`:** Flat (`509.90s` → `512.06s` → `511.61s`) because `eve-server`'s `[dev-dependencies]` still includes itself (`113s`) plus `eve-quasar-grpc` and `eve-esi`, serializing `lib` before `lib --test` (`398s`).
- **Peak concurrent memory observation:** In all three states, Cargo schedules `eve_server` (`lib --test`, `32.28–33.50 GiB`) and `it` (`test`, `17.65–17.76 GiB`) **simultaneously** (`start = 170–174s`), driving **`>50 GiB` combined RSS** from two `rustc` processes during a single workspace build. Splitting `eve-server` (and eventually sharding or splitting `it`) attacks both peak processes directly, and `eve_server` (`lib --test`) scales ~1:1 linearly with remaining `src` lines.

---

## 2. Measurement Table

**Host & settings (all rows identical):** the Linux build host (`2 x 24`-core Xeon, 96 threads, 236 GiB RAM), `rustc 1.99.0`, `cargo 1.99.0`, `mold 2.42.1`, `-j 12`, `CARGO_INCREMENTAL=0`, `sccache` disabled.

- One-file edit in remaining library: trivial 1-line statement edit in `crates/eve-server/src/services/lookup_svc.rs`, timed with warmed package-scoped deps via `cargo test -p eve-server --lib --no-run -j 12`.
- One-file edit in moved crate: trivial 1-line statement edit in `crates/eve-quasar-grpc/src/quasar_grpc/normalize_notices.rs` (Step A) and `crates/eve-esi/src/esi/character_routes.rs` (Step B), timed with warmed package-scoped deps via `cargo test -p <crate> --lib --no-run -j 12`.

| State | Cold build of workspace tests (`cargo build --workspace --tests --timings -j 12`): wall time & peak compiler memory per unit | After a one-file edit in `services/` of the remaining library: time to a runnable unit-test binary | After a one-file edit inside the moved crate: time to that crate's runnable unit tests |
|---|---|---|---|
| **Base (`origin/main` `fc7d79518`)** | **578.05s (`9m 37s`)**; peak unit RSS: **`eve_server` lib-test `33.50 GiB` (`34,306.5 MiB`, `404.20s`)**, `it` `17.76 GiB` (`214.42s`), `eve_server` lib `10.16 GiB` (`112.77s`), `eve_db` lib-test `3.52 GiB` (`34.86s`), `eve_db` lib `2.29 GiB` (`22.04s`), `eve_server` bin-test `0.82 GiB` (`2.80s`), `eve_server` bin `0.68 GiB` (`2.41s`) | **509.90s (`8m 29s`)** (`eve_server` lib `109.88s` / `10.18 GiB` + `eve_server` lib-test `399.68s` / `32.96 GiB`) | n/a |
| **After Step A (`8229ddf04`)** | **574.32s (`9m 34s`)**; peak unit RSS: **`eve_server` lib-test `32.65 GiB` (`33,429.8 MiB`, `402.47s`)**, `it` `17.72 GiB` (`217.79s`), `eve_server` lib `9.98 GiB` (`109.69s`), `eve_quasar_grpc` lib-test `0.97 GiB` (`4.39s`), `eve-server-bin` bin-test `0.81 GiB` (`2.84s`), `eve_quasar_grpc` lib `0.56 GiB` (`0.67s`) | **512.06s (`8m 32s`)** (`eve_server` lib `110.56s` / `9.87 GiB` + `eve_quasar_grpc` lib `0.72s` / `0.56 GiB` + `eve_server` lib-test `401.14s` / `33.03 GiB`) | **3.57s** (`eve_quasar_grpc` lib-test `3.39s` / `1.00 GiB` [`1,023.2 MiB`], 1 `rustc` invocation) |
| **After Step B (`c48a2ab84`)** | **560.05s (`9m 19s`)**; peak unit RSS: **`eve_server` lib-test `32.28 GiB` (`33,051.5 MiB`, `389.67s`)**, `it` `17.65 GiB` (`211.69s`), `eve_server` lib `9.93 GiB` (`109.42s`), `eve_esi` lib-test `1.34 GiB` (`9.03s`), `eve_quasar_grpc` lib-test `1.00 GiB` (`3.99s`), `eve-server-bin` bin-test `0.80 GiB` (`2.84s`), `eve_esi` lib `0.79 GiB` (`2.99s`), `eve_quasar_grpc` lib `0.56 GiB` (`0.68s`) | **511.61s (`8m 31s`)** (`eve_server` lib `113.17s` / `9.87 GiB` + `eve_quasar_grpc` lib `0.81s` / `0.51 GiB` + `eve_esi` lib `3.59s` / `0.75 GiB` + `eve_server` lib-test `398.12s` / `32.63 GiB`) | **8.33s** (`eve_esi` lib-test `8.14s` / `1.37 GiB` [`1,407.8 MiB`], 1 `rustc` invocation) |

### Supplementary Checks, Feature Forwarding, Test Suite Parity, and Line Counts

| Check / Metric | Base (`origin/main`) | After Step A | After Step B |
|---|---|---|---|
| `cargo check --workspace --tests -j 12` | **PASS** (exit 0, `226.45s` cold) | **PASS** (exit 0, `150.59s` warm) | **PASS** (exit 0, `146.03s` warm) |
| Feature forwarding (`cargo check -p eve-server-bin --features demo-seed,lock-rank,testkit`) | n/a | forwarded (`demo-seed`, `lock-rank`, `testkit`) | **PASS** (verified end-to-end across `eve-server-bin` → `eve-esi` + `eve-quasar-grpc` + `eve-server` + `eve-db` + `eve-proto`) |
| Full workspace tests (`cargo test --workspace --no-fail-fast`, `RUST_TEST_THREADS=8`) | `9,618 passed; 55 failed; 4 ignored` (`9,677` total, 57 targets) | `9,615 passed; 58 failed; 4 ignored` (`9,677` total, 59 targets) | `9,609 passed; 64 failed; 4 ignored` (`9,677` total, 61 targets) |
| `eve-server` `src/` lines (files) | `1,531,507` (`1,531`) | `1,521,107` (`1,520`) | `1,474,073` (`1,455`, `-57,434` / `-3.75%`) |
| `eve-server` `tests/` lines (files) | `585,058` (`581`) | `585,058` (`581`) | `585,058` (`581`) |
| `eve-server-bin` `src/` lines (files) | — | `3,808` (`2`) | `3,809` (`2`) |
| `eve-quasar-grpc` `src/` lines (files) | — | `6,619` (`11`) | `6,619` (`11`) |
| `eve-esi` `src/` lines (files) | — | — | `47,325` (`69`) |

#### Full Workspace Test Suite Comparison vs Base (`9,677` tests preserved across all three states — zero tests dropped or weakened)

- **Base failing set (`55` pre-existing failures on the Linux build host):** `12` in `eve-server --lib` and `43` in `eve-server --test it` (including host-missing tool checks `test_phase_t_t3_fuzz_targets_and_corpus_replay` [`cargo-fuzz`] and `test_phase_t_t5_coverage_and_mutation_tooling`, plus pre-existing Linux/8-thread test failures); `0` failures in `eve-db`, `eve-destiny`, `eve-dogma`, `eve-machonet`, `eve-proto`, `eve-sde`, `eve-testkit`, `eve-server --bin`, and `abyssal_real_client_sync`.
- **Unit-test conservation check:**
  - Base `eve-server --lib`: `5,820` (`5,808` passed + `12` failed); `eve-server --bin`: `17/17` passed.
  - Step A: `eve-server --lib` `5,793` + `eve-quasar-grpc --lib` `27` = **`5,820`**; `eve-server-bin` `17/17` passed.
  - Step B: `eve-server --lib` `5,617` + `eve-esi --lib` `176` (`176/176` passed!) + `eve-quasar-grpc --lib` `27` = **`5,820`**; `eve-server-bin` `17/17` passed.
- **Every difference in Step A vs Base (`4` new failures, `1` pre-existing `it` flake passed):**
  1. `eve_quasar_grpc`: `quasar_grpc::quasar_grpc_edges_tests::grpc_bf1344_03_gateway_telemetry_and_unauthenticated_warn_paths` — `Targets::new().with_target("eve_server", tracing::Level::WARN)` at `quasar_grpc_edges_tests.rs:748` missed warnings emitted under target `eve_quasar_grpc::quasar_grpc`.
  2. `eve_quasar_grpc`: `quasar_grpc::quasar_grpc_edges_tests::grpc_bf1344_03_notices_consume_teardown_does_not_repopulate_telemetry_after_reset` — same hardcoded `"eve_server"` `Targets` filter at `quasar_grpc_edges_tests.rs:934`.
  3. `eve_testkit`: `process_global_ratchet::tests::live_workspace_scan_matches_process_global_ratchet_cleanly` — `LAST_REJECTED_BEARER_WARN_UNIX` moved to `crates/eve-quasar-grpc/src/quasar_grpc/mod.rs:68`, not listed under crate `eve-quasar-grpc` in `process_global_ratchet.json`.
  4. `it`: `security_auditor_flags::test_s10_doc_reconciliation_and_labels` — `PLAN.md` still had relative link `./crates/eve-server/src/main.rs` (`security_auditor_flags.rs:817`).
  - *(Resolved pre-existing Base flake in `it`: `sovereignty_equinox_gameplay::equinox_mercenary_dens::test_sov_dev_indices_adm_vulnerability_live_entosis_and_command_nodes`.)*
- **Every additional difference in Step B vs Step A (`5` deterministic runtime-delegation failures + `1` pre-existing `it` flake; `eve_esi` passed `176/176`):**
  1. `eve_server --lib`: `server_core_cov_unit_tests::macho_listener_resolve_req_errors_session_change_and_sso_proxy` (`server_core_cov_unit_tests.rs:734`: got `404`, expected `200`).
  2. `eve_server --lib`: `sso::sso_edges2_tests::sso_wire_bytes_discovery_fallback_esi_delegation_and_bugs_routing` (`sso_edges2_tests.rs:67`: got `404`, expected `200`).
  3. `eve_server --lib`: `sso::sso_edges_tests::bug_attachment_semaphore_and_esi_router_state_are_isolated_per_context` (`sso_edges_tests.rs:187`: got `404`, expected `400`).
  4. `eve_server --lib`: `sso::sso_edges_tests::sso_esi_router_delegation_and_user_token_verify_edges` (`sso_edges_tests.rs:19`: got `404`, expected `200`).
  5. `eve_server --lib`: `sso::sso_extra_tests::test_sso_esi_delegation_authorize_edge_branches_and_tcp_100_continue_body_timeout` (`sso_extra_tests.rs:447`: got `404`, expected `200`).
  - All 5 fail for the exact same reason: they call `sso::handle_http_request*` on an ESI path without registering `eve_esi::register_sso_esi_delegate(&ctx)` (a runtime-only upward coupling invisible to static import analysis).
  - `eve_testkit`: `process_global_ratchet` now flags all 3 moved statics (`crates/eve-esi/src/esi/char_social_routes.rs:93 LEGACY_OPS`, `crates/eve-esi/src/esi/openapi.rs:66 PINNED_SPEC`, `crates/eve-quasar-grpc/src/quasar_grpc/mod.rs:68 LAST_REJECTED_BEARER_WARN_UNIX`).
  - *(Unrelated pre-existing `it` flake under 8 threads: `navigation_flight_and_docking::pve_incursions_and_homefront_suite::test_pve_mission_complete_escalations_and_expeditions`, courier station mismatch in `navigation_flight_and_docking.rs:3857`.)*

---

## 3. Step A.3 — Unit-Test Remedies Sample (`#1678` §5.5)

All four library unit-test files that imported `crate::quasar_grpc` yielded cleanly to **"move the test up with the module it really exercises"** — none required building test doubles from below — though three of the four were mixed multi-module test files that had to be split, and one revealed a cross-sibling-crate trap in Step B:

| File (Base location) | What it imported from `crate::quasar_grpc` | Remedy used | Cost & observations |
|---|---|---|---|
| `crates/eve-server/src/quasar_gateway_deep_extra_unit_tests.rs:9` | `use crate::quasar_grpc::*;` (only used by 1 of 4 tests: `http2_grpc_requests_notices_stream_jwt_variants_and_wire_coercion_mutants`, lines 285–579, plus 2 helpers `frame_grpc_msg`, `sign_hs256_jwt`) | **Move test up (split file):** moved the 1 test + 2 helpers into `crates/eve-quasar-grpc/src/quasar_grpc_moved_library_unit_tests.rs`; left 3 `quasar_gateway` tests in `eve-server`. | Low (~20 lines import cleanup in original file). Zero private `quasar_gateway` items needed; `normalize_quasar_any_payload` stayed `pub(crate)` inside `eve-quasar-grpc`. |
| `crates/eve-server/src/server_core_cov_unit_tests.rs:12` | `use crate::quasar_grpc::*;` (only used by 1 of 6 tests: `normalize_quasar_any_payload_covers_descriptor_and_wire_coercion`, lines 365–453, plus `make_field`) | **Move test up (split file):** moved the 1 test + `make_field` into `crates/eve-quasar-grpc/src/quasar_grpc_moved_library_unit_tests.rs`; left the other 5 core-module tests in `eve-server`. | Very low (~5 lines import cleanup). The moved test didn't even touch `eve-server`, and moving it up kept `normalize_quasar_any_payload` `pub(crate)`. |
| `crates/eve-server/src/services/quasar_sso_local_dev_jwt_security_tests.rs:9` | `frame_grpc_message`, `handle_quasar_grpc_connection` (used across all 4 tests, 828 lines) | **Move entire file up (`git mv`):** moved verbatim into `crates/eve-quasar-grpc/src/quasar_sso_local_dev_jwt_security_tests.rs`. | **Zero cost in Step A, cross-sibling collision in Step B:** line 7 also imported `crate::esi::{EsiHttpRequest, EsiRouter}` for a 6-line assertion (`lines 162–167`). In Step B this broke `eve-quasar-grpc` until `eve-esi` was added to `eve-quasar-grpc`'s `[dev-dependencies]` (DAG because `eve-esi` does not depend on `eve-quasar-grpc`). In production, cross-sibling tests belong in `tests/it/`. |
| `crates/eve-server/src/services/r6_t4_p0_security_tests.rs:8` | `frame_grpc_message`, `handle_quasar_grpc_connection` (used by its only test, `r6_t4_01_quasar_grpc_…`, lines 116–319) | **Move test up, keep shared helpers:** moved the 1 test + 2 local helpers into `crates/eve-quasar-grpc/src/quasar_grpc_moved_library_unit_tests.rs`; retained `pub(super)` helpers (`rpc_session`, `cert_item`) in `r6_t4_p0_security_tests.rs` because sibling `services/quasar_grpc_and_corp_security_tests.rs:5` glob-imports `use super::r6_t4_p0_security_tests::*;`. | Moderate: hidden sibling helper sharing (`quasar_grpc_and_corp_security_tests.rs` didn't touch `quasar_grpc` at all, yet depended on `r6_t4_p0_security_tests.rs` for helpers — and then hit `crate::esi` in Step B!). |

---

## 4. Step B — Compiler-Accurate Check of `layer_ratchet.json`

Running raw `cargo check --message-format=json` immediately after `git mv crates/eve-server/src/esi crates/eve-esi/src/esi` (before any cuts/shims) gave the first compiler-accurate check of `crates/eve-testkit/ratchets/layer_ratchet.json`:

| Scope | `layer_ratchet.json` budget (`* -> esi`) | Compiler E0432/E0433 error sites | Leaf imports expanded from those error sites | Accuracy verdict |
|---|---:|---:|---:|---|
| **Production (`eve-server --lib`)** | **35** (`social` 17, `runtime` 10, `structures` 4, `foundation` 3, `space` 1) | **32** (`31` `E0433` + `1` `E0432`) | **35** (`sso.rs:13` imports 2 items in 1 `use`; `fleet_social_persistence.rs:6` imports 3 items in 1 `use`: `32 + 1 + 2 = 35`) | **100% exact** (0 false positives, 0 false negatives) |
| **Unit tests (`eve-server --lib --tests` + `eve-quasar-grpc --tests`)** | **25** (`quasar` 7, `foundation` 6, `social` 6, `runtime` 2, `space` 2, `economy` 1, `meta` 1) | **23** (`22` `E0433` in `eve-server` + `1` `E0432` in `eve-quasar-grpc`) | **25** (`config_starter_state_deep_extra_unit_tests.rs:8` imports 2 items; `quasar_sso_local_dev_jwt_security_tests.rs:7` imports 2 items: `23 + 1 + 1 = 25`) | **100% exact** for static imports — **plus 5 runtime-only `sso`→`EsiRouter` test failures** invisible to static scanning |

### Layer-by-Layer Production Reference Breakdown & Real Remedies

| Layer (`layer_ratchet.json` count / compiler sites) | Files & lines | What was referenced | Spike shortcut used | Real production remedy |
|---|---|---|---|---|
| `runtime` (10 / 9) | `crates/eve-server/src/router/context.rs:93,184,685` | `EsiRuntimeState` field on `ServerContext` & `WeakServerContext` | **Moved down** into `crates/eve-server/src/esi_runtime_state.rs` (+ `EsiRouterSharedState`), re-exported from `eve-esi::esi::runtime_state` and `eve-esi::esi::router` | **Move down** (permanent): `ServerContext` fields must live in `runtime` or `eve-db` |
| `runtime` (10 / 9) | `crates/eve-server/src/bug_reporting.rs:498,1359`, `lifecycle.rs:94,100`, `log_ring_buffer.rs:99` | `format_iso8601_utc`, `civil_from_unix` | Copied 35-line pure date helpers into `crates/eve-server/src/esi_spike_shims.rs` (kept `esi/sample_routes.rs` byte-identical) | **Move down** into `eve-server` time utility module and re-export from `esi::sample_routes` |
| `runtime` (10 / 9) | `crates/eve-server/src/sso.rs:13` (`EsiHttpRequest`, `EsiRouter`, used at line 619) | `delegate_to_esi_router` HTTP fallback on port `26004` | **Startup-registration port hook** `ServerContext::esi_http_delegate` (`EsiHttpDelegateSlot`), wired in `eve-server-bin/src/main.rs` via `eve_esi::register_sso_esi_delegate(&ctx)`; returns `404` when unregistered | **Port trait + startup registration** in `eve-server-bin`, plus move the 5 SSO→ESI delegation tests up to `eve-esi` / `tests/it` |
| `social` (17 / 15) | `crates/eve-server/src/services/corp_gov_delegation.rs:308`, `corp_registry_ops.rs:531`, `fleet_social_corp_gov.rs:1362`, `fleet_social_corp_tail.rs:318`, `fleet_social_corps.rs:65` | `CORP_ROLE_DEFINITIONS`, `decode_corp_roles` | **Real fix applied directly:** pointed straight to `crate::domain::corp_governance::{CORP_ROLE_DEFINITIONS, decode_corp_roles}` (already defined there; `esi::corp_governance_routes` was just a re-export!) | Already done (`domain::corp_governance` is in `foundation`) |
| `social` (17 / 15) | `crates/eve-server/src/services/character_contacts.rs:5`, `character_gm_tools.rs:1799`, `fleet_social_mail.rs:515,516`, `fleet_social_persistence.rs:6,235,300,301,306,651` | `EsiRuntimeState`, `EsiContactEntry`, `EsiMailLabel`, `EsiContactNotification` | Redirected to `crate::esi_runtime_state::*` | **Move down** (resolved automatically once `EsiRuntimeState` lives in `runtime`/`eve-db`) |
| `structures` (4 / 4) | `crates/eve-server/src/services/sov_gameplay_entosis.rs:192,975`, `sov_gameplay_entosis_capture.rs:145`, `structure_upwell_ops.rs:457` | `sov_structure_type_ids(&ctx.sde)` | Copied 15-line SDE query into `crates/eve-server/src/esi_spike_shims.rs` (kept `esi/sov_fw_routes.rs` byte-identical) | **Move down** into `eve-sde` or `services::sov_gameplay` |
| `foundation` (3 / 3) | `crates/eve-server/src/services/serverops_cluster.rs:1741,1749,1750` | `compute_industry_system_cost_indices`, `BASELINE_SYSTEM_COST_INDEX` | Copied 70-line pure SCI helper into `crates/eve-server/src/esi_spike_shims.rs` (kept `esi/economy_industry_routes.rs` byte-identical) | **Move down** into `services::industry_pi` or `domain` |
| `space` (1 / 1) | `crates/eve-server/src/services/nav_warp_interdiction.rs:331` | `cached_base_jump_adjacency(ctx)` | Copied 20-line `SdeRegistry::get_or_init_derived` helper into `crates/eve-server/src/esi_spike_shims.rs` (kept `esi/universe_routes.rs` byte-identical) | **Move down** into `eve-sde` |

### Unit-Test Upward ESI References (25 leaf imports / 23 sites)

- **10 files (11 sites / 12 leaf imports)** only imported `crate::esi::runtime_state::*` (`config_starter_state_deep_extra_unit_tests.rs:8`, `domain/domain_unit_tests.rs:930`, `services/character_contacts_edges2_tests.rs:406`, `character_contacts_extra_unit_tests.rs:727`, `character_contacts_helpers_cov_unit_tests.rs:7`, `fleet_social_chat_tests.rs:1187`, `fleet_social_persistence_extra_unit_tests.rs:5`, `fleet_social_persistence_tests.rs:118`, `wallet_services_ext_tests.rs:684`, `sp6_lifecycle/cluster_tick_downtime_extra_unit_tests.rs:485,623`) → resolved cleanly by pointing to `crate::esi_runtime_state::*`.
- **1 file (5 sites / 5 leaf imports):** `crates/eve-server/src/domain/parity_tests.rs` (1,685 lines) → `git mv` entire file byte-identically into `crates/eve-esi/src/domain_parity_tests.rs`.
- **3 files (6 sites / 6 leaf imports):** `services/quasar_achievements_ops_tests.rs:281,282,289`, `services/quasar_grpc_and_corp_security_tests.rs:7,8`, `services/r8_shard_c_security_regression_tests.rs:7` → split the 1 ESI-calling test out of each file (3 tests total) into `crates/eve-esi/src/esi_moved_library_unit_tests.rs`. *(Note: `quasar_achievements_ops_tests.rs:2` also imported `#[cfg(test)]` helper `test_ctx_and_clock` from another service's test module `fleet_social_fleet_ops_tests`, which became inaccessible across crate boundaries and had to be inlined in 4 lines.)*
- **1 cross-sibling file (1 site / 2 leaf imports):** `crates/eve-quasar-grpc/src/quasar_sso_local_dev_jwt_security_tests.rs:7` → added `eve-esi` to `eve-quasar-grpc`'s `[dev-dependencies]` and changed `crate::esi::` to `eve_esi::esi::`.

---

## 5. Shortcut Inventory

Every shortcut taken on `spike/1679-trial-split` (none of these merge):

| File & line | What was stubbed / duplicated / cut | Why | Real remedy |
|---|---|---|---|
| `crates/eve-server/src/esi_spike_shims.rs:1-165` | Duplicated 4 pure helper clusters (`format_iso8601_utc`/`civil_from_unix`, `sov_structure_type_ids`, `compute_industry_system_cost_indices`/`BASELINE_SYSTEM_COST_INDEX`, `cached_base_jump_adjacency`) | Keep the 4 owning `crates/eve-esi/src/esi/*.rs` files 100% byte-identical while letting `eve-server` compile and run identically | Move each helper down once into `eve-server`/`eve-sde` and re-export from `eve-esi` |
| `crates/eve-server/src/sso.rs:602-621` + `crates/eve-server/src/esi_spike_shims.rs:140-165` | Replaced direct `EsiRouter::for_sso` call with `ServerContext::esi_http_delegate` (`EsiHttpDelegateSlot`), returning `404` when unregistered; registered in `crates/eve-server-bin/src/main.rs:98` | Break `runtime -> esi` cycle; leaves 5 `eve-server` unit tests failing with `404` because `eve-server` lib tests cannot register `eve-esi` | Keep the port-trait registration in `eve-server-bin`; move the 5 SSO→ESI end-to-end delegation tests up into `eve-esi` or `tests/it`, and test `sso`'s delegation plumbing with a stub delegate |
| `crates/eve-esi/src/esi/runtime_state.rs` & `crates/eve-esi/src/esi/router.rs:15-17` | Edited 2 of the 66 moved `esi/` files to re-export `EsiRuntimeState` and `EsiRouterSharedState` from `crate::esi_runtime_state` | Required by Rust type identity (`ServerContext::esi_state`) — cannot be avoided while `ServerContext` owns `esi_state` | Move `esi_runtime_state.rs` down in a prep PR *before* moving `esi/` so the move PR itself stays 100% byte-identical |
| `crates/eve-quasar-grpc/Cargo.toml:31` & `crates/eve-quasar-grpc/src/quasar_sso_local_dev_jwt_security_tests.rs:7` | Added sibling `[dev-dependencies] eve-esi` to `eve-quasar-grpc` | Keep the 6-line ESI assertion inside `quasar_sso_local_dev_jwt_security_tests.rs` intact without weakening the test | Move cross-protocol tests spanning sibling crates into `tests/it/` (or split the 6-line ESI assertion into `eve-esi`) |
| `crates/eve-quasar-grpc/src/quasar_grpc/quasar_grpc_edges_tests.rs:748,934` | Left byte-identical (`with_target("eve_server", ...)`), leaving 2 tests failing | Required by Step A.2 ("file contents unchanged") and proved the `tracing` target trap empirically | Change `"eve_server"` to `env!("CARGO_CRATE_NAME")` in a prep PR before moving, and update `main.rs:41` `EnvFilter` |
| `PLAN.md`, `crates/eve-testkit/ratchets/*.json` | Left untouched (leaving `security_auditor_flags::test_s10_doc_reconciliation_and_labels` and `process_global_ratchet` failing) | Required by contract ("Tooling breakage survey: list only; fix nothing") | Handled by the Phase 0 move-manifest script and multi-crate ratchet refactor |

---

## 6. Step B Visibility Widening, Macro, `impl`, and `#[path]` Counts

- **`pub(crate)` → `pub` widenings:** **0** in Step A; **61** in Step B across **13** modules (`34` top-level items/modules/re-exports + `27` struct fields).
  - **Breakdown by cause:** **36** widenings required by production `eve-esi` code; **25** widenings (`41%`) required solely by moved unit tests in `eve-esi` directly mutating `ctx.social_extras` / `ctx.fleet_extras` or constructing `MailingListState` / `CalendarEventState` struct literals.
- **Macros needing `#[macro_export]` / `$crate::`:** **0** (Step A: `0`, Step B: `0`).
- **Inherent `impl` blocks that had to move:** **0** (Step A: `0`, Step B: `0`).
- **`#[path]` test attributes that stopped resolving:** **0** (Step A: `0` of 2, Step B: `0` of 24; keeping `src/quasar_grpc/` and `src/esi/` as directories under `src/lib.rs` preserved every relative `#[path = "..."]`).

### Top 10 (All 13) Modules with `pub(crate)` → `pub` Widenings

| Rank | Module | Widenings | Items / fields widened |
|---:|---|---:|---|
| 1 | `crates/eve-server/src/services/fleet_social_persistence.rs` | **30** | `MailingListState` (+ 10 fields), `CalendarEventState` (+ 11 fields), `SocialExtrasState` (+ 4 fields: `mailing_lists`, `mail_headers_meta`, `blocked`, `calendar_events`), `CalendarEventResponseMeta`, `update_calendar_response_from_esi` |
| 2 | `crates/eve-server/src/services/mail_notify.rs` | **7** | `SentMail`, `record_mail_meta`, `emit_mail_sent`, `emit_mail_deleted`, `emit_mail_updated_by_external`, `emit_labels_created_by_external`, `emit_event_response_by_external` |
| 3 | `crates/eve-server/src/services/fleet_social_notify.rs` | **6** | `options_keyval`, `emit_member_changed`, `emit_options_changed`, `emit_motd`, `emit_fleet_member_removed`, `emit_fleet_session_cleared` |
| 4 | `crates/eve-server/src/services/fleet_social.rs` | **4** | `mod fleet_social_access_group_bookmarks`, `mod fleet_social_chat`, `mod fleet_social_fleets`, `use fleet_social_persistence::update_calendar_response_from_esi` |
| 5 | `crates/eve-server/src/services/fleet_social_fleets.rs` | **3** | `FleetExtrasState` (+ 2 fields: `voice_enabled`, `loot_logging`) |
| 6 | `crates/eve-server/src/router/context.rs` | **2** | `ServerContext::fleet_extras`, `ServerContext::social_extras` |
| 7 | `crates/eve-server/src/services/fleet_social_access_group_bookmarks.rs` | **2** | `AccessLevel`, `folder_access_level` |
| 8 | `crates/eve-server/src/services/quasar_space_services.rs` | **2** | `maptags_cdn_version`, `encode_universe_maptags_flatbuffer` |
| 9 | `crates/eve-server/src/services/fleet_social_chat.rs` | **1** | `use super::fleet_social_persistence::{CalendarEventState, SocialExtrasState}` |
| 10 | `crates/eve-server/src/services/industry_facilities_bps.rs` | **1** | `NPC_STATION_INDUSTRY_TAX_RATE` |
| 11 | `crates/eve-server/src/services/jump_clone_names.rs` | **1** | `skill_queue_entry_duration_with_attrs` |
| 12 | `crates/eve-server/src/services/quasar_career_goals.rs` | **1** | `record_career_sub_kind` |
| 13 | `crates/eve-server/src/services/quasar_cosmetics_skinr.rs` | **1** | `encode_title_definitions_flatbuffer` |

---

## 7. Tooling Breakage Survey (Observed — Nothing Fixed)

One line per broken or silently-blind tool/scanner observed against the multi-crate Step B tree:

- **`.agents/skills/evomu-adversarial-review/scripts/preflight.py --early-only`** | Fails with 3 `RATCHET_PROCESS_GLOBAL` errors on moved statics (`crates/eve-esi/src/esi/char_social_routes.rs:93`, `crates/eve-esi/src/esi/openapi.rs:66`, `crates/eve-quasar-grpc/src/quasar_grpc/mod.rs:68`) and only checks `^crates/eve-server/tests/[^/]+\.rs$` for `NEW_STANDALONE_TEST_BINARY` (`line 441`) | Apply move-manifest updates to `process_global_ratchet.json` and generalize `NEW_STANDALONE_TEST_BINARY` across all `crates/eve-*/tests/` roots.
- **`.agents/skills/evomu-adversarial-review/scripts/ratchet_checks.py`** | Hard-codes `crates/eve-server/src` in `check_arch_debt_ratchet`, `check_stringly_error_bypass_ratchet`, `check_system_lifecycle_ratchet`, `check_untyped_user_error_ratchet`, `check_test_fixture_ratchet`, and `client_compat` (`lines 1669,1810,2973,3012,3148,3226,3365,3571`), so all 6 returned **0 findings (silent blind spot)** for moved crates while `check_process_global_ratchet` failed with 3 findings | Walk all server-family crate source roots (`crates/eve-server*/src`, `crates/eve-quasar-grpc/src`, `crates/eve-esi/src`, …) and key baselines by repo-relative paths.
- **`.agents/skills/evomu-adversarial-review/scripts/run_review.py` (`derive_affected_test_commands`)** | Emits **`cargo test -j 4 -p eve-server-bin --lib`** (fails on a binary-only crate with no lib target!); hard-codes `crates/eve-server/src/` (`lines 656,876,902,918,1081,1096`) so edits inside `eve-esi`/`eve-quasar-grpc` miss reverse-dep `tests/it` selection and `notify_registry`/`pb`/`client_contract` sentinels; still injects `eve-server --lib quasar_grpc` at `line 1031` | Inspect target kinds (`lib` vs `bin`) from `Cargo.toml`/`cargo metadata`, index reverse deps across all server crates, and emit dependent-crate sentinels.
- **`.agents/skills/evomu-adversarial-review/scripts/tighten_ratchets.py`** | Hard-codes `crates/eve-server/src` and `services/`-relative keys when rewriting ratchet baselines (`lines 190–331`) | Share the multi-crate source-root discovery and repo-relative key schema with `ratchet_checks.py` and `eve-testkit`.
- **`.agents/skills/evomu-adversarial-review/scripts/metrics/{coverage.py,hollow.py,padding.py,stubs.py}`** | All 4 hard-code `glob.glob(f"{ROOT}/crates/eve-server/src/services/*.rs")`, silently excluding services moved into domain crates | Glob across all registered server-crate source roots instead of only `crates/eve-server/src/services/`.
- **`crates/eve-testkit/src/layer_ratchet.rs` (+ `layer_ratchet.json`)** | Hard-codes `../eve-server/src` (`line 174`) and only resolves `crate::`/`eve_server::` prefixes (`line 481`), causing the entire `esi` row to read **`0`** after Step B; also silently classifies new top-level modules (`esi_runtime_state.rs`, `esi_spike_shims.rs`) as `service_default = "meta"`, inflating `runtime->meta` (`23 → 34`) | Scan all server-family crates, map crate names (`eve_esi::`, `eve_quasar_grpc::`, …) to layers, and fail loudly on unclassified top-level modules.
- **`crates/eve-testkit/src/process_global_ratchet.rs` (+ `process_global_ratchet.json`, 34 entries)** | Already scans all `crates/*/src/`, so `live_workspace_scan_matches_process_global_ratchet_cleanly` **failed** immediately on all 3 moved statics whose JSON entries still specify `crate: "eve-server"` | Key by repo-relative path (or update `(crate, rel_file)` via the move-manifest script on every move track).
- **`crates/eve-testkit/src/arch_debt_ratchet.rs` & `arch_debt_ratchet_corp_roles.rs` (+ `arch_debt_ratchet.json`, 1,006 non-repo-relative keys)** | Hard-codes `../eve-server/src` (`line 142`) and `path_include: "services/"`; passed silently while leaving 6 stale entries (`quasar_grpc/mod.rs`, 3 `esi/*`, 2 `main.rs`) unmonitored | Scan all server crates, convert all 1,006 keys to repo-relative paths, and match service crates in `path_include`.
- **`crates/eve-testkit/src/classification_ratchet.rs` (+ `classification_ratchet.json`, 558 non-repo-relative keys)** | Hard-codes `crates/eve-server/src` (`lines 100,197`); passed silently while leaving 8 stale entries (`7` `esi/*`, `1` `main.rs`) unmonitored | Scan all server crates and convert all 558 keys to repo-relative paths.
- **`crates/eve-testkit/src/client_compat_ratchet.rs` (+ `client_compat_ratchet.json`, 461 bare `tests/it` keys + 1 repo-relative)** | Hard-codes `../eve-server` and `../eve-server/tests/it` (`lines 91,94,327,384`); passed silently with 2 `quasar_grpc_*` entries still tied to `eve-server/tests/it` | Scan all server crates and standardize all 462 keys to repo-relative paths.
- **`crates/eve-testkit/src/client_contract.rs` (+ `untyped_user_error_ratchet.json`, 64 non-repo-relative keys)** | Hard-codes `crates_dir.join("eve-server/src")` (`line 2452+`) for `scan_untyped_user_error_per_file`; passed silently without scanning moved crates | Scan all server crates and convert all 64 keys to repo-relative paths.
- **`crates/eve-testkit/src/quantity_cast_ratchet.rs` (+ `quantity_cast_ratchet.json`, 14 `services/`-relative keys)** | Hard-codes `crates/eve-server/src/services/` (`lines 98–102`); passed silently without scanning moved crates | Scan all server service crates and convert all 14 keys to repo-relative paths.
- **`crates/eve-testkit/src/notify_ratchet.rs` (`raw_notify_ratchet.json`)** | Hard-codes `../eve-server/src` (`line 42`); passed silently without scanning moved crates for raw notifications | Scan all server-family crate `src/` trees.
- **`crates/eve-testkit/src/slash_domain_guard.rs`** | Hard-codes `crates/eve-server/src` (`line 57`); passed silently without scanning moved crates | Scan all server-family crate `src/` trees.
- **`crates/eve-testkit/src/system_lifecycle_ratchet.rs` (`system_lifecycle_ratchet.json`)** | Hard-codes `crates/eve-server/src` (`line 93`) and `path_include: "services/"`; passed silently without scanning moved crates | Scan all server-family crate `src/` trees and generalize `path_include`.
- **`crates/eve-testkit/src/test_fixture_ratchet.rs` (`test_fixture_ratchet.json`, 166 repo-relative keys)** | Keys are already repo-relative, but `default_server_src_dir`/`default_it_dir` (`lines 49–53`) only scan `../eve-server/{src,tests}`; unit tests moved into `eve-quasar-grpc`, `eve-esi`, `eve-server-bin` are no longer scanned | Walk all server crates' `src/` and `tests/` directories.
- **`crates/eve-testkit/src/client_harness.rs` (`RawDispatchRatchet`)** | Hard-codes `../eve-server/tests/it` (`line 904`); still works while `tests/it` stays in `eve-server`, breaks if `tests/it` moves to `crates/eve-it` | Point to the integration-test crate root once `tests/it` moves.
- **`crates/eve-proto/src/pb.rs:1273` (`raw_encode_field_ratchet_enforced_on_eve_server_src`)** | Hard-codes `../eve-server/src` (outside `eve-testkit`!); silently stops scanning `eve-quasar-grpc` and `eve-esi` for raw `encode_*_field` calls | Scan all server-family crates under `crates/`.
- **`crates/eve-server/src/router/{rpc_error_facts_domain_services_tests.rs:1088,rpc_error_facts_services_closure_tests.rs:78,rpc_error_facts_t3a_tests.rs:540,rpc_registry.rs:230,rpc_registry_tests.rs:121,slash_registry_tests.rs:440+}`** | Hard-code `Path::new(env!("CARGO_MANIFEST_DIR")).join("src")` and `crates/eve-server/src/`-relative file paths in `rpc_registry`; still passed for `quasar_grpc`/`esi` only because neither defines machoNet `RPCS`, but will break as soon as any service module moves out of `eve-server` | Resolve server crate roots via workspace root (`../..`) and key `rpc_registry` file metadata by repo-relative paths.
- **`crates/eve-server/tests/it/security_auditor_flags.rs:817` (`test_s10_doc_reconciliation_and_labels`)** | **Failed** because `PLAN.md` contained `./crates/eve-server/src/main.rs` | Include `PLAN.md` and `docs/**/*.md` in the Phase 0 move-manifest path rewriter.
- **`crates/eve-db/lock_rank_ratchet.txt`** | Uses repo-relative paths (`crates/eve-server/src/...`, `crates/eve-server/tests/it/...`); unaffected by `quasar_grpc`/`esi` moves today, will fail as soon as a ratcheted service file or `tests/it` moves | Include `crates/eve-db/lock_rank_ratchet.txt` in the Phase 0 move-manifest rewriter.
- **`tools/launch_client.py:112`** | Instructs `cargo run --release -p eve-server`, which fails once `eve-server` is library-only (note `tools/client-harness/playtester.py:2456` uses `cargo build --bin eve-server`, which continues to work) | Update to `cargo run --release --bin eve-server` (or `-p eve-server-bin`).

---

## 8. Contradictions and Refinements to `#1678`

1. **`#1678` §5.5 (keeping `tests/it` inside `crates/eve-server` via `[dev-dependencies]`):** Technically compiles and runs, **but contradicts the goal of speeding up `eve-server` unit-test iteration.** Because `eve-server` has both a self-dev-dep (`eve-server = { path = ".", ... }`) and upward `[dev-dependencies]` on every moved crate (`eve-quasar-grpc`, `eve-esi`), `cargo test -p eve-server --lib --no-run` compiles `eve_server` (`lib`, `113s`) + every upward dev-dep crate **before** compiling `eve_server` (`lib --test`, `398s`). Moving `tests/it` into a separate top-level crate (`crates/eve-it`) and removing `eve-server`'s self-dev-dep should move earlier in the plan (before splitting big service layers), and immediately cuts ~110s off every `eve-server --lib` build.
2. **`#1678` §5.3 (re-export pattern at new crate root):** Do **not** glob-re-export `pub use <moved_mod>::*;` at the new crate root alongside `pub(crate) use eve_server::*;` — submodule names inside moved families (`esi::router`) collide with top-level `eve-server` modules (`eve_server::router`), causing `E0659` ambiguity across the whole crate. Use `pub mod <family>;` plus explicit non-colliding re-exports only.
3. **`#1678` / `#1679` Phase 0 byte-identical move gate vs `ServerContext` typed fields and `tracing` targets:**
   - **Typed fields on `ServerContext`:** Any state struct stored directly as a typed field on `ServerContext` (`esi_state`, `combat_ephemeral`, `active_fuel_reserves`, `fleet_extras`, `social_extras`, `cluster_misc_state`, `cluster_state`, `alert_telemetry`, `npc_spawns` in `crates/eve-server/src/router/context.rs:88-105`) **cannot** move upward into a new crate unchanged; it must be split/moved down in a prep commit *before* the byte-identical move commit.
   - **Hardcoded `"eve_server"` `tracing` targets and `main.rs:41` `EnvFilter`:** Byte-identical moves silently change `tracing` targets from `eve_server::…` to `<new_crate>::…`, breaking `Targets::with_target("eve_server", ...)` tests (`quasar_grpc_edges_tests.rs:748,934`) and silently dropping production logs under `main.rs:41`'s `"eve_server=info,eve_destiny=info"` default filter. Prep commits must switch hardcoded `"eve_server"` filters to `env!("CARGO_CRATE_NAME")` and broaden `main.rs`'s default `EnvFilter`.
4. **Runtime-only upward couplings invisible to `layer_ratchet.json`:** Even though `layer_ratchet.json` was **100% accurate** on static imports (`35/35` production, `25/25` unit tests), **5 `eve-server` unit tests** (`server_core_cov_unit_tests`, `sso_edges_tests`, `sso_edges2_tests`, `sso_extra_tests`) failed at runtime after Step B because they exercised `sso.rs::delegate_to_esi_router` dynamically without importing `crate::esi`. Expect similar runtime-only couplings wherever dispatch/router hooks are inverted via startup registration.
5. **Cross-sibling unit tests and cross-service `#[cfg(test)]` helpers (`#1678` §5.5):** Moving `quasar_sso_local_dev_jwt_security_tests.rs` up to `eve-quasar-grpc` worked in Step A, then broke in Step B because it also tested `EsiRouter`. Likewise, `quasar_achievements_ops_tests.rs:2` imported a `#[cfg(test)]` helper (`test_ctx_and_clock`) from `fleet_social_fleet_ops_tests`, which disappears across crate boundaries. Shared test builders (`test_ctx_and_clock`, etc.) should live behind `feature = "testkit"` in `eve-server` (or `eve-testkit`), and cross-sibling tests should move to `tests/it`.
6. **Extra hidden dependency / scanner coupling outside `eve-testkit`:**
   - `crates/eve-testkit/Cargo.toml:23` dev-depends on `eve-server` (for `tests/property_coverage_suite.rs`), forcing even `cargo test -p eve-testkit --lib` to recompile `eve-server` (`lib`, `1m 52s`) whenever `eve-server` changes.
   - `crates/eve-proto/src/pb.rs:1273`, 6 `crates/eve-server/src/router/*_tests.rs` files, and 4 `.agents/.../scripts/metrics/*.py` scripts also hard-code `crates/eve-server/src/` in addition to the 15 `eve-testkit` scanners listed in `#1679`.
   - `layer_ratchet.rs` defaults unknown top-level modules to `service_default = "meta"` rather than failing, so adding new runtime modules (`esi_runtime_state.rs`, `esi_spike_shims.rs`) silently inflates `runtime->meta` unless added to `layer_ratchet.json`'s `top_level` map.
