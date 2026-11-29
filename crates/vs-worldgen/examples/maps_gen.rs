use vs_worldgen::upheaval::generate_upheaval_map;
fn main() {
    let m = generate_upheaval_map(1747390210, 0.3, 1000, 1000);
    println!(
        "len {} min {} max {} nonzero {}",
        m.len(),
        m.iter().min().unwrap(),
        m.iter().max().unwrap(),
        m.iter().filter(|v| **v != 0).count()
    );
    for z in 0..4 {
        println!("{:?}", &m[z * 22..z * 22 + 4]);
    }
}
