//! Checks a logo against the spec (docs/logo-spec.md): loads it, then draws
//! its whole loop at 60 frames a second, and says how it went.
//!
//!     cargo run -p logo --example check -- path/to/logo.wasm
//!
//! A `.wat` file (WebAssembly's text format) is assembled first.

use std::time::{Duration, Instant};

use logo::{FUEL, Logo, MAX_MEMORY};

/// rockchat's sidebar in its dark theme.
const BACKGROUND: u32 = 0x1a1a1a;

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: check <logo.wasm>");
        std::process::exit(2);
    };
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => fail(&format!("can't read {path}: {error}")),
    };
    let bytes = if path.ends_with(".wat") {
        wat::parse_bytes(&bytes)
            .unwrap_or_else(|error| fail(&format!("not valid WebAssembly text: {error}")))
            .into_owned()
    } else {
        bytes
    };
    let loading = Instant::now();
    let mut logo = Logo::load(&bytes).unwrap_or_else(|error| fail(&error.to_string()));
    println!(
        "loaded: {} KB, a {} s loop, in {:.1} ms",
        bytes.len() / 1024,
        logo.length(),
        loading.elapsed().as_secs_f64() * 1e3
    );

    let frames = if logo.length() > 0. {
        (logo.length() * 60.).ceil() as u32
    } else {
        1
    };
    let (mut most_fuel, mut most_polygons, mut most_points) = (0, 0, 0);
    let mut slowest = Duration::ZERO;
    for index in 0..frames {
        let t = index as f32 / 60.;
        let started = Instant::now();
        let frame = logo
            .frame(t, BACKGROUND)
            .unwrap_or_else(|error| fail(&format!("frame at {t:.3} s: {error}")));
        slowest = slowest.max(started.elapsed());
        most_fuel = most_fuel.max(logo.fuel_used());
        most_polygons = most_polygons.max(frame.polygons.len());
        most_points = most_points.max(frame.polygons.iter().map(|p| p.points.len()).sum());
    }
    println!(
        "{frames} frames: at most {most_polygons} polygons and {most_points} points; \
         fuel at most {most_fuel} of {FUEL} ({:.0}%); slowest {:.2} ms",
        most_fuel as f64 / FUEL as f64 * 100.,
        slowest.as_secs_f64() * 1e3
    );
    println!(
        "memory: {} KB of {} KB",
        logo.memory_size() / 1024,
        MAX_MEMORY / 1024
    );
    println!("ok: follows the spec");
}

fn fail(why: &str) -> ! {
    println!("not a logo: {why}");
    std::process::exit(1);
}
