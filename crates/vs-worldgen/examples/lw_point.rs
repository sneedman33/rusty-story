use vs_worldgen::weighted_map::LerpedWeightedIndex2DMap;
fn main() {
    let raw: Vec<i32> = include_str!("../tests/fixtures/landform_1000_1000.csv")
        .trim()
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect();
    let map = LerpedWeightedIndex2DMap::new(&raw, 40, 3, 4, 4);
    for (x, z) in [(1.8125f32, 0.6875f32), (1.75, 0.625), (0.0, 0.0)] {
        let mut out = vec![0.0; 100];
        map.weights_at(x, z, &mut out);
        print!("{x} {z}:");
        for (i, w) in out.iter().enumerate() {
            if *w != 0.0 {
                print!(" {i}={w:?}");
            }
        }
        println!();
    }
}
