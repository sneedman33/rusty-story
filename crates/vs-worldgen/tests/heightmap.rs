use vs_worldgen::heightmap::update_heightmap;

#[test]
fn heightmap_finds_top_solid_and_rain_block() {
    let mut blocks = vec![0i32; 256 * 1024];
    for y in 0..100 {
        for i in 0..1024 {
            blocks[y * 1024 + i] = 1;
        }
    }
    // A plant at y=100 is rain permeable and not solid-up.
    blocks[100 * 1024] = 2;
    // A solid block at y=101 blocks rain but is not the terrain surface.
    blocks[101 * 1024] = 3;
    let maps = update_heightmap(&blocks, 256, |id| id == 1, |id| id == 2);
    assert_eq!(maps.terrain[0], 99);
    assert_eq!(maps.rain[0], 101);
    assert_eq!(maps.terrain[1], 99);
}
