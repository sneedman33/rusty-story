use vs_worldgen::noise::LcgRandom;
fn main() {
    let mut r = LcgRandom::new(1747390210);
    println!("seeds {} {}", r.next_int31(), r.next_int31());
    r.init_position_seed(16000, 16000);
    for _ in 0..10 {
        println!("d {:?}", r.next_double());
    }
    for _ in 0..10 {
        println!("i {}", r.next_int(100));
    }
}
