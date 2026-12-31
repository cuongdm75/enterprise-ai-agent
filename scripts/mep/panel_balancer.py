#!/usr/bin/env python3
"""
Three-Phase Electrical Distribution Board Balancer CLI.

Adapted from wabdelgilil/cad-design-ai-skills.
MIT License - Copyright (c) 2026 Waleed Abdelgilil & Contributors.

Stdlib-only standalone CLI. Adds JSON/CSV file input, odd/even stepped circuit
numbering (odd=lighting, even=power/special), neutral unbalance estimate, and --json output.
"""

from __future__ import annotations

import argparse
import csv
import json
import math
import sys
from pathlib import Path
from typing import Any

DEFAULT_SAMPLE_CIRCUITS: list[dict[str, Any]] = [
    {"name": "L1 (Living Lighting)", "load_va": 450, "type": "lighting"},
    {"name": "L2 (Bedrooms Lighting)", "load_va": 650, "type": "lighting"},
    {"name": "L3 (Kitchen/Corridor)", "load_va": 520, "type": "lighting"},
    {"name": "P1 (Living Sockets)", "load_va": 1800, "type": "power"},
    {"name": "P2 (Bed 1 Sockets)", "load_va": 1200, "type": "power"},
    {"name": "P3 (Bed 2 Sockets)", "load_va": 1200, "type": "power"},
    {"name": "P4 (Kitchen Sockets)", "load_va": 2200, "type": "power"},
    {"name": "AC1 (Living Room)", "load_va": 2800, "type": "power"},
    {"name": "AC2 (Master Bed)", "load_va": 2200, "type": "power"},
    {"name": "AC3 (Bed 2)", "load_va": 1800, "type": "power"},
    {"name": "WH1 (Water Heater 1)", "load_va": 1500, "type": "power"},
    {"name": "WH2 (Water Heater 2)", "load_va": 1500, "type": "power"},
]

LIGHTING_HINTS = ("light", "lighting", "ltg", "lamp", "cove", "spot", "chandelier")


def _infer_circuit_type(raw: dict[str, Any]) -> str:
    explicit = str(raw.get("type") or raw.get("kind") or raw.get("category") or "").strip().lower()
    if explicit in ("lighting", "light", "ltg"):
        return "lighting"
    if explicit in ("power", "socket", "hvac", "ac", "heater", "pump", "special", "radial"):
        return "power"
    name = str(raw.get("name", "")).strip().lower()
    if any(hint in name for hint in LIGHTING_HINTS) or (name.startswith("l") and len(name) > 1 and name[1].isdigit()):
        return "lighting"
    return "power"


def _normalize_circuit(raw: dict[str, Any]) -> dict[str, Any]:
    name = str(raw.get("name") or raw.get("label") or raw.get("circuit") or "").strip()
    if not name:
        raise ValueError(f"Circuit entry missing 'name': {raw}")

    if "load_va" in raw and raw["load_va"] not in (None, ""):
        load_va = float(raw["load_va"])
    elif "load_kw" in raw and raw["load_kw"] not in (None, ""):
        pf = float(raw.get("pf", 0.85) or 0.85)
        load_va = (float(raw["load_kw"]) * 1000.0) / pf
    elif "va" in raw and raw["va"] not in (None, ""):
        load_va = float(raw["va"])
    else:
        raise ValueError(f"Circuit '{name}' missing 'load_va' or 'load_kw'")

    if load_va < 0:
        raise ValueError(f"Circuit '{name}' has negative load: {load_va}")

    return {
        "name": name,
        "load_va": round(load_va, 2),
        "type": _infer_circuit_type(raw),
    }


def load_circuits(path: Path) -> list[dict[str, Any]]:
    suffix = path.suffix.lower()
    if suffix == ".json":
        data = json.loads(path.read_text(encoding="utf-8"))
        entries = data.get("circuits", data) if isinstance(data, dict) else data
        if not isinstance(entries, list):
            raise ValueError("JSON input must be a list of circuit objects or {'circuits': [...]}")
        return [_normalize_circuit(item) for item in entries]
    if suffix == ".csv":
        with path.open("r", encoding="utf-8-sig", newline="") as fh:
            reader = csv.DictReader(fh)
            return [_normalize_circuit({k.strip().lower(): v for k, v in row.items() if k}) for row in reader]
    raise ValueError(f"Unsupported input format '{path.suffix}' (expected .json or .csv)")


def assign_circuit_numbers(circuits: list[dict[str, Any]], panel_name: str = "DB-01") -> list[dict[str, Any]]:
    """Assign odd stepped numbers (01, 03...) to lighting and even (02, 04...) to power."""
    next_odd = 1
    next_even = 2
    numbered: list[dict[str, Any]] = []
    for c in circuits:
        item = dict(c)
        if item["type"] == "lighting":
            ckt_no = next_odd
            next_odd += 2
        else:
            ckt_no = next_even
            next_even += 2
        item["circuit_no"] = f"{ckt_no:02d}"
        item["circuit_ref"] = f"{ckt_no:02d}/ {panel_name}"
        numbered.append(item)
    return numbered


def balance_panel(
    circuits: list[dict[str, Any]],
    panel_name: str = "DB-01",
    line_to_neutral_v: float = 230.0,
) -> dict[str, Any]:
    if not circuits:
        raise ValueError("At least one circuit is required")

    numbered = assign_circuit_numbers(circuits, panel_name=panel_name)
    # Greedy LPT heuristic: place heaviest circuits first on lightest phase.
    sorted_circuits = sorted(numbered, key=lambda c: c["load_va"], reverse=True)

    phases: dict[str, dict[str, Any]] = {
        "R": {"load_va": 0.0, "circuits": []},
        "Y": {"load_va": 0.0, "circuits": []},
        "B": {"load_va": 0.0, "circuits": []},
    }

    for c in sorted_circuits:
        min_phase = min(phases.keys(), key=lambda p: phases[p]["load_va"])
        phases[min_phase]["load_va"] += c["load_va"]
        phases[min_phase]["circuits"].append(c)

    for p in phases.values():
        p["load_va"] = round(p["load_va"], 2)
        p["circuits"].sort(key=lambda c: int(c["circuit_no"]))

    loads = [phases["R"]["load_va"], phases["Y"]["load_va"], phases["B"]["load_va"]]
    total_load = sum(loads)
    avg_load = total_load / 3.0
    max_dev = max(abs(lv - avg_load) for lv in loads)
    unbalance_pct = (max_dev / avg_load) * 100.0 if avg_load > 0 else 0.0

    # Estimated neutral current magnitude for balanced PF loads at 120 deg phase shift.
    ir, iy, ib = (lv / line_to_neutral_v for lv in loads)
    neutral_sq = max(0.0, ir * ir + iy * iy + ib * ib - (ir * iy + iy * ib + ir * ib))
    neutral_a = math.sqrt(neutral_sq)

    if unbalance_pct <= 5.0:
        status = "PERFECTLY_BALANCED"
    elif unbalance_pct <= 10.0:
        status = "COMPLIANT"
    else:
        status = "EXCEEDS_THRESHOLD"

    return {
        "panel": panel_name,
        "line_to_neutral_V": line_to_neutral_v,
        "total_load_va": round(total_load, 2),
        "average_phase_load_va": round(avg_load, 2),
        "unbalance_percent": round(unbalance_pct, 2),
        "estimated_neutral_current_A": round(neutral_a, 2),
        "status": status,
        "compliant": unbalance_pct <= 10.0,
        "numbering_rule": "odd=lighting (01,03,...), even=power/special (02,04,...)",
        "phases": phases,
    }


def _configure_stdout() -> None:
    if hasattr(sys.stdout, "reconfigure"):
        try:
            sys.stdout.reconfigure(encoding="utf-8")
        except (OSError, ValueError):
            pass


def main() -> int:
    _configure_stdout()
    parser = argparse.ArgumentParser(
        description="Three-Phase Panel Schedule Balancing Optimizer with Odd/Even Circuit Numbering"
    )
    parser.add_argument("--input", type=Path, default=None, help="Path to JSON or CSV circuit list")
    parser.add_argument("--panel", type=str, default="DB-01", help="Panel tag for homerun references (default DB-01)")
    parser.add_argument("--vln", type=float, default=230.0, help="Phase-to-neutral voltage for neutral current est. (default 230)")
    parser.add_argument("--json", action="store_true", help="Emit JSON output")
    args = parser.parse_args()

    circuits = load_circuits(args.input) if args.input else list(DEFAULT_SAMPLE_CIRCUITS)
    res = balance_panel(circuits, panel_name=args.panel, line_to_neutral_v=args.vln)

    if args.json:
        print(json.dumps(res, indent=2))
        return 0 if res["compliant"] else 1

    print("=" * 72)
    print(f" THREE-PHASE PANEL SCHEDULE BALANCING OPTIMIZER  [{res['panel']}]")
    print("=" * 72)
    print(f" Numbering Rule: {res['numbering_rule']}")
    for p_name in ("R", "Y", "B"):
        p = res["phases"][p_name]
        print(f"\nPhase {p_name} Load: {p['load_va']:,.1f} VA ({len(p['circuits'])} circuits):")
        for c in p["circuits"]:
            print(f"  - {c['circuit_ref']:<14} [{c['type']:<8}] {c['name']:<26} : {c['load_va']:>7.1f} VA")
    print("-" * 72)
    print(f" Total Load             : {res['total_load_va']:,.1f} VA")
    print(f" Average Phase Load     : {res['average_phase_load_va']:,.1f} VA")
    print(f" Estimated Neutral I_N  : {res['estimated_neutral_current_A']:.2f} A (@ {res['line_to_neutral_V']} V)")
    print(f" Maximum Unbalance      : {res['unbalance_percent']:.2f}% (target <= 5%, limit <= 10%)")
    print(f" Verification Status    : {res['status']}")
    print("=" * 72)
    return 0 if res["compliant"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
