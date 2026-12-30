//! Load an NPAPI plugin, give it a file, and save what it draws as a BMP.
//!
//! npapi-shot <plugin.dll> <movie.swf> <out.bmp> [mime type]

#[cfg(windows)]
fn main() -> Result<(), String> {
    use std::{path::Path, time::Duration};

    let args: Vec<String> = std::env::args().skip(1).collect();
    let [plugin, movie, out, rest @ ..] = args.as_slice() else {
        return Err("usage: npapi-shot <plugin.dll> <movie.swf> <out.bmp> [mime]".into());
    };
    let mime = rest.first().map_or("application/x-shockwave-flash", String::as_str);
    let data = std::fs::read(movie).map_err(|e| format!("{movie}: {e}"))?;
    let (width, height) = (640, 480);
    // The plugin never fetches this: the bytes are handed to it directly.
    let url = "http://flashinjector.invalid/movie.swf";

    let plugin = npapi_host::Plugin::load(Path::new(plugin))?;
    let params = [("type", mime), ("src", url), ("width", "640"), ("height", "480"), ("wmode", "opaque")];
    let mut instance = npapi_host::Instance::new(&plugin, mime, &params, width, height)?;
    instance.send_stream(mime, url, &data)?;
    instance.run(Duration::from_secs(3));
    let pixels = instance.paint()?;

    // BMP: 14-byte file header, 40-byte info header, top-down 32-bit pixels.
    let mut bmp = Vec::with_capacity(54 + pixels.len());
    bmp.extend_from_slice(b"BM");
    for value in [54 + pixels.len() as u32, 0, 54, 40, width as u32, -height as u32] {
        bmp.extend_from_slice(&value.to_le_bytes());
    }
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&32u16.to_le_bytes());
    bmp.extend_from_slice(&[0; 24]);
    bmp.extend_from_slice(pixels);
    std::fs::write(out, bmp).map_err(|e| format!("{out}: {e}"))?;
    println!("saved {out}");
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("npapi-shot only runs on Windows");
}
