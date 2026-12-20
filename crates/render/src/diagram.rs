//! Diagrams, layered DAG layout, and pinned Cassowary constraint layout.
//!
//! - Mermaid diagrams (all 35 families) via `merman`
//! - Layered DAG coordinates via `petgraph` + `rust-sugiyama`
//! - Streaming-safe pinned constraint layout with beat tweening via `kasuari`

use std::collections::{BTreeMap, HashMap};

use kasuari::{Constraint, Solver, Strength, Variable, WeightedRelation::*};
use petgraph::stable_graph::StableDiGraph;
use serde::{Deserialize, Serialize};

use crate::{RenderError, RenderResult, SvgAsset};

// ---------------------------------------------------------------------------
// 1. Mermaid Rendering (`merman`)
// ---------------------------------------------------------------------------

/// Render any Mermaid diagram supported by `merman` (35 diagram families) to SVG.
pub fn render_mermaid(src: &str) -> RenderResult<SvgAsset> {
    let trimmed = src.trim();
    if trimmed.is_empty() {
        return Err(RenderError::InvalidInput(
            "Mermaid diagram source must not be empty".to_string(),
        ));
    }

    let rendered = merman::Renderer::new()
        .render_svg(trimmed)
        .map_err(|e| RenderError::Diagram(format!("Mermaid render failed: {e}")))?;

    Ok(SvgAsset::from_svg(rendered.svg().to_string()))
}

// ---------------------------------------------------------------------------
// 2. Layered DAG Layout (`petgraph` + `rust-sugiyama`)
// ---------------------------------------------------------------------------

/// Input node specification for layered DAG layout.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DagNodeInput {
    pub id: String,
    pub width: f64,
    pub height: f64,
}

/// Directed edge between two [`DagNodeInput`] ids.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DagEdgeInput {
    pub from: String,
    pub to: String,
}

/// Positioned node in the solved Sugiyama layered DAG.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DagNodePosition {
    pub id: String,
    /// Top-left X coordinate.
    pub x: f64,
    /// Top-left Y coordinate.
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Zero-based topological layer (top to bottom).
    pub layer: usize,
}

/// Routed edge polyline connecting two positioned DAG nodes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DagEdgeRoute {
    pub from: String,
    pub to: String,
    pub points: Vec<(f64, f64)>,
}

/// Complete layered DAG layout result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DagLayout {
    pub nodes: Vec<DagNodePosition>,
    pub edges: Vec<DagEdgeRoute>,
    pub width: f64,
    pub height: f64,
}

/// Compute real Sugiyama layered DAG coordinates via `petgraph` + `rust-sugiyama`.
///
/// Disjoint subgraphs are packed horizontally with non-overlapping spacing; isolated nodes
/// are preserved cleanly.
pub fn layout_dag(nodes: &[DagNodeInput], edges: &[DagEdgeInput]) -> RenderResult<DagLayout> {
    if nodes.is_empty() {
        return Ok(DagLayout {
            nodes: Vec::new(),
            edges: Vec::new(),
            width: 0.0,
            height: 0.0,
        });
    }

    let mut graph: StableDiGraph<usize, ()> = StableDiGraph::new();
    let mut id_to_idx = HashMap::with_capacity(nodes.len());

    for (i, node) in nodes.iter().enumerate() {
        if node.id.trim().is_empty() {
            return Err(RenderError::InvalidInput(
                "DAG node id must not be empty".to_string(),
            ));
        }
        if id_to_idx.contains_key(&node.id) {
            return Err(RenderError::InvalidInput(format!(
                "duplicate DAG node id '{}'",
                node.id
            )));
        }
        let idx = graph.add_node(i);
        id_to_idx.insert(node.id.clone(), idx);
    }

    for edge in edges {
        let Some(&from_idx) = id_to_idx.get(&edge.from) else {
            return Err(RenderError::InvalidInput(format!(
                "DAG edge references unknown source node '{}'",
                edge.from
            )));
        };
        let Some(&to_idx) = id_to_idx.get(&edge.to) else {
            return Err(RenderError::InvalidInput(format!(
                "DAG edge references unknown target node '{}'",
                edge.to
            )));
        };
        if from_idx != to_idx {
            graph.add_edge(from_idx, to_idx, ());
        }
    }

    let max_w = nodes
        .iter()
        .map(|n| n.width.max(40.0))
        .fold(40.0_f64, f64::max);
    let max_h = nodes
        .iter()
        .map(|n| n.height.max(24.0))
        .fold(24.0_f64, f64::max);

    let horizontal_gap = 36.0;
    let vertical_gap = 48.0;
    let vertex_spacing = (max_w + horizontal_gap).max(max_h + vertical_gap);

    let cfg = rust_sugiyama::configure::Config {
        vertex_spacing,
        ..Default::default()
    };

    let subgraphs = rust_sugiyama::from_graph(
        &graph,
        &|_idx, &node_i| {
            let n = &nodes[node_i];
            (n.width.max(1.0), n.height.max(1.0))
        },
        &cfg,
    );

    let component_gap = 64.0;
    let mut x_cursor = 0.0_f64;
    let mut positioned: HashMap<String, DagNodePosition> = HashMap::with_capacity(nodes.len());

    for (coords, _sg_w, _sg_h) in subgraphs {
        if coords.is_empty() {
            continue;
        }

        // Normalize coordinates within the subgraph so min top-left starts at (0, 0).
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut unique_ys: Vec<i64> = Vec::new();

        for &(node_idx, (cx, cy)) in &coords {
            let n = &nodes[graph[node_idx]];
            let tl_x = cx - n.width * 0.5;
            let tl_y = cy - n.height * 0.5;
            min_x = min_x.min(tl_x);
            min_y = min_y.min(tl_y);
            let qy = (cy * 100.0).round() as i64;
            if !unique_ys.contains(&qy) {
                unique_ys.push(qy);
            }
        }
        unique_ys.sort_unstable();

        let mut sg_max_right = 0.0_f64;
        for (node_idx, (cx, cy)) in coords {
            let n = &nodes[graph[node_idx]];
            let qy = (cy * 100.0).round() as i64;
            let layer = unique_ys.binary_search(&qy).unwrap_or(0);
            let x = (cx - n.width * 0.5) - min_x + x_cursor;
            let y = (cy - n.height * 0.5) - min_y;
            sg_max_right = sg_max_right.max(x + n.width);

            positioned.insert(
                n.id.clone(),
                DagNodePosition {
                    id: n.id.clone(),
                    x,
                    y,
                    width: n.width,
                    height: n.height,
                    layer,
                },
            );
        }

        x_cursor = sg_max_right + component_gap;
    }

    // Preserve deterministic input ordering.
    let mut out_nodes = Vec::with_capacity(nodes.len());
    let mut total_w = 0.0_f64;
    let mut total_h = 0.0_f64;

    for n in nodes {
        let pos = positioned.remove(&n.id).unwrap_or_else(|| {
            let x = x_cursor;
            x_cursor += n.width + component_gap;
            DagNodePosition {
                id: n.id.clone(),
                x,
                y: 0.0,
                width: n.width,
                height: n.height,
                layer: 0,
            }
        });
        total_w = total_w.max(pos.x + pos.width);
        total_h = total_h.max(pos.y + pos.height);
        out_nodes.push(pos);
    }

    let lookup: HashMap<&str, &DagNodePosition> =
        out_nodes.iter().map(|p| (p.id.as_str(), p)).collect();

    let mut out_edges = Vec::with_capacity(edges.len());
    for e in edges {
        if let (Some(src), Some(dst)) = (lookup.get(e.from.as_str()), lookup.get(e.to.as_str())) {
            let start = (src.x + src.width * 0.5, src.y + src.height);
            let end = (dst.x + dst.width * 0.5, dst.y);
            let mid_y = (start.1 + end.1) * 0.5;
            out_edges.push(DagEdgeRoute {
                from: e.from.clone(),
                to: e.to.clone(),
                points: vec![start, (start.0, mid_y), (end.0, mid_y), end],
            });
        }
    }

    Ok(DagLayout {
        nodes: out_nodes,
        edges: out_edges,
        width: total_w,
        height: total_h,
    })
}

// ---------------------------------------------------------------------------
// 3. Pinned Constraint Layout (`kasuari`)
// ---------------------------------------------------------------------------

/// Axis-aligned rectangle returned by [`PinnedConstraintLayout`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct LayoutBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug)]
struct NodeState {
    x_var: Variable,
    y_var: Variable,
    width: f64,
    height: f64,
    pinned: Option<(f64, f64)>,
    pin_constraints: Vec<Constraint>,
    prev_pos: Option<(f64, f64)>,
    target_pos: (f64, f64),
}

/// Incremental Cassowary (`kasuari`) constraint layout that locks pinned nodes at
/// `Strength::REQUIRED` so already-placed elements never jump mid-stream, while computing
/// smooth beat-interpolated tween targets for newly arriving or unpinned nodes.
pub struct PinnedConstraintLayout {
    solver: Solver,
    nodes: BTreeMap<String, NodeState>,
}

impl Default for PinnedConstraintLayout {
    fn default() -> Self {
        Self::new()
    }
}

impl PinnedConstraintLayout {
    pub fn new() -> Self {
        Self {
            solver: Solver::new(),
            nodes: BTreeMap::new(),
        }
    }

    /// Register a node with intrinsic dimensions.
    pub fn add_node(
        &mut self,
        id: impl Into<String>,
        width: f64,
        height: f64,
    ) -> RenderResult<()> {
        let id = id.into();
        if id.trim().is_empty() {
            return Err(RenderError::InvalidInput(
                "layout node id must not be empty".to_string(),
            ));
        }
        if self.nodes.contains_key(&id) {
            return Err(RenderError::Layout(format!("node '{id}' already exists")));
        }

        let x_var = Variable::new();
        let y_var = Variable::new();

        // Keep nodes inside the non-negative canvas quadrant by default (weak so pins can override).
        let _ = self
            .solver
            .add_constraint(x_var | GE(Strength::WEAK) | 0.0);
        let _ = self
            .solver
            .add_constraint(y_var | GE(Strength::WEAK) | 0.0);

        self.nodes.insert(
            id,
            NodeState {
                x_var,
                y_var,
                width,
                height,
                pinned: None,
                pin_constraints: Vec::new(),
                prev_pos: None,
                target_pos: (0.0, 0.0),
            },
        );
        Ok(())
    }

    /// Lock a node's top-left `(x, y)` at `Strength::REQUIRED`.
    ///
    /// Once pinned, subsequent constraints and new streaming nodes cannot displace this node.
    pub fn pin_node(&mut self, id: &str, x: f64, y: f64) -> RenderResult<()> {
        self.unpin_node(id)?;
        let state = self
            .nodes
            .get_mut(id)
            .ok_or_else(|| RenderError::Layout(format!("unknown node '{id}'")))?;

        let cx = state.x_var | EQ(Strength::REQUIRED) | x;
        let cy = state.y_var | EQ(Strength::REQUIRED) | y;

        self.solver
            .add_constraint(cx.clone())
            .map_err(|e| RenderError::Layout(format!("failed to pin X for '{id}': {e:?}")))?;
        self.solver
            .add_constraint(cy.clone())
            .map_err(|e| RenderError::Layout(format!("failed to pin Y for '{id}': {e:?}")))?;

        state.pinned = Some((x, y));
        state.pin_constraints = vec![cx, cy];
        state.prev_pos = Some((x, y));
        state.target_pos = (x, y);
        Ok(())
    }

    /// Remove any active pin on `id`.
    pub fn unpin_node(&mut self, id: &str) -> RenderResult<()> {
        let state = self
            .nodes
            .get_mut(id)
            .ok_or_else(|| RenderError::Layout(format!("unknown node '{id}'")))?;

        for c in state.pin_constraints.drain(..) {
            if self.solver.has_constraint(&c) {
                self.solver
                    .remove_constraint(&c)
                    .map_err(|e| RenderError::Layout(format!("unpin failed for '{id}': {e:?}")))?;
            }
        }
        state.pinned = None;
        Ok(())
    }

    /// Suggest a soft preferred position for an unpinned node (`Strength::MEDIUM`).
    pub fn suggest_position(&mut self, id: &str, x: f64, y: f64) -> RenderResult<()> {
        let state = self
            .nodes
            .get(id)
            .ok_or_else(|| RenderError::Layout(format!("unknown node '{id}'")))?;
        let x_var = state.x_var;
        let y_var = state.y_var;

        if !self.solver.has_edit_variable(&x_var) {
            self.solver
                .add_edit_variable(x_var, Strength::MEDIUM)
                .map_err(|e| RenderError::Layout(format!("edit var X failed: {e:?}")))?;
        }
        if !self.solver.has_edit_variable(&y_var) {
            self.solver
                .add_edit_variable(y_var, Strength::MEDIUM)
                .map_err(|e| RenderError::Layout(format!("edit var Y failed: {e:?}")))?;
        }
        self.solver
            .suggest_value(x_var, x)
            .map_err(|e| RenderError::Layout(format!("suggest X failed: {e:?}")))?;
        self.solver
            .suggest_value(y_var, y)
            .map_err(|e| RenderError::Layout(format!("suggest Y failed: {e:?}")))?;
        Ok(())
    }

    /// Constrain `mid_id`'s X position to the exact midpoint of `left_id` and `right_id`
    /// (`2 * mid.x == left.x + right.x` at `Strength::STRONG`).
    pub fn constrain_midpoint_x(
        &mut self,
        mid_id: &str,
        left_id: &str,
        right_id: &str,
    ) -> RenderResult<()> {
        let mid = self.node_vars(mid_id)?.0;
        let left = self.node_vars(left_id)?.0;
        let right = self.node_vars(right_id)?.0;

        self.solver
            .add_constraint((mid * 2.0) | EQ(Strength::STRONG) | (left + right))
            .map_err(|e| RenderError::Layout(format!("midpoint constraint failed: {e:?}")))?;
        Ok(())
    }

    /// Constrain `right_id` to sit at least `min_gap` to the right of `left_id`.
    pub fn constrain_horizontal_gap(
        &mut self,
        left_id: &str,
        right_id: &str,
        min_gap: f64,
    ) -> RenderResult<()> {
        let (lx, _ly, lw, _lh) = self.node_vars(left_id)?;
        let (rx, _ry, _rw, _rh) = self.node_vars(right_id)?;

        self.solver
            .add_constraint(rx | GE(Strength::STRONG) | (lx + lw + min_gap))
            .map_err(|e| RenderError::Layout(format!("horizontal gap constraint failed: {e:?}")))?;
        Ok(())
    }

    /// Constrain `bottom_id` to sit at least `min_gap` below `top_id`.
    pub fn constrain_vertical_gap(
        &mut self,
        top_id: &str,
        bottom_id: &str,
        min_gap: f64,
    ) -> RenderResult<()> {
        let (_tx, ty, _tw, th) = self.node_vars(top_id)?;
        let (_bx, by, _bw, _bh) = self.node_vars(bottom_id)?;

        self.solver
            .add_constraint(by | GE(Strength::STRONG) | (ty + th + min_gap))
            .map_err(|e| RenderError::Layout(format!("vertical gap constraint failed: {e:?}")))?;
        Ok(())
    }

    /// Align two nodes along the same horizontal baseline (`a.y == b.y` at `Strength::STRONG`).
    pub fn constrain_align_y(&mut self, a_id: &str, b_id: &str) -> RenderResult<()> {
        let ay = self.node_vars(a_id)?.1;
        let by = self.node_vars(b_id)?.1;
        self.solver
            .add_constraint(ay | EQ(Strength::STRONG) | by)
            .map_err(|e| RenderError::Layout(format!("align_y constraint failed: {e:?}")))?;
        Ok(())
    }

    /// Solve all active constraints, updating target positions while verifying pinned invariants.
    pub fn solve(&mut self) -> RenderResult<BTreeMap<String, LayoutBox>> {
        let _ = self.solver.fetch_changes();
        let mut out = BTreeMap::new();

        for (id, state) in &mut self.nodes {
            let x = self.solver.get_value(state.x_var);
            let y = self.solver.get_value(state.y_var);

            let (final_x, final_y) = if let Some((px, py)) = state.pinned {
                // Pinned coordinates are REQUIRED; preserve exact values with zero drift.
                debug_assert!((x - px).abs() < 1e-6 && (y - py).abs() < 1e-6);
                (px, py)
            } else {
                (x, y)
            };

            state.target_pos = (final_x, final_y);
            if state.prev_pos.is_none() {
                state.prev_pos = Some((final_x, final_y));
            }

            out.insert(
                id.clone(),
                LayoutBox {
                    x: final_x,
                    y: final_y,
                    width: state.width,
                    height: state.height,
                },
            );
        }

        Ok(out)
    }

    /// Compute smooth tweened positions at normalized `beat` (`0.0..=1.0`, clamped).
    ///
    /// Uses cubic ease-in-out for unpinned nodes; pinned nodes remain strictly invariant at
    /// their pinned `(x, y)` for every `beat`.
    pub fn tween_at(&self, beat: f64) -> BTreeMap<String, LayoutBox> {
        let t = beat.clamp(0.0, 1.0);
        let eased = if t < 0.5 {
            4.0 * t * t * t
        } else {
            1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
        };

        let mut out = BTreeMap::new();
        for (id, state) in &self.nodes {
            let (x, y) = if let Some((px, py)) = state.pinned {
                (px, py)
            } else {
                let (sx, sy) = state.prev_pos.unwrap_or(state.target_pos);
                let (tx, ty) = state.target_pos;
                (sx + (tx - sx) * eased, sy + (ty - sy) * eased)
            };

            out.insert(
                id.clone(),
                LayoutBox {
                    x,
                    y,
                    width: state.width,
                    height: state.height,
                },
            );
        }
        out
    }

    /// Commit the current solved targets as the starting baseline for the next streaming beat.
    pub fn commit_beat(&mut self) {
        for state in self.nodes.values_mut() {
            state.prev_pos = Some(state.target_pos);
        }
    }

    fn node_vars(&self, id: &str) -> RenderResult<(Variable, Variable, f64, f64)> {
        let s = self
            .nodes
            .get(id)
            .ok_or_else(|| RenderError::Layout(format!("unknown node '{id}'")))?;
        Ok((s.x_var, s.y_var, s.width, s.height))
    }
}
