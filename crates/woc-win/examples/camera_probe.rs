// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! Lists cameras/formats, opens the default at 640x480 and reads 60 frames.
//! Prints stats only; frames are never saved.
#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use std::time::Instant;
    use woc_win::capture::{list_cameras, Camera};

    let cams = list_cameras()?;
    if cams.is_empty() {
        println!("no cameras found");
        return Ok(());
    }
    for c in &cams {
        println!("camera: {}\n  link: {}", c.name, c.symbolic_link);
    }
    let mut cam = Camera::open(None, 640, 480, 30)?;
    println!("native formats (w x h @ fps subtype):");
    for (w, h, fps, sub) in cam.formats()? {
        println!("  {w}x{h} @ {fps:.2} {sub}");
    }
    let (nw, nh, stride) = cam.negotiated();
    println!("negotiated: {nw}x{nh} stride={stride}");
    let mut buf = Vec::new();
    let (mut luma_sum, mut res) = (0f64, (0, 0));
    let start = Instant::now();
    let mut first = None;
    for i in 0..60 {
        res = cam.read_frame(&mut buf)?;
        if i == 0 {
            first = Some(start.elapsed());
        }
        let s: u64 = buf
            .chunks_exact(3)
            .map(|p| (299 * p[0] as u64 + 587 * p[1] as u64 + 114 * p[2] as u64) / 1000)
            .sum();
        luma_sum += s as f64 / (buf.len() / 3) as f64;
    }
    let el = start.elapsed().as_secs_f64();
    println!("actual resolution: {}x{}", res.0, res.1);
    println!("first frame after {:?}", first.unwrap());
    println!("60 frames in {el:.2}s -> mean {:.2} fps", 60.0 / el);
    println!("mean luma: {:.1} / 255", luma_sum / 60.0);
    Ok(())
}

#[cfg(not(windows))]
fn main() {}
