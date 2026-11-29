# Schema generator

Extracts the Vintage Story network schema from `VintagestoryLib.dll`.

The game does not use protobuf-net annotations on its network packet classes.
Each `Packet_*` class instead contains static `<FieldName>FieldID` constants
that the hand-written `Packet_*Serializer` classes use as protobuf field
numbers. This tool reads those constants and the ECMA-335 field signatures
directly from assembly metadata.

## Setup

```bash
python3 -m venv .venv
. .venv/bin/activate
pip install -r requirements.txt
```

## Generate

```bash
.venv/bin/python tools/schema-gen/generate_schema.py \
  --dll extracted/VintagestoryLib.dll \
  --proto docs/protocol/vintage_story_1.22.7.proto \
  --ids docs/protocol/packet-ids.md \
  --json docs/protocol/schema-1.22.7.json
```

## Verify

```bash
.venv/bin/python tools/schema-gen/generate_schema.py \
  --dll extracted/VintagestoryLib.dll \
  --proto docs/protocol/vintage_story_1.22.7.proto \
  --ids docs/protocol/packet-ids.md \
  --json docs/protocol/schema-1.22.7.json \
  --check
```

`--check` exits non-zero if the checked-in output no longer matches the
assembly.

## Notes

* `NameCount` / `NameLength` fields are serializer bookkeeping and are not on
  the wire; they are omitted from the proto and listed as `non-wire` comments.
* `Packet_ClientIdEnum` and `Packet_ServerIdEnum` are the dispatch id spaces.
  Outer envelope tags are normally identical, but 1.22.7 intentionally differs
  for `RequestPositionTCP`, `UdpPacket`, `Queue`, and `CalendarUpdate`.
* Field types are taken from the CLR signatures. `uint8[]` becomes `bytes`,
  other arrays become `repeated`, and single-dimension arrays remain unpacked
  as required by the game's serializers.
