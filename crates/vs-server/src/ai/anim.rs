//! Server-side `AnimationManager`: the set of active animations sent to
//! clients in `AnimationPacket`.

/// `AnimationMetaData` fields the server needs.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimMeta {
    pub code: String,
    pub animation: String,
    pub animation_speed: f32,
    pub ease_in_speed: f32,
    pub ease_out_speed: f32,
    /// `TriggeredBy.DefaultAnim`: never sent in the packet.
    pub default_anim: bool,
}

impl AnimMeta {
    pub fn new(code: &str, speed: f32) -> Self {
        let code = code.to_ascii_lowercase();
        Self {
            animation: code.clone(),
            code,
            animation_speed: speed,
            ease_in_speed: 10.0,
            ease_out_speed: 10.0,
            default_anim: false,
        }
    }
}

/// `Animation.OnAnimationEnd` of the shape animation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimEnd {
    Repeat,
    Hold,
    Stop,
    EaseOut,
}

/// Shape animation timing used by the server animator.
#[derive(Debug, Clone, Copy)]
pub struct ShapeAnim {
    pub quantity_frames: f32,
    pub on_end: AnimEnd,
}

impl ShapeAnim {
    /// Seconds for one full iteration at `speed` (frames advance at 30/s).
    pub fn seconds(&self, speed: f32) -> f32 {
        if speed <= 0.0 {
            return f32::INFINITY;
        }
        self.quantity_frames / (30.0 * speed)
    }
}

#[derive(Debug, Clone, Default)]
pub struct AnimManager {
    /// `ActiveAnimationsByAnimCode`, kept in insertion order, with the
    /// `World.ElapsedMilliseconds` each animation started at.
    active: Vec<(String, AnimMeta, i64)>,
    pub dirty: bool,
    /// Current `ElapsedMilliseconds`, set at the start of each entity tick.
    pub now_ms: i64,
    /// Codes stopped by the animator this tick (`OnAnimationStopped`).
    pub stopped: Vec<String>,
}

impl AnimManager {
    /// `StartAnimation(AnimationMetaData)`.
    pub fn start(&mut self, meta: &AnimMeta) -> bool {
        if let Some((_, existing, _)) = self.active.iter().find(|(k, _, _)| *k == meta.animation) {
            if existing == meta {
                return false;
            }
        }
        self.dirty = true;
        let now = self.now_ms;
        if let Some(slot) = self.active.iter_mut().find(|(k, _, _)| *k == meta.animation) {
            slot.1 = meta.clone();
            slot.2 = now;
        } else {
            self.active.push((meta.animation.clone(), meta.clone(), now));
        }
        true
    }

    /// `StopAnimation(code)`: removes by animation key, else by meta code.
    pub fn stop(&mut self, code: &str) {
        self.dirty = true;
        if let Some(i) = self.active.iter().position(|(k, _, _)| k == code) {
            self.active.remove(i);
            return;
        }
        if let Some(i) = self.active.iter().position(|(_, m, _)| m.code == code) {
            self.active.remove(i);
        }
    }

    pub fn stop_all(&mut self) {
        if !self.active.is_empty() {
            self.dirty = true;
        }
        self.active.clear();
    }

    /// `IsAnimationActive(params string[] anims)` for one code.
    /// `ActiveAnimationsByAnimCode.ContainsKey(key)`.
    pub fn has_key(&self, key: &str) -> bool {
        self.active.iter().any(|(k, _, _)| k.eq_ignore_ascii_case(key))
    }

    pub fn is_active(&self, code: &str) -> bool {
        self.active.iter().any(|(k, m, _)| k == code || m.code == code)
    }

    /// Seconds since `code` started, if active.
    pub fn running_seconds(&self, code: &str) -> Option<f32> {
        self.active
            .iter()
            .find(|(k, m, _)| k == code || m.code == code)
            .map(|(_, _, t)| (self.now_ms - t) as f32 / 1000.0)
    }

    /// Server animator step: `Stop`/`EaseOut` shape animations end after one
    /// iteration (`ProgressRunningAnimation` then removes them from
    /// `ActiveAnimationsByAnimCode` one tick later).
    pub fn tick(&mut self, shape: &std::collections::HashMap<String, ShapeAnim>, tick_ms: i64) {
        let now = self.now_ms;
        let mut stopped = Vec::new();
        self.active.retain(|(key, meta, started)| {
            let Some(anim) = shape.get(key) else { return true };
            if !matches!(anim.on_end, AnimEnd::Stop | AnimEnd::EaseOut) {
                return true;
            }
            let ms = (anim.seconds(meta.animation_speed) * 1000.0) as i64 + tick_ms;
            if now - started >= ms {
                stopped.push(meta.code.clone());
                false
            } else {
                true
            }
        });
        if !stopped.is_empty() {
            self.dirty = true;
        }
        self.stopped = stopped;
    }

    /// `AnimationPacket` entries: (CodeCrc32, SerializeFloatPrecise(speed)).
    pub fn packet_entries(&self) -> Vec<(u32, i32)> {
        self.active
            .iter()
            .filter(|(_, m, _)| !m.default_anim)
            .map(|(_, m, _)| (anim_crc32(&m.code), (m.animation_speed * 1024.0) as i32))
            .collect()
    }

    pub fn codes(&self) -> impl Iterator<Item = &str> {
        self.active.iter().map(|(_, m, _)| m.code.as_str())
    }
}

/// `AnimationMetaData.GetCrc32` (CRC-32 of the lowercase code, masked to a
/// positive int).
pub fn anim_crc32(code: &str) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in code.to_ascii_lowercase().as_bytes() {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    (!crc) & 0x7fff_ffff
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_animations_end_after_one_iteration_and_repeat_ones_persist() {
        let mut shape = std::collections::HashMap::new();
        shape.insert("hurt".to_string(), ShapeAnim { quantity_frames: 25.0, on_end: AnimEnd::Stop });
        shape.insert("walk".to_string(), ShapeAnim { quantity_frames: 56.0, on_end: AnimEnd::Repeat });
        let mut anims = AnimManager::default();
        anims.start(&AnimMeta::new("hurt", 2.2));
        anims.start(&AnimMeta::new("walk", 1.0));
        // 25 frames at 30 fps x 2.2 = 379 ms, removed one 33 ms tick later.
        anims.now_ms = 400;
        anims.tick(&shape, 33);
        assert!(anims.is_active("hurt"));
        anims.now_ms = 413;
        anims.tick(&shape, 33);
        assert!(!anims.is_active("hurt"));
        assert_eq!(anims.stopped, vec!["hurt".to_string()]);
        anims.now_ms = 60_000;
        anims.tick(&shape, 33);
        assert!(anims.is_active("walk"));
    }
}
