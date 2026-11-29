use vs_worldgen::distributions::{Distribution, NatFloat};
use vs_worldgen::noise::LcgRandom;
fn main() {
    let mut r = LcgRandom::new(1747390210 + 34613);
    r.set_world_seed(9013511);
    r.init_position_seed(16000, 16000);
    let mut y = NatFloat {
        offset: 0.0,
        avg: 128.0,
        var: 128.0,
        dist: Distribution::Uniform,
    };
    let mut rad = NatFloat {
        offset: 0.0,
        avg: 32.0,
        var: 32.0,
        dist: Distribution::Gaussian,
    };
    let mut thi = NatFloat {
        offset: 0.0,
        avg: 1.3,
        var: 3.0,
        dist: Distribution::InvExp,
    };
    println!(
        "y {:?} rad {:?} thi {:?} deform {:?}",
        y.next_float(1.0, &mut r),
        rad.next_float(1.0, &mut r),
        thi.next_float(1.0, &mut r),
        r.next_float()
    );
}
