//! Explicitly select the scripted native provider for each plane exercised by a fixture.

use nypi_core::config::{Paths, Settings};
use std::path::Path;

pub fn enable(home: &Path, planes: &[&str]) {
    let paths = Paths { home: home.into() };
    for plane in planes {
        Settings::save_global(&paths, &[plane, "runnerOrder"], serde_json::json!(["native"])).unwrap();
    }
}
