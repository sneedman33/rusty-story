use std::fs;
use vs_worldgen::oremap::generate_ore_map;
fn read(p: &str) -> Vec<i32> {
    fs::read_to_string(p)
        .unwrap()
        .trim()
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect()
}
fn main() {
    for code in [
        "lignite",
        "sphalerite",
        "bituminouscoal",
        "emerald",
        "cassiterite",
        "malachite",
    ] {
        let e = read(&format!("/tmp/opencode/orecurrent/{code}.csv"));
        let o = generate_ore_map(1747390210, code, 1.0, 1.0, 0.0, 1000, 1000);
        let n = o.iter().zip(e.iter()).filter(|(a, b)| a != b).count();
        println!("{code} mismatch {n} {:?} vs {:?}", &o[..10], &e[..10]);
    }
}
