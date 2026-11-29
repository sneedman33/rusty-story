use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use prost::Message;
use serde_json::Value;
use vs_proto as proto;

/// Development fixtures captured from the official 1.22.7 server.
///
/// Frames are kept as their original wire bytes so the Rust server does not
/// re-encode asset data (the game's int32 encoding differs from prost's
/// sign-extended encoding for negative values). Parsed messages are only used
/// for values the Rust server constructs itself.
#[derive(Default)]
pub struct Fixtures {
    pub world_config: Vec<u8>,
    /// Dispatch id -> complete wire frames (4-byte header + payload).
    pub frames: HashMap<i32, Vec<Arc<[u8]>>>,
    /// Captured MapRegion (42) and Chunks (10) frames in capture order.
    pub world_replay: Vec<Arc<[u8]>>,
    /// Captured MapRegion (42) frames, valid official map metadata.
    pub map_region_frames: Vec<Arc<[u8]>>,
    /// Captured network-channel (55) and ambient (65) frames sent between
    /// ServerAssets and PlayerData. The weather system needs channel 5's
    /// `WeatherPatternAssetsPacket`; without it `LevelFinalizeInit` throws and
    /// the client later crashes in `WeatherSystemClient.BlendedWeatherData`.
    pub startup_frames: Vec<Arc<[u8]>>,
    /// Parsed captured player entity from frame 40.
    pub player_entity: Option<proto::Entity>,
    /// Parsed captured PlayerData from frame 41.
    pub player_data: Option<proto::PlayerData>,
    /// Raw captured PlayerData payload from frame 41.
    pub player_data_raw: Option<Vec<u8>>,
    /// Parsed captured calendar from frame 13.
    pub calendar: Option<proto::ServerCalendar>,
}

impl Fixtures {
    pub fn load(dir: Option<&Path>) -> Result<Self> {
        let Some(dir) = dir else {
            return Ok(Self::default());
        };
        if !dir.is_dir() {
            anyhow::bail!("fixture directory does not exist: {}", dir.display());
        }

        let mut fixtures = Self::default();
        fixtures.world_config = fs::read(dir.join("worldconfig.bin")).unwrap_or_default();

        let manifest_path = dir.join("manifest.json");
        let frames_path = dir.join("frames.bin");
        if !manifest_path.is_file() || !frames_path.is_file() {
            return Ok(fixtures);
        }

        let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path)?)
            .with_context(|| format!("parse {}", manifest_path.display()))?;
        let blob = fs::read(&frames_path)?;
        let Some(frames) = manifest.get("frames").and_then(Value::as_array) else {
            return Ok(fixtures);
        };

        // Only these server frames are used by the Phase 1 world-load flow.
        const REPLAY_IDS: [i32; 12] = [2, 8, 13, 19, 21, 40, 41, 49, 56, 75, 76, 83];

        // Startup channel traffic (network channels and ambient state) must be
        // replayed before PlayerData, exactly as the official server sent it.
        // Channel 5 carries the weather pattern assets.
        let mut seen_player_data = false;

        for frame in frames {
            let direction = frame
                .get("direction")
                .and_then(Value::as_str)
                .unwrap_or("server");
            if direction != "server" {
                continue;
            }
            let Some(dispatch_id) = frame
                .get("dispatch_id")
                .and_then(Value::as_i64)
                .map(|v| v as i32)
            else {
                continue;
            };
            let replay_world = dispatch_id == 42 || dispatch_id == 10;
            let startup_frame = (dispatch_id == 55 || dispatch_id == 65) && !seen_player_data;
            if dispatch_id == 41 {
                seen_player_data = true;
            }
            if !REPLAY_IDS.contains(&dispatch_id) && !replay_world && !startup_frame {
                continue;
            }

            let offset = frame
                .get("offset")
                .and_then(Value::as_u64)
                .context("frame offset")? as usize;
            let length = frame
                .get("length")
                .and_then(Value::as_u64)
                .context("frame length")? as usize;
            let compressed = frame
                .get("compressed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let end = offset.checked_add(length).context("frame overflow")?;
            let payload = blob.get(offset..end).context("frame out of range")?;

            let signed = if compressed {
                (length as i32) | i32::MIN
            } else {
                length as i32
            };
            let mut wire = Vec::with_capacity(4 + payload.len());
            wire.extend_from_slice(&signed.to_be_bytes());
            wire.extend_from_slice(payload);
            if startup_frame {
                fixtures.startup_frames.push(wire.into());
                continue;
            }
            if (dispatch_id == 40 || dispatch_id == 41)
                && (fixtures.player_entity.is_none() || fixtures.player_data.is_none())
            {
                let raw = if compressed {
                    zstd::stream::decode_all(payload)?
                } else {
                    payload.to_vec()
                };
                if let Ok(server) = proto::Server::decode(raw.as_slice()) {
                    if dispatch_id == 40 {
                        fixtures.player_entity = server
                            .entities
                            .and_then(|entities| entities.entities.into_iter().next());
                    } else {
                        fixtures.player_data = server.player_data;
                        fixtures.player_data_raw = crate::wireedit::extract_bytes_field(&raw, 41);
                    }
                }
            }

            if dispatch_id == 13 && fixtures.calendar.is_none() {
                let raw = if compressed {
                    zstd::stream::decode_all(payload)?
                } else {
                    payload.to_vec()
                };
                if let Ok(server) = proto::Server::decode(raw.as_slice()) {
                    fixtures.calendar = server.calendar;
                }
            }

            if dispatch_id == 42 {
                fixtures.map_region_frames.push(wire.clone().into());
            }
            if replay_world {
                fixtures.world_replay.push(wire.into());
            } else {
                fixtures
                    .frames
                    .entry(dispatch_id)
                    .or_default()
                    .push(wire.into());
            }
        }

        Ok(fixtures)
    }

    pub fn has_frame(&self, dispatch_id: i32) -> bool {
        self.frames.contains_key(&dispatch_id)
    }

    pub fn frame(&self, dispatch_id: i32) -> Option<&Arc<[u8]>> {
        self.frames
            .get(&dispatch_id)
            .and_then(|frames| frames.first())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_weather_startup_frames_before_player_data() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/1.22.7-playing");
        if !dir.join("manifest.json").is_file() {
            return;
        }
        let fixtures = Fixtures::load(Some(&dir)).unwrap();
        assert!(
            !fixtures.startup_frames.is_empty(),
            "expected captured channel/ambient frames"
        );

        let weather = fixtures
            .startup_frames
            .iter()
            .find_map(|frame| {
                let signed = i32::from_be_bytes(frame[..4].try_into().ok()?);
                let payload = &frame[4..];
                let raw = if signed < 0 {
                    zstd::stream::decode_all(payload).ok()?
                } else {
                    payload.to_vec()
                };
                let server = proto::Server::decode(raw.as_slice()).ok()?;
                let custom = server.custom_packet?;
                (custom.channel_id == Some(5) && custom.message_id == Some(2)).then_some(custom)
            })
            .expect("expected the weather pattern assets packet");
        assert!(
            weather.data.as_ref().is_some_and(|data| !data.is_empty()),
            "weather pattern assets must not be empty"
        );
    }
}
