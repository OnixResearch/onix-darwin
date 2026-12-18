# SPDX-License-Identifier: Apache-2.0
# Unified DeviceBackend control plane & MCP server contracts (`onix-darwin-ctl`).
#
# Models the Apache-2.0 control plane bridging all 4 Apple/Darwin backends
# (`'x86sim`, `'vphone`, `'xnulinux`, `'remote_mac`) behind strict out-of-process
# IPC/CLI boundaries and a stdio JSON-RPC 2.0 MCP server.
#
# Enforces:
# - strict license firewall: `isolation_boundary` MUST NOT be `'in_process`
#   (all copyleft backends stay behind QMP/vsock/Unix sockets, SFBR shm, or CLI);
# - deterministic selection: `selection_mode == 'explicit` REQUIRES `preferred_backend`;
# - `priority_order` MUST be non-empty, contain valid backend kinds, and have no duplicates;
# - `protocol` MUST be `"onix-ios-window-v1"`;
# - `endpoints.remote_mac.respect_tcc` MUST be `true` (never bypass macOS TCC);
# - all runtime socket/ring/path refs MUST be public refs outside `/nix/store/`
#   with zero secret markers;
# - non-empty `non_claims`.
let contracts = import "contracts.ncl" in
let _has = fun field record => std.is_record record && std.record.has_field field record in
let _is_public_ref = contracts._is_valid_public_ref in
let _NonEmptyString = contracts.NonEmptyString in
let _PositiveInteger = contracts.PositiveInteger in

let _default_non_claims = [
  "onix-darwin-ctl is Apache-2.0 and communicates with GPL-3.0 x86sim and AGPL-3.0 qemu-vphone strictly out-of-process over IPC sockets, SFBR shm, and CLI boundaries",
  "zero proprietary Apple binaries are stored in git or the Nix store; operator BYO assets live outside the Nix store",
  "remote-mac strictly respects macOS Screen Recording and Accessibility TCC and never bypasses FairPlay DRM, Apple ID auth, or code signing",
]
in

let _DeviceBackendKind = [| 'x86sim, 'vphone, 'xnulinux, 'remote_mac |] in
let _SelectionMode = [| 'auto, 'explicit |] in
let _IsolationBoundary = [| 'out_of_process_ipc, 'ssh_subprocess, 'in_process |] in
let _McpTransport = [| 'stdio |] in
let _McpFraming = [| 'auto, 'ndjson, 'content_length |] in

let _valid_backend_kinds = ['x86sim, 'vphone, 'xnulinux, 'remote_mac] in
let _valid_selection_modes = ['auto, 'explicit] in
let _valid_isolation_boundaries = ['out_of_process_ipc, 'ssh_subprocess] in
let _valid_mcp_framings = ['auto, 'ndjson, 'content_length] in

let _default_mcp_tools = [
  "devices_list",
  "backend_capabilities",
  "apps_list",
  "apps_launch",
  "device_screenshot",
  "device_input",
  "vault_inspect",
]
in

let _X86simEndpointShape = {
  simfb_ring_path
    | doc "Runtime path to x86Sim's 3-slot SFBR shared-memory ring (never /nix/store/)."
    | _NonEmptyString
    | optional,
  simhid_socket_path
    | doc "Runtime path to x86Sim's simhid.sock Unix socket (never /nix/store/)."
    | _NonEmptyString
    | optional,
  agent_sim_bin
    | doc "Optional runtime path/command for Apache-2.0 agent-sim CLI (never /nix/store/ x86sim)."
    | _NonEmptyString
    | optional,
  x86sim_bin
    | doc "Optional runtime command name for x86sim CLI discovered via PATH (never /nix/store/)."
    | _NonEmptyString
    | optional,
}
in

let _VphoneEndpointShape = {
  qmp_socket_path
    | doc "Runtime QEMU QMP Unix domain socket path (never /nix/store/)."
    | _NonEmptyString
    | optional,
  vphoned_vsock
    | doc "Optional vphoned AF_VSOCK address CID:PORT (e.g. 3:1339)."
    | _NonEmptyString
    | optional,
  vphoned_unix_path
    | doc "Optional vphoned AF_UNIX socket path (never /nix/store/)."
    | _NonEmptyString
    | optional,
  vphoned_uds_hybrid
    | doc "Send Firecracker CONNECT 1339 handshake before HTTP/1.1 on vphoned Unix socket."
    | Bool
    | default
    = false,
}
in

let _XnulinuxEndpointShape = {
  fb_dump_path
    | doc "Runtime path to xnu.ko raw BGRA8888 fb_dump file (default /var/tmp/xnu-fb)."
    | _NonEmptyString
    | optional,
  input_in_path
    | doc "Runtime path to xnu.ko 8-byte evdev input_in file."
    | _NonEmptyString
    | optional,
  control_socket_path
    | doc "Runtime path to xnulinux JSON-RPC control Unix socket."
    | _NonEmptyString
    | optional,
  surface_socket_path
    | doc "Runtime path to onix-xnulinux-surface-bridge Unix socket."
    | _NonEmptyString
    | optional,
  fb_width
    | doc "Framebuffer width in pixels (default 1280)."
    | _PositiveInteger
    | default
    = 1280,
  fb_height
    | doc "Framebuffer height in pixels (default 800)."
    | _PositiveInteger
    | default
    = 800,
}
in

let _RemoteMacEndpointShape = {
  host
    | doc "SSH host alias or hostname for remote macOS Apple Silicon host."
    | _NonEmptyString
    | optional,
  host_bin
    | doc "Optional remote path to onix-ios-window-host (outside /nix/store/ when specified as operator path)."
    | _NonEmptyString
    | optional,
  host_cmd
    | doc "Optional local command override for onix-ios-window-host."
    | _NonEmptyString
    | optional,
  respect_tcc
    | doc "Hard invariant: remote-mac MUST strictly respect macOS Screen Recording and Accessibility TCC."
    | Bool
    | default
    = true,
}
in

let _BackendEndpointsShape = {
  x86sim
    | doc "Out-of-process endpoint overrides for x86sim backend."
    | _X86simEndpointShape
    | optional,
  vphone
    | doc "Out-of-process endpoint overrides for vphone backend."
    | _VphoneEndpointShape
    | optional,
  xnulinux
    | doc "Out-of-process endpoint overrides for xnulinux backend."
    | _XnulinuxEndpointShape
    | optional,
  remote_mac
    | doc "SSH / host-cmd endpoint overrides for remote-mac backend."
    | _RemoteMacEndpointShape
    | optional,
}
in

let _McpServerShape = {
  enabled
    | doc "Expose unified stdio JSON-RPC 2.0 MCP server (`onix-darwin-ctl mcp-serve`)."
    | Bool
    | default
    = true,
  transport
    | doc "MCP transport (must be `'stdio`)."
    | _McpTransport
    | default
    = 'stdio,
  framing
    | doc "Stdio framing mode: `'auto` (accepts both NDJSON and Content-Length), `'ndjson`, or `'content_length`."
    | _McpFraming
    | default
    = 'auto,
  tools
    | doc "Unified MCP tool names exposed across all 4 backends."
    | Array _NonEmptyString
    | default
    = _default_mcp_tools,
}
in

let _DeviceBackendConfigShape = {
  selection_mode
    | doc "Backend selection policy: `'auto` (deterministic host/readiness priority) or `'explicit`."
    | _SelectionMode
    | default
    = 'auto,
  preferred_backend
    | doc "Explicit backend target (required when `selection_mode == 'explicit`)."
    | _DeviceBackendKind
    | optional,
  priority_order
    | doc "Deterministic fallback priority order when `selection_mode == 'auto`."
    | Array _DeviceBackendKind
    | default
    = ['x86sim, 'vphone, 'xnulinux, 'remote_mac],
  isolation_boundary
    | doc "License firewall isolation mode (`'in_process` is rejected)."
    | _IsolationBoundary
    | default
    = 'out_of_process_ipc,
  protocol
    | doc "Shared surface/window presentation protocol (must be \"onix-ios-window-v1\")."
    | _NonEmptyString
    | default
    = "onix-ios-window-v1",
  mcp
    | doc "Unified stdio MCP server configuration (`onix-darwin-ctl mcp-serve`)."
    | _McpServerShape
    | default
    = {},
  endpoints
    | doc "Per-backend runtime IPC/socket/host endpoint configuration (never /nix/store/ paths)."
    | _BackendEndpointsShape
    | default
    = {},
  non_claims
    | doc "Explicit non-claims bounding license firewall, BYO assets, and TCC/DRM compliance."
    | Array _NonEmptyString
    | default
    = _default_non_claims,
}
in

let _has_duplicates = fun arr =>
  let dedup =
    std.array.fold_left
      (fun acc x => if std.array.elem x acc then acc else acc @ [x])
      []
      arr
  in
  std.array.length dedup != std.array.length arr
in

let _check_opt_public_ref = fun prefix field record =>
  if _has field record && !(_is_public_ref (std.record.get field record)) then
    ["%{prefix}.%{field} must be a public runtime ref outside /nix/store/ without secrets"]
  else
    []
in

let _validate_device_backend_config_fn = fun cfg =>
  if !std.is_record cfg then
    'Error { message = "device-backend config must be a record" }
  else
    let mode = if _has "selection_mode" cfg then cfg.selection_mode else 'auto in
    let has_pref = _has "preferred_backend" cfg in
    let prio = if _has "priority_order" cfg then cfg.priority_order else ['x86sim, 'vphone, 'xnulinux, 'remote_mac] in
    let iso = if _has "isolation_boundary" cfg then cfg.isolation_boundary else 'out_of_process_ipc in
    let proto = if _has "protocol" cfg then cfg.protocol else "onix-ios-window-v1" in
    let mcp = if _has "mcp" cfg then cfg.mcp else {} in
    let mcp_framing = if _has "framing" mcp then mcp.framing else 'auto in
    let mcp_tools = if _has "tools" mcp then mcp.tools else _default_mcp_tools in
    let endpoints = if _has "endpoints" cfg then cfg.endpoints else {} in
    let non_claims = if _has "non_claims" cfg then cfg.non_claims else _default_non_claims in

    let x86_errs =
      if _has "x86sim" endpoints then
        let e = endpoints.x86sim in
        (_check_opt_public_ref "endpoints.x86sim" "simfb_ring_path" e)
        @ (_check_opt_public_ref "endpoints.x86sim" "simhid_socket_path" e)
        @ (_check_opt_public_ref "endpoints.x86sim" "agent_sim_bin" e)
        @ (_check_opt_public_ref "endpoints.x86sim" "x86sim_bin" e)
      else
        []
    in
    let vp_errs =
      if _has "vphone" endpoints then
        let e = endpoints.vphone in
        (_check_opt_public_ref "endpoints.vphone" "qmp_socket_path" e)
        @ (_check_opt_public_ref "endpoints.vphone" "vphoned_vsock" e)
        @ (_check_opt_public_ref "endpoints.vphone" "vphoned_unix_path" e)
      else
        []
    in
    let xnu_errs =
      if _has "xnulinux" endpoints then
        let e = endpoints.xnulinux in
        (_check_opt_public_ref "endpoints.xnulinux" "fb_dump_path" e)
        @ (_check_opt_public_ref "endpoints.xnulinux" "input_in_path" e)
        @ (_check_opt_public_ref "endpoints.xnulinux" "control_socket_path" e)
        @ (_check_opt_public_ref "endpoints.xnulinux" "surface_socket_path" e)
      else
        []
    in
    let rmac_errs =
      if _has "remote_mac" endpoints then
        let e = endpoints.remote_mac in
        let respect = if _has "respect_tcc" e then e.respect_tcc else true in
        (_check_opt_public_ref "endpoints.remote_mac" "host" e)
        @ (_check_opt_public_ref "endpoints.remote_mac" "host_bin" e)
        @ (_check_opt_public_ref "endpoints.remote_mac" "host_cmd" e)
        @ (if !respect then ["endpoints.remote_mac.respect_tcc must be true (never bypass macOS TCC)"] else [])
      else
        []
    in

    let errors =
      (if !(std.array.elem mode _valid_selection_modes) then ["selection_mode must be 'auto or 'explicit"] else [])
      @ (if mode == 'explicit && !has_pref then ["selection_mode = 'explicit requires preferred_backend"] else [])
      @ (if has_pref && !(std.array.elem cfg.preferred_backend _valid_backend_kinds) then ["preferred_backend must be one of 'x86sim, 'vphone, 'xnulinux, 'remote_mac"] else [])
      @ (
        if !std.is_array prio || std.array.length prio == 0 then
          ["priority_order must be a non-empty array of DeviceBackendKind"]
        else if !(std.array.all (fun k => std.array.elem k _valid_backend_kinds) prio) then
          ["priority_order contains invalid backend kind"]
        else if _has_duplicates prio then
          ["priority_order must not contain duplicate backends"]
        else
          []
      )
      @ (
        if !(std.array.elem iso _valid_isolation_boundaries) then
          ["isolation_boundary must be 'out_of_process_ipc or 'ssh_subprocess (license firewall forbids 'in_process linking), got '%{std.to_string iso}'"]
        else
          []
      )
      @ (if proto != "onix-ios-window-v1" then ["protocol must be \"onix-ios-window-v1\", got '%{std.to_string proto}'"] else [])
      @ (if !(std.array.elem mcp_framing _valid_mcp_framings) then ["mcp.framing must be 'auto, 'ndjson, or 'content_length"] else [])
      @ (
        if !std.is_array mcp_tools || std.array.length mcp_tools == 0 || !(std.array.all _is_public_ref mcp_tools) then
          ["mcp.tools must be a non-empty array of public tool names"]
        else
          []
      )
      @ x86_errs
      @ vp_errs
      @ xnu_errs
      @ rmac_errs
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

let _validate_device_backend_host_fn = fun machine =>
  if !(_has "device_backend" machine) then
    'Ok
  else
    let cfg = machine.device_backend in
    let sys = if _has "system" machine then machine.system else "" in
    let mode = if _has "selection_mode" cfg then cfg.selection_mode else 'auto in
    let allowed_systems = ["x86_64-linux", "aarch64-linux", "aarch64-darwin"] in
    if !(std.array.elem sys allowed_systems) then
      'Error { message = "device_backend requires one of x86_64-linux, aarch64-linux, or aarch64-darwin, got '%{sys}'" }
    else if mode == 'explicit && _has "preferred_backend" cfg then
      let pref = cfg.preferred_backend in
      if pref == 'x86sim && sys != "x86_64-linux" then
        'Error { message = "explicit preferred_backend = 'x86sim requires x86_64-linux host, got '%{sys}'" }
      else if (pref == 'vphone || pref == 'xnulinux) && sys == "aarch64-darwin" then
        'Error { message = "explicit preferred_backend = '%{std.to_string pref} requires a Linux host, got '%{sys}'" }
      else
        'Ok
    else
      'Ok
in

{
  DeviceBackendKind
    | doc "Supported unified DeviceBackend kinds: 'x86sim, 'vphone, 'xnulinux, or 'remote_mac."
    = _DeviceBackendKind,

  SelectionMode
    | doc "Backend selection mode: 'auto or 'explicit."
    = _SelectionMode,

  IsolationBoundary
    | doc "Process isolation mode ('in_process is rejected by license firewall validator)."
    = _IsolationBoundary,

  McpFraming
    | doc "Stdio JSON-RPC 2.0 MCP framing mode: 'auto, 'ndjson, or 'content_length."
    = _McpFraming,

  BackendEndpoints
    | doc "Per-backend out-of-process runtime IPC/socket/host endpoint configuration."
    = _BackendEndpointsShape,

  McpServerConfig
    | doc "Stdio JSON-RPC 2.0 MCP server configuration for `onix-darwin-ctl mcp-serve`."
    = _McpServerShape,

  default_mcp_tools
    | doc "Default unified MCP tools exposed by `onix-darwin-ctl mcp-serve`."
    = _default_mcp_tools,

  default_non_claims
    | doc "Default non-claims recorded on DeviceBackend control plane configurations."
    = _default_non_claims,

  DeviceBackendConfig
    | doc m%"
      Validated unified DeviceBackend control-plane configuration for
      `onix-darwin-ctl`. Enforces strict out-of-process license firewall
      isolation, deterministic backend selection, macOS TCC respect, zero
      `/nix/store/` endpoint paths, and non-empty `non_claims`.
    "%
    =
      std.contract.custom (fun label value =>
        let checked = value | _DeviceBackendConfigShape in
        _validate_device_backend_config_fn checked
        |> match {
          'Ok => 'Ok checked,
          'Error e => label |> std.contract.label.with_message "DeviceBackendConfig: %{e.message}" |> std.contract.blame,
        }
      ),

  _validate_device_backend_config
    | doc "Raw validator for unit tests."
    | not_exported
    = _validate_device_backend_config_fn,

  _validate_device_backend_host
    | doc "Raw machine-level host compatibility validator for unit tests."
    | not_exported
    = _validate_device_backend_host_fn,

  DeviceBackendHostCompat
    | doc "Machine-level validator checking host system compatibility for explicit DeviceBackend selections."
    = std.contract.from_validator _validate_device_backend_host_fn,
}
