---
name: cad-audit-discipline
description: "Cross-cutting CAD audit and drafting discipline: mechanical layer/symbol census before edits, geometry-based unit verification (ignoring stale `$INSUNITS`), odd/even circuit numbering, mirrored homerun symmetry, clearance/masking rules, cross-discipline MEP reconciliation, IFC PDF baseline gating, and portable DXF/spreadsheet hygiene."
allowed-tools: [cad__inspect_drawing, cad__render, doc__dxf_qto, doc__electrical_to_dxf, file__inspect, file__read_chunk, file__write_text]
tags: [cad, dxf, dwg, cad-standards, cad-qa, layer, block, insunits, circuit-numbering, homerun, ifc, reconciliation, cable-tray, kiem-tra-ban-ve, lop-cad, khoi-cad, danh-so-mach, ban-ve-thi-cong, doi-soat]
version: "1.0.0"
enabled: true
source-origin: "wabdelgilil/cad-design-ai-skills"
---

# CAD Audit & Drafting Discipline

> Adapted from `wabdelgilil/cad-design-ai-skills` (MIT License, © 2026 Waleed Abdelgilil & Contributors).
> Complements `electrical-schematic` and `mep-electrical-design`. AutoCAD COM/LISP/active-editor rules are excluded for portability.

## Mechanical Fidelity Rules

- **No invented names**: inspect the real DXF layer/block census before writing or editing; reject any reference absent from source inventory.
- **Preserve source names verbatim**: never "fix" misspelled block names or rename opaque/auto-generated IDs; treat distinct variants (e.g. `Switch 2` vs `Switch 2 Gang`) separately.
- **Ignore stale `$INSUNITS`**: verify scale from real geometry (door `~0.8–1.0 m`, room spans) and pass units explicitly.
- **Multi-sheet ModelSpace**: check layouts first; consultant files often place all sheets in ModelSpace, requiring bbox clustering.
- **Anonymous blocks (`*U*`)**: resolve effective names when parsing source DWGs if supported; flag unresolved `*U*` instead of dropping counts.
- **Handles over coordinates**: track items by persistent entity handle (`DXF group 5`) during revision reconciliation.

## Circuit Numbering & Layout Hygiene

- **Odd/even stepped numbering**: **odd** (`01, 03, 05...`) = **lighting**; **even** (`02, 04, 06...`) = **small power**, step 2 per panel, zero-padded (`NN/ PANEL-DB`). Preserve legacy formats (`C XX YY P`) where existing drawings use them.
- **Homeruns & symmetry**: pair every arrow with a panel/circuit tag (`-> DB-01 / 01`). For mirrored plans, find vertical axis `a` maximizing `(x, 2a−x)` pairs and place arrows symmetrically. Keep `Controlled By Timer` notes.
- **Legends & text**: place legends outside the building with **`5–10 m` margin**; apply background masks/wipeouts and leaders to avoid overlap.
- **Zero-collision clearance**: keep **`1.0–1.5 m`** clearance between trays/feeders and equipment, isolators, panels, and access hatches; draw risers/drops explicitly instead of overlapping 2D projections.
- **Shop-drawing containment**: ladder trays use dual side rails, `300 mm` rungs, `3.0 m` couplers, concentric bends; offset parallel feeders `0.15–0.25 m` with color-coded leaders.

## Cross-Discipline & IFC Gates

- **IFC PDF gate**: DWGs may hold frozen/off or superseded ghost entities; reconcile counts against signed IFC PDFs before finalizing deliverables.
- **Cross-discipline parity**: match HVAC/heater/pump counts and ratings 1:1 with electrical isolators, DP switches, and breaker sizes.
- **`NIC` clouds**: exclude `NOT INCLUDED IN THE CONTRACT` / `BY OTHERS` items (ONT, UPS, dish antennas) from supply; keep contractor rough-in only.
- **DWG header**: read first 6 bytes (`AC1015`=2000, `AC1032`=2018+) before routing to converters.

## DXF/Spreadsheet Hygiene & Checklist

- **DXF**: expand inserts via virtual entity transforms; close nearly-shut polylines with explicit tolerance (`1e-3`–`1e-2`); init writers with standard linetypes (`setup=True` / fallback `Continuous`).
- **Spreadsheets**: cap tab names at **`31` chars**; use dynamic row maps (`item_row_map[id]`); keep nested sub-expressions free of leading `=` (one outer `=`); use dynamic minimum-price RFQ formulas.
- **Verify**: census, units, odd/even tags, legend/masking, `1.0–1.5 m` clearance, IFC parity, `NIC` exclusions, 31-char tabs.
