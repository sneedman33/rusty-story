use std::fs;
use vs_worldgen::{
    generate_beach_map, generate_biome_map, generate_forest_map, generate_shrub_map,
};

fn read_i32(b: &[u8], o: &mut usize) -> i32 {
    let v = i32::from_le_bytes(b[*o..*o + 4].try_into().unwrap());
    *o += 4;
    v
}
fn read_u32(b: &[u8], o: &mut usize) -> u32 {
    let v = u32::from_le_bytes(b[*o..*o + 4].try_into().unwrap());
    *o += 4;
    v
}
fn main() {
    let b = fs::read("/tmp/opencode/vswgen/chunk_16000_16000_prelayers.bin").unwrap();
    let mut o = 8;
    let _ = read_u32(&b, &mut o);
    let _ = read_u32(&b, &mut o);
    let nc = read_u32(&b, &mut o) as usize;
    let _ = read_u32(&b, &mut o);
    o += 8 * 1024 * 2 + 1024 * 2 + 1024 * 2 + 1024 * 4;
    let _ = read_u32(&b, &mut o); // chunk count
    o += nc * 32768 * 4 * 2;
    let mut maps = Vec::new();
    for _ in 0..9 {
        if read_u32(&b, &mut o) == 0 {
            maps.push(None);
            continue;
        }
        let size = read_u32(&b, &mut o) as usize;
        let pad = read_u32(&b, &mut o) as usize;
        let pad2 = read_u32(&b, &mut o) as usize;
        let len = read_u32(&b, &mut o) as usize;
        let data = (0..len).map(|_| read_i32(&b, &mut o)).collect::<Vec<_>>();
        maps.push(Some((size, pad, pad2, data)));
    }
    let climate = &maps[0].as_ref().unwrap().3;
    let seed = 1747390210;
    let forest = generate_forest_map(seed, 1000, 1000, climate);
    let shrub = generate_shrub_map(seed, 1000, 1000, climate);
    let biome = generate_biome_map(seed, 1000, 1000, climate);
    let beach = generate_beach_map(seed, 1000, 1000);
    for (name, ours, idx) in [
        ("forest", forest, 5),
        ("shrub", shrub, 6),
        ("beach", beach, 7),
        ("biome", biome, 8),
    ] {
        let off = maps[idx].as_ref().unwrap();
        let mut n = 0;
        let mut first = Vec::new();
        for (i, (a, b)) in ours.iter().zip(off.3.iter()).enumerate() {
            if a != b {
                n += 1;
                if first.len() < 8 {
                    first.push((i, *a, *b));
                }
            }
        }
        println!(
            "{name} ours_len={} off_len={} mismatch={n} first={first:?}",
            ours.len(),
            off.3.len()
        );
    }
}
