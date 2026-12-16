//! Converts a raw XR24 framebuffer dump to PNG.
//!
//! ```text
//! adb shell cat /dev/fb0 > fb.raw
//! cargo run -p upnext-fb --bin fb2png -- fb.raw out.png 480 1920 unrotate
//! ```
//!
//! The panel is 480x1920 portrait; the UI is a 1920x480 landscape page that
//! is rotated 270 when it is packed. `unrotate` undoes that, so the PNG reads
//! upright.

use std::error::Error;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::Path;
use std::process::ExitCode;

use upnext_fb::{Rotation, Size, unpack};

const USAGE: &str = "usage: fb2png <in.raw> <out.png> <fbW> <fbH> [unrotate]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 4 {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fb2png: {e}");
            let mut source = e.source();
            while let Some(s) = source {
                eprintln!("  caused by: {s}");
                source = s.source();
            }
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    let fb_w: u32 = args[2]
        .parse()
        .map_err(|e| format!("bad fbW {:?}: {e}", args[2]))?;
    let fb_h: u32 = args[3]
        .parse()
        .map_err(|e| format!("bad fbH {:?}: {e}", args[3]))?;
    let rotation = match args.get(4).map(String::as_str) {
        None => Rotation::R0,
        Some("unrotate") => Rotation::R270,
        Some(other) => return Err(format!("unknown option {other:?}\n{USAGE}").into()),
    };

    let raw = fs::read(&args[0]).map_err(|e| format!("read {}: {e}", args[0]))?;
    let page = unpack(&raw, Size::new(fb_w, fb_h), rotation)?;

    let out = Path::new(&args[1]);
    let file = File::create(out).map_err(|e| format!("create {}: {e}", out.display()))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), page.width, page.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&page.data)?;
    writer.finish()?;
    println!("wrote {} ({}x{})", out.display(), page.width, page.height);
    Ok(())
}
