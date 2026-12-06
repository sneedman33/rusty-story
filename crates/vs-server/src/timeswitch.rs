//! Port of vanilla `Timeswitch` (the past dimension, `Dimensions.AltWorld`).
//!
//! The past is a `(2 * size - 1)²` chunk-column copy of the devastation area
//! stored in dimension 2. Players inside the area get the timeswitch skill in
//! hotbar slot 10 and can toggle between the present and the past with
//! `/timeswitch toggle` (the client hotkey and skill item send that command).
//! State changes travel on the `timeswitch` network channel as
//! `TimeSwitchState`; entity dimension changes as
//! `DimensionSwitchForEntity`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tracing::{info, warn};

use crate::dimensions::{ALT_WORLD, DIMENSION_BLOCKS, DIMENSION_CHUNKS, DIMENSION_HEIGHT};
use crate::packets;
use crate::session::ServerState;
use crate::world::{PlayerHandle, Position};
use crate::worldgen::AltDimensionMode;

/// Server channel id of `timeswitch` in the vanilla 1.22.7 channel table.
pub const CHANNEL_ID: i32 = 30;
/// `TimeSwitchState` message id on the channel.
const MSG_STATE: i32 = 0;
/// `DimensionSwitchForEntity` message id on the channel.
const MSG_DIMENSION_SWITCH: i32 = 1;
/// Hotbar slot of the skill item (`GetHotbarInventory()[10]`).
const SKILL_SLOT: usize = 10;
/// `EnumChatType.Notification`.
const CHAT_NOTIFICATION: i32 = 4;
/// `EnumGameMode.Survival`.
const GAME_MODE_SURVIVAL: i32 = 1;
/// `EntityControls` flag bit of `Gliding`.
const CONTROL_GLIDING: u32 = 512;
const PLAYER_HALF_WIDTH: f64 = 0.3;
const PLAYER_HEIGHT: f64 = 1.85;

/// `TimeSwitchState`, one per player UID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeSwitchState {
    pub enabled: bool,
    pub activated: bool,
    pub player_uid: Option<String>,
    pub base_chunk_x: i32,
    pub base_chunk_z: i32,
    pub size: i32,
    pub forced_y: i32,
    pub failure_reason: String,
}

impl TimeSwitchState {
    /// `new TimeSwitchState(uid)`.
    pub fn new(uid: &str) -> Self {
        Self {
            enabled: false,
            activated: false,
            player_uid: Some(uid.to_string()),
            base_chunk_x: 0,
            base_chunk_z: 0,
            size: 3,
            forced_y: 0,
            failure_reason: String::new(),
        }
    }

    /// `new TimeSwitchState { failureReason = reason }` (no player UID).
    pub fn failure(reason: &str) -> Self {
        Self {
            player_uid: None,
            failure_reason: reason.to_string(),
            ..Self::new("")
        }
    }

    /// protobuf-net serialization: default (zero/false) scalars are omitted,
    /// non-null strings are always written.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.enabled {
            put_varint_field(&mut out, 1, 1);
        }
        if self.activated {
            put_varint_field(&mut out, 2, 1);
        }
        if let Some(uid) = &self.player_uid {
            put_string_field(&mut out, 3, uid);
        }
        for (field, value) in [
            (4, self.base_chunk_x),
            (5, self.base_chunk_z),
            (6, self.size),
            (7, self.forced_y),
        ] {
            if value != 0 {
                put_varint_field(&mut out, field, value as i64 as u64);
            }
        }
        put_string_field(&mut out, 8, &self.failure_reason);
        out
    }
}

/// `DimensionSwitchForEntity { entityId, dimension }`.
pub fn encode_dimension_switch(entity_id: i64, dimension: i32) -> Vec<u8> {
    let mut out = Vec::new();
    if entity_id != 0 {
        put_varint_field(&mut out, 1, entity_id as u64);
    }
    if dimension != 0 {
        put_varint_field(&mut out, 2, dimension as i64 as u64);
    }
    out
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn put_varint_field(out: &mut Vec<u8>, field: u32, value: u64) {
    put_varint(out, u64::from(field << 3));
    put_varint(out, value);
}

fn put_string_field(out: &mut Vec<u8>, field: u32, value: &str) {
    put_varint(out, u64::from((field << 3) | 2));
    put_varint(out, value.len() as u64);
    out.extend_from_slice(value.as_bytes());
}

/// `Timeswitch.spawnTeleportParticles` as `SimpleParticleProperties.ToBytes`.
pub fn teleport_particle_data(x: f64, y: f64, z: f64) -> Vec<u8> {
    teleport_particles(x, y, z, PLAYER_TELEPORT_PARTICLES)
}

/// The size-dependent arguments of the two vanilla `spawnTeleportParticles`.
#[derive(Debug, Clone, Copy)]
pub struct TeleportParticleShape {
    pub min_quantity: f32,
    pub max_quantity: f32,
    pub half_width: f64,
    pub height: f64,
    pub min_size: f32,
    pub max_size: f32,
}

/// `Timeswitch.spawnTeleportParticles` (players).
pub const PLAYER_TELEPORT_PARTICLES: TeleportParticleShape = TeleportParticleShape {
    min_quantity: 150.0,
    max_quantity: 200.0,
    half_width: 0.5,
    height: 1.8,
    min_size: 0.1,
    max_size: 0.2,
};

/// `EntityErel.spawnTeleportParticles`.
pub const EREL_TELEPORT_PARTICLES: TeleportParticleShape = TeleportParticleShape {
    min_quantity: 300.0,
    max_quantity: 400.0,
    half_width: 2.5,
    height: 5.8,
    min_size: 0.15,
    max_size: 0.3,
};

/// `SimpleParticleProperties.ToBytes` of a teleport particle burst.
pub fn teleport_particles(x: f64, y: f64, z: f64, shape: TeleportParticleShape) -> Vec<u8> {
    fn f32_(out: &mut Vec<u8>, value: f32) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    fn f64_(out: &mut Vec<u8>, value: f64) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    fn i32_(out: &mut Vec<u8>, value: i32) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    let mut out = Vec::with_capacity(160);
    // `new SimpleParticleProperties(min, max, ...)`: AddQuantity = max - min.
    f32_(&mut out, shape.min_quantity);
    f32_(&mut out, shape.max_quantity - shape.min_quantity);
    for value in [x - shape.half_width, y, z - shape.half_width] {
        f64_(&mut out, value);
    }
    for value in [2.0 * shape.half_width, shape.height, 2.0 * shape.half_width] {
        f64_(&mut out, value);
    }
    for _ in 0..3 {
        f32_(&mut out, -0.7);
    }
    // AddVelocity = maxVelocity - minVelocity = 1.4 - -0.7.
    for _ in 0..3 {
        f32_(&mut out, 1.4f32 - -0.7f32);
    }
    f32_(&mut out, 2.0); // LifeLength
    f32_(&mut out, 0.0); // GravityEffect
    f32_(&mut out, shape.min_size);
    f32_(&mut out, shape.max_size);
    i32_(&mut out, ((53 << 16) | (221 << 8) | 172) | 0x6400_0000);
    i32_(&mut out, 0); // VertexFlags
    i32_(&mut out, 0); // EnumParticleModel.Quad
    out.push(0); // ShouldDieInAir
    out.push(0); // ShouldDieInLiquid
    out.push(0); // OpacityEvolve present
    out.push(5); // EnumTransformFunction.QUADRATIC
    f32_(&mut out, -10.0);
    out.extend_from_slice(&[1, 1, 1, 1]); // Red/Green/Blue/SizeEvolve absent
    out.push(0); // SelfPropelled
    out.extend_from_slice(&[1, 1, 1, 1]); // colorBy*/climate/season null
    f32_(&mut out, 0.0); // Bounciness
    out.push(0); // Async
    i32_(&mut out, 0); // LightEmission
    out.push(0); // IgnoreUserConfig
    out
}

/// Story-location data `SetupDim2TowerGeneration` keeps.
#[derive(Debug, Clone)]
struct PastStory {
    code: String,
    start: (i32, i32, i32),
    did_generate_additional: bool,
}

#[derive(Debug)]
struct Inner {
    allowed: bool,
    pos_enabled: bool,
    base_chunk_x: i32,
    base_chunk_z: i32,
    size: i32,
    deactivate_radius: i32,
    center: (f64, f64),
    states: HashMap<String, TimeSwitchState>,
    /// `dim2ChunksLoaded`.
    dim2_loaded: bool,
    story: Option<PastStory>,
    story_tower_base_y: i32,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            allowed: false,
            pos_enabled: false,
            base_chunk_x: 0,
            base_chunk_z: 0,
            size: 3,
            deactivate_radius: 0,
            center: (0.0, 0.0),
            states: HashMap::new(),
            dim2_loaded: false,
            story: None,
            story_tower_base_y: 0,
        }
    }
}

impl Inner {
    /// `SetupCenterPos`.
    fn setup_center_pos(&mut self) {
        self.center = (
            f64::from(self.base_chunk_x * 32 + 16),
            f64::from(self.base_chunk_z * 32 + 16),
        );
        self.deactivate_radius = (self.size - 1) * 32 + 1;
        self.pos_enabled = true;
    }

    /// `SetPos(BlockPos)`: C# integer division truncates toward zero.
    fn set_pos(&mut self, x: i32, z: i32) {
        self.base_chunk_x = x / 32;
        self.base_chunk_z = z / 32;
        self.setup_center_pos();
    }

    /// `WithinRange`: horizontal distance to the centre below `radius`.
    fn within_range(&self, x: f64, z: f64, radius: i32) -> bool {
        let dx = x - self.center.0;
        let dz = z - self.center.1;
        (dx * dx + dz * dz).sqrt() < f64::from(radius)
    }

    fn state_mut(&mut self, uid: &str) -> &mut TimeSwitchState {
        self.states
            .entry(uid.to_string())
            .or_insert_with(|| TimeSwitchState::new(uid))
    }

    /// Columns `ForceSendChunkColumns` sends: `base - size ..= base + size`.
    fn send_columns(&self) -> Vec<(i32, i32)> {
        let mut columns = Vec::new();
        for x in self.base_chunk_x - self.size..=self.base_chunk_x + self.size {
            for z in self.base_chunk_z - self.size..=self.base_chunk_z + self.size {
                columns.push((x, z));
            }
        }
        columns
    }
}

/// Server-side `Timeswitch` mod system.
#[derive(Debug, Default)]
pub struct Timeswitch {
    inner: Mutex<Inner>,
    generating: AtomicBool,
}

/// Outcome of `ActivateTimeswitchInternal`.
enum Activation {
    Done,
    Failed(&'static str),
    Silent,
}

impl Timeswitch {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("timeswitch lock")
    }

    /// True once `allowTimeswitch` and a position are set.
    pub fn is_active(&self) -> bool {
        let inner = self.lock();
        inner.allowed && inner.pos_enabled
    }

    /// `StartServerSide` + `OnSaveGameLoaded` + the worldgen
    /// `GenDevastationLayer.InitWorldGen` call that places the past at the
    /// devastation area.
    pub async fn init(&self, state: &Arc<ServerState>) {
        let allowed = world_config_bool(state, "loreContent", true)
            || world_config_bool(state, "allowTimeswitch", false);
        {
            let mut inner = self.lock();
            inner.allowed = allowed;
        }
        if !allowed {
            return;
        }
        let official = state.world.official();
        if let Some(data) = official
            .as_ref()
            .and_then(|official| official.mod_data("timeswitchPos"))
        {
            let positions = crate::official::decode_int_array(&data);
            if positions.len() >= 3 {
                let mut inner = self.lock();
                inner.base_chunk_x = positions[0];
                inner.base_chunk_z = positions[1];
                inner.size = positions[2];
                inner.setup_center_pos();
            }
        }
        let mut radius = 0;
        let mut story = official.as_ref().and_then(|official| {
            official
                .story_locations()
                .into_iter()
                .find(|location| location.code == "devastationarea")
                .map(|location| {
                    radius = location.generation_radius.unwrap_or(0);
                    (
                        location.center,
                        PastStory {
                            code: location.code,
                            start: (location.location.0, location.location.1, location.location.2),
                            did_generate_additional: location.did_generate_additional,
                        },
                    )
                })
        });
        if story.is_none() {
            if let Some(handle) = state.chunks.worldgen_handle() {
                story = handle
                    .story_locations()
                    .await
                    .into_iter()
                    .find(|location| location.code == "devastationarea")
                    .map(|location| {
                        radius = location.generation_radius.unwrap_or(0);
                        (
                            location.center,
                            PastStory {
                                code: location.code,
                                start: location.start,
                                did_generate_additional: false,
                            },
                        )
                    });
            }
        }
        // `GenDevastationLayer.initWorldGen`: `DevaLocationPresent/Past`.
        state
            .world
            .set_deva_location(story.as_ref().map(|(center, _)| (*center, radius)));
        // `ModSystemDevastationEffects.StartServerSide` only hooks in with
        // `loreContent`.
        state
            .world
            .set_devastation_effects(world_config_bool(state, "loreContent", true));
        let mut inner = self.lock();
        if let Some((center, mut past)) = story {
            inner.set_pos(center.0, center.2);
            inner.story_tower_base_y = center.1 + 10;
            // A past already present in the save counts as generated even
            // when an older save did not record `DidGenerateAdditional`.
            let key = (inner.base_chunk_x, ALT_WORLD * DIMENSION_CHUNKS, inner.base_chunk_z);
            if official.as_ref().is_some_and(|official| official.has_chunk(key)) {
                past.did_generate_additional = true;
            }
            inner.dim2_loaded = past.did_generate_additional;
            inner.story = Some(past);
        } else if inner.pos_enabled {
            let key = (inner.base_chunk_x, ALT_WORLD * DIMENSION_CHUNKS, inner.base_chunk_z);
            inner.dim2_loaded = official.as_ref().is_some_and(|official| official.has_chunk(key));
        }
        if inner.pos_enabled {
            info!(
                "timeswitch past at chunk {},{} (size {})",
                inner.base_chunk_x, inner.base_chunk_z, inner.size
            );
        }
    }

    /// `OnGameGettingSaved`: the `timeswitchPos` savegame moddata.
    pub fn save_bytes(&self) -> Option<Vec<u8>> {
        let inner = self.lock();
        if !inner.allowed {
            return None;
        }
        Some(crate::dimensions::encode_int_array(&[
            inner.base_chunk_x,
            inner.base_chunk_z,
            inner.size,
        ]))
    }

    /// Whether the save should record `DidGenerateAdditional` for the
    /// devastation area.
    pub fn did_generate_additional(&self) -> bool {
        self.lock()
            .story
            .as_ref()
            .is_some_and(|story| story.did_generate_additional)
    }

    /// `OnPlayerJoin`.
    pub async fn on_player_join(&self, state: &Arc<ServerState>, player: &Arc<PlayerHandle>) {
        let in_past = {
            let mut inner = self.lock();
            if !inner.allowed {
                return;
            }
            inner.state_mut(&player.uid);
            player.dimension() == ALT_WORLD
        };
        if in_past {
            self.on_start_command(state, Some(player)).await;
        }
    }

    /// `OnStartCommand`: load (generate) the past and send it to the player.
    pub async fn on_start_command(&self, state: &Arc<ServerState>, player: Option<&Arc<PlayerHandle>>) {
        if !self.is_active() {
            return;
        }
        self.load_chunk_columns(state).await;
        if let Some(player) = player {
            self.force_send_chunk_columns(state, player, false).await;
        }
    }

    /// `LoadChunkColumns` plus the worldgen `AttemptGeneration` hook: the
    /// past is generated once the devastation area has been worldgenned.
    async fn load_chunk_columns(&self, state: &Arc<ServerState>) {
        let job = {
            let inner = self.lock();
            if inner.dim2_loaded {
                return;
            }
            inner.story.as_ref().map(|story| {
                (
                    (inner.base_chunk_x, inner.base_chunk_z),
                    inner.size,
                    story.code.clone(),
                    story.start,
                )
            })
        };
        let Some((base, size, code, start)) = job else {
            // No story structure: an admin-set position whose past is built
            // with `/timeswitch copy`.
            self.lock().dim2_loaded = true;
            return;
        };
        self.attempt_generation(state, base, size, code, start).await;
    }

    /// `AttemptGeneration`: terrain, the `-past` schematic, light, the land
    /// claim and a resend to nearby players.
    async fn attempt_generation(
        &self,
        state: &Arc<ServerState>,
        base: (i32, i32),
        size: i32,
        code: String,
        start: (i32, i32, i32),
    ) {
        let Some(handle) = state.chunks.worldgen_handle() else {
            return;
        };
        if self.generating.swap(true, Ordering::AcqRel) {
            return;
        }
        let keys = handle
            .generate_alt_dimension(base, size, code, start, AltDimensionMode::Generate)
            .await;
        if keys.is_empty() {
            warn!("timeswitch past generation produced no chunks");
            self.generating.store(false, Ordering::Release);
            return;
        }
        if let Some(official) = state.world.official() {
            official.register_chunk_keys(keys.iter().copied());
        }
        {
            let mut inner = self.lock();
            inner.dim2_loaded = true;
            if let Some(story) = inner.story.as_mut() {
                story.did_generate_additional = true;
            }
        }
        self.add_claim_for_dim(state, ALT_WORLD);
        self.generating.store(false, Ordering::Release);
        let (radius, columns) = {
            let inner = self.lock();
            (inner.deactivate_radius + 2, inner.send_columns())
        };
        for player in state.world.players() {
            if !player.is_ready() {
                continue;
            }
            let pos = player.position();
            if self.lock().within_range(pos.x, pos.z, radius) {
                if let Err(err) = crate::session::force_send_dimension_columns(
                    state, &player, &columns, ALT_WORLD, true,
                )
                .await
                {
                    warn!("timeswitch: could not send the past: {err}");
                }
            }
        }
    }

    /// `AddClaimForDim`: protect the past from building.
    fn add_claim_for_dim(&self, state: &ServerState, dim: i32) {
        let (cx, cz, r) = {
            let inner = self.lock();
            (
                inner.base_chunk_x * 32 + 16,
                inner.base_chunk_z * 32 + 16,
                inner.size * 32 + 16,
            )
        };
        let map_size_y = state
            .world
            .official()
            .map(|official| official.chunk_y_count() * 32)
            .unwrap_or(state.config.map_size_y);
        let y1 = dim * DIMENSION_BLOCKS;
        let y2 = y1 + map_size_y;
        let center = (cx, (y1 + y2) / 2, cz);
        if !state.world.claims_at(center).is_empty() {
            return;
        }
        let claim = crate::claims::Claim {
            description: "Past Dimension".to_string(),
            owner_name: "custommessage-thepast".to_string(),
            protection_level: 10,
            allow_use_everyone: true,
            allow_traverse_everyone: true,
            areas: vec![crate::claims::Cuboid {
                x1: cx - r,
                y1,
                z1: cz - r,
                x2: cx + r,
                y2,
                z2: cz + r,
            }],
            ..Default::default()
        };
        state.world.add_claim(claim);
        crate::claims::broadcast_packet(state);
    }

    /// `ForceSendChunkColumns`.
    async fn force_send_chunk_columns(
        &self,
        state: &Arc<ServerState>,
        player: &Arc<PlayerHandle>,
        resend: bool,
    ) {
        let columns = {
            let inner = self.lock();
            if !inner.allowed || !inner.pos_enabled {
                return;
            }
            inner.send_columns()
        };
        if let Err(err) =
            crate::session::force_send_dimension_columns(state, player, &columns, ALT_WORLD, resend)
                .await
        {
            warn!("timeswitch: could not send the past: {err}");
        }
    }

    /// `PlayerEntryCheck`, every 500 ms.
    pub async fn tick(&self, state: &Arc<ServerState>) {
        if !self.is_active() {
            return;
        }
        let skill = crate::session::item_stack_by_code(state, "timeswitch", 1);
        for player in state.world.players() {
            if !player.is_ready() {
                continue;
            }
            let pos = player.position();
            let (inside, outside) = {
                let inner = self.lock();
                (
                    inner.within_range(pos.x, pos.z, inner.deactivate_radius - 1),
                    !inner.within_range(pos.x, pos.z, inner.deactivate_radius),
                )
            };
            if inside {
                self.lock().state_mut(&player.uid);
                let slot_empty = player.with_inventory(|inv| {
                    inv.hotbar.get(SKILL_SLOT).is_none_or(|slot| slot.is_none())
                });
                if slot_empty && player.alive.load(Ordering::Relaxed) {
                    if let Some(stack) = skill.clone() {
                        player.with_inventory(|inv| inv.set_hotbar(SKILL_SLOT as i32, Some(stack)));
                        crate::session::push_inventory_update(&player, state, "hotbar");
                        crate::session::persist_inventory(state, &player);
                    }
                }
                let newly_enabled = {
                    let mut inner = self.lock();
                    let entry = inner.state_mut(&player.uid);
                    let was = entry.enabled;
                    entry.enabled = true;
                    !was
                };
                if newly_enabled {
                    self.on_start_command(state, Some(&player)).await;
                    send(state, &player, &packets::chat_line(
                        "Active temporal interference in this area.",
                        0,
                        CHAT_NOTIFICATION,
                    ));
                    send(state, &player, &packets::chat_line(
                        "You can now use the Timeswitch skill in your hotbar by selecting it and right clicking to activate it, or press <hk>timeswitch</hk>.",
                        0,
                        CHAT_NOTIFICATION,
                    ));
                }
            } else if outside {
                let had_skill = player.with_inventory(|inv| {
                    inv.hotbar.get(SKILL_SLOT).is_some_and(|slot| slot.is_some())
                });
                if had_skill {
                    player.with_inventory(|inv| inv.set_hotbar(SKILL_SLOT as i32, None));
                    crate::session::push_inventory_update(&player, state, "hotbar");
                    crate::session::persist_inventory(state, &player);
                }
                if player.dimension() == ALT_WORLD {
                    self.activate_server(state, &player, true);
                }
                self.lock().state_mut(&player.uid).enabled = false;
            }
        }
    }

    /// `ActivateTimeswitchServer`: toggle, sending the failure reason to the
    /// player when it fails.
    pub fn activate_server(&self, state: &ServerState, player: &Arc<PlayerHandle>, raise: bool) -> bool {
        match self.activate_internal(state, player, raise) {
            Activation::Done => true,
            Activation::Failed(reason) => {
                let packet = packets::custom_packet(
                    CHANNEL_ID,
                    MSG_STATE,
                    TimeSwitchState::failure(reason).encode(),
                );
                send(state, player, &packet);
                false
            }
            Activation::Silent => false,
        }
    }

    /// `ActivateTimeswitchInternal`.
    fn activate_internal(&self, state: &ServerState, player: &Arc<PlayerHandle>, forced: bool) -> Activation {
        let mut inner = self.lock();
        if !inner.allowed || !inner.pos_enabled {
            return Activation::Silent;
        }
        if is_mounted(state, player) {
            return Activation::Failed("mounted");
        }
        let pos = player.position();
        let dimension = player.dimension();
        if dimension == 0 {
            let enabled = inner.states.get(&player.uid).is_some_and(|s| s.enabled);
            if !enabled {
                return Activation::Silent;
            }
            if !inner.within_range(pos.x, pos.z, inner.deactivate_radius) {
                return Activation::Failed("outofrange");
            }
            if !inner.dim2_loaded {
                return Activation::Failed("wait");
            }
            if inner
                .story
                .as_ref()
                .is_some_and(|story| !story.did_generate_additional)
            {
                return Activation::Failed("wait");
            }
        }
        // Vanilla also widens `forced` for players inside the tower cone, but
        // only after copying it into `forceYToWorldSurface`, so it has no
        // effect.
        let force_y_to_world_surface = forced;
        let far = !inner.within_range(pos.x, pos.z, inner.deactivate_radius + 64);
        let target = if dimension == 0 { ALT_WORLD } else { 0 };
        let (base_x, base_z, size, tower_base_y) = (
            inner.base_chunk_x,
            inner.base_chunk_z,
            inner.size,
            inner.story_tower_base_y,
        );
        let Some(ts) = inner.states.get_mut(&player.uid) else {
            return Activation::Silent;
        };
        ts.forced_y = 0;
        if player.game_mode() == GAME_MODE_SURVIVAL && !far {
            let on_ground = player_on_ground(state, player);
            if force_y_to_world_surface
                && (on_ground || other_dimension_collides(state, player, target, false))
            {
                ts.forced_y = raise_to_terrain_surface(state, &pos, target, tower_base_y);
            } else if other_dimension_collides(state, player, target, true) {
                return Activation::Failed("blocked");
            }
        }
        ts.activated = target == ALT_WORLD;
        ts.base_chunk_x = base_x;
        ts.base_chunk_z = base_z;
        ts.size = size;
        let packet_state = ts.clone();
        drop(inner);
        player.change_dimension(target);
        let packet = packets::custom_packet(CHANNEL_ID, MSG_STATE, packet_state.encode());
        state.world.broadcast(&packet, None);
        spawn_teleport_particles(state, &pos, target);
        Activation::Done
    }

    /// `ChangeEntityDimensionOnClient`.
    pub fn change_entity_dimension_on_client(&self, state: &ServerState, entity_id: i64, dimension: i32) {
        let packet = packets::custom_packet(
            CHANNEL_ID,
            MSG_DIMENSION_SWITCH,
            encode_dimension_switch(entity_id, dimension),
        );
        state.world.broadcast(&packet, None);
    }

    /// `/timeswitch setpos`.
    pub fn set_pos(&self, x: i32, z: i32) {
        self.lock().set_pos(x, z);
    }

    /// `CopyBlocksToAltDimension` / `RelightAltDimension` on the worker,
    /// followed by `ForceSendChunkColumns` for the caller.
    pub async fn rebuild(
        &self,
        state: &Arc<ServerState>,
        player: Option<&Arc<PlayerHandle>>,
        mode: AltDimensionMode,
    ) -> bool {
        let (base, size) = {
            let inner = self.lock();
            if !inner.allowed || !inner.pos_enabled {
                return false;
            }
            ((inner.base_chunk_x, inner.base_chunk_z), inner.size)
        };
        let Some(handle) = state.chunks.worldgen_handle() else {
            return false;
        };
        let keys = handle
            .generate_alt_dimension(base, size, String::new(), (0, 0, 0), mode)
            .await;
        if let Some(official) = state.world.official() {
            official.register_chunk_keys(keys.iter().copied());
        }
        if !keys.is_empty() {
            self.lock().dim2_loaded = true;
        }
        if let Some(player) = player {
            self.force_send_chunk_columns(state, player, true).await;
        }
        !keys.is_empty()
    }
}

fn send(state: &ServerState, player: &PlayerHandle, packet: &vs_proto::Server) {
    let frame: Arc<[u8]> = packets::frame(packet, state.config.compress_packets()).into();
    player.outbound.push(crate::outbound::Outbound::Frame(frame));
}

/// `entity.MountedOn != null`: boats, elevators, rideable creatures, beds.
fn is_mounted(state: &ServerState, player: &PlayerHandle) -> bool {
    state.generic.mounted_boat(player.client_id).is_some()
        || state.generic.mounted_elevator(player.client_id).is_some()
        || state.mobs.mounted_by_client(player.client_id).is_some()
        || player.is_sleeping()
}

fn collision(state: &ServerState) -> crate::collision::Collision<'_> {
    crate::collision::Collision::new(
        &state.world,
        state.assets.as_deref(),
        &state.config,
        crate::collision::surface_block(state.assets.as_deref()),
    )
}

/// `Entity.OnGround`: the server has no physics for players, so test for
/// support directly under the collision box.
fn player_on_ground(state: &ServerState, player: &PlayerHandle) -> bool {
    let pos = player.position();
    let (_, _, _, _, _, motion) = player.rotation_and_motion();
    if motion.1 > 0.0 || player.free_move() || player.controls() & CONTROL_GLIDING != 0 {
        return false;
    }
    collision(state).collides_box(pos.x, pos.y - 0.05, pos.z, PLAYER_HALF_WIDTH, 0.0, 0.05)
}

/// `OtherDimensionPositionWouldCollide`: the collision box at the same
/// X/Y/Z in `dimension`, optionally shrunk by 1/16 on every side but the
/// bottom (`OmniNotDownGrowBy(-0.0625)`).
fn other_dimension_collides(
    state: &ServerState,
    player: &PlayerHandle,
    dimension: i32,
    tolerance: bool,
) -> bool {
    let pos = player.position();
    let y = crate::dimensions::local_y(pos.y) + dimension as f64 * DIMENSION_HEIGHT;
    let shrink = if tolerance { 0.0625 } else { 0.0 };
    collision(state).collides_box(
        pos.x,
        y,
        pos.z,
        PLAYER_HALF_WIDTH - shrink,
        0.0,
        PLAYER_HEIGHT - shrink,
    )
}

/// `RaisePlayerToTerrainSurface`: the `forcedY` the client moves to.
fn raise_to_terrain_surface(
    state: &ServerState,
    pos: &Position,
    target: i32,
    tower_base_y: i32,
) -> i32 {
    let collision = collision(state);
    let x1 = (pos.x - PLAYER_HALF_WIDTH).floor() as i32;
    let x2 = (pos.x + PLAYER_HALF_WIDTH).floor() as i32;
    let z1 = (pos.z - PLAYER_HALF_WIDTH).floor() as i32;
    let z2 = (pos.z + PLAYER_HALF_WIDTH).floor() as i32;
    let mut max = 0;
    for x in x1..=x2 {
        for z in z1..=z2 {
            let height = if target == 0 {
                let rain = collision.rain_height(x, z);
                if rain > tower_base_y {
                    world_surface_height(state, &collision, x, z, 0)
                } else {
                    rain
                }
            } else {
                world_surface_height(state, &collision, x, z, target)
            };
            max = max.max(height);
        }
    }
    if max > 0 { max + 1 } else { 0 }
}

/// `getWorldSurfaceHeight`: scanning up from the bottom of `dimension`, the
/// block below the first one whose top is not solid.
fn world_surface_height(
    state: &ServerState,
    collision: &crate::collision::Collision<'_>,
    x: i32,
    z: i32,
    dimension: i32,
) -> i32 {
    let Some(assets) = state.assets.as_deref() else {
        return 0;
    };
    let map_size_y = state
        .world
        .official()
        .map(|official| official.chunk_y_count() * 32)
        .unwrap_or(state.config.map_size_y);
    let offset = dimension * DIMENSION_BLOCKS;
    for y in 0..map_size_y {
        let id = collision.solid_layer(x, y + offset, z);
        // `BlockFacing.UP.Index` is 4.
        if !crate::worldsim::side_solid(assets, id, 4) {
            return y - 1;
        }
    }
    0
}

/// `spawnTeleportParticles` at the switched position: once at the
/// dimension-less Y and once in the new dimension.
fn spawn_teleport_particles(state: &ServerState, pos: &Position, dimension: i32) {
    let local = crate::dimensions::local_y(pos.y);
    for y in [local, local + dimension as f64 * DIMENSION_HEIGHT] {
        let particles = packets::spawn_particles("simple", teleport_particle_data(pos.x, y, pos.z));
        let frame: Arc<[u8]> = packets::frame(&particles, state.config.compress_packets()).into();
        let at = Position { x: pos.x, y, z: pos.z, yaw: 0.0, pitch: 0.0 };
        state.world.broadcast_around(at, 32.0, frame, None);
        let sound = packets::sound("sounds/effect/timeswitch", pos.x, y, pos.z, 1.0, 16.0, 1.0, 0);
        let frame: Arc<[u8]> = packets::frame(&sound, state.config.compress_packets()).into();
        state.world.broadcast_around(at, 16.0, frame, None);
    }
}

/// `WorldConfiguration.GetBool(key, default)`.
/// `World.Config.GetAsString(key, default).ToBool(default)`.
pub(crate) fn world_config_bool(state: &ServerState, key: &str, default: bool) -> bool {
    let bytes = state
        .world
        .official()
        .map(|world| world.world_config().to_vec())
        .unwrap_or_else(|| state.fixtures.world_config.clone());
    let Ok((tree, _)) = crate::treeattr::decode(&bytes) else {
        return default;
    };
    match tree.iter().find(|(name, _)| name == key).map(|(_, value)| value) {
        Some(crate::treeattr::Attr::Bool(value)) => *value,
        Some(crate::treeattr::Attr::Str(value)) => match value.to_lowercase().as_str() {
            "true" | "yes" | "1" => true,
            "false" | "no" | "0" => false,
            _ => default,
        },
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_encodes_like_protobuf_net() {
        let mut state = TimeSwitchState::new("ab");
        state.enabled = true;
        state.activated = true;
        state.base_chunk_x = -2;
        state.base_chunk_z = 5;
        state.forced_y = 0;
        let bytes = state.encode();
        let mut expected = vec![0x08, 1, 0x10, 1, 0x1a, 2, b'a', b'b'];
        expected.push(0x20);
        expected.extend_from_slice(&[0xfe, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]);
        expected.extend_from_slice(&[0x28, 5, 0x30, 3, 0x42, 0]);
        assert_eq!(bytes, expected);
    }

    #[test]
    fn failure_state_has_only_the_reason() {
        assert_eq!(
            TimeSwitchState::failure("wait").encode(),
            [0x30, 3, 0x42, 4, b'w', b'a', b'i', b't']
        );
    }

    #[test]
    fn dimension_switch_encodes_entity_and_dimension() {
        assert_eq!(encode_dimension_switch(300, 0), [0x08, 0xac, 0x02]);
        assert_eq!(encode_dimension_switch(7, 2), [0x08, 7, 0x10, 2]);
    }

    #[test]
    fn center_and_radius_follow_set_pos() {
        let mut inner = Inner::default();
        inner.set_pos(-70, 100);
        // C# truncating division: -70 / 32 == -2.
        assert_eq!((inner.base_chunk_x, inner.base_chunk_z), (-2, 3));
        assert_eq!(inner.center, (-48.0, 112.0));
        assert_eq!(inner.deactivate_radius, 65);
        assert!(inner.within_range(-48.0, 112.0 + 63.9, 64));
        assert!(!inner.within_range(-48.0, 112.0 + 65.0, 65));
        assert_eq!(inner.send_columns().len(), 49);
    }

    #[test]
    fn particle_payload_has_the_vanilla_length() {
        // 2 f32, 2 vec3d, 2 vec3f, 4 f32, 3 i32, 2 bool, opacity (1+1+4),
        // 4 absent, SelfPropelled, 4 null, f32, bool, i32, bool.
        let expected = 8 + 48 + 24 + 16 + 12 + 2 + 6 + 4 + 1 + 4 + 4 + 1 + 4 + 1;
        assert_eq!(teleport_particle_data(0.0, 0.0, 0.0).len(), expected);
    }

    #[test]
    fn erel_particles_use_the_larger_box() {
        let data = teleport_particles(10.0, 70.0, -4.0, EREL_TELEPORT_PARTICLES);
        assert_eq!(data.len(), teleport_particle_data(0.0, 0.0, 0.0).len());
        let f32_at = |at: usize| f32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        let f64_at = |at: usize| f64::from_le_bytes(data[at..at + 8].try_into().unwrap());
        assert_eq!((f32_at(0), f32_at(4)), (300.0, 100.0));
        assert_eq!((f64_at(8), f64_at(16), f64_at(24)), (7.5, 70.0, -6.5));
        assert_eq!((f64_at(32), f64_at(40), f64_at(48)), (5.0, 5.8, 5.0));
        // MinSize/MaxSize follow LifeLength and GravityEffect.
        assert_eq!((f32_at(88), f32_at(92)), (0.15, 0.3));
    }

    #[test]
    fn projection_keeps_the_local_height() {
        let past = crate::ai::task::project_to_dimension(
            crate::ai::geom::Vec3d::new(1.0, 120.5, 2.0),
            ALT_WORLD,
        );
        assert_eq!(past.y, 65_536.0 + 120.5);
        let back = crate::ai::task::project_to_dimension(past, 0);
        assert_eq!(back.y, 120.5);
    }
}
