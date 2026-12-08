//! Enlarges a raw 8-bit yuv420p frame with the studio model (`descale::enlarge`, same
//! kernel on both axes; chroma enlarged with the same model) for the vote's synthetic check.
//! Usage: descale_enlarge <in.yuv> <w> <h> <out.yuv> <W> <H> <bilinear|bicubic>
use rpv_image::descale::{Descaled, Kernel, enlarge};
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [input, w, h, output, tw, th, kernel] = &a[..] else {
        return Err("descale_enlarge <in.yuv> <w> <h> <out.yuv> <W> <H> <kernel>".into());
    };
    let (w, h, tw, th): (u32, u32, u32, u32) = (w.parse()?, h.parse()?, tw.parse()?, th.parse()?);
    let kernel = Kernel::parse(kernel).ok_or("kernel")?;
    let bytes = std::fs::read(input)?;
    let (cw, ch, tcw, tch) = (w / 2, h / 2, tw / 2, th / 2);
    let mut out = Vec::new();
    let mut at = 0usize;
    for (pw, ph, qw, qh) in [(w, h, tw, th), (cw, ch, tcw, tch), (cw, ch, tcw, tch)] {
        let n = (pw * ph) as usize;
        let plane: Vec<f64> = bytes[at..at + n].iter().map(|&b| f64::from(b)).collect();
        at += n;
        let d = Descaled {
            plane,
            width: pw,
            height: ph,
            span: f64::from(pw),
        };
        let big = enlarge(&d, qw, qh, kernel)?;
        out.extend(big.iter().map(|v| v.round().clamp(0.0, 255.0) as u8));
    }
    std::fs::write(output, out)?;
    Ok(())
}
