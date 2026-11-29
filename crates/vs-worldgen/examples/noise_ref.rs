use vs_worldgen::terrain_noise::evaluate_improved_xz;
fn main() {
    let points = [
        (0.0, 0.0, 0.0),
        (1.0, 2.0, 3.0),
        (12.3, -4.5, 6.7),
        (100.0, 110.0, 200.0),
        (-512000.25, 146.75, 512000.5),
        (0.125, 0.25, 0.375),
    ];
    for seed in [1747390210i64, 1747390210 + 9876, 12345, -987654321] {
        for (x, y, z) in points {
            let v = evaluate_improved_xz(seed, x, y, z);
            println!("{seed} {x} {y} {z} {v:?}");
        }
    }
}
