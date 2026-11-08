//! Stream an HEVC file as raw yuv420p for an external oracle.
#[path = "../tests/support/mod.rs"]
mod support;
use std::{io::Write, path::Path};
fn main() {
    let path = std::env::args().nth(1).expect("usage: hvcdump FILE");
    let mut out = std::io::stdout().lock();
    support::decode(Path::new(&path), |frame| {
        for plane in frame.planes {
            out.write_all(&plane.data)?;
        }
        Ok(())
    })
    .expect("HEVC decode");
}
