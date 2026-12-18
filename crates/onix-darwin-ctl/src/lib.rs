// SPDX-License-Identifier: Apache-2.0

//! Unified Apache-2.0 DeviceBackend control plane, MCP server, and BYO Apple
//! asset vault library for `onix-darwin`.
//!
//! Strict License Firewall:
//!   - Zero in-process linkage or hardcoded `/nix/store/` references to
//!     copyleft backends (`qemu-vphone`, `x86sim`, `apfs-fuse`).
//!   - All external backend and APFS communication crosses OS process,
//!     QMP/vsock/Unix socket, or `SFBR` shared-memory ring boundaries.
//!   - Zero proprietary Apple binaries; zero bypass of macOS TCC, FairPlay DRM,
//!     Apple ID auth, or code signing.

pub mod ctl;
pub mod vault;

#[cfg(test)]
mod tests;

pub const VERSION: &str = "0.1.0";
pub const PROTOCOL_VERSION: &str = "onix-ios-window-v1";
