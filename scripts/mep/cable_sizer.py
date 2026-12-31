#!/usr/bin/env python3
"""
Cable Sizing & Voltage Drop Calculator CLI (IEC 60364-5-52).

Adapted from wabdelgilil/cad-design-ai-skills.
MIT License - Copyright (c) 2026 Waleed Abdelgilil & Contributors.

Stdlib-only standalone CLI. Adds Ca/Cg derating, fixes 1ph fallback VD factor,
verifies effective ampacity against breaker rating, and supports --json output.
"""

from __future__ import annotations

import argparse
import json
import math
import sys
from typing import Any

# Standard copper XLPE/PVC cable sizes (mm2), base ampacity Iz0 at 30C (A),
# and voltage-drop factor (mV/A/m) for air/tray installation.
RATINGS: list[tuple[float, float, float]] = [
    (1.5, 18.0, 24.0),
    (2.5, 25.0, 14.5),
    (4.0, 34.0, 9.1),
    (6.0, 44.0, 6.0),
    (10.0, 61.0, 3.6),
    (16.0, 82.0, 2.3),
    (25.0, 109.0, 1.45),
    (35.0, 135.0, 1.05),
    (50.0, 168.0, 0.77),
    (70.0, 213.0, 0.54),
    (95.0, 258.0, 0.39),
    (120.0, 299.0, 0.31),
    (150.0, 344.0, 0.25),
    (185.0, 392.0, 0.20),
    (240.0, 461.0, 0.16),
    (300.0, 530.0, 0.13),
]


def _voltage_drop(mv_a_m: float, ib: float, length_m: float, system: str) -> float:
    """Calculate voltage drop in volts (preserving 2.0x factor for 1ph)."""
    factor = 1.0 if system == "3ph" else 2.0
    return (factor * mv_a_m * ib * length_m) / 1000.0


def _next_breaker(ib: float, min_breaker: float = 16.0) -> float:
    in_rating = math.ceil(ib / 5.0) * 5.0
    return max(min_breaker, in_rating)


def calculate_cable(
    load_kw: float,
    voltage: float,
    pf: float,
    length_m: float,
    system: str = "3ph",
    max_vd_percent: float = 3.0,
    ca: float = 1.0,
    cg: float = 1.0,
    min_breaker: float = 16.0,
) -> dict[str, Any]:
    if load_kw <= 0:
        raise ValueError("load_kw must be > 0")
    if voltage <= 0:
        raise ValueError("voltage must be > 0")
    if not (0 < pf <= 1.0):
        raise ValueError("pf must be in (0, 1.0]")
    if length_m <= 0:
        raise ValueError("length_m must be > 0")
    if system not in ("3ph", "1ph"):
        raise ValueError("system must be '3ph' or '1ph'")
    if max_vd_percent <= 0:
        raise ValueError("max_vd_percent must be > 0")
    if not (0 < ca <= 2.0):
        raise ValueError("ca must be in (0, 2.0]")
    if not (0 < cg <= 1.0):
        raise ValueError("cg must be in (0, 1.0]")

    if system == "3ph":
        ib = (load_kw * 1000.0) / (math.sqrt(3.0) * voltage * pf)
    else:
        ib = (load_kw * 1000.0) / (voltage * pf)

    in_rating = _next_breaker(ib, min_breaker=min_breaker)
    derating_factor = ca * cg
    required_iz0 = in_rating / derating_factor

    selected: tuple[float, float, float, float, float, float] | None = None
    for size, iz0, mv_a_m in RATINGS:
        iz_eff = iz0 * derating_factor
        if iz_eff < in_rating:
            continue
        vd = _voltage_drop(mv_a_m, ib, length_m, system)
        vd_pct = (vd / voltage) * 100.0
        if vd_pct <= max_vd_percent:
            selected = (size, iz0, iz_eff, vd, vd_pct, mv_a_m)
            break

    if selected is None:
        size, iz0, mv_a_m = RATINGS[-1]
        iz_eff = iz0 * derating_factor
        vd = _voltage_drop(mv_a_m, ib, length_m, system)
        vd_pct = (vd / voltage) * 100.0
        selected = (size, iz0, iz_eff, vd, vd_pct, mv_a_m)

    size, iz0, iz_eff, vd, vd_pct, _ = selected
    ampacity_ok = iz_eff >= in_rating
    vd_ok = vd_pct <= max_vd_percent
    reasons: list[str] = []
    if not ampacity_ok:
        reasons.append(
            f"effective ampacity {iz_eff:.2f} A < breaker rating {in_rating:.2f} A (parallel runs required)"
        )
    if not vd_ok:
        reasons.append(
            f"voltage drop {vd_pct:.2f}% > max allowed {max_vd_percent:.2f}% (parallel runs or shorter route required)"
        )

    return {
        "system": system,
        "load_kw": round(load_kw, 3),
        "voltage_V": round(voltage, 2),
        "pf": pf,
        "length_m": round(length_m, 2),
        "design_current_A": round(ib, 2),
        "breaker_rating_A": round(in_rating, 2),
        "ca": round(ca, 3),
        "cg": round(cg, 3),
        "derating_factor": round(derating_factor, 3),
        "required_nominal_ampacity_A": round(required_iz0, 2),
        "recommended_cable_mm2": size,
        "nominal_ampacity_A": round(iz0, 2),
        "effective_ampacity_A": round(iz_eff, 2),
        "voltage_drop_V": round(vd, 2),
        "voltage_drop_percent": round(vd_pct, 2),
        "max_allowed_percent": round(max_vd_percent, 2),
        "ampacity_compliant": ampacity_ok,
        "vd_compliant": vd_ok,
        "compliant": ampacity_ok and vd_ok,
        "issues": reasons,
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
        description="Engineering Cable Sizing & Voltage Drop Calculator (IEC 60364-5-52)"
    )
    parser.add_argument("--load", type=float, required=True, help="Connected load in kW")
    parser.add_argument("--voltage", type=float, default=400.0, help="System voltage (e.g. 400 or 230)")
    parser.add_argument("--pf", type=float, default=0.85, help="Power factor (default 0.85)")
    parser.add_argument("--length", type=float, required=True, help="One-way cable run length in meters")
    parser.add_argument("--system", choices=["3ph", "1ph"], default="3ph", help="Phase system")
    parser.add_argument("--max-vd", type=float, default=3.0, help="Max allowable voltage drop %% (default 3.0)")
    parser.add_argument("--ca", type=float, default=1.0, help="Ambient temperature derating factor Ca (default 1.0)")
    parser.add_argument("--cg", type=float, default=1.0, help="Grouping derating factor Cg (default 1.0)")
    parser.add_argument("--min-breaker", type=float, default=16.0, help="Minimum breaker rating A (default 16.0)")
    parser.add_argument("--json", action="store_true", help="Emit JSON output")
    args = parser.parse_args()

    res = calculate_cable(
        load_kw=args.load,
        voltage=args.voltage,
        pf=args.pf,
        length_m=args.length,
        system=args.system,
        max_vd_percent=args.max_vd,
        ca=args.ca,
        cg=args.cg,
        min_breaker=args.min_breaker,
    )

    if args.json:
        print(json.dumps(res, indent=2))
        return 0 if res["compliant"] else 1

    print("=" * 64)
    print(" CABLE SIZING & VOLTAGE DROP VERIFICATION REPORT")
    print("=" * 64)
    print(f" System / Voltage         : {res['system']} @ {res['voltage_V']} V, PF {res['pf']}")
    print(f" Design Current (Ib)      : {res['design_current_A']} A")
    print(f" Recommended Breaker (In) : {res['breaker_rating_A']} A")
    print(f" Derating (Ca x Cg)       : {res['ca']} x {res['cg']} = {res['derating_factor']}")
    print(f" Required Base Iz0        : {res['required_nominal_ampacity_A']} A")
    print(f" Recommended Copper Cable : {res['recommended_cable_mm2']} mm2")
    print(f" Ampacity (Iz0 -> Iz_eff) : {res['nominal_ampacity_A']} A -> {res['effective_ampacity_A']} A")
    print(f" Calculated Voltage Drop  : {res['voltage_drop_V']} V ({res['voltage_drop_percent']}%)")
    print(f" Allowable VD Limit       : {res['max_allowed_percent']}%")
    print(f" Verification Status      : {'[PASSED] COMPLIANT' if res['compliant'] else '[FAILED] NON-COMPLIANT'}")
    for issue in res["issues"]:
        print(f"   ! {issue}")
    print("=" * 64)
    return 0 if res["compliant"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
