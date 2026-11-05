use rpv_text::Font;
fn main() {
    let a: Vec<_> = std::env::args().collect();
    let data = std::fs::read(&a[1]).unwrap();
    use skrifa::MetadataProvider;
    let face = skrifa::FontRef::from_index(&data, 0).unwrap();
    for axis in face.axes().iter() {
        eprintln!(
            "skrifa face=0 axis={} default={:.3} normalized=0",
            axis.tag(),
            axis.default_value()
        );
    }
    let mut font = Font::new(data).unwrap();
    let layout = font.layout(&a[2], 48.0).unwrap();
    let mut pixels = vec![0u8; 1200 * 120];
    for q in &layout.quads {
        for y in 0..q.height {
            for x in 0..q.width {
                let px = q.x + 10 + x as i32;
                let py = q.y + 80 + y as i32;
                if (0..1200).contains(&px) && (0..120).contains(&py) {
                    let a = font.atlas.alpha
                        [((q.atlas_y + y) * font.atlas.width + q.atlas_x + x) as usize];
                    let target = &mut pixels[(py * 1200 + px) as usize];
                    *target = (*target).max(a);
                }
            }
        }
    }
    let mut out = b"P5\n1200 120\n255\n".to_vec();
    out.extend(pixels);
    std::fs::write(&a[3], out).unwrap();
}
