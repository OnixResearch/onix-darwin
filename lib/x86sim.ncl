# SPDX-License-Identifier: Apache-2.0
# x86Sim + agent-sim deployment contracts (`x86_64-linux`).
#
# Models an x86_64 Linux workstation or CI host running Apple ARM64 simulator
# workloads via x86Sim (GPL-3.0-or-later, Darling + dynarmic JIT/AOT) driven
# out-of-process by Apache-2.0 `agent-sim` and `onix-x86sim-surface-bridge`.
#
# Enforces:
# - `arch == 'x86_64` (x86Sim does not execute on aarch64 hosts);
# - valid `runtime_family` (`'ios | 'ipados | 'tvos | 'watchos | 'visionos`);
# - valid `fidelity` (`'compact | 'default | 'high`);
# - `wayland_bridge` configuration speaking `onix-ios-window-v1` out-of-process;
# - license firewall: `agent_sim.gpl_patches_stripped == true`;
# - zero `/nix/store/` paths and zero secret markers in BYO runtime paths;
# - non-empty `non_claims`.
let contracts = import "contracts.ncl" in
let _has = fun field record => std.is_record record && std.record.has_field field record in
let _is_public_ref = contracts._is_valid_public_ref in
let _NonEmptyString = contracts.NonEmptyString in

let _default_non_claims = [
  "x86Sim executes Apple simulator runtimes via Darling + dynarmic on x86_64-linux; no physical Apple Silicon hardware attestation claim",
  "Apple simulator runtimes and IPAs are operator-supplied BYO assets outside the Nix store; onix-darwin never ships or caches them",
  "x86Sim (GPL-3.0-or-later) stays strictly out-of-process behind simfb SFBR shm, simhid.sock, and CLI boundaries",
]
in

let _X86simArch = [| 'x86_64, 'aarch64 |] in
let _X86simRuntimeFamily = [| 'ios, 'ipados, 'tvos, 'watchos, 'visionos |] in
let _X86simFidelity = [| 'compact, 'default, 'high |] in
let _X86simGpuBackend = [| 'vulkan, 'lavapipe |] in

let _valid_runtime_families = ['ios, 'ipados, 'tvos, 'watchos, 'visionos] in
let _valid_fidelities = ['compact, 'default, 'high] in

let _X86simWaylandBridgeShape = {
  enabled
    | doc "Enable out-of-process Apache-2.0 onix-x86sim-surface-bridge presenting simfb over onix-ios-window-v1."
    | Bool
    | default
    = true,
  protocol
    | doc "Wire presentation protocol spoken by the surface bridge (must be \"onix-ios-window-v1\")."
    | _NonEmptyString
    | default
    = "onix-ios-window-v1",
  socket_path
    | doc "Optional runtime Unix socket path for onix-ios-window-v1 frames/input (never /nix/store/)."
    | _NonEmptyString
    | optional,
  simfb_ring_path
    | doc "Optional runtime path to x86Sim's 3-slot SFBR shared-memory ring (never /nix/store/)."
    | _NonEmptyString
    | optional,
  simhid_socket_path
    | doc "Optional runtime path to x86Sim's simhid.sock input socket (never /nix/store/)."
    | _NonEmptyString
    | optional,
}
in

let _X86simAgentSimShape = {
  enabled
    | doc "Enable Apache-2.0 agent-sim CLI/MCP automation control plane."
    | Bool
    | default
    = true,
  mcp_enabled
    | doc "Expose agent-sim's 28-tool MCP server over stdio."
    | Bool
    | default
    = true,
  gpl_patches_stripped
    | doc "License firewall invariant: legacy GPL-3.0 patches/x86sim/*.patch must be stripped from agent-sim."
    | Bool
    | default
    = true,
}
in

let _X86simConfigShape = {
  arch
    | doc "Host CPU architecture for x86Sim deployment. Must be 'x86_64 ('aarch64 is rejected)."
    | _X86simArch
    | default
    = 'x86_64,
  runtime_family
    | doc "Target Apple simulator runtime family: 'ios, 'ipados, 'tvos, 'watchos, or 'visionos."
    | _X86simRuntimeFamily
    | default
    = 'ios,
  fidelity
    | doc "Simulation capture/rendering fidelity preset: 'compact, 'default, or 'high."
    | _X86simFidelity
    | default
    = 'default,
  gpu_backend
    | doc "Vulkan backend selection for mtlvk: 'vulkan (host ICD) or 'lavapipe (software CPU Vulkan)."
    | _X86simGpuBackend
    | default
    = 'vulkan,
  udmabuf_enabled
    | doc "Enable /dev/udmabuf zero-copy frame sharing where supported by the host kernel."
    | Bool
    | default
    = true,
  runtime_root
    | doc "Optional operator-local BYO Apple simulator runtime directory outside /nix/store/."
    | _NonEmptyString
    | optional,
  device_set_path
    | doc "Optional operator-local simulator device-set state directory outside /nix/store/."
    | _NonEmptyString
    | optional,
  wayland_bridge
    | doc "Out-of-process Wayland presentation bridge configuration (`onix-ios-window-v1`)."
    | _X86simWaylandBridgeShape
    | default
    = {},
  agent_sim
    | doc "Apache-2.0 agent-sim automation and MCP control plane configuration."
    | _X86simAgentSimShape
    | default
    = {},
  non_claims
    | doc "Explicit non-claims bounding x86Sim simulation, licensing, and GPL isolation scope."
    | Array _NonEmptyString
    | default
    = _default_non_claims,
}
in

let _validate_x86sim_config_fn = fun cfg =>
  if !std.is_record cfg then
    'Error { message = "x86sim config must be a record" }
  else
    let arch = if _has "arch" cfg then cfg.arch else 'x86_64 in
    let family = if _has "runtime_family" cfg then cfg.runtime_family else 'ios in
    let fidelity = if _has "fidelity" cfg then cfg.fidelity else 'default in
    let bridge = if _has "wayland_bridge" cfg then cfg.wayland_bridge else {} in
    let bridge_enabled = if _has "enabled" bridge then bridge.enabled else true in
    let bridge_proto = if _has "protocol" bridge then bridge.protocol else "onix-ios-window-v1" in
    let agent = if _has "agent_sim" cfg then cfg.agent_sim else {} in
    let gpl_stripped = if _has "gpl_patches_stripped" agent then agent.gpl_patches_stripped else true in
    let non_claims = if _has "non_claims" cfg then cfg.non_claims else _default_non_claims in
    let errors =
      (if arch != 'x86_64 then ["arch must be 'x86_64 (x86Sim requires x86_64-linux with SSE4.1/POPCNT/CX16), got '%{std.to_string arch}'"] else [])
      @ (if !(std.array.elem family _valid_runtime_families) then ["runtime_family must be one of 'ios, 'ipados, 'tvos, 'watchos, 'visionos"] else [])
      @ (if !(std.array.elem fidelity _valid_fidelities) then ["fidelity must be one of 'compact, 'default, 'high"] else [])
      @ (if _has "runtime_root" cfg && !(_is_public_ref cfg.runtime_root) then ["runtime_root must be an operator-local path outside /nix/store/ without secrets"] else [])
      @ (if _has "device_set_path" cfg && !(_is_public_ref cfg.device_set_path) then ["device_set_path must be an operator-local path outside /nix/store/ without secrets"] else [])
      @ (if bridge_enabled && bridge_proto != "onix-ios-window-v1" then ["wayland_bridge.protocol must be \"onix-ios-window-v1\", got '%{std.to_string bridge_proto}'"] else [])
      @ (if _has "socket_path" bridge && !(_is_public_ref bridge.socket_path) then ["wayland_bridge.socket_path must be a runtime path outside /nix/store/ without secrets"] else [])
      @ (if _has "simfb_ring_path" bridge && !(_is_public_ref bridge.simfb_ring_path) then ["wayland_bridge.simfb_ring_path must be a runtime path outside /nix/store/ without secrets"] else [])
      @ (if _has "simhid_socket_path" bridge && !(_is_public_ref bridge.simhid_socket_path) then ["wayland_bridge.simhid_socket_path must be a runtime path outside /nix/store/ without secrets"] else [])
      @ (if !gpl_stripped then ["agent_sim.gpl_patches_stripped must be true (license firewall forbids bundling GPL patches/x86sim/*.patch in Apache-2.0 agent-sim)"] else [])
      @ (
        if !std.is_array non_claims || std.array.length non_claims == 0 || !(std.array.all _is_public_ref non_claims) then
          ["non_claims must be a non-empty array of public strings without /nix/store/ or secrets"]
        else
          []
      )
    in
    if std.array.length errors > 0 then
      'Error { message = std.string.join "; " errors }
    else
      'Ok
in

let _validate_x86sim_host_fn = fun machine =>
  if !(_has "x86sim" machine) then
    'Ok
  else
    let sys = if _has "system" machine then machine.system else "" in
    let cls = if _has "class" machine then machine.class else 'nixos in
    let allowed_classes = ['nixos, 'onixos] in
    if sys != "x86_64-linux" then
      'Error { message = "x86sim requires an x86_64-linux host, got system '%{sys}'" }
    else if !(std.array.elem cls allowed_classes) then
      'Error { message = "x86sim requires host class nixos or onixos, got '%{std.to_string cls}'" }
    else
      'Ok
in

{
  X86simArch
    | doc "Host architecture enum for x86Sim ('aarch64 is rejected by validator)."
    = _X86simArch,

  X86simRuntimeFamily
    | doc "Apple simulator runtime family targeted by x86Sim."
    = _X86simRuntimeFamily,

  X86simFidelity
    | doc "Rendering/capture fidelity preset: 'compact, 'default, or 'high."
    = _X86simFidelity,

  X86simGpuBackend
    | doc "Vulkan backend selection for x86Sim mtlvk."
    = _X86simGpuBackend,

  X86simWaylandBridge
    | doc "Out-of-process Wayland presentation bridge shape (`onix-ios-window-v1`)."
    = _X86simWaylandBridgeShape,

  X86simAgentSim
    | doc "Apache-2.0 agent-sim CLI/MCP configuration shape."
    = _X86simAgentSimShape,

  default_non_claims
    | doc "Default non-claims recorded on x86Sim deployment configurations."
    = _default_non_claims,

  X86simConfig
    | doc m%"
      Validated x86Sim + agent-sim deployment configuration attached as
      `Machine.x86sim` on an `x86_64-linux` host. Enforces x86_64 architecture,
      out-of-process Wayland bridge protocol, GPL patch stripping, zero
      `/nix/store/` runtime paths, and non-empty `non_claims`.
    "%
    =
      std.contract.custom (fun label value =>
        let checked = value | _X86simConfigShape in
        _validate_x86sim_config_fn checked
        |> match {
          'Ok => 'Ok checked,
          'Error e => label |> std.contract.label.with_message "X86simConfig: %{e.message}" |> std.contract.blame,
        }
      ),

  _validate_x86sim_config
    | doc "Raw validator for unit tests."
    | not_exported
    = _validate_x86sim_config_fn,

  _validate_x86sim_host
    | doc "Raw machine-level validator for unit tests."
    | not_exported
    = _validate_x86sim_host_fn,

  X86simRequiresX86_64Linux
    | doc "Machine-level validator: Machine.x86sim requires an x86_64-linux nixos/onixos host."
    = std.contract.from_validator _validate_x86sim_host_fn,
}
