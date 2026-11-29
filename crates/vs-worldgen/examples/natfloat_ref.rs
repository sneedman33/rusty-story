use vs_worldgen::distributions::NatFloat;
use vs_worldgen::noise::LcgRandom;
fn main() {
    let mut r = LcgRandom::new(1747390210 + 34613);
    r.set_world_seed(12345678);
    r.init_position_seed(16000, 16000);
    let mut rad = NatFloat {
        offset: 0.0,
        avg: 32.0,
        var: 32.0,
        dist: vs_worldgen::distributions::Distribution::Gaussian,
    };
    let mut thi = NatFloat {
        offset: 0.0,
        avg: 1.2,
        var: 3.0,
        dist: vs_worldgen::distributions::Distribution::InvExp,
    };
    let mut yp = NatFloat {
        offset: 0.0,
        avg: 128.0,
        var: 128.0,
        dist: vs_worldgen::distributions::Distribution::Uniform,
    };
    for _ in 0..10 {
        println!(
            "r {:?} t {:?} y {:?}",
            rad.next_float(1.0, &mut r),
            thi.next_float(1.0, &mut r),
            yp.next_float(1.0, &mut r)
        );
    }
}
