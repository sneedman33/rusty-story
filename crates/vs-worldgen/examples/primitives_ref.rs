use vs_worldgen::noise::{murmur_hash3, ClampedSimplexNoise, DotNetRandom};
fn main() {
    for seed in [1747390210i32, 1747390210 + 17, 12345, -987654321] {
        let mut r = DotNetRandom::new(seed);
        print!("rand {seed}");
        for _ in 0..5 {
            print!(" {}", r.next());
        }
        println!();
    }
    for (x, y, z) in [
        (16000, 1, 16000),
        (-5, 1, 7),
        (0, 0, 0),
        (123456, 1, -987654),
    ] {
        println!("murmur {x} {y} {z} {}", murmur_hash3(x, y, z));
    }
    let n = ClampedSimplexNoise::new(vec![4.0], vec![0.5], 1747390210);
    for (x, y) in [(0.0, 0.0), (1.5, 2.5), (16000.0, 16000.0), (29.0, 11.0)] {
        println!("clamped {x} {y} {:?}", n.noise(x, y));
    }
}
