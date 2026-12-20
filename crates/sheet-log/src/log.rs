//! Event-sourced Living Sheet log with strictly separated narration timeline (`timeline_ms`)
//! and history/fork DAG (`parent_rev`), Lamport+actor CRDT convergence, epoch cancellation, and
//! non-leaking deterministic replay.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Default primary branch name for every sheet log.
pub const MAIN_BRANCH: &str = "main";

/// Lamport + actor identifier providing a strict causal total order across concurrent
/// participants (learner, tutor, parent, teacher, peer).
///
/// Ordered by `(counter, actor_id)` so causal precedence (`a -> b` implies `a.counter < b.counter`)
/// is always preserved and concurrent ties break deterministically by `actor_id`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EventId {
    pub counter: u64,
    pub actor_id: String,
}

impl EventId {
    pub fn new(actor_id: impl Into<String>, counter: u64) -> Self {
        Self { counter, actor_id: actor_id.into() }
    }
}

/// Tool/stream fencing epoch `(call_id, seq)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Epoch {
    pub call_id: String,
    pub seq: u64,
}

impl Epoch {
    pub fn new(call_id: impl Into<String>, seq: u64) -> Self {
        Self { call_id: call_id.into(), seq }
    }
}

/// Epistemic truth classification for sheet events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruthClass {
    /// Deterministic, verified, or grounded factual/mathematical content.
    ClassA,
    /// Provisional, heuristic, or generative pedagogical content.
    ClassB,
}

/// Every operation recordable in a Living Sheet log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OpKind {
    EntityUpsert {
        entity_id: String,
        entity_type: String,
        fields: BTreeMap<String, Value>,
    },
    EntityPatch {
        entity_id: String,
        fields: BTreeMap<String, Value>,
    },
    EntityRemove {
        entity_id: String,
    },
    CameraMove {
        x: f64,
        y: f64,
        scale: f64,
    },
    BeatMark {
        beat: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Places a bet gate. `hidden_truth` is NEVER leaked during replay before a matching `BetResolve`.
    BetGate {
        bet_id: String,
        prompt: String,
        hidden_truth: Value,
    },
    BetResolve {
        bet_id: String,
        learner_value: Value,
        truth: Value,
    },
    /// Marks a planted lie. `target_id` and `hidden_reason` are NEVER leaked before `LieReveal`.
    LieMark {
        lie_id: String,
        target_id: String,
        hidden_reason: String,
    },
    LieTap {
        lie_id: String,
        tapped_id: String,
    },
    LieReveal {
        lie_id: String,
        target_id: String,
        reason: String,
    },
    LearnerInk {
        stroke_id: String,
        points: Vec<(f64, f64)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    LearnerVoice {
        utterance_id: String,
        transcript: String,
        self_repair: bool,
    },
    LearnerDrag {
        entity_id: String,
        param: String,
        value: f64,
    },
    SourcePin {
        pin_id: String,
        source_ref: String,
        excerpt: String,
    },
    AudioCue {
        cue_id: String,
        spec: String,
    },
    HapticCue {
        cue_id: String,
        pattern: String,
    },
    Consolidate {
        summary: String,
        kc_ids: Vec<String>,
    },
    RemixFork {
        branch_name: String,
        from_rev: EventId,
    },
}

/// Immutable event stored in the Living Sheet CRDT log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SheetEvent {
    pub id: EventId,
    pub op_kind: OpKind,
    pub epoch: Epoch,
    pub provisional: bool,
    pub truth_class: TruthClass,
    /// Narration / simulation timeline position in ms (strictly orthogonal to `parent_rev` DAG!).
    pub timeline_ms: u64,
    /// History / fork DAG edge to the causal parent revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_rev: Option<EventId>,
}

/// Errors returned by [`SheetLog`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SheetLogError {
    UnknownRevision(EventId),
    UnknownBranch(String),
    BranchAlreadyExists(String),
    InvalidBranchName(String),
    SheetIdMismatch { expected: String, found: String },
}

impl std::fmt::Display for SheetLogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownRevision(id) => {
                write!(f, "unknown revision ({}, {})", id.actor_id, id.counter)
            }
            Self::UnknownBranch(b) => write!(f, "unknown branch {b:?}"),
            Self::BranchAlreadyExists(b) => write!(f, "branch {b:?} already exists"),
            Self::InvalidBranchName(b) => write!(f, "invalid branch name {b:?}"),
            Self::SheetIdMismatch { expected, found } => {
                write!(f, "sheet id mismatch: expected {expected:?}, found {found:?}")
            }
        }
    }
}

impl std::error::Error for SheetLogError {}

/// Materialized entity state produced by causal per-field LWW replay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityState {
    pub entity_id: String,
    pub entity_type: String,
    pub fields: BTreeMap<String, Value>,
}

/// Materialized camera state.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CameraState {
    pub x: f64,
    pub y: f64,
    pub scale: f64,
}

/// Learner-visible state of a bet gate. Never exposes `hidden_truth` prior to `BetResolve`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisibleBet {
    pub bet_id: String,
    pub prompt: String,
    pub resolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub learner_value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revealed_truth: Option<Value>,
}

/// Learner-visible state of a lie-hunt challenge. Never exposes target or reason prior to `LieReveal`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisibleLie {
    pub lie_id: String,
    pub taps: Vec<String>,
    pub revealed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revealed_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revealed_reason: Option<String>,
}

/// Recorded ink stroke in a snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InkStroke {
    pub stroke_id: String,
    pub points: Vec<(f64, f64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// Recorded voice utterance in a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceUtterance {
    pub utterance_id: String,
    pub transcript: String,
    pub self_repair: bool,
}

/// Recorded source pin in a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcePinRecord {
    pub pin_id: String,
    pub source_ref: String,
    pub excerpt: String,
}

/// Recorded consolidation summary in a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsolidationRecord {
    pub summary: String,
    pub kc_ids: Vec<String>,
}

/// Deterministic materialized snapshot at `(branch_head, timeline_ms)`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SheetSnapshot {
    pub timeline_ms: u64,
    pub applied_event_count: usize,
    pub entities: BTreeMap<String, EntityState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<CameraState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_beat: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beat_label: Option<String>,
    pub bets: BTreeMap<String, VisibleBet>,
    pub lies: BTreeMap<String, VisibleLie>,
    pub ink_strokes: BTreeMap<String, InkStroke>,
    pub voice_turns: Vec<VoiceUtterance>,
    pub drags: BTreeMap<(String, String), f64>,
    pub source_pins: BTreeMap<String, SourcePinRecord>,
    pub audio_cues: Vec<(String, String)>,
    pub haptic_cues: Vec<(String, String)>,
    pub consolidations: Vec<ConsolidationRecord>,
    pub forks: Vec<(String, EventId)>,
}

/// Event-sourced CRDT Living Sheet log with an orthogonal Fork DAG and narration timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SheetLog {
    sheet_id: String,
    local_actor: String,
    lamport: u64,
    events: BTreeMap<EventId, SheetEvent>,
    /// Grow-only CRDT set of cancelled call IDs whose provisional ops are retracted.
    cancelled_epochs: BTreeSet<String>,
    /// Branch name -> CRDT frontier (minimal set of un-superseded tip revisions on that branch).
    branches: BTreeMap<String, BTreeSet<EventId>>,
}

impl SheetLog {
    pub fn new(sheet_id: impl Into<String>, local_actor: impl Into<String>) -> Self {
        let mut branches = BTreeMap::new();
        branches.insert(MAIN_BRANCH.to_string(), BTreeSet::new());
        Self {
            sheet_id: sheet_id.into(),
            local_actor: local_actor.into(),
            lamport: 0,
            events: BTreeMap::new(),
            cancelled_epochs: BTreeSet::new(),
            branches,
        }
    }

    pub fn sheet_id(&self) -> &str {
        &self.sheet_id
    }

    pub fn local_actor(&self) -> &str {
        &self.local_actor
    }

    pub fn lamport(&self) -> u64 {
        self.lamport
    }

    pub fn events(&self) -> &BTreeMap<EventId, SheetEvent> {
        &self.events
    }

    pub fn get_event(&self, id: &EventId) -> Option<&SheetEvent> {
        self.events.get(id)
    }

    pub fn is_epoch_cancelled(&self, call_id: &str) -> bool {
        self.cancelled_epochs.contains(call_id)
    }

    /// Returns the deterministic primary head (max `EventId`) on a branch, if any.
    pub fn branch_head(&self, branch: &str) -> Option<&EventId> {
        self.branches.get(branch).and_then(|tips| tips.iter().next_back())
    }

    /// Returns all concurrent frontier tips on a branch.
    pub fn branch_tips(&self, branch: &str) -> Option<&BTreeSet<EventId>> {
        self.branches.get(branch)
    }

    pub fn branch_names(&self) -> Vec<String> {
        self.branches.keys().cloned().collect()
    }

    /// Append a new event onto `MAIN_BRANCH`.
    pub fn append(
        &mut self,
        op_kind: OpKind,
        epoch: Epoch,
        provisional: bool,
        truth_class: TruthClass,
        timeline_ms: u64,
    ) -> EventId {
        self.append_on_branch(MAIN_BRANCH, op_kind, epoch, provisional, truth_class, timeline_ms)
            .expect("main branch always exists")
    }

    /// Append a new event onto a named branch, chaining `parent_rev` to the branch's current
    /// latest non-cancelled head (if any).
    pub fn append_on_branch(
        &mut self,
        branch: &str,
        op_kind: OpKind,
        epoch: Epoch,
        provisional: bool,
        truth_class: TruthClass,
        timeline_ms: u64,
    ) -> Result<EventId, SheetLogError> {
        if !self.branches.contains_key(branch) {
            return Err(SheetLogError::UnknownBranch(branch.to_string()));
        }
        let parent_rev = self.latest_active_tip(branch);
        let id = self.next_event_id();
        let event = SheetEvent {
            id: id.clone(),
            op_kind,
            epoch,
            provisional,
            truth_class,
            timeline_ms,
            parent_rev,
        };
        self.insert_event_on_branch(branch, event);
        Ok(id)
    }

    /// Create a branching "what if I pulled that instead?" fork at `at_rev`.
    pub fn fork(
        &mut self,
        branch_name: impl Into<String>,
        at_rev: EventId,
    ) -> Result<EventId, SheetLogError> {
        let branch_name = branch_name.into();
        if branch_name.trim().is_empty() {
            return Err(SheetLogError::InvalidBranchName(branch_name));
        }
        if self.branches.contains_key(&branch_name) {
            return Err(SheetLogError::BranchAlreadyExists(branch_name));
        }
        let Some(base_event) = self.events.get(&at_rev) else {
            return Err(SheetLogError::UnknownRevision(at_rev));
        };
        let base_timeline = base_event.timeline_ms;
        let id = self.next_event_id();
        let fork_event = SheetEvent {
            id: id.clone(),
            op_kind: OpKind::RemixFork {
                branch_name: branch_name.clone(),
                from_rev: at_rev.clone(),
            },
            epoch: Epoch::new(format!("fork:{branch_name}"), id.counter),
            provisional: false,
            truth_class: TruthClass::ClassA,
            timeline_ms: base_timeline,
            parent_rev: Some(at_rev),
        };
        self.events.insert(id.clone(), fork_event);
        let mut tips = BTreeSet::new();
        tips.insert(id.clone());
        self.branches.insert(branch_name, tips);
        Ok(id)
    }

    /// Cleanly retract all provisional ops belonging to `call_id` without touching committed events.
    /// Returns the number of provisional events retracted in this log.
    pub fn cancel_epoch(&mut self, call_id: &str) -> usize {
        self.cancelled_epochs.insert(call_id.to_string());
        self.events
            .values()
            .filter(|ev| ev.provisional && ev.epoch.call_id == call_id)
            .count()
    }

    /// Idempotent, commutative, associative CRDT merge with another replica of the same sheet.
    ///
    /// Performs union-by-[`EventId`], grow-only union of cancelled epochs, and minimal-frontier
    /// reduction per branch. Per-entity field conflicts resolve deterministically via causal LWW
    /// ordered by [`EventId`] during replay.
    pub fn merge(&mut self, other: &SheetLog) -> Result<(), SheetLogError> {
        if self.sheet_id != other.sheet_id {
            return Err(SheetLogError::SheetIdMismatch {
                expected: self.sheet_id.clone(),
                found: other.sheet_id.clone(),
            });
        }
        self.lamport = self.lamport.max(other.lamport);
        for (id, ev) in &other.events {
            self.events.entry(id.clone()).or_insert_with(|| ev.clone());
        }
        for cancelled in &other.cancelled_epochs {
            self.cancelled_epochs.insert(cancelled.clone());
        }
        for (branch, other_tips) in &other.branches {
            let entry = self.branches.entry(branch.clone()).or_default();
            for tip in other_tips {
                entry.insert(tip.clone());
            }
        }
        // Reduce every branch frontier to its minimal un-superseded tips (commutative & associative).
        let branch_names: Vec<String> = self.branches.keys().cloned().collect();
        for branch in branch_names {
            if let Some(tips) = self.branches.get(&branch).cloned() {
                let reduced = self.reduce_frontier(&tips);
                self.branches.insert(branch, reduced);
            }
        }
        Ok(())
    }

    /// Deterministic replay of the causal DAG ending at `branch_head`, scrubbed to `timeline_ms`.
    ///
    /// - Strictly respects `parent_rev` DAG ancestry (never includes sibling fork events).
    /// - Filters out events with `ev.timeline_ms > timeline_ms` (orthogonal narration scrub).
    /// - Never leaks unresolved `BetGate` truths, unrevealed `LieMark` targets/reasons, or
    ///   provisional ops from cancelled epochs.
    pub fn replay_at(
        &self,
        branch_head: &EventId,
        timeline_ms: u64,
    ) -> Result<SheetSnapshot, SheetLogError> {
        if !self.events.contains_key(branch_head) {
            return Err(SheetLogError::UnknownRevision(branch_head.clone()));
        }
        let mut heads = BTreeSet::new();
        heads.insert(branch_head.clone());
        Ok(self.replay_frontier(&heads, timeline_ms))
    }

    /// Deterministic replay of an entire branch frontier (merging all concurrent CRDT tips on
    /// `branch_name`) at narration time `timeline_ms`.
    pub fn replay_branch(
        &self,
        branch_name: &str,
        timeline_ms: u64,
    ) -> Result<SheetSnapshot, SheetLogError> {
        let Some(tips) = self.branches.get(branch_name) else {
            return Err(SheetLogError::UnknownBranch(branch_name.to_string()));
        };
        Ok(self.replay_frontier(tips, timeline_ms))
    }

    /// Collect all causal ancestors of `heads` in the DAG and project them via causal LWW.
    fn replay_frontier(&self, heads: &BTreeSet<EventId>, timeline_ms: u64) -> SheetSnapshot {
        let history = self.collect_ancestors(heads);

        // Filter by narration time and retracted provisional epochs.
        // Because `history` is a `BTreeSet<EventId>`, iterating it yields events in strict
        // causal Lamport+actor total order `(counter, actor_id)`!
        let mut entity_removed_at: BTreeMap<String, EventId> = BTreeMap::new();
        let mut entity_types: BTreeMap<String, (EventId, String)> = BTreeMap::new();
        let mut entity_fields: BTreeMap<String, BTreeMap<String, (EventId, Value)>> =
            BTreeMap::new();

        let mut snap = SheetSnapshot { timeline_ms, ..SheetSnapshot::default() };

        for id in &history {
            let Some(ev) = self.events.get(id) else {
                continue;
            };
            if ev.timeline_ms > timeline_ms {
                continue;
            }
            if self.is_retracted(ev) {
                continue;
            }
            snap.applied_event_count += 1;
            match &ev.op_kind {
                OpKind::EntityUpsert { entity_id, entity_type, fields } => {
                    // Since we iterate in strictly increasing `EventId` order, later events win.
                    entity_types.insert(entity_id.clone(), (ev.id.clone(), entity_type.clone()));
                    let field_map = entity_fields.entry(entity_id.clone()).or_default();
                    for (k, v) in fields {
                        field_map.insert(k.clone(), (ev.id.clone(), v.clone()));
                    }
                }
                OpKind::EntityPatch { entity_id, fields } => {
                    let field_map = entity_fields.entry(entity_id.clone()).or_default();
                    for (k, v) in fields {
                        field_map.insert(k.clone(), (ev.id.clone(), v.clone()));
                    }
                }
                OpKind::EntityRemove { entity_id } => {
                    entity_removed_at.insert(entity_id.clone(), ev.id.clone());
                }
                OpKind::CameraMove { x, y, scale } => {
                    snap.camera = Some(CameraState { x: *x, y: *y, scale: *scale });
                }
                OpKind::BeatMark { beat, label } => {
                    snap.current_beat = Some(*beat);
                    snap.beat_label = label.clone();
                }
                OpKind::BetGate { bet_id, prompt, hidden_truth: _ } => {
                    // Deliberately omit `hidden_truth` until `BetResolve` arrives!
                    snap.bets.entry(bet_id.clone()).or_insert_with(|| VisibleBet {
                        bet_id: bet_id.clone(),
                        prompt: prompt.clone(),
                        resolved: false,
                        learner_value: None,
                        revealed_truth: None,
                    });
                }
                OpKind::BetResolve { bet_id, learner_value, truth } => {
                    let bet = snap.bets.entry(bet_id.clone()).or_insert_with(|| VisibleBet {
                        bet_id: bet_id.clone(),
                        prompt: String::new(),
                        resolved: false,
                        learner_value: None,
                        revealed_truth: None,
                    });
                    bet.resolved = true;
                    bet.learner_value = Some(learner_value.clone());
                    bet.revealed_truth = Some(truth.clone());
                }
                OpKind::LieMark { lie_id, target_id: _, hidden_reason: _ } => {
                    // Deliberately withhold `target_id` and `hidden_reason` until `LieReveal`!
                    snap.lies.entry(lie_id.clone()).or_insert_with(|| VisibleLie {
                        lie_id: lie_id.clone(),
                        taps: Vec::new(),
                        revealed: false,
                        revealed_target: None,
                        revealed_reason: None,
                    });
                }
                OpKind::LieTap { lie_id, tapped_id } => {
                    let lie = snap.lies.entry(lie_id.clone()).or_insert_with(|| VisibleLie {
                        lie_id: lie_id.clone(),
                        taps: Vec::new(),
                        revealed: false,
                        revealed_target: None,
                        revealed_reason: None,
                    });
                    lie.taps.push(tapped_id.clone());
                }
                OpKind::LieReveal { lie_id, target_id, reason } => {
                    let lie = snap.lies.entry(lie_id.clone()).or_insert_with(|| VisibleLie {
                        lie_id: lie_id.clone(),
                        taps: Vec::new(),
                        revealed: false,
                        revealed_target: None,
                        revealed_reason: None,
                    });
                    lie.revealed = true;
                    lie.revealed_target = Some(target_id.clone());
                    lie.revealed_reason = Some(reason.clone());
                }
                OpKind::LearnerInk { stroke_id, points, color } => {
                    snap.ink_strokes.insert(
                        stroke_id.clone(),
                        InkStroke {
                            stroke_id: stroke_id.clone(),
                            points: points.clone(),
                            color: color.clone(),
                        },
                    );
                }
                OpKind::LearnerVoice { utterance_id, transcript, self_repair } => {
                    snap.voice_turns.push(VoiceUtterance {
                        utterance_id: utterance_id.clone(),
                        transcript: transcript.clone(),
                        self_repair: *self_repair,
                    });
                }
                OpKind::LearnerDrag { entity_id, param, value } => {
                    snap.drags.insert((entity_id.clone(), param.clone()), *value);
                }
                OpKind::SourcePin { pin_id, source_ref, excerpt } => {
                    snap.source_pins.insert(
                        pin_id.clone(),
                        SourcePinRecord {
                            pin_id: pin_id.clone(),
                            source_ref: source_ref.clone(),
                            excerpt: excerpt.clone(),
                        },
                    );
                }
                OpKind::AudioCue { cue_id, spec } => {
                    snap.audio_cues.push((cue_id.clone(), spec.clone()));
                }
                OpKind::HapticCue { cue_id, pattern } => {
                    snap.haptic_cues.push((cue_id.clone(), pattern.clone()));
                }
                OpKind::Consolidate { summary, kc_ids } => {
                    snap.consolidations.push(ConsolidationRecord {
                        summary: summary.clone(),
                        kc_ids: kc_ids.clone(),
                    });
                }
                OpKind::RemixFork { branch_name, from_rev } => {
                    snap.forks.push((branch_name.clone(), from_rev.clone()));
                }
            }
        }

        // Materialize surviving entities using causal per-field LWW vs tombstones.
        let mut all_entity_ids: BTreeSet<String> = BTreeSet::new();
        all_entity_ids.extend(entity_types.keys().cloned());
        all_entity_ids.extend(entity_fields.keys().cloned());

        for entity_id in all_entity_ids {
            let remove_id = entity_removed_at.get(&entity_id);
            let live_type = entity_types
                .get(&entity_id)
                .filter(|(ts, _)| remove_id.is_none_or(|rem| ts > rem))
                .map(|(_, ty)| ty.clone());

            let mut live_fields = BTreeMap::new();
            if let Some(fields) = entity_fields.get(&entity_id) {
                for (k, (ts, v)) in fields {
                    if remove_id.is_none_or(|rem| ts > rem) {
                        live_fields.insert(k.clone(), v.clone());
                    }
                }
            }

            if live_type.is_some() || !live_fields.is_empty() {
                snap.entities.insert(
                    entity_id.clone(),
                    EntityState {
                        entity_id,
                        entity_type: live_type.unwrap_or_else(|| "node".to_string()),
                        fields: live_fields,
                    },
                );
            }
        }

        snap
    }

    fn next_event_id(&mut self) -> EventId {
        self.lamport += 1;
        EventId::new(self.local_actor.clone(), self.lamport)
    }

    fn is_retracted(&self, ev: &SheetEvent) -> bool {
        ev.provisional && self.cancelled_epochs.contains(&ev.epoch.call_id)
    }

    fn latest_active_tip(&self, branch: &str) -> Option<EventId> {
        let tips = self.branches.get(branch)?;
        for tip in tips.iter().rev() {
            let mut cursor = Some(tip.clone());
            let mut visited = BTreeSet::new();
            while let Some(id) = cursor {
                if !visited.insert(id.clone()) {
                    break;
                }
                if let Some(ev) = self.events.get(&id) {
                    if !self.is_retracted(ev) {
                        return Some(id);
                    }
                    cursor = ev.parent_rev.clone();
                } else {
                    break;
                }
            }
        }
        None
    }

    fn insert_event_on_branch(&mut self, branch: &str, event: SheetEvent) {
        let id = event.id.clone();
        let parent = event.parent_rev.clone();
        self.events.insert(id.clone(), event);
        let tips = self.branches.entry(branch.to_string()).or_default();
        if let Some(p) = parent {
            tips.remove(&p);
        }
        tips.insert(id);
    }

    fn collect_ancestors(&self, heads: &BTreeSet<EventId>) -> BTreeSet<EventId> {
        let mut visited = BTreeSet::new();
        let mut queue: VecDeque<EventId> = heads.iter().cloned().collect();
        while let Some(id) = queue.pop_front() {
            if !visited.insert(id.clone()) {
                continue;
            }
            if let Some(ev) = self.events.get(&id) {
                if let Some(parent) = &ev.parent_rev {
                    if !visited.contains(parent) {
                        queue.push_back(parent.clone());
                    }
                }
            }
        }
        visited
    }

    fn reduce_frontier(&self, tips: &BTreeSet<EventId>) -> BTreeSet<EventId> {
        // Any tip that is a strict ancestor of another tip in `tips` is superseded.
        let mut strict_ancestors = BTreeSet::new();
        for tip in tips {
            if let Some(ev) = self.events.get(tip) {
                if let Some(parent) = &ev.parent_rev {
                    let mut single = BTreeSet::new();
                    single.insert(parent.clone());
                    strict_ancestors.extend(self.collect_ancestors(&single));
                }
            }
        }
        tips.iter()
            .filter(|tip| !strict_ancestors.contains(*tip))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kv(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect()
    }

    #[test]
    fn narration_timeline_and_history_dag_are_orthogonal() {
        let mut log = SheetLog::new("sheet-wave", "tutor");
        let e1 = log.append(
            OpKind::EntityUpsert {
                entity_id: "a".into(),
                entity_type: "node".into(),
                fields: kv(&[("label", json!("Start"))]),
            },
            Epoch::new("c1", 1),
            false,
            TruthClass::ClassA,
            1_000,
        );
        let e2 = log.append(
            OpKind::EntityUpsert {
                entity_id: "b".into(),
                entity_type: "node".into(),
                fields: kv(&[("label", json!("Finale"))]),
            },
            Epoch::new("c1", 1),
            false,
            TruthClass::ClassA,
            5_000,
        );
        // Later in history DAG (`parent_rev = e2`), earlier in narration timeline (`2_000 ms`)!
        let e3 = log.append(
            OpKind::EntityUpsert {
                entity_id: "mid".into(),
                entity_type: "note".into(),
                fields: kv(&[("label", json!("Inserted Beat"))]),
            },
            Epoch::new("c2", 1),
            false,
            TruthClass::ClassB,
            2_000,
        );

        assert_eq!(log.get_event(&e3).unwrap().parent_rev, Some(e2.clone()));
        assert_eq!(log.get_event(&e2).unwrap().parent_rev, Some(e1.clone()));

        let at_3s = log.replay_at(&e3, 3_000).unwrap();
        assert!(at_3s.entities.contains_key("a"));
        assert!(at_3s.entities.contains_key("mid"));
        assert!(!at_3s.entities.contains_key("b"), "timeline scrub must exclude 5s event");

        let at_6s = log.replay_at(&e3, 6_000).unwrap();
        assert_eq!(at_6s.entities.len(), 3);
    }

    #[test]
    fn scrubbing_never_leaks_unresolved_bets_lies_or_cancelled_provisional_ops() {
        let mut log = SheetLog::new("sheet-quiz", "tutor");
        log.append(
            OpKind::BetGate {
                bet_id: "b1".into(),
                prompt: "Where is the peak?".into(),
                hidden_truth: json!(1.57),
            },
            Epoch::new("call_committed", 1),
            false,
            TruthClass::ClassA,
            1_000,
        );
        log.append(
            OpKind::LieMark {
                lie_id: "l1".into(),
                target_id: "s4".into(),
                hidden_reason: "Sign flipped in step 4".into(),
            },
            Epoch::new("call_committed", 1),
            false,
            TruthClass::ClassA,
            1_500,
        );
        // Provisional op that will be cancelled.
        log.append(
            OpKind::EntityUpsert {
                entity_id: "ghost".into(),
                entity_type: "node".into(),
                fields: kv(&[("label", json!("Should vanish"))]),
            },
            Epoch::new("call_aborted", 1),
            true,
            TruthClass::ClassB,
            2_000,
        );
        // Committed op sharing the same call_id must survive cancel_epoch!
        log.append(
            OpKind::EntityUpsert {
                entity_id: "solid".into(),
                entity_type: "node".into(),
                fields: kv(&[("label", json!("Committed stays"))]),
            },
            Epoch::new("call_aborted", 1),
            false,
            TruthClass::ClassA,
            2_100,
        );
        log.append(
            OpKind::LieTap { lie_id: "l1".into(), tapped_id: "s2".into() },
            Epoch::new("learner_1", 1),
            false,
            TruthClass::ClassA,
            3_000,
        );
        log.append(
            OpKind::BetResolve {
                bet_id: "b1".into(),
                learner_value: json!(0.0),
                truth: json!(1.57),
            },
            Epoch::new("call_resolve", 1),
            false,
            TruthClass::ClassA,
            4_000,
        );
        let head = log.append(
            OpKind::LieReveal {
                lie_id: "l1".into(),
                target_id: "s4".into(),
                reason: "Sign flipped in step 4".into(),
            },
            Epoch::new("call_resolve", 2),
            false,
            TruthClass::ClassA,
            5_000,
        );

        assert_eq!(log.cancel_epoch("call_aborted"), 1);

        // Scrub BEFORE resolve/reveal (t = 3500ms): zero leaks, zero ghost entity!
        let before = log.replay_at(&head, 3_500).unwrap();
        assert!(!before.entities.contains_key("ghost"));
        assert!(before.entities.contains_key("solid"));
        let bet_before = &before.bets["b1"];
        assert!(!bet_before.resolved);
        assert_eq!(bet_before.revealed_truth, None);
        let lie_before = &before.lies["l1"];
        assert!(!lie_before.revealed);
        assert_eq!(lie_before.revealed_target, None);
        assert_eq!(lie_before.revealed_reason, None);
        assert_eq!(lie_before.taps, vec!["s2"]);

        // Scrub AFTER resolve/reveal (t = 5500ms): revealed cleanly, ghost still absent!
        let after = log.replay_at(&head, 5_500).unwrap();
        assert!(!after.entities.contains_key("ghost"));
        assert!(after.entities.contains_key("solid"));
        assert!(after.bets["b1"].resolved);
        assert_eq!(after.bets["b1"].revealed_truth, Some(json!(1.57)));
        assert!(after.lies["l1"].revealed);
        assert_eq!(after.lies["l1"].revealed_target.as_deref(), Some("s4"));
        assert_eq!(after.lies["l1"].revealed_reason.as_deref(), Some("Sign flipped in step 4"));
    }

    #[test]
    fn fork_creates_isolated_what_if_branch() {
        let mut log = SheetLog::new("sheet-pendulum", "learner");
        let root = log.append(
            OpKind::EntityUpsert {
                entity_id: "bob".into(),
                entity_type: "mass".into(),
                fields: kv(&[("angle", json!(15.0))]),
            },
            Epoch::new("c1", 1),
            false,
            TruthClass::ClassA,
            0,
        );
        let main_head = log.append(
            OpKind::EntityPatch {
                entity_id: "bob".into(),
                fields: kv(&[("angle", json!(30.0))]),
            },
            Epoch::new("c2", 1),
            false,
            TruthClass::ClassA,
            1_000,
        );

        let _fork_rev = log.fork("what-if-90deg", root).unwrap();
        let fork_head = log
            .append_on_branch(
                "what-if-90deg",
                OpKind::EntityPatch {
                    entity_id: "bob".into(),
                    fields: kv(&[("angle", json!(90.0))]),
                },
                Epoch::new("c3", 1),
                false,
                TruthClass::ClassA,
                1_000,
            )
            .unwrap();

        let main_snap = log.replay_at(&main_head, 2_000).unwrap();
        let fork_snap = log.replay_at(&fork_head, 2_000).unwrap();
        assert_eq!(main_snap.entities["bob"].fields["angle"], json!(30.0));
        assert_eq!(fork_snap.entities["bob"].fields["angle"], json!(90.0));
    }

    #[test]
    fn crdt_merge_is_commutative_associative_and_idempotent() {
        // Shared root replicated to three participants: tutor, learner, peer.
        let mut base = SheetLog::new("sheet-collab", "tutor");
        base.append(
            OpKind::EntityUpsert {
                entity_id: "wave".into(),
                entity_type: "curve".into(),
                fields: kv(&[("amp", json!(1.0)), ("freq", json!(1.0)), ("color", json!("teal"))]),
            },
            Epoch::new("init", 1),
            false,
            TruthClass::ClassA,
            0,
        );

        let mut a = base.clone();
        let mut b = base.clone();
        b.local_actor = "learner".into();
        let mut c = base.clone();
        c.local_actor = "peer".into();

        // Concurrent edits by all three actors, including field-level concurrency + cancel_epoch.
        a.append(
            OpKind::EntityPatch {
                entity_id: "wave".into(),
                fields: kv(&[("amp", json!(2.5)), ("color", json!("coral"))]),
            },
            Epoch::new("a1", 1),
            false,
            TruthClass::ClassA,
            1_000,
        );
        a.append(
            OpKind::EntityUpsert {
                entity_id: "temp_prov".into(),
                entity_type: "hint".into(),
                fields: kv(&[("text", json!("draft"))]),
            },
            Epoch::new("prov_ep", 1),
            true,
            TruthClass::ClassB,
            1_100,
        );

        b.append(
            OpKind::EntityPatch {
                entity_id: "wave".into(),
                fields: kv(&[("freq", json!(3.0)), ("color", json!("indigo"))]),
            },
            Epoch::new("b1", 1),
            false,
            TruthClass::ClassA,
            1_000,
        );
        b.cancel_epoch("prov_ep");

        c.append(
            OpKind::LearnerInk {
                stroke_id: "ink1".into(),
                points: vec![(0.0, 0.0), (10.0, 12.0)],
                color: Some("gold".into()),
            },
            Epoch::new("c1", 1),
            false,
            TruthClass::ClassA,
            1_200,
        );

        // Commutativity: merge(A, B) == merge(B, A)
        let mut ab = a.clone();
        ab.merge(&b).unwrap();
        let mut ba = b.clone();
        ba.merge(&a).unwrap();
        assert_eq!(ab.replay_branch(MAIN_BRANCH, 2_000).unwrap(), ba.replay_branch(MAIN_BRANCH, 2_000).unwrap());

        // Associativity: merge(merge(A, B), C) == merge(A, merge(B, C))
        let mut ab_c = ab.clone();
        ab_c.merge(&c).unwrap();

        let mut bc = b.clone();
        bc.merge(&c).unwrap();
        let mut a_bc = a.clone();
        a_bc.merge(&bc).unwrap();

        let snap_left = ab_c.replay_branch(MAIN_BRANCH, 2_000).unwrap();
        let snap_right = a_bc.replay_branch(MAIN_BRANCH, 2_000).unwrap();
        assert_eq!(snap_left, snap_right);

        // Both concurrent field edits preserved (amp from tutor, freq from learner),
        // conflicting `color` resolved deterministically by (counter, actor_id): "tutor" > "learner"!
        assert_eq!(snap_left.entities["wave"].fields["amp"], json!(2.5));
        assert_eq!(snap_left.entities["wave"].fields["freq"], json!(3.0));
        assert_eq!(snap_left.entities["wave"].fields["color"], json!("coral"));
        assert!(!snap_left.entities.contains_key("temp_prov"));
        assert!(snap_left.ink_strokes.contains_key("ink1"));

        // Idempotence: merge(X, X) == X
        let mut idem = ab_c.clone();
        idem.merge(&ab_c.clone()).unwrap();
        assert_eq!(idem.replay_branch(MAIN_BRANCH, 2_000).unwrap(), snap_left);
        assert_eq!(idem.events, ab_c.events);
        assert_eq!(idem.branches, ab_c.branches);
    }
}
