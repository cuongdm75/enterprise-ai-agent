#!/usr/bin/env python3
"""
Lumen Method Room Lighting Calculator CLI.

Adapted from wabdelgilil/cad-design-ai-skills.
MIT License - Copyright (c) 2026 Waleed Abdelgilil & Contributors.

Stdlib-only standalone CLI. Adds mounting-height (MH) and S/MH ratio check,
curtain/wardrobe/axis setbacks, optional cove/downlight lumen split, and --json output.
"""

from __future__ import annotations

import argparse
import json
import math
import sys
from typing import Any


def calculate_lighting(
    length: float,
    width: float,
    height: float = 2.8,
    target_lux: float = 300.0,
    fixture_lumens: float = 1000.0,
    cu: float = 0.65,
    mf: float = 0.80,
    work_plane: float = 0.75,
    max_smh: float = 1.5,
    curtain_setback: float = 0.0,
    wardrobe_setback: float = 0.0,
    setback_x: float = 0.0,
    setback_y: float = 0.0,
    cove_ratio: float = 0.0,
) -> dict[str, Any]:
    if length <= 0 or width <= 0 or height <= 0:
        raise ValueError("length, width, and height must be > 0")
    if target_lux <= 0 or fixture_lumens <= 0:
        raise ValueError("target_lux and fixture_lumens must be > 0")
    if not (0 < cu <= 1.0) or not (0 < mf <= 1.0):
        raise ValueError("cu and mf must be in (0, 1.0]")
    if work_plane < 0 or height <= work_plane:
        raise ValueError("height must be greater than work_plane")
    if max_smh <= 0:
        raise ValueError("max_smh must be > 0")
    if not (0.0 <= cove_ratio < 1.0):
        raise ValueError("cove_ratio must be in [0.0, 1.0)")
    if min(curtain_setback, wardrobe_setback, setback_x, setback_y) < 0:
        raise ValueError("setbacks must be >= 0")

    # Apply architectural setbacks to the active grid zone:
    # curtain_setback and wardrobe_setback are subtracted along width (Y) by default
    # unless user supplies explicit setback_x / setback_y overrides.
    eff_length = length - 2.0 * setback_x
    eff_width = width - 2.0 * setback_y - curtain_setback - wardrobe_setback
    if eff_length <= 0 or eff_width <= 0:
        raise ValueError("effective grid area after setbacks must be positive")

    room_area = length * width
    mh = height - work_plane
    required_total_flux = (target_lux * room_area) / (cu * mf)
    cove_flux = required_total_flux * cove_ratio
    downlight_flux = required_total_flux * (1.0 - cove_ratio)

    exact_fixtures = downlight_flux / fixture_lumens
    net_fixtures = max(1, math.ceil(exact_fixtures))

    # Choose initial grid using active-zone aspect ratio, then refine if S/MH exceeds max_smh.
    aspect_ratio = eff_length / eff_width
    ny = max(1, round(math.sqrt(net_fixtures / aspect_ratio)))
    nx = max(1, math.ceil(net_fixtures / ny))

    # Ensure spacing-to-mounting-height ratio compliance when feasible.
    max_allowed_spacing = max_smh * mh
    min_nx_smh = max(1, math.ceil(eff_length / max_allowed_spacing))
    min_ny_smh = max(1, math.ceil(eff_width / max_allowed_spacing))
    nx = max(nx, min_nx_smh)
    ny = max(ny, min_ny_smh)
    while nx * ny < net_fixtures:
        if (eff_length / nx) >= (eff_width / ny):
            nx += 1
        else:
            ny += 1

    final_count = nx * ny
    achieved_downlight_lux = (final_count * fixture_lumens * cu * mf) / room_area
    achieved_cove_lux = (cove_flux * cu * mf) / room_area
    achieved_total_lux = achieved_downlight_lux + achieved_cove_lux

    sx = eff_length / nx
    sy = eff_width / ny
    margin_x = setback_x + (sx / 2.0)
    margin_y_start = setback_y + curtain_setback + (sy / 2.0)
    margin_y_end = setback_y + wardrobe_setback + (sy / 2.0)

    smh_x = sx / mh
    smh_y = sy / mh
    smh_max_actual = max(smh_x, smh_y)
    smh_compliant = smh_max_actual <= max_smh + 1e-9

    return {
        "room_length_m": round(length, 2),
        "room_width_m": round(width, 2),
        "room_area_m2": round(room_area, 2),
        "effective_grid_length_m": round(eff_length, 2),
        "effective_grid_width_m": round(eff_width, 2),
        "ceiling_height_m": round(height, 2),
        "work_plane_m": round(work_plane, 2),
        "mounting_height_m": round(mh, 2),
        "target_lux": round(target_lux, 1),
        "cove_ratio": round(cove_ratio, 3),
        "cove_required_lumens": round(cove_flux, 1),
        "downlight_required_lumens": round(downlight_flux, 1),
        "achieved_lux": round(achieved_total_lux, 1),
        "achieved_downlight_lux": round(achieved_downlight_lux, 1),
        "nx": nx,
        "ny": ny,
        "total_fixtures": final_count,
        "grid_layout": f"{nx} fixtures along Length x {ny} fixtures along Width",
        "spacing_x_m": round(sx, 2),
        "spacing_y_m": round(sy, 2),
        "wall_margin_x_m": round(margin_x, 2),
        "wall_margin_y_curtain_side_m": round(margin_y_start, 2),
        "wall_margin_y_wardrobe_side_m": round(margin_y_end, 2),
        "setbacks_m": {
            "setback_x_each_side": round(setback_x, 2),
            "setback_y_each_side": round(setback_y, 2),
            "curtain_setback": round(curtain_setback, 2),
            "wardrobe_setback": round(wardrobe_setback, 2),
        },
        "smh_x": round(smh_x, 2),
        "smh_y": round(smh_y, 2),
        "smh_max": round(smh_max_actual, 2),
        "max_allowed_smh": round(max_smh, 2),
        "smh_compliant": smh_compliant,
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
        description="Lumen Method Lighting & Grid Calculator with S/MH & Setback Checks"
    )
    parser.add_argument("--length", type=float, required=True, help="Room length (X) in meters")
    parser.add_argument("--width", type=float, required=True, help="Room width (Y) in meters")
    parser.add_argument("--height", type=float, default=2.8, help="Ceiling height in meters (default 2.8)")
    parser.add_argument("--work-plane", type=float, default=0.75, help="Working plane height in meters (default 0.75)")
    parser.add_argument("--target-lux", type=float, default=300.0, help="Required lux level (default 300)")
    parser.add_argument("--lumens", type=float, default=1000.0, help="Rated lumens per downlight (default 1000)")
    parser.add_argument("--cu", type=float, default=0.65, help="Coefficient of Utilization (default 0.65)")
    parser.add_argument("--mf", type=float, default=0.80, help="Maintenance Factor (default 0.80)")
    parser.add_argument("--max-smh", type=float, default=1.5, help="Maximum S/MH ratio (default 1.5; ideal <= 1.2)")
    parser.add_argument("--curtain-setback", type=float, default=0.0, help="Curtain box setback along Y (e.g. 0.25-0.30 m)")
    parser.add_argument("--wardrobe-setback", type=float, default=0.0, help="Wardrobe setback along Y (e.g. 0.60-0.80 m)")
    parser.add_argument("--setback-x", type=float, default=0.0, help="Symmetric setback on each X wall (meters)")
    parser.add_argument("--setback-y", type=float, default=0.0, help="Symmetric setback on each Y wall (meters)")
    parser.add_argument("--cove-ratio", type=float, default=0.0, help="Fraction of flux assigned to indirect cove (e.g. 0.45)")
    parser.add_argument("--json", action="store_true", help="Emit JSON output")
    args = parser.parse_args()

    res = calculate_lighting(
        length=args.length,
        width=args.width,
        height=args.height,
        target_lux=args.target_lux,
        fixture_lumens=args.lumens,
        cu=args.cu,
        mf=args.mf,
        work_plane=args.work_plane,
        max_smh=args.max_smh,
        curtain_setback=args.curtain_setback,
        wardrobe_setback=args.wardrobe_setback,
        setback_x=args.setback_x,
        setback_y=args.setback_y,
        cove_ratio=args.cove_ratio,
    )

    if args.json:
        print(json.dumps(res, indent=2))
        return 0 if res["smh_compliant"] else 1

    print("=" * 64)
    print(" LUMEN METHOD LIGHTING DESIGN & GRID DISTRIBUTION")
    print("=" * 64)
    print(f" Room Area             : {res['room_area_m2']} m2 ({res['room_length_m']}m x {res['room_width_m']}m)")
    print(f" Active Grid Zone      : {res['effective_grid_length_m']}m x {res['effective_grid_width_m']}m")
    print(f" Mounting Height (MH)  : {res['mounting_height_m']} m (H={res['ceiling_height_m']} - WP={res['work_plane_m']})")
    print(f" Target / Achieved Lux : {res['target_lux']} / {res['achieved_lux']} Lux")
    if res["cove_ratio"] > 0:
        print(f" Cove / Downlight Flux : {res['cove_required_lumens']} lm / {res['downlight_required_lumens']} lm (ratio {res['cove_ratio']})")
    print(f" Total Luminaires      : {res['total_fixtures']} units")
    print(f" Orthogonal Grid       : {res['grid_layout']}")
    print(f" Spacing (Center-Ctr)  : X = {res['spacing_x_m']} m, Y = {res['spacing_y_m']} m")
    print(f" Wall Offset (S/2+SB)  : X = {res['wall_margin_x_m']} m, Y_curtain = {res['wall_margin_y_curtain_side_m']} m, Y_wardrobe = {res['wall_margin_y_wardrobe_side_m']} m")
    print(f" S/MH Check            : X = {res['smh_x']}, Y = {res['smh_y']} (max allowed {res['max_allowed_smh']})")
    print(f" S/MH Status           : {'[PASSED] COMPLIANT' if res['smh_compliant'] else '[FAILED] EXCEEDS S/MH LIMIT'}")
    print("=" * 64)
    return 0 if res["smh_compliant"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
