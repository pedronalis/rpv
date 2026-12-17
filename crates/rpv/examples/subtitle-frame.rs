//! CPU reference for the player's R8 compositing proof (PPM on black).
use std::{collections::HashSet, io::Write, path::Path};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 5 {
        return Err("usage: subtitle-frame <ass> <font> <time-ms> <output.ppm>".into());
    }
    let script = rpv_ass::parse_script(&std::fs::read_to_string(&args[1])?);
    let font = rpv_core::Attachment {
        name: Path::new(&args[2])
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        mime: "application/x-truetype-font".into(),
        data: std::sync::Arc::from(std::fs::read(&args[2])?),
    };
    let mut renderer = rpv_assrender::Renderer::new(
        &script,
        rpv_assrender::FontSelector::new(&[font], &script.fonts),
    );
    let (w, h) = (2560usize, 1440usize);
    renderer.set_frame_size(w as u32, h as u32, w as u32, h as u32);
    let frame = renderer.render(args[3].parse()?);
    let mut pixels = vec![0u8; w * h * 3];
    let mut unique = HashSet::new();
    let mut payload = 0usize;
    for image in frame.images.iter() {
        if unique.insert((image.mask.as_ptr() as usize, image.w, image.h, image.stride)) {
            payload = payload.next_multiple_of(4) + image.w as usize * image.h as usize;
        }
        let color = [
            image.color >> 24,
            (image.color >> 16) & 255,
            (image.color >> 8) & 255,
        ];
        for y in 0..image.h as usize {
            for x in 0..image.w as usize {
                let (px, py) = (image.x + x as i32, image.y + y as i32);
                if px < 0 || py < 0 || px >= w as i32 || py >= h as i32 {
                    continue;
                }
                let k = u32::from(image.mask[y * image.stride as usize + x])
                    * (255 - (image.color & 255));
                let at = (py as usize * w + px as usize) * 3;
                for channel in 0..3 {
                    pixels[at + channel] = ((k * color[channel]
                        + (65025 - k) * u32::from(pixels[at + channel])
                        + 32512)
                        / 65025) as u8;
                }
            }
        }
    }
    let mut output = std::fs::File::create(&args[4])?;
    write!(output, "P6\n{w} {h}\n255\n")?;
    output.write_all(&pixels)?;
    println!(
        "{} masks, {} unique textures, {payload} upload bytes",
        frame.images.len(),
        unique.len()
    );
    Ok(())
}
