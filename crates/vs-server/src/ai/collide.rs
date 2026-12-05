//! Server-side `Block.OnEntityCollide` and `Block.OnEntityInside` effects
//! that damage the touching entity: burning coal piles, hot tool and ingot
//! molds, burning forges (and the bellows' forge lookup), and
//! `BlockDamageOnTouch` spikes/cacti.

use super::blocks::{BlockEntityState, BlockProps};
use super::geom::Vec3d;

/// One `OnEntityCollide` call recorded by `CollisionTester`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Collide {
    pub pos: (i32, i32, i32),
    pub block: i32,
    /// Push-out axis: 0 = x, 1 = y, 2 = z.
    pub axis: u8,
    /// `collideSpeed`: the per-tick motion after this push-out.
    pub speed: Vec3d,
    /// `isImpact`: `!entity.CollidedVertically` for the y axis.
    pub is_impact: bool,
}

/// `entity.ReceiveDamage` from a touched block.
#[derive(Debug, Clone, PartialEq)]
pub struct ContactDamage {
    /// `DamageSource.SourcePos` (the block position).
    pub pos: (i32, i32, i32),
    /// `EnumDamageType` name.
    pub damage_type: String,
    pub tier: i32,
    pub amount: f32,
    /// `entity.Ignite()` (burning coal pile, 12.5% per burn).
    pub ignite: bool,
    /// `entity.Pos.Motion.Set(0, 0, 0)` (sprinting into spikes).
    pub stop_motion: bool,
}

/// The touching entity's state the handlers read and write.
pub struct ContactEntity<'a> {
    /// `entity.Code` (domain optional).
    pub code: &'a str,
    /// `EntityAgent.ServerControls.Sprint`; `None` for non-agents.
    pub sprinting: Option<bool>,
    /// `entity.Pos.Motion.LengthSq()`.
    pub motion_len_sq: f64,
    /// `Attributes["lastCoalBurnTick"]`.
    pub last_coal_burn_ms: &'a mut i64,
}

fn fire(pos: (i32, i32, i32), amount: f32) -> ContactDamage {
    ContactDamage {
        pos,
        damage_type: "Fire".to_string(),
        tier: 0,
        amount,
        ignite: false,
        stop_motion: false,
    }
}

fn strip_domain(code: &str) -> &str {
    code.strip_prefix("game:").unwrap_or(code)
}

/// `BlockDamageOnTouch.OnLoaded` attributes.
struct TouchConfig {
    sprint_into_damage: f32,
    fall_into_damage_mul: f32,
    immune: Vec<String>,
    damage_type: String,
    damage_tier: i32,
    collision_speed_threshold: f64,
    inside_probability: f64,
}

impl TouchConfig {
    fn of(props: &BlockProps) -> Self {
        let attrs = props.attributes.as_deref();
        let get = |key: &str| attrs.and_then(|a| a.get(key));
        let num = |key: &str, default: f64| get(key).and_then(|v| v.as_f64()).unwrap_or(default);
        Self {
            sprint_into_damage: num("sprintIntoDamage", 1.0) as f32,
            fall_into_damage_mul: num("fallIntoDamageMul", 15.0) as f32,
            immune: get("immuneCreatures")
                .and_then(|v| v.as_array())
                .map(|list| {
                    list.iter()
                        .filter_map(|v| v.as_str())
                        .map(|s| strip_domain(s).to_string())
                        .collect()
                })
                .unwrap_or_default(),
            damage_type: get("damageType")
                .and_then(|v| v.as_str())
                .unwrap_or("PiercingAttack")
                .to_string(),
            damage_tier: get("damageTier").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            collision_speed_threshold: f64::from(num("collisionSpeedThreshold", 0.3) as f32),
            inside_probability: f64::from(num("onEntityInsideDamageProbability", 0.2) as f32),
        }
    }

    fn immune(&self, code: &str) -> bool {
        let code = strip_domain(code);
        self.immune.iter().any(|c| c == code)
    }
}

fn is_damage_on_touch(class: &str) -> bool {
    matches!(class, "BlockDamageOnTouch" | "BlockPlantDamageOnTouch")
}

/// Server-side `Block.OnEntityCollide`. `rand` is `world.Rand.NextDouble`,
/// drawn in the vanilla order.
pub fn on_entity_collide(
    props: &BlockProps,
    be: &dyn BlockEntityState,
    c: &Collide,
    entity: &mut ContactEntity<'_>,
    now_ms: i64,
    rand: &mut dyn FnMut() -> f64,
) -> Option<ContactDamage> {
    match props.class.as_str() {
        "BlockCoalPile" => {
            if !be.is_burning(c.pos) {
                return None;
            }
            let last = *entity.last_coal_burn_ms;
            let mut out = None;
            if now_ms - last > 1000 {
                let mut damage = fire(c.pos, 1.0);
                *entity.last_coal_burn_ms = now_ms;
                damage.ignite = rand() < 0.125;
                out = Some(damage);
            }
            if last > now_ms {
                *entity.last_coal_burn_ms = now_ms;
            }
            out
        }
        "BlockToolMold" | "BlockForge" | "BlockBellows" => {
            if rand() >= 0.05 {
                return None;
            }
            let hot = if props.class == "BlockToolMold" {
                be.mold_temperature(c.pos) > 300.0
            } else {
                // `GetBlockEntity<BlockEntityForge>(pos).IsBurning`; the
                // bellows looks at its own position, which never holds a
                // forge.
                props.class == "BlockForge" && be.is_burning(c.pos)
            };
            hot.then(|| fire(c.pos, 0.5))
        }
        "BlockIngotMold" => {
            if rand() > 0.05 {
                return None;
            }
            (be.mold_temperature(c.pos) > 300.0).then(|| fire(c.pos, 0.5))
        }
        class if is_damage_on_touch(class) => {
            let cfg = TouchConfig::of(props);
            if !(c.axis == 1 && c.is_impact) || -c.speed.y < cfg.collision_speed_threshold {
                return None;
            }
            if cfg.immune(entity.code) {
                return None;
            }
            Some(ContactDamage {
                pos: c.pos,
                damage_type: cfg.damage_type,
                tier: cfg.damage_tier,
                amount: (c.speed.y * f64::from(cfg.fall_into_damage_mul)).abs() as f32,
                ignite: false,
                stop_motion: false,
            })
        }
        _ => None,
    }
}

/// Server-side `Block.OnEntityInside` for `BlockDamageOnTouch`: sprinting
/// agents get pricked with `onEntityInsideDamageProbability` and stopped.
pub fn on_entity_inside(
    props: &BlockProps,
    pos: (i32, i32, i32),
    entity: &ContactEntity<'_>,
    rand: &mut dyn FnMut() -> f64,
) -> Option<ContactDamage> {
    if !is_damage_on_touch(&props.class) {
        return None;
    }
    if entity.sprinting != Some(true) || entity.motion_len_sq <= 0.001 {
        return None;
    }
    let cfg = TouchConfig::of(props);
    if cfg.immune(entity.code) || rand() >= cfg.inside_probability {
        return None;
    }
    Some(ContactDamage {
        pos,
        damage_type: "PiercingAttack".to_string(),
        tier: 0,
        amount: cfg.sprint_into_damage,
        ignite: false,
        stop_motion: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Be {
        burning: bool,
        temp: f32,
    }

    impl BlockEntityState for Be {
        fn is_burning(&self, _pos: (i32, i32, i32)) -> bool {
            self.burning
        }
        fn mold_temperature(&self, _pos: (i32, i32, i32)) -> f32 {
            self.temp
        }
    }

    fn props(class: &str, attrs: serde_json::Value) -> BlockProps {
        let mut p = BlockProps::test_default();
        p.class = class.to_string();
        p.attributes = Some(std::sync::Arc::new(attrs));
        p
    }

    fn landing(speed_y: f64) -> Collide {
        Collide {
            pos: (1, 2, 3),
            block: 7,
            axis: 1,
            speed: Vec3d::new(0.0, speed_y, 0.0),
            is_impact: true,
        }
    }

    #[test]
    fn burning_coal_pile_burns_once_a_second() {
        let pile = props("BlockCoalPile", serde_json::json!({}));
        let be = Be { burning: true, temp: 20.0 };
        let mut last = 0;
        let mut e = ContactEntity { code: "wolf-male", sprinting: Some(false), motion_len_sq: 0.0, last_coal_burn_ms: &mut last };
        let mut rolls = vec![0.1, 0.9].into_iter();
        let mut rand = || rolls.next().unwrap();
        let hit = on_entity_collide(&pile, &be, &landing(-0.1), &mut e, 5000, &mut rand).unwrap();
        assert_eq!((hit.damage_type.as_str(), hit.amount, hit.ignite), ("Fire", 1.0, true));
        assert!(on_entity_collide(&pile, &be, &landing(-0.1), &mut e, 5900, &mut rand).is_none());
        let hit = on_entity_collide(&pile, &be, &landing(-0.1), &mut e, 6001, &mut rand).unwrap();
        assert!(!hit.ignite);
        let cold = Be { burning: false, temp: 20.0 };
        assert!(on_entity_collide(&pile, &cold, &landing(-0.1), &mut e, 9000, &mut || 0.0).is_none());
    }

    #[test]
    fn spikes_hurt_on_fast_landings_unless_immune() {
        let spikes = props(
            "BlockDamageOnTouch",
            serde_json::json!({"fallIntoDamageMul": 15, "damageType": "PiercingAttack", "damageTier": 1, "immuneCreatures": ["locust-bronze"]}),
        );
        let be = Be { burning: false, temp: 20.0 };
        let mut last = 0;
        let mut e = ContactEntity { code: "player", sprinting: Some(false), motion_len_sq: 0.0, last_coal_burn_ms: &mut last };
        let hit = on_entity_collide(&spikes, &be, &landing(-0.4), &mut e, 0, &mut || 0.0).unwrap();
        assert_eq!((hit.damage_type.as_str(), hit.tier), ("PiercingAttack", 1));
        assert!((hit.amount - 6.0).abs() < 1e-5);
        assert!(on_entity_collide(&spikes, &be, &landing(-0.2), &mut e, 0, &mut || 0.0).is_none());
        let mut last = 0;
        let mut locust = ContactEntity { code: "game:locust-bronze", sprinting: None, motion_len_sq: 0.0, last_coal_burn_ms: &mut last };
        assert!(on_entity_collide(&spikes, &be, &landing(-0.4), &mut locust, 0, &mut || 0.0).is_none());

        let mut last = 0;
        let runner = ContactEntity { code: "player", sprinting: Some(true), motion_len_sq: 0.01, last_coal_burn_ms: &mut last };
        let hit = on_entity_inside(&spikes, (0, 0, 0), &runner, &mut || 0.1).unwrap();
        assert!(hit.stop_motion && hit.amount == 1.0);
        assert!(on_entity_inside(&spikes, (0, 0, 0), &runner, &mut || 0.3).is_none());
    }

    #[test]
    fn hot_molds_and_forges_burn_on_a_five_percent_roll() {
        let be = Be { burning: true, temp: 900.0 };
        let mut last = 0;
        let mut e = ContactEntity { code: "player", sprinting: None, motion_len_sq: 0.0, last_coal_burn_ms: &mut last };
        for class in ["BlockToolMold", "BlockIngotMold", "BlockForge"] {
            let p = props(class, serde_json::json!({}));
            let hit = on_entity_collide(&p, &be, &landing(-0.1), &mut e, 0, &mut || 0.01).unwrap();
            assert_eq!(hit.amount, 0.5);
            assert!(on_entity_collide(&p, &be, &landing(-0.1), &mut e, 0, &mut || 0.5).is_none());
        }
        let bellows = props("BlockBellows", serde_json::json!({}));
        assert!(on_entity_collide(&bellows, &be, &landing(-0.1), &mut e, 0, &mut || 0.01).is_none());
    }
}
