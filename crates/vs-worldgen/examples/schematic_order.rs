use std::path::Path;

fn main() {
    let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extracted/assets"));
    let args: Vec<String> = std::env::args().collect();
    let pattern = args
        .get(1)
        .map(String::as_str)
        .unwrap_or("underground/small/*");
    let loaded = vs_worldgen::structures::load_structure_schematics_with(root, pattern, |code| {
        vs_worldgen::schematic::is_fluid_code(code)
    })
    .unwrap();
    for (index, (path, _)) in loaded.iter().enumerate() {
        println!("{index} {path}");
    }
}
