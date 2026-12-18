# onix-darwin Agent Notes

## Project
- Unified Linux/NixOS <-> Apple/Darwin/iOS interoperability flake (`OnixResearch/onix-darwin`).
- Combines the best open-source pieces across every device class behind one `Apache-2.0` per-app Wayland presentation protocol (`onix-ios-window-v1`) and one `Apache-2.0` CLI/MCP control plane (`agent-sim`).
- **Hard invariants**:
  1. Zero proprietary Apple binaries (IPSWs, DMGs, IPAs, SDKs, kernelcaches, SPTM/TXM) in git, `/nix/store/`, or CI.
  2. Strict License Firewall (`LICENSES/FIREWALL.md`): never link `Apache-2.0`, `APSL-2.0`, `GPL-2.0-only`, `GPL-3.0-or-later`, and `AGPL-3.0-or-later` into a single binary.
  3. Never vendor or add flake inputs for unlicensed repos (`vinitjogani/runway`, `oosexgang/xnu-opencore`).

## Layout
- `flake.nix` — per-system `packages`, `checks`, `lib`, `nixosModules`, `devShells` (`x86_64-linux`, `aarch64-linux`, `aarch64-darwin`)
- `lib/` — pure Nickel contracts (`xnulinux.ncl`, `darwin-vm.ncl`, `kernarium.ncl`, ...)
- `nix/` — Nix builders, packages (`nix/packages/`), checks (`nix/checks/`), modules (`nix/modules/`), carrier & bridge sources (`nix/kernarium-ios/`, `nix/ios-window-bridge/`)
- `bridges/` — out-of-process `onix-ios-window-v1` backend surface bridges (`x86sim-surface-bridge/`, `vphone-surface-bridge/`, ...)
- `control/` — `Apache-2.0` CLI/MCP control plane & BYO vault verifier (`onix-apple-vault`, `agent-sim`)

## Checks
- `nix build .#checks.<sys>.license-firewall` — enforces zero unlicensed inputs and license boundary hygiene
- `nix build .#checks.<sys>.zero-apple-binaries` — scans repository and package closures for forbidden Apple binary artifacts
- `nix build .#checks.<linux>.ios-window-bridge-smoke` — verifies `onix-ios-window-v1` BGRA, JPEG, dmabuf `SCM_RIGHTS`, `.desktop`, and `xnulinux` bridge roundtrip
- `nix build .#checks.aarch64-darwin.ios-window-host-smoke` — verifies macOS `ScreenCaptureKit` host daemon framing & bidirectional `quit`

## Engineering & Code-Quality Invariants

- **Move bug classes to compile-time errors**: Whenever fixing a runtime bug caused by a silent fallback (`sentinel_fallback`), wildcard catch-all (`_ =>`), implicit placeholder default (`explicit_defaults`), ignored `Result` / `#[must_use]` return value (`ignored_result`), unbounded buffer/collection growth (`unbounded_collection_growth`), stringly-typed dispatch, or swapped primitive arguments (`ambiguous_params`, `numeric_units`), encode the invariant in the type system so the bug class cannot compile again (exhaustive `match` over typed enums without silent wildcards, `const` invariant assertions, `#[must_use]` on fallible APIs, domain newtypes, explicit constructors, and bounded capacities).
- **Never paper over safety lints with suppressions**: Do not add new `#[allow(...)]` suppressions for bug-class lints (`catch_all_on_enum`, `foreign_enum_catch_all`, `state_machine_exhaustiveness`, `sentinel_fallback`, `ignored_result`, `unbounded_collection_growth`, `explicit_defaults`, `no_unwrap`, `no_panic`, `unchecked_narrowing`, `raw_arithmetic_overflow`). When touching a file with legacy suppressions, burn them down by fixing the root cause; once a lint reaches zero across a workspace, add it to the repo's CI / Octet forbidden-suppression ban list with a negative self-test.
- **Extract toward hexagonal / FCIS & share pure cores**: Whenever fixing a bug or editing a file, look for pure domain logic, state transitions, wire/data facts, or policies that can be extracted into a framework-free Functional Core behind explicit hexagonal ports/adapters (checked with Vein structural seams and Octet `core_source_scopes`). Share pure cores across components (e.g., server & client) instead of duplicating wire constants or rules, and keep the base runtime a composable engine with domain features built as plugins over engine ports.
- **Ratchet structural & concurrency bounds downward**: Treat schedule/concurrency ceilings (exclusive systems, sync barriers), structural seam ceilings (Vein), and file-size god-module boundaries as one-way ratchets — never raise a ceiling to work around a feature; instead convert to typed/parallel boundaries or decompose into cohesive submodules and tighten the ceiling constant when lowered.
- **Determinism at the core, effects at the shell**: Keep wall-clock time (`ambient_clock`), randomness (`ambient_random`), environment variables (`ambient_env`), and I/O at the imperative shell behind explicit ports/resources so pure cores remain deterministic and unit-testable without mocks, sockets, or GPUs.

## Cross-Repo Rising-Tide Mandate

- **Never work around upstream bugs locally — fix them upstream:** Whenever an experiment, workflow, or integration uncovers a bug, missing primitive, performance bottleneck, or ergonomic gap in any of our repositories (`OnixResearch/*`, `onixcomputer/*`, `brittonr/*` — including `lattice`, `kiln`, `mneme`, `cairn`, `vein`, `octet`, `noble-lang`, `onix-core`, `OnixOS`, `rsi-lab`, and all `*-lab` repos), spawn a dedicated swarm worker (with a narrow Kiln claim) to fix it upstream in that repository with regression tests and merge to `main`, then immediately update the consuming repository and verify end-to-end.
- **No silent local workarounds:** Do not leave permanent monkey-patches or copy-pasted fallbacks in one repo for defects that belong in another owned repo; every improvement compounds across the entire ecosystem (*rising tides raise all ships*).

## Lattice-First Orchestration Mandate

- **Orchestrate multi-step & multi-lab workflows in Lattice (`*.ncl`), not Python or Bash glue:** Whenever a workflow chains two or more stages, invokes multiple `OnixResearch/*-lab` or fleet binaries, fans out parallel checks/arms, or branches on pass/fail/promotion gates, author and run it as a typed **Lattice Nickel DAG (`*.ncl`)** via `lattice` (calling compiled Rust CLIs directly from Lattice nodes, using native `Condition`, `Merge(All)`, and `Merge(First)` edges) rather than writing sequential Python or Bash orchestrator scripts.
- **Keep leaf helpers thin and atomic:** Python or shell scripts are strictly for single-node atomic compute/adapters (e.g., thin JSON formatting, GPU worker kernels, or single-stage unit logic), never for multi-stage pipeline orchestration, ad-hoc retry loops, or stringing together multiple lab tools.
- **Fix Lattice upstream when orchestration hits a gap:** If a workflow cannot be expressed cleanly in Lattice (e.g., missing node policy, timeout/resume behavior, or conditional merge edge case), apply the **Cross-Repo Rising-Tide Mandate** — fix it upstream in `OnixResearch/lattice` with regression tests and merge to `main` instead of falling back to Python/Bash orchestration.
