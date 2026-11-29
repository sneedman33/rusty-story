use vs_worldgen::terrain_noise::NewNormalizedSimplexFractalNoise;
fn main() {
    let amps = [
        0.2908163070678711,
        0.2355612087249756,
        0.212005087852478,
        0.28724485635757446,
        0.2999999463558197,
        0.0,
        0.9999998211860657,
        0.24999995529651642,
        0.0,
    ];
    let ths = [
        0.0,
        0.0,
        0.0,
        0.0,
        0.029081630706787112,
        0.0,
        0.3999999284744263,
        0.09999998211860657,
        0.0,
    ];
    let n = NewNormalizedSimplexFractalNoise::from_default_octaves(
        9,
        0.00030618621784789723,
        0.9,
        1747390210,
    );
    let mut col = n.for_column(0.25, &amps, &ths, 0.0, 0.0);
    println!("bounds {:?} {:?}", col.bound_min, col.bound_max);
    for k in 120..=150 {
        let t = 0.55f64;
        let inv = -0.5 * (t / (1.0 - t)).ln();
        println!(
            "{k} {:?} {:?}",
            col.noise_sign(k as f64, inv),
            col.noise(k as f64)
        );
    }
}
