//! 1:1 port of `pepsicode/tui/idle_sharks.py` (top-down ASCII shark background
//! animation with 24-node spine bend history, pectoral/pelvic/caudal fins, eye,
//! gill slits, dorsal ridge, quantized RGB half-block shading, and transparent
//! foreground text compositing).

use std::collections::{HashMap, HashSet};
use std::f64::consts::PI;

use crate::text_layout::{char_display_width, strip_ansi};
use crate::theme::RESET;

pub const FRAME_INTERVAL_SECS: f64 = 0.1;
pub const MIN_WIDTH: usize = 50;
pub const MIN_HEIGHT: usize = 16;
pub const MAX_CELLS: usize = 120_000;

const ROW_UNITS: f64 = 2.0;
const NODES: usize = 24;
const MAX_BEND: f64 = 0.11;
const HISTORY_STEP: f64 = 0.05;
const MAX_HISTORY: usize = 640;

const BODY_TINT: (f64, f64, f64) = (0.94, 0.98, 1.08);
const QUANT: i32 = 13;
const MAX_LEVEL: i32 = 250;

const PECTORAL: (f64, f64, f64) = (0.15, 0.43, 0.26);
const PELVIC: (f64, f64, f64) = (0.57, 0.65, 0.085);
const CAUDAL: f64 = 0.085;
const DORSAL: (f64, f64) = (0.33, 0.47);
const SECOND_DORSAL: (f64, f64) = (0.71, 0.76);
const EYE: (f64, f64) = (0.10, 0.14);
const GILLS: (f64, f64) = (0.19, 0.29);

pub fn sharks_enabled() -> bool {
    !matches!(
        std::env::var("PEPSI_CODE_SHARKS").as_deref(),
        Ok("0") | Ok("false") | Ok("FALSE") | Ok("off")
    )
}

pub fn can_render(width: usize, height: usize) -> bool {
    width >= MIN_WIDTH && height >= MIN_HEIGHT && width * height <= MAX_CELLS
}

fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    v.clamp(lo, hi)
}

fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = clamp((x - edge0) / (edge1 - edge0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn half_width(s: f64) -> f64 {
    if s < 0.13 {
        0.09 * ((s / 0.13) * PI / 2.0).sin().powf(0.95)
    } else if s < 0.30 {
        0.09 + 0.016 * smoothstep(0.13, 0.30, s)
    } else if s < 0.84 {
        0.019 + 0.087 * (1.0 - (s - 0.30) / 0.54).powf(1.25)
    } else {
        let k = (s - 0.84) / 0.16;
        0.019 * (1.0 - k) + 0.012 * (k * PI).sin()
    }
}

fn shark_length(width: usize, rows: usize) -> f64 {
    clamp((width as f64 * 0.33).min(rows as f64 * 1.45), 16.0, 42.0)
}

fn swim_path(t: f64, width: f64, height: f64) -> (f64, f64) {
    let cx = width * 0.5 + width * 0.04 * (t * 0.013 + 0.5).sin();
    let cy = height * 0.5 + height * 0.03 * (t * 0.017 - 1.1).sin();
    let ry = height * 0.24 * (1.0 + 0.08 * (t * 0.027 + 1.7).sin());
    let hx = width * 0.20 * (1.0 + 0.07 * (t * 0.023 + 0.9).sin());
    let straight = 2.0 * hx;
    let turn = PI * ry;
    let lap = 2.0 * (straight + turn);
    let travelled = (6.2 * t + 2.4 * (t * 0.07).sin()).rem_euclid(lap);
    if travelled < straight {
        (cx - hx + travelled, cy - ry)
    } else if travelled < straight + turn {
        let a = -PI / 2.0 + (travelled - straight) / ry;
        (cx + hx + ry * a.cos(), cy + ry * a.sin())
    } else if travelled < 2.0 * straight + turn {
        (cx + hx - (travelled - straight - turn), cy + ry)
    } else {
        let a = PI / 2.0 + (travelled - 2.0 * straight - turn) / ry;
        (cx - hx + ry * a.cos(), cy + ry * a.sin())
    }
}

fn body_nodes(t: f64, width: f64, height: f64, length: f64) -> Vec<(f64, f64)> {
    let seg = length / (NODES - 1) as f64;
    let (mut px, mut py) = swim_path(t, width, height);
    let mut when = t;
    let mut arcs = vec![0.0];
    let mut angles = vec![0.0];
    let mut total = 0.0;
    let need = seg * (NODES - 1) as f64 * 1.05;
    while total < need && arcs.len() < MAX_HISTORY {
        when -= HISTORY_STEP;
        let (x, y) = swim_path(when, width, height);
        let step = (x - px).hypot(y - py);
        if step < 1e-6 {
            continue;
        }
        total += step;
        arcs.push(total);
        angles.push((y - py).atan2(x - px));
        px = x;
        py = y;
    }

    let mut nodes = vec![swim_path(t, width, height)];
    let mut angle = if angles.len() > 1 { angles[1] } else { 0.0 };
    let mut index = 0usize;
    for k in 1..NODES {
        let target = k as f64 * seg;
        while index + 1 < arcs.len().saturating_sub(1) && arcs[index + 1] < target {
            index += 1;
        }
        let wanted = angles[index];
        let delta = (wanted - angle).sin().atan2((wanted - angle).cos());
        angle += clamp(delta, -MAX_BEND, MAX_BEND);
        let last = *nodes.last().unwrap();
        nodes.push((last.0 + angle.cos() * seg, last.1 + angle.sin() * seg));
    }
    nodes
}

struct PoseInfo {
    length: f64,
    bank: f64,
    flex: f64,
}

fn pose(t: f64, width: f64, height: f64) -> (Vec<(f64, f64)>, PoseInfo) {
    let length = shark_length(width as usize, (height / ROW_UNITS).round() as usize);
    let nodes = body_nodes(t, width, height, length);

    let (x0, y0) = swim_path(t, width, height);
    let (x1, y1) = swim_path(t - 0.1, width, height);
    let speed = (x0 - x1).hypot(y0 - y1) / 0.1;
    let heading = (y0 - y1).atan2(x0 - x1);
    let (x2, y2) = swim_path(t - 0.45, width, height);
    let turned = (y1 - y2).atan2(x1 - x2);
    let turn = (heading - turned).sin().atan2((heading - turned).cos()) / 0.35;
    let phase = t * (2.2 + speed * 0.10);
    let swim = clamp(speed / 4.5, 0.55, 1.3);

    let count = nodes.len();
    let mut waved = Vec::with_capacity(count);
    for (k, &(px, py)) in nodes.iter().enumerate() {
        let s = k as f64 / (count - 1) as f64;
        let a = k.saturating_sub(1);
        let b = (k + 1).min(count - 1);
        let mut tx = nodes[a].0 - nodes[b].0;
        let mut ty = nodes[a].1 - nodes[b].1;
        let norm = tx.hypot(ty);
        if norm > 0.0 {
            tx /= norm;
            ty /= norm;
        }
        let amplitude = length * 0.055 * (0.1 + 0.9 * s.powf(1.8)) * swim;
        let offset = amplitude * (phase - s * 5.2).sin();
        waved.push((px - ty * offset, py + tx * offset));
    }

    let bank = clamp(turn * 0.45, -0.35, 0.35);
    let flex = 1.0 + 0.06 * (phase * 0.5).sin();
    (waved, PoseInfo { length, bank, flex })
}

#[derive(Clone, Copy)]
enum Mark {
    Fin,
    Body {
        margin: f64,
        s: f64,
        v: f64,
        nx: f64,
        ny: f64,
    },
}

fn in_triangle(px: f64, py: f64, a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> bool {
    let d1 = (px - b.0) * (a.1 - b.1) - (a.0 - b.0) * (py - b.1);
    let d2 = (px - c.0) * (b.1 - c.1) - (b.0 - c.0) * (py - c.1);
    let d3 = (px - a.0) * (c.1 - a.1) - (c.0 - a.0) * (py - a.1);
    let neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(neg && pos)
}

type Point2 = (f64, f64);
type Triangle2 = (Point2, Point2, Point2);

fn fill_triangle(
    marks: &mut HashMap<(usize, usize), Mark>,
    width: usize,
    sub_rows: usize,
    a: Point2,
    b: Point2,
    c: Point2,
    notch: Option<Triangle2>,
) {
    let min_x = a.0.min(b.0).min(c.0);
    let max_x = a.0.max(b.0).max(c.0);
    let min_y = a.1.min(b.1).min(c.1);
    let max_y = a.1.max(b.1).max(c.1);
    let c0 = min_x.floor().max(0.0) as usize;
    let c1 = (max_x.ceil().max(0.0) as usize).min(width.saturating_sub(1));
    let r0 = min_y.floor().max(0.0) as usize;
    let r1 = (max_y.ceil().max(0.0) as usize).min(sub_rows.saturating_sub(1));
    if c0 > c1 || r0 > r1 {
        return;
    }
    for row in r0..=r1 {
        let py = row as f64 + 0.5;
        for col in c0..=c1 {
            let px = col as f64 + 0.5;
            if !in_triangle(px, py, a, b, c) {
                continue;
            }
            if let Some((na, nb, nc)) = notch
                && in_triangle(px, py, na, nb, nc)
            {
                continue;
            }
            marks.entry((row, col)).or_insert(Mark::Fin);
        }
    }
}

fn rasterize(
    spine: &[(f64, f64)],
    width: usize,
    sub_rows: usize,
    info: &PoseInfo,
) -> HashMap<(usize, usize), Mark> {
    let mut marks: HashMap<(usize, usize), Mark> = HashMap::new();
    let count = spine.len();
    let mut centers = Vec::with_capacity(count);
    let mut normals = Vec::with_capacity(count);
    let mut widths = Vec::with_capacity(count);

    for (k, &(px, py)) in spine.iter().enumerate() {
        let a = k.saturating_sub(1);
        let b = (k + 1).min(count - 1);
        let tx = spine[b].0 - spine[a].0;
        let ty = spine[b].1 - spine[a].1;
        let norm = tx.hypot(ty).max(1e-6);
        let s = k as f64 / (count - 1) as f64;
        centers.push((px, py, s));
        normals.push((-ty / norm, tx / norm));
        widths.push(half_width(s) * info.length);
    }

    for k in 0..(count - 1) {
        let (ax, ay, sa) = centers[k];
        let (bx, by, sb) = centers[k + 1];
        let (wa, wb) = (widths[k], widths[k + 1]);
        let ((nax, nay), (nbx, nby)) = (normals[k], normals[k + 1]);
        for j in 0..3 {
            let f = j as f64 / 3.0;
            let px = ax + (bx - ax) * f;
            let py = ay + (by - ay) * f;
            let s = sa + (sb - sa) * f;
            let w = (wa + (wb - wa) * f).max(0.3);
            let mut nx = nax + (nbx - nax) * f;
            let mut ny = nay + (nby - nay) * f;
            let norm = nx.hypot(ny).max(1e-6);
            nx /= norm;
            ny /= norm;
            let mut v = -w;
            while v <= w {
                let gx = px + nx * v;
                let gy = py + ny * v;
                if gy >= 0.0 && gy < sub_rows as f64 && gx >= 0.0 && gx < width as f64 {
                    let key = (gy as usize, gx as usize);
                    let margin = w - v.abs();
                    let replace = match marks.get(&key) {
                        None | Some(Mark::Fin) => true,
                        Some(Mark::Body { margin: cur, .. }) => margin > *cur,
                    };
                    if replace {
                        marks.insert(
                            key,
                            Mark::Body {
                                margin,
                                s,
                                v,
                                nx,
                                ny,
                            },
                        );
                    }
                }
                v += 0.5;
            }
        }
    }

    // Pectoral fins with falcate trailing-edge notch
    for side in [1.0, -1.0] {
        let (s0, s1, reach) = PECTORAL;
        let tip_len = info.length * reach * info.flex * (1.0 - side * info.bank);
        let k0 = ((s0 * (count - 1) as f64).round() as usize).min(count - 2);
        let k1 = ((s1 * (count - 1) as f64).round() as usize).min(count - 2);
        let p0 = spine[k0];
        let p1 = spine[k1];
        let bx = p1.0 - p0.0;
        let by = p1.1 - p0.1;
        let blen = bx.hypot(by).max(1e-6);
        let (nx, ny) = normals[k1];
        let apex = (
            p1.0 + bx / blen * info.length * 0.12 + nx * tip_len * side,
            p1.1 + by / blen * info.length * 0.12 + ny * tip_len * side,
        );
        let mid = (
            p1.0 + (apex.0 - p1.0) * 0.45 - nx * tip_len * side * 0.16,
            p1.1 + (apex.1 - p1.1) * 0.45 - ny * tip_len * side * 0.16,
        );
        fill_triangle(
            &mut marks,
            width,
            sub_rows,
            p0,
            p1,
            apex,
            Some((p1, mid, apex)),
        );
    }

    // Pelvic fins & forked caudal tail
    for side in [1.0, -1.0] {
        let (s0, s1, reach) = PELVIC;
        let k0 = ((s0 * (count - 1) as f64).round() as usize).min(count - 2);
        let k1 = ((s1 * (count - 1) as f64).round() as usize).min(count - 2);
        let p0 = spine[k0];
        let p1 = spine[k1];
        let bx = p1.0 - p0.0;
        let by = p1.1 - p0.1;
        let blen = bx.hypot(by).max(1e-6);
        let (nx, ny) = normals[k1];
        let apex = (
            p1.0 + bx / blen * info.length * 0.02 + nx * info.length * reach * side,
            p1.1 + by / blen * info.length * 0.02 + ny * info.length * reach * side,
        );
        fill_triangle(&mut marks, width, sub_rows, p0, p1, apex, None);

        let k3 = ((0.86 * (count - 1) as f64).round() as usize).min(count - 2);
        let k4 = ((0.95 * (count - 1) as f64).round() as usize).min(count - 2);
        let (tnx, tny) = normals[count - 1];
        let tail = (
            spine[count - 1].0 + tnx * info.length * CAUDAL * side,
            spine[count - 1].1 + tny * info.length * CAUDAL * side,
        );
        fill_triangle(
            &mut marks, width, sub_rows, spine[k3], spine[k4], tail, None,
        );
    }

    marks
}

fn body_level(s: f64, v: f64, w: f64, nx: f64, ny: f64, margin: f64) -> i32 {
    let across = if w <= 1e-6 {
        1.0
    } else {
        (v.abs() / w).min(1.0)
    };
    let side = if v >= 0.0 { 1.0 } else { -1.0 };
    let facing = (nx * side * -0.6 + ny * side * -0.8) * across;
    let mut shade = clamp(0.60 - across * across * 0.50 + facing * 0.30, 0.0, 1.0);

    if (EYE.0..=EYE.1).contains(&s) && across > 0.5 {
        return 14;
    }
    if (GILLS.0..=GILLS.1).contains(&s) && across > 0.46 {
        let band = ((s - GILLS.0) / (GILLS.1 - GILLS.0) * 5.0) as i32;
        if band % 2 == 0 {
            return 30;
        }
    }
    if (DORSAL.0..=DORSAL.1).contains(&s) && across < 0.2 {
        return 158;
    }
    if (SECOND_DORSAL.0..=SECOND_DORSAL.1).contains(&s) && across < 0.36 {
        shade = shade.max(0.84);
    }

    let coverage = clamp(margin / 0.8, 0.0, 1.0);
    let level = 16.0 + 140.0 * shade.powf(0.9);
    ((level * (0.32 + 0.68 * coverage)) as i32).max(4)
}

fn level_rgb(level: i32) -> (u8, u8, u8) {
    let l = level as f64;
    (
        (l * BODY_TINT.0).min(255.0) as u8,
        (l * BODY_TINT.1).min(255.0) as u8,
        (l * BODY_TINT.2).min(255.0) as u8,
    )
}

fn quantize(level: i32) -> i32 {
    (level / QUANT).clamp(0, MAX_LEVEL / QUANT)
}

fn cell_style(top: i32, bottom: i32) -> String {
    let (tr, tg, tb) = level_rgb(top * QUANT);
    if bottom < 0 {
        format!("{RESET}\x1b[38;2;{tr};{tg};{tb}m\x1b[49m")
    } else {
        let (br, bg, bb) = level_rgb(bottom * QUANT);
        format!("{RESET}\x1b[38;2;{tr};{tg};{tb}m\x1b[48;2;{br};{bg};{bb}m")
    }
}

/// Half-block cells indexed by `(row, col)` -> `(glyph, ansi_style)`.
fn compute_cells(
    width: usize,
    height: usize,
    elapsed: f64,
) -> HashMap<usize, HashMap<usize, (char, String)>> {
    if !can_render(width, height) {
        return HashMap::new();
    }
    let (spine, info) = pose(elapsed.max(0.0), width as f64, height as f64 * ROW_UNITS);
    let marks = rasterize(&spine, width, height * 2, &info);

    let mut levels: HashMap<(usize, usize), [i32; 2]> = HashMap::new();
    for ((sub_r, col), mark) in marks {
        let lvl = match mark {
            Mark::Fin => 64,
            Mark::Body {
                margin,
                s,
                v,
                nx,
                ny,
            } => body_level(s, v, half_width(s) * info.length, nx, ny, margin),
        };
        let entry = levels.entry((sub_r / 2, col)).or_insert([-1, -1]);
        entry[sub_r % 2] = quantize(lvl);
    }

    let mut grid: HashMap<usize, HashMap<usize, (char, String)>> = HashMap::new();
    for ((row, col), [top, bottom]) in levels {
        let cell = if top >= 0 {
            ('▀', cell_style(top, bottom))
        } else {
            ('▄', cell_style(bottom, -1))
        };
        grid.entry(row).or_default().insert(col, cell);
    }
    grid
}

/// Composite the animated shark behind `foreground` rows, leaving `protected` rows
/// (composer + status bar) and every non-space foreground character completely intact.
pub fn compose_ocean(
    foreground: &[String],
    width: usize,
    height: usize,
    elapsed: f64,
    protected: &HashSet<usize>,
) -> Vec<String> {
    if !sharks_enabled() || !can_render(width, height) {
        return foreground.to_vec();
    }
    let grid = compute_cells(width, height, elapsed);
    if grid.is_empty() {
        return foreground.to_vec();
    }

    let mut result = Vec::with_capacity(height);
    for row in 0..height {
        let fg_line = foreground.get(row).map(String::as_str).unwrap_or("");
        if protected.contains(&row) || !grid.contains_key(&row) {
            result.push(fg_line.to_string());
            continue;
        }
        let shark_row = &grid[&row];
        if strip_ansi(fg_line).trim().is_empty() {
            // Fast path: empty foreground row -> paint shark glyphs directly
            let mut out = String::new();
            let mut cursor = 0usize;
            let mut cols: Vec<usize> = shark_row.keys().copied().collect();
            cols.sort_unstable();
            for col in cols {
                if col >= width {
                    break;
                }
                if col > cursor {
                    out.push_str(RESET);
                    for _ in cursor..col {
                        out.push(' ');
                    }
                }
                let (ch, ref style) = shark_row[&col];
                out.push_str(style);
                out.push(ch);
                cursor = col + 1;
            }
            out.push_str(RESET);
            result.push(out);
            continue;
        }

        // Foreground has visible text: overlay shark only on empty space cells
        let mut cells: Vec<(String, String, usize)> = Vec::new();
        let mut active_style = String::new();
        let mut chars = fg_line.chars().peekable();
        let mut col = 0usize;
        while let Some(c) = chars.next() {
            if c == '\x1b' && chars.peek() == Some(&'[') {
                let mut seq = String::from("\x1b[");
                chars.next();
                for next in chars.by_ref() {
                    seq.push(next);
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
                if seq == RESET {
                    active_style.clear();
                } else {
                    active_style.push_str(&seq);
                }
                continue;
            }
            let cw = char_display_width(c);
            if col + cw > width {
                break;
            }
            if c == ' '
                && active_style.is_empty()
                && let Some((sg, ss)) = shark_row.get(&col)
            {
                cells.push((sg.to_string(), ss.clone(), 1));
            } else {
                cells.push((c.to_string(), active_style.clone(), cw));
            }
            col += cw;
        }
        while col < width {
            if let Some((sg, ss)) = shark_row.get(&col) {
                cells.push((sg.to_string(), ss.clone(), 1));
            } else {
                cells.push((" ".to_string(), String::new(), 1));
            }
            col += 1;
        }

        let mut out = String::new();
        let mut prev_style = String::new();
        for (glyph, style, _) in cells {
            if style != prev_style {
                if style.is_empty() {
                    out.push_str(RESET);
                } else {
                    out.push_str(&style);
                }
                prev_style = style;
            }
            out.push_str(&glyph);
        }
        if !prev_style.is_empty() {
            out.push_str(RESET);
        }
        result.push(out);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_high_detail_shark_and_preserves_protected_rows() {
        assert!(can_render(80, 24));
        assert!(!can_render(40, 10));
        let fg = vec![String::new(); 24];
        let mut protected = HashSet::new();
        protected.insert(22);
        protected.insert(23);
        let composed = compose_ocean(&fg, 80, 24, 2.0, &protected);
        assert_eq!(composed.len(), 24);
        assert!(composed[22].is_empty());
        let shark_glyphs: usize = composed
            .iter()
            .map(|l| l.chars().filter(|&c| c == '▀' || c == '▄').count())
            .sum();
        assert!(
            shark_glyphs > 30,
            "expected rich shark silhouette, got {shark_glyphs}"
        );
    }
}
