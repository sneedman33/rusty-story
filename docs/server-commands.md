# Server commands

Commands work in global chat with a leading `/`, and in the server terminal
without the slash. The terminal has every privilege. Chat commands are checked
against the caller's role.

## Roles and privileges

Persisted roles are `admin`, `moderator`, `creative`, `survival`, `spectator`
and `guest`. New players get `survival`, unless their name or UID appears in
`admins` in `serverconfig.json` or they were promoted with `/op`.

| Role | Main privileges |
| --- | --- |
| `admin` | all commands |
| `moderator` | chat, movement, build, use, attack, kick, ban, whitelist, announce, mute |
| `creative` | survival plus give and gamemode |
| `survival` | chat, movement, build, use, attack |
| `spectator`, `guest` | chat and movement only |

`/op` promotes an online player to `admin`; `/deop` returns them to
`survival`. Both are persisted in the writable `.vcdbs`.

## General

| Command | Description |
| --- | --- |
| `/help [command]` | List commands or show one command |
| `/info [ident\|seed\|mapsize]` | Server and world information |
| `/stats [compact]` | Server, entity, chunk, combat and time statistics |
| `/mystats` | Your player statistics |
| `/self stats\|privileges\|role\|gamemode\|position` | Your player information |
| `/list clients\|banned\|roles\|privileges\|muted` | Global lists |
| `/seed` | World seed |

## Communication

| Command | Description |
| --- | --- |
| `/announce <message>` (`/say`) | Broadcast a server announcement |
| `/announcenear <range> <message>` | Announcement to players within range |
| `/msg <player> <message>` (`/tell`, `/whisper`) | Private message |
| `/mute <player>` / `/unmute <player>` | Prevent or restore chat |

## Inventory and blocks

| Command | Description |
| --- | --- |
| `/giveitem <item-code> [quantity] [player]` | Give an item |
| `/giveblock <block-code> [quantity] [player]` (`/block`) | Give blocks |
| `/give <code> [quantity] [player]` | Give whichever item/block matches |
| `/clear [player]` (`/clearinv`) | Clear an inventory |
| `/drop [quantity]` | Drop the active hotbar stack as a ground item |
| `/inventory [player]` | Print non-empty inventory slots |
| `/setblock <block-code> [x y z]` | Place a block (coordinates support `~`) |

## Survival

| Command | Description |
| --- | --- |
| `/survival` (`/status`) | Your class, satiety, body temperature, wetness, stability and trait stats |
| `/class [code]` (`/classes`, `/traits`) | Show your class and traits, or inspect another class |
| `/weather` | Current rain intensity, worldgen rainfall, air temperature and temporal storm strength |
| `/hunger <saturation> [player]` | Set saturation (admin) |
| `/temperature <value> [player]` | Set body temperature in Celsius (admin) |
| `/waypoint add <color> <title>` | Add a personal waypoint at your position |
| `/waypoint addp <color> <title>` | Add a pinned personal waypoint |
| `/waypoint addat <x> <y> <z> <pinned> <color> <title>` | Add a waypoint at a world position |
| `/waypoint addati <icon> <x> <y> <z> <pinned> <color> <title>` | Add a waypoint with a map icon |
| `/waypoint modify <id> <color> <icon> <pinned> <title>` | Modify one of your waypoints |
| `/waypoint remove <id>` | Delete one of your waypoints |
| `/waypoint list [details]` | List your waypoints; `details` includes color and icon |
| `/waypoint deathwp [on\|off]` | Query or set automatic death waypoints |
| `/tpwp <name>` | Teleport to your waypoint whose title starts with the name (requires `tp`) |

Changing class is intentionally gated like vanilla: an admin grants another
selection with `/player <name> allowcharselonce`, which clears the stored
character; the next connection opens the class/skin dialog again.

## Mobs

| Command | Description |
| --- | --- |
| `/spawnmob <entity-code> [count]` (`/mob`) | Spawn one or more living entities |
| `/moblist [filter]` (`/mobs`) | List available entity codes and natural-spawn status |
| `/clearmobs [radius]` | Remove all mobs, or mobs within a radius of you |
| `/entity list` | List players, mobs, ground items and projectiles with ids |
| `/entity remove <id>` | Remove a mob, ground item or projectile by id |

`/spawnmob` requires `controlserver` (admin). It accepts exact variant codes
such as `drifter-normal`, `wolf-eurasian-adult-male`, `pig-eurasian-adult-male`,
`chicken-hen`, `fish-freshwater-carp-common-adult` or
`butterfly-blueadmiral`. If you pass only a prefix, the command lists matching
variants.

## Movement and game mode

| Command | Description |
| --- | --- |
| `/gamemode [player] <guest\|survival\|creative\|spectator>` (`/gm`) | Get or set game mode |
| `/tp <target>` | Teleport yourself to a player |
| `/tp <x> <y> <z>` | Teleport yourself to coordinates |
| `/tp <source> <target>` | Teleport one player to another |
| `/tphere <player>` | Teleport a player to you |
| `/tppos <x> <y> <z> [player]` | Teleport to coordinates |
| `/spawn [player]` | Teleport to spawn |
| `/setspawn [player]` | Store a personal respawn point |
| `/debug [on\|off]` | Toggle debug output for yourself |

Coordinates accept absolute values and `~`, `~1.5`, `~-3` relative to the
caller.

## Health and combat

| Command | Description |
| --- | --- |
| `/kill [player]` | Kill a player (drops gear, sends the death flow) |
| `/heal [player]` | Revive and restore full health |
| `/damage <amount> [player]` | Apply damage |
| `/hunger <saturation> [player]` (`/saturation`) | Set saturation |
| `/temperature <value> [player]` | Set body temperature |

## World time and configuration

| Command | Description |
| --- | --- |
| `/time` | Show time, day and scale |
| `/time set <seconds\|day\|noon\|night>` | Set world time |
| `/time add <seconds>` | Advance world time |
| `/time speed <seconds-per-real-second>` | Set time scale; `0` restores the config default |
| `/time stop` / `/time resume` | Pause or resume the clock |
| `/weather` | Weather information (weather simulation is not implemented) |
| `/chunk` | Current chunk and cache statistics |
| `/worldconfig [list\|get <key>\|set <key> <value>]` | Read configuration; `timeScale` and `timePaused` are live-editable |
| `/serverconfig [list\|get <key>]` | Read server configuration; startup settings require a restart |
| `/upnp [on\|off]` | Show, create or delete UPnP TCP/UDP port mappings |
| `/ipblock <list\|clear>` | Inspect or clear the temporary login-flood IP block list |

## Moderation and administration

| Command | Description |
| --- | --- |
| `/kick <player> [reason]` | Disconnect a player |
| `/kickall [reason]` | Disconnect everyone except the caller |
| `/ban <player> [duration] [reason]` | Ban a player or name; default is permanent |
| `/hardban <player> [reason]` | Permanent ban |
| `/unban <player-or-uid>` | Remove a ban |
| `/banlist` | List active bans |
| `/whitelist [on\|off\|add\|remove\|list] [player]` | Whitelist control |
| `/op <player>` / `/deop <player>` | Change the admin role |
| `/role [list\|privilege <role>\|set <player> <role>\|<player>]` | Inspect or change roles |
| `/player <player> stats\|gamemode\|role\|clearinv\|wipedata\|allowcharselonce\|movespeed\|entity\|privilege\|whitelist` | Targeted player control |
| `/entity list` / `/entity remove <id>` | Inspect players/items/projectiles or remove a managed entity |
| `/executeas <player> <command...>` | Run a command with another player's identity and role |
| `/save` (`/autosavenow`) | Save the world and live entities immediately |
| `/stop [exit-code]` | Save and stop the process |
| `/hardstop [exit-code]` | Stop without saving |

Durations accept `30s`, `15m`, `2h`, `7d`, `1w`, `permanent` or `0`.

`/player <player> privilege grant|revoke|deny|removedeny <privilege>` adjusts
privileges on top of the role. `deny` also overrides a privilege granted by the
role; `removedeny` restores it.

## Commands for systems not implemented yet

These commands are registered so `/help` is honest about the surface, but the
underlying system does not exist in this server build. They return an
explanation instead of silently failing:

`/weather` precipitation visuals and weather events (the command reports the
deterministic rain/storm state used by wetness), `/allowlan`, `/moddb`, `/macro`,
`/npc`, `/npcs`, `/land`, `/group`, `/groupinvite`,
`/wgen`, `/chunk forceload`, generic `/entity spawn`.

## Server console

When the server runs in a terminal, stdin is an interactive command console
with a fixed status line and a `vs>` input line at the bottom. The status line
updates in place; logs and command replies scroll above it, so printing stats
never erases a command you are typing.

Input supports left/right, Home/End, Backspace/Delete, Ctrl-U and command
history with Up/Down. Every line is a command with full privileges; commands
do not need the leading slash. Type `/help` or `help` to list commands, and
`/stop` to save the world and live entities and stop the server.

The footer is enabled when stdin and stdout are terminals. Use
`--no-tui`/`VS_NO_TUI=true` for plain line-oriented output. Full periodic
metrics are still written to the log file at `stats_interval`; the footer shows
the compact live status.

## Examples

```text
/op Alice
/gamemode Alice creative
/giveitem axe-felling-copper 1 Alice
/tp Alice 512000 100 512000
/time speed 60
/ban Griefer 7d repeated block spam
/whitelist on
/whitelist add Alice
/stop
```

From the terminal, the same commands work without a leading slash, and the
console bypasses privilege checks.
