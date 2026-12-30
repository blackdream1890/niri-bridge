// SPDX-License-Identifier: GPL-3.0-or-later
//! The same logical rectangles determine the visible seams and the actual
//! capture strips. IDs identify machines, not possibly identical output names.
use super::*;
use crate::geometry::{Boundary, Edge};

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Screen {
    pub id: String,
    pub label: String,
    pub output: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Screen {
    pub fn mobile(&self) -> bool {
        self.id.starts_with("m-")
    }
    fn port(&self, n: usize, edge: Edge, lo: i32, hi: i32) -> Port {
        let (start, length) = match edge {
            Edge::Left | Edge::Right => (self.y, self.height),
            _ => (self.x, self.width),
        };
        Port {
            id: self.id.clone(),
            edge: EdgeConfig {
                id: format!("seam{n}"),
                output: self.output.clone(),
                boundary: Boundary {
                    edge,
                    start: f64::from(lo - start) / f64::from(length),
                    end: f64::from(hi - start) / f64::from(length),
                },
            },
        }
    }
}

#[derive(Clone)]
pub(super) struct Port {
    pub id: String,
    pub edge: EdgeConfig,
}
pub(super) type Seam = [Port; 2];

pub(super) fn pin(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

pub(super) fn seams(screens: &[Screen], members: &BTreeSet<String>) -> Result<Vec<Seam>> {
    ensure!((2..=32).contains(&screens.len()), "layout_count_invalid");
    let mut keys = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let mut result = Vec::new();
    for (i, a) in screens.iter().enumerate() {
        ensure!(
            (64..=32768).contains(&a.width)
                && (64..=32768).contains(&a.height)
                && a.x.unsigned_abs() <= 1_000_000
                && a.y.unsigned_abs() <= 1_000_000
                && [&a.output, &a.label].iter().all(|s| !s.trim().is_empty()
                    && s.len() <= 128
                    && !s.chars().any(char::is_control))
                && keys.insert((&a.id, &a.output)),
            "layout_invalid"
        );
        if a.mobile() {
            ensure!(
                pin(&a.id[2..], 32) && a.output == "Android",
                "invalid mobile"
            );
        } else {
            ensure!(members.contains(&a.id), "unknown desktop");
            ids.insert(a.id.clone());
        }
        for b in &screens[..i] {
            let x = a.x.max(b.x);
            let y = a.y.max(b.y);
            let r = (a.x + a.width).min(b.x + b.width);
            let d = (a.y + a.height).min(b.y + b.height);
            ensure!(x >= r || y >= d, "layout_overlap");
            if a.id == b.id {
                continue;
            }
            let n = result.len();
            if x == r && y < d {
                let (l, h) = if a.x < b.x { (a, b) } else { (b, a) };
                result.push([l.port(n, Edge::Right, y, d), h.port(n, Edge::Left, y, d)]);
            } else if y == d && x < r {
                let (t, u) = if a.y < b.y { (a, b) } else { (b, a) };
                result.push([t.port(n, Edge::Bottom, x, r), u.port(n, Edge::Top, x, r)]);
            }
        }
    }
    ensure!(ids == *members, "missing desktop");
    let mut reached = BTreeSet::from([screens[0].id.clone()]);
    for _ in 0..screens.len() {
        for [a, b] in &result {
            if reached.contains(&a.id) || reached.contains(&b.id) {
                reached.extend([a.id.clone(), b.id.clone()]);
            }
        }
    }
    for s in screens {
        ensure!(reached.contains(&s.id), "disconnected screen");
        let edges: Vec<_> = result
            .iter()
            .flatten()
            .filter(|p| p.id == s.id)
            .map(|p| p.edge.clone())
            .collect();
        validate_edges(&edges)?;
    }
    Ok(result)
}

pub(super) fn routes(seams: &[Seam], online: &BTreeSet<String>, id: &str) -> Vec<(Port, Port)> {
    seams
        .iter()
        .filter(|s| s.iter().all(|p| online.contains(&p.id)))
        .filter_map(|[a, b]| {
            if a.id == id {
                Some((a.clone(), b.clone()))
            } else if b.id == id {
                Some((b.clone(), a.clone()))
            } else {
                None
            }
        })
        .collect()
}

/// A rotation may resize one tile, but may never move another participant or
/// acquire a new neighbor. Prefer preserving its center along the attached side.
pub(super) fn rotate(
    screens: &mut Vec<Screen>,
    members: &BTreeSet<String>,
    id: &str,
    landscape: bool,
) -> bool {
    let Some(i) = screens.iter().position(|s| s.id == id && s.mobile()) else {
        return false;
    };
    let s = &screens[i];
    if (s.width > s.height) == landscape || s.width == s.height {
        return true;
    }
    let neighbors = |links: &[Seam]| {
        let mut keys = BTreeSet::new();
        for [a, b] in links {
            for (src, dst) in [(a, b), (b, a)] {
                if src.id == id {
                    keys.insert((
                        src.edge.boundary.edge.as_str(),
                        dst.id.clone(),
                        dst.edge.output.clone(),
                    ));
                }
            }
        }
        keys
    };
    let Ok(links) = seams(screens, members) else {
        return false;
    };
    let expected = neighbors(&links);
    let (dx, dy) = (s.width - s.height, s.height - s.width);
    let mut best = None;
    for x in [0, dx / 2, dx] {
        for y in [0, dy / 2, dy] {
            let mut next = screens.clone();
            next[i].x += x;
            next[i].y += y;
            next[i].width = s.height;
            next[i].height = s.width;
            let cost = (2 * x - dx).abs() + (2 * y - dy).abs();
            if best.as_ref().is_none_or(|(score, _)| cost < *score)
                && let Ok(links) = seams(&next, members)
                && neighbors(&links) == expected
            {
                best = Some((cost, next));
            }
        }
    }
    if let Some((_, next)) = best {
        *screens = next;
        true
    } else {
        false
    }
}
