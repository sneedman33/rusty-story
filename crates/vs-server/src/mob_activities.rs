//! Parser for vanilla `config/activitycollections` files.
//!
//! Villagers and traders use `EntityBehaviorActivityDriven`: a small
//! scheduling system that selects an activity per slot, evaluates JSON
//! conditions (time of day, position, held item, ...) and executes a sequence
//! of actions. This module keeps the data model close to the shipped JSON so
//! the simulation in `mobs.rs` can drive the same schedules without depending
//! on the .NET runtime.

use std::path::PathBuf;

use serde_json::Value;

#[derive(Debug, Clone, Default)]
pub struct ActivityCollection {
    #[allow(dead_code)]
    pub name: String,
    pub activities: Vec<Activity>,
}

#[derive(Debug, Clone)]
pub struct Activity {
    pub slot: i32,
    pub priority: f64,
    pub code: String,
    pub conditions: Vec<Condition>,
    /// Vanilla's `EnumConditionLogicOp`: false = OR, true = AND.
    pub conditions_and: bool,
    pub actions: Vec<Action>,
    /// `IEntityAction.Type` of each action, for `EntityDebugMode`.
    pub action_types: Vec<&'static str>,
}

#[derive(Debug, Clone)]
pub enum Condition {
    TimeOfDay {
        min: f64,
        max: f64,
        invert: bool,
    },
    PositionVicinity {
        x: f64,
        y: f64,
        z: f64,
        range: f64,
        yrange: f64,
        invert: bool,
    },
    Coordinate {
        axis: i32,
        value: f64,
        invert: bool,
    },
    Held {
        code: String,
        invert: bool,
    },
    EmotionState {
        states: Vec<String>,
        invert: bool,
    },
    Temperature {
        below: f64,
        invert: bool,
    },
    Month {
        months: Vec<i32>,
        invert: bool,
    },
    LightLevel {
        min: f64,
        max: f64,
        kind: String,
        invert: bool,
    },
    AfterActivity {
        activities: Vec<String>,
        invert: bool,
    },
    Random {
        chance: f64,
        invert: bool,
    },
    BlockVicinity {
        code: String,
        range: f64,
        invert: bool,
    },
    EntityVicinity {
        code: String,
        range: f64,
        invert: bool,
    },
    Mounted {
        code: String,
        invert: bool,
    },
    /// `TemporalStormCondition`: storm strength above zero.
    TemporalStorm {
        invert: bool,
    },
    /// `VariableCondition` (`VariablesModSystem`).
    Variable {
        scope: i32,
        name: String,
        comparison: String,
        value: String,
        invert: bool,
    },
    Dressed {
        code: String,
        invert: bool,
    },
    Animation {
        codes: Vec<String>,
        invert: bool,
    },
    Unknown {
        invert: bool,
    },
}

#[derive(Debug, Clone)]
pub enum Action {
    Goto {
        x: f64,
        y: f64,
        z: f64,
        radius: f64,
    },
    Wait {
        seconds: f64,
    },
    Teleport {
        x: f64,
        y: f64,
        z: f64,
        yaw: f64,
    },
    Turn {
        yaw: f64,
    },
    StandardAi {
        seconds: f64,
    },
    Equip {
        left: bool,
        item_class: i32,
        code: String,
    },
    Unequip {
        left: bool,
    },
    StartActivity {
        codes: Vec<String>,
        slot: Option<i32>,
        priority: Option<f64>,
    },
    /// `ActivateBlockAction`: exact target (plus activity offset) when
    /// non-zero, otherwise the nearest `code` match within `range`.
    ActivateBlock {
        code: Option<String>,
        range: f64,
        exact: (f64, f64, f64),
        opened: Option<bool>,
        close_ms: Option<i64>,
    },
    /// `MountBlockAction` (beds): finishes once mounted.
    MountBlock {
        code: Option<String>,
        range: f64,
        exact: Option<(i32, i32, i32)>,
    },
    /// `UnmountAction`.
    Unmount,
    /// `SetVarAction`: `op` is `set`, `incrementby` or `decrementby`.
    SetVar {
        scope: i32,
        op: String,
        name: String,
        value: String,
    },
    /// An action with no server-side consequence (sounds, block activation,
    /// animations, variables, ...). It completes immediately.
    Instant,
}

/// Load a collection by the code in the entity's `activitydriven` behavior.
/// The game's asset roots are stored both as extracted-client and extracted
/// depending on how the reference assets were prepared.
pub fn load_collection(name: &str) -> Option<ActivityCollection> {
    let relative = PathBuf::from("config/activitycollections").join(format!("{name}.json"));
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let roots = [
        PathBuf::from("extracted-client/assets/survival"),
        PathBuf::from("extracted/assets/survival"),
        PathBuf::from("assets/survival"),
        manifest.join("extracted-client/assets/survival"),
        manifest.join("extracted/assets/survival"),
    ];
    for root in roots {
        let path = root.join(&relative);
        if let Ok(text) = std::fs::read_to_string(&path) {
            return parse_collection(&text);
        }
    }
    None
}

pub fn parse_collection(text: &str) -> Option<ActivityCollection> {
    let value: Value = json5::from_str(text).ok()?;
    let name = string_field(&value, &["Name"]).unwrap_or_default();
    let activities = array_field(&value, &["Activities"])
        .into_iter()
        .filter_map(parse_activity)
        .collect();
    Some(ActivityCollection { name, activities })
}

fn parse_activity(value: &Value) -> Option<Activity> {
    let slot = number_field(value, &["Slot"]).unwrap_or(0.0) as i32;
    let priority = number_field(value, &["Priority"]).unwrap_or(1.0);
    let code = string_field(value, &["Code", "Name"]).unwrap_or_default();
    let conditions = array_field(value, &["Conditions"])
        .into_iter()
        .map(parse_condition)
        .collect();
    let action_values = array_field(value, &["Actions"]);
    let action_types = action_values
        .iter()
        .map(|value| action_type_code(&type_name(value)))
        .collect();
    let actions = action_values.into_iter().filter_map(parse_action).collect();
    let conditions_and = number_field(value, &["ConditionsOp"]).unwrap_or(1.0) != 0.0;
    Some(Activity {
        slot,
        priority,
        code,
        conditions,
        conditions_and,
        actions,
        action_types,
    })
}

fn parse_condition(value: &Value) -> Condition {
    let invert = bool_field(value, &["Invert"]).unwrap_or(false);
    match type_name(value).as_str() {
        "TimeOfDayCondition" => Condition::TimeOfDay {
            min: number_field(value, &["minHour", "MinHour"]).unwrap_or(0.0),
            max: number_field(value, &["maxHour", "MaxHour"]).unwrap_or(24.0),
            invert,
        },
        "PositionVicinityCondition" => Condition::PositionVicinity {
            x: number_field(value, &["targetX", "TargetX"]).unwrap_or(0.0),
            y: number_field(value, &["targetY", "TargetY"]).unwrap_or(0.0),
            z: number_field(value, &["targetZ", "TargetZ"]).unwrap_or(0.0),
            range: number_field(value, &["range", "Range"]).unwrap_or(0.0),
            yrange: number_field(value, &["yrange", "YRange"]).unwrap_or(-1.0),
            invert,
        },
        "CoordinateCondition" => Condition::Coordinate {
            axis: number_field(value, &["Axis"]).unwrap_or(0.0) as i32,
            value: number_field(value, &["Value"]).unwrap_or(0.0),
            invert,
        },
        "HeldCondition" => Condition::Held {
            code: string_field(value, &["Code"]).unwrap_or_default(),
            invert,
        },
        "EmotionStateCondition" => Condition::EmotionState {
            states: string_field(value, &["emotionState"])
                .unwrap_or_default()
                .split(',')
                .map(|state| state.trim().to_string())
                .filter(|state| !state.is_empty())
                .collect(),
            invert,
        },
        "TemperatureCondition" => Condition::Temperature {
            below: number_field(value, &["belowTemperature"]).unwrap_or(0.0),
            invert,
        },
        "MonthCondition" => Condition::Month {
            months: string_field(value, &["month"])
                .unwrap_or_default()
                .split(',')
                .filter_map(|month| month.trim().parse().ok())
                .collect(),
            invert,
        },
        "LightLevelCondition" => {
            let kind = match field(value, &["lightLevelType"]) {
                Some(Value::Number(number)) => number.as_i64().unwrap_or(0).to_string(),
                Some(Value::String(name)) => name.clone(),
                _ => "MaxLight".to_string(),
            };
            Condition::LightLevel {
                min: number_field(value, &["minLight"]).unwrap_or(0.0),
                max: number_field(value, &["maxLight"]).unwrap_or(15.0),
                kind,
                invert,
            }
        }
        "AfterActivityCondition" => Condition::AfterActivity {
            activities: string_field(value, &["activity"])
                .unwrap_or_default()
                .split(',')
                .map(|activity| activity.trim().to_string())
                .filter(|activity| !activity.is_empty())
                .collect(),
            invert,
        },
        "RandomCondition" => Condition::Random {
            chance: number_field(value, &["chance"]).unwrap_or(1.0),
            invert,
        },
        "BlockVicinityCondition" => Condition::BlockVicinity {
            code: string_field(value, &["blockCode"]).unwrap_or_default(),
            range: number_field(value, &["searchRange"]).unwrap_or(0.0),
            invert,
        },
        "EntityVicinityCondition" => Condition::EntityVicinity {
            code: string_field(value, &["entityCode"]).unwrap_or_default(),
            range: number_field(value, &["range"]).unwrap_or(0.0),
            invert,
        },
        "MountedCondition" => Condition::Mounted {
            code: string_field(value, &["mountCode"]).unwrap_or_else(|| "*".to_string()),
            invert,
        },
        "TemporalStormCondition" => Condition::TemporalStorm { invert },
        "VariableCondition" => Condition::Variable {
            scope: number_field(value, &["scope"]).unwrap_or(0.0) as i32,
            name: string_field(value, &["Name"]).unwrap_or_default(),
            comparison: string_field(value, &["Comparison"]).unwrap_or_default(),
            value: string_field(value, &["Value"]).unwrap_or_default(),
            invert,
        },
        "DressedCondition" => Condition::Dressed {
            code: string_field(value, &["Code"]).unwrap_or_default(),
            invert,
        },
        "AnimationCondition" => Condition::Animation {
            codes: string_field(value, &["animCode"])
                .unwrap_or_default()
                .split(',')
                .map(|code| code.trim().to_string())
                .filter(|code| !code.is_empty())
                .collect(),
            invert,
        },
        _ => Condition::Unknown { invert },
    }
}

fn parse_action(value: &Value) -> Option<Action> {
    let action = match type_name(value).as_str() {
        "GotoAction" => Action::Goto {
            x: number_field(value, &["targetX", "TargetX"]).unwrap_or(0.0),
            y: number_field(value, &["targetY", "TargetY"]).unwrap_or(0.0),
            z: number_field(value, &["targetZ", "TargetZ"]).unwrap_or(0.0),
            radius: number_field(value, &["Radius", "radius"]).unwrap_or(0.0),
        },
        "WaitAction" => Action::Wait {
            seconds: number_field(value, &["durationSeconds"]).unwrap_or(0.0),
        },
        "TeleportAction" => Action::Teleport {
            x: number_field(value, &["TargetX", "targetX"]).unwrap_or(0.0),
            y: number_field(value, &["TargetY", "targetY"]).unwrap_or(0.0),
            z: number_field(value, &["TargetZ", "targetZ"]).unwrap_or(0.0),
            yaw: number_field(value, &["Yaw", "yaw"]).unwrap_or(0.0),
        },
        "TurnAction" => Action::Turn {
            yaw: number_field(value, &["yaw"]).unwrap_or(0.0),
        },
        "StandardAIAction" => Action::StandardAi {
            seconds: number_field(value, &["durationSeconds"]).unwrap_or(1.0),
        },
        "EquipAction" => {
            let target = string_field(value, &["Target"]).unwrap_or_default();
            let (item_class, code) =
                parse_item_stack(&string_field(value, &["Value"]).unwrap_or_default())
                    .unwrap_or((1, String::new()));
            Action::Equip {
                left: target.eq_ignore_ascii_case("lefthand"),
                item_class,
                code,
            }
        }
        "UnequipAction" => {
            let target = string_field(value, &["Target"]).unwrap_or_default();
            Action::Unequip {
                left: target.eq_ignore_ascii_case("lefthand"),
            }
        }
        "StartActivityAction" => Action::StartActivity {
            codes: string_field(value, &["activityCode"])
                .unwrap_or_default()
                .split(',')
                .map(|code| code.trim().to_string())
                .filter(|code| !code.is_empty())
                .collect(),
            slot: number_field(value, &["slot"])
                .map(|slot| slot as i32)
                .filter(|slot| *slot >= 0),
            priority: number_field(value, &["priority"]).filter(|priority| *priority >= 0.0),
        },
        "ActivateBlockAction" => {
            let args = string_field(value, &["activateArgs"])
                .and_then(|text| json5::from_str::<Value>(&text).ok());
            Action::ActivateBlock {
                code: string_field(value, &["targetBlockCode"]).map(|code| strip_game_domain(&code)),
                range: number_field(value, &["searchRange"]).unwrap_or(0.0),
                exact: (
                    number_field(value, &["targetX"]).unwrap_or(0.0),
                    number_field(value, &["targetY"]).unwrap_or(0.0),
                    number_field(value, &["targetZ"]).unwrap_or(0.0),
                ),
                opened: args.as_ref().and_then(|args| args.get("opened")).and_then(Value::as_bool),
                close_ms: args.as_ref().and_then(|args| args.get("close")).and_then(Value::as_f64).map(|v| v as i64),
            }
        }
        "MountBlockAction" => Action::MountBlock {
            code: string_field(value, &["targetBlockCode"]).map(|code| strip_game_domain(&code)),
            range: number_field(value, &["searchRange"]).unwrap_or(0.0),
            exact: field(value, &["targetPosition"]).and_then(|pos| {
                Some((
                    number_field(pos, &["X", "x"])? as i32,
                    number_field(pos, &["Y", "y"])? as i32,
                    number_field(pos, &["Z", "z"])? as i32,
                ))
            }),
        },
        "UnmountAction" => Action::Unmount,
        "SetVarAction" => Action::SetVar {
            scope: number_field(value, &["scope"]).unwrap_or(0.0) as i32,
            op: string_field(value, &["op"]).unwrap_or_default(),
            name: string_field(value, &["name"]).unwrap_or_default(),
            value: string_field(value, &["value"]).unwrap_or_default(),
        },
        _ => Action::Instant,
    };
    Some(action)
}

fn parse_item_stack(value: &str) -> Option<(i32, String)> {
    let parsed: Value = json5::from_str(value).ok()?;
    let item_class = match string_field(&parsed, &["type"]).as_deref() {
        Some("block") => 0,
        _ => 1,
    };
    string_field(&parsed, &["code"]).map(|code| (item_class, code))
}

/// `IEntityAction.Type` for an action class name.
fn action_type_code(class: &str) -> &'static str {
    match class {
        "UnmountAction" => "unmount",
        "StartActivityAction" => "startactivity",
        "DressAction" => "dress",
        "SetVarAction" => "setvariable",
        "TriggerEmotionStateAction" => "triggeremotionstate",
        "LookatBlockAction" => "lookatblock",
        "TurnAction" => "turn",
        "LookatEntityAction" => "lookatentity",
        "StandardAIAction" => "standardai",
        "GotoAction" => "goto",
        "StopAnimationAction" => "stopanimation",
        "JumpAction" => "jump",
        "ActivateBlockAction" => "activateblock",
        "PlayAnimationAction" => "playanimation",
        "TeleportAction" => "teleport",
        "EquipAction" => "equip",
        "WaitAction" => "wait",
        "TalkAction" => "talk",
        "PlaySoundAction" => "playsound",
        "UndressAction" => "undress",
        "PlaySongAction" => "playsong",
        "MountBlockAction" => "mountblock",
        "UnequipAction" => "unequip",
        _ => "",
    }
}

/// `AssetLocation` paths default to the `game` domain.
fn strip_game_domain(code: &str) -> String {
    code.strip_prefix("game:").unwrap_or(code).to_string()
}

fn type_name(value: &Value) -> String {
    string_field(value, &["$type"])
        .unwrap_or_default()
        .split(',')
        .next()
        .unwrap_or_default()
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn field<'a>(value: &'a Value, names: &[&str]) -> Option<&'a Value> {
    let object = value.as_object()?;
    for name in names {
        if let Some(value) = object.get(*name) {
            return Some(value);
        }
    }
    for (key, value) in object {
        if names.iter().any(|name| name.eq_ignore_ascii_case(key)) {
            return Some(value);
        }
    }
    None
}

fn string_field(value: &Value, names: &[&str]) -> Option<String> {
    field(value, names).and_then(|value| value.as_str().map(str::to_string))
}

fn number_field(value: &Value, names: &[&str]) -> Option<f64> {
    field(value, names).and_then(|value| {
        value
            .as_f64()
            .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
    })
}

fn bool_field(value: &Value, names: &[&str]) -> Option<bool> {
    field(value, names).and_then(|value| {
        value
            .as_bool()
            .or_else(|| value.as_i64().map(|number| number != 0))
            .or_else(|| {
                value
                    .as_str()
                    .map(|text| matches!(text.to_ascii_lowercase().as_str(), "true" | "1"))
            })
    })
}

/// The asset files wrap arrays in `{ "$type": ..., "$values": [...] }`.
fn array_field<'a>(value: &'a Value, names: &[&str]) -> Vec<&'a Value> {
    let Some(value) = field(value, names) else {
        return Vec::new();
    };
    if let Some(values) = field(value, &["$values"]).and_then(Value::as_array) {
        return values.iter().collect();
    }
    if let Some(values) = value.as_array() {
        return values.iter().collect();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_reads_goto_and_time_conditions() {
        let text = r#"{
            "Name": "test",
            "Activities": { "$values": [{
                "Slot": 0, "Priority": 2.0, "Code": "walk",
                "Conditions": { "$values": [{
                    "$type": "Vintagestory.GameContent.TimeOfDayCondition, VSSurvivalMod",
                    "minHour": 8, "maxHour": 18, "Invert": false
                }]},
                "Actions": { "$values": [{
                    "$type": "Vintagestory.GameContent.GotoAction, VSSurvivalMod",
                    "targetX": 1, "targetY": 2, "targetZ": 3, "Radius": 0
                }]}
            }]}
        }"#;
        let collection = parse_collection(text).expect("collection");
        assert_eq!(collection.activities.len(), 1);
        let activity = &collection.activities[0];
        assert_eq!(activity.code, "walk");
        assert!(matches!(
            activity.conditions[0],
            Condition::TimeOfDay {
                min: 8.0,
                max: 18.0,
                ..
            }
        ));
        assert!(matches!(
            activity.actions[0],
            Action::Goto {
                x: 1.0,
                y: 2.0,
                z: 3.0,
                ..
            }
        ));
    }

    #[test]
    fn shipped_baker_collection_parses() {
        let Some(collection) = load_collection("baker") else {
            return;
        };
        assert!(collection.activities.len() > 10);
        assert!(collection
            .activities
            .iter()
            .any(|activity| activity.code.starts_with("goto")));
    }
}
