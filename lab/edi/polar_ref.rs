// Reference dump for trial.py `polarcheck`: runs the player's Polar::sample over a plane read from
// argv[1] (text: "h w" then h*w values) and prints each output at 2x and at 4/3 (antiring 1.0).
use rpv_image::filter::{Polar, polar_center};
fn main() {
    let text = std::fs::read_to_string(std::env::args().nth(1).unwrap()).unwrap();
    let mut it = text.split_whitespace();
    let h: u32 = it.next().unwrap().parse().unwrap();
    let w: u32 = it.next().unwrap().parse().unwrap();
    let img: Vec<f64> = it.map(|v| v.parse().unwrap()).collect();
    let polar = Polar::default();
    for (oh, ow) in [(2 * h, 2 * w), (h * 4 / 3, w * 4 / 3)] {
        println!("{oh} {ow}");
        for y in 0..oh {
            for x in 0..ow {
                let c = [polar_center(x, w, ow), polar_center(y, h, oh)];
                println!("{:.17e}", polar.sample(&img, [w, h], c, 1.0).unwrap());
            }
        }
    }
}
