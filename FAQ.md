# Frequently asked questions

## Does Rusty Story support vanilla Vintage Story mods?

No. Rusty Story will not load vanilla Vintage Story mods or the vanilla
`.NET` mod loader.

## What will modding look like instead?

Rusty Story will implement its own Rust server modding system. Mods will be
native Rust code built against the server's mod API, with the same focus on
server-authoritative gameplay that the rest of the project uses.

## Why not support vanilla mods?

Performance is the main reason. Skipping the vanilla `.NET` mod layer lets us
keep the server fast, predictable and tightly integrated with the Rust
simulation.

The second reason is portability. Rust mods are much easier for people to port
from existing vanilla mods with an LLM: the C# behaviour can be translated
into a focused Rust mod against a documented API instead of maintaining a
compatibility layer for the entire vanilla mod ecosystem.

## Can I still use my existing mods?

Not as vanilla mods. They can be used as a reference for a Rust port once the
Rust modding API is available.
