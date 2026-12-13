//! Server chat and console commands.
//!
//! The command surface intentionally mirrors the vanilla server where the Rust
//! implementation has the underlying system (players, inventory, world time,
//! blocks, roles, bans, whitelist). Commands for systems that do not exist yet
//! (land claims, mob AI, mod database, macros) are still registered so
//! `/help` is complete, and return a clear explanation instead of an unknown
//! command.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use vs_proto as proto;

use crate::outbound::Outbound;
use crate::packets;
use crate::session::{
    self, add_to_inventory, apply_player_damage, find_block_id, find_item_id, max_stack_size,
    queue_own_player_data, sync_inventory_kinds, teleport_player,
};
use crate::world::{BanEntry, PlayerHandle, Position};

const ALL_PRIVILEGES: &[&str] = &[
    "chat",
    "move",
    "build",
    "useblock",
    "attackplayers",
    "attackcreatures",
    "give",
    "gamemode",
    "tp",
    "kick",
    "ban",
    "whitelist",
    "readlists",
    "announce",
    "controlserver",
    "controlplayergroups",
    "manageplayergroups",
    "manageotherplayergroups",
    "grantrevoke",
    "kill",
    "heal",
    "mute",
    "debug",
    "time",
    "weather",
    "worldedit",
    "inventory",
    "claimland",
];

pub fn privileges_for_role(role: &str) -> Vec<String> {
    if !role.eq_ignore_ascii_case("admin") {
        if let Some(privileges) = crate::roles::privileges(role) {
            return privileges;
        }
    }
    let mut privileges: Vec<String> = match role {
        "admin" => ALL_PRIVILEGES
            .iter()
            .map(|value| value.to_string())
            .collect(),
        "moderator" => [
            "chat",
            "move",
            "build",
            "useblock",
            "attackplayers",
            "attackcreatures",
            "kick",
            "ban",
            "whitelist",
            "readlists",
            "announce",
            "mute",
            "claimland",
            "controlplayergroups",
            "manageplayergroups",
            "manageotherplayergroups",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        "creative" => [
            "chat",
            "move",
            "build",
            "useblock",
            "attackplayers",
            "attackcreatures",
            "give",
            "gamemode",
            "claimland",
            "controlplayergroups",
            "manageplayergroups",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        "spectator" | "guest" => ["chat", "move"].into_iter().map(str::to_string).collect(),
        _ => [
            "chat",
            "move",
            "build",
            "useblock",
            "attackplayers",
            "attackcreatures",
            "claimland",
            "controlplayergroups",
            "manageplayergroups",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
    };
    privileges.sort();
    privileges.dedup();
    privileges
}

pub fn role_has_privilege(role: &str, privilege: &str) -> bool {
    role == "admin"
        || privileges_for_role(role)
            .iter()
            .any(|value| value == privilege)
}

pub fn player_has_privilege(player: &PlayerHandle, privilege: &str) -> bool {
    if player
        .denied_privileges()
        .iter()
        .any(|value| value == privilege)
    {
        return false;
    }
    if player.role() == "admin" {
        return true;
    }
    role_has_privilege(&player.role(), privilege)
        || player
            .extra_privileges()
            .iter()
            .any(|value| value == privilege)
}

pub fn player_privileges(player: &PlayerHandle) -> Vec<String> {
    let denied = player.denied_privileges();
    let mut privileges = privileges_for_role(&player.role());
    privileges.extend(player.extra_privileges());
    privileges.retain(|value| !denied.iter().any(|denied| denied == value));
    privileges.sort();
    privileges.dedup();
    privileges
}

pub fn privileges_for_player(state: &session::ServerState, uid: &str, role: &str) -> Vec<String> {
    let denied = state.world.denied_privileges(uid);
    let mut privileges = privileges_for_role(role);
    privileges.extend(state.world.player_privileges(uid));
    privileges.retain(|value| !denied.iter().any(|denied| denied == value));
    privileges.sort();
    privileges.dedup();
    privileges
}

pub const ROLES: &[&str] = &[
    "admin",
    "moderator",
    "creative",
    "survival",
    "spectator",
    "guest",
];

/// Built-in plus `serverconfig.json`-imported role codes.
pub fn role_codes() -> Vec<String> {
    let mut codes: Vec<String> = ROLES.iter().map(|code| (*code).to_string()).collect();
    codes.extend(crate::roles::extra_codes());
    codes.sort();
    codes.dedup();
    codes
}

pub fn is_known_role(role: &str) -> bool {
    role_codes()
        .iter()
        .any(|known| known.eq_ignore_ascii_case(role))
}

pub struct CommandSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub usage: &'static str,
    pub description: &'static str,
    pub privilege: Option<&'static str>,
}

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "help",
        aliases: &["commands"],
        usage: "/help [command]",
        description: "List commands or show one command",
        privilege: None,
    },
    CommandSpec {
        name: "info",
        aliases: &[],
        usage: "/info [ident|seed|mapsize]",
        description: "Server and world information",
        privilege: None,
    },
    CommandSpec {
        name: "stats",
        aliases: &[],
        usage: "/stats [compact]",
        description: "Server and world statistics",
        privilege: None,
    },
    CommandSpec {
        name: "mystats",
        aliases: &[],
        usage: "/mystats",
        description: "Your player statistics",
        privilege: Some("chat"),
    },
    CommandSpec {
        name: "self",
        aliases: &[],
        usage: "/self stats|privileges|role|gamemode|position",
        description: "Information about your player",
        privilege: Some("chat"),
    },
    CommandSpec {
        name: "list",
        aliases: &["players", "who"],
        usage: "/list [clients|banned|roles|privileges|muted]",
        description: "Show global lists",
        privilege: Some("readlists"),
    },
    CommandSpec {
        name: "announce",
        aliases: &["say"],
        usage: "/announce <message>",
        description: "Broadcast a server announcement",
        privilege: Some("announce"),
    },
    CommandSpec {
        name: "announcenear",
        aliases: &[],
        usage: "/announcenear <range> <message>",
        description: "Announce to players in range",
        privilege: Some("announce"),
    },
    CommandSpec {
        name: "msg",
        aliases: &["tell", "whisper"],
        usage: "/msg <player> <message>",
        description: "Send a private message",
        privilege: Some("chat"),
    },
    CommandSpec {
        name: "giveitem",
        aliases: &[],
        usage: "/giveitem <item-code> [quantity] [player]",
        description: "Give an item",
        privilege: Some("give"),
    },
    CommandSpec {
        name: "giveblock",
        aliases: &["block"],
        usage: "/giveblock <block-code> [quantity] [player]",
        description: "Give blocks",
        privilege: Some("give"),
    },
    CommandSpec {
        name: "give",
        aliases: &[],
        usage: "/give <code> [quantity] [player]",
        description: "Give an item or block",
        privilege: Some("give"),
    },
    CommandSpec {
        name: "clear",
        aliases: &["clearinv"],
        usage: "/clear [player]",
        description: "Clear an inventory",
        privilege: Some("inventory"),
    },
    CommandSpec {
        name: "drop",
        aliases: &[],
        usage: "/drop [quantity]",
        description: "Drop the active item stack",
        privilege: Some("chat"),
    },
    CommandSpec {
        name: "inventory",
        aliases: &[],
        usage: "/inventory [player]",
        description: "List inventory contents",
        privilege: Some("inventory"),
    },
    CommandSpec {
        name: "setblock",
        aliases: &[],
        usage: "/setblock <block-code> [x y z]",
        description: "Place a block",
        privilege: Some("build"),
    },
    CommandSpec {
        name: "station",
        aliases: &["stationinfo"],
        usage: "/station <x> <y> <z> [set <slot> <code> [count]|clear <slot>|ignite]",
        description: "Inspect or modify a crafting station",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "playerinv",
        aliases: &[],
        usage: "/playerinv <player> <kind> <slot> [code] [count]",
        description: "Inspect or set one player inventory slot",
        privilege: Some("inventory"),
    },
    CommandSpec {
        name: "time",
        aliases: &[],
        usage: "/time [set <seconds>|add <seconds>|speed <n>|stop|resume|day|night]",
        description: "Read or change world time",
        privilege: Some("time"),
    },
    CommandSpec {
        name: "weather",
        aliases: &[],
        usage: "/weather [setprecip <level>|setprecipa|cloudypos <level>|acp <bool>|lp|t|c|set <pattern>|setir <pattern>|setw <wind>|setev <event>|stoprain]",
        description: "Weather information and control",
        privilege: Some("weather"),
    },
    CommandSpec {
        name: "dweather",
        aliases: &[],
        usage: "/dweather [reset]",
        description: "Show or reset rift activity",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "seed",
        aliases: &[],
        usage: "/seed",
        description: "Show the world seed",
        privilege: None,
    },
    CommandSpec {
        name: "worldconfig",
        aliases: &["wc"],
        usage: "/worldconfig [get|set] [key] [value]",
        description: "World configuration",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "serverconfig",
        aliases: &["sc"],
        usage: "/serverconfig [get] [key]",
        description: "Server configuration",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "chunk",
        aliases: &[],
        usage: "/chunk [forceload <x1 z1> <x2 z2>]",
        description: "Chunk information",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "debug",
        aliases: &[],
        usage: "/debug [on|off]",
        description: "Toggle per-player debug output",
        privilege: Some("debug"),
    },
    CommandSpec {
        name: "gamemode",
        aliases: &["gm"],
        usage: "/gamemode [player] <guest|survival|creative|spectator>",
        description: "Get or set game mode",
        privilege: Some("gamemode"),
    },
    CommandSpec {
        name: "tp",
        aliases: &[],
        usage: "/tp <target> | /tp <x> <y> <z> | /tp <source> <x> <y> <z> | /tp <source> <target>",
        description: "Teleport players (unprefixed coords are map-relative; =x is absolute; ~x is relative to you)",
        privilege: Some("tp"),
    },
    CommandSpec {
        name: "tphere",
        aliases: &[],
        usage: "/tphere <player>",
        description: "Teleport a player to you",
        privilege: Some("tp"),
    },
    CommandSpec {
        name: "tppos",
        aliases: &[],
        usage: "/tppos <x> <y> <z> [player]",
        description: "Teleport to coordinates (unprefixed = map-relative, =x absolute, ~x relative)",
        privilege: Some("tp"),
    },
    CommandSpec {
        name: "spawn",
        aliases: &[],
        usage: "/spawn [player]",
        description: "Teleport to spawn",
        privilege: Some("chat"),
    },
    CommandSpec {
        name: "setspawn",
        aliases: &[],
        usage: "/setspawn [player]",
        description: "Set your respawn point",
        privilege: Some("chat"),
    },
    CommandSpec {
        name: "kill",
        aliases: &[],
        usage: "/kill [player]",
        description: "Kill yourself or a player",
        privilege: Some("kill"),
    },
    CommandSpec {
        name: "heal",
        aliases: &[],
        usage: "/heal [player]",
        description: "Restore full health",
        privilege: Some("heal"),
    },
    CommandSpec {
        name: "damage",
        aliases: &[],
        usage: "/damage <amount> [player]",
        description: "Apply damage",
        privilege: Some("heal"),
    },
    CommandSpec {
        name: "hunger",
        aliases: &[],
        usage: "/hunger <saturation> [player]",
        description: "Set saturation",
        privilege: Some("heal"),
    },
    CommandSpec {
        name: "saturation",
        aliases: &[],
        usage: "/saturation <value> [player]",
        description: "Set saturation",
        privilege: Some("heal"),
    },
    CommandSpec {
        name: "heldtemp",
        aliases: &[],
        usage: "/heldtemp <celsius>",
        description: "Debug: set the temperature of the held item",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "temperature",
        aliases: &[],
        usage: "/temperature <value> [player]",
        description: "Set body temperature",
        privilege: Some("heal"),
    },
    CommandSpec {
        name: "survival",
        aliases: &["status"],
        usage: "/survival",
        description: "Show hunger, temperature, wetness and stability",
        privilege: None,
    },
    CommandSpec {
        name: "class",
        aliases: &["classes", "traits"],
        usage: "/class [class-code]",
        description: "Show your class and traits",
        privilege: None,
    },
    CommandSpec {
        name: "kick",
        aliases: &[],
        usage: "/kick <player> [reason]",
        description: "Disconnect a player",
        privilege: Some("kick"),
    },
    CommandSpec {
        name: "kickall",
        aliases: &[],
        usage: "/kickall [reason]",
        description: "Disconnect all players",
        privilege: Some("kick"),
    },
    CommandSpec {
        name: "ban",
        aliases: &[],
        usage: "/ban <player> [duration] [reason]",
        description: "Ban a player",
        privilege: Some("ban"),
    },
    CommandSpec {
        name: "hardban",
        aliases: &[],
        usage: "/hardban <player> [reason]",
        description: "Permanently ban a player",
        privilege: Some("ban"),
    },
    CommandSpec {
        name: "unban",
        aliases: &[],
        usage: "/unban <player-or-uid>",
        description: "Remove a ban",
        privilege: Some("ban"),
    },
    CommandSpec {
        name: "banlist",
        aliases: &[],
        usage: "/banlist",
        description: "List bans",
        privilege: Some("ban"),
    },
    CommandSpec {
        name: "whitelist",
        aliases: &[],
        usage: "/whitelist [on|off|add|remove|list] [player]",
        description: "Whitelist control",
        privilege: Some("whitelist"),
    },
    CommandSpec {
        name: "op",
        aliases: &[],
        usage: "/op <player>",
        description: "Give a player the admin role",
        privilege: Some("grantrevoke"),
    },
    CommandSpec {
        name: "deop",
        aliases: &[],
        usage: "/deop <player>",
        description: "Return a player to the survival role",
        privilege: Some("grantrevoke"),
    },
    CommandSpec {
        name: "mute",
        aliases: &[],
        usage: "/mute <player>",
        description: "Mute a player",
        privilege: Some("mute"),
    },
    CommandSpec {
        name: "unmute",
        aliases: &[],
        usage: "/unmute <player>",
        description: "Unmute a player",
        privilege: Some("mute"),
    },
    CommandSpec {
        name: "role",
        aliases: &[],
        usage: "/role [list|privilege <role>|set <player> <role>|<player>]",
        description: "Show or set roles",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "player",
        aliases: &[],
        usage:
            "/player <player> <stats|gamemode|role|clearinv|wipedata|allowcharselonce|movespeed>",
        description: "Player control",
        privilege: Some("grantrevoke"),
    },
    CommandSpec {
        name: "entity",
        aliases: &["e"],
        usage: "/entity list|remove <id>|spawn <code> [count|block-code]|starttask <id> <task>|stoptask <id> <task>",
        description: "Inspect, spawn or remove entities",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "spawnmob",
        aliases: &["mob"],
        usage: "/spawnmob <entity-code> [count]",
        description: "Spawn one or more living entities",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "dev",
        aliases: &[],
        usage: "/dev elevator <sen <network> <entity-id>|sbn <network> <x> <y> <z> [offset]|list>",
        description: "Developer elevator network setup",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "moblist",
        aliases: &["mobs"],
        usage: "/moblist [filter]",
        description: "List available mob entity codes",
        privilege: None,
    },
    CommandSpec {
        name: "clearmobs",
        aliases: &[],
        usage: "/clearmobs [radius]",
        description: "Remove spawned mobs",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "executeas",
        aliases: &[],
        usage: "/executeas <player> <command...>",
        description: "Run a command as another player",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "tempstorm",
        aliases: &["nexttempstorm"],
        usage: "/tempstorm [now]",
        description: "Show the temporal storm schedule or start one now",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "save",
        aliases: &["autosavenow"],
        usage: "/save",
        description: "Save the world now",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "stop",
        aliases: &[],
        usage: "/stop [exit-code]",
        description: "Save and stop the server",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "hardstop",
        aliases: &[],
        usage: "/hardstop [exit-code]",
        description: "Stop without saving",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "allowlan",
        aliases: &[],
        usage: "/allowlan",
        description: "Not applicable",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "upnp",
        aliases: &[],
        usage: "/upnp [on|off]",
        description: "Show or toggle UPnP port mapping",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "ipblock",
        aliases: &[],
        usage: "/ipblock <list|clear>",
        description: "Manage the temporary login-flood IP block list",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "moddb",
        aliases: &[],
        usage: "/moddb",
        description: "Mod database (not available)",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "macro",
        aliases: &[],
        usage: "/macro <addcmd|setcmd|desc|priv|discard|save|delete|list|show|showwip>",
        description: "Manage server-side command macros",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "npc",
        aliases: &[],
        usage: "/npc <list|enqueue|upd|start|stop|clear|exec|loop|remove|setname|copyskin>",
        description: "npc commands",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "npcs",
        aliases: &[],
        usage: "/npcs <startall|startallrandom|stopall|loopall>",
        description: "Npcs control",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "timeswitch",
        aliases: &[],
        usage: "/timeswitch <toggle|start|setpos|copy|relight>",
        description: "Timeswitch and dimensions switching commands",
        privilege: Some("controlserver"),
    },
    CommandSpec {
        name: "waypoint",
        aliases: &[],
        usage: "/waypoint <deathwp|add|addp|addat|addati|modify|remove|list>",
        description: "Add and manage map waypoints",
        privilege: Some("chat"),
    },
    CommandSpec {
        name: "tpwp",
        aliases: &[],
        usage: "/tpwp <name>",
        description: "Teleport to one of your waypoints",
        privilege: Some("tp"),
    },
    CommandSpec {
        name: "sleep",
        aliases: &[],
        usage: "/sleep",
        description: "Sleep through the night",
        privilege: Some("chat"),
    },
    CommandSpec {
        name: "land",
        aliases: &[],
        usage: "/land <new|start|end|add|save|cancel|list|info|load|free|grant|revoke|grantgroup|revokegroup|protection|allowuse|allowtraverse|grow|shrink>",
        description: "Create and manage protected land claims",
        privilege: Some("chat"),
    },
    CommandSpec {
        name: "group",
        aliases: &["groupinvite"],
        usage: "/group <create|list|info|invite|acceptinvite|join|leave|kick|op|deop|rename|joinpolicy|disband|confirmdisband|addplayer|removeplayer>",
        description: "Manage player groups and group chat",
        privilege: Some("chat"),
    },
    CommandSpec {
        name: "wgen",
        aliases: &[],
        usage: "/wgen <decopass|autogen|gt|pos|pregen|del|delr|delrange|regen|regenk|regenc|regenrange>",
        description: "World generation tools",
        privilege: Some("controlserver"),
    },
];

#[derive(Debug, Default)]
pub struct CommandOutcome {
    pub replies: Vec<String>,
    pub shutdown: Option<i32>,
    pub hard: bool,
}

struct Ctx<'a> {
    state: &'a Arc<session::ServerState>,
    handle: Option<Arc<PlayerHandle>>,
    name: String,
    is_console: bool,
    role: String,
    replies: Vec<String>,
    shutdown: Option<i32>,
    hard: bool,
    /// Nested macro expansion depth; vanilla has no cap, this prevents a
    /// self-referential macro from overflowing the stack.
    macro_depth: usize,
    /// `EnumCallerType.Block`: command blocks execute at this position.
    block_pos: Option<(i32, i32, i32)>,
}

impl<'a> Ctx<'a> {
    fn caller_position(&self) -> Option<Position> {
        if let Some((x, y, z)) = self.block_pos {
            return Some(Position {
                x: f64::from(x) + 0.5,
                y: f64::from(y) + 0.5,
                z: f64::from(z) + 0.5,
                yaw: 0.0,
                pitch: 0.0,
            });
        }
        self.handle.as_ref().map(|handle| handle.position())
    }

    fn reply(&mut self, message: impl Into<String>) {
        self.replies.push(message.into());
    }

    fn error(&mut self, message: impl Into<String>) {
        self.replies.push(format!("Error: {}", message.into()));
    }

    fn has(&self, privilege: &str) -> bool {
        if self.is_console {
            return true;
        }
        match self.handle.as_ref() {
            Some(handle) => player_has_privilege(handle, privilege),
            None => role_has_privilege(&self.role, privilege),
        }
    }

    fn require(&mut self, privilege: &str) -> bool {
        if self.has(privilege) {
            true
        } else {
            self.error(format!("You need the '{privilege}' privilege."));
            false
        }
    }

    fn position(&self) -> Option<Position> {
        self.handle.as_ref().map(|handle| handle.position())
    }

    fn current_player(&mut self) -> Option<Arc<PlayerHandle>> {
        match self.handle.as_ref() {
            Some(handle) => Some(Arc::clone(handle)),
            None => {
                self.error("This command needs a player.");
                None
            }
        }
    }
}

pub async fn execute_chat(
    state: &Arc<session::ServerState>,
    client_id: i32,
    line: &str,
) -> Vec<String> {
    let Some(handle) = state.world.player(client_id) else {
        return vec!["Join the world before using commands.".to_string()];
    };
    let role = handle.role();
    let name = handle.name.clone();
    let mut ctx = Ctx {
        state,
        handle: Some(handle),
        name,
        is_console: false,
        role,
        replies: Vec::new(),
        shutdown: None,
        hard: false,
        macro_depth: 0,
        block_pos: None,
    };
    let outcome = dispatch(&mut ctx, line).await;
    let mut replies = outcome.replies;
    if let Some(code) = outcome.shutdown {
        let state = Arc::clone(state);
        tokio::spawn(async move {
            state.master_server.unregister().await;
            if !outcome.hard {
                let save_state = Arc::clone(&state);
                let _ = tokio::task::spawn_blocking(move || {
                    crate::persistence::save_state(&save_state)
                })
                .await;
                crate::save_vanilla_state(Arc::clone(&state)).await;
                let world = Arc::clone(&state.world);
                let _ = tokio::task::spawn_blocking(move || world.save()).await;
            }
            std::process::exit(code);
        });
    }
    if replies.is_empty() {
        replies.push("Command executed.".to_string());
    }
    replies
}

/// Execute a command from a command block at `pos` with block (console-like)
/// privileges.
pub async fn execute_block(
    state: &Arc<session::ServerState>,
    line: &str,
    pos: (i32, i32, i32),
) -> CommandOutcome {
    let mut ctx = Ctx {
        state,
        handle: None,
        name: "block".to_string(),
        is_console: true,
        role: "admin".to_string(),
        replies: Vec::new(),
        shutdown: None,
        hard: false,
        macro_depth: 0,
        block_pos: Some(pos),
    };
    let mut outcome = dispatch(&mut ctx, line).await;
    if outcome.replies.is_empty() && outcome.shutdown.is_none() {
        outcome.replies.push("Command executed.".to_string());
    }
    outcome
}

pub async fn execute_console(state: &Arc<session::ServerState>, line: &str) -> CommandOutcome {
    let mut ctx = Ctx {
        state,
        handle: None,
        name: "console".to_string(),
        is_console: true,
        role: "admin".to_string(),
        replies: Vec::new(),
        shutdown: None,
        hard: false,
        macro_depth: 0,
        block_pos: None,
    };
    let mut outcome = dispatch(&mut ctx, line).await;
    if outcome.replies.is_empty() && outcome.shutdown.is_none() {
        outcome.replies.push("Command executed.".to_string());
    }
    outcome
}

async fn dispatch(ctx: &mut Ctx<'_>, line: &str) -> CommandOutcome {
    let args = split_args(line);
    let Some(command) = args.first().map(|value| value.to_ascii_lowercase()) else {
        return CommandOutcome {
            replies: vec!["Usage: /help".to_string()],
            shutdown: None,
            hard: false,
        };
    };
    let rest = &args[1..];
    match command.as_str() {
        "help" | "commands" => cmd_help(ctx, rest),
        "info" => cmd_info(ctx, rest),
        "stats" => cmd_stats(ctx, rest),
        "mystats" => cmd_mystats(ctx),
        "self" => cmd_self(ctx, rest),
        "list" | "players" | "who" => cmd_list(ctx, rest),
        "announce" | "say" => cmd_announce(ctx, rest),
        "announcenear" => cmd_announcenear(ctx, rest),
        "msg" | "tell" | "whisper" => cmd_msg(ctx, rest),
        "giveitem" => cmd_give_item(ctx, rest, true).await,
        "giveblock" | "block" => cmd_give_item(ctx, rest, false).await,
        "give" => cmd_give_auto(ctx, rest).await,
        "clear" | "clearinv" => cmd_clear(ctx, rest).await,
        "drop" => cmd_drop(ctx, rest).await,
        "inventory" => cmd_inventory(ctx, rest),
        "station" | "stationinfo" => cmd_station(ctx, rest),
        "playerinv" => cmd_player_inv(ctx, rest).await,
        "setblock" => cmd_setblock(ctx, rest),
        "time" => cmd_time(ctx, rest),
        "weather" => cmd_weather(ctx, rest),
        "tempstorm" | "nexttempstorm" => cmd_tempstorm(ctx, rest),
        "dweather" => cmd_dweather(ctx, rest),
        "seed" => cmd_seed(ctx),
        "worldconfig" | "wc" => cmd_worldconfig(ctx, rest),
        "serverconfig" | "sc" => cmd_serverconfig(ctx, rest),
        "chunk" => cmd_chunk(ctx, rest).await,
        "debug" => cmd_debug(ctx, rest),
        "gamemode" | "gm" => cmd_gamemode(ctx, rest).await,
        "tp" => cmd_tp(ctx, rest).await,
        "tphere" => cmd_tphere(ctx, rest).await,
        "tppos" => cmd_tppos(ctx, rest).await,
        "spawn" => cmd_spawn(ctx, rest).await,
        "setspawn" => cmd_setspawn(ctx, rest),
        "kill" => cmd_kill(ctx, rest).await,
        "heal" => cmd_heal(ctx, rest).await,
        "damage" => cmd_damage(ctx, rest).await,
        "hunger" | "saturation" => cmd_hunger(ctx, rest).await,
        "temperature" => cmd_temperature(ctx, rest).await,
        "heldtemp" => cmd_heldtemp(ctx, rest).await,
        "survival" | "status" => cmd_survival(ctx),
        "class" | "classes" | "traits" => cmd_class(ctx, rest),
        "kick" => cmd_kick(ctx, rest),
        "kickall" => cmd_kickall(ctx, rest),
        "ban" => cmd_ban(ctx, rest, false),
        "hardban" => cmd_ban(ctx, rest, true),
        "unban" => cmd_unban(ctx, rest),
        "banlist" => cmd_banlist(ctx),
        "whitelist" => cmd_whitelist(ctx, rest),
        "op" => cmd_set_role(ctx, rest, "admin").await,
        "deop" => cmd_set_role(ctx, rest, "survival").await,
        "mute" => cmd_mute(ctx, rest, true),
        "unmute" => cmd_mute(ctx, rest, false),
        "role" => cmd_role(ctx, rest).await,
        "player" => cmd_player(ctx, rest).await,
        "entity" | "e" => cmd_entity(ctx, rest),
        "dev" => cmd_dev(ctx, rest),
        "spawnmob" | "mob" => cmd_spawn_mob(ctx, rest),
        "moblist" | "mobs" => cmd_mob_list(ctx, rest),
        "clearmobs" => cmd_clear_mobs(ctx, rest),
        "executeas" => cmd_executeas(ctx, rest).await,
        "save" | "autosavenow" => cmd_save(ctx).await,
        "stop" => cmd_stop(ctx, rest, false),
        "hardstop" => cmd_stop(ctx, rest, true),
        "allowlan" => cmd_allowlan(ctx, rest),
        "upnp" => cmd_upnp(ctx, rest),
        "ipblock" => cmd_ipblock(ctx, rest),
        // missing feature: no mod loader/mod database. See docs/missing-features.md.
        "moddb" => ctx.reply("moddb is not implemented: this server does not install mods."),
        "macro" => cmd_macro(ctx, rest).await,
        "npc" => cmd_npc(ctx, rest),
        "npcs" => cmd_npcs(ctx, rest),
        "timeswitch" => cmd_timeswitch(ctx, rest).await,
        "waypoint" => cmd_waypoint(ctx, rest).await,
        "tpwp" => cmd_tpwp(ctx, rest).await,
        "land" => cmd_land(ctx, rest),
        "sleep" => cmd_sleep(ctx),
        "group" => cmd_group(ctx, rest),
        "groupinvite" => cmd_group_invite(ctx, rest),
        "wgen" => cmd_wgen(ctx, rest).await,
        "wipedata" => ctx.reply("Usage: /player <player> wipedata"),
        other => {
            if let Some(macro_def) = ctx.state.macros.get(other) {
                run_macro(ctx, &macro_def, rest).await;
            } else {
                ctx.error(format!("Unknown command /{other}. Try /help."));
            }
        }
    }
    let replies = std::mem::take(&mut ctx.replies);
    CommandOutcome {
        replies,
        shutdown: ctx.shutdown,
        hard: ctx.hard,
    }
}

fn split_args(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            continue;
        }
        if ch.is_whitespace() {
            if !current.is_empty() {
                args.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

fn message_from(args: &[String]) -> String {
    args.join(" ")
}

pub(crate) fn send_chat(
    state: &session::ServerState,
    player: &PlayerHandle,
    message: &str,
    chat_type: i32,
) {
    let frame: Arc<[u8]> = packets::frame(
        &packets::chat_line(message, 0, chat_type),
        state.config.compress_packets(),
    )
    .into();
    player.outbound.push(Outbound::Frame(frame));
}

fn broadcast_chat(
    state: &session::ServerState,
    message: &str,
    chat_type: i32,
    except: Option<i32>,
) {
    state
        .world
        .broadcast(&packets::chat_line(message, 0, chat_type), except);
}

fn find_player(state: &session::ServerState, token: &str) -> Option<Arc<PlayerHandle>> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    state.world.players().into_iter().find(|player| {
        player.name.eq_ignore_ascii_case(token)
            || player.uid.eq_ignore_ascii_case(token)
            || (!token.is_empty() && player.uid.starts_with(token))
    })
}

fn target_player(ctx: &mut Ctx<'_>, token: Option<&String>) -> Option<Arc<PlayerHandle>> {
    match token {
        Some(name) => match find_player(ctx.state, name) {
            Some(player) => Some(player),
            None => {
                ctx.error(format!("Player '{name}' is not online."));
                None
            }
        },
        None => ctx.current_player(),
    }
}

fn parse_i32(value: &str) -> Option<i32> {
    value.parse::<i32>().ok()
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

fn mode_id(value: &str) -> Option<i32> {
    match value.to_ascii_lowercase().as_str() {
        "0" | "guest" | "g" => Some(0),
        "1" | "survival" | "s" => Some(1),
        "2" | "creative" | "c" => Some(2),
        "3" | "spectator" | "sp" => Some(3),
        _ => None,
    }
}

fn mode_name(mode: i32) -> &'static str {
    match mode {
        0 => "guest",
        1 => "survival",
        2 => "creative",
        3 => "spectator",
        _ => "unknown",
    }
}

fn parse_coordinate(token: &str, base: f64, center: f64) -> Result<f64, String> {
    // Vintage Story `PopFlexiblePos`: `~` is relative to the caller, `=` is
    // absolute, and an unprefixed number is relative to the map middle.
    if let Some(rest) = token.strip_prefix('=') {
        if rest.is_empty() {
            return Err(format!("Invalid coordinate '{token}'"));
        }
        rest.parse::<f64>()
            .map_err(|_| format!("Invalid coordinate '{token}'"))
    } else if let Some(rest) = token.strip_prefix('~') {
        if rest.is_empty() {
            Ok(base)
        } else {
            rest.parse::<f64>()
                .map(|offset| base + offset)
                .map_err(|_| format!("Invalid coordinate '{token}'"))
        }
    } else {
        token
            .parse::<f64>()
            .map(|value| center + value)
            .map_err(|_| format!("Invalid coordinate '{token}'"))
    }
}

fn parse_coords(ctx: &Ctx<'_>, args: &[String], start: usize) -> Result<(f64, f64, f64), String> {
    if args.len() < start + 3 {
        return Err(
            "Expected coordinates: <x> <y> <z> (supports ~ relative and = absolute)".to_string(),
        );
    }
    let base = ctx.position().unwrap_or_default();
    // Vanilla `WorldPositionArgParser` uses `DefaultSpawnPosition.X/Z` as the
    // map-middle origin with Y = 0. Unprefixed coordinates are offsets from
    // there, not absolute world coordinates.
    let center = (
        ctx.state.config.spawn_x as f64,
        0.0,
        ctx.state.config.spawn_z as f64,
    );
    let x = parse_coordinate(&args[start], base.x, center.0)?;
    let y = parse_coordinate(&args[start + 1], base.y, center.1)?;
    let z = parse_coordinate(&args[start + 2], base.z, center.2)?;
    Ok((x, y, z))
}

fn valid_world_position(state: &session::ServerState, coords: (f64, f64, f64)) -> bool {
    let max_x = state.config.map_size_x.max(1) as f64;
    let max_y = state.config.map_size_y.max(1) as f64;
    let max_z = state.config.map_size_z.max(1) as f64;
    coords.0 >= 0.0
        && coords.0 < max_x
        && coords.1 >= 0.0
        && coords.1 < max_y
        && coords.2 >= 0.0
        && coords.2 < max_z
}

fn configured_spawn(state: &session::ServerState) -> Position {
    let config = &state.config;
    crate::collision::spawn_position(
        &state.world,
        state.assets.as_deref(),
        config,
        config.spawn_x as f64 + 0.5,
        config.spawn_z as f64 + 0.5,
    )
}

fn duration_seconds(token: &str) -> Option<i64> {
    let token = token.trim().to_ascii_lowercase();
    if token.is_empty() || token == "0" || token == "permanent" || token == "forever" {
        return Some(0);
    }
    let (number, multiplier) = match token.chars().last()? {
        's' => (&token[..token.len() - 1], 1),
        'm' => (&token[..token.len() - 1], 60),
        'h' => (&token[..token.len() - 1], 3_600),
        'd' => (&token[..token.len() - 1], 86_400),
        'w' => (&token[..token.len() - 1], 604_800),
        _ => (token.as_str(), 60),
    };
    let value = number.parse::<i64>().ok()?;
    Some(value.max(0).saturating_mul(multiplier))
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn cmd_help(ctx: &mut Ctx<'_>, args: &[String]) {
    if let Some(name) = args.first() {
        let name = name.trim_start_matches('/').to_ascii_lowercase();
        if let Some(spec) = COMMANDS.iter().find(|spec| {
            spec.name.eq_ignore_ascii_case(&name)
                || spec
                    .aliases
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case(&name))
        }) {
            if let Some(privilege) = spec.privilege {
                if !ctx.has(privilege) {
                    ctx.error(format!(
                        "/{} requires the '{privilege}' privilege.",
                        spec.name
                    ));
                    return;
                }
            }
            ctx.reply(format!("/{} - {}", spec.usage, spec.description));
            if !spec.aliases.is_empty() {
                ctx.reply(format!(
                    "Aliases: {}",
                    spec.aliases
                        .iter()
                        .map(|alias| format!("/{alias}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        } else if let Some(macro_def) = ctx.state.macros.get(&name) {
            if !ctx.has(&macro_def.privilege) {
                ctx.error(format!(
                    "/{} requires the '{}' privilege.",
                    macro_def.name, macro_def.privilege
                ));
                return;
            }
            ctx.reply(format!(
                "/{} {} - {}",
                macro_def.name,
                macro_def.syntax(),
                macro_def.description()
            ));
        } else {
            ctx.error(format!("Unknown command /{name}."));
        }
        return;
    }
    ctx.reply("Commands (use /help <command> for details):");
    for spec in COMMANDS {
        if spec
            .privilege
            .map(|privilege| ctx.has(privilege))
            .unwrap_or(true)
        {
            ctx.reply(format!("/{:<14} {}", spec.name, spec.description));
        }
    }
    let macros = ctx.state.macros.list();
    if !macros.is_empty() {
        ctx.reply("Macros:");
        for macro_def in macros {
            if ctx.has(&macro_def.privilege) {
                ctx.reply(format!(
                    "/{:<14} {}",
                    macro_def.name,
                    macro_def.description()
                ));
            }
        }
    }
}

fn cmd_info(ctx: &mut Ctx<'_>, args: &[String]) {
    let sub = args.first().map(|value| value.to_ascii_lowercase());
    match sub.as_deref() {
        Some("seed") => ctx.reply(format!("World seed: {}", ctx.state.config.seed)),
        Some("ident") => {
            ctx.reply(format!(
                "{} | game 1.22.7 | network 1.22.6 | savegame {}",
                ctx.state.config.server_name, ctx.state.savegame_identifier
            ));
        }
        Some("mapsize") => {
            let (x, y, z) = ctx
                .state
                .world
                .official()
                .map(|official| official.map_size())
                .unwrap_or((
                    ctx.state.config.view_distance,
                    ctx.state.config.view_distance,
                    ctx.state.config.view_distance,
                ));
            ctx.reply(format!("Map size: {x} x {y} x {z}"));
        }
        Some(other) => ctx.error(format!("Unknown /info subcommand '{other}'.")),
        None => {
            let mode = if ctx.state.world.official().is_some() {
                "official"
            } else if ctx.state.config.flat_world {
                "flat"
            } else if ctx.state.config.replay_world {
                "replay"
            } else {
                "world"
            };
            ctx.reply(format!(
                "{} | Vintage Story 1.22.7 (network 1.22.6) | {} mode | seed {}",
                ctx.state.config.server_name, mode, ctx.state.config.seed
            ));
            let radius = if ctx.state.world.official().is_some() {
                ctx.state.config.chunk_radius
            } else {
                ctx.state.config.flat_radius
            };
            ctx.reply(format!(
                "world: {} | spawn {}/{}/{} | max clients {} | view distance {} | chunk radius {}",
                ctx.state.world.path().display(),
                ctx.state.config.spawn_x,
                if ctx.state.config.flat_world {
                    ctx.state.config.ground_y
                } else {
                    ctx.state.config.spawn_y
                },
                ctx.state.config.spawn_z,
                ctx.state.config.max_clients,
                ctx.state.config.view_distance,
                radius
            ));
            ctx.reply(format!(
                "UDP movement: {} | uptime {}",
                if ctx.state.udp.is_some() {
                    "enabled"
                } else {
                    "disabled"
                },
                human_duration(ctx.state.started.elapsed())
            ));
        }
    }
}

fn human_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h {minutes}m")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m {}s", seconds % 60)
    }
}

fn cmd_stats(ctx: &mut Ctx<'_>, _args: &[String]) {
    let players = ctx.state.world.players();
    let ready = players.iter().filter(|player| player.is_ready()).count();
    let world = &ctx.state.world;
    ctx.reply(format!(
        "players {}/{} | ready {} | queue {} | entities: items {} arrows {} | chunks {} | block edits {}",
        players.len(),
        ctx.state.config.max_clients,
        ready,
        ctx.state.admission.queued(),
        ctx.state.entities.item_count(),
        ctx.state.projectiles.count(),
        ctx.state.chunks.chunk_count(),
        world.block_count()
    ));
    ctx.reply(format!(
        "world time {}s ({} full days) | time scale {} | save interval {}s | uptime {}",
        world.total_seconds(),
        (world.total_seconds() - world.total_seconds_start()).max(0) / 1_200,
        world.effective_time_scale(ctx.state.config.time_scale),
        ctx.state.config.save_interval,
        human_duration(ctx.state.started.elapsed())
    ));
    ctx.reply(format!(
        "visibility workers {} | snapshots {} | positions moved {} | pvp hits {} | deaths {} | item pickups {}",
        ctx.state.metrics.snapshot_workers.load(Ordering::Relaxed),
        ctx.state.metrics.snapshots.load(Ordering::Relaxed),
        ctx.state.metrics.moved_entries.load(Ordering::Relaxed),
        ctx.state.metrics.player_hits.load(Ordering::Relaxed),
        ctx.state.metrics.player_deaths.load(Ordering::Relaxed),
        ctx.state.metrics.item_pickups.load(Ordering::Relaxed)
    ));
}

fn player_stats_lines(state: &session::ServerState, player: &PlayerHandle) -> Vec<String> {
    let position = player.position();
    let inventory = player.inventory();
    let used = inventory
        .hotbar
        .iter()
        .chain(inventory.backpack.iter())
        .filter(|slot| slot.is_some())
        .count()
        + session::backpack_contents(state, &inventory).len();
    let spawn = state
        .world
        .player_spawn(&player.uid)
        .map(|spawn| format!("{:.1}/{:.1}/{:.1}", spawn.x, spawn.y, spawn.z))
        .unwrap_or_else(|| "server default".to_string());
    vec![
        format!(
            "{} | uid {} | entity {} | role {} | mode {} | health {:.1}/{:.1}",
            player.name,
            player.uid,
            player.entity_id,
            player.role(),
            mode_name(player.game_mode()),
            player.health_value(),
            player.max_health_value()
        ),
        format!(
            "position {:.1}/{:.1}/{:.1} yaw {:.1} pitch {:.1} | spawn {} | deaths {}",
            position.x,
            position.y,
            position.z,
            position.yaw.to_degrees(),
            position.pitch.to_degrees(),
            spawn,
            player.deaths.load(Ordering::Relaxed)
        ),
        format!(
            "items {used} | active hotbar {} | move speed {:.2}x | muted {} | debug {}",
            inventory.active_slot,
            player.move_speed() as f32 / 64.0,
            player.is_muted(),
            player.debug_enabled()
        ),
        crate::survival::survival_report(player),
    ]
}

fn cmd_mystats(ctx: &mut Ctx<'_>) {
    if !ctx.require("chat") {
        return;
    }
    let Some(player) = ctx.current_player() else {
        return;
    };
    for line in player_stats_lines(ctx.state, &player) {
        ctx.reply(line);
    }
}

fn cmd_self(ctx: &mut Ctx<'_>, args: &[String]) {
    let Some(player) = ctx.current_player() else {
        return;
    };
    match args
        .first()
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        Some("stats") => {
            for line in player_stats_lines(ctx.state, &player) {
                ctx.reply(line);
            }
        }
        Some("privileges") => {
            let privileges = player_privileges(&player);
            ctx.reply(format!(
                "Role '{}' privileges: {}",
                player.role(),
                if privileges.is_empty() {
                    "none".to_string()
                } else {
                    privileges.join(", ")
                }
            ));
        }
        Some("role") => ctx.reply(format!("Your role is '{}'.", player.role())),
        Some("gamemode") => ctx.reply(format!(
            "Your game mode is '{}' ({}).",
            mode_name(player.game_mode()),
            player.game_mode()
        )),
        Some("position") => {
            let position = player.position();
            ctx.reply(format!(
                "{:.2} / {:.2} / {:.2} yaw {:.1} pitch {:.1}",
                position.x,
                position.y,
                position.z,
                position.yaw.to_degrees(),
                position.pitch.to_degrees()
            ));
        }
        _ => ctx.reply("Usage: /self stats|privileges|role|gamemode|position"),
    }
}

fn cmd_list(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("readlists") {
        return;
    }
    match args
        .first()
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        None | Some("clients") | Some("c") => {
            let mut players = ctx.state.world.players();
            players.sort_by(|a, b| a.name.cmp(&b.name));
            let now_ms = ctx.state.started.elapsed().as_millis() as u64;
            ctx.reply(format!("Online players: {}", players.len()));
            for player in players {
                let inactive = now_ms.saturating_sub(player.last_activity_ms()) / 1000;
                ctx.reply(format!(
                    "  {} | client {} | entity {} | {} | {} | {}s inactive",
                    player.name,
                    player.client_id,
                    player.entity_id,
                    player.role(),
                    mode_name(player.game_mode()),
                    inactive
                ));
            }
        }
        Some("banned") | Some("b") => {
            let bans = ctx.state.world.bans();
            ctx.reply(format!("Banned players: {}", bans.len()));
            for ban in bans {
                let expiry = ban
                    .until
                    .map(|until| format!("expires in {}s", (until - now_seconds()).max(0)))
                    .unwrap_or_else(|| "permanent".to_string());
                ctx.reply(format!(
                    "  {} ({}) | {expiry} | {}",
                    ban.name, ban.uid, ban.reason
                ));
            }
        }
        Some("roles") | Some("r") => {
            for role in role_codes() {
                ctx.reply(format!("  {role}"));
            }
        }
        Some("privileges") | Some("p") => {
            ctx.reply(ALL_PRIVILEGES.join(", "));
        }
        Some("muted") | Some("m") => {
            let muted = ctx.state.world.muted_players();
            ctx.reply(format!("Muted players: {}", muted.len()));
            for entry in muted {
                ctx.reply(format!("  {entry}"));
            }
        }
        Some(other) => ctx.error(format!(
            "Unknown list '{other}'. Use clients|banned|roles|privileges|muted."
        )),
    }
}

fn cmd_announce(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("announce") {
        return;
    }
    let message = message_from(args);
    if message.is_empty() {
        ctx.reply("Usage: /announce <message>");
        return;
    }
    broadcast_chat(ctx.state, &format!("[Server] {message}"), 7, None);
}

fn cmd_announcenear(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("announce") {
        return;
    }
    let Some(range) = args.first().and_then(|value| value.parse::<f64>().ok()) else {
        ctx.reply("Usage: /announcenear <range> <message>");
        return;
    };
    let message = message_from(&args[1..]);
    if message.is_empty() {
        ctx.reply("Usage: /announcenear <range> <message>");
        return;
    }
    let Some(position) = ctx.position() else {
        ctx.reply("This command needs a player position.");
        return;
    };
    let packet = packets::chat_line(&format!("[Nearby] {message}"), 0, 7);
    let payload = packets::encode(&packet);
    if let Ok(frame) = vs_wire::encode_frame(
        &payload,
        ctx.state.config.compress_packets(),
        vs_wire::COMPRESSION_THRESHOLD,
    ) {
        ctx.state
            .world
            .broadcast_around(position, range.max(1.0), frame.into(), None);
    }
}

fn cmd_msg(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("chat") {
        return;
    }
    let Some(target) = args.first().and_then(|name| find_player(ctx.state, name)) else {
        ctx.error("Usage: /msg <player> <message>");
        return;
    };
    let message = message_from(&args[1..]);
    if message.is_empty() {
        ctx.reply("Usage: /msg <player> <message>");
        return;
    }
    let sender = ctx
        .handle
        .as_ref()
        .map(|handle| handle.name.clone())
        .unwrap_or_else(|| "Server".to_string());
    send_chat(
        ctx.state,
        &target,
        &format!("[{} -> you] {message}", sender),
        3,
    );
    ctx.reply(format!("Message sent to {}.", target.name));
}

async fn give_stack(
    ctx: &mut Ctx<'_>,
    target: &Arc<PlayerHandle>,
    mut stack: proto::ItemStack,
    quantity: i32,
) {
    let max = max_stack_size(ctx.state, &stack).max(1);
    let mut remaining = quantity.max(1);
    let mut added = 0;
    while remaining > 0 {
        let mut part = stack.clone();
        let part_size = remaining.min(max);
        part.stack_size = Some(part_size);
        let leftover =
            target.with_inventory(|inventory| add_to_inventory(ctx.state, inventory, part.clone()));
        match leftover {
            None => {
                added += part_size;
                remaining -= part_size;
            }
            Some(left) => {
                let left_size = left.stack_size.unwrap_or(0);
                added += (part_size - left_size).max(0);
                break;
            }
        }
    }
    stack.stack_size = Some(quantity.max(1));
    if added > 0 {
        let _ = sync_inventory_kinds(&target.outbound, ctx.state, target, &["hotbar", "backpack"])
            .await;
        ctx.reply(format!(
            "Gave {}x {} to {}.",
            added,
            item_label(ctx.state, &stack),
            target.name
        ));
    }
    if added < quantity.max(1) {
        ctx.error(format!(
            "{} could not hold {} of the requested {} item(s).",
            target.name,
            quantity.max(1) - added,
            quantity.max(1)
        ));
    }
}

fn item_label(state: &session::ServerState, stack: &proto::ItemStack) -> String {
    let id = stack.item_id.unwrap_or(0);
    let code = match stack.item_class.unwrap_or(1) {
        0 => state
            .assets
            .as_ref()
            .and_then(|assets| assets.block(id))
            .and_then(|block| block.code.clone()),
        _ => state
            .assets
            .as_ref()
            .and_then(|assets| assets.item(id))
            .and_then(|item| item.code.clone()),
    };
    code.unwrap_or_else(|| id.to_string())
}

async fn cmd_give_item(ctx: &mut Ctx<'_>, args: &[String], force_item: bool) {
    if !ctx.require("give") {
        return;
    }
    let Some(code) = args.first() else {
        ctx.reply(if force_item {
            "Usage: /giveitem <item-code> [quantity] [player]"
        } else {
            "Usage: /giveblock <block-code> [quantity] [player]"
        });
        return;
    };
    let (quantity, target_arg) = match args.get(1).and_then(|value| parse_i32(value)) {
        Some(quantity) if quantity > 0 => (quantity.min(10_000), args.get(2)),
        _ => (1, args.get(1)),
    };
    let target = match target_player(ctx, target_arg) {
        Some(target) => target,
        None => return,
    };
    let block = !force_item && find_block_id(ctx.state, code).is_some();
    let id = if block {
        find_block_id(ctx.state, code)
    } else {
        find_item_id(ctx.state, code)
    };
    let Some(id) = id else {
        ctx.error(format!("Unknown item code '{code}'."));
        return;
    };
    let stack = proto::ItemStack {
        item_class: Some(if block { 0 } else { 1 }),
        item_id: Some(id),
        stack_size: Some(quantity),
        attributes: None,
    };
    give_stack(ctx, &target, stack, quantity).await;
}

async fn cmd_give_auto(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("give") {
        return;
    }
    let Some(code) = args.first() else {
        ctx.reply("Usage: /give <code> [quantity] [player]");
        return;
    };
    let (quantity, target_arg) = match args.get(1).and_then(|value| parse_i32(value)) {
        Some(quantity) if quantity > 0 => (quantity.min(10_000), args.get(2)),
        _ => (1, args.get(1)),
    };
    let target = match target_player(ctx, target_arg) {
        Some(target) => target,
        None => return,
    };
    let (class, id) = if let Some(id) = find_item_id(ctx.state, code) {
        (1, id)
    } else if let Some(id) = find_block_id(ctx.state, code) {
        (0, id)
    } else {
        ctx.error(format!("Unknown item or block code '{code}'."));
        return;
    };
    let stack = proto::ItemStack {
        item_class: Some(class),
        item_id: Some(id),
        stack_size: Some(quantity),
        attributes: None,
    };
    give_stack(ctx, &target, stack, quantity).await;
}

async fn cmd_clear(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("inventory") {
        return;
    }
    let target = match target_player(ctx, args.first()) {
        Some(target) => target,
        None => return,
    };
    target.with_inventory(|inventory| inventory.clear_all());
    let _ = sync_inventory_kinds(
        &target.outbound,
        ctx.state,
        &target,
        &["hotbar", "backpack", "character", "craftinggrid", "mouse"],
    )
    .await;
    ctx.reply(format!("Cleared {}'s inventory.", target.name));
}

async fn cmd_drop(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("chat") {
        return;
    }
    let Some(player) = ctx.current_player() else {
        return;
    };
    let quantity = args
        .first()
        .and_then(|value| parse_i32(value))
        .unwrap_or(i32::MAX);
    let dropped = player.with_inventory(|inventory| {
        let slot = inventory.active_slot.max(0) as usize;
        let stack = inventory.hotbar.get_mut(slot)?.take()?;
        let size = stack.stack_size.unwrap_or(1);
        if quantity < size {
            let mut keep = stack.clone();
            keep.stack_size = Some(size - quantity);
            inventory.hotbar[slot] = Some(keep);
            let mut drop = stack;
            drop.stack_size = Some(quantity);
            Some(drop)
        } else {
            Some(stack)
        }
    });
    let Some(stack) = dropped else {
        ctx.reply("Nothing to drop in the active hotbar slot.");
        return;
    };
    let position = player.position();
    let yaw = position.yaw as f64;
    let pitch = position.pitch as f64;
    let direction = (
        -pitch.cos() * yaw.sin(),
        pitch.sin() + 0.4,
        -pitch.cos() * yaw.cos(),
    );
    let spawn = Position {
        x: position.x,
        y: position.y + 1.2,
        z: position.z,
        yaw: position.yaw,
        pitch: position.pitch,
    };
    let outcome = ctx.state.entities.spawn_item(
        stack.clone(),
        spawn,
        (direction.0 * 3.0, direction.1 * 3.0, direction.2 * 3.0),
    );
    if let Some(frame) = outcome.spawn_frame {
        ctx.state
            .world
            .broadcast_around(outcome.position, 64.0, frame, None);
    } else if let Some(frame) = outcome.update_frame {
        ctx.state
            .world
            .broadcast_around(outcome.position, 64.0, frame, None);
    }
    let _ = sync_inventory_kinds(&player.outbound, ctx.state, &player, &["hotbar"]).await;
    ctx.reply(format!("Dropped {}.", item_label(ctx.state, &stack)));
}

fn cmd_inventory(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("inventory") {
        return;
    }
    let target = match target_player(ctx, args.first()) {
        Some(target) => target,
        None => return,
    };
    let inventory = target.inventory();
    ctx.reply(format!("Inventory of {}:", target.name));
    for (kind, slots) in [
        ("hotbar", &inventory.hotbar),
        ("backpack", &inventory.backpack),
        ("character", &inventory.character),
        ("craftinggrid", &inventory.crafting),
        ("ground", &inventory.ground),
        ("mouse", &inventory.mouse),
    ] {
        let mut line = format!("  {kind}:");
        for (slot, stack) in slots.iter().enumerate() {
            if let Some(stack) = stack {
                line.push_str(&format!(
                    " [{}] {}x{}",
                    slot,
                    item_label(ctx.state, stack),
                    stack.stack_size.unwrap_or(0)
                ));
            }
        }
        if line.ends_with(':') {
            line.push_str(" empty");
        }
        ctx.reply(line);
    }
    let contents = session::backpack_contents(ctx.state, &inventory);
    if !contents.is_empty() {
        let mut line = String::from("  bag contents:");
        for (slot, stack) in contents {
            line.push_str(&format!(
                " [{}] {}x{}",
                slot,
                item_label(ctx.state, &stack),
                stack.stack_size.unwrap_or(0)
            ));
        }
        ctx.reply(line);
    }
}

fn cmd_station(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    if args.len() < 3 {
        ctx.reply("Usage: /station <x> <y> <z> [set <slot> <code> [count]|clear <slot>|ignite]");
        return;
    }
    let (Ok(x), Ok(y), Ok(z)) = (
        args[0].parse::<i32>(),
        args[1].parse::<i32>(),
        args[2].parse::<i32>(),
    ) else {
        ctx.error("Station coordinates must be three integers.");
        return;
    };
    let pos = (x, y, z);
    if ctx.state.stations.station(pos).is_none() {
        session::ensure_station_for_block(ctx.state, pos);
    }
    let Some(station) = ctx.state.stations.station(pos) else {
        ctx.error(format!("No station at {x}/{y}/{z}."));
        return;
    };
    let block_code = ctx
        .state
        .assets
        .as_deref()
        .and_then(|assets| {
            assets
                .block(crate::blocks::effective_block_id(ctx.state, pos))
                .and_then(|block| block.code.clone())
        })
        .unwrap_or_default();

    if let Some(action) = args.get(3).map(String::as_str) {
        match action {
            "set" => {
                let Some(slot) = args.get(4).and_then(|value| parse_i32(value)) else {
                    ctx.reply("Usage: /station <x> <y> <z> set <slot> <code> [count]");
                    return;
                };
                let Some(code) = args.get(5) else {
                    ctx.reply("Usage: /station <x> <y> <z> set <slot> <code> [count]");
                    return;
                };
                let count = args
                    .get(6)
                    .and_then(|value| parse_i32(value))
                    .unwrap_or(1)
                    .max(1);
                let (class, id) = if let Some(id) = find_item_id(ctx.state, code) {
                    (1, id)
                } else if let Some(id) = find_block_id(ctx.state, code) {
                    (0, id)
                } else {
                    ctx.error(format!("Unknown item or block code '{code}'."));
                    return;
                };
                let mut data = station.data();
                if slot < 0 || slot as usize >= data.inventory.len() {
                    ctx.error(format!("Station has no slot {slot}."));
                    return;
                }
                data.inventory[slot as usize] = Some(proto::ItemStack {
                    item_class: Some(class),
                    item_id: Some(id),
                    stack_size: Some(count),
                    attributes: None,
                });
                data.dirty = true;
                drop(data);
                session::broadcast_station(ctx.state, pos, None);
                ctx.reply(format!(
                    "Set station {x}/{y}/{z} slot {slot} to {code} x{count}."
                ));
            }
            "clear" => {
                let mut data = station.data();
                if let Some(slot) = args.get(4).and_then(|value| parse_i32(value)) {
                    if slot < 0 || slot as usize >= data.inventory.len() {
                        ctx.error(format!("Station has no slot {slot}."));
                        return;
                    }
                    data.inventory[slot as usize] = None;
                } else {
                    for slot in &mut data.inventory {
                        *slot = None;
                    }
                }
                data.dirty = true;
                drop(data);
                session::broadcast_station(ctx.state, pos, None);
                ctx.reply(format!("Cleared station {x}/{y}/{z} inventory."));
            }
            "ignite" => {
                if session::ignite_firepit(ctx.state, pos) {
                    ctx.reply(format!("Ignited firepit at {x}/{y}/{z}."));
                } else if session::ignite_forge(ctx.state, pos) {
                    ctx.reply(format!("Ignited forge at {x}/{y}/{z}."));
                } else {
                    ctx.error(format!("Could not ignite the station at {x}/{y}/{z}."));
                }
            }
            other => ctx.error(format!("Unknown /station action '{other}'.")),
        }
        return;
    }

    let data = station.data();
    ctx.reply(format!(
        "Station {x}/{y}/{z} kind={} block={block_code}",
        data.kind.as_str()
    ));
    for (slot, stack) in data.inventory.iter().enumerate() {
        if let Some(stack) = stack {
            ctx.reply(format!(
                "  [{slot}] {}x{}",
                item_label(ctx.state, stack),
                stack.stack_size.unwrap_or(0)
            ));
        }
    }
    if data.kind == crate::stations::StationKind::CharcoalPit {
        ctx.reply(format!(
            "  lit={} state={} starting_hours={:.2} finished_hours={:.2} now={:.2}",
            data.charcoal_pit_lit,
            data.charcoal_pit_state,
            data.charcoal_pit_starting_hours,
            data.charcoal_pit_finished_hours,
            ctx.state.world.total_seconds() as f64 / 3600.0
        ));
    }
    if data.kind == crate::stations::StationKind::Firepit {
        ctx.reply(format!(
            "  temp={:.1}/{:.1} max={} fuel={:.1}/{:.1} cook={:.1} ignite={} extinguished={:.2}",
            data.furnace_temperature,
            data.input_temperature,
            data.max_temperature,
            data.fuel_burn_time,
            data.max_fuel_burn_time,
            data.cooking_time,
            data.can_ignite_fuel,
            data.extinguished_hours
        ));
    }
    if data.kind == crate::stations::StationKind::Forge {
        ctx.reply(format!(
            "  burning={} partial_fuel={:.2} last_tick={:.2} extra_oxygen={:.2}",
            data.forge_burning,
            data.forge_partial_fuel,
            data.forge_last_tick_hours,
            data.forge_extra_oxygen
        ));
    }
    if data.kind == crate::stations::StationKind::Anvil {
        let hours = ctx.state.world.total_seconds() as f64 / 3600.0;
        let metal = data
            .anvil
            .voxels
            .iter()
            .filter(|voxel| **voxel == 1)
            .count();
        let slag = data
            .anvil
            .voxels
            .iter()
            .filter(|voxel| **voxel == 2)
            .count();
        ctx.reply(format!(
            "  tier={} recipe={} rotation={} metal={} slag={} work_item_temperature={:.1}",
            data.anvil.tier,
            data.anvil.selected_recipe_id,
            data.anvil.rotation,
            metal,
            slag,
            data.anvil
                .work_item
                .as_ref()
                .map(|stack| crate::heating::stack_temperature(stack, hours))
                .unwrap_or(0.0)
        ));
        if let Some(work_item) = &data.anvil.work_item {
            ctx.reply(format!(
                "  work_item={}x{}",
                item_label(ctx.state, work_item),
                work_item.stack_size.unwrap_or(0)
            ));
        }
    }
    if data.kind == crate::stations::StationKind::Mold {
        let hours = ctx.state.world.total_seconds() as f64 / 3600.0;
        let metal = data
            .molten_metal
            .as_ref()
            .map(|stack| {
                format!(
                    "{} temp={:.1}",
                    item_label(ctx.state, stack),
                    crate::heating::stack_temperature(stack, hours)
                )
            })
            .unwrap_or_else(|| "none".to_string());
        ctx.reply(format!(
            "  fill={}/{} shattered={} metal={metal}",
            data.fill_level, data.required_units, data.mold_shattered
        ));
    }
}

async fn cmd_player_inv(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("inventory") {
        return;
    }
    if args.len() < 3 {
        ctx.reply("Usage: /playerinv <player> <kind> <slot> [code] [count]");
        return;
    }
    let target = match target_player(ctx, Some(&args[0])) {
        Some(target) => target,
        None => return,
    };
    let kind = args[1].as_str();
    let Some(slot) = parse_i32(&args[2]) else {
        ctx.error("Inventory slot must be an integer.");
        return;
    };
    let stack = if let Some(code) = args.get(3) {
        let count = args
            .get(4)
            .and_then(|value| parse_i32(value))
            .unwrap_or(1)
            .max(1);
        let (class, id) = if let Some(id) = find_item_id(ctx.state, code) {
            (1, id)
        } else if let Some(id) = find_block_id(ctx.state, code) {
            (0, id)
        } else {
            ctx.error(format!("Unknown item or block code '{code}'."));
            return;
        };
        Some(proto::ItemStack {
            item_class: Some(class),
            item_id: Some(id),
            stack_size: Some(count),
            attributes: None,
        })
    } else {
        None
    };
    let changed = target.with_inventory(|inventory| {
        let Some(slots) = inventory.slots_mut(kind) else {
            return false;
        };
        if slot < 0 || slot as usize >= slots.len() {
            return false;
        }
        slots[slot as usize] = stack.clone();
        true
    });
    if !changed {
        ctx.error(format!("No slot {slot} in inventory '{kind}'."));
        return;
    }
    let _ = sync_inventory_kinds(&target.outbound, ctx.state, &target, &[kind]).await;
    match stack {
        Some(stack) => ctx.reply(format!(
            "Set {} {kind} slot {slot} to {}x{}.",
            target.name,
            item_label(ctx.state, &stack),
            stack.stack_size.unwrap_or(0)
        )),
        None => ctx.reply(format!("Cleared {} {kind} slot {slot}.", target.name)),
    }
}

fn cmd_setblock(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("build") {
        return;
    }
    let Some(code) = args.first() else {
        ctx.reply("Usage: /setblock <block-code> [x y z]");
        return;
    };
    // Air has id zero and is intentionally excluded from `find_block_id`
    // (which validates placeable blocks); allow it here so admins can remove
    // blocks and undo test/creative edits.
    let block_id = if code.eq_ignore_ascii_case("air") {
        Some(0)
    } else {
        find_block_id(ctx.state, code)
    };
    let Some(block_id) = block_id else {
        ctx.error(format!("Unknown block code '{code}'."));
        return;
    };
    let position = if args.len() >= 4 {
        match parse_coords(ctx, args, 1) {
            Ok(coords) => coords,
            Err(err) => {
                ctx.error(err);
                return;
            }
        }
    } else if args.len() > 1 {
        ctx.reply("Usage: /setblock <block-code> [x y z]");
        return;
    } else if let Some(position) = ctx.position() {
        (position.x.floor(), position.y.floor(), position.z.floor())
    } else {
        ctx.error("Console /setblock needs explicit coordinates.");
        return;
    };
    if !valid_world_position(ctx.state, position) {
        ctx.error(format!(
            "Position {:.1}/{:.1}/{:.1} is outside the world (0..{} 0..{} 0..{})",
            position.0,
            position.1,
            position.2,
            ctx.state.config.map_size_x,
            ctx.state.config.map_size_y,
            ctx.state.config.map_size_z
        ));
        return;
    }
    let pos = (
        position.0.floor() as i32,
        position.1.floor() as i32,
        position.2.floor() as i32,
    );
    for change in crate::blocks::place_block(ctx.state, pos, block_id) {
        ctx.state
            .worldsim
            .set_block(ctx.state, change.pos, change.id);
    }
    ctx.reply(format!("Set {} at {}/{}/{}.", code, pos.0, pos.1, pos.2));
}

const KNOWN_COLORS: &[(&str, u32)] = &[
    ("activeborder", 0xFFD4D0C8),
    ("activecaption", 0xFF0054E3),
    ("activecaptiontext", 0xFFFFFFFF),
    ("appworkspace", 0xFF808080),
    ("control", 0xFFECE9D8),
    ("controldark", 0xFFACA899),
    ("controldarkdark", 0xFF716F64),
    ("controllight", 0xFFF1EFE2),
    ("controllightlight", 0xFFFFFFFF),
    ("controltext", 0xFF000000),
    ("desktop", 0xFF004E98),
    ("graytext", 0xFFACA899),
    ("highlight", 0xFF316AC5),
    ("highlighttext", 0xFFFFFFFF),
    ("hottrack", 0xFF000080),
    ("inactiveborder", 0xFFD4D0C8),
    ("inactivecaption", 0xFF7A96DF),
    ("inactivecaptiontext", 0xFFD8E4F8),
    ("info", 0xFFFFFFE1),
    ("infotext", 0xFF000000),
    ("menu", 0xFFFFFFFF),
    ("menutext", 0xFF000000),
    ("scrollbar", 0xFFD4D0C8),
    ("window", 0xFFFFFFFF),
    ("windowframe", 0xFF000000),
    ("windowtext", 0xFF000000),
    ("transparent", 0x00FFFFFF),
    ("aliceblue", 0xFFF0F8FF),
    ("antiquewhite", 0xFFFAEBD7),
    ("aqua", 0xFF00FFFF),
    ("aquamarine", 0xFF7FFFD4),
    ("azure", 0xFFF0FFFF),
    ("beige", 0xFFF5F5DC),
    ("bisque", 0xFFFFE4C4),
    ("black", 0xFF000000),
    ("blanchedalmond", 0xFFFFEBCD),
    ("blue", 0xFF0000FF),
    ("blueviolet", 0xFF8A2BE2),
    ("brown", 0xFFA52A2A),
    ("burlywood", 0xFFDEB887),
    ("cadetblue", 0xFF5F9EA0),
    ("chartreuse", 0xFF7FFF00),
    ("chocolate", 0xFFD2691E),
    ("coral", 0xFFFF7F50),
    ("cornflowerblue", 0xFF6495ED),
    ("cornsilk", 0xFFFFF8DC),
    ("crimson", 0xFFDC143C),
    ("cyan", 0xFF00FFFF),
    ("darkblue", 0xFF00008B),
    ("darkcyan", 0xFF008B8B),
    ("darkgoldenrod", 0xFFB8860B),
    ("darkgray", 0xFFA9A9A9),
    ("darkgreen", 0xFF006400),
    ("darkkhaki", 0xFFBDB76B),
    ("darkmagenta", 0xFF8B008B),
    ("darkolivegreen", 0xFF556B2F),
    ("darkorange", 0xFFFF8C00),
    ("darkorchid", 0xFF9932CC),
    ("darkred", 0xFF8B0000),
    ("darksalmon", 0xFFE9967A),
    ("darkseagreen", 0xFF8FBC8F),
    ("darkslateblue", 0xFF483D8B),
    ("darkslategray", 0xFF2F4F4F),
    ("darkturquoise", 0xFF00CED1),
    ("darkviolet", 0xFF9400D3),
    ("deeppink", 0xFFFF1493),
    ("deepskyblue", 0xFF00BFFF),
    ("dimgray", 0xFF696969),
    ("dodgerblue", 0xFF1E90FF),
    ("firebrick", 0xFFB22222),
    ("floralwhite", 0xFFFFFAF0),
    ("forestgreen", 0xFF228B22),
    ("fuchsia", 0xFFFF00FF),
    ("gainsboro", 0xFFDCDCDC),
    ("ghostwhite", 0xFFF8F8FF),
    ("gold", 0xFFFFD700),
    ("goldenrod", 0xFFDAA520),
    ("gray", 0xFF808080),
    ("green", 0xFF008000),
    ("greenyellow", 0xFFADFF2F),
    ("honeydew", 0xFFF0FFF0),
    ("hotpink", 0xFFFF69B4),
    ("indianred", 0xFFCD5C5C),
    ("indigo", 0xFF4B0082),
    ("ivory", 0xFFFFFFF0),
    ("khaki", 0xFFF0E68C),
    ("lavender", 0xFFE6E6FA),
    ("lavenderblush", 0xFFFFF0F5),
    ("lawngreen", 0xFF7CFC00),
    ("lemonchiffon", 0xFFFFFACD),
    ("lightblue", 0xFFADD8E6),
    ("lightcoral", 0xFFF08080),
    ("lightcyan", 0xFFE0FFFF),
    ("lightgoldenrodyellow", 0xFFFAFAD2),
    ("lightgray", 0xFFD3D3D3),
    ("lightgreen", 0xFF90EE90),
    ("lightpink", 0xFFFFB6C1),
    ("lightsalmon", 0xFFFFA07A),
    ("lightseagreen", 0xFF20B2AA),
    ("lightskyblue", 0xFF87CEFA),
    ("lightslategray", 0xFF778899),
    ("lightsteelblue", 0xFFB0C4DE),
    ("lightyellow", 0xFFFFFFE0),
    ("lime", 0xFF00FF00),
    ("limegreen", 0xFF32CD32),
    ("linen", 0xFFFAF0E6),
    ("magenta", 0xFFFF00FF),
    ("maroon", 0xFF800000),
    ("mediumaquamarine", 0xFF66CDAA),
    ("mediumblue", 0xFF0000CD),
    ("mediumorchid", 0xFFBA55D3),
    ("mediumpurple", 0xFF9370DB),
    ("mediumseagreen", 0xFF3CB371),
    ("mediumslateblue", 0xFF7B68EE),
    ("mediumspringgreen", 0xFF00FA9A),
    ("mediumturquoise", 0xFF48D1CC),
    ("mediumvioletred", 0xFFC71585),
    ("midnightblue", 0xFF191970),
    ("mintcream", 0xFFF5FFFA),
    ("mistyrose", 0xFFFFE4E1),
    ("moccasin", 0xFFFFE4B5),
    ("navajowhite", 0xFFFFDEAD),
    ("navy", 0xFF000080),
    ("oldlace", 0xFFFDF5E6),
    ("olive", 0xFF808000),
    ("olivedrab", 0xFF6B8E23),
    ("orange", 0xFFFFA500),
    ("orangered", 0xFFFF4500),
    ("orchid", 0xFFDA70D6),
    ("palegoldenrod", 0xFFEEE8AA),
    ("palegreen", 0xFF98FB98),
    ("paleturquoise", 0xFFAFEEEE),
    ("palevioletred", 0xFFDB7093),
    ("papayawhip", 0xFFFFEFD5),
    ("peachpuff", 0xFFFFDAB9),
    ("peru", 0xFFCD853F),
    ("pink", 0xFFFFC0CB),
    ("plum", 0xFFDDA0DD),
    ("powderblue", 0xFFB0E0E6),
    ("purple", 0xFF800080),
    ("red", 0xFFFF0000),
    ("rosybrown", 0xFFBC8F8F),
    ("royalblue", 0xFF4169E1),
    ("saddlebrown", 0xFF8B4513),
    ("salmon", 0xFFFA8072),
    ("sandybrown", 0xFFF4A460),
    ("seagreen", 0xFF2E8B57),
    ("seashell", 0xFFFFF5EE),
    ("sienna", 0xFFA0522D),
    ("silver", 0xFFC0C0C0),
    ("skyblue", 0xFF87CEEB),
    ("slateblue", 0xFF6A5ACD),
    ("slategray", 0xFF708090),
    ("snow", 0xFFFFFAFA),
    ("springgreen", 0xFF00FF7F),
    ("steelblue", 0xFF4682B4),
    ("tan", 0xFFD2B48C),
    ("teal", 0xFF008080),
    ("thistle", 0xFFD8BFD8),
    ("tomato", 0xFFFF6347),
    ("turquoise", 0xFF40E0D0),
    ("violet", 0xFFEE82EE),
    ("wheat", 0xFFF5DEB3),
    ("white", 0xFFFFFFFF),
    ("whitesmoke", 0xFFF5F5F5),
    ("yellow", 0xFFFFFF00),
    ("yellowgreen", 0xFF9ACD32),
    ("buttonface", 0xFFF0F0F0),
    ("buttonhighlight", 0xFFFFFFFF),
    ("buttonshadow", 0xFFA0A0A0),
    ("gradientactivecaption", 0xFFB9D1EA),
    ("gradientinactivecaption", 0xFFD7E4F2),
    ("menubar", 0xFFF0F0F0),
    ("menuhighlight", 0xFF3399FF),
    ("rebeccapurple", 0xFF663399),
];

async fn cmd_waypoint(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("chat") {
        return;
    }
    if !ctx.state.config.allow_map {
        ctx.reply("Maps are disabled on this server");
        return;
    }
    let Some(player) = ctx.current_player() else {
        return;
    };
    let sub = args
        .first()
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    match sub.as_str() {
        "" | "help" => {
            ctx.reply("Syntax: /waypoint [add|addp|addat|addati|modify|remove|list|deathwp]");
        }
        "deathwp" => {
            if !ctx.state.config.allow_deathwaypointing {
                ctx.reply("Death waypointing is disabled on this server");
                return;
            }
            if let Some(value) = args.get(1) {
                let value = parse_bool_arg(value);
                ctx.state.world.set_death_waypointing(&player.uid, value);
                ctx.state.world.mark_dirty();
                ctx.reply(format!(
                    "Death waypoint now {}",
                    if value { "on" } else { "off" }
                ));
            } else {
                let value = ctx
                    .state
                    .world
                    .death_waypointing(&player.uid)
                    .unwrap_or(false);
                ctx.reply(format!(
                    "Death waypoint is {}",
                    if value { "on" } else { "off" }
                ));
            }
        }
        "add" | "addp" => {
            let Some(color) = args.get(1) else {
                ctx.reply("No text supplied. Syntax: /waypoint add [color] [title]");
                return;
            };
            let color = match parse_waypoint_color(color) {
                Ok(color) => color,
                Err(err) => {
                    ctx.error(err);
                    return;
                }
            };
            let title = message_from(&args[2..]);
            if title.trim().is_empty() {
                ctx.reply("No text supplied. Syntax: /waypoint add [color] [title]");
                return;
            }
            let position = player.position();
            let pinned = sub == "addp";
            add_waypoint(
                ctx,
                &player,
                (position.x, position.y, position.z),
                &title,
                color,
                "circle",
                pinned,
            );
        }
        "addat" | "addati" => {
            let (icon, start) = if sub == "addati" {
                let Some(icon) = args.get(1) else {
                    ctx.reply("Syntax: /waypoint addati icon x y z pinned color title");
                    return;
                };
                (icon.as_str(), 2)
            } else {
                ("circle", 1)
            };
            let (position, consumed) = match parse_waypoint_position(ctx, args, start) {
                Ok(value) => value,
                Err(err) => {
                    ctx.error(err);
                    return;
                }
            };
            let pinned_index = start + consumed;
            let Some(pinned) = args.get(pinned_index) else {
                ctx.reply(if sub == "addati" {
                    "Syntax: /waypoint addati icon x y z pinned color title"
                } else {
                    "Syntax: /waypoint addat x y z pinned color title"
                });
                return;
            };
            let Some(color) = args.get(pinned_index + 1) else {
                ctx.reply("Not a color");
                return;
            };
            let color = match parse_waypoint_color(color) {
                Ok(color) => color,
                Err(err) => {
                    ctx.error(err);
                    return;
                }
            };
            let title = message_from(&args[pinned_index + 2..]);
            if title.trim().is_empty() {
                ctx.reply(
                    "No text supplied. Syntax: /waypoint addati icon x y z pinned color title",
                );
                return;
            }
            add_waypoint(
                ctx,
                &player,
                position,
                &title,
                color,
                icon,
                parse_bool_arg(pinned),
            );
        }
        "modify" => {
            let Some(index) = args.get(1).and_then(|value| value.parse::<i32>().ok()) else {
                ctx.reply("Usage: /waypoint modify <id> <color> <icon> <pinned> <title>");
                return;
            };
            if index < 0 {
                let count = ctx.state.world.waypoints_owned_count(&player.uid) as i32;
                ctx.reply(format!(
                    "Not a valid index. Use a value from 0 to {}",
                    count - 1
                ));
                return;
            }
            let Some(color) = args.get(2) else {
                ctx.reply("Not a color");
                return;
            };
            let color = match parse_waypoint_color(color) {
                Ok(color) => color,
                Err(err) => {
                    ctx.error(err);
                    return;
                }
            };
            let Some(icon) = args.get(3) else {
                ctx.reply("Usage: /waypoint modify <id> <color> <icon> <pinned> <title>");
                return;
            };
            let Some(pinned) = args.get(4) else {
                ctx.reply("Usage: /waypoint modify <id> <color> <icon> <pinned> <title>");
                return;
            };
            let title = message_from(&args[5..]);
            if title.trim().is_empty() {
                ctx.reply("No text supplied. Syntax: /waypoint add [color] [title]");
                return;
            }
            let modified =
                ctx.state
                    .world
                    .modify_waypoint_owned(&player.uid, index as usize, |waypoint| {
                        waypoint.color = color | (-16777216);
                        waypoint.title = title.clone();
                        waypoint.pinned = parse_bool_arg(pinned);
                        waypoint.icon = icon.clone();
                    });
            if !modified {
                let count = ctx.state.world.waypoints_owned_count(&player.uid) as i32;
                ctx.reply(format!(
                    "Not a valid index. Use a value from 0 to {}",
                    count - 1
                ));
                return;
            }
            ctx.state.world.mark_dirty();
            crate::waypoints::resend(ctx.state, &player);
            ctx.reply(format!("Ok, waypoint nr. {index} modified"));
        }
        "remove" => {
            let Some(index) = args.get(1).and_then(|value| value.parse::<i32>().ok()) else {
                ctx.reply("Usage: /waypoint remove <id>");
                return;
            };
            let count = ctx.state.world.waypoints_owned_count(&player.uid);
            if count == 0 {
                ctx.reply("You have no waypoints to delete");
                return;
            }
            if index < 0 || index as usize >= count {
                ctx.reply(format!(
                    "Invalid waypoint number, valid ones are 0..{}",
                    count - 1
                ));
                return;
            }
            ctx.state
                .world
                .remove_waypoint_owned(&player.uid, index as usize);
            ctx.state.world.mark_dirty();
            crate::waypoints::resend(ctx.state, &player);
            ctx.reply("Ok, deleted waypoint.");
        }
        "list" => {
            let detailed = args.get(1).is_some_and(|value| {
                value.eq_ignore_ascii_case("details") || value.eq_ignore_ascii_case("d")
            });
            let waypoints = ctx.state.world.waypoints_owned(&player.uid);
            if waypoints.is_empty() {
                ctx.reply("You have no waypoints");
                return;
            }
            let spawn_x = ctx.state.config.spawn_x as f64;
            let spawn_z = ctx.state.config.spawn_z as f64;
            let mut lines = Vec::with_capacity(waypoints.len() + 1);
            lines.push("Your waypoints:".to_string());
            for (index, waypoint) in waypoints.iter().enumerate() {
                let x = (waypoint.position.x - spawn_x) as i32;
                let y = waypoint.position.y as i32;
                let z = (waypoint.position.z - spawn_z) as i32;
                if detailed {
                    lines.push(format!(
                        "{index}: {} at {x}/{y}/{z} {} {}",
                        waypoint.title,
                        color_hex(waypoint.color),
                        waypoint.icon
                    ));
                } else {
                    lines.push(format!("{index}: {} at {x}/{y}/{z}", waypoint.title));
                }
            }
            ctx.reply(lines.join("\n"));
        }
        other => ctx.error(format!("Unknown waypoint subcommand '{other}'.")),
    }
}

fn add_waypoint(
    ctx: &mut Ctx<'_>,
    player: &PlayerHandle,
    position: (f64, f64, f64),
    title: &str,
    color: i32,
    icon: &str,
    pinned: bool,
) {
    let mut waypoint = crate::waypoints::Waypoint::new(&player.uid, position, title, color);
    waypoint.icon = icon.to_string();
    waypoint.pinned = pinned;
    let index = ctx.state.world.add_waypoint(waypoint);
    ctx.state.world.mark_dirty();
    crate::waypoints::resend(ctx.state, player);
    ctx.reply(format!("Ok, waypoint nr. {index} added"));
}

fn parse_waypoint_position(
    ctx: &Ctx<'_>,
    args: &[String],
    start: usize,
) -> Result<((f64, f64, f64), usize), String> {
    if let Some(token) = args.get(start) {
        if token == "s[]" || token == "s" {
            let position = ctx.position().ok_or("This command needs a player.")?;
            return Ok(((position.x, position.y, position.z), 1));
        }
        if let Some(player) = find_player(ctx.state, token) {
            let position = player.position();
            return Ok(((position.x, position.y, position.z), 1));
        }
    }
    let (x, y, z) = parse_coords(ctx, args, start)?;
    Ok(((x, y, z), 3))
}

fn parse_bool_arg(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "1" | "yes" | "true" | "on"
    )
}

fn parse_waypoint_color(value: &str) -> Result<i32, String> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#') {
        if (1..=8).contains(&hex.len()) && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            let argb = u32::from_str_radix(hex, 16)
                .map_err(|_| "Not a valid color. Use a hex value (e.g. #FF00FF) or a known .net color (e.g. red)".to_string())?;
            return Ok((argb | 0xFF00_0000) as i32);
        }
        return Err(
            "Not a valid color. Use a hex value (e.g. #FF00FF) or a known .net color (e.g. red)"
                .to_string(),
        );
    }
    Ok((known_color(value).unwrap_or(0) | 0xFF00_0000) as i32)
}

fn color_hex(color: i32) -> String {
    let value = color as u32;
    format!(
        "#{:02X}{:02X}{:02X}",
        (value >> 16) & 0xFF,
        (value >> 8) & 0xFF,
        value & 0xFF
    )
}

fn known_color(value: &str) -> Option<u32> {
    let lower = value.to_ascii_lowercase();
    KNOWN_COLORS
        .iter()
        .find_map(|(name, argb)| (*name == lower).then_some(*argb))
}

async fn cmd_tpwp(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("tp") {
        return;
    }
    let Some(player) = ctx.current_player() else {
        return;
    };
    let name = message_from(args).to_lowercase();
    if name.is_empty() {
        ctx.reply("Usage: /tpwp <name>");
        return;
    }
    let found = ctx
        .state
        .world
        .waypoints_owned(&player.uid)
        .into_iter()
        .find(|waypoint| waypoint.title.to_lowercase().starts_with(&name));
    let Some(waypoint) = found else {
        ctx.reply("No such waypoint found");
        return;
    };
    let current = player.position();
    teleport_player(
        ctx.state,
        &player,
        Position {
            x: waypoint.position.x,
            y: waypoint.position.y,
            z: waypoint.position.z,
            yaw: current.yaw,
            pitch: current.pitch,
        },
    );
    ctx.reply(format!("Ok teleported you to waypoint {}.", waypoint.title));
}

fn cmd_ipblock(ctx: &mut Ctx<'_>, args: &[String]) {
    match args.first().map(|value| value.as_str()) {
        Some("list") => {
            let mut blocked = ctx.state.login_flood.list_blocked();
            if blocked.is_empty() {
                ctx.reply("The temporary IP block list is empty.");
            } else {
                blocked.sort();
                ctx.reply(format!(
                    "Temporary IP block list ({}):\n{}",
                    blocked.len(),
                    blocked.join("\n")
                ));
            }
        }
        Some("clear") => {
            let count = ctx.state.login_flood.clear_blocked();
            ctx.reply(format!("Cleared {count} IPs from the block list."));
        }
        _ => ctx.error("Usage: /ipblock <list|clear>"),
    }
}

fn cmd_upnp(ctx: &mut Ctx<'_>, args: &[String]) {
    let arg = args
        .first()
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match arg.as_str() {
        "" | "status" => ctx.reply(ctx.state.upnp.status()),
        "on" | "true" | "1" => {
            ctx.state.upnp.start();
            ctx.reply("Upnp mode now on");
        }
        "off" | "false" | "0" => {
            ctx.state.upnp.stop();
            ctx.reply("Upnp mode now off");
        }
        _ => ctx.error("Usage: /upnp [on|off]"),
    }
}

fn cmd_sleep(ctx: &mut Ctx<'_>) {
    let Some(player) = ctx.current_player() else {
        ctx.error("Sleep needs a player.");
        return;
    };
    if !player.alive.load(Ordering::Acquire) {
        ctx.error("You cannot sleep while dead.");
        return;
    }
    let total = ctx.state.world.total_seconds();
    let day = 86_400i64;
    let time_of_day = total.rem_euclid(day);
    if !(time_of_day >= 20 * 3600 || time_of_day < 6 * 3600) {
        ctx.reply("You can only sleep at night.");
        return;
    }
    let morning = total.div_euclid(day) * day + day + 6 * 3600;
    ctx.state
        .world
        .set_time(morning, ctx.state.world.total_seconds_start());
    let packet = packets::calendar_update(
        ctx.state.world.total_seconds(),
        ctx.state.world.total_seconds_start(),
    );
    ctx.state.world.broadcast(&packet, None);
    ctx.reply("You sleep until morning.");
}

fn pending_or_error(ctx: &mut Ctx<'_>, uid: &str) -> Option<crate::claims::PendingClaim> {
    match ctx.state.claims.get(uid) {
        Some(pending) => Some(pending),
        None => {
            ctx.error("No current claim. Use /land new or /land load <id>.");
            None
        }
    }
}

fn claim_bounds(
    pending: &crate::claims::PendingClaim,
) -> Option<((i32, i32, i32), (i32, i32, i32))> {
    Some((pending.start?, pending.end?))
}

fn claim_volume_would_exceed(
    state: &session::ServerState,
    pending: &crate::claims::PendingClaim,
    extra: i64,
) -> bool {
    pending.claim.volume() + extra > state.config.land_claim_allowance
}

fn area_valid(state: &session::ServerState, area: &crate::claims::Cuboid) -> bool {
    let min = state.config.land_claim_min_size.max(1);
    // `Cuboidi.SizeX/Y/Z`: the end corner is exclusive.
    area.x2 - area.x1 >= min && area.y2 - area.y1 >= min && area.z2 - area.z1 >= min
}

fn group_arg(args: &[String], index: usize) -> Option<String> {
    args.get(index)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn resolve_group(
    state: &session::ServerState,
    player: &PlayerHandle,
    name: Option<&str>,
) -> Option<crate::groups::GroupData> {
    match name {
        Some(name) => state.groups.group_by_name(name),
        None => state.groups.groups_for(&player.uid).into_iter().next(),
    }
}

fn group_level(state: &session::ServerState, group: &crate::groups::GroupData, uid: &str) -> i32 {
    state.groups.membership(group.uid, uid)
}

fn cmd_group(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlplayergroups") {
        return;
    }
    let Some(player) = ctx.current_player() else {
        return;
    };
    let sub = args
        .first()
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_else(|| "list".to_string());
    match sub.as_str() {
        "create" => {
            if !ctx.require("manageplayergroups") {
                return;
            }
            let Some(name) = group_arg(args, 1) else {
                ctx.error("Usage: /group create <name>");
                return;
            };
            match ctx.state.groups.create(&name, &player.uid, &player.name) {
                Ok(group) => {
                    crate::groups::send_groups(ctx.state, &player);
                    crate::groups::send_goto_group(ctx.state, &player, group.uid);
                    ctx.reply(format!("Created group '{}'.", group.name));
                }
                Err(err) => ctx.error(err),
            }
        }
        "list" => {
            let groups = ctx.state.groups.groups_for(&player.uid);
            if groups.is_empty() {
                ctx.reply("You are not in any player groups.");
            } else {
                let names: Vec<String> = groups
                    .iter()
                    .map(|group| format!("{} (#{})", group.name, group.uid))
                    .collect();
                ctx.reply(format!(
                    "You are in the following groups: {}",
                    names.join(", ")
                ));
            }
        }
        "info" => {
            let Some(group) = resolve_group(ctx.state, &player, group_arg(args, 1).as_deref())
            else {
                ctx.error("No such group exists.");
                return;
            };
            let members: Vec<String> = group
                .members
                .iter()
                .map(|member| {
                    let level = match member.level {
                        3 => "owner",
                        2 => "op",
                        _ => "member",
                    };
                    format!("{} ({level})", member.name)
                })
                .collect();
            ctx.reply(format!(
                "Group '{}' (#{}) | owner {} | join policy {} | members: {}",
                group.name,
                group.uid,
                group.owner_uid,
                group.join_policy,
                members.join(", ")
            ));
        }
        "invite" => {
            let Some(group) = resolve_group(ctx.state, &player, group_arg(args, 1).as_deref())
            else {
                ctx.error("Usage: /group invite <group> <player>");
                return;
            };
            if group_level(ctx.state, &group, &player.uid) < crate::groups::MEMBERSHIP_OP {
                ctx.error("Only group owners and operators can invite players.");
                return;
            }
            let Some(target_name) = group_arg(args, 2) else {
                ctx.error("Usage: /group invite <group> <player>");
                return;
            };
            let Some(target) = find_player(ctx.state, &target_name) else {
                ctx.error(format!("Player '{target_name}' is not online."));
                return;
            };
            if !ctx.state.groups.accepts_invites(&target.uid) {
                ctx.error(format!("{} does not accept group invites.", target.name));
                return;
            }
            ctx.state.groups.invite(&target.uid, group.uid);
            send_chat(
                ctx.state,
                &target,
                &format!(
                    "{} invited you to group '{}'. Use /group acceptinvite {} to join.",
                    player.name, group.name, group.name
                ),
                4,
            );
            ctx.reply(format!(
                "Invited {} to group '{}'.",
                target.name, group.name
            ));
        }
        "acceptinvite" | "ai" => {
            let Some(name) = group_arg(args, 1) else {
                ctx.error("Usage: /group acceptinvite <group>");
                return;
            };
            let Some(group) = ctx.state.groups.group_by_name(&name) else {
                ctx.error("No such group exists.");
                return;
            };
            if !ctx.state.groups.take_invite(&player.uid, group.uid) {
                ctx.error("You do not have an invitation for that group.");
                return;
            }
            if ctx
                .state
                .groups
                .add_member(
                    group.uid,
                    &player.uid,
                    &player.name,
                    crate::groups::MEMBERSHIP_MEMBER,
                )
                .is_err()
            {
                ctx.error("Could not join the group.");
                return;
            }
            crate::groups::send_groups(ctx.state, &player);
            crate::groups::send_goto_group(ctx.state, &player, group.uid);
            crate::groups::sync_group(ctx.state, group.uid);
            ctx.reply(format!("Joined group '{}'.", group.name));
        }
        "join" => {
            let Some(name) = group_arg(args, 1) else {
                ctx.error("Usage: /group join <group>");
                return;
            };
            let Some(group) = ctx.state.groups.group_by_name(&name) else {
                ctx.error("No such group exists.");
                return;
            };
            if group.join_policy != "everyone" {
                ctx.error("This group is invite-only.");
                return;
            }
            if ctx
                .state
                .groups
                .add_member(
                    group.uid,
                    &player.uid,
                    &player.name,
                    crate::groups::MEMBERSHIP_MEMBER,
                )
                .is_err()
            {
                ctx.error("Could not join the group.");
                return;
            }
            crate::groups::send_groups(ctx.state, &player);
            crate::groups::send_goto_group(ctx.state, &player, group.uid);
            crate::groups::sync_group(ctx.state, group.uid);
            ctx.reply(format!("Joined group '{}'.", group.name));
        }
        "leave" => {
            let Some(group) = resolve_group(ctx.state, &player, group_arg(args, 1).as_deref())
            else {
                ctx.error("You are not in a group.");
                return;
            };
            let members = group.members.clone();
            if ctx
                .state
                .groups
                .remove_member(group.uid, &player.uid)
                .is_err()
            {
                ctx.error("Could not leave the group.");
                return;
            }
            crate::groups::send_groups(ctx.state, &player);
            crate::groups::sync_group(ctx.state, group.uid);
            for member in members {
                if member.uid != player.uid {
                    if let Some(target) = ctx
                        .state
                        .world
                        .players()
                        .into_iter()
                        .find(|candidate| candidate.uid == member.uid)
                    {
                        send_chat(
                            ctx.state,
                            &target,
                            &format!("{} left group '{}'.", player.name, group.name),
                            4,
                        );
                    }
                }
            }
            ctx.reply(format!("You left group '{}'.", group.name));
        }
        "kick" => {
            let Some(group) = resolve_group(ctx.state, &player, group_arg(args, 1).as_deref())
            else {
                ctx.error("Usage: /group kick <group> <player>");
                return;
            };
            let sender_level = group_level(ctx.state, &group, &player.uid);
            let Some(target_name) = group_arg(args, 2) else {
                ctx.error("Usage: /group kick <group> <player>");
                return;
            };
            let Some(target) = find_player(ctx.state, &target_name) else {
                ctx.error(format!("Player '{target_name}' is not online."));
                return;
            };
            let target_level = group_level(ctx.state, &group, &target.uid);
            if sender_level < crate::groups::MEMBERSHIP_OP
                || target_level >= sender_level
                || target_level == crate::groups::MEMBERSHIP_OWNER
            {
                ctx.error("You do not have permission to kick that player.");
                return;
            }
            if ctx
                .state
                .groups
                .remove_member(group.uid, &target.uid)
                .is_err()
            {
                ctx.error("Could not kick that player.");
                return;
            }
            crate::groups::send_groups(ctx.state, &target);
            crate::groups::sync_group(ctx.state, group.uid);
            send_chat(
                ctx.state,
                &target,
                &format!("You were kicked from group '{}'.", group.name),
                4,
            );
            ctx.reply(format!(
                "Kicked {} from group '{}'.",
                target.name, group.name
            ));
        }
        "op" | "deop" => {
            let level = if sub == "op" {
                crate::groups::MEMBERSHIP_OP
            } else {
                crate::groups::MEMBERSHIP_MEMBER
            };
            let Some(group) = resolve_group(ctx.state, &player, group_arg(args, 1).as_deref())
            else {
                ctx.error("Usage: /group op|deop <group> <player>");
                return;
            };
            if group_level(ctx.state, &group, &player.uid) != crate::groups::MEMBERSHIP_OWNER {
                ctx.error("Only the group owner can change operator status.");
                return;
            }
            let Some(target_name) = args.get(2) else {
                ctx.error("Usage: /group op|deop <group> <player>");
                return;
            };
            let Some(target) = find_player(ctx.state, target_name) else {
                ctx.error(format!("Player '{}' is not online.", target_name));
                return;
            };
            if ctx
                .state
                .groups
                .set_level(group.uid, &target.uid, level)
                .is_err()
            {
                ctx.error("Could not update that member.");
                return;
            }
            crate::groups::sync_group(ctx.state, group.uid);
            ctx.reply(format!(
                "{} is now {} in group '{}'.",
                target.name,
                if level == crate::groups::MEMBERSHIP_OP {
                    "an operator"
                } else {
                    "a member"
                },
                group.name
            ));
        }
        "rename" => {
            let Some(group) = resolve_group(ctx.state, &player, group_arg(args, 1).as_deref())
            else {
                ctx.error("Usage: /group rename <group> <new name>");
                return;
            };
            if group_level(ctx.state, &group, &player.uid) != crate::groups::MEMBERSHIP_OWNER {
                ctx.error("Only the group owner can rename it.");
                return;
            }
            let Some(new_name) = group_arg(args, 2) else {
                ctx.error("Usage: /group rename <group> <new name>");
                return;
            };
            match ctx.state.groups.rename(group.uid, &new_name) {
                Ok(()) => {
                    crate::groups::sync_group(ctx.state, group.uid);
                    ctx.reply(format!("Renamed group '{}' to '{}'.", group.name, new_name));
                }
                Err(err) => ctx.error(err),
            }
        }
        "joinpolicy" => {
            let Some(group) = resolve_group(ctx.state, &player, group_arg(args, 1).as_deref())
            else {
                ctx.error("Usage: /group joinpolicy <group> <inviteonly|everyone>");
                return;
            };
            if group_level(ctx.state, &group, &player.uid) != crate::groups::MEMBERSHIP_OWNER {
                ctx.error("Only the group owner can change the join policy.");
                return;
            }
            let Some(policy) = group_arg(args, 2) else {
                ctx.error("Usage: /group joinpolicy <group> <inviteonly|everyone>");
                return;
            };
            match ctx.state.groups.set_join_policy(group.uid, &policy) {
                Ok(()) => {
                    crate::groups::sync_group(ctx.state, group.uid);
                    ctx.reply(format!(
                        "Group '{}' join policy is now {}.",
                        group.name, policy
                    ));
                }
                Err(err) => ctx.error(err),
            }
        }
        "disband" => {
            let Some(group) = resolve_group(ctx.state, &player, group_arg(args, 1).as_deref())
            else {
                ctx.error("Usage: /group disband <group>");
                return;
            };
            if group_level(ctx.state, &group, &player.uid) != crate::groups::MEMBERSHIP_OWNER {
                ctx.error("Only the group owner can disband it.");
                return;
            }
            ctx.state
                .groups
                .request_disband(player.client_id, group.uid);
            ctx.reply(format!(
                "Really disband group '{}'? Type /group confirmdisband {} to confirm.",
                group.name, group.name
            ));
        }
        "confirmdisband" => {
            let Some(group) = resolve_group(ctx.state, &player, group_arg(args, 1).as_deref())
            else {
                ctx.error("Usage: /group confirmdisband <group>");
                return;
            };
            if group_level(ctx.state, &group, &player.uid) != crate::groups::MEMBERSHIP_OWNER {
                ctx.error("Only the group owner can disband it.");
                return;
            }
            if !ctx
                .state
                .groups
                .take_disband_request(player.client_id, group.uid)
            {
                ctx.error("Type /group disband <group> first.");
                return;
            }
            ctx.state.groups.disband(group.uid);
            for member in ctx.state.world.players() {
                crate::groups::send_groups(ctx.state, &member);
            }
            ctx.reply(format!("Disbanded group '{}'.", group.name));
        }
        "addplayer" => {
            if !ctx.require("manageotherplayergroups") {
                return;
            }
            let Some(group) = resolve_group(ctx.state, &player, group_arg(args, 1).as_deref())
            else {
                ctx.error("Usage: /group addplayer <group> <player> <0..3>");
                return;
            };
            let (Some(target_name), Some(access)) = (group_arg(args, 2), args.get(3)) else {
                ctx.error("Usage: /group addplayer <group> <player> <0..3>");
                return;
            };
            let Some(level) = access.parse::<i32>().ok() else {
                ctx.error("Access must be 0..3.");
                return;
            };
            if level == 0 {
                let _ = ctx
                    .state
                    .groups
                    .remove_member(group.uid, target_name.as_str());
                crate::groups::sync_group(ctx.state, group.uid);
                ctx.reply("Removed player from the group.");
                return;
            }
            let Some(target) = find_player(ctx.state, &target_name) else {
                ctx.error(format!("Player '{target_name}' is not online."));
                return;
            };
            if ctx
                .state
                .groups
                .add_member(group.uid, &target.uid, &target.name, level)
                .is_err()
            {
                ctx.error("Could not add that player.");
                return;
            }
            crate::groups::send_groups(ctx.state, &target);
            crate::groups::sync_group(ctx.state, group.uid);
            ctx.reply(format!("Added {} to group '{}'.", target.name, group.name));
        }
        "removeplayer" => {
            if !ctx.require("manageotherplayergroups") {
                return;
            }
            let Some(group) = resolve_group(ctx.state, &player, group_arg(args, 1).as_deref())
            else {
                ctx.error("Usage: /group removeplayer <group> <player>");
                return;
            };
            let Some(target_name) = group_arg(args, 2) else {
                ctx.error("Usage: /group removeplayer <group> <player>");
                return;
            };
            if ctx
                .state
                .groups
                .remove_member(group.uid, &target_name)
                .is_err()
            {
                ctx.error("Could not remove that player.");
                return;
            }
            crate::groups::sync_group(ctx.state, group.uid);
            ctx.reply(format!(
                "Removed {} from group '{}'.",
                target_name, group.name
            ));
        }
        other => ctx.error(format!(
            "Unknown group command '{other}'. Try /help for the group subcommands."
        )),
    }
}

fn cmd_group_invite(ctx: &mut Ctx<'_>, args: &[String]) {
    let Some(player) = ctx.current_player() else {
        return;
    };
    if !ctx.require("chat") {
        return;
    }
    let Some(value) = args.first() else {
        ctx.error("Usage: /groupinvite <true|false>");
        return;
    };
    let Some(enabled) = parse_bool(value) else {
        ctx.error("Usage: /groupinvite <true|false>");
        return;
    };
    ctx.state.groups.set_no_invites(&player.uid, !enabled);
    ctx.reply(if enabled {
        "Group invites are enabled."
    } else {
        "Group invites are disabled."
    });
}

fn cmd_land(ctx: &mut Ctx<'_>, rest: &[String]) {
    if !ctx.state.config.land_claims {
        ctx.reply("Land claiming has been disabled by world configuration.");
        return;
    }
    let Some(player) = ctx.current_player() else {
        ctx.error("Land commands need a player.");
        return;
    };
    let mut args = rest;
    if args
        .first()
        .is_some_and(|value| value.eq_ignore_ascii_case("claim"))
    {
        args = &args[1..];
    }
    let sub = args
        .first()
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_else(|| "info".to_string());
    let pos = {
        let position = player.position();
        (
            position.x.floor() as i32,
            position.y.floor() as i32,
            position.z.floor() as i32,
        )
    };
    match sub.as_str() {
        "info" => {
            let claims = ctx.state.world.claims_at(pos);
            if claims.is_empty() {
                ctx.reply("This position is not inside a land claim.");
                return;
            }
            for (index, claim) in claims.iter().enumerate() {
                let access = if claim.owner_uid == player.uid {
                    "owner"
                } else if crate::claims::can_access(
                    std::slice::from_ref(claim),
                    &player,
                    &ctx.state
                        .groups
                        .groups_for(&player.uid)
                        .iter()
                        .map(|group| group.uid)
                        .collect::<Vec<_>>(),
                    pos,
                    crate::claims::BUILD_OR_BREAK,
                ) {
                    "build/use"
                } else {
                    "no access"
                };
                ctx.reply(format!(
                    "Claim {}: owner {} | protection {} | {} area(s) | access: {}",
                    index,
                    claim.owner_name,
                    claim.protection_level,
                    claim.areas.len(),
                    access
                ));
            }
        }
        "list" => {
            let owned = crate::claims::owned_claims(ctx.state, &player.uid);
            if owned.is_empty() {
                ctx.reply("You have no land claims.");
                return;
            }
            for (index, (_, claim)) in owned.iter().enumerate() {
                ctx.reply(format!(
                    "Claim {}: '{}' | {} area(s) | {} m³ | protection {} | {}",
                    index,
                    claim.description,
                    claim.areas.len(),
                    claim.volume(),
                    claim.protection_level,
                    if claim.allow_use_everyone {
                        "use: everyone"
                    } else {
                        "use: owner"
                    }
                ));
            }
        }
        "new" => {
            if !ctx.require("claimland") {
                return;
            }
            if crate::claims::claim_count(ctx.state, &player.uid)
                >= ctx.state.config.land_claim_max_areas
            {
                ctx.error(format!(
                    "You can't have more than {} separate claims.",
                    ctx.state.config.land_claim_max_areas
                ));
                return;
            }
            let pending = ctx.state.claims.begin(&player);
            let _ = pending;
            ctx.reply("New claim started. Use /land start, /land end, /land add, then /land save [description].");
        }
        "start" => {
            let Some(mut pending) = pending_or_error(ctx, &player.uid) else {
                return;
            };
            pending.start = Some(pos);
            pending.end = Some(pos);
            ctx.state.claims.put(&player.uid, pending);
            ctx.reply(format!(
                "Claim area start set to {}/{}/{}.",
                pos.0, pos.1, pos.2
            ));
        }
        "end" => {
            let Some(mut pending) = pending_or_error(ctx, &player.uid) else {
                return;
            };
            pending.end = Some(pos);
            ctx.state.claims.put(&player.uid, pending);
            ctx.reply(format!(
                "Claim area end set to {}/{}/{}.",
                pos.0, pos.1, pos.2
            ));
        }
        "add" | "area" => {
            let Some(mut pending) = pending_or_error(ctx, &player.uid) else {
                return;
            };
            let Some((start, end)) = claim_bounds(&pending) else {
                ctx.error("Use /land start and /land end first.");
                return;
            };
            let area = crate::claims::Cuboid::new(start, end);
            if !area_valid(ctx.state, &area) {
                ctx.error(format!(
                    "Area is too small; each edge must be at least {} blocks.",
                    ctx.state.config.land_claim_min_size.max(1)
                ));
                return;
            }
            if claim_volume_would_exceed(ctx.state, &pending, area.volume()) {
                ctx.error(format!(
                    "Adding this area would exceed your allowance of {} m³.",
                    ctx.state.config.land_claim_allowance
                ));
                return;
            }
            pending.claim.areas.push(area);
            pending.start = None;
            pending.end = None;
            ctx.state.claims.put(&player.uid, pending);
            ctx.reply("Area added to the claim. Use /land add for more, or /land save.");
        }
        "save" | "commit" => {
            let Some(mut pending) = pending_or_error(ctx, &player.uid) else {
                return;
            };
            if pending.claim.areas.is_empty() {
                if let Some((start, end)) = claim_bounds(&pending) {
                    let area = crate::claims::Cuboid::new(start, end);
                    if !area_valid(ctx.state, &area) {
                        ctx.error("The selected area is too small.");
                        return;
                    }
                    pending.claim.areas.push(area);
                }
            }
            if pending.claim.areas.is_empty() {
                ctx.error("The claim has no areas. Use /land start, /land end and /land add.");
                return;
            }
            if pending.is_new
                && crate::claims::claim_count(ctx.state, &player.uid)
                    >= ctx.state.config.land_claim_max_areas
            {
                ctx.error(format!(
                    "You can't have more than {} separate claims.",
                    ctx.state.config.land_claim_max_areas
                ));
                return;
            }
            if pending.claim.volume() > ctx.state.config.land_claim_allowance {
                ctx.error(format!(
                    "Claim size {} m³ exceeds your allowance of {} m³.",
                    pending.claim.volume(),
                    ctx.state.config.land_claim_allowance
                ));
                return;
            }
            if !args[1..].is_empty() {
                pending.claim.description = args[1..].join(" ");
            }
            pending.claim.owner_uid = player.uid.clone();
            pending.claim.owner_name = player.name.clone();
            if pending.is_new || pending.original_index.is_none() {
                ctx.state.world.add_claim(pending.claim);
            } else if !ctx
                .state
                .world
                .update_claim(pending.original_index.unwrap(), pending.claim)
            {
                ctx.error("The claim no longer exists.");
                return;
            }
            ctx.state.claims.remove(&player.uid);
            crate::claims::broadcast_packet(ctx.state);
            ctx.reply("Land claim saved.");
        }
        "cancel" => {
            if ctx.state.claims.remove(&player.uid).is_some() {
                ctx.reply("Pending claim discarded.");
            } else {
                ctx.reply("There was no pending claim.");
            }
        }
        "load" => {
            let Some(index) = args.get(1).and_then(|value| value.parse::<usize>().ok()) else {
                ctx.error("Usage: /land load <claim id>");
                return;
            };
            let owned = crate::claims::owned_claims(ctx.state, &player.uid);
            let Some((global_index, claim)) = owned.get(index) else {
                ctx.error("No claim with that id.");
                return;
            };
            let pending = crate::claims::PendingClaim {
                claim: claim.clone(),
                start: None,
                end: None,
                is_new: false,
                original_index: Some(*global_index),
            };
            // Keep the loaded claim's metadata and areas; the user can add
            // more areas or modify the selection before saving.
            ctx.state.claims.put(&player.uid, pending);
            ctx.reply("Claim loaded. Use /land start, /land end and /land add, then /land save.");
        }
        "free" | "unclaim" => {
            let Some(index) = args.get(1).and_then(|value| value.parse::<usize>().ok()) else {
                ctx.error("Usage: /land free <claim id>");
                return;
            };
            let owned = crate::claims::owned_claims(ctx.state, &player.uid);
            let Some((global_index, _)) = owned.get(index) else {
                ctx.error("No claim with that id.");
                return;
            };
            ctx.state.world.remove_claim(*global_index);
            crate::claims::broadcast_packet(ctx.state);
            ctx.reply("Claim removed.");
        }
        "grant" => {
            let Some(mut pending) = pending_or_error(ctx, &player.uid) else {
                return;
            };
            let Some(target_name) = args.get(1) else {
                ctx.error("Usage: /land grant <player> [use|traverse|all]");
                return;
            };
            let permission = args
                .get(2)
                .and_then(|value| crate::claims::access_flags(value))
                .unwrap_or(crate::claims::USE | crate::claims::TRAVERSE);
            let target = ctx
                .state
                .world
                .players()
                .into_iter()
                .find(|other| other.name.eq_ignore_ascii_case(target_name));
            let (uid, name) = match target {
                Some(target) => (target.uid.clone(), target.name.clone()),
                None => (target_name.clone(), target_name.clone()),
            };
            pending.claim.permitted.insert(uid.clone(), permission);
            pending.claim.permitted_names.insert(uid, name.clone());
            ctx.state.claims.put(&player.uid, pending);
            ctx.reply(format!("Granted {target_name} access to the claim."));
        }
        "revoke" => {
            let Some(mut pending) = pending_or_error(ctx, &player.uid) else {
                return;
            };
            let Some(target) = args.get(1) else {
                ctx.error("Usage: /land revoke <player>");
                return;
            };
            let uid = ctx
                .state
                .world
                .players()
                .into_iter()
                .find(|other| other.name.eq_ignore_ascii_case(target))
                .map(|other| other.uid.clone())
                .unwrap_or_else(|| target.clone());
            pending.claim.permitted.remove(&uid);
            pending.claim.permitted_names.remove(&uid);
            ctx.state.claims.put(&player.uid, pending);
            ctx.reply(format!("Revoked access for {target}."));
        }
        "grantgroup" => {
            let Some(mut pending) = pending_or_error(ctx, &player.uid) else {
                return;
            };
            let Some(group_name) = args.get(1) else {
                ctx.error("Usage: /land grantgroup <group> [use|traverse|all]");
                return;
            };
            let Some(group) = ctx.state.groups.group_by_name(group_name) else {
                ctx.error("No such group found.");
                return;
            };
            let permission = args
                .get(2)
                .and_then(|value| crate::claims::access_flags(value))
                .unwrap_or(crate::claims::USE | crate::claims::TRAVERSE);
            pending.claim.permitted_groups.insert(group.uid, permission);
            ctx.state.claims.put(&player.uid, pending);
            ctx.reply(format!(
                "Granted group '{}' access to the claim.",
                group.name
            ));
        }
        "revokegroup" => {
            let Some(mut pending) = pending_or_error(ctx, &player.uid) else {
                return;
            };
            let Some(group_name) = args.get(1) else {
                ctx.error("Usage: /land revokegroup <group>");
                return;
            };
            let Some(group) = ctx.state.groups.group_by_name(group_name) else {
                ctx.error("No such group found.");
                return;
            };
            if pending.claim.permitted_groups.remove(&group.uid).is_none() {
                ctx.error("No such group has access to your claim.");
                return;
            }
            ctx.state.claims.put(&player.uid, pending);
            ctx.reply(format!("Revoked access for group '{}'.", group.name));
        }
        "protection" => {
            let Some(mut pending) = pending_or_error(ctx, &player.uid) else {
                return;
            };
            let Some(level) = args.get(1).and_then(|value| value.parse::<i32>().ok()) else {
                ctx.error("Usage: /land protection <0-3>");
                return;
            };
            pending.claim.protection_level = level.clamp(0, 3);
            let protection = pending.claim.protection_level;
            ctx.state.claims.put(&player.uid, pending);
            ctx.reply(format!("Claim protection level set to {protection}."));
        }
        "allowuse" | "allowtraverse" => {
            let Some(mut pending) = pending_or_error(ctx, &player.uid) else {
                return;
            };
            let value = args
                .get(1)
                .map(|value| {
                    matches!(
                        value.to_ascii_lowercase().as_str(),
                        "on" | "true" | "yes" | "1"
                    )
                })
                .unwrap_or(true);
            if sub == "allowuse" {
                pending.claim.allow_use_everyone = value;
            } else {
                pending.claim.allow_traverse_everyone = value;
            }
            ctx.state.claims.put(&player.uid, pending);
            ctx.reply(format!("{sub} set to {value}."));
        }
        "grow" | "shrink" => {
            let Some(mut pending) = pending_or_error(ctx, &player.uid) else {
                return;
            };
            let direction = args.get(1).map(|value| value.to_ascii_lowercase());
            let amount = args
                .get(2)
                .and_then(|value| value.parse::<i32>().ok())
                .unwrap_or(1)
                .max(1);
            let sign = if sub == "grow" { 1 } else { -1 };
            let amount = amount * sign;
            let mut start = pending.start.unwrap_or(pos);
            let mut end = pending.end.unwrap_or(pos);
            match direction.as_deref() {
                Some("up") => end.1 += amount,
                Some("down") => start.1 -= amount,
                Some("north") => start.2 -= amount,
                Some("south") => end.2 += amount,
                Some("east") => end.0 += amount,
                Some("west") => start.0 -= amount,
                _ => {
                    ctx.error("Usage: /land grow|shrink <up|down|north|south|east|west> [amount]");
                    return;
                }
            }
            pending.start = Some((start.0.min(end.0), start.1.min(end.1), start.2.min(end.2)));
            pending.end = Some((start.0.max(end.0), start.1.max(end.1), start.2.max(end.2)));
            ctx.state.claims.put(&player.uid, pending);
            ctx.reply("Claim selection updated.");
        }
        other => ctx.error(format!(
            "Unknown /land subcommand '{other}'. Use /help land."
        )),
    }
}

fn broadcast_calendar(ctx: &Ctx<'_>) {
    let packet = packets::calendar_update(
        ctx.state.world.total_seconds(),
        ctx.state.world.total_seconds_start(),
    );
    ctx.state.world.broadcast(&packet, None);
}

fn cmd_time(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("time") {
        return;
    }
    let Some(sub) = args.first().map(|value| value.to_ascii_lowercase()) else {
        let total = ctx.state.world.total_seconds();
        let start = ctx.state.world.total_seconds_start();
        let elapsed = (total - start).max(0);
        ctx.reply(format!(
            "World time: {total}s (day {}, {:02}:{:02}) | scale {} | {}",
            elapsed / 1_200,
            (elapsed % 1_200) / 50,
            ((elapsed % 50) * 60) / 50,
            ctx.state
                .world
                .effective_time_scale(ctx.state.config.time_scale),
            if ctx.state.world.time_paused() {
                "paused"
            } else {
                "running"
            }
        ));
        return;
    };
    match sub.as_str() {
        "stop" | "pause" => {
            ctx.state.world.set_time_paused(true);
            ctx.reply("World time paused.");
        }
        "resume" | "start" => {
            ctx.state.world.set_time_paused(false);
            ctx.reply("World time resumed.");
        }
        "speed" => {
            let Some(value) = args.get(1).and_then(|value| value.parse::<i64>().ok()) else {
                ctx.reply("Usage: /time speed <in-game seconds per real second>");
                return;
            };
            ctx.state
                .world
                .set_time_scale_override(if value <= 0 { 0 } else { value });
            ctx.reply(format!(
                "Time scale set to {}.",
                ctx.state
                    .world
                    .effective_time_scale(ctx.state.config.time_scale)
            ));
        }
        "set" | "add" => {
            let Some(token) = args.get(1) else {
                ctx.reply("Usage: /time set <seconds|day|night> or /time add <seconds>");
                return;
            };
            let current = ctx.state.world.total_seconds();
            let start = ctx.state.world.total_seconds_start();
            let day_index = (current - start).div_euclid(1_200);
            let target = match token.to_ascii_lowercase().as_str() {
                "day" | "morning" => start + day_index * 1_200,
                "noon" => start + day_index * 1_200 + 600,
                "night" | "midnight" => start + day_index * 1_200 + 900,
                _ => match token.parse::<i64>() {
                    Ok(value) => {
                        if sub == "add" {
                            current.saturating_add(value)
                        } else {
                            value
                        }
                    }
                    Err(_) => {
                        ctx.error(format!("Invalid time value '{token}'."));
                        return;
                    }
                },
            };
            ctx.state.world.set_total_seconds(target.max(0));
            broadcast_calendar(ctx);
            ctx.reply(format!("World time set to {}s.", target.max(0)));
        }
        other => ctx.error(format!("Unknown time subcommand '{other}'.")),
    }
}

fn cmd_dweather(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    if args
        .first()
        .map(|value| value.eq_ignore_ascii_case("reset"))
        .unwrap_or(false)
    {
        if ctx.state.rifts.reset_weather(ctx.state) {
            ctx.reply("Rift activity reset.");
        } else {
            ctx.error("Rift weather is not enabled.");
        }
        return;
    }
    let Some((code, until)) = ctx.state.rifts.current_activity(ctx.state) else {
        ctx.reply("No rift activity is active.");
        return;
    };
    let hours = ctx.state.world.total_seconds() as f64 / 3600.0;
    ctx.reply(format!(
        "Current rift activity: {code}\nwill continue for {:.0} more hours",
        (until - hours).max(0.0)
    ));
}

fn cmd_tempstorm(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    if args.first().map(String::as_str) == Some("now") {
        let total_days = ctx.state.world.total_seconds() as f64 / 86_400.0;
        ctx.state.storms.force_storm(ctx.state, total_days);
        ctx.reply("Started a heavy temporal storm.");
    } else {
        ctx.reply(ctx.state.storms.status());
    }
}

fn cmd_weather(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("weather") {
        return;
    }
    let weather = &ctx.state.weather;
    match args.first().map(String::as_str) {
        None => ctx.reply(crate::survival::weather_report(ctx.state)),
        Some("setprecip") => {
            let value = args.get(1).and_then(|value| value.parse::<f32>().ok());
            match value {
                Some(value) => {
                    weather.set_precipitation_override(ctx.state, Some(value));
                    ctx.reply(format!("Precipitation override set to {value:.2}."));
                }
                None => {
                    ctx.reply(match weather.precipitation_override() {
                        Some(value) => format!("Precipitation override: {value:.2}."),
                        None => "Precipitation override: automatic.".to_string(),
                    });
                }
            }
        }
        Some("setprecipa") => {
            weather.set_precipitation_override(ctx.state, None);
            ctx.reply("Precipitation override cleared.".to_string());
        }
        Some("cloudypos") | Some("cyp") => {
            let value = args.get(1).and_then(|value| value.parse::<f32>().ok());
            match value {
                Some(value) => {
                    weather.set_cloud_ypos(ctx.state, value);
                    ctx.reply(format!("Cloud Y position set to {value:.2}."));
                }
                None => ctx.reply(format!("Cloud Y position: {:.2}.", weather.cloud_ypos())),
            }
        }
        Some("acp") => {
            let enabled = args
                .get(1)
                .and_then(|value| match value.as_str() {
                    "true" | "1" | "on" => Some(true),
                    "false" | "0" | "off" => Some(false),
                    _ => value.parse::<i32>().ok().map(|value| value != 0),
                })
                .unwrap_or(!weather.auto_change());
            weather.set_auto_change(enabled);
            ctx.reply(format!("Auto-changing weather patterns: {enabled}."));
        }
        Some("lp") => {
            ctx.reply(format!(
                "Weather patterns: {}.",
                weather.pattern_codes().join(", ")
            ));
        }
        Some("t") => {
            weather.force_transition(ctx.state, false);
            ctx.reply("Transitioning to a random weather pattern.".to_string());
        }
        Some("c") => {
            weather.force_transition(ctx.state, true);
            ctx.reply("Switched to a random weather pattern.".to_string());
        }
        Some("set") | Some("setir") => {
            let region_only = args.first().map(String::as_str) == Some("setir");
            let Some(code) = args.get(1).map(String::as_str) else {
                ctx.reply(format!(
                    "Usage: /weather {} <{}>",
                    args[0],
                    weather.pattern_codes().join("|")
                ));
                return;
            };
            if weather.set_pattern(ctx.state, region_only, code) {
                ctx.reply(format!("Weather pattern set to {code}."));
            } else {
                ctx.error(format!("Unknown weather pattern '{code}'."));
            }
        }
        Some("setw") => {
            let Some(code) = args.get(1).map(String::as_str) else {
                ctx.reply(format!(
                    "Usage: /weather setw <{}>",
                    weather.wind_codes().join("|")
                ));
                return;
            };
            if weather.set_wind(ctx.state, code) {
                ctx.reply(format!("Wind pattern set to {code}."));
            } else {
                ctx.error(format!("Unknown wind pattern '{code}'."));
            }
        }
        Some("setev") | Some("setevr") => {
            let Some(code) = args.get(1).map(String::as_str) else {
                ctx.reply(format!(
                    "Usage: /weather setev <{}>",
                    weather.event_codes().join("|")
                ));
                return;
            };
            if weather.set_event(ctx.state, code) {
                ctx.reply(format!("Weather event set to {code}."));
            } else {
                ctx.error(format!("Unknown weather event '{code}'."));
            }
        }
        Some("stoprain") => {
            weather.set_precipitation_override(ctx.state, Some(0.0));
            ctx.reply("Rain stopped with a precipitation override of 0.".to_string());
        }
        Some(other) => ctx.error(format!("Unknown weather subcommand '{other}'.")),
    }
}

fn cmd_seed(ctx: &mut Ctx<'_>) {
    ctx.reply(format!("World seed: {}", ctx.state.config.seed));
}

fn config_entries(ctx: &Ctx<'_>) -> Vec<(String, String)> {
    let config = &ctx.state.config;
    let mut entries = vec![
        ("bind".to_string(), config.bind.clone()),
        ("port".to_string(), config.port.to_string()),
        ("server_name".to_string(), config.server_name.clone()),
        (
            "server_description".to_string(),
            config.server_description.clone(),
        ),
        ("server_url".to_string(), config.server_url.clone()),
        (
            "welcome_message".to_string(),
            config.welcome_message.clone(),
        ),
        ("default_role".to_string(), config.default_role.clone()),
        (
            "player_health_points".to_string(),
            config.player_health_points.to_string(),
        ),
        ("map_size_x".to_string(), config.map_size_x.to_string()),
        ("map_size_y".to_string(), config.map_size_y.to_string()),
        ("map_size_z".to_string(), config.map_size_z.to_string()),
        ("allow_pvp".to_string(), config.allow_pvp.to_string()),
        (
            "pass_time_when_empty".to_string(),
            config.pass_time_when_empty.to_string(),
        ),
        (
            "chat_rate_limit_ms".to_string(),
            config.chat_rate_limit_ms.to_string(),
        ),
        (
            "propick_node_search_radius".to_string(),
            config.propick_node_search_radius.to_string(),
        ),
        ("max_clients".to_string(), config.max_clients.to_string()),
        (
            "view_distance".to_string(),
            config.view_distance.to_string(),
        ),
        (
            "max_chunk_radius".to_string(),
            (config.view_distance / 32).max(1).to_string(),
        ),
        ("seed".to_string(), config.seed.to_string()),
        ("game_mode".to_string(), config.game_mode.clone()),
        ("flat_world".to_string(), config.flat_world.to_string()),
        ("ground_y".to_string(), config.ground_y.to_string()),
        ("replay_world".to_string(), config.replay_world.to_string()),
        ("spawn_x".to_string(), config.spawn_x.to_string()),
        ("spawn_y".to_string(), config.spawn_y.to_string()),
        ("spawn_z".to_string(), config.spawn_z.to_string()),
        ("time_scale".to_string(), config.time_scale.to_string()),
        (
            "save_interval".to_string(),
            config.save_interval.to_string(),
        ),
        (
            "visible_players".to_string(),
            config.visible_players.to_string(),
        ),
        (
            "tracking_range".to_string(),
            config.tracking_range.to_string(),
        ),
        ("snapshot_hz".to_string(), config.snapshot_hz.to_string()),
        ("udp".to_string(), config.udp.to_string()),
        ("item_drops".to_string(), config.item_drops.to_string()),
        ("admins".to_string(), config.admins.clone()),
        ("whitelist".to_string(), config.whitelist.to_string()),
        (
            "world_dir".to_string(),
            config.world_dir.display().to_string(),
        ),
    ];
    entries.sort();
    entries
}

fn cmd_worldconfig(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    let sub = args.first().map(|value| value.to_ascii_lowercase());
    match sub.as_deref() {
        Some("starttask") | Some("stoptask") => {
            let start = args[0].eq_ignore_ascii_case("starttask");
            let (Some(id), Some(task)) = (
                args.get(1).and_then(|value| value.parse::<i64>().ok()),
                args.get(2),
            ) else {
                ctx.reply("Usage: /entity starttask|stoptask <entity-id> <task-id>");
                return;
            };
            if ctx.state.mobs.notify_task(id, start, task) {
                ctx.reply(format!(
                    "Queued {} of task '{task}' on mob {id}.",
                    if start { "start" } else { "stop" }
                ));
            } else {
                ctx.reply(format!("Entity {id} is not a live AI mob."));
            }
        }
        None | Some("list") => {
            for (key, value) in config_entries(ctx) {
                ctx.reply(format!("  {key} = {value}"));
            }
        }
        Some("get") => {
            let Some(key) = args.get(1) else {
                ctx.reply("Usage: /worldconfig get <key>");
                return;
            };
            if let Some((key, value)) = config_entries(ctx)
                .into_iter()
                .find(|(entry, _)| entry.eq_ignore_ascii_case(key))
            {
                ctx.reply(format!("{key} = {value}"));
            } else {
                ctx.error(format!("Unknown worldconfig key '{key}'."));
            }
        }
        Some("set") => {
            let Some(key) = args.get(1) else {
                ctx.reply("Usage: /worldconfig set <key> <value>");
                return;
            };
            let Some(value) = args.get(2) else {
                ctx.reply("Usage: /worldconfig set <key> <value>");
                return;
            };
            match key.to_ascii_lowercase().as_str() {
                "timescale" | "time_scale" => {
                    if let Ok(scale) = value.parse::<i64>() {
                        ctx.state.world.set_time_scale_override(scale);
                        ctx.reply(format!("timeScale = {scale}"));
                    } else {
                        ctx.error("timeScale must be an integer.");
                    }
                }
                "timepaused" | "time_paused" => {
                    if let Some(paused) = parse_bool(value) {
                        ctx.state.world.set_time_paused(paused);
                        ctx.reply(format!("timePaused = {paused}"));
                    } else {
                        ctx.error("timePaused must be true or false.");
                    }
                }
                _ => ctx.reply(
                    "That setting is startup-only in this build. Edit serverconfig.json and restart, or use /time and /gamemode for live changes.",
                ),
            }
        }
        Some(other) => ctx.error(format!("Unknown worldconfig subcommand '{other}'.")),
    }
}

fn cmd_serverconfig(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    let sub = args.first().map(|value| value.to_ascii_lowercase());
    match sub.as_deref() {
        None | Some("list") => {
            for (key, value) in config_entries(ctx) {
                ctx.reply(format!("  {key} = {value}"));
            }
        }
        Some("get") => {
            let Some(key) = args.get(1) else {
                ctx.reply("Usage: /serverconfig get <key>");
                return;
            };
            if let Some((key, value)) = config_entries(ctx)
                .into_iter()
                .find(|(entry, _)| entry.eq_ignore_ascii_case(key))
            {
                ctx.reply(format!("{key} = {value}"));
            } else {
                ctx.error(format!("Unknown serverconfig key '{key}'."));
            }
        }
        Some("set") => ctx.reply(
            "serverconfig is read-only at runtime. Edit serverconfig.json and restart the server.",
        ),
        Some(other) => ctx.error(format!("Unknown serverconfig subcommand '{other}'.")),
    }
}

async fn run_macro(
    ctx: &mut Ctx<'_>,
    macro_def: &crate::macros::ServerCommandMacro,
    args: &[String],
) {
    if !ctx.has(&macro_def.privilege) {
        ctx.error(format!(
            "You need the '{}' privilege to run /{}.",
            macro_def.privilege, macro_def.name
        ));
        return;
    }
    if ctx.macro_depth >= 16 {
        ctx.error("Macro recursion limit reached.");
        return;
    }
    let lines = macro_def.expand(args);
    if lines.is_empty() {
        ctx.error("No commands defined for this macro.");
        return;
    }
    let total = lines.len();
    let mut success = 0usize;
    ctx.macro_depth += 1;
    for line in lines {
        let line = line.trim_start();
        let outcome = Box::pin(dispatch(ctx, line)).await;
        let failed = outcome
            .replies
            .iter()
            .any(|reply| reply.starts_with("Error: "));
        if !failed {
            success += 1;
        }
        ctx.replies.extend(outcome.replies);
        if outcome.shutdown.is_some() {
            ctx.shutdown = outcome.shutdown;
        }
        ctx.hard |= outcome.hard;
    }
    ctx.macro_depth -= 1;
    ctx.reply(format!(
        "Macro executed. {success}/{total} commands successful."
    ));
}

/// `CmdToggleAllowLan` (1.22.7). The dedicated server has a single listening
/// socket, so the toggle gates whether non-loopback peers are admitted.
fn cmd_allowlan(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    let current = ctx
        .state
        .allow_lan
        .load(std::sync::atomic::Ordering::Relaxed);
    let Some(requested) = args.first().and_then(|value| parse_bool(value)) else {
        ctx.reply(format!(
            "LAN connections are currently {}",
            if current { "enabled" } else { "disabled" }
        ));
        return;
    };
    if requested {
        if current {
            ctx.reply("LAN connections was already enabled");
        } else {
            ctx.state
                .allow_lan
                .store(true, std::sync::atomic::Ordering::Relaxed);
            ctx.reply("LAN connections enabled, players in the local network can now connect");
        }
    } else if !current {
        ctx.reply("LAN connections was already disabled");
    } else {
        ctx.state
            .allow_lan
            .store(false, std::sync::atomic::Ordering::Relaxed);
        ctx.reply("LAN connections disabled");
    }
}

async fn cmd_macro(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    let key = ctx
        .handle
        .as_ref()
        .map(|handle| handle.uid.clone())
        .unwrap_or_else(|| "_console".to_string());
    let Some(sub) = args.first().map(|value| value.to_ascii_lowercase()) else {
        ctx.reply("Usage: /macro <addcmd|setcmd|desc|priv|discard|save|delete|list|show|showwip>");
        return;
    };
    let rest = args[1..].join(" ");
    match sub.as_str() {
        "addcmd" | "setcmd" => {
            if rest.trim().is_empty() {
                ctx.error("Usage: /macro addcmd <command>");
                return;
            }
            let mut macro_def = ctx.state.macros.wip_or_create(&key);
            if sub == "setcmd" {
                macro_def.commands.clear();
            }
            macro_def.commands.push_str(&rest);
            macro_def.commands.push('\n');
            ctx.state.macros.set_wip(&key, macro_def);
            ctx.reply("Ok, command added.");
        }
        "desc" => {
            let mut macro_def = ctx.state.macros.wip_or_create(&key);
            macro_def.description = Some(rest);
            ctx.state.macros.set_wip(&key, macro_def);
            ctx.reply("Ok, description set");
        }
        "priv" => {
            if rest.trim().is_empty() {
                ctx.error("Usage: /macro priv <privilege>");
                return;
            }
            let mut macro_def = ctx.state.macros.wip_or_create(&key);
            macro_def.privilege = rest.trim().to_string();
            ctx.state.macros.set_wip(&key, macro_def);
            ctx.reply("Ok, privilege set");
        }
        "discard" => {
            ctx.state.macros.discard_wip(&key);
            ctx.reply("wip macro discarded");
        }
        "save" => {
            let name = rest.trim();
            if name.is_empty() || name.contains(' ') {
                ctx.error("Usage: /macro save <name>");
                return;
            }
            if COMMANDS.iter().any(|spec| {
                spec.name.eq_ignore_ascii_case(name)
                    || spec
                        .aliases
                        .iter()
                        .any(|alias| alias.eq_ignore_ascii_case(name))
            }) || ctx.state.macros.get(name).is_some()
            {
                ctx.error(format!(
                    "Command /{name} is already taken, please choose another name"
                ));
                return;
            }
            let Some(mut macro_def) = ctx.state.macros.wip(&key) else {
                ctx.error("No commands defined for this macro. Add at least 1 command first.");
                return;
            };
            if macro_def.commands.trim().is_empty() {
                ctx.error("No commands defined for this macro. Add at least 1 command first.");
                return;
            }
            if macro_def.privilege.trim().is_empty() {
                ctx.error("No privilege defined for this macro. Set privilege with /macro priv.");
                return;
            }
            macro_def.name = name.to_string();
            macro_def.created_by_player_uid = Some(key.clone());
            ctx.state.macros.save_macro(macro_def);
            ctx.state.macros.discard_wip(&key);
            ctx.reply("Ok, command created. You can use it now.");
        }
        "delete" => {
            let name = rest.trim();
            if name.is_empty() {
                ctx.error("Usage: /macro delete <name>");
                return;
            }
            if ctx.state.macros.delete(name) {
                ctx.reply("Ok, macro deleted");
            } else {
                ctx.error("No such macro found");
            }
        }
        "list" => {
            let macros = ctx.state.macros.list();
            if macros.is_empty() {
                ctx.error("No macros defined on this server");
            } else {
                for macro_def in macros {
                    ctx.reply(format!(
                        "  /{} {} - {}",
                        macro_def.name,
                        macro_def.syntax(),
                        macro_def.description()
                    ));
                }
                ctx.reply("Type /macro show [name] to see more info about a particular macro");
            }
        }
        "show" => {
            let name = rest.trim();
            if let Some(macro_def) = ctx.state.macros.get(name) {
                ctx.reply(format!(
                    "Name: {}\nDescription: {}\nRequired privilege: {}\nCommands: {}",
                    macro_def.name,
                    macro_def.description(),
                    macro_def.privilege,
                    macro_def.commands
                ));
            } else {
                ctx.error("No such macro found");
            }
        }
        "showwip" => {
            if let Some(macro_def) = ctx.state.macros.wip(&key) {
                ctx.reply(format!(
                    "Name: {}\nDescription: {}\nRequired privilege: {}\nCommands: {}",
                    macro_def.name,
                    macro_def.description(),
                    macro_def.privilege,
                    macro_def.commands
                ));
            } else {
                ctx.error("No macro in wip");
            }
        }
        other => ctx.error(format!("Unknown /macro subcommand '{other}'.")),
    }
}

async fn cmd_wgen(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    let Some(sub) = args.first().map(|value| value.to_ascii_lowercase()) else {
        ctx.reply(
            "Usage: /wgen <decopass|autogen|gt|pos|structures|testvillage|region|regions|stitchclimate|genmap|testmap|testnoise|treemap|tree|treelineup|resolve-meta|delrock|delrockc|pregen|del|delr|delrange|regen|regenk|regenc|regenrange>",
        );
        return;
    };
    let rest = &args[1..];
    match sub.as_str() {
        "decopass" => {
            let value = rest
                .first()
                .and_then(|value| parse_bool(value))
                .unwrap_or(!ctx.state.chunks.decoration());
            ctx.state.chunks.set_decoration(value);
            ctx.reply(format!("Decopass now {}", if value { "on" } else { "off" }));
        }
        "autogen" => {
            let value = rest
                .first()
                .and_then(|value| parse_bool(value))
                .unwrap_or(!ctx.state.chunks.auto_generate());
            ctx.state.chunks.set_auto_generate(value);
            ctx.reply(format!("Autogen now {}", if value { "on" } else { "off" }));
        }
        "gt" => {
            let value = rest
                .first()
                .and_then(|value| parse_bool(value))
                .unwrap_or(!ctx.state.chunks.vegetation());
            ctx.state.chunks.set_vegetation(value);
            ctx.reply(format!(
                "Generate trees now {}",
                if value { "on" } else { "off" }
            ));
        }
        "pos" => wgen_pos(ctx, rest).await,
        "structures" => wgen_structures(ctx, rest).await,
        // `OnCmdTestVillage` answers hosted mode with a success message.
        "testvillage" if ctx.state.config.hosted_mode => {
            ctx.reply("Can't access this feature, server is in hosted mode")
        }
        "testvillage" => wgen_testvillage(ctx).await,
        // `DisallowHosted` precondition on testmap and genmap.
        "genmap" | "testmap" if ctx.state.config.hosted_mode => {
            ctx.error("Can't access this feature, server is in hosted mode")
        }
        "region" | "regions" | "stitchclimate" => wgen_debug_map(ctx, &sub, rest).await,
        "genmap" => wgen_genmap(ctx, rest).await,
        "tree" | "treelineup" => wgen_tree(ctx, &sub, rest).await,
        "delrock" | "delrockc" => wgen_delrock(ctx, rest, sub == "delrock").await,
        "testnoise" => wgen_testnoise(ctx, rest),
        "treemap" => wgen_treemap(ctx),
        // Vanilla registers `resolve-meta`/`rm` with `handleToggleImpresWgen`,
        // which only draws the debug wind map.
        "resolve-meta" | "rm" => {
            send_debug_map(
                ctx,
                crate::worldgen::DebugMapCommand::Testmap {
                    kind: "wind".to_string(),
                    chunk: None,
                    size: 512,
                    ore: (1.0, 1.0, 0.0),
                },
            )
            .await
        }
        "testmap" => wgen_testmap(ctx, rest).await,
        "del" | "delr" | "delrange" | "regen" | "regenk" | "regenc" | "regenrange" | "pregen" => {
            wgen_range_command(ctx, &sub, rest).await
        }
        other => ctx.error(format!("Unknown /wgen subcommand '{other}'.")),
    }
}

/// Vanilla `WgenCommands.OnStructuresList` / `OnStructuresSpawn`.
async fn wgen_structures(ctx: &mut Ctx<'_>, args: &[String]) {
    let sub = args.first().map(|value| value.to_ascii_lowercase());
    if sub.as_deref() == Some("spawn") {
        wgen_structures_spawn(ctx, &args[1..]).await;
        return;
    }
    if sub.as_deref() != Some("list") {
        ctx.error("Usage: /wgen structures spawn|list");
        return;
    }
    let list = ctx.state.chunks.structures().await;
    if list.is_empty() {
        ctx.error("No structures are loaded (worldgen assets are missing or unreadable).");
        return;
    }
    let Some(rest) = args.get(1) else {
        for (index, info) in list.iter().enumerate() {
            ctx.reply(format!(
                "{index}: Name: {} - Code: survival:{} - Group: {}",
                info.name, info.code, info.group
            ));
            ctx.reply(format!(
                "     YOff: {} - MinGroupDist: {}",
                info.offset_y, info.min_group_distance
            ));
        }
        return;
    };
    let Ok(index) = rest.parse::<usize>() else {
        ctx.error("structure_num must be a number.");
        return;
    };
    let Some(info) = list.get(index) else {
        ctx.reply(format!(
            "structureNum is out of range: 0-{}",
            list.len().saturating_sub(1)
        ));
        return;
    };
    for (schematic_index, rotations) in info.schematics.iter().enumerate() {
        let file = rotations.first().map(String::as_str).unwrap_or("<unknown>");
        ctx.reply(format!("{schematic_index}: File: {file}"));
    }
}

/// `/wgen structures spawn structure_index [schematic_index] [rotation_index]`
/// (vanilla `WgenCommandsExt.OnStructuresSpawn`). The target is the block the
/// player looks at, else the player's block position.
async fn wgen_structures_spawn(ctx: &mut Ctx<'_>, args: &[String]) {
    let Some(player) = ctx.current_player() else {
        return;
    };
    let Some(index) = args.first() else {
        ctx.error("Missing argument: structure_index");
        return;
    };
    let Ok(index) = index.parse::<i32>() else {
        ctx.error("structure_index: Not a number");
        return;
    };
    let schematic = match args.get(1) {
        None => 0,
        Some(value) => match value.parse::<i32>() {
            Ok(value) => value,
            Err(_) => {
                ctx.error("schematic_index: Not a number");
                return;
            }
        },
    };
    let rotation = match args.get(2) {
        None => 0,
        Some(value) => match value.parse::<i32>() {
            Ok(value) if (0..=3).contains(&value) => value,
            Ok(_) => {
                ctx.error("rotation_index: Number must be between 0 and 3");
                return;
            }
            Err(_) => {
                ctx.error("rotation_index: Not a number");
                return;
            }
        },
    };
    let list = ctx.state.chunks.structures().await;
    if index < 0 || index as usize >= list.len() {
        ctx.reply(format!(
            "structureNum is out of range: 0-{}",
            list.len() as i64 - 1
        ));
        return;
    }
    let schematic_count = list[index as usize].schematics.len();
    if schematic < 0 || schematic as usize >= schematic_count {
        ctx.reply(format!(
            "schematicNum is out of range: 0-{}",
            schematic_count as i64 - 1
        ));
        return;
    }
    let position = player.position();
    let selected = ctx.state.assets.as_deref().and_then(|assets| {
        crate::raytrace::player_block_selection(
            &ctx.state.world,
            assets,
            position,
            crate::projectiles::PLAYER_EYE_HEIGHT,
            f64::from(player.picking_range()) / 64.0,
        )
    });
    let pos = selected.unwrap_or((
        position.x.floor() as i32,
        position.y.floor() as i32,
        position.z.floor() as i32,
    ));
    match ctx
        .state
        .chunks
        .spawn_structure(index as usize, schematic as usize, rotation as usize, pos)
        .await
    {
        Ok(paste) => {
            let message = paste.message.clone();
            apply_structure_paste(ctx.state, paste);
            ctx.reply(message);
        }
        Err(message) => ctx.reply(message),
    }
}

/// `/wgen testvillage` (vanilla `WgenCommands.OnCmdTestVillage`): up to 50
/// random village types at the caller's chunk.
/// Vanilla `WgenCommands.OnCmdRegion`, `OnCmdRegions*` and `OnCmdStitch`:
/// draw region noise maps as `map-*.png` in the server's working directory.
/// Parse an optional numeric command argument, replying vanilla's parser
/// error when it is malformed.
fn optional_arg<T: std::str::FromStr>(
    ctx: &mut Ctx<'_>,
    args: &[String],
    index: usize,
    what: &str,
) -> Result<Option<T>, ()> {
    match args.get(index) {
        None => Ok(None),
        Some(value) => match value.parse::<T>() {
            Ok(parsed) => Ok(Some(parsed)),
            Err(_) => {
                ctx.error(format!("'{value}' is not a valid {what}."));
                Err(())
            }
        },
    }
}

async fn send_debug_map(ctx: &mut Ctx<'_>, command: crate::worldgen::DebugMapCommand) {
    match ctx.state.chunks.debug_map(command).await {
        Ok(messages) => {
            for message in messages {
                ctx.reply(message);
            }
        }
        Err(message) if message.starts_with("An Exception was thrown") => ctx.reply(message),
        Err(message) => ctx.error(message),
    }
}

/// Vanilla `/wgen tree <code> [size=1] [aheadoffset=0]` and
/// `/wgen treelineup <code>`.
async fn wgen_tree(ctx: &mut Ctx<'_>, sub: &str, args: &[String]) {
    let lineup = sub == "treelineup";
    let Some(player) = ctx.current_player() else {
        return;
    };
    let Some(code) = args.first().map(|value| value.to_ascii_lowercase()) else {
        ctx.error(if lineup {
            "Usage: /wgen treelineup <treeWorldPropertyCode>"
        } else {
            "Usage: /wgen tree <treeWorldPropertyCode> [size] [aheadoffset]"
        });
        return;
    };
    let (size, ahead) = if lineup {
        (1.0, 25.0)
    } else {
        let (Ok(size), Ok(ahead)) = (
            optional_arg::<f32>(ctx, args, 1, "decimal number"),
            optional_arg::<f32>(ctx, args, 2, "decimal number"),
        ) else {
            return;
        };
        (size.unwrap_or(1.0), ahead.unwrap_or(0.0))
    };
    // `EntityPos.HorizontalAheadCopy(offset).AsBlockPos`.
    let position = player.position();
    let pos = (
        (position.x + position.yaw.sin() as f64 * ahead as f64) as i32,
        position.y as i32,
        (position.z + position.yaw.cos() as f64 * ahead as f64) as i32,
    );
    match ctx.state.chunks.test_tree(code, size, pos, lineup).await {
        Ok(paste) => {
            let message = paste.message.clone();
            apply_structure_paste(ctx.state, paste);
            if !message.is_empty() {
                ctx.reply(message);
            }
        }
        Err(message) if message.starts_with("An Exception was thrown") => ctx.reply(message),
        Err(message) => ctx.error(message),
    }
}

/// Vanilla `WgenCommands.DelRock`: clear every stone, water and soil block
/// from the solid layer of the loaded chunks around the caller (`delrock`)
/// or the world centre (`delrockc`). A chunk counts as loaded when a player
/// has it; clients get the changes as block updates instead of a resend.
async fn wgen_delrock(ctx: &mut Ctx<'_>, args: &[String], around_player: bool) {
    const SOIL: i32 = 1;
    const STONE: i32 = 6;
    const WATER: i32 = 8;
    let range = match args.first().map(|value| value.parse::<i32>()) {
        Some(Ok(range)) if (0..=50).contains(&range) => range,
        Some(Ok(_)) => {
            ctx.error("Number must be between 0 and 50");
            return;
        }
        _ => {
            ctx.error("Usage: /wgen delrock|delrockc <chunk_range 0-50>");
            return;
        }
    };
    let notification = "Deleting rock, this may take a while...";
    if ctx.handle.is_some() {
        ctx.reply(notification);
    } else {
        tracing::info!("{notification}");
    }
    let config = &ctx.state.config;
    let (mut mid_x, mut mid_z) = (config.map_size_x / 32 / 2, config.map_size_z / 32 / 2);
    if around_player {
        if let Some(player) = ctx.handle.as_ref() {
            let position = player.position();
            mid_x = position.x as i32 / 32;
            mid_z = position.z as i32 / 32;
        }
    }
    let y_count = config.map_size_y / 32;
    let world = &ctx.state.world;
    let players = world.players();
    let mut materials: std::collections::HashMap<i32, bool> = std::collections::HashMap::new();
    let assets = ctx.state.assets.as_deref();
    let mut removes = |id: i32| {
        *materials.entry(id).or_insert_with(|| {
            assets
                .and_then(|assets| assets.block(id))
                .and_then(|block| block.block_material)
                .is_some_and(|material| [STONE, WATER, SOIL].contains(&material))
        })
    };
    for dx in -range..=range {
        for dz in -range..=range {
            for cy in 0..y_count {
                let key = (mid_x + dx, cy, mid_z + dz);
                if !players
                    .iter()
                    .any(|player| player.is_subscribed_to_chunk(key))
                {
                    continue;
                }
                let (solid, _) = world.chunk_layers(key);
                for (index, id) in solid.into_iter().enumerate() {
                    if id == 0 || !removes(id) {
                        continue;
                    }
                    let index = index as i32;
                    let pos = (
                        key.0 * 32 + index % 32,
                        key.1 * 32 + index / 1024,
                        key.2 * 32 + (index / 32) % 32,
                    );
                    world.set_block(pos, 0);
                    world.broadcast_block_edit(pos, 0, None);
                }
            }
        }
    }
}

/// C# `float.ToString("0.##")`.
fn format_two_places(value: f32) -> String {
    let rounded = (value as f64 * 100.0).round() / 100.0;
    let text = format!("{rounded:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".to_string()
    } else {
        text.to_string()
    }
}

#[cfg(test)]
mod wgen_format_tests {
    #[test]
    fn two_place_format_matches_dotnet() {
        assert_eq!(super::format_two_places(0.0), "0");
        assert_eq!(super::format_two_places(1.0), "1");
        assert_eq!(super::format_two_places(0.5), "0.5");
        assert_eq!(super::format_two_places(0.123), "0.12");
        assert_eq!(super::format_two_places(0.996), "1");
    }
}

/// Vanilla `WgenCommands.OnCmdTestnoise`: an 800x800 2D noise image.
fn wgen_testnoise(ctx: &mut Ctx<'_>, args: &[String]) {
    if ctx.current_player().is_none() {
        return;
    }
    let Ok(octaves) = optional_arg::<i32>(ctx, args, 0, "integer") else {
        return;
    };
    let octaves = octaves.unwrap_or(1);
    // `new Random().Next()`.
    let seed = (crate::world::world_random() * i32::MAX as f64) as i64;
    let noise = vs_worldgen::noise::NormalizedSimplexNoise::from_default_octaves(
        octaves.max(0) as usize,
        5.0,
        0.7,
        seed,
    );
    const SIZE: usize = 800;
    let mut rgb = vec![0u8; SIZE * SIZE * 3];
    let (mut underflows, mut overflows) = (0, 0);
    let (mut min, mut max) = (1.0f32, 0.0f32);
    for x in 0..SIZE {
        for y in 0..SIZE {
            let mut value = noise.noise(x as f64 / SIZE as f64, y as f64 / SIZE as f64);
            if value < 0.0 {
                underflows += 1;
                value = 0.0;
            }
            if value > 1.0 {
                overflows += 1;
                value = 1.0;
            }
            min = min.min(value as f32);
            max = max.max(value as f32);
            let light = (value * 255.0) as u8;
            let offset = (y * SIZE + x) * 3;
            rgb[offset..offset + 3].fill(light);
        }
    }
    if let Err(error) = crate::debugmap::write_png(
        std::path::Path::new("noise.png"),
        SIZE as u32,
        SIZE as u32,
        &rgb,
    ) {
        ctx.error(format!("Could not write noise.png: {error}"));
        return;
    }
    ctx.reply(format!(
        "2D Noise ({octaves} Octaves) saved to noise.png. Overflows: {overflows}, Underflows: {underflows}\nNoise min = {}, max= {}",
        format_two_places(min),
        format_two_places(max)
    ));
}

/// Vanilla `WgenCommands.OnCmdTreemap`. It fills a 256x256 RGB byte buffer
/// with white, then hands it to Cairo as a 256x512 `Rgb24` surface (4 bytes
/// per pixel, 1024-byte stride) and saves it untouched: the first 192 rows
/// come out white. The rest of the 384 rows it covers stays black, and rows
/// past the buffer, which Cairo reads from unrelated memory, are written
/// black here.
fn wgen_treemap(ctx: &mut Ctx<'_>) {
    const WIDTH: usize = 256;
    const HEIGHT: usize = 512;
    let white_bytes = 256 * 256 * 3;
    let mut rgb = vec![0u8; WIDTH * HEIGHT * 3];
    let white_rows = white_bytes / (WIDTH * 4);
    rgb[..white_rows * WIDTH * 3].fill(0xFF);
    if let Err(error) = crate::debugmap::write_png(
        std::path::Path::new("treecoveragemap.png"),
        WIDTH as u32,
        HEIGHT as u32,
        &rgb,
    ) {
        ctx.error(format!("Could not write treecoveragemap.png: {error}"));
        return;
    }
    ctx.reply("treecoveragemap.png created.");
}

/// Vanilla `/wgen genmap <climate|forest|upheavel|mushroom|ore|gprov|landform|ocean>`.
async fn wgen_genmap(ctx: &mut Ctx<'_>, args: &[String]) {
    const SUBS: [&str; 8] = [
        "climate", "forest", "upheavel", "mushroom", "ore", "gprov", "landform", "ocean",
    ];
    let Some(kind) = args
        .first()
        .map(|value| value.to_ascii_lowercase())
        .filter(|kind| SUBS.contains(&kind.as_str()))
    else {
        ctx.error(format!("Usage: /wgen genmap <{}>", SUBS.join("|")));
        return;
    };
    let Some(player) = ctx.current_player() else {
        return;
    };
    let position = player.position();
    let (block_x, block_z) = (position.x as i32, position.z as i32);
    let Ok(fac) = (if kind == "climate" {
        optional_arg::<f32>(ctx, args, 1, "decimal number")
    } else {
        Ok(None)
    }) else {
        return;
    };
    let Ok(size) = (if kind == "upheavel" {
        optional_arg::<i32>(ctx, args, 1, "integer")
    } else {
        Ok(None)
    }) else {
        return;
    };
    send_debug_map(
        ctx,
        crate::worldgen::DebugMapCommand::Genmap {
            region_x: block_x / 512,
            region_z: block_z / 512,
            kind,
            fac,
            size: size.unwrap_or(512),
        },
    )
    .await;
}

/// Vanilla `/wgen testmap <...>`.
async fn wgen_testmap(ctx: &mut Ctx<'_>, args: &[String]) {
    const SUBS: [&str; 12] = [
        "climate",
        "geoact",
        "climater",
        "forest",
        "upheavel",
        "ocean",
        "ore",
        "oretopdistort",
        "wind",
        "gprov",
        "landform",
        "rockstrata",
    ];
    let Some(kind) = args
        .first()
        .map(|value| value.to_ascii_lowercase())
        .filter(|kind| SUBS.contains(&kind.as_str()))
    else {
        ctx.error(format!("Usage: /wgen testmap <{}>", SUBS.join("|")));
        return;
    };
    let mut size = 512;
    let mut ore = (1.0f32, 1.0f32, 0.0f32);
    match kind.as_str() {
        "geoact" | "upheavel" | "ocean" => {
            let Ok(value) = optional_arg::<i32>(ctx, args, 1, "integer") else {
                return;
            };
            size = value.unwrap_or(512);
        }
        "ore" => {
            let (Ok(scale), Ok(contrast), Ok(sub)) = (
                optional_arg::<f32>(ctx, args, 1, "decimal number"),
                optional_arg::<f32>(ctx, args, 2, "decimal number"),
                optional_arg::<f32>(ctx, args, 3, "decimal number"),
            ) else {
                return;
            };
            ore = (
                scale.unwrap_or(1.0),
                contrast.unwrap_or(1.0),
                sub.unwrap_or(0.0),
            );
        }
        _ => {}
    }
    let chunk = ctx
        .handle
        .as_ref()
        .map(|player| player.position())
        .map(|position| (position.x as i32 / 32, position.z as i32 / 32));
    send_debug_map(
        ctx,
        crate::worldgen::DebugMapCommand::Testmap {
            kind,
            chunk,
            size,
            ore,
        },
    )
    .await;
}

async fn wgen_debug_map(ctx: &mut Ctx<'_>, sub: &str, args: &[String]) {
    use crate::worldgen::DebugMapCommand;
    let Some(player) = ctx.current_player() else {
        return;
    };
    let position = player.position();
    let (block_x, block_z) = (position.x as i32, position.z as i32);
    if ctx.state.world.rain_height_at(block_x, block_z).is_none() {
        ctx.reply("Can't check here, beyond chunk boundaries!");
        return;
    }
    let region_x = block_x / 512;
    let region_z = block_z / 512;
    let word = |index: usize| args.get(index).map(|value| value.to_ascii_lowercase());
    let command = match sub {
        "region" => {
            const SUBS: [&str; 13] = [
                "climate",
                "ore",
                "forest",
                "upheavel",
                "ocean",
                "oretopdistort",
                "patches",
                "rockstrata",
                "gprov",
                "gprovi",
                "landform",
                "landformi",
                "animal",
            ];
            let Some(kind) = word(0).filter(|kind| SUBS.contains(&kind.as_str())) else {
                ctx.error(format!(
                    "Usage: /wgen region <{}> [dolerp] [orename]",
                    SUBS.join("|")
                ));
                return;
            };
            DebugMapCommand::Region {
                region_x,
                region_z,
                sub: kind,
                lerp: args
                    .get(1)
                    .and_then(|value| parse_bool(value))
                    .unwrap_or(false),
                ore: args.get(2).cloned(),
            }
        }
        "regions" => {
            let Some(kind) =
                word(0).filter(|kind| ["ore", "upheavel", "climate"].contains(&kind.as_str()))
            else {
                ctx.error("Usage: /wgen regions <ore|upheavel|climate> [radius] [orename]");
                return;
            };
            let radius = match args.get(1) {
                Some(value) => match value.parse::<i32>() {
                    Ok(radius) => radius,
                    Err(_) => {
                        ctx.error(format!("'{value}' is not a valid integer."));
                        return;
                    }
                },
                None => 1,
            };
            DebugMapCommand::Regions {
                region_x,
                region_z,
                ore: if kind == "ore" {
                    args.get(2).cloned()
                } else {
                    None
                },
                kind,
                radius,
            }
        }
        _ => DebugMapCommand::Stitch { region_x, region_z },
    };
    match ctx.state.chunks.debug_map(command).await {
        Ok(messages) => {
            for message in messages {
                ctx.reply(message);
            }
        }
        Err(message) => ctx.error(message),
    }
}

async fn wgen_testvillage(ctx: &mut Ctx<'_>) {
    let Some(player) = ctx.current_player() else {
        return;
    };
    let position = player.position();
    // Vanilla `(int)pos.X / 32` truncates toward zero.
    let chunk_x = position.x as i32 / 32;
    let chunk_z = position.z as i32 / 32;
    match ctx.state.chunks.test_village(chunk_x, chunk_z).await {
        Ok(paste) => {
            let message = paste.message.clone();
            apply_structure_paste(ctx.state, paste);
            ctx.reply(message);
        }
        Err(message) => ctx.error(message),
    }
}

/// Apply a live schematic paste: block and fluid layers, decors and block
/// entities, broadcast to every client like `IBlockAccessor` edits.
pub(crate) fn apply_structure_paste(
    state: &crate::ServerState,
    paste: crate::worldgen::StructurePaste,
) {
    let world = &state.world;
    for (pos, id) in &paste.solids {
        world.set_block(*pos, *id);
        world.broadcast_block_edit(*pos, *id, None);
    }
    for (pos, id) in &paste.fluids {
        world.set_liquid_block(*pos, *id);
        world.broadcast_fluid_edit(*pos, *id, None);
    }
    let mut decor_chunks: std::collections::HashMap<(i32, i32, i32), Vec<(i32, i32)>> =
        std::collections::HashMap::new();
    for (pos, face_and_subposition, id) in &paste.decors {
        let chunk = (
            pos.0.div_euclid(32),
            pos.1.div_euclid(32),
            pos.2.div_euclid(32),
        );
        let entries = decor_chunks
            .entry(chunk)
            .or_insert_with(|| world.decor_entries(chunk));
        let key = crate::blocks::decor_index3d(*pos)
            + crate::worldgen::decor_face_index(*face_and_subposition);
        entries.retain(|(existing, _)| *existing != key);
        if *id > 0 {
            entries.push((key, *id));
        }
    }
    for (chunk, entries) in decor_chunks {
        world.set_decor_entries(chunk, entries.clone());
        world.broadcast(
            &packets::set_decors(
                crate::official::to_chunk_index(chunk.0, chunk.1, chunk.2),
                &entries,
            ),
            None,
        );
    }
    for (pos, data) in &paste.block_entities {
        world.set_runtime_block_entity(*pos, data.clone());
    }
    let entities = crate::session::runtime_block_entities(state, paste.block_entities);
    if !entities.is_empty() {
        world.broadcast(&packets::block_entities(entities), None);
    }
}

/// Parse an integer chunk range argument (vanilla `IntRange(0, 50)`).
fn wgen_range(value: &str) -> Option<i32> {
    value
        .parse::<i32>()
        .ok()
        .filter(|range| (0..=50).contains(range))
}

/// Chunk coordinates around the caller (or the world centre for console and
/// `regenc`), matching `WgenCommands.GetCoordsFromRange`.
fn wgen_coords(
    ctx: &Ctx<'_>,
    range: i32,
    world_centre: bool,
) -> (Vec<(i32, i32)>, Vec<(i32, i32)>) {
    let (mid_x, mid_z) = if world_centre {
        (
            ctx.state.config.map_size_x / 32 / 2,
            ctx.state.config.map_size_z / 32 / 2,
        )
    } else {
        match ctx.position() {
            Some(position) => (position.x as i32 / 32, position.z as i32 / 32),
            None => (
                ctx.state.config.map_size_x / 32 / 2,
                ctx.state.config.map_size_z / 32 / 2,
            ),
        }
    };
    let mut columns = Vec::new();
    let mut regions = Vec::new();
    for dx in -range..=range {
        for dz in -range..=range {
            let cx = mid_x + dx;
            let cz = mid_z + dz;
            columns.push((cx, cz));
            regions.push((cx / 16, cz / 16));
        }
    }
    regions.sort_unstable();
    regions.dedup();
    (columns, regions)
}

async fn wgen_range_command(ctx: &mut Ctx<'_>, sub: &str, rest: &[String]) {
    let (columns, regions, delete, delete_regions, generate) =
        if sub == "delrange" || sub == "regenrange" {
            if rest.len() < 4 {
                ctx.error("Usage: /wgen delrange <x_start> <z_start> <x_end> <z_end>");
                return;
            }
            let (Some(x1), Some(z1), Some(x2), Some(z2)) = (
                rest[0].parse::<i32>().ok(),
                rest[1].parse::<i32>().ok(),
                rest[2].parse::<i32>().ok(),
                rest[3].parse::<i32>().ok(),
            ) else {
                ctx.error("Chunk coordinates must be integers.");
                return;
            };
            let mut columns = Vec::new();
            let mut regions = Vec::new();
            for x in x1.min(x2)..=x1.max(x2) {
                for z in z1.min(z2)..=z1.max(z2) {
                    columns.push((x, z));
                    regions.push((x / 16, z / 16));
                }
            }
            regions.sort_unstable();
            regions.dedup();
            (columns, regions, true, false, sub == "regenrange")
        } else {
            let Some(range) = rest.first().and_then(|value| wgen_range(value)) else {
                ctx.reply("Usage: /wgen <del|delr|regen|regenk|regenc|pregen> <chunk_range 0-50>");
                return;
            };
            if rest.len() > 1 {
                ctx.reply(
                    "Landform overrides are not supported; regenerating with the saved landform.",
                );
            }
            let world_centre = sub == "regenc";
            let (columns, regions) = wgen_coords(ctx, range, world_centre);
            let delete = sub != "pregen";
            let delete_regions = matches!(sub, "delr" | "regen" | "regenc");
            let generate = sub != "del" && sub != "delr";
            (columns, regions, delete, delete_regions, generate)
        };

    let state = Arc::clone(ctx.state);
    let count = columns.len();
    if delete {
        if let Err(err) = wgen_delete(&state, &columns, &regions, delete_regions).await {
            ctx.error(err);
            return;
        }
    }
    if generate {
        let state = Arc::clone(&state);
        let keys = wgen_keys(&state, &columns);
        tokio::spawn(async move {
            wgen_generate(state, keys).await;
        });
        ctx.reply(format!(
            "{} {count} chunk columns{}",
            if delete {
                "Reloaded landforms and regenerating"
            } else {
                "Queued"
            },
            if delete_regions { " and regions" } else { "" }
        ));
    } else {
        ctx.reply(format!(
            "Deleted {count} chunk columns{}",
            if delete_regions { " and regions" } else { "" }
        ));
    }
}

fn wgen_keys(state: &Arc<session::ServerState>, columns: &[(i32, i32)]) -> Vec<(i32, i32, i32)> {
    let y_count = state
        .world
        .official()
        .as_ref()
        .map(|world| world.chunk_y_count())
        .unwrap_or_else(|| (state.config.map_size_y / 32).max(1));
    columns
        .iter()
        .flat_map(|(x, z)| (0..y_count).map(move |y| (*x, y, *z)))
        .collect()
}

async fn wgen_delete(
    state: &Arc<session::ServerState>,
    columns: &[(i32, i32)],
    regions: &[(i32, i32)],
    delete_regions: bool,
) -> Result<(), String> {
    let save = state
        .vanilla_save
        .read()
        .expect("vanilla save lock")
        .clone();
    if columns.is_empty() {
        return Ok(());
    }
    let Some(save) = save else {
        return Err("This world has no writable official save to delete chunks from.".to_string());
    };
    let y_count = state
        .world
        .official()
        .as_ref()
        .map(|world| world.chunk_y_count())
        .unwrap_or_else(|| (state.config.map_size_y / 32).max(1));
    let columns_owned = columns.to_vec();
    let regions_owned = if delete_regions {
        regions.to_vec()
    } else {
        Vec::new()
    };
    tokio::task::spawn_blocking(move || {
        save.delete_columns(&columns_owned, y_count)?;
        save.delete_map_regions(&regions_owned)?;
        Ok::<(), anyhow::Error>(())
    })
    .await
    .map_err(|err| format!("chunk deletion task failed: {err}"))?
    .map_err(|err| format!("chunk deletion failed: {err:#}"))?;

    for (cx, cz) in columns {
        state.world.forget_column(*cx, *cz);
    }
    if let Some(official) = state.world.official() {
        official.forget_columns(columns);
        if delete_regions {
            for (rx, rz) in regions {
                official.forget_map_region(*rx, *rz);
            }
        }
    }
    state
        .chunks
        .forget(columns, if delete_regions { regions } else { &[] });
    Ok(())
}

async fn wgen_generate(state: Arc<session::ServerState>, keys: Vec<(i32, i32, i32)>) {
    if state.chunks.has_worldgen() {
        let _ = state.chunks.worldgen_chunks(&keys).await;
    } else if state.config.flat_world {
        let block_id = crate::session::default_surface_block_id(&state);
        let _ = state
            .chunks
            .flat_chunks(&keys, state.config.ground_y, block_id)
            .await;
    }
}

async fn wgen_pos(ctx: &mut Ctx<'_>, args: &[String]) {
    let Some(position) = ctx.position() else {
        ctx.reply("This command needs a player position.");
        return;
    };
    let Some(sub) = args.first().map(|value| value.to_ascii_lowercase()) else {
        ctx.reply("Usage: /wgen pos <ymax|coords|latitude|height|climate|structures>");
        return;
    };
    let chunk_x = position.x as i32 / 32;
    let chunk_z = position.z as i32 / 32;
    let region_x = position.x as i32 / 512;
    let region_z = position.z as i32 / 512;
    match sub.as_str() {
        "ymax" => {
            let ymax = ctx
                .state
                .world
                .official()
                .as_ref()
                .and_then(|world| world.map_chunk(chunk_x, chunk_z))
                .and_then(|chunk| chunk.ymax);
            ctx.reply(format!(
                "YMax: {}",
                ymax.map(|value| value.to_string())
                    .unwrap_or_else(|| "unknown".to_string())
            ));
        }
        "coords" => ctx.reply(format!(
            "Chunk X/Z: {chunk_x}/{chunk_z}, Region X/Z: {region_x},{region_z}"
        )),
        "latitude" => {
            let latitude = ctx.state.climate().latitude(position.z);
            ctx.reply(format!(
                "Latitude: {:.2}°, {}",
                latitude * 90.0,
                if latitude < 0.0 {
                    "Southern Hemisphere"
                } else {
                    "Northern Hemisphere"
                }
            ));
        }
        "height" => {
            let rain = ctx
                .state
                .world
                .rain_height_at(position.x as i32, position.z as i32)
                .unwrap_or(0);
            ctx.reply(format!("Rain y={rain}"));
        }
        "structures" => {
            let codes = ctx
                .state
                .chunks
                .structures_at((position.x as i32, position.y as i32, position.z as i32))
                .await;
            if codes.is_empty() {
                ctx.reply("No structures at this position");
            } else {
                for code in codes {
                    ctx.reply(format!("Structure with code {code} at this position"));
                }
            }
        }
        "climate" => {
            let sample = ctx.state.climate().sample(&ctx.state, position);
            ctx.reply(format!(
                "Temperature: {:.1}°C, Year avg: {:.1}°C, Avg. Rainfall: {}%, Geologic Activity: {}%, Fertility: {}%",
                sample.temperature,
                sample.worldgen_temperature,
                (sample.worldgen_rainfall * 100.0) as i32,
                0,
                0
            ));
        }
        other => ctx.error(format!(
            "/wgen pos does not support '{other}' in this build."
        )),
    }
}

async fn cmd_chunk(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    if args
        .first()
        .map(|value| value.eq_ignore_ascii_case("forceload"))
        == Some(true)
    {
        force_load_chunks(ctx, &args[1..]).await;
        return;
    }
    let Some(position) = ctx.position() else {
        ctx.reply("This command needs a player position.");
        return;
    };
    let chunk = (
        (position.x / crate::flatworld::CHUNK_SIZE as f64).floor() as i32,
        (position.y / crate::flatworld::CHUNK_HEIGHT as f64).floor() as i32,
        (position.z / crate::flatworld::CHUNK_SIZE as f64).floor() as i32,
    );
    ctx.reply(format!(
        "Chunk {}/{}/{} | cached chunks {} | block edits {}",
        chunk.0,
        chunk.1,
        chunk.2,
        ctx.state.chunks.chunk_count(),
        ctx.state.world.block_count()
    ));
}

/// `/chunk forceload <position1> <position2>` (vanilla `CmdChunk`).
///
/// Both corners are inclusive. Positions accept the vanilla `~` relative
/// prefix and can be written as `x,z` or as two separate numbers. Every chunk
/// column in the rectangle is generated and permanently cached: the ChunkCache
/// never evicts entries, which is the vanilla `KeepLoaded` lifetime (until the
/// server restarts).
async fn force_load_chunks(ctx: &mut Ctx<'_>, args: &[String]) {
    let center_x = f64::from(ctx.state.config.map_size_x) / 2.0;
    let center_z = f64::from(ctx.state.config.map_size_z) / 2.0;
    // Vanilla executes console commands around the world centre; players use
    // their own position as the base for `~` coordinates.
    let (base_x, base_z) = ctx
        .position()
        .map(|position| (position.x, position.z))
        .unwrap_or((center_x, center_z));
    let tokens: Vec<String> = args
        .iter()
        .flat_map(|value| value.split(','))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect();
    if tokens.len() != 4 {
        ctx.reply("Usage: /chunk forceload <x1> <z1> <x2> <z2>");
        return;
    }
    let parsed = (|| {
        let x1 = parse_coordinate(&tokens[0], base_x, center_x)?;
        let z1 = parse_coordinate(&tokens[1], base_z, center_z)?;
        let x2 = parse_coordinate(&tokens[2], base_x, center_x)?;
        let z2 = parse_coordinate(&tokens[3], base_z, center_z)?;
        Ok::<(f64, f64, f64, f64), String>((x1, z1, x2, z2))
    })();
    let (x1, z1, x2, z2) = match parsed {
        Ok(values) => values,
        Err(err) => {
            ctx.error(err);
            return;
        }
    };
    let min_cx = (x1.min(x2).floor() as i32).div_euclid(32);
    let max_cx = (x1.max(x2).floor() as i32).div_euclid(32);
    let min_cz = (z1.min(z2).floor() as i32).div_euclid(32);
    let max_cz = (z1.max(z2).floor() as i32).div_euclid(32);
    let y_count = ctx
        .state
        .world
        .official()
        .as_ref()
        .map(|world| world.chunk_y_count())
        .unwrap_or_else(|| (ctx.state.config.map_size_y / 32).max(1));
    let mut columns = Vec::new();
    let mut keys = Vec::new();
    for cx in min_cx..=max_cx {
        for cz in min_cz..=max_cz {
            columns.push((cx, cz));
            for cy in 0..y_count {
                keys.push((cx, cy, cz));
            }
        }
    }
    let worldgen = ctx.state.chunks.has_worldgen();
    if worldgen {
        let generated = ctx.state.chunks.worldgen_chunks(&keys).await;
        let loaded = generated.iter().filter(|chunk| chunk.is_some()).count();
        ctx.reply(format!(
            "Ok, will force load {} chunk columns ({loaded} chunks generated)",
            columns.len()
        ));
    } else if let Some(official) = ctx.state.world.official() {
        // Vanilla `LoadChunkColumnFast(KeepLoaded)` reads the whole column and
        // keeps it resident. The official reader has an LRU of decoded chunk
        // fields, so reading every section warms that cache.
        let official = Arc::clone(&official);
        let loaded = official.chunk_fields(&keys).await;
        let loaded = loaded.iter().filter(|chunk| chunk.is_some()).count();
        ctx.reply(format!(
            "Ok, will force load {} chunk columns ({loaded} chunks loaded)",
            columns.len()
        ));
    } else {
        let block_id = crate::session::default_surface_block_id(ctx.state);
        let generated = ctx
            .state
            .chunks
            .flat_chunks(&keys, ctx.state.config.ground_y, block_id)
            .await;
        let loaded = generated.iter().filter(|chunk| chunk.is_some()).count();
        ctx.reply(format!(
            "Ok, will force load {} chunk columns ({loaded} chunks generated)",
            columns.len()
        ));
    }
}

fn cmd_debug(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("debug") {
        return;
    }
    if args
        .first()
        .is_some_and(|arg| arg.eq_ignore_ascii_case("clearvariables"))
    {
        ctx.state.variables.clear();
        ctx.reply("Variables cleared");
        return;
    }
    let Some(player) = ctx.current_player() else {
        return;
    };
    let enabled = match args.first().and_then(|value| parse_bool(value)) {
        Some(value) => value,
        None => !player.debug_enabled(),
    };
    player.set_debug_enabled(enabled);
    ctx.reply(format!(
        "Debug output for {} is now {}.",
        player.name,
        if enabled { "enabled" } else { "disabled" }
    ));
}

async fn cmd_gamemode(ctx: &mut Ctx<'_>, args: &[String]) {
    if args.is_empty() {
        let Some(player) = ctx.current_player() else {
            return;
        };
        ctx.reply(format!(
            "Your game mode is '{}'.",
            mode_name(player.game_mode())
        ));
        return;
    }
    let (target, mode_token) = if args.len() >= 2 && mode_id(&args[1]).is_some() {
        let Some(target) = find_player(ctx.state, &args[0]) else {
            ctx.error(format!("Player '{}' is not online.", args[0]));
            return;
        };
        (target, args[1].as_str())
    } else if mode_id(&args[0]).is_some() {
        let Some(target) = ctx.handle.clone() else {
            ctx.error("Console usage: /gamemode <player> <mode>");
            return;
        };
        (target, args[0].as_str())
    } else {
        let Some(target) = find_player(ctx.state, &args[0]) else {
            ctx.error(format!("Player '{}' is not online.", args[0]));
            return;
        };
        ctx.reply(format!(
            "{}'s game mode is '{}'.",
            target.name,
            mode_name(target.game_mode())
        ));
        return;
    };
    if !ctx.require("gamemode") {
        return;
    }
    let Some(mode) = mode_id(mode_token) else {
        ctx.error("Mode must be guest, survival, creative or spectator.");
        return;
    };
    session::apply_game_mode(&target, mode);
    ctx.state.world.set_game_mode(&target.uid, mode);
    ctx.state.rifts.refresh_player(ctx.state, &target);
    ctx.state.storms.refresh_player(ctx.state, &target);
    ctx.state
        .world
        .set_move_speed(&target.uid, target.move_speed());
    queue_own_player_data(ctx.state, &target);
    session::refresh_player_data_frames(ctx.state, &target);
    session::broadcast_mode_change(ctx.state, &target);
    if ctx.handle.as_ref().map(|handle| handle.client_id) != Some(target.client_id) {
        send_chat(
            ctx.state,
            &target,
            &format!("Your game mode was set to '{}'.", mode_name(mode)),
            7,
        );
    }
    ctx.reply(format!(
        "Set {}'s game mode to '{}'.",
        target.name,
        mode_name(mode)
    ));
}

async fn cmd_tp(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("tp") {
        return;
    }
    if args.is_empty() {
        ctx.reply(
            "Usage: /tp <target> | /tp <x> <y> <z> | /tp <source> <x> <y> <z> | /tp <source> <target>",
        );
        return;
    }
    let is_coord = |value: &str| {
        value.starts_with('~') || value.starts_with('=') || value.parse::<f64>().is_ok()
    };
    let coord_start = if args.len() >= 3 && is_coord(&args[0]) {
        Some(0)
    } else if args.len() >= 4 && is_coord(&args[1]) {
        // Vanilla /tp <source> <x> <y> <z>: the first argument is a player
        // name and the position parser consumes the next three.
        Some(1)
    } else {
        None
    };
    if let Some(start) = coord_start {
        let coords = match parse_coords(ctx, args, start) {
            Ok(coords) => coords,
            Err(err) => {
                ctx.error(err);
                return;
            }
        };
        if !valid_world_position(ctx.state, coords) {
            ctx.error(format!(
                "Position {:.1}/{:.1}/{:.1} is outside the world (0..{} 0..{} 0..{}); use unprefixed coordinates for map-relative or =x for absolute",
                coords.0,
                coords.1,
                coords.2,
                ctx.state.config.map_size_x,
                ctx.state.config.map_size_y,
                ctx.state.config.map_size_z
            ));
            return;
        }
        let target = if start == 1 {
            match find_player(ctx.state, &args[0]) {
                Some(player) => player,
                None => {
                    ctx.error(format!("Player '{}' is not online.", args[0]));
                    return;
                }
            }
        } else {
            match args.get(3) {
                Some(name) => match find_player(ctx.state, name) {
                    Some(player) => player,
                    None => {
                        ctx.error(format!("Player '{name}' is not online."));
                        return;
                    }
                },
                None => match ctx.current_player() {
                    Some(player) => player,
                    None => {
                        ctx.error("Console usage: /tp <player> <x> <y> <z>");
                        return;
                    }
                },
            }
        };
        let position = Position {
            x: coords.0,
            y: coords.1,
            z: coords.2,
            yaw: target.position().yaw,
            pitch: target.position().pitch,
        };
        teleport_player(ctx.state, &target, position);
        ctx.reply(format!(
            "Teleported {} to {:.1}/{:.1}/{:.1}.",
            target.name, coords.0, coords.1, coords.2
        ));
        return;
    }
    if args.len() == 1 {
        let Some(target) = find_player(ctx.state, &args[0]) else {
            ctx.error(format!("Player '{}' is not online.", args[0]));
            return;
        };
        let Some(source) = ctx.current_player() else {
            ctx.reply("Console usage: /tp <source> <target>");
            return;
        };
        let position = target.position();
        teleport_player(ctx.state, &source, position);
        ctx.reply(format!("Teleported to {}.", target.name));
        return;
    }
    let Some(source) = find_player(ctx.state, &args[0]) else {
        ctx.error(format!("Player '{}' is not online.", args[0]));
        return;
    };
    let Some(target) = find_player(ctx.state, &args[1]) else {
        ctx.error(format!("Player '{}' is not online.", args[1]));
        return;
    };
    let position = target.position();
    teleport_player(ctx.state, &source, position);
    ctx.reply(format!("Teleported {} to {}.", source.name, target.name));
}

async fn cmd_tphere(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("tp") {
        return;
    }
    let Some(name) = args.first() else {
        ctx.reply("Usage: /tphere <player>");
        return;
    };
    let Some(target) = find_player(ctx.state, name) else {
        ctx.error(format!("Player '{name}' is not online."));
        return;
    };
    let Some(position) = ctx.position() else {
        ctx.error("This command needs a player position.");
        return;
    };
    teleport_player(ctx.state, &target, position);
    ctx.reply(format!("Teleported {} to you.", target.name));
}

async fn cmd_tppos(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("tp") {
        return;
    }
    if args.len() < 3 {
        ctx.reply("Usage: /tppos <x> <y> <z> [player]");
        return;
    }
    let coords = match parse_coords(ctx, args, 0) {
        Ok(coords) => coords,
        Err(err) => {
            ctx.error(err);
            return;
        }
    };
    if !valid_world_position(ctx.state, coords) {
        ctx.error(format!(
            "Position {:.1}/{:.1}/{:.1} is outside the world (0..{} 0..{} 0..{})",
            coords.0,
            coords.1,
            coords.2,
            ctx.state.config.map_size_x,
            ctx.state.config.map_size_y,
            ctx.state.config.map_size_z
        ));
        return;
    }
    let target = match args.get(3) {
        Some(name) => match find_player(ctx.state, name) {
            Some(player) => player,
            None => {
                ctx.error(format!("Player '{name}' is not online."));
                return;
            }
        },
        None => match ctx.current_player() {
            Some(player) => player,
            None => {
                ctx.error("Console usage: /tppos <x> <y> <z> <player>");
                return;
            }
        },
    };
    let current = target.position();
    teleport_player(
        ctx.state,
        &target,
        Position {
            x: coords.0,
            y: coords.1,
            z: coords.2,
            yaw: current.yaw,
            pitch: current.pitch,
        },
    );
    ctx.reply(format!(
        "Teleported {} to {:.1}/{:.1}/{:.1}.",
        target.name, coords.0, coords.1, coords.2
    ));
}

async fn cmd_spawn(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("chat") {
        return;
    }
    let target = match target_player(ctx, args.first()) {
        Some(target) => target,
        None => return,
    };
    if args.first().is_some()
        && ctx.handle.as_ref().map(|handle| handle.client_id) != Some(target.client_id)
        && !ctx.require("tp")
    {
        return;
    }
    let position = ctx
        .state
        .world
        .player_spawn(&target.uid)
        .unwrap_or_else(|| configured_spawn(ctx.state));
    teleport_player(ctx.state, &target, position);
    ctx.reply(format!(
        "Teleported {} to spawn ({:.1}/{:.1}/{:.1}).",
        target.name, position.x, position.y, position.z
    ));
}

fn cmd_setspawn(ctx: &mut Ctx<'_>, args: &[String]) {
    let target = match target_player(ctx, args.first()) {
        Some(target) => target,
        None => return,
    };
    if ctx.handle.as_ref().map(|handle| handle.client_id) != Some(target.client_id)
        && !ctx.require("grantrevoke")
    {
        return;
    }
    let position = target.position();
    ctx.state.world.set_player_spawn(&target.uid, position);
    session::refresh_player_data_frames(ctx.state, &target);
    ctx.reply(format!(
        "Set {}'s spawn to {:.1}/{:.1}/{:.1}.",
        target.name, position.x, position.y, position.z
    ));
}

async fn cmd_kill(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("kill") {
        return;
    }
    let target = match target_player(ctx, args.first()) {
        Some(target) => target,
        None => return,
    };
    apply_player_damage(
        ctx.state,
        &target,
        &format!("{} (command)", ctx.name),
        100_000.0,
    );
    ctx.reply(format!("Killed {}.", target.name));
}

async fn cmd_heal(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("heal") {
        return;
    }
    let target = match target_player(ctx, args.first()) {
        Some(target) => target,
        None => return,
    };
    target.revive();
    if let Some(frame) = target.attributes_frame() {
        target.outbound.push(Outbound::Frame(frame));
    }
    queue_own_player_data(ctx.state, &target);
    ctx.reply(format!(
        "Healed {} to {:.1} HP.",
        target.name,
        target.health_value()
    ));
}

async fn cmd_damage(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("heal") {
        return;
    }
    let Some(amount) = args.first().and_then(|value| value.parse::<f32>().ok()) else {
        ctx.reply("Usage: /damage <amount> [player]");
        return;
    };
    let target = match target_player(ctx, args.get(1)) {
        Some(target) => target,
        None => return,
    };
    apply_player_damage(
        ctx.state,
        &target,
        &format!("{} (command)", ctx.name),
        amount.max(0.0),
    );
    ctx.reply(format!(
        "Applied {:.1} damage to {} ({:.1} HP left).",
        amount,
        target.name,
        target.health_value()
    ));
}

async fn cmd_hunger(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("heal") {
        return;
    }
    let Some(value) = args.first().and_then(|value| value.parse::<f32>().ok()) else {
        ctx.reply("Usage: /hunger <saturation> [player]");
        return;
    };
    let target = match target_player(ctx, args.get(1)) {
        Some(target) => target,
        None => return,
    };
    let value = value.max(0.0);
    target.with_survival(|survival| {
        survival.saturation = value.min(survival.max_saturation);
    });
    crate::survival::publish_now(&target, ctx.state.world.total_seconds());
    ctx.reply(format!("Set {}'s saturation to {:.1}.", target.name, value));
}

/// Debug helper for live client tests: reheats the active hotbar stack (for
/// example a smelted crucible) without a firepit round trip.
async fn cmd_heldtemp(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    let Some(value) = args.first().and_then(|value| value.parse::<f32>().ok()) else {
        ctx.reply("Usage: /heldtemp <celsius>");
        return;
    };
    let Some(player) = ctx.current_player() else {
        ctx.error("This command needs a player.");
        return;
    };
    let hours = ctx.state.world.total_seconds() as f64 / 3600.0;
    let changed = player.with_inventory(|inventory| {
        let slot = inventory.active_slot.max(0) as usize;
        let stack = inventory.hotbar.get_mut(slot).and_then(Option::as_mut)?;
        crate::heating::set_stack_temperature(stack, value.clamp(0.0, 5000.0), hours, false);
        Some(())
    });
    if changed.is_none() {
        ctx.reply("Nothing in the active hotbar slot.");
        return;
    }
    let _ = sync_inventory_kinds(&player.outbound, ctx.state, &player, &["hotbar"]).await;
    ctx.reply(format!("Set held item temperature to {value:.0}°C."));
}

async fn cmd_temperature(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("heal") {
        return;
    }
    let Some(value) = args.first().and_then(|value| value.parse::<f32>().ok()) else {
        ctx.reply("Usage: /temperature <value> [player]");
        return;
    };
    let target = match target_player(ctx, args.get(1)) {
        Some(target) => target,
        None => return,
    };
    target.with_survival(|survival| survival.body_temp = value.clamp(31.0, 45.0));
    crate::survival::publish_now(&target, ctx.state.world.total_seconds());
    ctx.reply(format!(
        "Set {}'s body temperature to {:.1}.",
        target.name, value
    ));
}

fn cmd_survival(ctx: &mut Ctx<'_>) {
    let Some(player) = ctx.current_player() else {
        ctx.error("This command needs a player.");
        return;
    };
    ctx.reply(crate::survival::survival_report(&player));
    if ctx.state.config.temporal_stability {
        let position = player.position();
        let map_y = ctx
            .state
            .world
            .official()
            .map(|official| official.map_size().1)
            .unwrap_or(256);
        let local = crate::survival::local_stability(
            ctx.state.config.seed,
            position.x,
            position.y,
            position.z,
            map_y,
            ctx.state.storms.strength(),
        ) + ctx.state.rifts.stability_offset(ctx.state, &position);
        ctx.reply(format!(
            "local stability target {:.0}% | storm {:.0}% | rift offset {:.0}%",
            local * 100.0,
            ctx.state.storms.strength() * 100.0,
            ctx.state.rifts.stability_offset(ctx.state, &position) * 100.0
        ));
    }
    let class = player
        .attributes_string("characterClass")
        .unwrap_or_else(|| ctx.state.classes.default_code().to_string());
    ctx.reply(format!(
        "character: {}",
        crate::survival::class_summary(ctx.state, &class)
    ));
}

fn cmd_class(ctx: &mut Ctx<'_>, args: &[String]) {
    let code = args
        .first()
        .cloned()
        .or_else(|| {
            ctx.handle
                .as_ref()
                .and_then(|player| player.attributes_string("characterClass"))
        })
        .unwrap_or_else(|| ctx.state.classes.default_code().to_string());
    ctx.reply(crate::survival::class_summary(ctx.state, &code));
    if args.is_empty() {
        ctx.reply(format!(
            "Available classes: {}. Use /player <name> allowcharselonce to choose again.",
            ctx.state.classes.codes().join(", ")
        ));
        let stats = ctx.state.classes.stats_for(&code);
        let mut entries: Vec<_> = stats
            .iter()
            .map(|(name, value)| format!("{name} {:.0}%", value * 100.0))
            .collect();
        entries.sort();
        if !entries.is_empty() {
            ctx.reply(format!("Trait stats: {}", entries.join(", ")));
        }
    }
}

fn kick_player(ctx: &Ctx<'_>, player: &PlayerHandle, reason: &str) {
    let frame: Arc<[u8]> = packets::frame(
        &packets::disconnect(reason),
        ctx.state.config.compress_packets(),
    )
    .into();
    player.outbound.push(Outbound::Frame(frame));
    player.outbound.close();
}

fn cmd_kick(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("kick") {
        return;
    }
    let Some(name) = args.first() else {
        ctx.reply("Usage: /kick <player> [reason]");
        return;
    };
    let Some(target) = find_player(ctx.state, name) else {
        ctx.error(format!("Player '{name}' is not online."));
        return;
    };
    let reason = if args.len() > 1 {
        message_from(&args[1..])
    } else {
        "Kicked by an operator".to_string()
    };
    kick_player(ctx, &target, &reason);
    ctx.reply(format!("Kicked {}: {reason}", target.name));
}

fn cmd_kickall(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("kick") {
        return;
    }
    let reason = if args.is_empty() {
        "Server shutting down for maintenance".to_string()
    } else {
        message_from(args)
    };
    let caller = ctx.handle.as_ref().map(|handle| handle.client_id);
    let players = ctx.state.world.players();
    let mut count = 0;
    for player in players {
        if Some(player.client_id) == caller {
            continue;
        }
        kick_player(ctx, &player, &reason);
        count += 1;
    }
    ctx.reply(format!("Kicked {count} player(s): {reason}"));
}

fn looks_like_duration(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    if lower == "permanent" || lower == "forever" {
        return true;
    }
    let digits = lower
        .trim_end_matches(|ch: char| ch.is_ascii_alphabetic())
        .parse::<i64>();
    let suffix = lower.trim_start_matches(|ch: char| ch.is_ascii_digit());
    digits.is_ok() && matches!(suffix, "" | "s" | "m" | "h" | "d" | "w")
}

fn cmd_ban(ctx: &mut Ctx<'_>, args: &[String], hard: bool) {
    if !ctx.require("ban") {
        return;
    }
    let Some(name) = args.first() else {
        ctx.reply("Usage: /ban <player> [duration] [reason]");
        return;
    };
    let online = find_player(ctx.state, name);
    let (uid, player_name) = match &online {
        Some(player) => (player.uid.clone(), player.name.clone()),
        None => (name.clone(), name.clone()),
    };
    let (duration, reason) = if hard {
        (0, message_from(&args[1..]))
    } else if args.len() > 1 && looks_like_duration(&args[1]) {
        (
            duration_seconds(&args[1]).unwrap_or(0),
            message_from(&args[2..]),
        )
    } else {
        (0, message_from(&args[1..]))
    };
    let until = if duration > 0 {
        Some(now_seconds() + duration)
    } else {
        None
    };
    ctx.state.world.add_ban(BanEntry {
        name: player_name.clone(),
        uid: uid.clone(),
        reason: reason.clone(),
        until,
        by: ctx.name.clone(),
    });
    if let Some(player) = &online {
        kick_player(
            ctx,
            player,
            &format!(
                "Banned{}. Reason: {}",
                until
                    .map(|until| format!(" for {}s", (until - now_seconds()).max(0)))
                    .unwrap_or_default(),
                if reason.is_empty() {
                    "no reason given"
                } else {
                    &reason
                }
            ),
        );
    }
    ctx.reply(format!(
        "Banned {player_name} ({uid}){}.",
        until
            .map(|until| format!(" for {}s", (until - now_seconds()).max(0)))
            .unwrap_or_else(|| " permanently".to_string())
    ));
}

fn cmd_unban(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("ban") {
        return;
    }
    let Some(name) = args.first() else {
        ctx.reply("Usage: /unban <player-or-uid>");
        return;
    };
    if ctx.state.world.remove_ban(name) {
        ctx.reply(format!("Removed ban for {name}."));
    } else {
        ctx.error(format!("No ban found for {name}."));
    }
}

fn cmd_banlist(ctx: &mut Ctx<'_>) {
    if !ctx.require("ban") {
        return;
    }
    let bans = ctx.state.world.bans();
    ctx.reply(format!("Bans: {}", bans.len()));
    for ban in bans {
        let expiry = ban
            .until
            .map(|until| format!("expires in {}s", (until - now_seconds()).max(0)))
            .unwrap_or_else(|| "permanent".to_string());
        ctx.reply(format!(
            "  {} ({}) | {expiry} | {} | by {}",
            ban.name, ban.uid, ban.reason, ban.by
        ));
    }
}

fn cmd_whitelist(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("whitelist") {
        return;
    }
    match args
        .first()
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        None | Some("list") => {
            ctx.reply(format!(
                "Whitelist is {} ({} entries):",
                if ctx.state.world.whitelist_enabled() {
                    "on"
                } else {
                    "off"
                },
                ctx.state.world.whitelist_entries().len()
            ));
            for entry in ctx.state.world.whitelist_entries() {
                ctx.reply(format!("  {entry}"));
            }
        }
        Some("on") => {
            ctx.state.world.set_whitelist_enabled(true);
            ctx.reply("Whitelist enabled.");
        }
        Some("off") => {
            ctx.state.world.set_whitelist_enabled(false);
            ctx.reply("Whitelist disabled.");
        }
        Some("add") => {
            let Some(token) = args.get(1) else {
                ctx.reply("Usage: /whitelist add <player-or-uid>");
                return;
            };
            let (uid, name) = match find_player(ctx.state, token) {
                Some(player) => (player.uid.clone(), player.name.clone()),
                None => (token.clone(), token.clone()),
            };
            ctx.state.world.add_whitelist(&uid);
            if !name.eq_ignore_ascii_case(&uid) {
                ctx.state.world.add_whitelist(&name);
            }
            ctx.reply(format!("Whitelisted {name} ({uid})."));
        }
        Some("remove") => {
            let Some(token) = args.get(1) else {
                ctx.reply("Usage: /whitelist remove <player-or-uid>");
                return;
            };
            let mut removed = ctx.state.world.remove_whitelist(token);
            if let Some(player) = find_player(ctx.state, token) {
                removed |= ctx.state.world.remove_whitelist(&player.uid);
                removed |= ctx.state.world.remove_whitelist(&player.name);
            }
            if removed {
                ctx.reply(format!("Removed {token} from the whitelist."));
            } else {
                ctx.error(format!("{token} is not whitelisted."));
            }
        }
        Some(other) => ctx.error(format!("Unknown whitelist subcommand '{other}'.")),
    }
}

async fn cmd_set_role(ctx: &mut Ctx<'_>, args: &[String], role: &str) {
    if !ctx.require("grantrevoke") {
        return;
    }
    let Some(name) = args.first() else {
        ctx.reply("Usage: /op <player> or /deop <player>");
        return;
    };
    let Some(target) = find_player(ctx.state, name) else {
        ctx.error(format!("Player '{name}' is not online."));
        return;
    };
    target.set_role(role);
    ctx.state.world.set_role(&target.uid, role);
    queue_own_player_data(ctx.state, &target);
    session::refresh_player_data_frames(ctx.state, &target);
    send_chat(
        ctx.state,
        &target,
        &format!("Your role is now '{role}'."),
        7,
    );
    ctx.reply(format!("Set {}'s role to '{role}'.", target.name));
}

fn cmd_mute(ctx: &mut Ctx<'_>, args: &[String], muted: bool) {
    if !ctx.require("mute") {
        return;
    }
    let Some(name) = args.first() else {
        ctx.reply(if muted {
            "Usage: /mute <player>"
        } else {
            "Usage: /unmute <player>"
        });
        return;
    };
    let Some(target) = find_player(ctx.state, name) else {
        ctx.error(format!("Player '{name}' is not online."));
        return;
    };
    target.set_muted(muted);
    ctx.state.world.set_muted(&target.uid, muted);
    ctx.reply(format!(
        "{} {}.",
        target.name,
        if muted { "muted" } else { "unmuted" }
    ));
}

async fn cmd_role(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    match args
        .first()
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        None | Some("list") => {
            ctx.reply("Roles:");
            for role in role_codes() {
                let privileges = privileges_for_role(&role);
                ctx.reply(format!(
                    "  {role}: {} privilege(s)",
                    if role == "admin" {
                        ALL_PRIVILEGES.len()
                    } else {
                        privileges.len()
                    }
                ));
            }
            let assigned = ctx.state.world.roles();
            if !assigned.is_empty() {
                ctx.reply(format!("Assigned roles: {}", assigned.len()));
                for (uid, role) in assigned.iter().take(40) {
                    ctx.reply(format!("  {uid} -> {role}"));
                }
                if assigned.len() > 40 {
                    ctx.reply(format!("  ... and {} more", assigned.len() - 40));
                }
            }
        }
        Some("privilege") => {
            let Some(role) = args.get(1) else {
                ctx.reply("Usage: /role privilege <role>");
                return;
            };
            if is_known_role(role) {
                ctx.reply(format!(
                    "{}: {}",
                    role,
                    if role.eq_ignore_ascii_case("admin") {
                        ALL_PRIVILEGES.join(", ")
                    } else {
                        privileges_for_role(role).join(", ")
                    }
                ));
            } else {
                ctx.error(format!("Unknown role '{role}'."));
            }
        }
        Some("set") => {
            if args.len() < 3 {
                ctx.reply("Usage: /role set <player> <role>");
                return;
            }
            let role = args[2].to_ascii_lowercase();
            if !is_known_role(&role) {
                ctx.error(format!(
                    "Unknown role '{role}'. Valid roles: {}",
                    role_codes().join(", ")
                ));
                return;
            }
            let role = role.as_str();
            let Some(target) = find_player(ctx.state, &args[1]) else {
                ctx.error(format!("Player '{}' is not online.", args[1]));
                return;
            };
            target.set_role(role);
            ctx.state.world.set_role(&target.uid, role);
            queue_own_player_data(ctx.state, &target);
            session::refresh_player_data_frames(ctx.state, &target);
            ctx.reply(format!("Set {}'s role to '{role}'.", target.name));
        }
        Some(token) => {
            if let Some(target) = find_player(ctx.state, token) {
                ctx.reply(format!("{} has role '{}'.", target.name, target.role()));
            } else if is_known_role(token) {
                ctx.reply(format!(
                    "{}: {}",
                    token,
                    if token.eq_ignore_ascii_case("admin") {
                        ALL_PRIVILEGES.join(", ")
                    } else {
                        privileges_for_role(token).join(", ")
                    }
                ));
            } else {
                ctx.error(format!("Unknown player or role '{token}'."));
            }
        }
    }
}

async fn cmd_player(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("grantrevoke") {
        return;
    }
    let Some(name) = args.first() else {
        ctx.reply(
            "Usage: /player <player> stats|gamemode|role|clearinv|wipedata|allowcharselonce|movespeed|entity",
        );
        return;
    };
    let Some(target) = find_player(ctx.state, name) else {
        ctx.error(format!("Player '{name}' is not online."));
        return;
    };
    match args.get(1).map(|value| value.to_ascii_lowercase()).as_deref() {
        Some("stats") => {
            for line in player_stats_lines(ctx.state, &target) {
                ctx.reply(line);
            }
        }
        Some("gamemode") | Some("gm") => {
            if let Some(mode_token) = args.get(2) {
                let Some(mode) = mode_id(mode_token) else {
                    ctx.error("Mode must be guest, survival, creative or spectator.");
                    return;
                };
                session::apply_game_mode(&target, mode);
                ctx.state.world.set_game_mode(&target.uid, mode);
                ctx.state.rifts.refresh_player(ctx.state, &target);
    ctx.state.storms.refresh_player(ctx.state, &target);
                ctx.state
                    .world
                    .set_move_speed(&target.uid, target.move_speed());
                queue_own_player_data(ctx.state, &target);
                session::refresh_player_data_frames(ctx.state, &target);
                session::broadcast_mode_change(ctx.state, &target);
                send_chat(
                    ctx.state,
                    &target,
                    &format!("Your game mode was set to '{}'.", mode_name(mode)),
                    7,
                );
                ctx.reply(format!(
                    "Set {}'s game mode to '{}'.",
                    target.name,
                    mode_name(mode)
                ));
            } else {
                ctx.reply(format!(
                    "{}'s game mode is '{}'.",
                    target.name,
                    mode_name(target.game_mode())
                ));
            }
        }
        Some("role") => {
            if let Some(role) = args.get(2) {
                let role = role.to_ascii_lowercase();
                if !is_known_role(&role) {
                    ctx.error(format!(
                        "Unknown role '{role}'. Valid roles: {}",
                        role_codes().join(", ")
                    ));
                    return;
                }
                let role = role.as_str();
                target.set_role(role);
                ctx.state.world.set_role(&target.uid, role);
                queue_own_player_data(ctx.state, &target);
                session::refresh_player_data_frames(ctx.state, &target);
                ctx.reply(format!("Set {}'s role to '{role}'.", target.name));
            } else {
                ctx.reply(format!("{} has role '{}'.", target.name, target.role()));
            }
        }
        Some("clearinv") => {
            target.with_inventory(|inventory| inventory.clear_all());
            let _ = sync_inventory_kinds(
                &target.outbound,
                ctx.state,
                &target,
                &["hotbar", "backpack", "character", "craftinggrid", "mouse"],
            )
            .await;
            ctx.reply(format!("Cleared {}'s inventory.", target.name));
        }
        Some("wipedata") => {
            target.with_inventory(|inventory| inventory.clear_all());
            ctx.state.world.clear_character(&target.uid);
            ctx.state.world.unset_player_spawn(&target.uid);
            target.set_role("survival");
            ctx.state.world.set_role(&target.uid, "survival");
            let _ = sync_inventory_kinds(
                &target.outbound,
                ctx.state,
                &target,
                &["hotbar", "backpack", "character", "craftinggrid", "mouse"],
            )
            .await;
            kick_player(ctx, &target, "Player data wiped; please reconnect.");
            ctx.reply(format!(
                "Wiped {}'s inventory, character and spawn data; player was disconnected.",
                target.name
            ));
        }
        Some("allowcharselonce") | Some("acso") => {
            ctx.state.world.clear_character(&target.uid);
            send_chat(
                ctx.state,
                &target,
                "You may choose your character again on the next connection.",
                7,
            );
            ctx.reply(format!(
                "Allowed {} to select a character again on next join.",
                target.name
            ));
        }
        Some("movespeed") => {
            let Some(value) = args.get(2).and_then(|value| value.parse::<f32>().ok()) else {
                ctx.reply("Usage: /player <player> movespeed <multiplier>");
                return;
            };
            if value <= 0.0 {
                ctx.error("Move speed must be positive.");
                return;
            }
            let serialized = (value * 64.0).round() as i32;
            target.set_move_speed(serialized);
            ctx.state.world.set_move_speed(&target.uid, serialized);
            queue_own_player_data(ctx.state, &target);
            session::refresh_player_data_frames(ctx.state, &target);
            session::broadcast_mode_change(ctx.state, &target);
            ctx.reply(format!(
                "Set {}'s move speed to {:.2}x.",
                target.name, value
            ));
        }
        Some("entity") => {
            let Some(attribute) = args.get(2) else {
                ctx.reply("Usage: /player <player> entity <attribute> [value]");
                return;
            };
            let value = args.get(3).and_then(|value| value.parse::<f32>().ok());
            match attribute.to_ascii_lowercase().as_str() {
                "health" => {
                    if let Some(value) = value {
                        if value <= 0.0 {
                            apply_player_damage(
                                ctx.state,
                                &target,
                                &format!("{} (command)", ctx.name),
                                100_000.0,
                            );
                        } else if value >= target.max_health_value() {
                            target.revive();
                        } else {
                            let damage = (target.health_value() - value).max(0.01);
                            apply_player_damage(
                                ctx.state,
                                &target,
                                &format!("{} (command)", ctx.name),
                                damage,
                            );
                        }
                    }
                    if let Some(frame) = target.attributes_frame() {
                        target.outbound.push(Outbound::Frame(frame));
                    }
                    ctx.reply(format!(
                        "{} health: {:.1}/{:.1}",
                        target.name,
                        target.health_value(),
                        target.max_health_value()
                    ));
                }
                "hunger" | "saturation" => {
                    if let Some(value) = value {
                        target.with_survival(|survival| {
                            survival.saturation = value.max(0.0).min(survival.max_saturation);
                        });
                        crate::survival::publish_now(&target, ctx.state.world.total_seconds());
                        ctx.reply(format!("Set {}'s saturation to {value}.", target.name));
                    } else {
                        ctx.reply("Usage: /player <player> entity hunger <value>");
                    }
                }
                "temperature" => {
                    if let Some(value) = value {
                        target.with_survival(|survival| {
                            survival.body_temp = value.clamp(31.0, 45.0);
                        });
                        crate::survival::publish_now(&target, ctx.state.world.total_seconds());
                        ctx.reply(format!("Set {}'s temperature to {value}.", target.name));
                    } else {
                        ctx.reply("Usage: /player <player> entity temperature <value>");
                    }
                }
                other => ctx.reply(format!(
                    "Unsupported player attribute '{other}'. Supported: health, hunger, temperature."
                )),
            }
        }
        Some("privilege") => {
            let Some(action) = args.get(2).map(|value| value.to_ascii_lowercase()) else {
                ctx.reply(format!(
                    "{} role '{}' privileges: {}",
                    target.name,
                    target.role(),
                    player_privileges(&target).join(", ")
                ));
                return;
            };
            if action == "list" {
                ctx.reply(format!(
                    "{} privileges: {}",
                    target.name,
                    player_privileges(&target).join(", ")
                ));
                return;
            }
            let Some(privilege) = args.get(3) else {
                ctx.reply(
                    "Usage: /player <player> privilege <grant|revoke|deny|removedeny> <privilege>",
                );
                return;
            };
            if !ALL_PRIVILEGES.iter().any(|known| known == privilege) {
                ctx.error(format!("Unknown privilege '{privilege}'."));
                return;
            }
            let mut extra = target.extra_privileges();
            let mut denied = target.denied_privileges();
            match action.as_str() {
                "grant" => {
                    denied.retain(|value| value != privilege);
                    if !extra.iter().any(|value| value == privilege) {
                        extra.push(privilege.clone());
                    }
                }
                "revoke" => extra.retain(|value| value != privilege),
                "deny" => {
                    extra.retain(|value| value != privilege);
                    if !denied.iter().any(|value| value == privilege) {
                        denied.push(privilege.clone());
                    }
                }
                "removedeny" => denied.retain(|value| value != privilege),
                other => {
                    ctx.error(format!("Unknown privilege action '{other}'."));
                    return;
                }
            }
            target.set_extra_privileges(extra.clone());
            target.set_denied_privileges(denied.clone());
            ctx.state.world.set_player_privileges(&target.uid, extra);
            ctx.state.world.set_denied_privileges(&target.uid, denied);
            queue_own_player_data(ctx.state, &target);
            session::refresh_player_data_frames(ctx.state, &target);
            ctx.reply(format!(
                "{} {} privilege '{}'.",
                action,
                target.name,
                privilege
            ));
        }
        Some("whitelist") => {
            let add = args.get(2).and_then(|value| parse_bool(value)).unwrap_or(true);
            if add {
                ctx.state.world.add_whitelist(&target.uid);
                ctx.state.world.add_whitelist(&target.name);
                ctx.reply(format!("Whitelisted {}.", target.name));
            } else if ctx.state.world.remove_whitelist(&target.uid) {
                ctx.reply(format!("Removed {} from the whitelist.", target.name));
            } else {
                ctx.error(format!("{} is not whitelisted.", target.name));
            }
        }
        _ => ctx.reply(
            "Usage: /player <player> stats|gamemode|role|clearinv|wipedata|allowcharselonce|movespeed|entity|privilege|whitelist",
        ),
    }
}

fn cmd_spawn_mob(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    let Some(code) = args.first() else {
        ctx.reply("Usage: /spawnmob <entity-code> [count]");
        ctx.reply("Use /moblist to list codes.");
        return;
    };
    if ctx.state.mobs.definition(code).is_none() {
        // Accept a code with a variant prefix, e.g. /spawnmob drifter.
        let candidates: Vec<String> = ctx
            .state
            .mobs
            .definition_codes()
            .into_iter()
            .filter(|candidate| candidate.starts_with(code.as_str()))
            .collect();
        if candidates.is_empty() {
            ctx.error(format!("Unknown mob code '{code}'. Try /moblist {code}."));
            return;
        }
        ctx.reply(format!(
            "'{code}' matches {} variants; use one of: {}",
            candidates.len(),
            candidates
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
        return;
    }
    let count = args
        .get(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, 16);
    let base = ctx
        .caller_position()
        .unwrap_or_else(|| configured_spawn(ctx.state));
    let yaw = base.yaw;
    let position = Position {
        x: base.x - yaw.sin() as f64 * 2.5,
        y: base.y + 0.2,
        z: base.z - yaw.cos() as f64 * 2.5,
        yaw,
        pitch: 0.0,
    };
    let spawned = ctx.state.mobs.spawn_group(code, position, count);
    if spawned.is_empty() {
        ctx.error("The mob could not be spawned.");
    } else {
        ctx.reply(format!(
            "Spawned {}x {} (entity {}).",
            spawned.len(),
            code,
            spawned[0].entity_id
        ));
    }
}

fn cmd_mob_list(ctx: &mut Ctx<'_>, args: &[String]) {
    let filter = args.first().map(|value| value.to_ascii_lowercase());
    let mut codes = ctx.state.mobs.definition_codes();
    if let Some(filter) = filter.as_deref() {
        codes.retain(|code| code.to_ascii_lowercase().contains(filter));
    }
    if codes.is_empty() {
        ctx.reply("No matching mob codes.");
        return;
    }
    ctx.reply(format!(
        "{} mob definition(s), {} natural spawner(s){}:",
        codes.len(),
        ctx.state.mobs.natural_count(),
        filter
            .as_deref()
            .map(|filter| format!(" matching '{filter}'"))
            .unwrap_or_default()
    ));
    for code in codes.iter().take(80) {
        if let Some(def) = ctx.state.mobs.definition(code) {
            let kind = if def.hostile {
                "hostile"
            } else if def.aquatic {
                "aquatic"
            } else if def.flying {
                "flying"
            } else {
                "land"
            };
            ctx.reply(format!(
                "  {code}  hp={:.0} {} {}",
                def.health,
                kind,
                if def.natural { "natural" } else { "manual" }
            ));
        }
    }
    if codes.len() > 80 {
        ctx.reply(format!("  ... and {} more", codes.len() - 80));
    }
}

fn cmd_clear_mobs(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    let origin = ctx.caller_position();
    let radius = args
        .first()
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0);
    let mut removed = 0usize;
    for id in ctx.state.mobs.ids() {
        let Some(position) = ctx.state.mobs.position(id) else {
            continue;
        };
        if radius > 0.0 {
            let Some(origin) = origin else {
                ctx.error("A radius requires a player or console position.");
                return;
            };
            let dx = position.x - origin.x;
            let dy = position.y - origin.y;
            let dz = position.z - origin.z;
            if dx * dx + dy * dy + dz * dz > radius * radius {
                continue;
            }
        }
        if ctx.state.mobs.remove(id).is_some() {
            removed += 1;
            let frame: Arc<[u8]> = packets::frame(
                &packets::entity_despawn(vec![id], 6),
                ctx.state.config.compress_packets(),
            )
            .into();
            ctx.state
                .world
                .broadcast_around(position, 96.0, frame, None);
        }
    }
    ctx.reply(format!("Removed {removed} mob(s)."));
}

fn cmd_dev(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    if args.first().map(String::as_str) != Some("elevator") {
        ctx.reply("Usage: /dev elevator <sen <network> <entity-id>|sbn <network> <x> <y> <z> [offset]|list>");
        return;
    }
    match args
        .get(1)
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        Some("sen") | Some("set-entity-net") => {
            let (Some(network), Some(entity_id)) = (
                args.get(2).filter(|value| !value.is_empty()),
                args.get(3).and_then(|value| value.parse::<i64>().ok()),
            ) else {
                ctx.reply("Usage: /dev elevator sen <network> <entity-id>");
                return;
            };
            if ctx.state.generic.set_elevator_network(entity_id, network) {
                ctx.reply(format!(
                    "Elevator entity {entity_id} is now on network '{network}'."
                ));
            } else {
                ctx.error(format!("Entity {entity_id} is not an elevator."));
            }
        }
        Some("sbn") | Some("set-block-net") => {
            let Some(network) = args.get(2).filter(|value| !value.is_empty()) else {
                ctx.reply("Usage: /dev elevator sbn <network> <x> <y> <z> [offset]");
                return;
            };
            let pos = (
                args.get(3).and_then(|value| value.parse::<i32>().ok()),
                args.get(4).and_then(|value| value.parse::<i32>().ok()),
                args.get(5).and_then(|value| value.parse::<i32>().ok()),
            );
            let (Some(x), Some(y), Some(z)) = pos else {
                ctx.reply("Usage: /dev elevator sbn <network> <x> <y> <z> [offset]");
                return;
            };
            let offset = args
                .get(6)
                .and_then(|value| value.parse::<i32>().ok())
                .unwrap_or(-1);
            if crate::session::set_elevator_control_binding(ctx.state, (x, y, z), network, offset) {
                ctx.reply(format!(
                    "Elevator control at {x}/{y}/{z} set to network '{network}' offset {offset}."
                ));
            } else {
                ctx.error(format!("No elevatorcontrol block at {x}/{y}/{z}."));
            }
        }
        Some("list") | None => {
            let networks = ctx.state.generic.elevator_networks_snapshot();
            if networks.is_empty() {
                ctx.reply("No elevator networks.");
            }
            for (network, entity_id, controls) in networks {
                ctx.reply(format!(
                    "  '{network}' entity={} stops={controls:?}",
                    entity_id
                        .map(|id| id.to_string())
                        .unwrap_or_else(|| "-".to_string())
                ));
            }
        }
        Some(other) => ctx.error(format!(
            "Unknown /dev elevator subcommand '{other}'. Use sen, sbn or list."
        )),
    }
}

fn cmd_entity(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    match args
        .first()
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        Some("debug") => {
            // `/entity debug <bool>` toggles `EntityDebugMode`.
            let on = match args
                .get(1)
                .map(|value| value.to_ascii_lowercase())
                .as_deref()
            {
                Some("1" | "true" | "on" | "yes") => true,
                Some("0" | "false" | "off" | "no") => false,
                _ => {
                    ctx.reply("Usage: /entity debug <on|off>");
                    return;
                }
            };
            ctx.state.mobs.set_entity_debug_mode(on);
            ctx.reply(format!(
                "Ok, entity debug mode is now {}",
                if on { "on" } else { "off" }
            ));
        }
        Some("find") => {
            let Some(id) = args.get(1).and_then(|value| value.parse::<i64>().ok()) else {
                ctx.reply("Usage: /entity find <entity-id>");
                return;
            };
            if let (Some(code), Some(position)) =
                (ctx.state.mobs.code(id), ctx.state.mobs.position(id))
            {
                ctx.reply(format!(
                    "  mob {id} | {code} | {:.1}/{:.1}/{:.1} | yaw {:.1}°",
                    position.x,
                    position.y,
                    position.z,
                    position.yaw.to_degrees()
                ));
            } else {
                ctx.reply(format!("Entity {id} is not a live mob."));
            }
        }
        None | Some("list") => {
            let players = ctx.state.world.players();
            ctx.reply(format!(
                "Entities: {} players, {} mobs, {} generic, {} ground items, {} projectiles",
                players.len(),
                ctx.state.mobs.count(),
                ctx.state.generic.count(),
                ctx.state.entities.item_count(),
                ctx.state.projectiles.count()
            ));
            let mut players = players;
            players.sort_by_key(|player| player.entity_id);
            for player in players.iter().take(40) {
                ctx.reply(format!(
                    "  player {} | {} | {:.1}/{:.1}/{:.1}",
                    player.entity_id,
                    player.name,
                    player.position().x,
                    player.position().y,
                    player.position().z
                ));
            }
            if players.len() > 40 {
                ctx.reply(format!("  ... and {} more players", players.len() - 40));
            }
            let mobs = ctx.state.mobs.ids();
            for id in mobs.iter().take(40) {
                if let (Some(code), Some(position)) =
                    (ctx.state.mobs.code(*id), ctx.state.mobs.position(*id))
                {
                    ctx.reply(format!(
                        "  mob {id} | {code} | {:.1}/{:.1}/{:.1}",
                        position.x, position.y, position.z
                    ));
                }
            }
            if mobs.len() > 40 {
                ctx.reply(format!("  ... and {} more mobs", mobs.len() - 40));
            }
            let generic = ctx.state.generic.ids();
            for id in generic.iter().take(40) {
                if let (Some(code), Some(position)) =
                    (ctx.state.generic.code(*id), ctx.state.generic.position(*id))
                {
                    ctx.reply(format!(
                        "  entity {id} | {code} | {:.1}/{:.1}/{:.1}",
                        position.x, position.y, position.z
                    ));
                }
            }
            if generic.len() > 40 {
                ctx.reply(format!(
                    "  ... and {} more generic entities",
                    generic.len() - 40
                ));
            }
            let items = ctx.state.entities.item_ids();
            if !items.is_empty() {
                ctx.reply(format!(
                    "  item ids: {}",
                    items
                        .iter()
                        .take(40)
                        .map(i64::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            let projectiles = ctx.state.projectiles.ids();
            if !projectiles.is_empty() {
                ctx.reply(format!(
                    "  projectile ids: {}",
                    projectiles
                        .iter()
                        .take(40)
                        .map(i64::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        Some("remove") => {
            let Some(id) = args.get(1).and_then(|value| value.parse::<i64>().ok()) else {
                ctx.reply("Usage: /entity remove <entity-id>");
                return;
            };
            if let Some(position) = ctx.state.mobs.position(id) {
                ctx.state.mobs.remove(id);
                let frame: Arc<[u8]> = packets::frame(
                    &packets::entity_despawn(vec![id], 6),
                    ctx.state.config.compress_packets(),
                )
                .into();
                ctx.state
                    .world
                    .broadcast_around(position, 96.0, frame, None);
                ctx.reply(format!("Removed mob entity {id}."));
                return;
            }
            if let Some(position) = ctx.state.entities.item_position(id) {
                ctx.state.entities.remove_item(id);
                let frame: Arc<[u8]> = packets::frame(
                    &packets::entity_despawn(vec![id], 7),
                    ctx.state.config.compress_packets(),
                )
                .into();
                ctx.state
                    .world
                    .broadcast_around(position, 64.0, frame, None);
                ctx.reply(format!("Removed item entity {id}."));
                return;
            }
            if let Some(position) = ctx.state.projectiles.position(id) {
                ctx.state.projectiles.remove(id);
                let frame: Arc<[u8]> = packets::frame(
                    &packets::entity_despawn(vec![id], 7),
                    ctx.state.config.compress_packets(),
                )
                .into();
                ctx.state
                    .world
                    .broadcast_around(position, 96.0, frame, None);
                ctx.reply(format!("Removed projectile {id}."));
                return;
            }
            if let Some(position) = ctx.state.generic.remove(id) {
                let frame: Arc<[u8]> = packets::frame(
                    &packets::entity_despawn(vec![id], 7),
                    ctx.state.config.compress_packets(),
                )
                .into();
                ctx.state
                    .world
                    .broadcast_around(position, 96.0, frame, None);
                ctx.reply(format!("Removed generic entity {id}."));
                return;
            }
            ctx.error(format!("No managed entity with id {id}."));
        }
        Some("spawn") => {
            let Some(code) = args.get(1) else {
                ctx.reply("Usage: /entity spawn <entity-code> [count|block-code] [count]");
                ctx.reply("Examples: /entity spawn boat-sailed-oak, /entity spawn blockfalling rock-granite");
                return;
            };
            let Some(assets) = ctx.state.assets.as_ref() else {
                ctx.error("Entity assets are not loaded.");
                return;
            };
            let exact = assets.entity_by_code(code).is_some();
            let resolved_code = if exact {
                code.to_string()
            } else {
                let candidates: Vec<String> = assets
                    .assets
                    .entities
                    .iter()
                    .filter_map(|entity| entity.code.as_ref())
                    .filter(|candidate| candidate.starts_with(code.as_str()))
                    .cloned()
                    .collect();
                if candidates.is_empty() {
                    ctx.error(format!("Unknown entity code '{code}'."));
                    return;
                }
                if candidates.len() > 1 {
                    ctx.reply(format!(
                        "'{code}' matches {} variants; use one of: {}",
                        candidates.len(),
                        candidates
                            .iter()
                            .take(12)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                    return;
                }
                candidates[0].clone()
            };
            let class = crate::generic_entities::class_for_code(Some(assets), &resolved_code)
                .unwrap_or_default();
            let mut arg_index = 2;
            let mut block_code = None;
            let mut count = 1usize;
            if class == "EntityBlockfalling" {
                if let Some(value) = args.get(arg_index) {
                    if value.parse::<usize>().is_err() {
                        block_code = Some(value.as_str());
                        arg_index += 1;
                    }
                }
            }
            if let Some(value) = args
                .get(arg_index)
                .and_then(|value| value.parse::<usize>().ok())
            {
                count = value.clamp(1, 16);
            }
            let base = ctx
                .caller_position()
                .unwrap_or_else(|| configured_spawn(ctx.state));
            let position = Position {
                x: base.x - base.yaw.sin() as f64 * 2.5,
                y: base.y + 0.2,
                z: base.z - base.yaw.cos() as f64 * 2.5,
                yaw: base.yaw,
                pitch: 0.0,
            };
            if ctx.state.mobs.definition(&resolved_code).is_some() {
                let spawned = ctx.state.mobs.spawn_group(&resolved_code, position, count);
                if spawned.is_empty() {
                    ctx.error("The mob could not be spawned.");
                } else {
                    ctx.reply(format!(
                        "Spawned {}x {} (entity {}).",
                        spawned.len(),
                        resolved_code,
                        spawned[0].entity_id
                    ));
                }
                return;
            }
            if !crate::generic_entities::supports_code(Some(assets), &resolved_code) {
                ctx.error(format!(
                    "'{resolved_code}' is class '{class}', which is not a generic non-mob entity. \
                     Living/agent entities use /spawnmob; items, projectiles and thrown entities are spawned by gameplay."
                ));
                return;
            }
            let mut ids = Vec::new();
            for index in 0..count {
                let spawn_position = Position {
                    x: position.x + index as f64 * 0.4,
                    ..position
                };
                if let Some(spawn) =
                    ctx.state
                        .generic
                        .spawn(&resolved_code, spawn_position, block_code)
                {
                    ctx.state
                        .world
                        .broadcast_around(spawn.position, 96.0, spawn.spawn_frame, None);
                    ids.push(spawn.entity_id);
                }
            }
            if ids.is_empty() {
                ctx.error("The entity could not be spawned.");
            } else {
                ctx.reply(format!(
                    "Spawned {}x {} (entity {}).",
                    ids.len(),
                    resolved_code,
                    ids[0]
                ));
            }
        }
        Some("stopanim") => ctx.reply("Animation control is not exposed by this server build."),
        Some(other) => ctx.error(format!("Unknown entity subcommand '{other}'.")),
    }
}

async fn cmd_executeas(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    let Some(name) = args.first() else {
        ctx.reply("Usage: /executeas <player> <command...>");
        return;
    };
    let Some(target) = find_player(ctx.state, name) else {
        ctx.error(format!("Player '{name}' is not online."));
        return;
    };
    if args.len() < 2 {
        ctx.reply("Usage: /executeas <player> <command...>");
        return;
    }
    let command_line = message_from(&args[1..]);
    let mut inner = Ctx {
        state: ctx.state,
        handle: Some(Arc::clone(&target)),
        name: target.name.clone(),
        is_console: false,
        role: target.role(),
        replies: Vec::new(),
        shutdown: None,
        hard: false,
        macro_depth: 0,
        block_pos: None,
    };
    let result = Box::pin(dispatch(&mut inner, &command_line)).await;
    ctx.replies.extend(result.replies);
    if result.shutdown.is_some() {
        ctx.shutdown = result.shutdown;
        ctx.hard = result.hard;
    }
}

async fn cmd_save(ctx: &mut Ctx<'_>) {
    if !ctx.require("controlserver") {
        return;
    }
    let state = Arc::clone(&ctx.state);
    // The writable vanilla save is canonical for player state when present.
    // Flush it before the world blob so an explicit /save also protects seed
    // consumption, inventory changes and player positions across a restart.
    crate::save_vanilla_state(Arc::clone(&state)).await;
    match tokio::task::spawn_blocking(move || {
        crate::persistence::save_state(&state)?;
        state.world.save()
    })
    .await
    {
        Ok(Ok(())) => ctx.reply("World and live entities saved."),
        Ok(Err(err)) => ctx.error(format!("Save failed: {err:#}")),
        Err(err) => ctx.error(format!("Save task failed: {err}")),
    }
}

fn cmd_stop(ctx: &mut Ctx<'_>, args: &[String], hard: bool) {
    if !ctx.require("controlserver") {
        return;
    }
    let code = args
        .first()
        .and_then(|value| value.parse::<i32>().ok())
        .unwrap_or(0);
    ctx.shutdown = Some(code);
    ctx.hard = hard;
    ctx.reply(if hard {
        "Hard stop requested; the world will not be saved."
    } else {
        "Stopping server after saving the world."
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use clap::Parser;

    #[test]
    fn world_position_coordinates_are_map_relative() {
        let center = 512_000.0;
        assert_eq!(parse_coordinate("499", 0.0, center).unwrap(), 512_499.0);
        assert_eq!(parse_coordinate("113", 0.0, 0.0).unwrap(), 113.0);
        assert_eq!(parse_coordinate("-316", 0.0, center).unwrap(), 511_684.0);
        assert_eq!(parse_coordinate("=499", 0.0, center).unwrap(), 499.0);
        assert_eq!(
            parse_coordinate("~-5", 512_000.0, center).unwrap(),
            511_995.0
        );
        assert_eq!(parse_coordinate("~", 100.0, center).unwrap(), 100.0);
    }

    #[test]
    fn waypoint_colors_match_dotnet_color_parsing() {
        assert_eq!(parse_waypoint_color("#F9D0DC").unwrap() as u32, 0xFFF9D0DC);
        assert_eq!(parse_waypoint_color("#00FF00").unwrap() as u32, 0xFF00FF00);
        assert_eq!(parse_waypoint_color("red").unwrap() as u32, 0xFFFF0000);
        assert_eq!(
            parse_waypoint_color("Transparent").unwrap() as u32,
            0xFFFFFFFF
        );
        // Color.FromName returns an empty color for unknown names; AddWp then
        // forces it opaque.
        assert_eq!(
            parse_waypoint_color("definitely-not-a-color").unwrap() as u32,
            0xFF000000
        );
        assert!(parse_waypoint_color("#xyz").is_err());
    }

    #[test]
    fn splits_quoted_arguments() {
        assert_eq!(
            split_args(r#"giveitem "gear-axe" 2 "Some Player""#),
            vec!["giveitem", "gear-axe", "2", "Some Player"]
        );
        assert_eq!(
            split_args("announce hello   world"),
            vec!["announce", "hello", "world"]
        );
    }

    #[test]
    fn parses_ban_durations() {
        assert_eq!(duration_seconds("30m"), Some(1_800));
        assert_eq!(duration_seconds("2h"), Some(7_200));
        assert_eq!(duration_seconds("7d"), Some(604_800));
        assert_eq!(duration_seconds("permanent"), Some(0));
        assert_eq!(duration_seconds("nonsense"), None);
        assert!(looks_like_duration("7d"));
        assert!(!looks_like_duration("griefing"));
    }

    #[test]
    fn privilege_roles_are_consistent() {
        assert!(role_has_privilege("admin", "controlserver"));
        assert!(role_has_privilege("survival", "build"));
        assert!(!role_has_privilege("survival", "controlserver"));
        assert!(role_has_privilege("creative", "give"));
        assert_eq!(mode_name(mode_id("creative").unwrap()), "creative");
        assert_eq!(mode_id("sp"), Some(3));
    }

    #[test]
    fn imported_vanilla_roles_drive_privileges_and_listing() {
        crate::roles::install(&serde_json::json!([
            {
                "Code": "builder",
                "Name": "Builder",
                "PrivilegeLevel": 40,
                "Privileges": ["chat", "build", "give"]
            }
        ]))
        .unwrap();
        assert_eq!(
            privileges_for_role("Builder"),
            vec!["build", "chat", "give"]
        );
        assert!(is_known_role("builder"));
        assert!(role_codes().iter().any(|code| code == "builder"));
        assert!(role_has_privilege("builder", "build"));
        assert!(!role_has_privilege("builder", "controlserver"));
        crate::roles::reset();
    }

    #[tokio::test]
    async fn entity_spawn_supports_generic_non_mob_entities() {
        let dir = std::env::temp_dir().join(format!("vs-commands-generic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let assets = std::sync::Arc::new(
            vs_assets::AssetRegistry::load(std::path::Path::new("../../data/serverassets.frame"))
                .or_else(|_| {
                    vs_assets::AssetRegistry::load(std::path::Path::new("data/serverassets.frame"))
                })
                .expect("asset registry"),
        );
        let config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        let state = Arc::new(session::ServerState::new(
            config,
            crate::fixtures::Fixtures::default(),
            Some(assets),
            Arc::new(crate::world::World::load(&dir, false)),
            Arc::new(crate::metrics::Metrics::default()),
            None,
        ));
        let spawn = execute_console(&state, "entity spawn boat-sailed-oak").await;
        assert!(
            spawn
                .replies
                .iter()
                .any(|line| line.contains("Spawned 1x boat-sailed-oak")),
            "{:?}",
            spawn.replies
        );
        assert_eq!(state.generic.count(), 1);
        let list = execute_console(&state, "entity list").await;
        assert!(list
            .replies
            .iter()
            .any(|line| line.contains("boat-sailed-oak")));
        let id = state.generic.ids()[0];
        let remove = execute_console(&state, &format!("entity remove {id}")).await;
        assert!(remove
            .replies
            .iter()
            .any(|line| line.contains("Removed generic entity")));
        assert_eq!(state.generic.count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn macros_are_created_persisted_and_executed() {
        let dir = std::env::temp_dir().join(format!("vs-commands-macro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("serverconfig.json");
        let config = Config::parse_from([
            "vs-server",
            "--config",
            config_path.to_str().expect("config path"),
        ]);
        let state = Arc::new(session::ServerState::new(
            config,
            crate::fixtures::Fixtures::default(),
            None,
            Arc::new(crate::world::World::load(&dir, false)),
            Arc::new(crate::metrics::Metrics::default()),
            None,
        ));
        let add = execute_console(&state, "macro addcmd announce hello {param1}").await;
        assert!(add
            .replies
            .iter()
            .any(|line| line.contains("command added")));
        execute_console(&state, "macro desc Greets someone").await;
        execute_console(&state, "macro priv controlserver").await;
        let save = execute_console(&state, "macro save greet").await;
        assert!(
            save.replies
                .iter()
                .any(|line| line.contains("command created")),
            "{:?}",
            save.replies
        );
        assert!(dir.join("servermacros.json").exists());

        let run = execute_console(&state, "greet world").await;
        assert!(
            run.replies
                .iter()
                .any(|line| line.contains("Macro executed. 1/1")),
            "{:?}",
            run.replies
        );

        // Macro names cannot shadow a built-in command.
        execute_console(&state, "macro addcmd announce x").await;
        execute_console(&state, "macro priv controlserver").await;
        let conflict = execute_console(&state, "macro save give").await;
        assert!(conflict
            .replies
            .iter()
            .any(|line| line.contains("already taken")));

        let delete = execute_console(&state, "macro delete greet").await;
        assert!(delete
            .replies
            .iter()
            .any(|line| line.contains("macro deleted")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn chunk_forceload_generates_the_requested_columns() {
        let dir = std::env::temp_dir().join(format!("vs-commands-chunk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        let state = Arc::new(session::ServerState::new(
            config,
            crate::fixtures::Fixtures::default(),
            None,
            Arc::new(crate::world::World::load(&dir, false)),
            Arc::new(crate::metrics::Metrics::default()),
            None,
        ));
        let reply = execute_console(&state, "chunk forceload 512000 512000 512031 512031").await;
        assert!(
            reply
                .replies
                .iter()
                .any(|line| line.contains("force load 1 chunk columns (8 chunks generated)")),
            "{:?}",
            reply.replies
        );
        assert!(state.chunks.chunk_count() >= 8);
        let usage = execute_console(&state, "chunk forceload 1 2").await;
        assert!(usage
            .replies
            .iter()
            .any(|line| line.contains("Usage: /chunk forceload")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn wgen_toggles_and_deletion_report_vanilla_messages() {
        let dir = std::env::temp_dir().join(format!("vs-commands-wgen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server", "--flat-world", "--ground-y", "100"]);
        let state = Arc::new(session::ServerState::new(
            config,
            crate::fixtures::Fixtures::default(),
            None,
            Arc::new(crate::world::World::load(&dir, false)),
            Arc::new(crate::metrics::Metrics::default()),
            None,
        ));
        let deco = execute_console(&state, "wgen decopass").await;
        assert!(deco
            .replies
            .iter()
            .any(|line| line.contains("Decopass now off")));
        assert!(!state.chunks.decoration());
        let auto = execute_console(&state, "wgen autogen false").await;
        assert!(auto
            .replies
            .iter()
            .any(|line| line.contains("Autogen now off")));
        assert!(!state.chunks.auto_generate());
        let trees = execute_console(&state, "wgen gt 1").await;
        assert!(trees
            .replies
            .iter()
            .any(|line| line.contains("Generate trees now on")));

        // Flat worlds have no writable official save, matching a world that
        // cannot delete chunk rows.
        let del = execute_console(&state, "wgen delrange 0 0 1 1").await;
        assert!(
            del.replies
                .iter()
                .any(|line| line.contains("no writable official save")),
            "{:?}",
            del.replies
        );
        assert!(wgen_range("51").is_none());
        assert_eq!(wgen_range("7"), Some(7));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn console_commands_produce_output() {
        let dir = std::env::temp_dir().join(format!("vs-commands-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::parse_from(["vs-server"]);
        let state = Arc::new(session::ServerState::new(
            config,
            crate::fixtures::Fixtures::default(),
            None,
            Arc::new(crate::world::World::load(&dir, false)),
            Arc::new(crate::metrics::Metrics::default()),
            None,
        ));
        let help = execute_console(&state, "help give").await;
        assert!(help.replies.iter().any(|line| line.contains("/give")));
        let info = execute_console(&state, "info").await;
        assert!(info
            .replies
            .iter()
            .any(|line| line.contains("Vintage Story")));
        let before = state.world.total_seconds();
        let time = execute_console(&state, "time add 60").await;
        assert!(time
            .replies
            .iter()
            .any(|line| line.contains("World time set")));
        assert_eq!(state.world.total_seconds(), before + 60);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Vanilla `OptionalFloat` argument.
fn npc_opt_float(args: &[String], index: usize, default: f32, name: &str) -> Result<f32, String> {
    match args.get(index) {
        None => Ok(default),
        Some(value) => value
            .parse::<f32>()
            .map_err(|_| format!("Argument {name}: Not a number")),
    }
}

fn npc_float(args: &[String], index: usize, name: &str) -> Result<f32, String> {
    match args.get(index) {
        None => Err(format!("Missing argument {name}")),
        Some(value) => value
            .parse::<f32>()
            .map_err(|_| format!("Argument {name}: Not a number")),
    }
}

fn npc_int(args: &[String], index: usize, name: &str) -> Result<i32, String> {
    match args.get(index) {
        None => Err(format!("Missing argument {name}")),
        Some(value) => value
            .parse::<i32>()
            .map_err(|_| format!("Argument {name}: Not an integer")),
    }
}

/// `NpcControl.TryGetCurrentEntity`.
fn npc_current(ctx: &mut Ctx<'_>) -> Option<i64> {
    let player = ctx.current_player()?;
    match ctx.state.mobs.selected_npc(&player.uid) {
        None | Some(0) => {
            ctx.reply("Select a npc first");
            None
        }
        Some(id) if ctx.state.mobs.is_npc(id) => Some(id),
        Some(_) => {
            ctx.reply("No such npc with this id found");
            None
        }
    }
}

/// Builds the command for `enqueue`/`exec` `tp|goto|navigate|playanim|lookat`.
fn npc_parse_command(
    ctx: &Ctx<'_>,
    sub: &str,
    args: &[String],
    exec: bool,
) -> Result<crate::npc::NpcCommand, String> {
    use crate::npc::NpcCommand;
    match sub {
        "tp" => {
            let (x, y, z) = parse_coords(ctx, args, 0)?;
            Ok(NpcCommand::Tp { x, y, z })
        }
        "goto" | "navigate" | "nav" => {
            if !exec && sub != "goto" {
                return Err(format!("Unknown subcommand {sub}"));
            }
            let (x, y, z) = parse_coords(ctx, args, 0)?;
            let anim_code = args
                .get(3)
                .cloned()
                .ok_or_else(|| "Missing argument animcode".to_string())?;
            Ok(NpcCommand::Goto {
                x,
                y,
                z,
                anim_code,
                goto_speed: npc_opt_float(args, 4, 0.02, "speed")?,
                anim_speed: npc_opt_float(args, 5, 1.0, "animspeed")?,
                astar: sub != "goto",
            })
        }
        "playanim" => {
            let anim_code = args
                .first()
                .cloned()
                .ok_or_else(|| "Missing argument animcode".to_string())?;
            Ok(NpcCommand::Anim {
                anim_code,
                anim_speed: npc_opt_float(args, 1, 1.0, "animspeed")?,
            })
        }
        "lookat" => Ok(NpcCommand::Lookat {
            yaw: npc_opt_float(args, 0, 0.0, "yaw")?,
        }),
        _ => Err(if exec {
            "Usage: /npc exec <tp|goto|navigate|playanim|lookat>".to_string()
        } else {
            "Usage: /npc enqueue <tp|goto|playanim|lookat>".to_string()
        }),
    }
}

/// `NpcControl` `/npc`.
fn cmd_npc(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    let sub = args
        .first()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let rest = args.get(1..).unwrap_or(&[]);
    match sub.as_str() {
        "list" | "start" | "stop" | "clear" | "loop" | "remove" | "setname" | "copyskin"
        | "enqueue" | "enq" | "exec" | "upd" => {}
        _ => {
            ctx.error(
                "Usage: /npc <list|enqueue|upd|start|stop|clear|exec|loop|remove|setname|copyskin>",
            );
            return;
        }
    }
    // Argument errors are reported before the npc lookup.
    let mut parsed = None;
    match sub.as_str() {
        "enqueue" | "enq" | "exec" => {
            let exec = sub == "exec";
            let kind = rest
                .first()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            match npc_parse_command(ctx, &kind, rest.get(1..).unwrap_or(&[]), exec) {
                Ok(cmd) => parsed = Some(cmd),
                Err(e) => return ctx.error(e),
            }
        }
        "upd" => {
            let kind = rest
                .first()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            let a = rest.get(1..).unwrap_or(&[]);
            let check = match kind.as_str() {
                "goto" => npc_int(a, 0, "id").and_then(|_| match a.get(1).map(|s| s.as_str()) {
                    Some("gs") | Some("as") => npc_float(a, 2, "speed").map(|_| ()),
                    Some(other) => Err(format!(
                        "Argument type: Invalid value '{other}', must be gs or as"
                    )),
                    None => Err("Missing argument type".to_string()),
                }),
                "lookat" => npc_int(a, 0, "id").and_then(|_| npc_float(a, 1, "yaw").map(|_| ())),
                _ => Err("Usage: /npc upd <goto|lookat>".to_string()),
            };
            if let Err(e) = check {
                return ctx.error(e);
            }
        }
        "remove" => {
            if let Err(e) = npc_int(rest, 0, "id") {
                return ctx.error(e);
            }
        }
        "setname" if rest.is_empty() => return ctx.error("Missing argument name"),
        "loop" => {
            if let Some(v) = rest.first() {
                if parse_bool(v).is_none() {
                    return ctx.error("Argument active: Not a boolean");
                }
            }
        }
        _ => {}
    }
    let Some(id) = npc_current(ctx) else {
        return;
    };
    let mobs = &ctx.state.mobs;
    let reply: String = match sub.as_str() {
        "list" => mobs
            .with_npc(id, |b, _| {
                b.npc
                    .commands
                    .iter()
                    .enumerate()
                    .map(|(i, c)| format!("{i}: {}\n", c.describe()))
                    .collect()
            })
            .unwrap_or_default(),
        "enqueue" | "enq" | "exec" => {
            let cmd = parsed.expect("parsed npc command");
            let exec = sub == "exec";
            mobs.with_npc(id, |b, rt| {
                if exec {
                    rt.executing.push_back(cmd);
                    crate::npc::start_execute(&mut b.npc, rt, false);
                    format!(
                        "Started executing. {} commands in queue",
                        rt.executing.len()
                    )
                } else {
                    b.npc.commands.push(cmd);
                    "Command enqueued".to_string()
                }
            })
            .unwrap_or_default()
        }
        "upd" => {
            let kind = rest[0].to_ascii_lowercase();
            let a = &rest[1..];
            let idx = a[0].parse::<i32>().unwrap_or(0);
            let result = mobs.with_npc(id, |b, rt| {
                let count = b.npc.commands.len() as i32;
                if idx < 0 || idx > count {
                    return Ok("Index out of range".to_string());
                }
                // Vanilla bound check lets idx == Count through and the list
                // indexer throws.
                let Some(cmd) = b.npc.commands.get_mut(idx as usize) else {
                    return Err(format!(
                        "Index was out of range. Must be non-negative and less than the size of the collection. (Parameter 'index')"
                    ));
                };
                let before = cmd.clone();
                let reply = match (kind.as_str(), cmd) {
                    ("goto", crate::npc::NpcCommand::Goto { goto_speed, anim_speed, .. }) => {
                        let speed = a[2].parse::<f32>().unwrap_or(0.0);
                        if a[1] == "gs" {
                            *goto_speed = speed;
                            format!("Ok goto speed updated to {}", crate::npc::cs_float(speed))
                        } else {
                            *anim_speed = speed;
                            format!("Ok animation speed updated to {}", crate::npc::cs_float(speed))
                        }
                    }
                    ("lookat", crate::npc::NpcCommand::Lookat { yaw }) => {
                        *yaw = a[1].parse::<f32>().unwrap_or(0.0);
                        format!("Yaw {} set", crate::npc::cs_float(*yaw))
                    }
                    _ => return Ok("fail".to_string()),
                };
                // The executing queue holds the same command objects.
                let after = b.npc.commands[idx as usize].clone();
                for queued in rt.executing.iter_mut() {
                    if *queued == before {
                        *queued = after.clone();
                    }
                }
                Ok(reply)
            });
            match result {
                Some(Ok(reply)) => reply,
                Some(Err(e)) => return ctx.error(e),
                None => String::new(),
            }
        }
        "start" => {
            mobs.with_npc(id, |b, rt| crate::npc::start_execute(&mut b.npc, rt, true));
            "Started command execution".to_string()
        }
        "stop" => {
            mobs.with_npc(id, |b, rt| crate::npc::stop_execute(&mut b.npc, rt));
            "Stopped command execution".to_string()
        }
        "clear" => {
            mobs.with_npc(id, |b, rt| {
                b.npc.commands.clear();
                if let Some(cmd) = rt.executing.front() {
                    rt.effects.push(crate::npc::NpcEffect::Stop(cmd.clone()));
                }
                rt.executing.clear();
            });
            "Command list cleared".to_string()
        }
        "loop" => {
            let value = rest.first().and_then(|v| parse_bool(v));
            let on = mobs
                .with_npc(id, |b, _| {
                    b.npc.loop_commands = value.unwrap_or(!b.npc.loop_commands);
                    b.npc.loop_commands
                })
                .unwrap_or(false);
            format!(
                "Command list looping is now {}",
                if on { "on" } else { "off" }
            )
        }
        "remove" => {
            let index = rest[0].parse::<i32>().unwrap_or(-1);
            let removed = mobs
                .with_npc(id, |b, _| {
                    if index >= 0 && (index as usize) < b.npc.commands.len() {
                        b.npc.commands.remove(index as usize);
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if removed {
                "Ok, removed given command".to_string()
            } else {
                "Index out of range or command list empty".to_string()
            }
        }
        "setname" => {
            let name = rest[0].clone();
            mobs.with_npc(id, |b, _| b.name = Some(name));
            "Name set.".to_string()
        }
        "copyskin" => {
            if !mobs.is_skinnable(id) {
                return ctx.error("Can't copy, bot is not skinnable");
            }
            let Some(player) = ctx.handle.clone() else {
                return;
            };
            let parts = player.applied_skin_parts();
            mobs.with_npc(id, |b, _| {
                for (part, variant) in parts {
                    match part.as_str() {
                        "voicetype" => b.voice_type = Some(variant.clone()),
                        "voicepitch" => b.voice_pitch = Some(variant.clone()),
                        _ => {}
                    }
                    match b.skin_parts.iter_mut().find(|(p, _)| *p == part) {
                        Some(entry) => entry.1 = variant,
                        None => b.skin_parts.push((part, variant)),
                    }
                }
            });
            "SkinConfig set.".to_string()
        }
        _ => unreachable!(),
    };
    ctx.reply(reply);
}

/// `NpcControl` `/npcs`.
/// Vanilla `CmdTimeswitch`. `toggle` only needs `chat`; the client hotkey
/// and the timeswitch skill item send `/timeswitch toggle`.
async fn cmd_timeswitch(ctx: &mut Ctx<'_>, args: &[String]) {
    let sub = args
        .first()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let required = if sub == "toggle" {
        "chat"
    } else {
        "controlserver"
    };
    if !ctx.require(required) {
        return;
    }
    let state = Arc::clone(ctx.state);
    let timeswitch = Arc::clone(&state.timeswitch);
    match sub.as_str() {
        "toggle" => {
            let Some(player) = ctx.handle.clone() else {
                return ctx.error("The toggle command must be called by a currently active player");
            };
            timeswitch.activate_server(&state, &player, false);
        }
        "start" => {
            let player = ctx.handle.clone();
            timeswitch.on_start_command(&state, player.as_ref()).await;
        }
        "setpos" => match parse_coords(ctx, args, 1) {
            Ok((x, _, z)) => timeswitch.set_pos(x.floor() as i32, z.floor() as i32),
            Err(err) => ctx.error(err),
        },
        "copy" => {
            if args.get(1).map(String::as_str) != Some("confirm") {
                return ctx.error(
                    "The copy command will destroy existing blocks in the timeswitch dimension. To confirm, type: /timeswitch copy confirm",
                );
            }
            let player = ctx.handle.clone();
            timeswitch
                .rebuild(
                    &state,
                    player.as_ref(),
                    crate::worldgen::AltDimensionMode::Copy,
                )
                .await;
        }
        "relight" => {
            let player = ctx.handle.clone();
            timeswitch
                .rebuild(
                    &state,
                    player.as_ref(),
                    crate::worldgen::AltDimensionMode::Relight,
                )
                .await;
        }
        _ => ctx.error("Usage: /timeswitch <toggle|start|setpos|copy|relight>"),
    }
}

fn cmd_npcs(ctx: &mut Ctx<'_>, args: &[String]) {
    if !ctx.require("controlserver") {
        return;
    }
    if ctx.current_player().is_none() {
        return;
    }
    let sub = args
        .first()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let mobs = &ctx.state.mobs;
    match sub.as_str() {
        "startall" | "startallrandom" => {
            for id in mobs.npc_ids() {
                mobs.with_npc(id, |b, rt| crate::npc::start_execute(&mut b.npc, rt, true));
            }
            ctx.reply("Command lists started");
        }
        "stopall" => {
            for id in mobs.npc_ids() {
                mobs.with_npc(id, |b, rt| crate::npc::stop_execute(&mut b.npc, rt));
            }
            ctx.reply("Command lists stopped");
        }
        "loopall" => {
            let value = match args.get(1) {
                None => false,
                Some(v) => match parse_bool(v) {
                    Some(v) => v,
                    None => return ctx.error("Argument loop_mode: Not a boolean"),
                },
            };
            for id in mobs.npc_ids() {
                mobs.with_npc(id, |b, _| b.npc.loop_commands = value);
            }
            ctx.reply(format!(
                "Command list looping is now {}",
                if value { "on" } else { "off" }
            ));
        }
        _ => ctx.error("Usage: /npcs <startall|startallrandom|stopall|loopall>"),
    }
}
