//! Shared sheet-scale (`A4`/`A3`/`A2`, mm) ASCII DXF (`AC1015`) builder and
//! headless `cadcraft-cli` / `solidcraft-cli` export helpers for engineering
//! drawing modules (`pid_dxf`, `electrical_dxf`, `mechanical_dxf`,
//! `mechanical_solid`).
//!
//! Conventions match `floorplan_dxf.rs` and `floorplan_solid.rs`:
//! - Metric millimeters (`$INSUNITS = 4`, `$MEASUREMENT = 1`)
//! - TrueType `VN` (`arial.ttf`) text style for Vietnamese & technical symbols
//! - Scaled `ENG_MM` dimension style
//! - Pure geometric dimensions & hatching so `cadcraft-cli` renders identically
//!   across viewers without relying on renderer dimstyle/hatch quirks.

use std::collections::BTreeSet;
use std::f64::consts::PI;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;

const CAD_FONT_FALLBACK: &str = "Arial,Segoe UI,Noto Sans,DejaVu Sans";
const CAD_EXPORT_TIMEOUT_SECS: u64 = 45;
const SOLID_EXPORT_TIMEOUT_SECS: u64 = 90;

/// Standard ISO landscape sheet sizes (dimensions in millimeters).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetSize {
    A4,
    A3,
    A2,
}

impl SheetSize {
    /// Parses a sheet size name (`"A4"`, `"A3"`, `"A2"`, case-insensitive).
    /// Defaults to [`SheetSize::A3`] for unrecognized names.
    pub fn from_name(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "A4" => Self::A4,
            "A2" => Self::A2,
            _ => Self::A3,
        }
    }

    /// Returns `(width_mm, height_mm)` in landscape orientation.
    pub fn dimensions_mm(self) -> (f64, f64) {
        match self {
            Self::A4 => (297.0, 210.0),
            Self::A3 => (420.0, 297.0),
            Self::A2 => (594.0, 420.0),
        }
    }

    /// Returns the uniform ISO border margin in millimeters.
    pub fn margin_mm(self) -> f64 {
        10.0
    }

    /// Returns `(width_mm, height_mm)` of the ISO title block for this sheet.
    pub fn titleblock_size_mm(self) -> (f64, f64) {
        match self {
            Self::A4 => (140.0, 32.0),
            Self::A3 | Self::A2 => (160.0, 36.0),
        }
    }
}

/// Metadata rendered inside the bottom-right ISO 7200 title block.
#[derive(Debug, Clone, Default)]
pub struct TitleBlockMeta {
    pub title: String,
    pub drawing_no: String,
    pub standard: String,
    pub scale: String,
    pub material_or_discipline: String,
    pub revision: String,
    pub author: String,
    pub date: String,
}

/// Layer specification entry used to populate the DXF `LAYER` table.
#[derive(Debug, Clone, Copy)]
pub struct DxfLayerDef {
    pub name: &'static str,
    pub color: i32,
    pub lineweight: i32,
    pub linetype: &'static str,
}

/// Deterministic sheet-scale ASCII DXF (`AC1015`) document builder.
pub struct DxfDoc {
    sheet: SheetSize,
    layers: Vec<(String, i32, i32, String)>,
    entities: String,
    dim_txt_h: f64,
    dim_arrow: f64,
    dim_exo: f64,
    dim_exe: f64,
}

impl DxfDoc {
    /// Creates a new `DxfDoc` for `sheet`, always ensuring layers `"0"`,
    /// `"FRAME"`, and `"TITLEBLOCK"` are registered even if omitted from `layers`.
    pub fn new(sheet: SheetSize, layers: &[DxfLayerDef]) -> Self {
        let mut reg: Vec<(String, i32, i32, String)> = Vec::with_capacity(layers.len() + 3);
        let mut seen: BTreeSet<String> = BTreeSet::new();

        for def in layers {
            let name = def.name.trim();
            if !name.is_empty() && seen.insert(name.to_string()) {
                let lt = if def.linetype.trim().is_empty() {
                    "CONTINUOUS"
                } else {
                    def.linetype.trim()
                };
                reg.push((name.to_string(), def.color, def.lineweight, lt.to_string()));
            }
        }

        for (name, color, lw, lt) in [
            ("0", 7, 18, "CONTINUOUS"),
            ("FRAME", 7, 35, "CONTINUOUS"),
            ("TITLEBLOCK", 7, 18, "CONTINUOUS"),
        ] {
            if seen.insert(name.to_string()) {
                reg.push((name.to_string(), color, lw, lt.to_string()));
            }
        }

        Self {
            sheet,
            layers: reg,
            entities: String::with_capacity(32 * 1024),
            dim_txt_h: 3.0,
            dim_arrow: 2.5,
            dim_exo: 1.0,
            dim_exe: 1.5,
        }
    }

    /// Returns the sheet size configured for this document.
    pub fn sheet(&self) -> SheetSize {
        self.sheet
    }

    /// Returns the ordered list of registered DXF layer names.
    pub fn layer_names(&self) -> Vec<String> {
        self.layers.iter().map(|(name, _, _, _)| name.clone()).collect()
    }

    /// Sets the dimension styling parameters (text height, arrowhead length,
    /// extension-line offset, and extension-line overshoot) in millimeters.
    pub fn set_dim_scale(&mut self, txt_h: f64, arrow: f64, exo: f64, exe: f64) {
        self.dim_txt_h = txt_h.max(0.5);
        self.dim_arrow = arrow.max(0.5);
        self.dim_exo = exo.max(0.0);
        self.dim_exe = exe.max(0.0);
    }

    /// Returns the safe interior drawing frame bounds `(x_min, y_min, x_max, y_max)`.
    pub fn drawing_area(&self) -> (f64, f64, f64, f64) {
        let (w, h) = self.sheet.dimensions_mm();
        let m = self.sheet.margin_mm();
        (m, m, w - m, h - m)
    }

    /// Returns the bottom-right title block bounds `(x1, y1, x2, y2)`.
    pub fn titleblock_rect(&self) -> (f64, f64, f64, f64) {
        let (_, y1, x2, _) = self.drawing_area();
        let (tb_w, tb_h) = self.sheet.titleblock_size_mm();
        (x2 - tb_w, y1, x2, y1 + tb_h)
    }

    // ---- Geometric primitives ----

    /// Draws a line segment on `layer`.
    pub fn line(&mut self, layer: &str, x1: f64, y1: f64, x2: f64, y2: f64) {
        write_line(&mut self.entities, layer, None, x1, y1, x2, y2);
    }

    /// Draws a line segment on `layer` with an explicit DXF linetype override.
    pub fn line_lt(&mut self, layer: &str, linetype: &str, x1: f64, y1: f64, x2: f64, y2: f64) {
        write_line(&mut self.entities, layer, Some(linetype), x1, y1, x2, y2);
    }

    /// Draws a lightweight 2D polyline on `layer`.
    pub fn polyline(&mut self, layer: &str, pts: &[(f64, f64)], closed: bool) {
        write_polyline(&mut self.entities, layer, None, pts, closed);
    }

    /// Draws a lightweight 2D polyline on `layer` with an explicit linetype override.
    pub fn polyline_lt(
        &mut self,
        layer: &str,
        linetype: &str,
        pts: &[(f64, f64)],
        closed: bool,
    ) {
        write_polyline(&mut self.entities, layer, Some(linetype), pts, closed);
    }

    /// Draws a closed axis-aligned rectangle on `layer`.
    pub fn rect(&mut self, layer: &str, x1: f64, y1: f64, x2: f64, y2: f64) {
        self.polyline(layer, &[(x1, y1), (x2, y1), (x2, y2), (x1, y2)], true);
    }

    /// Draws a circle on `layer`.
    pub fn circle(&mut self, layer: &str, cx: f64, cy: f64, r: f64) {
        write_circle(&mut self.entities, layer, None, cx, cy, r);
    }

    /// Draws a circle on `layer` with an explicit DXF linetype override.
    pub fn circle_lt(&mut self, layer: &str, linetype: &str, cx: f64, cy: f64, r: f64) {
        write_circle(&mut self.entities, layer, Some(linetype), cx, cy, r);
    }

    /// Draws a circular arc (angles in degrees, counter-clockwise from +X).
    pub fn arc(
        &mut self,
        layer: &str,
        cx: f64,
        cy: f64,
        r: f64,
        start_deg: f64,
        end_deg: f64,
    ) {
        if r <= 0.0 {
            return;
        }
        pair(&mut self.entities, 0, "ARC");
        pair(&mut self.entities, 8, layer);
        pair_f(&mut self.entities, 10, cx);
        pair_f(&mut self.entities, 20, cy);
        pair_f(&mut self.entities, 30, 0.0);
        pair_f(&mut self.entities, 40, r);
        pair_f(&mut self.entities, 50, start_deg);
        pair_f(&mut self.entities, 51, end_deg);
    }

    /// Draws a closed diamond centered at `(cx, cy)` with half-axes `(rx, ry)`.
    pub fn diamond(&mut self, layer: &str, cx: f64, cy: f64, rx: f64, ry: f64) {
        self.polyline(
            layer,
            &[(cx, cy + ry), (cx + rx, cy), (cx, cy - ry), (cx - rx, cy)],
            true,
        );
    }

    /// Draws a triangle defined by `p1`, `p2`, `p3` (closed or open).
    pub fn triangle(
        &mut self,
        layer: &str,
        p1: (f64, f64),
        p2: (f64, f64),
        p3: (f64, f64),
        closed: bool,
    ) {
        self.polyline(layer, &[p1, p2, p3], closed);
    }

    /// Draws single-line text using the `VN` (`arial.ttf`) text style.
    #[allow(clippy::too_many_arguments)]
    pub fn text(
        &mut self,
        layer: &str,
        x: f64,
        y: f64,
        h: f64,
        s: &str,
        h_align: i32,
        v_align: i32,
    ) {
        self.text_rot(layer, x, y, h, s, 0.0, h_align, v_align);
    }

    /// Draws rotated single-line text using the `VN` (`arial.ttf`) text style.
    #[allow(clippy::too_many_arguments)]
    pub fn text_rot(
        &mut self,
        layer: &str,
        x: f64,
        y: f64,
        h: f64,
        s: &str,
        rot_deg: f64,
        h_align: i32,
        v_align: i32,
    ) {
        let clean = sanitize_dxf_text(s);
        if clean.is_empty() || h <= 0.0 {
            return;
        }
        pair(&mut self.entities, 0, "TEXT");
        pair(&mut self.entities, 8, layer);
        pair_f(&mut self.entities, 10, x);
        pair_f(&mut self.entities, 20, y);
        pair_f(&mut self.entities, 30, 0.0);
        pair_f(&mut self.entities, 40, h);
        if rot_deg.abs() > 1e-6 {
            pair_f(&mut self.entities, 50, rot_deg);
        }
        pair(&mut self.entities, 1, &clean);
        pair(&mut self.entities, 7, "VN");
        if h_align != 0 || v_align != 0 {
            pair_i(&mut self.entities, 72, h_align);
            pair_f(&mut self.entities, 11, x);
            pair_f(&mut self.entities, 21, y);
            pair_f(&mut self.entities, 31, 0.0);
            pair_i(&mut self.entities, 73, v_align);
        }
    }

    /// Draws a filled triangular arrowhead whose tip is at `(tip_x, tip_y)`
    /// pointing in the direction `(dir_x, dir_y)`.
    #[allow(clippy::too_many_arguments)]
    pub fn arrow_head(
        &mut self,
        layer: &str,
        tip_x: f64,
        tip_y: f64,
        dir_x: f64,
        dir_y: f64,
        len: f64,
        width: f64,
    ) {
        let mag = (dir_x * dir_x + dir_y * dir_y).sqrt();
        if mag < 1e-9 || len <= 0.0 || width <= 0.0 {
            return;
        }
        let ux = dir_x / mag;
        let uy = dir_y / mag;
        let px = -uy;
        let py = ux;
        let hw = width * 0.5;
        let bx = tip_x - ux * len;
        let by = tip_y - uy * len;
        let p1 = (tip_x, tip_y);
        let p2 = (bx + px * hw, by + py * hw);
        let p3 = (bx - px * hw, by - py * hw);
        self.triangle(layer, p1, p2, p3, true);
        // Interior fill rays keep arrowheads solid/legible across all DXF renderers.
        for frac in [0.25_f64, 0.50_f64, 0.75_f64] {
            let ex = p2.0 + (p3.0 - p2.0) * frac;
            let ey = p2.1 + (p3.1 - p2.1) * frac;
            self.line(layer, tip_x, tip_y, ex, ey);
        }
    }

    /// Draws a junction dot using concentric circles for reliable solid fill.
    pub fn filled_dot(&mut self, layer: &str, cx: f64, cy: f64, r: f64) {
        if r <= 0.0 {
            return;
        }
        for scale in [1.0_f64, 0.72, 0.45, 0.2] {
            self.circle(layer, cx, cy, r * scale);
        }
    }

    /// Fills an axis-aligned rectangle with clipped 45° diagonal hatch lines.
    pub fn hatch_rect_45(
        &mut self,
        layer: &str,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        spacing: f64,
    ) {
        let (lx, hx) = if x1 <= x2 { (x1, x2) } else { (x2, x1) };
        let (ly, hy) = if y1 <= y2 { (y1, y2) } else { (y2, y1) };
        if hx <= lx || hy <= ly || spacing <= 0.05 {
            return;
        }
        let span = (hx - lx) + (hy - ly);
        let max_lines = 120.0;
        let step = (span / max_lines).max(spacing);
        // Sweep y = x + c so segments slope upward-right at 45°.
        let c_min = ly - hx;
        let c_max = hy - lx;
        let mut c = c_min + step;
        while c < c_max - 1e-6 {
            let sx = lx.max(ly - c);
            let sy = sx + c;
            let ex = hx.min(hy - c);
            let ey = ex + c;
            if ex > sx + 1e-4 && (ex - sx).abs() + (ey - sy).abs() > 0.05 {
                self.line(layer, sx, sy, ex, ey);
            }
            c += step;
        }
    }

    /// Fills a closed polygon with clipped 45° diagonal hatch lines using
    /// scanline intersections along `y - x = c`.
    pub fn hatch_polygon_45(&mut self, layer: &str, pts: &[(f64, f64)], spacing: f64) {
        if pts.len() < 3 || spacing <= 0.05 {
            return;
        }
        let mut c_min = f64::INFINITY;
        let mut c_max = f64::NEG_INFINITY;
        for &(x, y) in pts {
            let c = y - x;
            if c < c_min {
                c_min = c;
            }
            if c > c_max {
                c_max = c;
            }
        }
        if !c_min.is_finite() || !c_max.is_finite() || c_max <= c_min {
            return;
        }
        let span = c_max - c_min;
        let max_lines = 120.0;
        let step = (span / max_lines).max(spacing);
        let mut xs: Vec<f64> = Vec::with_capacity(16);
        let mut c = c_min + step;
        let n = pts.len();
        while c < c_max - 1e-6 {
            xs.clear();
            for i in 0..n {
                let (x1, y1) = pts[i];
                let (x2, y2) = pts[(i + 1) % n];
                let d1 = (y1 - x1) - c;
                let d2 = (y2 - x2) - c;
                if (d1 >= 0.0 && d2 < 0.0) || (d2 >= 0.0 && d1 < 0.0) {
                    let denom = d1 - d2;
                    if denom.abs() > 1e-12 {
                        let t = d1 / denom;
                        xs.push(x1 + t * (x2 - x1));
                    }
                }
            }
            xs.sort_by(|a, b| a.total_cmp(b));
            let mut idx = 0;
            while idx + 1 < xs.len() {
                let sx = xs[idx];
                let ex = xs[idx + 1];
                if ex - sx > 0.05 {
                    self.line(layer, sx, sx + c, ex, ex + c);
                }
                idx += 2;
            }
            c += step;
        }
    }

    // ---- Pure-geometric dimensions ----

    /// Draws a horizontal linear dimension with extension lines, arrowheads,
    /// and centered `VN` label text.
    #[allow(clippy::too_many_arguments)]
    pub fn dim_linear_h(
        &mut self,
        layer: &str,
        x1: f64,
        x2: f64,
        y_ref: f64,
        y_dim: f64,
        label: &str,
    ) {
        let (lx, rx) = if x1 <= x2 { (x1, x2) } else { (x2, x1) };
        let span = rx - lx;
        let dir_y = if y_dim >= y_ref { 1.0 } else { -1.0 };
        let y_ext_start = y_ref + dir_y * self.dim_exo;
        let y_ext_end = y_dim + dir_y * self.dim_exe;
        self.line(layer, lx, y_ext_start, lx, y_ext_end);
        self.line(layer, rx, y_ext_start, rx, y_ext_end);

        let a_len = self.dim_arrow;
        let a_wid = a_len * 0.34;
        if span >= 4.0 * a_len {
            self.line(layer, lx, y_dim, rx, y_dim);
            self.arrow_head(layer, lx, y_dim, -1.0, 0.0, a_len, a_wid);
            self.arrow_head(layer, rx, y_dim, 1.0, 0.0, a_len, a_wid);
        } else {
            let tail = a_len * 1.8;
            self.line(layer, lx - tail, y_dim, rx + tail, y_dim);
            self.arrow_head(layer, lx, y_dim, 1.0, 0.0, a_len, a_wid);
            self.arrow_head(layer, rx, y_dim, -1.0, 0.0, a_len, a_wid);
        }

        let tx = (lx + rx) * 0.5;
        let ty = y_dim + self.dim_txt_h * 0.55;
        self.text(layer, tx, ty, self.dim_txt_h, label, 1, 1);
    }

    /// Draws a vertical linear dimension with extension lines, arrowheads, and
    /// centered rotated `VN` label text.
    #[allow(clippy::too_many_arguments)]
    pub fn dim_linear_v(
        &mut self,
        layer: &str,
        y1: f64,
        y2: f64,
        x_ref: f64,
        x_dim: f64,
        label: &str,
    ) {
        let (by, ty) = if y1 <= y2 { (y1, y2) } else { (y2, y1) };
        let span = ty - by;
        let dir_x = if x_dim >= x_ref { 1.0 } else { -1.0 };
        let x_ext_start = x_ref + dir_x * self.dim_exo;
        let x_ext_end = x_dim + dir_x * self.dim_exe;
        self.line(layer, x_ext_start, by, x_ext_end, by);
        self.line(layer, x_ext_start, ty, x_ext_end, ty);

        let a_len = self.dim_arrow;
        let a_wid = a_len * 0.34;
        if span >= 4.0 * a_len {
            self.line(layer, x_dim, by, x_dim, ty);
            self.arrow_head(layer, x_dim, by, 0.0, -1.0, a_len, a_wid);
            self.arrow_head(layer, x_dim, ty, 0.0, 1.0, a_len, a_wid);
        } else {
            let tail = a_len * 1.8;
            self.line(layer, x_dim, by - tail, x_dim, ty + tail);
            self.arrow_head(layer, x_dim, by, 0.0, 1.0, a_len, a_wid);
            self.arrow_head(layer, x_dim, ty, 0.0, -1.0, a_len, a_wid);
        }

        let tx = x_dim - self.dim_txt_h * 0.55;
        let cy = (by + ty) * 0.5;
        self.text_rot(layer, tx, cy, self.dim_txt_h, label, 90.0, 1, 1);
    }

    /// Draws a diameter dimension with arrows touching opposite sides of the
    /// circle and a horizontal leader shelf carrying `label`.
    #[allow(clippy::too_many_arguments)]
    pub fn dim_diameter(
        &mut self,
        layer: &str,
        cx: f64,
        cy: f64,
        r: f64,
        angle_deg: f64,
        leader_len: f64,
        label: &str,
    ) {
        if r <= 0.0 {
            return;
        }
        let rad = angle_deg * PI / 180.0;
        let ux = rad.cos();
        let uy = rad.sin();
        let p1x = cx - ux * r;
        let p1y = cy - uy * r;
        let p2x = cx + ux * r;
        let p2y = cy + uy * r;
        let ex = cx + ux * (r + leader_len.max(0.0));
        let ey = cy + uy * (r + leader_len.max(0.0));

        self.line(layer, p1x, p1y, ex, ey);
        let a_len = self.dim_arrow;
        let a_wid = a_len * 0.34;
        self.arrow_head(layer, p1x, p1y, -ux, -uy, a_len, a_wid);
        self.arrow_head(layer, p2x, p2y, ux, uy, a_len, a_wid);

        let shelf_dir = if ux >= 0.0 { 1.0 } else { -1.0 };
        let shelf_len = ((label.chars().count() as f64) * self.dim_txt_h * 0.62)
            .max(self.dim_txt_h * 3.0)
            + 2.0;
        let sx = ex + shelf_dir * shelf_len;
        self.line(layer, ex, ey, sx, ey);
        self.text(
            layer,
            (ex + sx) * 0.5,
            ey + self.dim_txt_h * 0.45,
            self.dim_txt_h,
            label,
            1,
            1,
        );
    }

    /// Draws a radius dimension from `(cx, cy)` to the rim along `angle_deg`
    /// with an outward leader shelf carrying `label`.
    #[allow(clippy::too_many_arguments)]
    pub fn dim_radius(
        &mut self,
        layer: &str,
        cx: f64,
        cy: f64,
        r: f64,
        angle_deg: f64,
        leader_len: f64,
        label: &str,
    ) {
        if r <= 0.0 {
            return;
        }
        let rad = angle_deg * PI / 180.0;
        let ux = rad.cos();
        let uy = rad.sin();
        let px = cx + ux * r;
        let py = cy + uy * r;
        let ex = cx + ux * (r + leader_len.max(0.0));
        let ey = cy + uy * (r + leader_len.max(0.0));

        self.line(layer, cx, cy, ex, ey);
        let a_len = self.dim_arrow;
        let a_wid = a_len * 0.34;
        self.arrow_head(layer, px, py, ux, uy, a_len, a_wid);

        let shelf_dir = if ux >= 0.0 { 1.0 } else { -1.0 };
        let shelf_len = ((label.chars().count() as f64) * self.dim_txt_h * 0.62)
            .max(self.dim_txt_h * 2.5)
            + 2.0;
        let sx = ex + shelf_dir * shelf_len;
        self.line(layer, ex, ey, sx, ey);
        self.text(
            layer,
            (ex + sx) * 0.5,
            ey + self.dim_txt_h * 0.45,
            self.dim_txt_h,
            label,
            1,
            1,
        );
    }

    // ---- Frame, title block, projection symbol, tables ----

    /// Draws the trimmed sheet boundary, ISO 5457 inner drawing border with
    /// centering marks, and the ISO 7200 title block at the bottom-right.
    pub fn draw_iso_frame_and_titleblock(&mut self, meta: &TitleBlockMeta) {
        let (w, h) = self.sheet.dimensions_mm();
        let (ix1, iy1, ix2, iy2) = self.drawing_area();

        // Outer sheet trim line (thin)
        self.rect("TITLEBLOCK", 0.0, 0.0, w, h);
        // Inner drawing frame (bold)
        self.rect("FRAME", ix1, iy1, ix2, iy2);

        // ISO 5457 centering marks at midpoints of the four border sides
        let mx = w * 0.5;
        let my = h * 0.5;
        self.line("FRAME", mx, 0.0, mx, iy1 + 4.0);
        self.line("FRAME", mx, h, mx, iy2 - 4.0);
        self.line("FRAME", 0.0, my, ix1 + 4.0, my);
        self.line("FRAME", w, my, ix2 - 4.0, my);

        // Title block box & internal grid
        let (tx1, ty1, tx2, ty2) = self.titleblock_rect();
        let tb_w = tx2 - tx1;
        let tb_h = ty2 - ty1;
        self.rect("FRAME", tx1, ty1, tx2, ty2);

        let y_mid1 = ty1 + tb_h * 0.28;
        let y_mid2 = ty1 + tb_h * 0.56;
        self.line("TITLEBLOCK", tx1, y_mid1, tx2, y_mid1);
        self.line("TITLEBLOCK", tx1, y_mid2, tx2, y_mid2);

        // Row 1 (top, y_mid2..ty2): Title spanning full width
        let title_h = fit_text_height(&meta.title, tb_w - 6.0, 4.2, 2.2);
        self.text("TITLEBLOCK", tx1 + 2.0, ty2 - 2.6, 1.5, "TITLE", 0, 2);
        self.text(
            "TITLEBLOCK",
            (tx1 + tx2) * 0.5,
            (y_mid2 + ty2) * 0.5 - 1.0,
            title_h,
            &meta.title,
            1,
            2,
        );

        // Row 2 (middle, y_mid1..y_mid2): DWG NO. | STANDARD | SCALE
        let c1 = tx1 + tb_w * 0.45;
        let c2 = tx1 + tb_w * 0.80;
        self.line("TITLEBLOCK", c1, y_mid1, c1, y_mid2);
        self.line("TITLEBLOCK", c2, y_mid1, c2, y_mid2);

        draw_tb_cell(self, tx1, y_mid1, c1, y_mid2, "DWG NO.", &meta.drawing_no, 2.6);
        draw_tb_cell(self, c1, y_mid1, c2, y_mid2, "STANDARD", &meta.standard, 2.3);
        draw_tb_cell(self, c2, y_mid1, tx2, y_mid2, "SCALE", &meta.scale, 2.5);

        // Row 3 (bottom, ty1..y_mid1): MAT./DISC. | AUTHOR | DATE | REV
        let b1 = tx1 + tb_w * 0.40;
        let b2 = tx1 + tb_w * 0.68;
        let b3 = tx1 + tb_w * 0.88;
        self.line("TITLEBLOCK", b1, ty1, b1, y_mid1);
        self.line("TITLEBLOCK", b2, ty1, b2, y_mid1);
        self.line("TITLEBLOCK", b3, ty1, b3, y_mid1);

        draw_tb_cell(
            self,
            tx1,
            ty1,
            b1,
            y_mid1,
            "MAT. / DISC.",
            &meta.material_or_discipline,
            2.2,
        );
        draw_tb_cell(self, b1, ty1, b2, y_mid1, "AUTHOR", &meta.author, 2.2);
        draw_tb_cell(self, b2, ty1, b3, y_mid1, "DATE", &meta.date, 2.2);
        draw_tb_cell(self, b3, ty1, tx2, y_mid1, "REV", &meta.revision, 2.5);
    }

    /// Draws the ISO 128 orthographic projection symbol centered at `(cx, cy)`.
    /// When `first_angle` is `true`, draws First-Angle (European/ISO) symbol;
    /// otherwise draws Third-Angle (US/ASME) symbol.
    pub fn draw_iso_projection_symbol(&mut self, cx: f64, cy: f64, first_angle: bool) {
        let r_big = 3.0;
        let r_small = 1.5;
        let cone_w = 5.5;
        let cone_offset = -3.8;
        let circ_offset = 4.2;

        let (cone_cx, circ_cx) = if first_angle {
            (cx + cone_offset, cx + circ_offset)
        } else {
            (cx - cone_offset, cx - circ_offset)
        };

        let x_l = cone_cx - cone_w * 0.5;
        let x_r = cone_cx + cone_w * 0.5;
        let (h_l, h_r) = if first_angle {
            (r_small, r_big)
        } else {
            (r_big, r_small)
        };

        self.polyline(
            "TITLEBLOCK",
            &[
                (x_l, cy - h_l),
                (x_l, cy + h_l),
                (x_r, cy + h_r),
                (x_r, cy - h_r),
            ],
            true,
        );
        self.circle("TITLEBLOCK", circ_cx, cy, r_big);
        self.circle("TITLEBLOCK", circ_cx, cy, r_small);

        // Centerlines
        let cl_min_x = cone_cx.min(circ_cx) - 4.5;
        let cl_max_x = cone_cx.max(circ_cx) + 4.5;
        self.line_lt("TITLEBLOCK", "CENTER", cl_min_x, cy, cl_max_x, cy);
        self.line_lt(
            "TITLEBLOCK",
            "CENTER",
            circ_cx,
            cy - r_big - 1.2,
            circ_cx,
            cy + r_big + 1.2,
        );
    }

    /// Draws a top-down schedule / BOM table starting at `(x_left, y_top)` and
    /// returns `y_bottom` after the last row.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_schedule_table(
        &mut self,
        layer_grid: &str,
        layer_text: &str,
        x_left: f64,
        y_top: f64,
        col_widths: &[f64],
        row_h: f64,
        title: &str,
        headers: &[&str],
        rows: &[Vec<String>],
    ) -> f64 {
        let total_w: f64 = col_widths.iter().copied().sum();
        if total_w <= 0.0 || row_h <= 0.0 || col_widths.is_empty() {
            return y_top;
        }
        let x_right = x_left + total_w;
        let mut y = y_top;

        // Optional table title row
        if !title.trim().is_empty() {
            let y_next = y - row_h * 1.15;
            self.rect(layer_grid, x_left, y_next, x_right, y);
            let h = fit_text_height(title, total_w - 4.0, (row_h * 0.48).min(3.0), 1.6);
            self.text(
                layer_text,
                (x_left + x_right) * 0.5,
                (y + y_next) * 0.5,
                h,
                title,
                1,
                2,
            );
            y = y_next;
        }

        let body_top = y;

        // Header row
        if !headers.is_empty() {
            let y_next = y - row_h;
            self.line(layer_grid, x_left, y, x_right, y);
            self.line(layer_grid, x_left, y_next, x_right, y_next);
            let mut cx = x_left;
            for (i, &cw) in col_widths.iter().enumerate() {
                let text = headers.get(i).copied().unwrap_or("");
                if !text.is_empty() {
                    let h = fit_text_height(text, cw - 2.0, (row_h * 0.42).min(2.4), 1.3);
                    self.text(layer_text, cx + cw * 0.5, (y + y_next) * 0.5, h, text, 1, 2);
                }
                cx += cw;
            }
            y = y_next;
        }

        // Data rows
        for row in rows {
            let y_next = y - row_h;
            self.line(layer_grid, x_left, y_next, x_right, y_next);
            let mut cx = x_left;
            for (i, &cw) in col_widths.iter().enumerate() {
                if let Some(cell) = row.get(i)
                    && !cell.is_empty()
                {
                    let h = fit_text_height(cell, cw - 2.0, (row_h * 0.40).min(2.2), 1.2);
                    self.text(layer_text, cx + 1.2, (y + y_next) * 0.5, h, cell, 0, 2);
                }
                cx += cw;
            }
            y = y_next;
        }

        let y_bottom = y;

        // Vertical grid borders for header + data rows
        let mut vx = x_left;
        self.line(layer_grid, vx, body_top, vx, y_bottom);
        for &cw in col_widths {
            vx += cw;
            self.line(layer_grid, vx, body_top, vx, y_bottom);
        }

        y_bottom
    }

    /// Serializes the entire document to valid `AC1015` ASCII DXF.
    pub fn finish(&self) -> String {
        let mut out = String::with_capacity(self.entities.len() + 4096);

        // ---- HEADER ----
        pair(&mut out, 0, "SECTION");
        pair(&mut out, 2, "HEADER");
        pair(&mut out, 9, "$ACADVER");
        pair(&mut out, 1, "AC1015");
        pair(&mut out, 9, "$INSUNITS");
        pair_i(&mut out, 70, 4); // Millimeters
        pair(&mut out, 9, "$MEASUREMENT");
        pair_i(&mut out, 70, 1); // Metric
        pair(&mut out, 9, "$LUNITS");
        pair_i(&mut out, 70, 2); // Decimal
        pair(&mut out, 9, "$LUPREC");
        pair_i(&mut out, 70, 2);
        pair(&mut out, 9, "$DIMTXT");
        pair_f(&mut out, 40, self.dim_txt_h);
        pair(&mut out, 9, "$DIMASZ");
        pair_f(&mut out, 40, self.dim_arrow);
        pair(&mut out, 9, "$DIMEXO");
        pair_f(&mut out, 40, self.dim_exo);
        pair(&mut out, 9, "$DIMEXE");
        pair_f(&mut out, 40, self.dim_exe);
        pair(&mut out, 9, "$DIMDEC");
        pair_i(&mut out, 70, 2);
        pair(&mut out, 9, "$TEXTSTYLE");
        pair(&mut out, 7, "VN");
        pair(&mut out, 9, "$DIMSTYLE");
        pair(&mut out, 2, "ENG_MM");
        pair(&mut out, 0, "ENDSEC");

        // ---- TABLES ----
        pair(&mut out, 0, "SECTION");
        pair(&mut out, 2, "TABLES");

        // LTYPE table
        pair(&mut out, 0, "TABLE");
        pair(&mut out, 2, "LTYPE");
        pair_i(&mut out, 70, 6);
        write_ltype(&mut out, "CONTINUOUS", "Solid line", &[]);
        write_ltype(&mut out, "DASHED", "Dashed __ __ __", &[4.0, -2.0]);
        write_ltype(&mut out, "HIDDEN", "Hidden _ _ _ _", &[2.5, -1.5]);
        write_ltype(
            &mut out,
            "DASHDOT",
            "Dash dot __ . __ .",
            &[8.0, -2.0, 1.5, -2.0],
        );
        write_ltype(
            &mut out,
            "CENTER",
            "Center ____ _ ____ _",
            &[10.0, -2.0, 2.0, -2.0],
        );
        write_ltype(
            &mut out,
            "PHANTOM",
            "Phantom ____ _ _ ____",
            &[10.0, -2.0, 2.0, -2.0, 2.0, -2.0],
        );
        pair(&mut out, 0, "ENDTAB");

        // LAYER table
        pair(&mut out, 0, "TABLE");
        pair(&mut out, 2, "LAYER");
        pair_i(&mut out, 70, self.layers.len() as i32);
        for (name, color, lw, lt) in &self.layers {
            write_layer(&mut out, name, *color, *lw, lt);
        }
        pair(&mut out, 0, "ENDTAB");

        // STYLE table (`Standard` + `VN` TrueType Arial)
        pair(&mut out, 0, "TABLE");
        pair(&mut out, 2, "STYLE");
        pair_i(&mut out, 70, 2);
        write_text_style(&mut out, "Standard", "txt");
        write_text_style(&mut out, "VN", "arial.ttf");
        pair(&mut out, 0, "ENDTAB");

        // DIMSTYLE table (`Standard` + `ENG_MM`)
        pair(&mut out, 0, "TABLE");
        pair(&mut out, 2, "DIMSTYLE");
        pair_i(&mut out, 70, 2);
        write_dimstyle(&mut out, "Standard", 2.5, 2.5, 0.625, 1.25);
        write_dimstyle(
            &mut out,
            "ENG_MM",
            self.dim_txt_h,
            self.dim_arrow,
            self.dim_exo,
            self.dim_exe,
        );
        pair(&mut out, 0, "ENDTAB");

        pair(&mut out, 0, "ENDSEC");

        // ---- BLOCKS (empty) ----
        pair(&mut out, 0, "SECTION");
        pair(&mut out, 2, "BLOCKS");
        pair(&mut out, 0, "ENDSEC");

        // ---- ENTITIES ----
        pair(&mut out, 0, "SECTION");
        pair(&mut out, 2, "ENTITIES");
        out.push_str(&self.entities);
        pair(&mut out, 0, "ENDSEC");

        pair(&mut out, 0, "EOF");
        out
    }
}

// ---- Low-level DXF writers ----

fn pair(out: &mut String, code: i32, val: &str) {
    let _ = writeln!(out, "{code:>3}\n{val}");
}

fn pair_i(out: &mut String, code: i32, val: i32) {
    let _ = writeln!(out, "{code:>3}\n{val}");
}

fn pair_f(out: &mut String, code: i32, val: f64) {
    let _ = writeln!(out, "{code:>3}\n{val:.3}");
}

fn sanitize_dxf_text(s: &str) -> String {
    s.chars()
        .map(|ch| match ch {
            '\r' | '\n' | '\t' => ' ',
            other => other,
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn fit_text_height(text: &str, max_width: f64, preferred: f64, min_h: f64) -> f64 {
    let len = text.chars().count().max(1) as f64;
    let est_max = (max_width.max(1.0)) / (len * 0.60);
    preferred.min(est_max).max(min_h).min(preferred)
}

fn draw_tb_cell(
    doc: &mut DxfDoc,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    label: &str,
    value: &str,
    preferred_h: f64,
) {
    let cw = (x2 - x1).max(1.0);
    doc.text("TITLEBLOCK", x1 + 1.5, y2 - 2.1, 1.35, label, 0, 2);
    let val_h = fit_text_height(value, cw - 3.0, preferred_h, 1.3);
    doc.text(
        "TITLEBLOCK",
        (x1 + x2) * 0.5,
        y1 + (y2 - y1) * 0.36,
        val_h,
        value,
        1,
        2,
    );
}

fn write_ltype(out: &mut String, name: &str, desc: &str, dashes: &[f64]) {
    pair(out, 0, "LTYPE");
    pair(out, 2, name);
    pair_i(out, 70, 0);
    pair(out, 3, desc);
    pair_i(out, 72, 65);
    pair_i(out, 73, dashes.len() as i32);
    let total: f64 = dashes.iter().map(|d| d.abs()).sum();
    pair_f(out, 40, total);
    for d in dashes {
        pair_f(out, 49, *d);
        pair_i(out, 74, 0);
    }
}

fn write_layer(out: &mut String, name: &str, color: i32, lineweight: i32, linetype: &str) {
    pair(out, 0, "LAYER");
    pair(out, 2, name);
    pair_i(out, 70, 0);
    pair_i(out, 62, color);
    pair(out, 6, linetype);
    pair_i(out, 370, lineweight);
}

fn write_text_style(out: &mut String, name: &str, font: &str) {
    pair(out, 0, "STYLE");
    pair(out, 2, name);
    pair_i(out, 70, 0);
    pair_f(out, 40, 0.0);
    pair_f(out, 41, 1.0);
    pair_f(out, 50, 0.0);
    pair_i(out, 71, 0);
    pair_f(out, 42, 2.5);
    pair(out, 3, font);
    pair(out, 4, "");
}

fn write_dimstyle(out: &mut String, name: &str, txt_h: f64, asz: f64, exo: f64, exe: f64) {
    pair(out, 0, "DIMSTYLE");
    pair(out, 2, name);
    pair_i(out, 70, 0);
    pair_f(out, 41, asz);
    pair_f(out, 42, exo);
    pair_f(out, 44, exe);
    pair_f(out, 140, txt_h);
    pair_i(out, 271, 2);
}

fn write_line(
    out: &mut String,
    layer: &str,
    linetype: Option<&str>,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
) {
    pair(out, 0, "LINE");
    pair(out, 8, layer);
    if let Some(lt) = linetype {
        pair(out, 6, lt);
    }
    pair_f(out, 10, x1);
    pair_f(out, 20, y1);
    pair_f(out, 30, 0.0);
    pair_f(out, 11, x2);
    pair_f(out, 21, y2);
    pair_f(out, 31, 0.0);
}

fn write_polyline(
    out: &mut String,
    layer: &str,
    linetype: Option<&str>,
    pts: &[(f64, f64)],
    closed: bool,
) {
    if pts.len() < 2 {
        return;
    }
    pair(out, 0, "LWPOLYLINE");
    pair(out, 8, layer);
    if let Some(lt) = linetype {
        pair(out, 6, lt);
    }
    pair_i(out, 90, pts.len() as i32);
    pair_i(out, 70, i32::from(closed));
    for &(x, y) in pts {
        pair_f(out, 10, x);
        pair_f(out, 20, y);
    }
}

fn write_circle(
    out: &mut String,
    layer: &str,
    linetype: Option<&str>,
    cx: f64,
    cy: f64,
    r: f64,
) {
    if r <= 0.0 {
        return;
    }
    pair(out, 0, "CIRCLE");
    pair(out, 8, layer);
    if let Some(lt) = linetype {
        pair(out, 6, lt);
    }
    pair_f(out, 10, cx);
    pair_f(out, 20, cy);
    pair_f(out, 30, 0.0);
    pair_f(out, 40, r);
}

// ---- Free CLI & path helpers ----

/// Parses `args.export_formats` against `allowed`, deduplicating and preserving
/// order. Falls back to `defaults` only when `export_formats` is absent or not
/// an array.
pub fn parse_export_formats(args: &Value, allowed: &[&str], defaults: &[&str]) -> Vec<String> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let allowed_lower: BTreeSet<String> = allowed
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();

    if let Some(arr) = args.get("export_formats").and_then(Value::as_array) {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            if let Some(raw) = item.as_str() {
                let norm = raw.trim().to_ascii_lowercase();
                if allowed_lower.contains(&norm) && seen.insert(norm.clone()) {
                    out.push(norm);
                }
            }
        }
        return out;
    }

    let mut out = Vec::with_capacity(defaults.len());
    for &d in defaults {
        let norm = d.trim().to_ascii_lowercase();
        if allowed_lower.contains(&norm) && seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    out
}

/// Resolves an engineering output path from `output_path`, `path`, or
/// `output_dir` + `default_name`, safely confined inside `workspace` when set.
pub fn resolve_eng_output_path(
    workspace: Option<&Path>,
    args: &Value,
    default_name: &str,
) -> std::result::Result<PathBuf, String> {
    let raw_out = args
        .get("output_path")
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            args.get("output_dir")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|d| format!("{}/{default_name}", d.trim_end_matches(['/', '\\'])))
        })
        .unwrap_or_else(|| default_name.to_string());
    crate::floorplan_spec::resolve_output_path(workspace, &raw_out)
}

/// Strips a `.solid.json` double extension (case-insensitive) or a single
/// trailing extension from `path`.
pub fn strip_double_ext(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    let lower = s.to_ascii_lowercase();
    if lower.ends_with(".solid.json") {
        let cut = s.len().saturating_sub(".solid.json".len());
        PathBuf::from(&s[..cut])
    } else {
        path.with_extension("")
    }
}

/// Exports `dxf_path` into each requested format (`png`, `svg`, `pdf`, `dwg`)
/// using headless `cadcraft-cli`. Returns `(exported_files, warnings)`.
pub fn export_dxf_formats(
    workspace: Option<&Path>,
    dxf_path: &Path,
    formats: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut exported_files = Vec::new();
    let mut warnings = Vec::new();
    if formats.is_empty() {
        return (exported_files, warnings);
    }

    let Some(cad_cli) = locate_cadcraft_cli_opt(workspace) else {
        warnings.push(
            "`cadcraft-cli` not found; emitted DXF without raster/vector exports".to_string(),
        );
        return (exported_files, warnings);
    };

    for fmt in formats {
        let norm = fmt.trim().to_ascii_lowercase();
        let out_path = dxf_path.with_extension(&norm);
        let cli_args = if norm == "dwg" {
            vec![
                "convert".to_string(),
                dxf_path.to_string_lossy().into_owned(),
                out_path.to_string_lossy().into_owned(),
            ]
        } else {
            vec![
                "convert".to_string(),
                "--fontfallback".to_string(),
                CAD_FONT_FALLBACK.to_string(),
                dxf_path.to_string_lossy().into_owned(),
                out_path.to_string_lossy().into_owned(),
            ]
        };
        match crate::doc_tools::run_craft_cli_bounded(
            &cad_cli,
            &cli_args,
            CAD_EXPORT_TIMEOUT_SECS,
            "cadcraft-cli convert",
        ) {
            Ok((0, _, _)) if out_path.is_file() => {
                exported_files.push(out_path.to_string_lossy().into_owned());
            }
            Ok((code, _, stderr)) => {
                warnings.push(format!(
                    "cadcraft-cli export `.{norm}` failed (exit {code}): {}",
                    stderr.trim()
                ));
            }
            Err(err) => {
                warnings.push(format!("cadcraft-cli export `.{norm}` error: {err}"));
            }
        }
    }

    (exported_files, warnings)
}

/// Runs headless `solidcraft-cli run` on `script_path`, exports requested CAD/mesh
/// formats (`sc`, `step`, `stl`, `obj`, `3mf`, `glb`), and optionally captures an
/// isometric PNG snapshot (`<stem>_iso.png`).
///
/// Returns `(step_path_opt, exported_files, warnings)`.
pub fn export_solid_script(
    workspace: Option<&Path>,
    stem_path: &Path,
    script_path: &Path,
    formats: &[String],
) -> (Option<String>, Vec<String>, Vec<String>) {
    let mut exported_files = Vec::new();
    let mut warnings = Vec::new();
    let mut step_out_path: Option<String> = None;
    if formats.is_empty() {
        return (step_out_path, exported_files, warnings);
    }

    let Some(sol_cli) = locate_solidcraft_cli_opt(workspace) else {
        warnings.push(
            "`solidcraft-cli` not found; emitted SolidCraft JSON script only".to_string(),
        );
        return (step_out_path, exported_files, warnings);
    };

    let sc_path = stem_path.with_extension("sc");
    let want_sc = formats.iter().any(|f| f.eq_ignore_ascii_case("sc"))
        || formats.iter().any(|f| f.eq_ignore_ascii_case("png"));

    let mut cli_args = vec![
        "run".to_string(),
        script_path.to_string_lossy().into_owned(),
    ];
    if want_sc {
        cli_args.push("--save".to_string());
        cli_args.push(sc_path.to_string_lossy().into_owned());
    }
    for fmt in formats {
        let norm = fmt.trim().to_ascii_lowercase();
        if matches!(norm.as_str(), "step" | "stl" | "obj" | "3mf" | "glb") {
            let p = stem_path.with_extension(&norm);
            cli_args.push("--out".to_string());
            cli_args.push(p.to_string_lossy().into_owned());
        }
    }

    match crate::doc_tools::run_craft_cli_bounded(
        &sol_cli,
        &cli_args,
        SOLID_EXPORT_TIMEOUT_SECS,
        "solidcraft-cli run",
    ) {
        Ok((0, _, _)) => {
            if want_sc && sc_path.is_file() && formats.iter().any(|f| f.eq_ignore_ascii_case("sc"))
            {
                exported_files.push(sc_path.to_string_lossy().into_owned());
            }
            for fmt in formats {
                let norm = fmt.trim().to_ascii_lowercase();
                if matches!(norm.as_str(), "step" | "stl" | "obj" | "3mf" | "glb") {
                    let p = stem_path.with_extension(&norm);
                    if p.is_file() {
                        let s = p.to_string_lossy().into_owned();
                        if norm == "step" {
                            step_out_path = Some(s.clone());
                        }
                        exported_files.push(s);
                    }
                }
            }
            if formats.iter().any(|f| f.eq_ignore_ascii_case("png")) && sc_path.is_file() {
                let png_path = PathBuf::from(format!("{}_iso.png", stem_path.to_string_lossy()));
                let snap_args = vec![
                    "snapshot".to_string(),
                    sc_path.to_string_lossy().into_owned(),
                    "--out".to_string(),
                    png_path.to_string_lossy().into_owned(),
                    "--view".to_string(),
                    "iso".to_string(),
                    "--width".to_string(),
                    "1280".to_string(),
                    "--height".to_string(),
                    "800".to_string(),
                ];
                match crate::doc_tools::run_craft_cli_bounded(
                    &sol_cli,
                    &snap_args,
                    SOLID_EXPORT_TIMEOUT_SECS,
                    "solidcraft-cli snapshot",
                ) {
                    Ok((0, _, _)) if png_path.is_file() => {
                        exported_files.push(png_path.to_string_lossy().into_owned());
                    }
                    Ok((code, _, stderr)) => warnings.push(format!(
                        "solidcraft-cli snapshot failed (exit {code}): {}",
                        stderr.trim()
                    )),
                    Err(err) => warnings.push(format!("solidcraft-cli snapshot error: {err}")),
                }
            }
        }
        Ok((code, _, stderr)) => warnings.push(format!(
            "solidcraft-cli run failed (exit {code}): {}",
            stderr.trim()
        )),
        Err(err) => warnings.push(format!("solidcraft-cli run error: {err}")),
    }

    (step_out_path, exported_files, warnings)
}

fn locate_cadcraft_cli_opt(workspace: Option<&Path>) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "cadcraft-cli.exe"
    } else {
        "cadcraft-cli"
    };
    if let Some(ws) = workspace {
        for rel in ["../../apps/cad", "../apps/cad"] {
            if let Some(found) =
                crate::cli_discovery::discover_highest_semver_cli(&ws.join(rel), exe_name)
            {
                return Some(found);
            }
        }
    }
    crate::doc_tools::resolve_craft_cli_binary("EAA_CAD_CLI", "cad", "cadcraft-cli", "CADCraft")
        .ok()
}

fn locate_solidcraft_cli_opt(workspace: Option<&Path>) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "solidcraft-cli.exe"
    } else {
        "solidcraft-cli"
    };
    if let Some(ws) = workspace {
        for rel in ["../../apps/solid", "../apps/solid"] {
            if let Some(found) =
                crate::cli_discovery::discover_highest_semver_cli(&ws.join(rel), exe_name)
            {
                return Some(found);
            }
        }
    }
    crate::doc_tools::resolve_craft_cli_binary(
        "EAA_SOLID_CLI",
        "solid",
        "solidcraft-cli",
        "SolidCraft",
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sheet_sizes_and_rects() {
        assert_eq!(SheetSize::from_name("a4"), SheetSize::A4);
        assert_eq!(SheetSize::from_name("A3"), SheetSize::A3);
        assert_eq!(SheetSize::from_name("a2"), SheetSize::A2);
        assert_eq!(SheetSize::from_name("unknown"), SheetSize::A3);
        assert_eq!(SheetSize::A4.dimensions_mm(), (297.0, 210.0));
        assert_eq!(SheetSize::A3.dimensions_mm(), (420.0, 297.0));
        assert_eq!(SheetSize::A2.dimensions_mm(), (594.0, 420.0));
        assert_eq!(SheetSize::A3.margin_mm(), 10.0);

        let doc = DxfDoc::new(SheetSize::A3, &[]);
        assert_eq!(doc.drawing_area(), (10.0, 10.0, 410.0, 287.0));
        assert_eq!(doc.titleblock_rect(), (250.0, 10.0, 410.0, 46.0));
        assert!(doc.layer_names().contains(&"0".to_string()));
        assert!(doc.layer_names().contains(&"FRAME".to_string()));
        assert!(doc.layer_names().contains(&"TITLEBLOCK".to_string()));
    }

    #[test]
    fn emits_ac1015_vn_style_linetypes_frame_dims_hatch_and_table() {
        let layers = [
            DxfLayerDef {
                name: "OUTLINE",
                color: 7,
                lineweight: 35,
                linetype: "CONTINUOUS",
            },
            DxfLayerDef {
                name: "DIM",
                color: 4,
                lineweight: 13,
                linetype: "CONTINUOUS",
            },
            DxfLayerDef {
                name: "HATCH",
                color: 8,
                lineweight: 9,
                linetype: "CONTINUOUS",
            },
        ];
        let mut doc = DxfDoc::new(SheetSize::A3, &layers);
        doc.set_dim_scale(3.2, 2.6, 1.0, 1.5);

        let meta = TitleBlockMeta {
            title: "MẶT BÍCH DN100 PN16".to_string(),
            drawing_no: "MEC-001".to_string(),
            standard: "ISO 128".to_string(),
            scale: "1:2".to_string(),
            material_or_discipline: "SUS304".to_string(),
            revision: "A".to_string(),
            author: "CAD Team".to_string(),
            date: "2026-12-30".to_string(),
        };
        doc.draw_iso_frame_and_titleblock(&meta);
        doc.draw_iso_projection_symbol(265.0, 56.0, true);
        doc.draw_iso_projection_symbol(290.0, 56.0, false);

        doc.rect("OUTLINE", 40.0, 100.0, 120.0, 160.0);
        doc.line_lt("OUTLINE", "CENTER", 30.0, 130.0, 130.0, 130.0);
        doc.circle_lt("OUTLINE", "DASHED", 80.0, 130.0, 18.0);
        doc.arc("OUTLINE", 80.0, 130.0, 24.0, 0.0, 180.0);
        doc.diamond("OUTLINE", 160.0, 130.0, 8.0, 8.0);
        doc.triangle("OUTLINE", (180.0, 120.0), (195.0, 120.0), (187.5, 135.0), true);
        doc.filled_dot("OUTLINE", 160.0, 130.0, 1.2);
        doc.hatch_rect_45("HATCH", 40.0, 100.0, 60.0, 160.0, 4.0);
        doc.hatch_polygon_45(
            "HATCH",
            &[
                (200.0, 100.0),
                (240.0, 100.0),
                (240.0, 120.0),
                (220.0, 120.0),
                (220.0, 150.0),
                (200.0, 150.0),
            ],
            5.0,
        );

        doc.dim_linear_h("DIM", 40.0, 120.0, 100.0, 88.0, "80");
        doc.dim_linear_v("DIM", 100.0, 160.0, 40.0, 28.0, "60");
        doc.dim_diameter("DIM", 80.0, 130.0, 18.0, 45.0, 10.0, "Ø36");
        doc.dim_radius("DIM", 80.0, 130.0, 24.0, 135.0, 10.0, "R24");

        let y_bot = doc.draw_schedule_table(
            "TITLEBLOCK",
            "TITLEBLOCK",
            250.0,
            260.0,
            &[18.0, 60.0, 30.0],
            7.0,
            "DANH MỤC VẬT TƯ",
            &["TAG", "MÔ TẢ", "SL"],
            &[vec!["1".into(), "Mặt bích DN100".into(), "2".into()]],
        );
        assert!(y_bot < 260.0);

        let dxf = doc.finish();
        assert!(dxf.starts_with("  0\nSECTION\n"));
        assert!(dxf.contains("$ACADVER\n  1\nAC1015\n"));
        assert!(dxf.contains("$INSUNITS\n 70\n4\n"));
        assert!(dxf.contains("$MEASUREMENT\n 70\n1\n"));
        assert!(dxf.contains("$TEXTSTYLE\n  7\nVN\n"));
        assert!(dxf.contains("arial.ttf\n"));
        assert!(dxf.contains("ENG_MM\n"));
        for lt in ["CONTINUOUS", "DASHED", "HIDDEN", "DASHDOT", "CENTER", "PHANTOM"] {
            assert!(dxf.contains(&format!("  2\n{lt}\n")), "missing linetype {lt}");
        }
        assert!(dxf.contains("MẶT BÍCH DN100 PN16\n"));
        assert!(dxf.contains("MEC-001\n"));
        assert!(dxf.contains("DANH MỤC VẬT TƯ\n"));
        assert!(dxf.contains("Ø36\n"));
        assert!(dxf.contains("R24\n"));
        assert!(dxf.contains("  0\nEOF\n"));
    }

    #[test]
    fn parse_export_formats_and_strip_double_ext() {
        let allowed = ["png", "svg", "pdf", "dwg"];
        let defaults = ["png", "svg"];

        assert_eq!(
            parse_export_formats(&json!({}), &allowed, &defaults),
            vec!["png".to_string(), "svg".to_string()]
        );
        assert_eq!(
            parse_export_formats(
                &json!({ "export_formats": ["PDF", "svg", "pdf", "bogus"] }),
                &allowed,
                &defaults
            ),
            vec!["pdf".to_string(), "svg".to_string()]
        );
        assert!(
            parse_export_formats(&json!({ "export_formats": [] }), &allowed, &defaults).is_empty()
        );

        assert_eq!(
            strip_double_ext(Path::new("out/flange.solid.json")),
            PathBuf::from("out/flange")
        );
        assert_eq!(
            strip_double_ext(Path::new("out/flange.sc")),
            PathBuf::from("out/flange")
        );
    }

    #[test]
    fn resolve_eng_output_path_respects_fallbacks() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let p1 = resolve_eng_output_path(Some(tmp.path()), &json!({}), "pid.dxf")
            .expect("default name");
        assert!(p1.ends_with("pid.dxf"));

        let p2 = resolve_eng_output_path(
            Some(tmp.path()),
            &json!({ "output_dir": "sub" }),
            "electrical.dxf",
        )
        .expect("output_dir fallback");
        assert!(p2.ends_with(Path::new("sub").join("electrical.dxf")));

        let err = resolve_eng_output_path(
            Some(tmp.path()),
            &json!({ "output_path": "../escape.dxf" }),
            "pid.dxf",
        );
        assert!(err.is_err());
    }
}
