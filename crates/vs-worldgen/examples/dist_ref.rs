use vs_worldgen::distortion::DistortionNoise;
fn main() {
    let d = DistortionNoise::new(1747390210, 1.0);
    for (wx, wz) in [
        (16000.0, 16000.0),
        (16000.0, 16032.0),
        (511885.0, 512130.0),
        (0.0, 0.0),
    ] {
        let (dx, dz) = d.distort(wx, wz);
        println!("{wx} {wz} {dx:?} {dz:?}");
    }
}
