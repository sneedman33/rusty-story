//! Vanilla 1.22.7 `NpcControl` and the `EntityAnimalBot` command queue.
//!
//! `/npc` edits the command list of the bot a player last right-clicked;
//! `EntityAnimalBot.OnGameTick` runs the executing queue. Commands that need
//! the simulated body (`Start`/`Stop`) are queued as effects and applied by
//! the vanilla AI tick before the queue itself is advanced.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::treeattr::{Attr, Tree};

/// `INpcCommand` implementations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum NpcCommand {
    /// `NpcTeleportCommand`.
    Tp { x: f64, y: f64, z: f64 },
    /// `NpcGotoCommand`.
    Goto {
        x: f64,
        y: f64,
        z: f64,
        anim_code: String,
        goto_speed: f32,
        anim_speed: f32,
        astar: bool,
    },
    /// `NpcPlayAnimationCommand`.
    Anim { anim_code: String, anim_speed: f32 },
    /// `NpcLookatCommand`.
    Lookat { yaw: f32 },
}

impl NpcCommand {
    /// `INpcCommand.Type`.
    pub fn type_code(&self) -> &'static str {
        match self {
            NpcCommand::Tp { .. } => "tp",
            NpcCommand::Goto { .. } => "goto",
            NpcCommand::Anim { .. } => "anim",
            NpcCommand::Lookat { .. } => "lookat",
        }
    }

    /// `ToString()`.
    pub fn describe(&self) -> String {
        match self {
            NpcCommand::Tp { x, y, z } => format!("Teleport to {}", vec3d_string(*x, *y, *z)),
            NpcCommand::Goto {
                x,
                y,
                z,
                anim_code,
                goto_speed,
                anim_speed,
                ..
            } => format!(
                "{} to {} (gotospeed {}, animspeed {})",
                anim_code,
                vec3d_string(*x, *y, *z),
                cs_float(*goto_speed),
                cs_float(*anim_speed)
            ),
            NpcCommand::Anim { anim_code, .. } => format!("Play animation {anim_code}"),
            NpcCommand::Lookat { yaw } => format!("Look at {}", cs_float(*yaw)),
        }
    }

    /// `ToAttribute` plus the `type` string written by `EntityAnimalBot.ToBytes`.
    pub fn to_tree(&self) -> Tree {
        let mut tree: Tree = Vec::new();
        match self {
            NpcCommand::Tp { x, y, z } => {
                tree.push(("x".into(), Attr::Double(*x)));
                tree.push(("y".into(), Attr::Double(*y)));
                tree.push(("z".into(), Attr::Double(*z)));
            }
            NpcCommand::Goto {
                x,
                y,
                z,
                anim_code,
                goto_speed,
                anim_speed,
                astar,
            } => {
                tree.push(("x".into(), Attr::Double(*x)));
                tree.push(("y".into(), Attr::Double(*y)));
                tree.push(("z".into(), Attr::Double(*z)));
                tree.push(("animSpeed".into(), Attr::Float(*anim_speed)));
                tree.push(("gotoSpeed".into(), Attr::Float(*goto_speed)));
                tree.push(("animCode".into(), Attr::Str(anim_code.clone())));
                tree.push(("astar".into(), Attr::Bool(*astar)));
            }
            NpcCommand::Anim {
                anim_code,
                anim_speed,
            } => {
                tree.push(("animCode".into(), Attr::Str(anim_code.clone())));
                tree.push(("animSpeed".into(), Attr::Float(*anim_speed)));
            }
            NpcCommand::Lookat { yaw } => {
                tree.push(("yaw".into(), Attr::Float(*yaw)));
            }
        }
        tree.push(("type".into(), Attr::Str(self.type_code().into())));
        tree
    }

    /// `EntityAnimalBot.FromBytes` + `FromAttribute`.
    pub fn from_tree(tree: &Tree) -> Option<Self> {
        let get = |key: &str| tree.iter().find(|(k, _)| k == key).map(|(_, v)| v);
        let double = |key: &str| match get(key) {
            Some(Attr::Double(v)) => *v,
            Some(Attr::Float(v)) => f64::from(*v),
            Some(Attr::Int(v)) => f64::from(*v),
            _ => 0.0,
        };
        let float = |key: &str, default: f32| match get(key) {
            Some(Attr::Float(v)) => *v,
            Some(Attr::Double(v)) => *v as f32,
            Some(Attr::Int(v)) => *v as f32,
            _ => default,
        };
        let string = |key: &str| match get(key) {
            Some(Attr::Str(v)) => v.clone(),
            _ => String::new(),
        };
        let boolean = |key: &str| matches!(get(key), Some(Attr::Bool(true)));
        Some(match string("type").as_str() {
            "tp" => NpcCommand::Tp {
                x: double("x"),
                y: double("y"),
                z: double("z"),
            },
            "goto" => NpcCommand::Goto {
                x: double("x"),
                y: double("y"),
                z: double("z"),
                anim_speed: float("animSpeed", 0.0),
                goto_speed: float("gotoSpeed", 0.0),
                anim_code: string("animCode"),
                astar: boolean("astar"),
            },
            "anim" => NpcCommand::Anim {
                anim_code: string("animCode"),
                anim_speed: float("animSpeed", 1.0),
            },
            "lookat" => NpcCommand::Lookat {
                yaw: float("yaw", 0.0),
            },
            _ => return None,
        })
    }
}

/// Body-side work queued by a command handler for the next AI tick.
#[derive(Debug, Clone, PartialEq)]
pub enum NpcEffect {
    Start(NpcCommand),
    Stop(NpcCommand),
}

/// Persistent part of an animal bot (`Commands`, `LoopCommands`,
/// `currentCommand`), stored in the mob's saved behavior.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NpcSaved {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<NpcCommand>,
    #[serde(default, rename = "loop")]
    pub loop_commands: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub current_command: String,
}

/// Runtime part of an animal bot (`ExecutingCommands`, `commandQueueActive`).
#[derive(Debug, Default)]
pub struct NpcRuntime {
    pub executing: VecDeque<NpcCommand>,
    pub active: bool,
    pub effects: Vec<NpcEffect>,
    /// `linepathTraverser`, created on the first AI tick.
    pub line: Option<crate::ai::pathfind::StraightLineTraverser>,
    /// Pending goto `OnDone` callbacks by traverser callback owner.
    pub on_done: Vec<(u32, String)>,
    pub next_owner: u32,
    /// `EntityPlayerBot.lastRunningRightHeldIdleAnimation` and left.
    pub last_right_idle: Option<String>,
    pub last_left_idle: Option<String>,
}

/// Traverser callback owners at or above this value belong to the npc
/// command queue (task owners are small task indices).
pub const OWNER_BASE: u32 = 0x4e50_0000;

/// `EntityAnimalBot.StartExecuteCommands(enqueue)`.
pub fn start_execute(saved: &mut NpcSaved, rt: &mut NpcRuntime, enqueue: bool) {
    if enqueue {
        rt.executing.extend(saved.commands.iter().cloned());
    }
    if let Some(cmd) = rt.executing.front() {
        rt.effects.push(NpcEffect::Start(cmd.clone()));
        saved.current_command = cmd.type_code().to_string();
    }
    rt.active = true;
}

/// `EntityAnimalBot.StopExecuteCommands`.
pub fn stop_execute(saved: &mut NpcSaved, rt: &mut NpcRuntime) {
    if let Some(cmd) = rt.executing.front() {
        rt.effects.push(NpcEffect::Stop(cmd.clone()));
    }
    rt.executing.clear();
    rt.active = false;
    saved.current_command.clear();
}

/// `InventoryGear`: 15 character slots, 2 hand slots, 2 backpack slots.
pub const GEAR_SLOTS: usize = 19;
pub const GEAR_RIGHT_HAND: usize = 15;
pub const GEAR_LEFT_HAND: usize = 16;

/// `EnumCharacterDressType` index of a `clothescategory`.
pub fn dress_type(category: &str) -> Option<usize> {
    Some(match category.to_ascii_lowercase().as_str() {
        "head" => 0,
        "shoulder" => 1,
        "upperbody" => 2,
        "lowerbody" => 3,
        "foot" => 4,
        "hand" => 5,
        "neck" => 6,
        "emblem" => 7,
        "face" => 8,
        "waist" => 9,
        "arm" => 10,
        "upperbodyover" => 11,
        "armorhead" => 12,
        "armorbody" => 13,
        "armorlegs" => 14,
        _ => return None,
    })
}

/// `InventoryBase.GetBestSuitedSlot` over `InventoryGear`: the first empty
/// slot that can hold the stack. Character slots only take their dress type,
/// hand (`ItemSlotSurvival`) slots take anything; backpack slots are not
/// considered for non-backpack spawn gear.
pub fn gear_slot_for<T>(gear: &[Option<T>], clothes_category: Option<&str>) -> Option<usize> {
    let dress = clothes_category.and_then(dress_type);
    (0..GEAR_SLOTS.min(gear.len()))
        .filter(|&i| gear[i].is_none())
        .find(|&i| match i {
            0..=14 => dress == Some(i),
            GEAR_RIGHT_HAND | GEAR_LEFT_HAND => true,
            _ => false,
        })
}

/// `EntityAnimalBot` and its `EntityPlayerBot` subclass.
pub fn is_bot_class(class: &str) -> bool {
    matches!(class, "EntityAnimalBot" | "EntityPlayerBot")
}

/// `Vec3d.ToString()`.
pub fn vec3d_string(x: f64, y: f64, z: f64) -> String {
    format!("x={}, y={}, z={}", cs_double(x), cs_double(y), cs_double(z))
}

/// .NET `double.ToString()` (shortest round-trip, `E` notation outside
/// 1e-5..1e15).
pub fn cs_double(value: f64) -> String {
    cs_number(value, format!("{value:e}"), format!("{value}"), 15)
}

/// .NET `float.ToString()`.
pub fn cs_float(value: f32) -> String {
    cs_number(f64::from(value), format!("{value:e}"), format!("{value}"), 7)
}

fn cs_number(value: f64, sci: String, plain: String, _digits: usize) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "∞" } else { "-∞" }.into();
    }
    let abs = value.abs();
    if abs != 0.0 && (abs >= 1e15 || abs < 1e-5) {
        // Rust `1.5e20` -> .NET `1.5E+20`; `1e-7` -> `1E-07`.
        let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
        let exp: i32 = exp.parse().unwrap_or(0);
        let sign = if exp < 0 { '-' } else { '+' };
        return format!("{mantissa}E{sign}{:02}", exp.abs());
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_commands_like_vanilla() {
        let goto = NpcCommand::Goto {
            x: 512000.5,
            y: 110.0,
            z: 511999.25,
            anim_code: "walk".into(),
            goto_speed: 0.02,
            anim_speed: 1.0,
            astar: false,
        };
        assert_eq!(
            goto.describe(),
            "walk to x=512000.5, y=110, z=511999.25 (gotospeed 0.02, animspeed 1)"
        );
        assert_eq!(
            NpcCommand::Lookat { yaw: 1.5 }.describe(),
            "Look at 1.5"
        );
        assert_eq!(
            NpcCommand::Tp { x: 1.0, y: 2.0, z: 3.0 }.describe(),
            "Teleport to x=1, y=2, z=3"
        );
        assert_eq!(cs_float(1e-7), "1E-07");
    }

    #[test]
    fn command_tree_round_trips() {
        for cmd in [
            NpcCommand::Tp { x: 1.0, y: 2.0, z: 3.0 },
            NpcCommand::Goto {
                x: 1.0,
                y: 2.0,
                z: 3.0,
                anim_code: "run".into(),
                goto_speed: 0.05,
                anim_speed: 1.5,
                astar: true,
            },
            NpcCommand::Anim {
                anim_code: "wave".into(),
                anim_speed: 1.0,
            },
            NpcCommand::Lookat { yaw: 0.5 },
        ] {
            assert_eq!(NpcCommand::from_tree(&cmd.to_tree()), Some(cmd));
        }
    }

    #[test]
    fn start_and_stop_track_current_command() {
        let mut saved = NpcSaved {
            commands: vec![NpcCommand::Lookat { yaw: 1.0 }, NpcCommand::Tp { x: 0.0, y: 0.0, z: 0.0 }],
            ..Default::default()
        };
        let mut rt = NpcRuntime::default();
        start_execute(&mut saved, &mut rt, true);
        assert!(rt.active);
        assert_eq!(rt.executing.len(), 2);
        assert_eq!(saved.current_command, "lookat");
        stop_execute(&mut saved, &mut rt);
        assert!(!rt.active && rt.executing.is_empty());
        assert_eq!(saved.current_command, "");
        assert_eq!(rt.effects.len(), 2);
    }
}
