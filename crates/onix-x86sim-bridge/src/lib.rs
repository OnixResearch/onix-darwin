// SPDX-License-Identifier: Apache-2.0

//! Out-of-process Apache-2.0 x86Sim SFBR/simhid <-> `onix-ios-window-v1`
//! surface bridge and frameless single-app HTTP web kiosk library.

pub mod bridge_session;
pub mod cli;
pub mod hooks;
pub mod input;
pub mod kiosk_html;
pub mod kiosk_http;
pub mod kiosk_state;
pub mod resize;
pub mod sfbr;
pub mod wire;

#[cfg(test)]
mod e2e_tests;
