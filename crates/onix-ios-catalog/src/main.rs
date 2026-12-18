// SPDX-License-Identifier: Apache-2.0
//! Curated open-source iPadOS/iOS app catalog, Zero-Mac cross-compile builder,
//! and Onix App Center TUI.

mod builder;
mod catalog;
mod cli;
mod error;
mod http;
mod installer;
mod macho;
mod project;
mod scaffold;
mod tui;

use crate::error::{CATALOG_SCHEMA, CatalogError};
use serde_json::{Map, Value, json};
use std::env;
use std::process::ExitCode;

fn emit_error(err: &CatalogError, want_json: bool) {
    if want_json {
        let mut map = Map::new();
        map.insert("ok".to_string(), Value::Bool(false));
        map.insert("schema".to_string(), json!(CATALOG_SCHEMA));
        map.insert("error".to_string(), Value::String(err.message.clone()));
        if let Some(details) = &err.details {
            let is_empty_obj = details.as_object().is_some_and(Map::is_empty);
            if !is_empty_obj {
                map.insert("details".to_string(), details.clone());
            }
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&Value::Object(map)).expect("serialize error json")
        );
    } else {
        eprintln!("onix-ios-catalog: error: {}", err.message);
    }
}

fn run() -> i32 {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let action = match cli::parse_args(&raw_args) {
        Ok(a) => a,
        Err(err) => {
            emit_error(&err, false);
            return err.exit_code;
        }
    };
    let want_json = action.wants_json();
    match cli::dispatch(action) {
        Ok(code) => code,
        Err(err) => {
            emit_error(&err, want_json);
            err.exit_code
        }
    }
}

fn main() -> ExitCode {
    let code = run();
    let byte = u8::try_from(code).unwrap_or(1);
    ExitCode::from(byte)
}
