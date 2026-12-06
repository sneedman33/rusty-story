//! Embedded vanilla worldgen configuration shipped with the 1.22.7 assets.
//!
//! These files are copied from the official server data. Keeping the loaders
//! here means the server and the comparison harness use exactly the same
//! configuration bytes.

use crate::blocklayers::BlockLayerConfigJson;
use crate::deposits::DepositsFile;
use crate::rockstrata::RockStrataFile;

pub fn block_layers_json() -> &'static str {
    include_str!("../data/blocklayers.json")
}

pub fn deposits_json() -> &'static str {
    include_str!("../data/deposits.json")
}

pub fn block_patches_json() -> &'static str {
    include_str!("../data/blockpatches.json")
}

pub fn block_layers() -> BlockLayerConfigJson {
    serde_json::from_str(block_layers_json()).expect("embedded blocklayers.json")
}

pub fn rock_strata() -> RockStrataFile {
    serde_json::from_str(include_str!("../data/rockstrata.json")).expect("embedded rockstrata.json")
}

pub fn deposits() -> DepositsFile {
    serde_json::from_str(deposits_json()).expect("embedded deposits.json")
}
