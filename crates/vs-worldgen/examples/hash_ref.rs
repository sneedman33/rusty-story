use vs_worldgen::oremap::non_randomized_hash_code;
fn main() {
    for s in [
        "lignite",
        "bituminouscoal",
        "anthracite",
        "diamond",
        "emerald",
        "peridot",
        "bismuthinite",
        "cassiterite",
        "chromite",
        "galena",
        "ilmenite",
        "limonite",
        "hematite",
        "magnetite",
        "malachite",
        "nativecopper",
        "pentlandite",
        "rhodochrosite",
        "sphalerite",
        "alum",
        "borax",
        "cinnabar",
        "fluorite",
        "graphite",
        "kernite",
        "lapis",
        "phosphorite",
        "quartz",
        "sulfur",
        "halite",
    ] {
        println!("{} {}", s, non_randomized_hash_code(s));
    }
}
