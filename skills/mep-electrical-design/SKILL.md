---
name: mep-electrical-design
description: "Portable MEP electrical design rules (IEC 60364 / CIBSE / IESNA): lighting grids, S/MH & cove/downlight split, switching ergonomics, wet-area IP zones, branch circuit zoning, LED inrush Type C MCB, cable sizing with Ca/Cg derating & voltage drop, 3-phase R/Y/B balancing, and feeder/ELV separation. Complementary to `electrical-schematic` (which drafts IEC 60617 SLD/DOL DXFs via `doc__electrical_to_dxf`)."
allowed-tools: [ask_user_clarification, cad__inspect_drawing, cad__render, doc__electrical_to_dxf, file__inspect, file__read_chunk, file__write_text]
tags: [mep, electrical, lighting, lumen, lux, s-mh, cable-sizing, voltage-drop, derating, panel-balancing, wet-area, ip-zone, iec-60364, cctv, thiet-ke-dien, chieu-sang, cap-dien, sut-ap, can-bang-pha, khu-am-uot, cong-tac]
version: "1.0.0"
enabled: true
source-origin: "wabdelgilil/cad-design-ai-skills"
---

# MEP Electrical Design Rules (IEC 60364 / IESNA)

> Adapted from `wabdelgilil/cad-design-ai-skills` (MIT License, © 2026 Waleed Abdelgilil & Contributors).
> Regional values (Saudi SBC 401, SECO 400V/60Hz, Jeddah 55°C derating, BS 6004 91.44 m coil vs 105°C label, brands, SAR/VAT) are **configurable regional parameters**, not global defaults.

## Boundary vs `electrical-schematic`

- **`electrical-schematic`** (`doc__electrical_to_dxf`) drafts IEC 60617 SLD/DOL DXFs.
- **`mep-electrical-design`** sizes, zones, and verifies rooms, circuits, feeders, and balance before building `ElectricalSpec` v1.
- Standalone stdlib CLI tools (`cable_sizer.py`, `lumen_calculator.py`, `panel_balancer.py`) live in `scripts/mep/` (not auto-loaded by EAA).

## Lighting Grids & Comfort

- **Lumen method**: `N = ceil((E*A)/(CU*MF*Φ))`. Residential split: **40–50%** cove / **50–60%** downlights.
- **Spacing**: `S/MH ≤ 1.2–1.5`, `MH = H_ceiling − 0.75 m`. Wall offset = **`S/2`**.
- **Setbacks**: `25–30 cm` curtain box/window; `60–80 cm` wardrobe.
- **Glare (`UGR < 19`)**: keep downlights off pillows; align task spots to desks/vanities; keep symmetrical rows aligned (`X_top == X_bottom`).
- **Cove**: closed loop at `30–40 cm` wall setback, driver feed box (`≤ 5 m`/feed for LV LED strips), dedicated switch leg.

## Switching, Power & Wet Areas

- **Strike-side switch**: `15–20 cm` from door latch jamb, `1.10–1.20 m` AFF (never behind door swing or in columns).
- **Bedside**: mirrored 2-way switches (`R = 180° − L`) + 2 sockets/nightstand at `0.60–0.70 m` AFF.
- **TV hub**: `1.20–1.30 m` AFF (3–4 sockets + data + concealed conduit to `0.40 m`).
- **Kitchen**: no standard outlets `< 60 cm` from sink edge; dedicated radials for oven/hob/dishwasher + hood isolator.
- **Wet IP zones (IEC 60364-7-701)**: Zone 0 = SELV `≤12 V AC` IPX7; Zone 1 (to `2.25 m`) & Zone 2 (`+0.60 m`) = `≥IPX4` (IPX5 jets). Fan centered over toilet/shower on its **own gang**; vanity light parallel to basin mirror.
- **HVAC/ELV/CCTV**: `IP65` 2P isolator beside outdoor AC/pumps; dedicated heater/pump/lift circuits; separate 70 V PA from FA; sequential FA loops (`25 mm` EMT); CCTV `2.8–3.5 m` AFF facing entrants (no backlight) with cross-view overlap.

## Circuits, Cables & Balancing

- **4-zone lighting**: (1) Wet/Services, (2) Hospitality, (3) Circulation/Escape, (4) Private Suite; `≤10–12` points/circuit.
- **Protection**: 80% continuous rule (`I_design ≤ 0.8×I_n`); **Type C MCB** for LED inrush (`20–50×I_n`); `2.5 mm²` continuous PE to every point.
- **Cables**: `I_z = I_0×C_a×C_g ≥ I_n ≥ I_b`; `ΔV ≤ 3%` branch / `≤ 5%` total (`√3` 3ph, **`2.0×`** 1ph).
- **Legacy 220/127 V (regional)**: use **2P MCB** for single-phase 220 V loads (never 1P).
- **Containment/spares**: tray fill `≤40%` (target `30–35%`), supports `1.2–1.5 m`, `3.0 m` feeder slack (`1.5 m`/end), `20–30%` equipped spares + `30–40%` space-only.
- **Balance**: R/Y/B alternating; unbalance `≤5%` target (`≤10%` limit).

## Spatial Anchoring & Checklist

- Anchor to **net inner wall faces (Face A/B)** — never centerlines or stale `(X, Y)`. Run room bbox diff (`ΔX, ΔY`) before revisions.
- Verify: `S/MH ≤ 1.5`, setbacks, IP zones, radial loads, `C_a×C_g`, `ΔV%`, PE, and phase unbalance `≤10%`.
