# Standalone MEP Engineering Calculator CLIs

Adapted from `wabdelgilil/cad-design-ai-skills` (MIT License, © 2026 Waleed Abdelgilil & Contributors).

> **Important EAA note:** Enterprise AI Agent's `SkillStore` reads **only** `SKILL.md` (and flat `.md`) files inside `<data_root>/skills/` — it does **not** discover, parse, or execute sidecar `.py` or `.json` files placed inside skill folders. These scripts therefore live under `scripts/mep/` as **standalone Python standard-library CLI / reference tools** with zero third-party dependencies.

## Included Tools

### 1. `cable_sizer.py`
IEC 60364-5-52 copper XLPE/PVC (30 °C base) cable sizing and voltage-drop checker.

**Enhancements over upstream:**
- Fixes the `1ph` fallback bug (preserves the `2.0 *` single-phase voltage-drop factor even when the largest cable exceeds the VD limit).
- Adds ambient-temperature derating (`--ca`) and grouping derating (`--cg`), checking `Iz_eff = Iz * Ca * Cg >= In >= Ib`.
- Reports failure accurately when neither ampacity nor VD passes.
- Adds `--json` structured output.

```bash
python scripts/mep/cable_sizer.py --load 15.5 --voltage 400 --pf 0.85 --length 45 --system 3ph --ca 0.76 --cg 0.80 --json
python scripts/mep/cable_sizer.py --load 3.2 --voltage 230 --pf 0.90 --length 55 --system 1ph --max-vd 3.0 --json
```

### 2. `lumen_calculator.py`
Lumen-method luminaire quantity estimator and orthogonal grid generator (`Nx × Ny`).

**Enhancements over upstream:**
- Uses `--height` and `--work-plane` (default `0.75 m`) to compute mounting height `MH` and check **`S/MH ≤ 1.5`** (configurable via `--max-smh`).
- Supports optional perimeter setbacks (`--curtain-setback`, `--wardrobe-setback`, `--setback-x`, `--setback-y`) while keeping `S/2` wall offset inside the active lit area.
- Optionally splits target lumens into indirect cove vs downlight ratios (`--cove-ratio`, e.g. `0.45` for 45% cove / 55% downlights).
- Adds `--json` structured output.

```bash
python scripts/mep/lumen_calculator.py --length 6.0 --width 4.0 --height 3.0 --target-lux 300 --lumens 1200 --curtain-setback 0.3 --wardrobe-setback 0.7 --json
```

### 3. `panel_balancer.py`
Greedy LPT three-phase (`R / Y / B`) distribution board load balancer.

**Enhancements over upstream:**
- Adds CLI file input (`--input`) supporting both **JSON** and **CSV** circuit schedules (with `name`, `load_va` or `load_kw`, and optional `type`/`kind`: `lighting` | `power` | `special`).
- Assigns **odd/even stepped circuit numbers** per panel (`01, 03, 05...` for lighting; `02, 04, 06...` for power/sockets/special loads) formatted as `NN/ <panel>`.
- Adds `--json` structured output and estimated neutral unbalance metric.

```bash
python scripts/mep/panel_balancer.py --panel DB-01 --json
python scripts/mep/panel_balancer.py --input circuits.json --panel DB-APT-01 --json
python scripts/mep/panel_balancer.py --input circuits.csv --panel DB-APT-01
```

## License

MIT License — Copyright (c) 2026 Waleed Abdelgilil & Contributors. See upstream repository `wabdelgilil/cad-design-ai-skills`.
