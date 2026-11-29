use std::collections::HashMap;
use vs_worldgen::deposits::DepositsFile;
use vs_worldgen::oremap::generate_ore_map;

fn main() {
    let b = std::fs::read("/tmp/opencode/vswgen4/oremaps_full.bin").unwrap();
    let mut o = 0;
    let count = u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
    o += 4;
    let mut maps = HashMap::new();
    for _ in 0..count {
        let mut len = 0usize;
        let mut shift = 0;
        loop {
            let c = b[o];
            o += 1;
            len |= ((c & 0x7f) as usize) << shift;
            shift += 7;
            if c & 0x80 == 0 {
                break;
            }
        }
        let code = String::from_utf8(b[o..o + len].to_vec()).unwrap();
        o += len;
        let size = u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
        o += 4;
        let pad = u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
        o += 4;
        let n = u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
        o += 4;
        let data: Vec<i32> = (0..n)
            .map(|_| {
                let v = i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
                o += 4;
                v
            })
            .collect();
        maps.insert(code, (size, pad, data));
    }
    let seed = 1747390210i64;
    let dep: DepositsFile = serde_json::from_str(include_str!("../data/deposits.json")).unwrap();
    let mut params = std::collections::HashMap::new();
    for v in &dep.variants {
        params.insert(
            v.code.clone(),
            (v.ore_map_scale, v.ore_map_contrast, v.ore_map_sub),
        );
    }
    let mut total = 0;
    let mut keys: Vec<&String> = maps.keys().collect();
    keys.sort();
    for code in keys {
        let code = code.as_str();
        let (size, pad, official) = &maps[code];
        let (scale, contrast, sub) = params.get(code).copied().unwrap_or((1.0, 1.0, 0.0));
        let ours = generate_ore_map(seed, code, scale, contrast, sub, 1000, 1000);
        let mut diff = 0;
        let mut first = Vec::new();
        for (i, (a, b)) in ours.iter().zip(official.iter()).enumerate() {
            if a != b {
                diff += 1;
                if first.len() < 6 {
                    first.push((i, *a, *b));
                }
            }
        }
        println!(
            "{code} size={size} pad={pad} len={} diff={diff} first={first:?}",
            official.len()
        );
        total += diff;
    }
    if let Ok(text) = std::fs::read_to_string("/tmp/opencode/vswgen4/fresh_emerald.txt") {
        let fresh: Vec<i32> = text.lines().filter_map(|l| l.trim().parse().ok()).collect();
        let ours = generate_ore_map(seed, "emerald", 1.0, 1.0, 0.0, 1000, 1000);
        let mut df = 0;
        let mut first = Vec::new();
        for (i, (a, b)) in ours.iter().zip(fresh.iter()).enumerate() {
            if a != b {
                df += 1;
                if first.len() < 6 {
                    first.push((i, *a, *b));
                }
            }
        }
        println!(
            "fresh emerald len={} diff={df} first={first:?}",
            fresh.len()
        );
    }
    println!("total diff {total}");
}
