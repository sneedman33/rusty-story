//! Task ports and the `AiTaskRegistry` factory.

pub mod basic;
pub mod butterfly;
pub mod combat;
mod eidolon;
mod erel;
pub mod fish;
pub mod follow;
pub mod misc;

use super::task::{AiTask, Cfg, Cx, GuardKind, TaskBase};

/// Default `ExecutionChance` set by each task's `SetDefaultValues`.
fn default_execution_chance(code: &str) -> f64 {
    match code {
        "wander" => 0.02,
        "getoutofwater" => 0.04,
        "fleeentity" | "seekentity" | "seektargetingentity" | "jealousseekentity" => 0.1,
        "stayclosetoentity" | "stayclosetoguardedentity" | "followleadholder" => 0.01,
        "seekfoodandeat" => 0.995,
        "butterflyrest" | "butterflyfeedonflowers" => 0.07,
        "fishmovefast" => 0.015,
        "throwatentity" | "stayinrange" | "turretmode" => 0.1,
        "useinventory" => 0.995,
        "bellalarm" => 0.05,
        "seekblockandlay" => 0.03,
        "cometoowner" => 0.01,
        "seekbobber" => 0.1,
        "butterflychase" => 0.03,
        "butterflyflee" => 0.05,
        _ => 1.0,
    }
}

/// `Activator.CreateInstance(AiTaskRegistry.TaskTypes[code], ...)`.
pub fn create_task(
    code: &str,
    raw: &serde_json::Value,
    index: usize,
    cx: &mut Cx<'_, '_>,
) -> Option<Box<dyn AiTask>> {
    let c = Cfg(raw);
    let mut def = default_execution_chance(code);
    // Obsolete JSON aliases of `ExecutionChance`.
    if let Some(v) = c
        .get("wanderChance")
        .or_else(|| c.get("chance"))
        .and_then(|v| v.as_f64())
    {
        def = v;
    }
    let base = TaskBase::new(code, &c, &cx.me.ty, &mut cx.w.rng, cx.w.elapsed_ms, def);
    let task: Box<dyn AiTask> = match code {
        "wander" => Box::new(basic::Wander::new(base, &c, index)),
        "idle" => Box::new(basic::Idle::new(base, &c, cx)),
        "lookaround" => Box::new(basic::LookAround::new(base, &c, cx)),
        "getoutofwater" => Box::new(basic::GetOutOfWater::new(base, &c, index)),
        "fleeentity" => Box::new(combat::FleeEntity::new(base, &c, index, cx)),
        "seekentity" => Box::new(combat::SeekEntity::new(base, &c, index, GuardKind::None)),
        "seektargetingentity" => Box::new(combat::SeekEntity::new(
            base,
            &c,
            index,
            GuardKind::TargetingEntity,
        )),
        "jealousseekentity" => {
            Box::new(combat::SeekEntity::new(base, &c, index, GuardKind::Jealous))
        }
        "meleeattack" => Box::new(combat::MeleeAttack::new(base, &c, GuardKind::None)),
        "meleeattacktargetingentity" => Box::new(combat::MeleeAttack::new(
            base,
            &c,
            GuardKind::TargetingEntity,
        )),
        "jealousmeleeattack" => Box::new(combat::MeleeAttack::new(base, &c, GuardKind::Jealous)),
        "stayclosetoentity" => Box::new(follow::StayClose::new(
            base,
            &c,
            index,
            follow::StayKind::Plain,
        )),
        "followleadholder" => Box::new(follow::StayClose::new(
            base,
            &c,
            index,
            follow::StayKind::LeadHolder,
        )),
        "stayclosetoguardedentity" => Box::new(follow::StayClose::new(
            base,
            &c,
            index,
            follow::StayKind::Guarded,
        )),
        "seekfoodandeat" => Box::new(follow::SeekFoodAndEat::new(base, &c, index, cx)),
        "fishmovefast" => Box::new(fish::FishMoveFast::new(base, &c, index)),
        "fishoutofwater" => Box::new(fish::FishOutOfWater::new(base, &c, index)),
        "seekbobber" => Box::new(combat::SeekEntity::new(base, &c, index, GuardKind::None)),
        "cometoowner" => Box::new(follow::StayClose::new(
            base,
            &c,
            index,
            follow::StayKind::Owner,
        )),
        "useinventory" => Box::new(misc::UseInventory::new(base, &c)),
        "throwatentity" => Box::new(misc::ThrowAtEntity::new(base, &c)),
        "eidolonslam" => Box::new(eidolon::EidolonSlam::new(base, &c)),
        "flywander" => Box::new(erel::FlyWander::new(base, &c)),
        "flyleave" => Box::new(erel::FlyLeave::new(base, &c)),
        "flycircle" => Box::new(erel::FlyCircle::new(base, &c)),
        "flycircleifentity" => Box::new(erel::FlyCircleIfEntity::new(base, &c)),
        "flycircletarget" => Box::new(erel::FlyCircleTarget::new(base, &c)),
        "firefeathersattack" => Box::new(erel::FireFeathersAttack::new(base, &c)),
        "flyswoopattack" => Box::new(erel::FlySwoopAttack::new(base, &c)),
        "flydiveattack" => Box::new(erel::FlyDiveAttack::new(base, &c)),
        "lookatentity" => Box::new(erel::LookAtEntity::new(base, &c, cx)),
        "eidolonmeleeattack" => Box::new(combat::MeleeAttack::new(base, &c, GuardKind::None)),
        "stayinrange" => Box::new(misc::StayInRange::new(base, &c, index)),
        "turretmode" => Box::new(misc::TurretMode::new(base, &c)),
        "bellalarm" => Box::new(misc::BellAlarm::new(base, &c, cx)),
        "seekblockandlay" => Box::new(misc::SeekBlockAndLay::new(base, &c, index)),
        "butterflywander" => Box::new(butterfly::ButterflyWander::new(base, &c, cx)),
        "butterflyrest" => Box::new(butterfly::ButterflySit::new(base, &c, index, false, cx)),
        "butterflyfeedonflowers" => {
            Box::new(butterfly::ButterflySit::new(base, &c, index, true, cx))
        }
        "butterflychase" => Box::new(butterfly::ButterflyChaseFlee::new(
            base, &c, index, false, cx,
        )),
        "butterflyflee" => Box::new(butterfly::ButterflyChaseFlee::new(
            base, &c, index, true, cx,
        )),
        _ => return None,
    };
    Some(task)
}
