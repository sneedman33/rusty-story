use std::collections::HashMap;
use vs_worldgen::noise::NormalizedSimplexNoise;
use vs_worldgen::patches::MapLayerWobbled;

fn main() {
    let hashes = std::fs::read_to_string("/tmp/opencode/patchmaps/blockpatch_hashes.txt").unwrap();
    let mut maps: HashMap<String, Vec<i32>> = HashMap::new();
    let b = std::fs::read("/tmp/opencode/patchmaps/official_patchmaps.bin").unwrap();
    let mut o = 0usize;
    let u32v = |o: &mut usize| {
        let v = u32::from_le_bytes(b[*o..*o + 4].try_into().unwrap());
        *o += 4;
        v as usize
    };
    let count = u32v(&mut o);
    for _ in 0..count {
        let len = u32v(&mut o);
        let code = String::from_utf8(b[o..o + len].to_vec()).unwrap();
        o += len;
        let _size = u32v(&mut o);
        let _pad = u32v(&mut o);
        let _pad2 = u32v(&mut o);
        let n = u32v(&mut o);
        let data = (0..n)
            .map(|_| {
                let v = i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
                o += 4;
                v
            })
            .collect();
        maps.insert(code, data);
    }
    let seed = 1747390210i64;
    let mut total = 0;
    for line in hashes.lines() {
        let mut parts = line.split('\t');
        let code = parts.next().unwrap();
        let hash: i64 = parts.next().unwrap().parse().unwrap();
        let layer_seed = (seed as i32).wrapping_add(112897).wrapping_add(hash as i32) as i64;
        let layer = MapLayerWobbled::new(layer_seed, 2, 0.9, 32.0, 4000.0, -2500);
        let ours = layer.gen_layer(1000 * 16, 1000 * 16, 17, 17);
        let Some(official) = maps.get(code) else {
            println!("missing official {code}");
            continue;
        };
        let mut diff = 0;
        for (i, (a, b)) in ours.iter().zip(official.iter()).enumerate() {
            if a != b {
                if diff < 5 {
                    println!("{code} {i} ours={a} official={b}");
                }
                diff += 1;
            }
        }
        println!(
            "{code} ours={:?} official={:?} diff={diff}",
            &ours[..8.min(ours.len())],
            &official[..8.min(official.len())]
        );
        total += diff;
    }
    // Compare against maps regenerated in-process by vanilla `MapLayerWobbled`
    // using the hashes captured in that same process.
    let rb = std::fs::read("/tmp/opencode/patchmaps2/regen_patchmaps.bin").unwrap();
    let mut ro = 0usize;
    let ru32 = |o: &mut usize| {
        let v = u32::from_le_bytes(rb[*o..*o + 4].try_into().unwrap());
        *o += 4;
        v as usize
    };
    let rcount = ru32(&mut ro);
    let mut regen_total = 0;
    for _ in 0..rcount {
        let len = ru32(&mut ro);
        let code = String::from_utf8(rb[ro..ro + len].to_vec()).unwrap();
        ro += len;
        let seed = u32::from_le_bytes(rb[ro..ro + 4].try_into().unwrap()) as i32;
        ro += 4;
        let n = ru32(&mut ro);
        let official: Vec<i32> = (0..n)
            .map(|_| {
                let v = i32::from_le_bytes(rb[ro..ro + 4].try_into().unwrap());
                ro += 4;
                v
            })
            .collect();
        let layer = MapLayerWobbled::new(seed as i64, 2, 0.9, 32.0, 4000.0, -2500);
        let ours = layer.gen_layer(16000, 16000, 17, 17);
        let mut diff = 0;
        for (i, (a, b)) in ours.iter().zip(official.iter()).enumerate() {
            if a != b {
                if diff < 3 {
                    println!("regen {code} {i} ours={a} official={b} seed={seed}");
                }
                diff += 1;
            }
        }
        println!("regen {code} diff={diff}");
        regen_total += diff;
    }
    println!("regen total {regen_total}");
    let _ = NormalizedSimplexNoise::from_default_octaves(1, 1.0, 1.0, 1);
    println!("total diff {total}");
}
