#!/usr/bin/env python3
"""Record CPU/RSS/thread/file-descriptor samples for the Rust and vanilla
Vintage Story servers.

The script runs the selected services one at a time, samples /proc, optionally
starts the synthetic vs-load clients, and writes:

  <out>.csv          one row per sample (raw time series)
  <out>-events.csv   interesting server log lines (worldgen, readiness, errors)
  <out>.txt          human-readable summary

By default both servers open a private copy of the save passed with `--save`
(default `world.vcdbs`), so they start from identical terrain and spawn point.
Use `--world fresh` for a first-start/worldgen comparison instead.

Examples:
  ./BENCHMARK.sh --clients 0 --duration 30
  ./BENCHMARK.sh --services rust --clients 200 --duration 120
  ./BENCHMARK.sh --load-cmd 'my-client --host {host} --port {port}'
  ./BENCHMARK.sh --chunkgen --chunkgen-duration 30
  ./BENCHMARK.sh --world fresh --seed 1747390210 --ready-timeout 600

The synthetic vs-load clients use the protocol login used by the Rust server.
For a throwaway vanilla benchmark the script disables player auth in the
private data directory, so the same bots can join it as well. Use
`--load auto` to skip bots for vanilla, or `--load-cmd` with a real-client
driver when you need the exact official-client path.
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path
from statistics import mean
from typing import IO, Iterable, Optional


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_SAVE = ROOT / "world.vcdbs"
DEFAULT_RUST = ROOT / "target/release/vs-server"
DEFAULT_LOAD = ROOT / "target/release/vs-load"
DEFAULT_VANILLA = ROOT / "extracted"
DEFAULT_DOTNET = Path(os.environ.get("DOTNET", "dotnet"))
DEFAULT_CONFIG = ROOT / "serverconfig.json"


def find_dotnet(explicit: Optional[str]) -> str:
    if explicit:
        return explicit
    if DEFAULT_DOTNET.is_file():
        return str(DEFAULT_DOTNET)
    return shutil.which("dotnet") or "dotnet"


def log(message: str) -> None:
    print(message, flush=True)


def now_utc() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds")


def machine_info() -> dict[str, object]:
    """CPU core count and total RAM, so a run records the hardware it used."""
    try:
        cores = len(os.sched_getaffinity(0))
    except (AttributeError, OSError):
        cores = os.cpu_count() or 0
    total_mem_mb = None
    meminfo = Path("/proc/meminfo")
    if meminfo.exists():
        for line in meminfo.read_text().splitlines():
            if line.startswith("MemTotal:"):
                parts = line.split()
                if len(parts) >= 2:
                    total_mem_mb = round(int(parts[1]) / 1024, 1)
                break
    return {"cpu_cores": cores, "total_mem_mb": total_mem_mb}


def read_varint(data: bytes, offset: int) -> tuple[int, int]:
    value = 0
    shift = 0
    while True:
        byte = data[offset]
        offset += 1
        value |= (byte & 0x7F) << shift
        shift += 7
        if not byte & 0x80:
            return value, offset


def edit_vanilla_config(
    data_dir: Path,
    *,
    port: int,
    max_clients: int,
    save_file: Optional[Path],
    seed: int,
) -> Path:
    config_path = data_dir / "serverconfig.json"
    config = json.loads(config_path.read_text())
    config.update(
        {
            "Ip": "127.0.0.1",
            "Port": port,
            "MaxClients": max_clients,
            "MaxClientsInQueue": 0,
            "AdvertiseServer": False,
            "Upnp": False,
            "PassTimeWhenEmpty": False,
            # Synthetic benchmark clients do not have a Vintage Story session
            # token. This is only for a throwaway local benchmark server.
            "VerifyPlayerAuth": False,
            "WhitelistMode": 0,
            "OnlyWhitelisted": False,
        }
    )
    world = config.setdefault("WorldConfig", {})
    world.update(
        {
            "Seed": seed,
            "WorldName": "Benchmark World",
            "PlayStyle": "surviveandbuild",
            "WorldType": "standard",
        }
    )
    if save_file is not None:
        world["SaveFileLocation"] = str(save_file)
    config_path.write_text(json.dumps(config, indent=2) + "\n")
    return config_path


def prepare_rust_config(
    base: Path,
    out: Path,
    *,
    fresh: bool,
    world_dir: Path,
    halo: Optional[int],
    visible_players: Optional[int],
    chunk_radius: Optional[int],
    tracking_range: Optional[int],
    seed: Optional[int] = None,
    vanilla_dir: Optional[Path] = None,
) -> Path:
    config = json.loads(base.read_text())
    assets = config.get("worldgen_assets")
    if assets and not Path(assets).is_dir():
        # The configured asset bundle (e.g. an extracted client) is missing;
        # fall back to the vanilla server's assets so native worldgen still
        # runs instead of silently degrading to placeholder terrain.
        fallback = vanilla_dir / "assets" if vanilla_dir else None
        if fallback and fallback.is_dir():
            log(f"worldgen assets '{assets}' missing; using {fallback}")
            config["worldgen_assets"] = str(fallback)
        else:
            log(
                f"WARNING: worldgen assets '{assets}' missing and no vanilla "
                "assets fallback found; rust worldgen will not start"
            )
    if seed is not None:
        # Keep both benchmarked servers on the identical world seed.
        config["seed"] = seed
    if fresh:
        config["flat_world"] = False
        config["save_file"] = None
    if halo is not None:
        config["worldgen_halo"] = halo
    if visible_players is not None:
        config["visible_players"] = visible_players
    if chunk_radius is not None:
        config["chunk_radius"] = chunk_radius
    if tracking_range is not None:
        config["tracking_range"] = tracking_range
    config["world_dir"] = str(world_dir)
    out.write_text(json.dumps(config, indent=2) + "\n")
    return out


def cpu_ticks(pid: int) -> Optional[int]:
    try:
        text = Path(f"/proc/{pid}/stat").read_text()
    except OSError:
        return None
    # The comm field is in parentheses and may contain spaces/parentheses.
    end = text.rfind(")")
    if end < 0:
        return None
    fields = text[end + 2 :].split()
    # Fields after comm start at field 3 (state). utime/stime are 14/15.
    try:
        return int(fields[11]) + int(fields[12])
    except (IndexError, ValueError):
        return None


def proc_status(pid: int) -> dict[str, int]:
    result: dict[str, int] = {}
    try:
        text = Path(f"/proc/{pid}/status").read_text()
    except OSError:
        return result
    for line in text.splitlines():
        key, sep, value = line.partition(":")
        if not sep:
            continue
        if key in ("VmRSS", "VmHWM", "Threads"):
            try:
                result[key] = int(value.strip().split()[0])
            except (IndexError, ValueError):
                pass
    return result


def proc_io(pid: int) -> dict[str, int]:
    result: dict[str, int] = {}
    try:
        text = Path(f"/proc/{pid}/io").read_text()
    except OSError:
        return result
    for line in text.splitlines():
        key, sep, value = line.partition(":")
        if not sep:
            continue
        try:
            result[key] = int(value.strip())
        except ValueError:
            pass
    return result


def fd_count(pid: int) -> Optional[int]:
    try:
        return len(os.listdir(f"/proc/{pid}/fd"))
    except OSError:
        return None


def port_open(host: str, port: int, timeout: float = 0.25) -> bool:
    import socket

    try:
        with socket.create_connection((host, port), timeout=timeout):
            return True
    except OSError:
        return False


class Sampler:
    def __init__(self, pid: int, service: str, start: float, interval: float):
        self.pid = pid
        self.service = service
        self.start = start
        self.interval = interval
        self.clk_tck = os.sysconf(os.sysconf_names["SC_CLK_TCK"])
        self.last_time = start
        self.last_ticks = cpu_ticks(pid) or 0
        self.rows: list[dict[str, object]] = []
        self.peak_rss_mb = 0.0
        self.peak_threads = 0
        self.peak_fds = 0
        self.peak_cpu_cores = 0.0
        self.total_cpu_seconds = 0.0

    def sample(self, phase: str) -> Optional[dict[str, object]]:
        ticks = cpu_ticks(self.pid)
        if ticks is None:
            return None
        t = time.monotonic()
        status = proc_status(self.pid)
        io = proc_io(self.pid)
        fds = fd_count(self.pid)
        rss_kb = status.get("VmRSS", 0)
        rss_mb = rss_kb / 1024.0
        dt = max(1e-9, t - self.last_time)
        dticks = max(0, ticks - self.last_ticks)
        cpu_cores = (dticks / self.clk_tck) / dt
        self.last_time = t
        self.last_ticks = ticks
        self.total_cpu_seconds += dticks / self.clk_tck
        self.peak_cpu_cores = max(self.peak_cpu_cores, cpu_cores)
        self.peak_rss_mb = max(self.peak_rss_mb, rss_mb)
        threads = status.get("Threads", 0)
        self.peak_threads = max(self.peak_threads, threads)
        if fds is not None:
            self.peak_fds = max(self.peak_fds, fds)
        row: dict[str, object] = {
            "timestamp_utc": now_utc(),
            "service": self.service,
            "phase": phase,
            "elapsed_s": round(t - self.start, 3),
            "pid": self.pid,
            "cpu_cores": round(cpu_cores, 3),
            "cpu_pct": round(cpu_cores * 100.0, 1),
            "rss_mb": round(rss_mb, 1),
            "rss_peak_mb": round(self.peak_rss_mb, 1),
            "threads": threads,
            "fds": fds if fds is not None else "",
            "read_mb": round(io.get("read_bytes", 0) / (1024 * 1024), 1),
            "write_mb": round(io.get("write_bytes", 0) / (1024 * 1024), 1),
        }
        self.rows.append(row)
        return row


def parse_worldgen_events(
    service: str, log_path: Path, offset: int = 0
) -> list[dict[str, object]]:
    events: list[dict[str, object]] = []
    patterns = [
        ("worldgen_tile", re.compile(r"worldgen tile .* ready in ([0-9.]+)\s*(ms|s)\b")),
        ("ready", re.compile(r"listening on|Dedicated Server now running", re.I)),
        ("spawn_chunks", re.compile(r"spawn chunks", re.I)),
        ("worldgen", re.compile(r"worldgen|world gen|Generating chunk", re.I)),
        ("error", re.compile(r"panic|fatal|ERROR|exception", re.I)),
    ]
    try:
        with log_path.open("r", errors="replace") as fh:
            if offset:
                fh.seek(offset)
            for number, raw in enumerate(fh, 1):
                line = raw.rstrip("\n")
                for kind, pattern in patterns:
                    match = pattern.search(line)
                    if not match:
                        continue
                    value: Optional[float] = None
                    if kind == "worldgen_tile":
                        value = float(match.group(1))
                        if match.group(2) == "ms":
                            value /= 1000.0
                    events.append(
                        {
                            "service": service,
                            "line": number,
                            "kind": kind,
                            "seconds": value if value is not None else "",
                            "text": line,
                        }
                    )
                    break
    except OSError:
        pass
    return events


def start_load(
    *,
    service: str,
    host: str,
    port: int,
    args: argparse.Namespace,
    log_path: Path,
    load_bin: Path,
    clients: Optional[int] = None,
    duration: Optional[float] = None,
    spread: Optional[float] = None,
    wander: Optional[float] = None,
    edit_rate: Optional[float] = None,
    teleport: Optional[tuple[float, Optional[float], float]] = None,
) -> Optional[subprocess.Popen[bytes]]:
    force = clients is not None
    load_clients = args.clients if clients is None else clients
    load_duration = args.duration if duration is None else duration
    load_spread = args.spread if spread is None else spread
    load_wander = args.wander if wander is None else wander
    if load_clients <= 0:
        return None
    if args.load_cmd:
        command = args.load_cmd.format(
            host=host,
            port=port,
            clients=load_clients,
            duration=load_duration,
        )
        fh = log_path.open("wb")
        proc = subprocess.Popen(
            command,
            shell=True,
            stdin=subprocess.DEVNULL,
            stdout=fh,
            stderr=subprocess.STDOUT,
            cwd=ROOT,
        )
        proc._bench_log = fh  # type: ignore[attr-defined]
        return proc
    if args.load == "none" and not force:
        return None
    if service == "vanilla" and args.load != "both" and not force:
        log("  vanilla: automatic vs-load clients skipped (requires --load both or --load-cmd)")
        return None
    if not load_bin.is_file():
        log(f"  load client missing: {load_bin} (build with cargo build --release --bin vs-load)")
        return None
    command = [
        str(load_bin),
        "--host",
        host,
        "--port",
        str(port),
        "--clients",
        str(load_clients),
        "--spread",
        str(load_spread),
        "--wander",
        str(load_wander),
        "--y",
        str(args.load_y),
        "--duration",
        str(max(1, int(round(load_duration)))),
        "--join-concurrency",
        str(args.join_concurrency),
        "--rate",
        str(args.rate),
        "--view-distance",
        str(args.view_distance),
    ]
    if edit_rate is not None:
        command += ["--edit-rate", str(edit_rate)]
    if teleport is not None:
        command += ["--teleport-x", str(teleport[0]), "--teleport-z", str(teleport[2])]
        if teleport[1] is not None:
            command += ["--teleport-y", str(teleport[1])]
    if args.load_both_udp:
        command.append("--udp")
    fh = log_path.open("wb")
    proc = subprocess.Popen(
        command,
        stdin=subprocess.DEVNULL,
        stdout=fh,
        stderr=subprocess.STDOUT,
        cwd=ROOT,
    )
    proc._bench_log = fh  # type: ignore[attr-defined]
    return proc


def stop_process(proc: subprocess.Popen[bytes], log_path: Path, timeout: float = 30.0) -> None:
    if proc.poll() is not None:
        return
    if proc.stdin:
        try:
            proc.stdin.write(b"/stop\n")
            proc.stdin.flush()
        except OSError:
            pass
    try:
        proc.wait(timeout=timeout)
        return
    except subprocess.TimeoutExpired:
        pass
    proc.terminate()
    try:
        proc.wait(timeout=10)
        return
    except subprocess.TimeoutExpired:
        pass
    proc.kill()
    try:
        proc.wait(timeout=10)
    except subprocess.TimeoutExpired:
        pass


def close_load(proc: Optional[subprocess.Popen[bytes]]) -> None:
    if proc is None:
        return
    if proc.poll() is None:
        try:
            proc.send_signal(signal.SIGINT)
        except OSError:
            pass
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
    fh = getattr(proc, "_bench_log", None)
    if fh is not None:
        try:
            fh.close()
        except OSError:
            pass


def run_service(
    *,
    service: str,
    args: argparse.Namespace,
    run_dir: Path,
    save_source: Optional[Path],
    dotnet: str,
    rust_bin: Path,
    load_bin: Path,
) -> tuple[list[dict[str, object]], list[dict[str, object]], dict[str, object], Path]:
    service_dir = run_dir / service
    service_dir.mkdir(parents=True, exist_ok=True)
    world_path: Optional[Path] = None
    if save_source is not None:
        world_path = service_dir / "world.vcdbs"
        shutil.copyfile(save_source, world_path)

    log_path = service_dir / "server.log"
    server_log = log_path.open("wb")
    command: list[str]
    cwd = str(ROOT)
    env = os.environ.copy()
    rust_halo = None
    if service == "rust":
        rust_world = service_dir / "state"
        rust_world.mkdir(parents=True, exist_ok=True)
        config = prepare_rust_config(
            Path(args.rust_config),
            service_dir / "serverconfig.json",
            fresh=(args.world == "fresh"),
            world_dir=rust_world,
            halo=args.halo,
            visible_players=args.visible_players,
            chunk_radius=args.chunk_radius,
            tracking_range=args.tracking_range,
            seed=args.seed,
            vanilla_dir=Path(args.vanilla_dir) if args.vanilla_dir else None,
        )
        rust_halo = json.loads(config.read_text()).get("worldgen_halo")
        command = [
            str(rust_bin),
            "--fixture-dir",
            str(ROOT / args.fixture_dir),
            "--config",
            str(config),
            "--bind",
            "127.0.0.1",
            "--port",
            str(args.port),
            "--max-clients",
            str(max(args.clients + 8, 16)),
            "--world-dir",
            str(rust_world),
        ]
        if world_path is not None:
            command += ["--save-file", str(world_path)]
        env["RUST_LOG"] = env.get("RUST_LOG", "vs_server=info")
    else:
        data_dir = service_dir / "vanilla-data"
        data_dir.mkdir(parents=True, exist_ok=True)
        dll = Path(args.vanilla_dir) / "VintagestoryServer.dll"
        if not dll.is_file():
            raise SystemExit(f"vanilla server not found: {dll}")
        subprocess.run(
            [dotnet, str(dll), "--dataPath", str(data_dir), "--genconfig"],
            cwd=cwd,
            check=False,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        if world_path is None:
            world_path = data_dir / "Saves" / "benchmark.vcdbs"
            world_path.parent.mkdir(parents=True, exist_ok=True)
        edit_vanilla_config(
            data_dir,
            port=args.port,
            max_clients=max(args.clients + 8, 16),
            save_file=world_path if args.world == "existing" else None,
            seed=args.seed,
        )
        command = [dotnet, str(dll), "--dataPath", str(data_dir)]
        env.setdefault("DOTNET_CLI_TELEMETRY_OPTOUT", "1")

    log(f"  command: {' '.join(command)}")
    proc = subprocess.Popen(
        command,
        cwd=cwd,
        env=env,
        stdin=subprocess.PIPE,
        stdout=server_log,
        stderr=subprocess.STDOUT,
    )
    start = time.monotonic()
    sampler = Sampler(proc.pid, service, start, args.interval)
    ready_s: Optional[float] = None
    load_proc: Optional[subprocess.Popen[bytes]] = None
    chunkgen_proc: Optional[subprocess.Popen[bytes]] = None
    load_started_s: Optional[float] = None
    load_ended_s: Optional[float] = None

    try:
        next_sample = start
        startup_deadline = start + args.ready_timeout
        while True:
            if proc.poll() is not None:
                break
            now = time.monotonic()
            if now >= next_sample:
                sampler.sample("startup")
                next_sample = now + args.interval
            if port_open("127.0.0.1", args.port):
                # The port is open when both servers accept connections. For
                # vanilla also require the run-game marker when available.
                if service == "rust" or "Dedicated Server now running" in log_path.read_text(
                    errors="replace"
                ):
                    ready_s = now - start
                    break
            if now > startup_deadline:
                log(f"  {service}: ready timeout after {args.ready_timeout:.0f}s")
                break
            time.sleep(0.1)

        if ready_s is not None:
            log(f"  {service}: ready in {ready_s:.2f}s")
        else:
            log(f"  {service}: not ready; continuing to sample/fail")

        warm_deadline = time.monotonic() + args.warmup
        while time.monotonic() < warm_deadline and proc.poll() is None:
            sampler.sample("warmup")
            time.sleep(args.interval)

        chunkgen_summary: Optional[dict[str, object]] = None
        chunkgen_log_path = service_dir / "chunkgen.log"
        if args.chunkgen and proc.poll() is None and ready_s is not None:
            target_x = args.chunkgen_x if args.chunkgen_x is not None else 516096.0
            target_z = args.chunkgen_z if args.chunkgen_z is not None else 516096.0
            target_y = args.chunkgen_y if args.chunkgen_y is not None else args.load_y
            chunkgen_started_s = time.monotonic() - start
            chunkgen_offset = log_path.stat().st_size if log_path.exists() else 0
            log(
                f"  {service}: chunkgen target {target_x:.0f}/{target_y:.0f}/{target_z:.0f} "
                f"for {args.chunkgen_duration:.0f}s"
            )
            chunkgen_proc = start_load(
                service=service,
                host="127.0.0.1",
                port=args.port,
                args=args,
                log_path=chunkgen_log_path,
                load_bin=load_bin,
                clients=1,
                duration=args.chunkgen_duration,
                spread=0.0,
                wander=0.0,
                edit_rate=0.0,
                teleport=(target_x, target_y, target_z),
            )
            chunkgen_deadline = time.monotonic() + args.chunkgen_duration
            while time.monotonic() < chunkgen_deadline and proc.poll() is None:
                sampler.sample("chunkgen")
                time.sleep(args.interval)
            chunkgen_ended_s = time.monotonic() - start
            close_load(chunkgen_proc)
            chunkgen_proc = None
            chunkgen_events = parse_worldgen_events(service, log_path, chunkgen_offset)
            chunkgen_tiles = [
                e["seconds"] for e in chunkgen_events
                if e["kind"] == "worldgen_tile" and e["seconds"] != ""
            ]
            chunkgen_rows = [r for r in sampler.rows if r["phase"] == "chunkgen"]
            cg_joined = 0
            cg_chunks = 0
            cg_udp = 0
            try:
                cg_text = chunkgen_log_path.read_text(errors="replace")
                match = re.search(
                    r"done:\s*(\d+)\s+clients,\s*(\d+)\s+joined,\s*(\d+)\s+UDP",
                    cg_text,
                )
                if match:
                    cg_joined = int(match.group(2))
                    cg_udp = int(match.group(3))
                match = re.search(
                    r"done:.*?\s(\d+)\s+chunks,", cg_text
                )
                if match:
                    cg_chunks = int(match.group(1))
            except OSError:
                pass
            cg_transport = "udp" if args.load_both_udp else "tcp"
            cg_valid = None
            if cg_joined > 0:
                cg_valid = (cg_udp / cg_joined >= 0.9) if cg_transport == "udp" else True
            chunkgen_summary = {
                "target_x": target_x,
                "target_y": target_y,
                "target_z": target_z,
                "duration_s": args.chunkgen_duration,
                "start_s": round(chunkgen_started_s, 2),
                "end_s": round(chunkgen_ended_s, 2),
                "joined": cg_joined,
                "udp": cg_udp,
                "transport": cg_transport,
                "valid": cg_valid,
                "chunks": cg_chunks,
                "cpu_mean_cores": round(
                    mean([r["cpu_cores"] for r in chunkgen_rows]), 3
                ) if chunkgen_rows else 0,
                "cpu_peak_cores": round(
                    max([r["cpu_cores"] for r in chunkgen_rows]), 3
                ) if chunkgen_rows else 0,
                "rss_peak_mb": round(
                    max([r["rss_mb"] for r in chunkgen_rows]), 1
                ) if chunkgen_rows else 0,
                "worldgen_tiles": len(chunkgen_tiles),
                "worldgen_mean_s": round(mean(chunkgen_tiles), 3) if chunkgen_tiles else None,
                "worldgen_max_s": round(max(chunkgen_tiles), 3) if chunkgen_tiles else None,
                "worldgen_total_s": round(sum(chunkgen_tiles), 3) if chunkgen_tiles else 0,
                "cpu_seconds": round(
                    sum(r["cpu_cores"] * args.interval for r in chunkgen_rows), 2
                ),
                "chunks_per_s": round(cg_chunks / args.chunkgen_duration, 2)
                if args.chunkgen_duration > 0 else 0,
                "cpu_per_chunk": round(
                    sum(r["cpu_cores"] * args.interval for r in chunkgen_rows) / cg_chunks, 4
                ) if cg_chunks else None,
                "log": str(chunkgen_log_path),
            }

        if proc.poll() is None and ready_s is not None and (not args.chunkgen or args.clients > 0):
            load_log = service_dir / "load.log"
            load_proc = start_load(
                service=service,
                host="127.0.0.1",
                port=args.port,
                args=args,
                log_path=load_log,
                load_bin=load_bin,
            )
            if load_proc is not None:
                load_started_s = time.monotonic() - start
                log(f"  {service}: load started ({args.clients} clients, {args.duration}s)")

            load_deadline = time.monotonic() + args.duration
            while time.monotonic() < load_deadline and proc.poll() is None:
                sampler.sample("load" if load_proc is not None else "idle")
                # If the load generator finishes early, keep sampling the server
                # for the remaining duration; the process is closed below.
                time.sleep(args.interval)
            if load_started_s is not None:
                load_ended_s = time.monotonic() - start
                close_load(load_proc)
                load_proc = None

        # A short cooldown catches shutdown/save CPU before /stop.
        if proc.poll() is None:
            cooldown_deadline = time.monotonic() + min(5.0, max(1.0, args.interval * 3))
            while time.monotonic() < cooldown_deadline and proc.poll() is None:
                sampler.sample("cooldown")
                time.sleep(args.interval)

        if proc.poll() is None:
            log(f"  {service}: stopping server")
            if proc.stdin:
                try:
                    proc.stdin.write(b"/stop\n")
                    proc.stdin.flush()
                except OSError:
                    pass
            stop_deadline = time.monotonic() + args.stop_timeout
            while proc.poll() is None and time.monotonic() < stop_deadline:
                sampler.sample("shutdown")
                time.sleep(args.interval)
            if proc.poll() is None:
                stop_process(proc, log_path, timeout=0)
        wall_s = time.monotonic() - start
        if proc.poll() is None:
            stop_process(proc, log_path, timeout=0)
    finally:
        close_load(load_proc)
        close_load(chunkgen_proc)
        if proc.poll() is None:
            stop_process(proc, log_path, timeout=30)
        server_log.close()

    events = parse_worldgen_events(service, log_path)
    worldgen = [e["seconds"] for e in events if e["kind"] == "worldgen_tile" and e["seconds"] != ""]
    load_log_path = service_dir / "load.log"
    load_clients = 0
    load_joined = 0
    load_udp = 0
    load_errors = 0
    load_chunks = 0
    try:
        load_text = load_log_path.read_text(errors="replace")
        match = re.search(
            r"done:\s*(\d+)\s+clients,\s*(\d+)\s+joined,\s*(\d+)\s+UDP,.*?(\d+)\s+errors",
            load_text,
        )
        if match:
            load_clients, load_joined, load_udp, load_errors = map(int, match.groups())
        match = re.search(r"done:.*?\s(\d+)\s+chunks,", load_text)
        if match:
            load_chunks = int(match.group(1))
    except OSError:
        pass
    transport = "custom" if args.load_cmd else ("udp" if args.load_both_udp else "tcp")
    load_valid: Optional[bool] = None
    if load_clients > 0:
        if transport == "udp":
            load_valid = load_udp / load_clients >= 0.9
        elif transport == "tcp":
            load_valid = True
    summary = {
        "service": service,
        "ready_s": None if ready_s is None else round(ready_s, 2),
        "wall_s": round(wall_s, 2),
        "cpu_mean_cores": round(mean([r["cpu_cores"] for r in sampler.rows if r["phase"] == "load"] or [r["cpu_cores"] for r in sampler.rows]), 3) if sampler.rows else 0,
        "cpu_peak_cores": round(sampler.peak_cpu_cores, 3),
        "cpu_seconds": round(sampler.total_cpu_seconds, 2),
        "rss_peak_mb": round(sampler.peak_rss_mb, 1),
        "threads_peak": sampler.peak_threads,
        "fds_peak": sampler.peak_fds,
        "load_started_s": None if load_started_s is None else round(load_started_s, 2),
        "load_ended_s": None if load_ended_s is None else round(load_ended_s, 2),
        "load_clients": load_clients,
        "load_joined": load_joined,
        "load_udp": load_udp,
        "load_udp_ratio": round(load_udp / load_clients, 3) if load_clients else None,
        "load_transport": transport,
        "load_valid": load_valid,
        "load_errors": load_errors,
        "load_chunks": load_chunks,
        "load_log": str(load_log_path),
        "worldgen_tiles": len(worldgen),
        "worldgen_mean_s": round(mean(worldgen), 3) if worldgen else None,
        "worldgen_max_s": round(max(worldgen), 3) if worldgen else None,
        "worldgen_total_s": round(sum(worldgen), 3) if worldgen else 0,
        "log": str(log_path),
        "exit_code": proc.poll(),
        "chunkgen": chunkgen_summary,
        "worldgen_halo": rust_halo if service == "rust" else None,
    }
    return sampler.rows, events, summary, log_path


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--services", choices=("both", "rust", "vanilla"), default="both")
    parser.add_argument("--world", choices=("existing", "fresh"), default="existing")
    parser.add_argument("--save", type=Path, default=DEFAULT_SAVE)
    parser.add_argument("--seed", type=int, default=1747390210)
    parser.add_argument(
        "--halo",
        type=int,
        default=None,
        help="override Rust worldgen_halo (3=strict, 1=fast)",
    )
    parser.add_argument("--visible-players", type=int, default=None)
    parser.add_argument("--chunk-radius", type=int, default=None)
    parser.add_argument("--tracking-range", type=int, default=None)
    parser.add_argument("--view-distance", type=int, default=256)
    parser.add_argument("--clients", type=int, default=0)
    parser.add_argument("--duration", type=float, default=60.0)
    parser.add_argument("--warmup", type=float, default=10.0)
    parser.add_argument("--interval", type=float, default=1.0)
    parser.add_argument("--ready-timeout", type=float, default=300.0)
    parser.add_argument("--stop-timeout", type=float, default=60.0)
    parser.add_argument("--port", type=int, default=42420)
    parser.add_argument("--spread", type=float, default=40.0)
    parser.add_argument("--wander", type=float, default=24.0)
    parser.add_argument("--load-y", type=float, default=158.0)
    parser.add_argument("--join-concurrency", type=int, default=32)
    parser.add_argument("--rate", type=int, default=15)
    parser.add_argument("--load", choices=("auto", "none", "rust", "both"), default="both")
    parser.add_argument("--load-cmd", default=None)
    parser.add_argument(
        "--chunkgen",
        action="store_true",
        help="add a controlled chunk-generation phase before the normal load",
    )
    parser.add_argument("--chunkgen-x", type=float, default=None)
    parser.add_argument("--chunkgen-z", type=float, default=None)
    parser.add_argument("--chunkgen-y", type=float, default=None)
    parser.add_argument("--chunkgen-duration", type=float, default=30.0)
    parser.add_argument(
        "--load-both-udp",
        dest="load_both_udp",
        action="store_true",
        default=True,
        help="use the official UDP movement transport (default)",
    )
    parser.add_argument(
        "--load-tcp",
        dest="load_both_udp",
        action="store_false",
        help="force the legacy TCP position fallback",
    )
    parser.add_argument("--out", type=Path, default=None)
    parser.add_argument("--run-dir", type=Path, default=None)
    parser.add_argument("--keep", action="store_true")
    parser.add_argument("--rust-bin", type=Path, default=DEFAULT_RUST)
    parser.add_argument("--rust-config", type=Path, default=DEFAULT_CONFIG)
    parser.add_argument("--load-bin", type=Path, default=DEFAULT_LOAD)
    parser.add_argument("--fixture-dir", default="fixtures/1.22.7-playing")
    parser.add_argument("--vanilla-dir", type=Path, default=DEFAULT_VANILLA)
    parser.add_argument("--dotnet", default=None)
    parser.add_argument("--json", action="store_true")
    parser.add_argument(
        "--allow-invalid",
        action="store_true",
        help="write results even if UDP/join validation fails",
    )
    args = parser.parse_args()

    if args.world == "existing" and not args.save.is_file():
        raise SystemExit(f"benchmark save not found: {args.save}")
    if not args.rust_bin.is_file():
        raise SystemExit(f"rust server binary not found: {args.rust_bin} (cargo build --release)")
    if args.clients > 0 and not args.load_cmd and not args.load_bin.is_file():
        raise SystemExit(
            f"load client not found: {args.load_bin} (cargo build --release --bin vs-load)"
        )

    stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
    out = args.out or (ROOT / "benchmark-results" / stamp / "raw.csv")
    out = out.resolve()
    out.parent.mkdir(parents=True, exist_ok=True)
    run_dir = (args.run_dir or (out.parent / "runs")).resolve()
    run_dir.mkdir(parents=True, exist_ok=True)

    services: list[str] = ["rust", "vanilla"] if args.services == "both" else [args.services]
    save_source = args.save.resolve() if args.world == "existing" else None
    dotnet = find_dotnet(args.dotnet)
    machine = machine_info()

    log("Benchmark configuration")
    log(f"  services:   {', '.join(services)}")
    log(f"  world:      {args.world}" + (f" ({save_source})" if save_source else ""))
    log(f"  seed:       {args.seed}")
    log(f"  clients:    {args.clients}")
    log(f"  duration:   {args.duration}s, warmup {args.warmup}s, interval {args.interval}s")
    log(f"  host:       {machine['cpu_cores']} cores, {machine['total_mem_mb']} MB RAM")
    log(f"  output:     {out}")
    log(f"  run dir:    {run_dir}")
    log("")

    all_rows: list[dict[str, object]] = []
    all_events: list[dict[str, object]] = []
    summaries: list[dict[str, object]] = []
    for service in services:
        if port_open("127.0.0.1", args.port):
            raise SystemExit(
                f"port {args.port} is already in use; stop the other server or use --port"
            )
        log(f"=== {service} ===")
        rows, events, summary, _ = run_service(
            service=service,
            args=args,
            run_dir=run_dir,
            save_source=save_source,
            dotnet=dotnet,
            rust_bin=args.rust_bin.resolve(),
            load_bin=args.load_bin.resolve(),
        )
        all_rows.extend(rows)
        all_events.extend(events)
        summaries.append(summary)
        log(f"  summary: ready={summary['ready_s']}s cpu_mean={summary['cpu_mean_cores']} cores "
            f"cpu_peak={summary['cpu_peak_cores']} rss_peak={summary['rss_peak_mb']} MB")
        log("")

    # Raw time series.
    if all_rows:
        with out.open("w", newline="") as fh:
            writer = csv.DictWriter(fh, fieldnames=list(all_rows[0].keys()))
            writer.writeheader()
            writer.writerows(all_rows)

    # Log events.
    events_path = out.with_name(out.stem + "-events.csv")
    if all_events:
        with events_path.open("w", newline="") as fh:
            writer = csv.DictWriter(fh, fieldnames=list(all_events[0].keys()))
            writer.writeheader()
            writer.writerows(all_events)
    else:
        events_path.write_text("service,line,kind,seconds,text\n")

    # Human-readable summary.
    summary_path = out.with_suffix(".txt")
    lines = [
        "Vintage Story server benchmark",
        f"finished: {now_utc()}",
        f"world: {args.world}" + (f" ({save_source})" if save_source else ""),
        f"seed: {args.seed}",
        f"host: {machine['cpu_cores']} cores, {machine['total_mem_mb']} MB RAM",
        f"clients: {args.clients}, duration: {args.duration}s, warmup: {args.warmup}s",
        f"raw: {out}",
        f"events: {events_path}",
        "",
        "service    ready_s  wall_s  cpu_mean_cores  cpu_peak_cores  cpu_seconds  rss_peak_mb  threads_peak  fds_peak  load_joined  udp  valid  wg_tiles  wg_mean_s  wg_max_s",
    ]
    for s in summaries:
        lines.append(
            f"{s['service']:<10} {str(s['ready_s']):>7}  {s['wall_s']:>6}  "
            f"{s['cpu_mean_cores']:>14}  {s['cpu_peak_cores']:>14}  {s['cpu_seconds']:>11}  "
            f"{s['rss_peak_mb']:>11}  {s['threads_peak']:>12}  {s['fds_peak']:>8}  "
            f"{s['load_joined']:>11}  {s['load_udp']:>4}  {str(s['load_valid']):>5}  "
            f"{s['worldgen_tiles']:>8}  {str(s['worldgen_mean_s']):>9}  {str(s['worldgen_max_s']):>8}"
        )
    if any(s.get("chunkgen") for s in summaries):
        lines += [
            "",
            "Chunk generation phase:",
            "service    target                    halo  joined  udp  valid  chunks  chunk/s  cpu_mean  cpu_peak  cpu/chunk  rss_peak_mb  wg_tiles  wg_mean_s  wg_max_s",
        ]
        for s in summaries:
            cg = s.get("chunkgen")
            if not cg:
                continue
            target = f"{cg['target_x']:.0f}/{cg['target_y']:.0f}/{cg['target_z']:.0f}"
            lines.append(
                f"{s['service']:<10} {target:<24} {str(s.get('worldgen_halo')):>4}  {cg['joined']:>6}  {cg['udp']:>3}  {str(cg['valid']):>5}  {cg['chunks']:>6}  "
                f"{cg['chunks_per_s']:>7}  {cg['cpu_mean_cores']:>8}  {cg['cpu_peak_cores']:>8}  "
                f"{str(cg['cpu_per_chunk']):>9}  {cg['rss_peak_mb']:>11}  {cg['worldgen_tiles']:>8}  "
                f"{str(cg['worldgen_mean_s']):>9}  {str(cg['worldgen_max_s']):>8}"
            )
    lines += ["", "Per-service logs:"]
    for s in summaries:
        lines.append(f"  {s['service']}: {s['log']}")
    summary_path.write_text("\n".join(lines) + "\n")

    if args.json:
        json_path = out.with_suffix(".json")
        json_path.write_text(json.dumps({"summaries": summaries, "config": vars(args) if False else {
            "services": services,
            "world": args.world,
            "save": str(save_source) if save_source else None,
            "seed": args.seed,
            "clients": args.clients,
            "duration": args.duration,
            "warmup": args.warmup,
            "interval": args.interval,
            "host": machine,
        }}, indent=2, default=str) + "\n")
        print(f"JSON summary written to {json_path}")

    print()
    print(summary_path.read_text())
    print(f"Raw samples: {out}")
    print(f"Events:      {events_path}")
    invalid = [s for s in summaries if s.get("load_valid") is False]
    invalid += [
        s for s in summaries
        if s.get("chunkgen") and s["chunkgen"].get("valid") is False
    ]
    if invalid:
        print()
        print("!! INVALID BENCHMARK: UDP/join validation failed")
        for s in invalid:
            if s.get("load_valid") is False:
                print(
                    f"   {s['service']}: {s['load_udp']}/{s['load_clients']} clients used UDP "
                    f"({s['load_transport']})"
                )
            cg = s.get("chunkgen")
            if cg and cg.get("valid") is False:
                print(
                    f"   {s['service']} chunkgen: {cg['udp']}/{cg['joined']} clients used UDP"
                )
        if not args.allow_invalid:
            print("Results were written, but this run is not a valid comparison.")
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
