//! Vanilla master-server advertisement (`ServerSystemHeartbeat`, 1.22.7).
//!
//! The JSON bodies and endpoint suffixes mirror `RegisterRequestPacket`,
//! `HeartbeatPacket` and `UnregisterPacket`, so a server configured with
//! `AdvertiseServer: true` behaves like the official dedicated server: one
//! registration, then a heartbeat every 120 seconds, and an unregister on
//! shutdown.

use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::packets;
use crate::session::ServerState;

#[derive(Serialize)]
struct PlaystylePacket<'a> {
    id: &'a str,
    #[serde(rename = "langCode")]
    lang_code: &'a str,
}

#[derive(Serialize)]
struct ModPacket<'a> {
    id: &'a str,
    version: &'a str,
}

#[derive(Serialize)]
struct RegisterRequest<'a> {
    port: u16,
    name: &'a str,
    icon: &'a str,
    playstyle: PlaystylePacket<'a>,
    #[serde(rename = "maxPlayers")]
    max_players: u16,
    #[serde(rename = "gameVersion")]
    game_version: &'a str,
    #[serde(rename = "hasPassword")]
    has_password: bool,
    #[serde(rename = "Mods")]
    mods: Vec<ModPacket<'a>>,
    #[serde(rename = "serverUrl")]
    server_url: &'a str,
    #[serde(rename = "gameDescription")]
    game_description: &'a str,
    whitelisted: bool,
    #[serde(rename = "vhIdentifier")]
    vh_identifier: &'a str,
}

#[derive(Serialize)]
struct HeartbeatRequest<'a> {
    token: &'a str,
    players: i32,
}

#[derive(Serialize)]
struct UnregisterRequest<'a> {
    token: &'a str,
}

#[derive(Debug, Default, Deserialize)]
struct ResponsePacket {
    #[serde(default)]
    status: String,
    #[serde(default)]
    data: String,
}

pub struct MasterServer {
    base_url: String,
    client: reqwest::Client,
    token: Mutex<Option<String>>,
}

impl MasterServer {
    pub fn new(base_url: String) -> Self {
        let mut base_url = base_url.trim().to_string();
        if !base_url.ends_with('/') {
            base_url.push('/');
        }
        Self {
            base_url,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap_or_default(),
            token: Mutex::new(None),
        }
    }

    fn token(&self) -> Option<String> {
        self.token.lock().expect("master token lock").clone()
    }

    fn set_token(&self, token: Option<String>) {
        *self.token.lock().expect("master token lock") = token;
    }

    async fn post<T: Serialize>(&self, path: &str, body: &T) -> Option<ResponsePacket> {
        let url = format!("{}{}", self.base_url, path);
        match self.client.post(&url).json(body).send().await {
            Ok(response) => match response.json::<ResponsePacket>().await {
                Ok(packet) => Some(packet),
                Err(err) => {
                    tracing::warn!("master server returned an unreadable response: {err}");
                    Some(ResponsePacket {
                        status: "timeout".to_string(),
                        data: String::new(),
                    })
                }
            },
            Err(err) => {
                tracing::warn!("master server request to {url} failed: {err}");
                Some(ResponsePacket {
                    status: "timeout".to_string(),
                    data: String::new(),
                })
            }
        }
    }

    async fn register(&self, state: &ServerState) -> bool {
        let playstyle = PlaystylePacket {
            id: "surviveandbuild",
            lang_code: "preset-surviveandbuild",
        };
        let packet = RegisterRequest {
            port: state.config.port,
            name: &state.config.server_name,
            icon: "",
            playstyle,
            max_players: state.config.max_clients.min(u16::MAX as usize) as u16,
            game_version: "1.22.7",
            has_password: state
                .config
                .password
                .as_deref()
                .is_some_and(|password| !password.is_empty()),
            mods: Vec::new(),
            server_url: &state.config.server_url,
            game_description: &state.config.server_description,
            whitelisted: state.config.whitelist,
            vh_identifier: &state.config.vh_identifier,
        };
        let Some(response) = self.post("register", &packet).await else {
            return false;
        };
        tracing::info!("master server response status: {}", response.status);
        match response.status.as_str() {
            "ok" => {
                self.set_token(Some(response.data));
                notify(state, "Successfully registered to master server");
                true
            }
            "blacklisted" => {
                tracing::warn!(
                    "server is blacklisted from the public server list; players can still connect"
                );
                notify(
                    state,
                    "Could not register to master server: server is blacklisted",
                );
                false
            }
            other => {
                tracing::warn!(
                    "could not register to master server, master server says: {} ({other})",
                    response.data
                );
                notify(
                    state,
                    &format!(
                        "Could not register to master server, master server says: {}",
                        response.data
                    ),
                );
                false
            }
        }
    }

    /// One `SendHeartbeat` tick. Returns false when the token was rejected and
    /// the caller should re-register.
    async fn heartbeat(&self, state: &ServerState) -> bool {
        if !state.config.verify_player_auth {
            return true;
        }
        let Some(token) = self.token() else {
            return false;
        };
        let players = state
            .world
            .players()
            .iter()
            .filter(|player| player.is_ready())
            .count() as i32;
        let Some(response) = self
            .post("heartbeat", &HeartbeatRequest {
                token: &token,
                players,
            })
            .await
        else {
            return true;
        };
        if response.status == "invalid" || response.status == "timeout" {
            self.set_token(None);
            tracing::info!(
                "master server sent response {}; will re-register",
                response.status
            );
            false
        } else {
            true
        }
    }

    pub async fn unregister(&self) {
        let Some(token) = self.token() else {
            return;
        };
        self.set_token(None);
        tracing::info!("unregistering from master server");
        let _ = self
            .post("unregister", &UnregisterRequest { token: &token })
            .await;
    }
}

fn notify(state: &ServerState, message: &str) {
    state
        .world
        .broadcast(&packets::chat_line(message, 0, 7), None);
}

/// Start the vanilla registration/heartbeat loop.
pub fn start(state: std::sync::Arc<ServerState>) {
    if !state.config.advertise_server {
        return;
    }
    tokio::spawn(async move {
        if !state.config.verify_player_auth {
            tracing::warn!("VerifyPlayerAuth is off. Will not register to master server");
            return;
        }
        if state.config.upnp {
            // Vanilla waits for `OnUpnpComplete` before registering; a failed
            // mapping means the server is not reachable from the internet.
            for _ in 0..120 {
                if state.upnp.status().contains("active") {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            if !state.upnp.status().contains("active") {
                tracing::error!(
                    "UPnP failed, will not attempt to register to the master server"
                );
                return;
            }
        }
        tracing::info!("server advertising enabled; registering at the master server");
        while !state.master_server.register(&state).await {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        loop {
            tokio::time::sleep(Duration::from_secs(120)).await;
            if !state.master_server.heartbeat(&state).await {
                while !state.master_server.register(&state).await {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_packet_uses_vanilla_json_names() {
        let packet = RegisterRequest {
            port: 42420,
            name: "Test",
            icon: "",
            playstyle: PlaystylePacket {
                id: "surviveandbuild",
                lang_code: "preset-surviveandbuild",
            },
            max_players: 16,
            game_version: "1.22.7",
            has_password: false,
            mods: Vec::new(),
            server_url: "",
            game_description: "Desc",
            whitelisted: false,
            vh_identifier: "abc",
        };
        let value = serde_json::to_value(&packet).expect("json");
        assert_eq!(value["port"], 42420);
        assert_eq!(value["name"], "Test");
        assert_eq!(value["icon"], "");
        assert_eq!(value["playstyle"]["id"], "surviveandbuild");
        assert_eq!(value["playstyle"]["langCode"], "preset-surviveandbuild");
        assert_eq!(value["maxPlayers"], 16);
        assert_eq!(value["gameVersion"], "1.22.7");
        assert_eq!(value["hasPassword"], false);
        assert_eq!(value["Mods"], serde_json::json!([]));
        assert_eq!(value["serverUrl"], "");
        assert_eq!(value["gameDescription"], "Desc");
        assert_eq!(value["whitelisted"], false);
        assert_eq!(value["vhIdentifier"], "abc");
    }

    #[test]
    fn heartbeat_and_unregister_packets_match_vanilla() {
        let heartbeat = serde_json::to_value(HeartbeatRequest {
            token: "t",
            players: 3,
        })
        .expect("json");
        assert_eq!(heartbeat, serde_json::json!({"token": "t", "players": 3}));
        let unregister =
            serde_json::to_value(UnregisterRequest { token: "t" }).expect("json");
        assert_eq!(unregister, serde_json::json!({"token": "t"}));
    }
}
