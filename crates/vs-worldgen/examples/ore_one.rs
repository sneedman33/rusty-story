use vs_worldgen::oremap::{non_randomized_hash_code, MapLayerOre, NoiseOre};
fn main() {
    for code in ["lignite", "sphalerite"] {
        let h = non_randomized_hash_code(code);
        let mut n = NoiseOre::new(1747390210 + h as i64);
        let vals: Vec<i32> = (0..10).map(|i| n.get_ore_at(1998 + i, 1998)).collect();
        println!("{code} h={h} ore={vals:?}");
        let mut n = NoiseOre::new(1747390210 + h as i64);
        let mut l = MapLayerOre::new(n, 1.0, 1.0, 0.0);
        let p = l.gen_layer(31983, 31983, 4, 4);
        println!(" parent {:?}", p);
    }
}
