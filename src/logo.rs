//! Знак программы: assets/logo.svg (Tabler Icons, MIT), который build.rs переводит в контур.

use tiny_skia::{Path, PathBuilder};

include!(concat!(env!("OUT_DIR"), "/logo.rs"));
