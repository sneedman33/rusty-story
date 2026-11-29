use vs_worldgen::oremap::generate_vertical_distort;
fn main() {
    let v = generate_vertical_distort(1747390210 + 28, 1000, 1000);
    println!(
        "{} {:?} min {} max {}",
        v.len(),
        &v[..10],
        v.iter().min().unwrap(),
        v.iter().max().unwrap()
    );
}
