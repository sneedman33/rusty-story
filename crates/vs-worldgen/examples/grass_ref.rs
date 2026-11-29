use vs_worldgen::noise::ClampedSimplexNoise;
fn main() {
    let gd = ClampedSimplexNoise::new(vec![4.0], vec![0.5], 91979511);
    let gh = ClampedSimplexNoise::new(vec![1.5], vec![0.5], 1940217000);
    for (x, z) in [(3.0, 26.0), (5.0, 30.0), (0.0, 0.0), (29.0, 11.0)] {
        println!(
            "gd {x} {z} {:?} gh {:?}",
            gd.noise_with_offset(x, z, -0.5),
            gh.noise(x, z)
        );
    }
}
