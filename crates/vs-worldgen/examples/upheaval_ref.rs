use vs_worldgen::noise::NormalizedSimplexNoise;
fn main() {
    let seed = 1747390210i64 + 873;
    let n = NormalizedSimplexNoise::new(
        vec![1.0, 0.5, 0.25, 0.15],
        vec![0.5 / 64.0, 1.0 / 64.0, 2.0 / 64.0, 4.0 / 64.0],
        seed + 1685,
    );
    for (x, z) in [(7997.0, 7997.0), (8000.0, 8000.0), (8001.0, 8002.0)] {
        let v = n.noise(x, z);
        let low = ((v - (1.0 - 0.3)) * 15.0).clamp(0.0, 1.0);
        println!(
            "noise {x} {z} {v:?} low {low:?} val {}",
            (low * 300.0).clamp(0.0, 255.0) as i32
        );
    }
}
