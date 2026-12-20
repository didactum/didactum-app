//! Stable spatial memory coordinates for Living Sheet islands.
//!
//! Persists `(x, y, scale)` coordinates per `sheet_id` so zooming out to the spatial atlas
//! always returns concepts to the **exact same location** across months — zero re-scrambling
//! when new sheets are added or others are archived.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Default minimum center-to-center distance between auto-placed sheet islands.
pub const DEFAULT_ISLAND_SPACING: f64 = 1200.0;
/// Default initial island scale.
pub const DEFAULT_ISLAND_SCALE: f64 = 1.0;

/// Persistent spatial coordinate for one Living Sheet island.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct IslandCoord {
    pub x: f64,
    pub y: f64,
    pub scale: f64,
}

impl IslandCoord {
    pub fn new(x: f64, y: f64, scale: f64) -> Result<Self, SpaceError> {
        if !x.is_finite() || !y.is_finite() || !scale.is_finite() || scale <= 0.0 {
            return Err(SpaceError::InvalidCoordinate { x, y, scale });
        }
        Ok(Self { x, y, scale })
    }

    pub fn distance_to(&self, other: &Self) -> f64 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        (dx * dx + dy * dy).sqrt()
    }
}

/// Persisted metadata and stable coordinates for one sheet island.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IslandRecord {
    pub sheet_id: String,
    pub coord: IslandCoord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub pinned: bool,
    pub created_rev: u64,
    pub updated_rev: u64,
}

/// Axis-aligned camera viewport for zooming out and spatial queries.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Viewport {
    pub center_x: f64,
    pub center_y: f64,
    pub half_width: f64,
    pub half_height: f64,
    pub scale: f64,
}

impl Viewport {
    pub fn contains(&self, coord: IslandCoord) -> bool {
        (coord.x - self.center_x).abs() <= self.half_width
            && (coord.y - self.center_y).abs() <= self.half_height
    }
}

/// Errors produced by [`SpatialAtlas`].
#[derive(Debug, Clone, PartialEq)]
pub enum SpaceError {
    InvalidCoordinate { x: f64, y: f64, scale: f64 },
    UnknownSheet(String),
    InvalidJson(String),
}

impl std::fmt::Display for SpaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidCoordinate { x, y, scale } => {
                write!(f, "invalid island coordinate ({x}, {y}, scale={scale})")
            }
            Self::UnknownSheet(id) => write!(f, "unknown sheet island {id:?}"),
            Self::InvalidJson(msg) => write!(f, "invalid spatial atlas JSON: {msg}"),
        }
    }
}

impl std::error::Error for SpaceError {}

/// Persistent atlas mapping `sheet_id` -> stable `(x, y, scale)` coordinates.
///
/// Auto-placement allocates the first collision-free slot on a deterministic golden-angle
/// spiral and NEVER moves previously placed islands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpatialAtlas {
    spacing: f64,
    next_rev: u64,
    islands: BTreeMap<String, IslandRecord>,
}

impl Default for SpatialAtlas {
    fn default() -> Self {
        Self::new(DEFAULT_ISLAND_SPACING)
    }
}

impl SpatialAtlas {
    pub fn new(spacing: f64) -> Self {
        let spacing = if spacing.is_finite() && spacing > 0.0 {
            spacing
        } else {
            DEFAULT_ISLAND_SPACING
        };
        Self { spacing, next_rev: 0, islands: BTreeMap::new() }
    }

    pub fn len(&self) -> usize {
        self.islands.len()
    }

    pub fn is_empty(&self) -> bool {
        self.islands.is_empty()
    }

    pub fn get(&self, sheet_id: &str) -> Option<&IslandRecord> {
        self.islands.get(sheet_id)
    }

    pub fn islands(&self) -> &BTreeMap<String, IslandRecord> {
        &self.islands
    }

    /// Return the exact persisted coordinate for `sheet_id` if it already exists, or allocate a
    /// new non-overlapping slot without moving any existing island.
    pub fn place_or_get(&mut self, sheet_id: &str, title: Option<&str>) -> IslandCoord {
        if let Some(existing) = self.islands.get(sheet_id) {
            return existing.coord;
        }
        let coord = self.allocate_slot();
        self.next_rev += 1;
        let rev = self.next_rev;
        self.islands.insert(
            sheet_id.to_string(),
            IslandRecord {
                sheet_id: sheet_id.to_string(),
                coord,
                title: title.map(str::to_string),
                pinned: false,
                created_rev: rev,
                updated_rev: rev,
            },
        );
        coord
    }

    /// Explicitly move and pin a sheet island to user-chosen `(x, y, scale)`.
    pub fn move_island(
        &mut self,
        sheet_id: &str,
        coord: IslandCoord,
    ) -> Result<(), SpaceError> {
        let _ = IslandCoord::new(coord.x, coord.y, coord.scale)?;
        let Some(rec) = self.islands.get_mut(sheet_id) else {
            return Err(SpaceError::UnknownSheet(sheet_id.to_string()));
        };
        self.next_rev += 1;
        rec.coord = coord;
        rec.pinned = true;
        rec.updated_rev = self.next_rev;
        Ok(())
    }

    /// Compute a zoom-out viewport framing all islands cleanly with padding.
    pub fn viewport_for_all(&self, padding: f64) -> Option<Viewport> {
        let mut iter = self.islands.values();
        let first = iter.next()?;
        let mut min_x = first.coord.x;
        let mut max_x = first.coord.x;
        let mut min_y = first.coord.y;
        let mut max_y = first.coord.y;
        for rec in iter {
            min_x = min_x.min(rec.coord.x);
            max_x = max_x.max(rec.coord.x);
            min_y = min_y.min(rec.coord.y);
            max_y = max_y.max(rec.coord.y);
        }
        let pad = padding.max(self.spacing * 0.5);
        let half_width = ((max_x - min_x) * 0.5) + pad;
        let half_height = ((max_y - min_y) * 0.5) + pad;
        let span = (half_width.max(half_height) * 2.0).max(self.spacing);
        let scale = (self.spacing / span).clamp(0.05, 1.0);
        Some(Viewport {
            center_x: (min_x + max_x) * 0.5,
            center_y: (min_y + max_y) * 0.5,
            half_width,
            half_height,
            scale,
        })
    }

    /// Return all islands currently inside `viewport`, sorted deterministically by `sheet_id`.
    pub fn visible_in(&self, viewport: &Viewport) -> Vec<&IslandRecord> {
        self.islands.values().filter(|rec| viewport.contains(rec.coord)).collect()
    }

    /// Deterministic CRDT-friendly merge of two spatial atlases.
    /// Higher `updated_rev` wins; ties preserve the pinned record or deterministic coord order.
    pub fn merge(&mut self, other: &SpatialAtlas) {
        self.next_rev = self.next_rev.max(other.next_rev);
        for (id, other_rec) in &other.islands {
            match self.islands.get(id) {
                None => {
                    self.islands.insert(id.clone(), other_rec.clone());
                }
                Some(cur) => {
                    let take_other = other_rec.updated_rev > cur.updated_rev
                        || (other_rec.updated_rev == cur.updated_rev
                            && ((other_rec.pinned && !cur.pinned)
                                || (other_rec.pinned == cur.pinned
                                    && (other_rec.coord.x.to_bits(), other_rec.coord.y.to_bits())
                                        > (cur.coord.x.to_bits(), cur.coord.y.to_bits()))));
                    if take_other {
                        self.islands.insert(id.clone(), other_rec.clone());
                    }
                }
            }
        }
    }

    pub fn to_json(&self) -> Result<String, SpaceError> {
        serde_json::to_string(self).map_err(|e| SpaceError::InvalidJson(e.to_string()))
    }

    pub fn from_json(raw: &str) -> Result<Self, SpaceError> {
        serde_json::from_str(raw).map_err(|e| SpaceError::InvalidJson(e.to_string()))
    }

    fn allocate_slot(&self) -> IslandCoord {
        if self.islands.is_empty() {
            return IslandCoord { x: 0.0, y: 0.0, scale: DEFAULT_ISLAND_SCALE };
        }
        // Golden-angle phyllotaxis spiral: produces organic, evenly spaced clusters without
        // ever moving previously placed islands.
        const GOLDEN_ANGLE: f64 = 2.399_963_229_728_653;
        let min_dist = self.spacing * 0.92;
        for idx in 1usize..100_000 {
            let n = idx as f64;
            let r = self.spacing * n.sqrt();
            let theta = n * GOLDEN_ANGLE;
            let candidate = IslandCoord {
                x: (r * theta.cos()).round(),
                y: (r * theta.sin()).round(),
                scale: DEFAULT_ISLAND_SCALE,
            };
            let collides = self
                .islands
                .values()
                .any(|existing| existing.coord.distance_to(&candidate) < min_dist);
            if !collides {
                return candidate;
            }
        }
        // Fallback far right along x-axis if 100k slots were somehow saturated.
        let max_x = self
            .islands
            .values()
            .map(|r| r.coord.x)
            .fold(0.0_f64, f64::max);
        IslandCoord { x: max_x + self.spacing, y: 0.0, scale: DEFAULT_ISLAND_SCALE }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_islands_never_scramble_across_additions_and_persistence() {
        let mut atlas = SpatialAtlas::default();
        let c_wave = atlas.place_or_get("sheet-wave", Some("Waves"));
        let c_orbit = atlas.place_or_get("sheet-orbit", Some("Orbits"));
        let c_bayes = atlas.place_or_get("sheet-bayes", Some("Bayes"));

        // Add 50 more islands: earlier concepts MUST keep their exact coordinates.
        for i in 0..50 {
            atlas.place_or_get(&format!("sheet-extra-{i}"), None);
        }
        assert_eq!(atlas.place_or_get("sheet-wave", None), c_wave);
        assert_eq!(atlas.place_or_get("sheet-orbit", None), c_orbit);
        assert_eq!(atlas.place_or_get("sheet-bayes", None), c_bayes);

        // No two islands collide closer than 0.9 * spacing.
        let all: Vec<&IslandRecord> = atlas.islands().values().collect();
        for i in 0..all.len() {
            for j in (i + 1)..all.len() {
                let d = all[i].coord.distance_to(&all[j].coord);
                assert!(
                    d >= DEFAULT_ISLAND_SPACING * 0.9,
                    "collision between {} and {}: dist={d}",
                    all[i].sheet_id,
                    all[j].sheet_id
                );
            }
        }

        // Persist and reload across sessions/months.
        let saved = atlas.to_json().unwrap();
        let reloaded = SpatialAtlas::from_json(&saved).unwrap();
        assert_eq!(reloaded.get("sheet-wave").unwrap().coord, c_wave);
        assert_eq!(reloaded.get("sheet-orbit").unwrap().coord, c_orbit);
        assert_eq!(reloaded.get("sheet-bayes").unwrap().coord, c_bayes);

        let vp = reloaded.viewport_for_all(200.0).unwrap();
        assert_eq!(reloaded.visible_in(&vp).len(), reloaded.len());
    }

    #[test]
    fn explicit_move_validates_and_merges_commutatively() {
        let mut a = SpatialAtlas::default();
        a.place_or_get("s1", Some("Intro"));
        let mut b = a.clone();

        let moved = IslandCoord::new(500.0, -300.0, 1.25).unwrap();
        a.move_island("s1", moved).unwrap();
        b.place_or_get("s2", Some("Next"));

        assert!(IslandCoord::new(f64::NAN, 0.0, 1.0).is_err());
        assert!(IslandCoord::new(0.0, 0.0, 0.0).is_err());

        let mut ab = a.clone();
        ab.merge(&b);
        let mut ba = b.clone();
        ba.merge(&a);
        assert_eq!(ab.islands(), ba.islands());
        assert_eq!(ab.get("s1").unwrap().coord, moved);
    }
}
