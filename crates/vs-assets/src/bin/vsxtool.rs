use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use vs_assets::{frame_from_capture, AssetRegistry};

#[derive(Debug, Parser)]
#[command(
    name = "vsxtool",
    version,
    about = "Vintage Story 1.22.7 asset registry tool"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Print counts and registry summary.
    Info {
        #[arg(long, default_value = "data/serverassets.frame")]
        frame: PathBuf,
    },
    /// Extract a wire frame from a capture directory.
    Extract {
        #[arg(long)]
        capture: PathBuf,
        #[arg(long, default_value = "data/serverassets.frame")]
        out: PathBuf,
    },
    /// List block ids and codes.
    Blocks {
        #[arg(long, default_value = "data/serverassets.frame")]
        frame: PathBuf,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 40)]
        limit: usize,
    },
    /// List item ids and codes.
    Items {
        #[arg(long, default_value = "data/serverassets.frame")]
        frame: PathBuf,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 40)]
        limit: usize,
    },
    /// List entity codes and behavior classes.
    Entities {
        #[arg(long, default_value = "data/serverassets.frame")]
        frame: PathBuf,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 40)]
        limit: usize,
        /// Print one JSON object per entity for catalog generation.
        #[arg(long)]
        json: bool,
    },
    /// Show one entity type by code.
    Entity {
        #[arg(long, default_value = "data/serverassets.frame")]
        frame: PathBuf,
        #[arg(long)]
        code: String,
    },
    /// Show one block by id or code.
    Block {
        #[arg(long, default_value = "data/serverassets.frame")]
        frame: PathBuf,
        #[arg(long)]
        id: Option<i32>,
        #[arg(long)]
        code: Option<String>,
    },
    /// Show one item by id or code.
    Item {
        #[arg(long, default_value = "data/serverassets.frame")]
        frame: PathBuf,
        #[arg(long)]
        id: Option<i32>,
        #[arg(long)]
        code: Option<String>,
    },
    /// List tag registry names.
    Tags {
        #[arg(long, default_value = "data/serverassets.frame")]
        frame: PathBuf,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Info { frame } => {
            let registry = AssetRegistry::load(&frame)?;
            print!("{}", registry.summary());
            if let Some(block) = registry.block(0) {
                println!(
                    "block[0] = {} ({})",
                    block.code.as_deref().unwrap_or("?"),
                    block.blockclass.as_deref().unwrap_or("?")
                );
            }
            if let Some(item) = registry.item(0) {
                println!(
                    "item[0] = {} ({})",
                    item.code.as_deref().unwrap_or("?"),
                    item.item_class.as_deref().unwrap_or("?")
                );
            }
        }
        Command::Extract { capture, out } => {
            let frame = frame_from_capture(&capture)?;
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&out, &frame).with_context(|| format!("write {}", out.display()))?;
            println!("wrote {} ({} bytes)", out.display(), frame.len());
        }
        Command::Blocks {
            frame,
            offset,
            limit,
        } => {
            let registry = AssetRegistry::load(&frame)?;
            for block in registry.assets.blocks.iter().skip(offset).take(limit) {
                println!(
                    "{} {} {}",
                    block.block_id.unwrap_or(0),
                    block.code.as_deref().unwrap_or("?"),
                    block.blockclass.as_deref().unwrap_or("?")
                );
            }
        }
        Command::Items {
            frame,
            offset,
            limit,
        } => {
            let registry = AssetRegistry::load(&frame)?;
            for item in registry.assets.items.iter().skip(offset).take(limit) {
                println!(
                    "{} {} {}",
                    item.item_id.unwrap_or(0),
                    item.code.as_deref().unwrap_or("?"),
                    item.item_class.as_deref().unwrap_or("?")
                );
            }
        }
        Command::Entities {
            frame,
            offset,
            limit,
            json,
        } => {
            let registry = AssetRegistry::load(&frame)?;
            for entity in registry.assets.entities.iter().skip(offset).take(limit) {
                if json {
                    let behavior_attributes: Vec<&str> = entity
                        .behaviors
                        .iter()
                        .filter_map(|behavior| behavior.attributes.as_deref())
                        .collect();
                    let variants: Vec<serde_json::Value> = entity
                        .variant
                        .iter()
                        .map(|variant| {
                            serde_json::json!({
                                "code": variant.code,
                                "value": variant.value,
                            })
                        })
                        .collect();
                    println!(
                        "{}",
                        serde_json::json!({
                            "code": entity.code,
                            "class": entity.class,
                            "habitat": entity.habitat,
                            "weight": entity.weight,
                            "can_climb": entity.can_climb,
                            "collision_box_length": entity.collision_box_length,
                            "collision_box_height": entity.collision_box_height,
                            "dead_collision_box_height": entity.dead_collision_box_height,
                            "eye_height": entity.eye_height,
                            "attributes": entity.attributes,
                            "behavior_attributes": behavior_attributes,
                            "variants": variants,
                        })
                    );
                } else {
                    let behaviors = entity
                        .behaviors
                        .iter()
                        .filter_map(|behavior| {
                            behavior
                                .attributes
                                .as_deref()
                                .and_then(|attributes| {
                                    serde_json::from_str::<serde_json::Value>(attributes).ok()
                                })
                                .and_then(|json| {
                                    json.get("code")
                                        .and_then(|code| code.as_str())
                                        .map(str::to_string)
                                })
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    println!(
                        "{} {} behaviors=[{}]",
                        entity.code.as_deref().unwrap_or("?"),
                        entity.class.as_deref().unwrap_or("?"),
                        behaviors
                    );
                }
            }
        }
        Command::Entity { frame, code } => {
            let registry = AssetRegistry::load(&frame)?;
            let entity = registry
                .entity_by_code(&code)
                .with_context(|| format!("entity {code} not found"))?;
            println!("{entity:#?}");
        }
        Command::Block { frame, id, code } => {
            let registry = AssetRegistry::load(&frame)?;
            let block = match (id, code) {
                (Some(id), _) => registry.block(id),
                (None, Some(code)) => registry.block_by_code(&code),
                (None, None) => anyhow::bail!("pass --id or --code"),
            }
            .context("block not found")?;
            println!("{block:#?}");
        }
        Command::Item { frame, id, code } => {
            let registry = AssetRegistry::load(&frame)?;
            let item = match (id, code) {
                (Some(id), _) => registry.item(id),
                (None, Some(code)) => registry.item_by_code(&code),
                (None, None) => anyhow::bail!("pass --id or --code"),
            }
            .context("item not found")?;
            println!("{item:#?}");
        }
        Command::Tags { frame } => {
            let registry = AssetRegistry::load(&frame)?;
            for tag in &registry.assets.tag_registries {
                println!(
                    "{}: {} tags",
                    tag.registry_name.as_deref().unwrap_or("?"),
                    tag.tag_names.len()
                );
                for name in &tag.tag_names {
                    println!("  {name}");
                }
            }
        }
    }
    Ok(())
}
