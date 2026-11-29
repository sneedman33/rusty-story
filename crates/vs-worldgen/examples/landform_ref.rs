use vs_worldgen::landforms::Landforms;
fn main() {
    let l = Landforms::vanilla(256);
    let t = l.terrain_y_thresholds(23);
    println!("{:?}", &t[..10]);
    println!("{:?}", &t[120..131]);
    println!("oct {:?}", &l.terrain_octaves(23)[..9]);
    println!("octh {:?}", &l.terrain_octave_thresholds(23)[..9]);
}
