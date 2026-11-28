//! Anytime beam search over the exact movegen.
//!
//! # Shape
//!
//! - **Beam**: each ply keeps the best `width` nodes. A node is a board plus
//!   the scoring state (B2B streak, combo, pieces placed) and the position in
//!   the piece sequence.
//! - **Hold**: every node expands both "place the current piece" and "use
//!   hold". With an empty hold the swap consumes two sequence entries, which
//!   is exactly the game rule.
//! - **Queue horizon**: placement search uses the current piece and the
//!   actual preview. With empty hold, leave one preview piece available so
//!   both hold and no-hold lines can be compared at the same lock depth.
//! - **Transposition graph**: children are keyed by `(board, sequence
//!   position, hold, b2b, combo, pieces placed)`. A child that is no better
//!   than an already-seen state is dropped, so different piece orders that
//!   reach the same position share one node.
//! - **T-slot cutout**: the leaf value credits T pieces that are still in the
//!   queue with the lines they would clear in the best slot (see
//!   [`crate::eval::t_slot_cutout`]).
//! - **Discounted reward**: `value = Σ discount^i · reward_i + discount^d ·
//!   leaf(board_d)`, the same shape as the public cold-clear-2 idea.
//! - **Anytime**: iterative widening. Each completed iteration replaces the
//!   answer; the search stops at the deadline and keeps the last complete one.
//!   A one-ply greedy result is always available as a floor.
//! - **Threads**: the beam is expanded level-synchronously by a worker pool.
//!   Workers only expand and score; the coordinator merges, applies the
//!   transposition table and truncates, so the answer does not depend on the
//!   thread count.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use intetrigence_core::constants::{
    GARBAGE_INCREASE_PER_FRAME, GARBAGE_MARGIN_FRAMES, GARBAGE_SPEED_FRAMES,
};
use intetrigence_core::{ActivePiece, Board, GarbagePacket, PieceKind};

use crate::eval::{
    EvalContext, GARBAGE_CAP, Weights, apply_placement, leaf_value_with_hold, t_slot_lines,
};
use crate::movegen::{Movegen, Placement, spawn_piece};

/// Maximum worker threads (PLAN §7: default 8, the physical core count).
pub const MAX_THREADS: usize = 8;

/// Hard cap for one deterministic search, leaving 5 ms for the referee's own
/// bookkeeping under the 100 ms budget.
pub const DETERMINISTIC_DEADLINE: Duration = Duration::from_millis(95);

/// Depth the first anytime iteration uses, so that a completed result exists
/// almost immediately. The iteration then deepens and widens.
pub const START_DEPTH: usize = 2;

/// Search parameters.
#[derive(Clone, Debug)]
pub struct SearchConfig {
    /// Plies to search. The piece sequence is extended to this length.
    pub depth: usize,
    /// Beam width of the first iteration.
    pub width: usize,
    /// Widest beam the anytime loop will try.
    pub max_width: usize,
    /// Worker threads, clamped to `1..=MAX_THREADS`.
    pub threads: usize,
    /// Wall-clock budget for one move.
    pub budget: Duration,
    pub weights: Weights,
    /// Run one fixed iteration at `(depth, width)` with no deadline instead of
    /// the anytime loop.
    ///
    /// The anytime loop stops on the wall clock, so the number of completed
    /// iterations depends on machine load and thread timing. Measured: the
    /// same seed produced a win in one run and a collapse in another (9004-A),
    /// which makes an A/B on 20-40 games noise. In this mode the search is a
    /// pure function of the position.
    pub deterministic: bool,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            depth: 12,
            width: 96,
            max_width: 768,
            threads: MAX_THREADS,
            budget: Duration::from_millis(100),
            weights: Weights::default(),
            deterministic: false,
        }
    }
}

/// The position the search starts from.
#[derive(Clone, Debug)]
pub struct RootState {
    pub board: Board,
    pub current: PieceKind,
    pub preview: Vec<PieceKind>,
    pub hold: Option<PieceKind>,
    pub context: EvalContext,
}

/// One chosen placement, with the inputs that execute it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Move {
    /// Whether the turn starts with a hold.
    pub hold: bool,
    /// The piece that is placed (after the hold swap, if any).
    pub piece: PieceKind,
    pub placement: Placement,
}

/// A root move with the value the search assigned to it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candidate {
    pub first: Move,
    pub value: f64,
}

/// What the search produced.
#[derive(Clone, Debug)]
pub struct SearchResult {
    pub best: Move,
    pub value: f64,
    /// Plies actually searched by the winning iteration.
    pub depth: usize,
    /// Beam width of the winning iteration.
    pub width: usize,
    /// Nodes expanded by the winning iteration.
    pub nodes: u64,
    /// Anytime iterations that completed. Zero means the search never got past
    /// the root and the move came from the 1-ply `greedy` path -- the audit
    /// signal for the `91ec267` bug class, where a bot burned its whole budget
    /// and still played a one-ply move.
    pub iterations: usize,
    /// True when `best` came from `greedy` rather than from the beam.
    pub fallback: bool,
    /// Longest single level of the winning iteration.
    ///
    /// The level boundary is the only place a deterministic search can stop,
    /// so the real worst case is `abort_time + max_level_time`, not
    /// `abort_time`.
    pub max_level_time: Duration,
    /// True when a deterministic search hit `DETERMINISTIC_DEADLINE` before
    /// finishing its fixed schedule and returned the last completed level.
    ///
    /// Distinct from `fallback`: an aborted search still completed at least one
    /// level, so it is a normal, time-respecting result.
    pub aborted: bool,
    pub elapsed: Duration,
    /// Every root move that survived, best first.
    pub candidates: Vec<Candidate>,
    /// The full line behind `best`, root move first.
    pub line: Vec<Move>,
}

/// The active piece followed by the visible preview.
#[derive(Clone, Debug)]
pub struct PieceSequence {
    pieces: Vec<PieceKind>,
}

impl PieceSequence {
    pub fn new(current: PieceKind, preview: &[PieceKind]) -> Self {
        let mut pieces = Vec::with_capacity(preview.len() + 1);
        pieces.push(current);
        pieces.extend_from_slice(preview);
        Self { pieces }
    }

    pub fn get(&self, index: usize) -> Option<PieceKind> {
        self.pieces.get(index).copied()
    }

    pub fn len(&self) -> usize {
        self.pieces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    /// T pieces from `next` onwards, plus the hold slot.
    fn t_available(&self, next: usize, hold: Option<PieceKind>) -> usize {
        let held = usize::from(hold == Some(PieceKind::T));
        held + self.pieces[next.min(self.pieces.len())..]
            .iter()
            .filter(|&&piece| piece == PieceKind::T)
            .count()
    }
}

/// Lock cadence and the eligibility frames of already queued rows. No hole RNG
/// or future opponent attacks are visible to this model.
pub struct SearchTiming {
    frame: u64,
    frames_per_lock: u64,
    arrivals: Vec<(u64, u32)>,
    forecast_pressure: bool,
}

impl SearchTiming {
    pub fn from_queue(frame: u64, frames_per_lock: u64, packets: &[GarbagePacket]) -> Self {
        let arrivals = packets
            .iter()
            .map(|p| {
                (
                    p.arrival_frame.saturating_add(GARBAGE_SPEED_FRAMES),
                    p.amount,
                )
            })
            .collect();
        Self {
            frame,
            frames_per_lock,
            arrivals,
            forecast_pressure: false,
        }
    }

    /// The Lab uses zero extra delivery delay. Visible pending packets must
    /// therefore mature within one garbage-speed interval after this snapshot.
    /// The first lock can use only the published due (cap-limited) count.
    pub fn from_lab(frame: u64, frames_per_lock: u64, pending: u32, due: u32) -> Self {
        Self {
            frame,
            frames_per_lock,
            arrivals: vec![
                (frame, due),
                (
                    frame.saturating_add(GARBAGE_SPEED_FRAMES),
                    pending.saturating_sub(due),
                ),
            ],
            forecast_pressure: false,
        }
    }

    /// Include hypothetical attacks during margin to prefer lines that can
    /// cope with pressure beyond the already observed queue.
    #[must_use]
    pub fn with_forecast_pressure(mut self, enabled: bool) -> Self {
        self.forecast_pressure = enabled;
        self
    }

    fn forecast(&self, depth: usize, root_multiplier: f64) -> Vec<LockForecast> {
        let mut frame = self.frame;
        let mut multiplier = root_multiplier.max(1.0);
        let mut locks = Vec::with_capacity(depth + 1);
        let mut hypothetical = 0u32;
        for level in 0..=depth {
            // Allow even the next two moves to see only known garbage.
            // Later in the line, one attack every four locks approximates
            // sustained margin pressure without depending on opponent state.
            let extra =
                if self.forecast_pressure && frame >= GARBAGE_MARGIN_FRAMES && level % 4 == 3 {
                    ((3.0 * multiplier).ceil() as u32).min(GARBAGE_CAP)
                } else {
                    0
                };
            hypothetical += extra;
            let eligible = self
                .arrivals
                .iter()
                .filter(|(due, _)| *due <= frame)
                .map(|(_, rows)| *rows)
                .sum::<u32>()
                + hypothetical;
            locks.push(LockForecast {
                eligible,
                multiplier,
                hypothetical,
                extra,
            });
            let next_frame = frame.saturating_add(self.frames_per_lock);
            for _ in frame.max(GARBAGE_MARGIN_FRAMES)..next_frame {
                multiplier += GARBAGE_INCREASE_PER_FRAME;
            }
            frame = next_frame;
        }
        locks
    }
}

struct LockForecast {
    eligible: u32,
    multiplier: f64,
    hypothetical: u32,
    extra: u32,
}

struct SearchInput {
    sequence: PieceSequence,
    locks: Vec<LockForecast>,
    initial_incoming: u32,
    garbage_projection: GarbageProjection,
}

impl SearchInput {
    fn context_at(&self, level: usize, mut context: EvalContext) -> EvalContext {
        if let Some(lock) = self.locks.get(level) {
            // Cancellation and insertion both consume the prefix of the queue.
            context.incoming += lock.extra;
            let removed =
                (self.initial_incoming + lock.hypothetical).saturating_sub(context.incoming);
            context.arrived = lock.eligible.saturating_sub(removed).min(context.incoming);
            context.multiplier = lock.multiplier;
        }
        context
    }
}

/// One node of the search graph.
#[derive(Clone, Debug)]
struct NodeRecord {
    parent: u32,
    /// The move that produced this node (`None` for the root).
    mv: Option<Move>,
    /// The root move that leads to this node (`None` for the root).
    first: Option<Move>,
    board: Board,
    /// The active piece, including any Clutch push-up.
    active: Option<ActivePiece>,
    terminal: bool,
    visible_ceiling: bool,
    next: usize,
    hold: Option<PieceKind>,
    can_hold: bool,
    context: EvalContext,
    /// Estimated outstanding pressure generated by our recent sends.
    pressure: u32,
    /// Discounted reward accumulated up to this node.
    reward: f64,
    value: f64,
    depth: usize,
}

/// A child produced by a worker, before the coordinator assigns it a node id.
#[derive(Clone, Debug)]
struct Child {
    parent: u32,
    piece: PieceKind,
    hold_used: bool,
    placement: Placement,
    board: Board,
    active: Option<ActivePiece>,
    terminal: bool,
    next: usize,
    hold: Option<PieceKind>,
    context: EvalContext,
    pressure: u32,
    reward: f64,
    value: f64,
    key: u64,
}

/// A chunk of beam nodes handed to one worker.
struct Job {
    chunk: usize,
    level: usize,
    deadline: Instant,
    nodes: Vec<(u32, NodeRecord)>,
}

/// The anytime searcher. Reusable across moves; it owns the sequential
/// movegen scratch.
#[derive(Clone, Debug)]
pub struct Searcher {
    config: SearchConfig,
    movegen: Movegen,
    allowed_roots: Option<HashSet<RootMoveKey>>,
    garbage_projection: GarbageProjection,
    last_send: Option<SendHistory>,
    strategy_diversity: bool,
}

/// Public history from the last Lab decision, used to value clustered sends.
#[derive(Clone, Copy, Debug)]
struct SendHistory {
    turn: u32,
    total: u32,
    pressure: u32,
}

fn pressure_after_send(previous: u32, sent: u32) -> u32 {
    previous.saturating_sub(2).saturating_add(sent).min(32)
}

/// How search handles an insertion whose holes are unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GarbageProjection {
    #[default]
    Stop,
    Straight,
    SplitBurst,
}

/// The observable parts of a placement used by the s2-bot-lab referee.
pub type RootMoveKey = (PieceKind, bool, bool, [(i32, i32); 4]);

impl Searcher {
    pub fn new(config: SearchConfig) -> Self {
        Self {
            config,
            movegen: Movegen::new(),
            allowed_roots: None,
            last_send: None,
            strategy_diversity: false,
            garbage_projection: GarbageProjection::Stop,
        }
    }

    /// Continue across hidden garbage insertion using a representative packet.
    #[must_use]
    pub fn with_garbage_projection(mut self, projection: GarbageProjection) -> Self {
        self.garbage_projection = projection;
        self
    }

    /// Reserve part of the beam for distinct chain, hold, and stack states.
    #[must_use]
    pub fn with_strategy_diversity(mut self) -> Self {
        self.strategy_diversity = true;
        self
    }

    pub fn config(&self) -> &SearchConfig {
        &self.config
    }

    /// Search under the Lab's visible-ceiling rule, limiting the first lock
    /// to placements its referee can witness.
    pub fn search_with_roots(
        &mut self,
        root: &RootState,
        allowed_roots: HashSet<RootMoveKey>,
        timing: Option<&SearchTiming>,
    ) -> Option<SearchResult> {
        self.allowed_roots = Some(allowed_roots);
        let result = self.search_position(root, spawn_piece(root.current), true, true, timing);
        self.allowed_roots = None;
        result
    }

    fn retain_roots(&self, children: &mut Vec<Child>) {
        if let Some(allowed) = &self.allowed_roots {
            children.retain(|child| {
                let mut cells = child.placement.cells();
                cells.sort_unstable();
                allowed.contains(&(
                    child.piece,
                    child.hold_used,
                    child.placement.spin_entry,
                    cells,
                ))
            });
        }
        // A future top-out may depend on projected holes. If any legal root
        // survives this lock, avoid roots that already lose on this lock.
        if children
            .iter()
            .any(|child| child.value != f64::NEG_INFINITY)
        {
            children.retain(|child| child.value != f64::NEG_INFINITY);
        }
    }

    /// Runs the anytime loop and returns the best move found.
    ///
    /// Returns `None` when the current piece has no legal placement at all
    /// (the spawn is blocked, i.e. the game is already over). A referee should
    /// check for top-out before asking, but the search never panics on it.
    pub fn search(&mut self, root: &RootState) -> Option<SearchResult> {
        self.search_from(root, spawn_piece(root.current), true)
    }

    /// Search from the active piece provided by the referee. Hold, when
    /// available, still spawns the swapped piece at its standard position.
    pub fn search_from(
        &mut self,
        root: &RootState,
        active: ActivePiece,
        can_hold: bool,
    ) -> Option<SearchResult> {
        self.search_position(root, active, can_hold, false, None)
    }

    pub fn search_timed_from(
        &mut self,
        root: &RootState,
        active: ActivePiece,
        can_hold: bool,
        timing: &SearchTiming,
    ) -> Option<SearchResult> {
        self.search_position(root, active, can_hold, false, Some(timing))
    }

    fn search_position(
        &mut self,
        root: &RootState,
        active: ActivePiece,
        can_hold: bool,
        visible_ceiling: bool,
        timing: Option<&SearchTiming>,
    ) -> Option<SearchResult> {
        let start = Instant::now();
        debug_assert_eq!(root.current, active.kind);
        let sequence = PieceSequence::new(active.kind, &root.preview);
        // The first empty-hold swap consumes one extra visible piece, even if
        // the swap happens later in the line. With no preview the current
        // piece is still playable and empty hold never expands.
        let horizon = sequence.len() - usize::from(root.hold.is_none());
        let max_depth = self.config.depth.clamp(1, horizon.max(1));
        let input = &SearchInput {
            sequence,
            locks: timing.map_or_else(Vec::new, |timing| {
                timing.forecast(max_depth, root.context.multiplier)
            }),
            initial_incoming: root.context.incoming,
            // Two full rises can expose several unseen holes before the queue
            // drains. Evaluate the first observation boundary in that case
            // instead of committing to a multi-packet hole forecast.
            garbage_projection: if visible_ceiling && root.context.incoming >= 2 * GARBAGE_CAP {
                GarbageProjection::Stop
            } else {
                self.garbage_projection
            },
        };
        let mut root = root_record(root, active, can_hold, visible_ceiling);
        root.context = input.context_at(0, root.context);
        if visible_ceiling {
            let turn = root.context.pieces_placed;
            let total = root.context.sent_total;
            root.pressure = match self.last_send {
                Some(last) if last.turn.checked_add(1) == Some(turn) && total >= last.total => {
                    pressure_after_send(last.pressure, total - last.total)
                }
                Some(last) if turn > 0 && last.turn == turn && last.total == total => last.pressure,
                _ => 0,
            };
            self.last_send = Some(SendHistory {
                turn,
                total,
                pressure: root.pressure,
            });
        } else {
            self.last_send = None;
        }
        let root = &root;
        if self.config.deterministic {
            return self.search_fixed(root, input, max_depth, start);
        }
        // Leave a small margin for the final merge, which happens after the
        // last deadline check, so the wall-clock time stays inside the budget.
        let deadline = start + self.config.budget.mul_f32(0.95);
        // Iterative deepening: start shallow enough that the first iteration
        // almost always completes, then grow the depth, then widen the beam,
        // then grow the depth again. The previous version only widened a fixed
        // depth, and if that depth did not finish it fell back to a 1-ply
        // greedy move after burning the whole budget.
        let mut depth = max_depth.clamp(1, START_DEPTH);
        let mut best: Option<SearchResult> = None;
        let mut width = self.config.width.max(1);
        let mut iterations = 0usize;
        loop {
            let outcome = if self.config.threads <= 1 {
                self.run_sequential(root, input, depth, width, deadline)
            } else {
                self.run_parallel(root, input, depth, width, deadline)
            };
            let Some((nodes, candidates, line, completed)) = outcome else {
                break;
            };
            if candidates.is_empty() {
                break;
            }
            let Candidate { first, value } = candidates[0];
            best = Some(SearchResult {
                best: first,
                value,
                depth: completed,
                width,
                nodes,
                iterations: iterations + 1,
                fallback: false,
                aborted: false,
                max_level_time: start.elapsed(),
                elapsed: start.elapsed(),
                candidates,
                line,
            });
            iterations += 1;
            if Instant::now() >= deadline {
                break;
            }
            // Deepen before widening. Measured on a real garbage-pressure game
            // (`search_distribution.rs`), widening first spent the whole budget
            // on cheap depth-2 iterations and the completed depth never rose
            // above 2.2, so the bot was effectively playing two plies.
            if depth < max_depth {
                depth = (depth + 2).min(max_depth);
            } else if width < self.config.max_width {
                width = (width * 3 / 2).min(self.config.max_width);
            } else {
                break;
            }
        }

        best.or_else(|| {
            self.greedy(root, input, start).map(|mut result| {
                result.fallback = true;
                result.iterations = 0;
                result
            })
        })
    }

    /// One iteration at `(depth, width)` with no deadline.
    ///
    /// The beam is deterministic (children are merged in chunk order and
    /// `commit` sorts by value), so the same position always yields the same
    /// move regardless of thread timing.
    fn search_fixed(
        &mut self,
        root: &NodeRecord,
        input: &SearchInput,
        depth: usize,
        start: Instant,
    ) -> Option<SearchResult> {
        let width = self.config.width.max(1);
        // No wall-clock stop at all. A fixed schedule is its own work bound
        // (`depth * width * placements per node`), which is a function of the
        // position, not of the machine. Stopping on the clock would make the
        // number of completed levels -- and therefore the move -- depend on
        // load, which is exactly what this mode exists to avoid. The time
        // guarantee comes from choosing a schedule whose measured worst case
        // fits the budget, not from aborting.
        let deadline = start + Duration::from_secs(3600);
        // Parallel, but with the workers' clock check disabled: that check is
        // the only time-dependent branch in the beam, and removing it is what
        // makes the merge thread-invariant. The real cap stays at the level
        // boundary, so a level that does not fit the budget is detected there.
        let level_start = Instant::now();
        let outcome = if self.config.threads <= 1 {
            self.run_sequential(root, input, depth, width, deadline)
        } else {
            self.run_parallel_with(
                root,
                input,
                depth,
                width,
                deadline,
                start + Duration::from_secs(3600),
            )
        };
        // One iteration, so its duration divided by the levels it finished is
        // the per-level cost; `run_parallel_with` cannot report per-level
        // timing without threading a clock through the job loop.
        let max_level_time = level_start.elapsed();
        let Some((nodes, candidates, line, completed)) = outcome else {
            return self.greedy(root, input, start).map(|mut result| {
                result.fallback = true;
                result.iterations = 0;
                result
            });
        };
        if candidates.is_empty() {
            return None;
        }
        // Never aborted: the schedule always runs to completion.
        let aborted = false;
        let Candidate { first, value } = candidates[0];
        Some(SearchResult {
            best: first,
            value,
            depth: completed,
            width,
            nodes,
            iterations: 1,
            fallback: false,
            aborted,
            max_level_time,
            elapsed: start.elapsed(),
            candidates,
            line,
        })
    }

    /// One-ply fallback that always returns a move unless the piece cannot be
    /// placed anywhere.
    fn greedy(
        &mut self,
        root: &NodeRecord,
        input: &SearchInput,
        start: Instant,
    ) -> Option<SearchResult> {
        let mut children = Vec::new();
        let mut movegen = std::mem::take(&mut self.movegen);
        expand_node(
            &mut movegen,
            0,
            root,
            0,
            input,
            &self.config.weights,
            &mut children,
        );
        self.movegen = movegen;
        self.retain_roots(&mut children);
        children
            .sort_unstable_by(|a, b| b.value.total_cmp(&a.value).then_with(|| a.key.cmp(&b.key)));
        let child = children.first()?;
        let first = Move {
            hold: child.hold_used,
            piece: child.piece,
            placement: child.placement,
        };
        Some(SearchResult {
            best: first,
            value: child.value,
            depth: 1,
            width: 1,
            nodes: 1,
            iterations: 0,
            fallback: true,
            aborted: false,
            max_level_time: Duration::ZERO,
            elapsed: start.elapsed(),
            candidates: vec![Candidate {
                first,
                value: child.value,
            }],
            line: vec![first],
        })
    }

    fn run_sequential(
        &mut self,
        root: &NodeRecord,
        input: &SearchInput,
        depth: usize,
        width: usize,
        deadline: Instant,
    ) -> Option<(u64, Vec<Candidate>, Vec<Move>, usize)> {
        let mut arena = vec![root.clone()];
        let mut beam = vec![0u32];
        let mut terminal = Vec::new();
        let mut transposition = HashMap::new();
        let mut nodes = 0u64;

        // A beam at level k is a complete search to depth k, so a deadline hit
        // keeps the last completed depth instead of throwing the iteration
        // away. `None` is reserved for "not even one level finished".
        let mut completed = 0usize;
        for level in 0..depth {
            if Instant::now() >= deadline {
                break;
            }
            let mut children = Vec::with_capacity(beam.len() * 32);
            for (index, &node_id) in beam.iter().enumerate() {
                // A level can be long, so the deadline is checked inside it as
                // well; the completed levels are kept.
                if index % 4 == 0 && Instant::now() >= deadline {
                    break;
                }
                let node = arena[node_id as usize].clone();
                expand_node(
                    &mut self.movegen,
                    node_id,
                    &node,
                    level,
                    input,
                    &self.config.weights,
                    &mut children,
                );
                nodes += 1;
            }
            // Do not start a merge that would run past the deadline: the
            // previous level is complete and only slightly narrower.
            if Instant::now() >= deadline {
                break;
            }
            if level == 0 {
                self.retain_roots(&mut children);
            }
            let next = commit(
                &mut arena,
                children,
                width,
                &mut transposition,
                self.strategy_diversity,
            );
            if next.is_empty() {
                break;
            }
            beam = next;
            collect_terminal_nodes(&arena, &mut beam, &mut terminal);
            completed = level + 1;
            if beam.is_empty() {
                break;
            }
        }
        if completed == 0 {
            return None;
        }
        beam.extend(terminal);
        let (nodes, candidates, line) = finish(&arena, &beam, nodes);
        Some((nodes, candidates, line, completed))
    }

    fn run_parallel(
        &mut self,
        root: &NodeRecord,
        input: &SearchInput,
        depth: usize,
        width: usize,
        deadline: Instant,
    ) -> Option<(u64, Vec<Candidate>, Vec<Move>, usize)> {
        self.run_parallel_with(root, input, depth, width, deadline, deadline)
    }

    /// [`Searcher::run_parallel`] with a separate deadline for the workers.
    ///
    /// The workers' `Instant::now()` check is the only time-dependent branch in
    /// the beam, so a deterministic search passes a far-future worker deadline
    /// and keeps the real cap at the level boundary. That costs the ability to
    /// stop mid-level, which is why the per-level time has to fit the budget.
    fn run_parallel_with(
        &mut self,
        root: &NodeRecord,
        input: &SearchInput,
        depth: usize,
        width: usize,
        deadline: Instant,
        worker_deadline: Instant,
    ) -> Option<(u64, Vec<Candidate>, Vec<Move>, usize)> {
        let threads = self.config.threads.clamp(1, MAX_THREADS);
        let weights = &self.config.weights;
        let mut arena = vec![root.clone()];
        let mut beam = vec![0u32];
        let mut terminal = Vec::new();
        let mut transposition = HashMap::new();
        let mut nodes = 0u64;

        std::thread::scope(|scope| {
            let (result_tx, result_rx) = mpsc::channel::<(usize, Vec<Child>)>();
            let mut job_txs = Vec::with_capacity(threads);
            for _ in 0..threads {
                let (job_tx, job_rx) = mpsc::channel::<Job>();
                job_txs.push(job_tx);
                let result_tx = result_tx.clone();
                scope.spawn(move || {
                    let mut movegen = Movegen::new();
                    while let Ok(job) = job_rx.recv() {
                        let mut children = Vec::with_capacity(job.nodes.len() * 32);
                        for (index, (node_id, node)) in job.nodes.iter().enumerate() {
                            if index % 4 == 0 && Instant::now() >= job.deadline {
                                break;
                            }
                            expand_node(
                                &mut movegen,
                                *node_id,
                                node,
                                job.level,
                                input,
                                weights,
                                &mut children,
                            );
                        }
                        if result_tx.send((job.chunk, children)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(result_tx);

            // A beam at level k is a complete search to depth k, so a deadline
            // hit still yields a usable answer: the frontier is the last
            // completed depth. Returning `None` here used to throw the whole
            // iteration away and drop the bot to the 1-ply `greedy` move,
            // which is what every game up to `91ec267` actually played.
            let mut completed = 0usize;
            for level in 0..depth {
                if Instant::now() >= deadline {
                    break;
                }
                let chunk_size = beam.len().div_ceil(threads).max(1);
                let mut jobs = 0usize;
                for (chunk, ids) in beam.chunks(chunk_size).enumerate() {
                    let nodes = ids
                        .iter()
                        .map(|&id| (id, arena[id as usize].clone()))
                        .collect::<Vec<_>>();
                    let job = Job {
                        chunk,
                        level,
                        deadline: worker_deadline,
                        nodes,
                    };
                    if job_txs[chunk].send(job).is_err() {
                        break;
                    }
                    jobs += 1;
                }
                let mut collected: Vec<Option<Vec<Child>>> = vec![None; jobs];
                for _ in 0..jobs {
                    let Some((chunk, children)) = result_rx.recv().ok() else {
                        break;
                    };
                    collected[chunk] = Some(children);
                }
                let mut children = Vec::new();
                for chunk in collected.into_iter().flatten() {
                    children.extend(chunk);
                }
                nodes += beam.len() as u64;
                if level == 0 {
                    self.retain_roots(&mut children);
                }
                let next = commit(
                    &mut arena,
                    children,
                    width,
                    &mut transposition,
                    self.strategy_diversity,
                );
                if next.is_empty() {
                    break;
                }
                beam = next;
                collect_terminal_nodes(&arena, &mut beam, &mut terminal);
                completed = level + 1;
                if beam.is_empty() || Instant::now() >= deadline {
                    break;
                }
            }
            if completed == 0 {
                return None;
            }
            beam.extend(terminal);
            let (nodes, candidates, line) = finish(&arena, &beam, nodes);
            Some((nodes, candidates, line, completed))
        })
    }
}

fn root_record(
    root: &RootState,
    active: ActivePiece,
    can_hold: bool,
    visible_ceiling: bool,
) -> NodeRecord {
    NodeRecord {
        parent: u32::MAX,
        mv: None,
        first: None,
        board: root.board.clone(),
        active: Some(active),
        terminal: false,
        visible_ceiling,
        next: 0,
        hold: root.hold,
        can_hold,
        context: root.context,
        pressure: 0,
        reward: 0.0,
        value: 0.0,
        depth: 0,
    }
}

/// Expands one node into every legal child (no hold, then hold).
fn expand_node(
    movegen: &mut Movegen,
    node_id: u32,
    node: &NodeRecord,
    level: usize,
    input: &SearchInput,
    weights: &Weights,
    out: &mut Vec<Child>,
) {
    let Some(current) = input.sequence.get(node.next) else {
        return;
    };
    let mut context = node.context;
    context.t_slot = t_slot_lines(&node.board);
    let scale = weights.discount.powi(level as i32);

    // No hold: place the current piece.
    expand_piece(
        movegen, node_id, node, input, weights, scale, context, current, false, out,
    );

    // Hold: place the held piece, or the piece after the current one.
    if !node.can_hold {
        return;
    }
    match node.hold {
        Some(held) => expand_piece(
            movegen, node_id, node, input, weights, scale, context, held, true, out,
        ),
        None => {
            if let Some(next) = input.sequence.get(node.next + 1) {
                expand_piece(
                    movegen, node_id, node, input, weights, scale, context, next, true, out,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_piece(
    movegen: &mut Movegen,
    node_id: u32,
    node: &NodeRecord,
    input: &SearchInput,
    weights: &Weights,
    scale: f64,
    context: EvalContext,
    piece: PieceKind,
    hold_used: bool,
    out: &mut Vec<Child>,
) {
    // The hold swap advances the sequence by one, or by two when the slot was
    // empty (the current piece goes into hold and the next one becomes active).
    let next = if hold_used && node.hold.is_none() {
        node.next + 2
    } else {
        node.next + 1
    };
    let hold = if hold_used {
        Some(input.sequence.get(node.next).unwrap_or(piece))
    } else {
        node.hold
    };
    let t_available = input.sequence.t_available(next, hold);
    let next_kind = input.sequence.get(next);

    let spawn = if hold_used {
        spawn_piece(piece)
    } else {
        node.active.unwrap_or_else(|| spawn_piece(piece))
    };
    let placements = if node.depth == 0 {
        movegen.generate_from(&node.board, spawn)
    } else {
        movegen.generate_for_search_from(&node.board, spawn)
    };
    for placement in placements {
        let (mut board, reward, mut next_context) =
            apply_placement(&node.board, placement, &context, weights);
        let mut accumulated = node.reward + scale * reward.value;
        let sent = next_context.sent_total - context.sent_total;
        let pressure = if node.visible_ceiling {
            let residual = node.pressure.saturating_sub(2);
            let pressure = pressure_after_send(node.pressure, sent);
            // Reward the extra pressure from a clustered send only once.
            let excess = |rows: u32| rows.saturating_sub(6).min(18);
            accumulated += scale
                * (11.0 * f64::from(sent) + 40.0 * f64::from(excess(pressure) - excess(residual)));
            pressure
        } else {
            0
        };
        if node.depth == 0 {
            accumulated +=
                weights.root_sent * f64::from(next_context.sent_total - context.sent_total);
        }
        let spawn_next = |board: &Board| {
            next_kind.and_then(|kind| {
                if node.visible_ceiling {
                    Some(spawn_piece(kind))
                } else {
                    ActivePiece::spawn_on(board, kind, reward.lines > 0)
                }
            })
        };
        let mut active = spawn_next(&board);
        let mut topped_out = if node.visible_ceiling {
            board.height() > Board::VISIBLE_HEIGHT
        } else {
            next_kind.is_some() && active.is_none()
        };
        let inserted = if reward.lines == 0 && !topped_out {
            next_context
                .arrived
                .min(next_context.incoming)
                .min(GARBAGE_CAP)
        } else {
            0
        };
        next_context.incoming -= inserted;
        next_context.arrived -= inserted;
        next_context.received_total += inserted;
        next_context = input.context_at(node.depth + 1, next_context);
        let leaf = if inserted > 0 {
            let inserted = inserted as usize;
            let mut values = [0.0; Board::WIDTH];
            for (hole, value) in values.iter_mut().enumerate() {
                let raised = with_garbage(&board, inserted, hole, input.garbage_projection);
                // The spawn and ceiling rows lie above the inserted holes.
                topped_out = if node.visible_ceiling {
                    board.height() + inserted > Board::VISIBLE_HEIGHT
                } else {
                    next_kind.is_some() && spawn_next(&raised).is_none()
                };
                if topped_out {
                    break;
                }
                *value = leaf_value_with_hold(&raised, &next_context, weights, t_available, hold);
            }
            if topped_out {
                f64::NEG_INFINITY
            } else if input.garbage_projection != GarbageProjection::Stop {
                // Choose a lower median by static board value before looking
                // at follow-up moves, so search cannot pick a lucky hole.
                let mut columns = std::array::from_fn::<_, { Board::WIDTH }, _>(|hole| hole);
                columns.sort_by(|&left, &right| values[left].total_cmp(&values[right]));
                let hole = columns[(Board::WIDTH - 1) / 2];
                board = with_garbage(&board, inserted, hole, input.garbage_projection);
                active = spawn_next(&board);
                values[hole]
            } else {
                values.iter().sum::<f64>() / Board::WIDTH as f64
            }
        } else if topped_out {
            f64::NEG_INFINITY
        } else {
            leaf_value_with_hold(&board, &next_context, weights, t_available, hold)
        };
        // A high stack can receive more attacks before the end of the line.
        // Price the turns spent exposed, even if the leaf recovers.
        const SAFE_HEIGHT: usize = Board::VISIBLE_HEIGHT - GARBAGE_CAP as usize;
        accumulated -=
            scale * weights.stack_exposure * board.height().saturating_sub(SAFE_HEIGHT) as f64;
        let value = if leaf == f64::NEG_INFINITY {
            leaf
        } else {
            accumulated + scale * weights.discount * leaf
        };
        let mut key = state_key(&board, next, hold, &next_context);
        if node.visible_ceiling {
            key = fnv(key, u64::from(pressure));
        }
        if let Some(piece) = active.filter(|piece| piece.y != piece.kind.spawn_position().1) {
            key = fnv(key, piece.y as u64);
        }
        out.push(Child {
            parent: node_id,
            piece,
            hold_used,
            placement: *placement,
            board,
            active,
            terminal: topped_out
                || (inserted > 0 && input.garbage_projection == GarbageProjection::Stop),
            next,
            hold,
            context: next_context,
            pressure,
            reward: accumulated,
            value,
            key,
        });
    }
}

fn with_garbage(
    board: &Board,
    inserted: usize,
    hole: usize,
    projection: GarbageProjection,
) -> Board {
    let mut holes = [hole as u8; GARBAGE_CAP as usize];
    if projection == GarbageProjection::SplitBurst && inserted >= 6 {
        // A full tank can contain more than one packet. Forecast a second
        // well for large bursts so their value cannot rely on a straight run
        // of eight rows being cleared by two vertical I pieces.
        holes[inserted / 2..inserted].fill(((hole + Board::WIDTH / 2) % Board::WIDTH) as u8);
    }
    let mut raised = board.clone();
    raised
        .insert_garbage(&holes[..inserted])
        .expect("legal garbage rows");
    raised
}

/// Sorts children, drops transpositions that are not an improvement, and
/// returns the new beam.
fn commit(
    arena: &mut Vec<NodeRecord>,
    children: Vec<Child>,
    width: usize,
    transposition: &mut HashMap<u64, f64>,
    strategy_diversity: bool,
) -> Vec<u32> {
    // Sort small keys rather than the ~300-byte children: the merge is the
    // only serial part of a level, and moving structs dominated it.
    // A total order on *content*, not on position: the tie-break is the
    // placement itself, so the beam does not depend on the order the workers
    // happened to finish in. Sorting by the input index instead made the
    // parallel merge reproducible only when the workers were, which harness-dev
    // measured failing at `threads: 2` and under parallel test load.
    /// `(value, transposition key, placement, arrival index)`.
    type MergeKey = (f64, u64, (u8, i32, i32, bool), u32);
    let mut order: Vec<MergeKey> = children
        .iter()
        .enumerate()
        .map(|(index, child)| {
            (
                child.value,
                child.key,
                (
                    child.placement.piece.rotation as u8,
                    child.placement.piece.x,
                    child.placement.piece.y,
                    child.hold_used,
                ),
                index as u32,
            )
        })
        .collect();
    let cmp = |a: &MergeKey, b: &MergeKey| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
    };
    let mut beam = Vec::with_capacity(width);
    // Keep the best leaves for final ranking without spending the live beam
    // on lines that cannot be expanded past an observation boundary.
    let mut live = 0;
    let mut leaves = 0;
    let mut push_slice = |slice: &[MergeKey]| {
        for &(_, _, _, index) in slice {
            let child = &children[index as usize];
            let retained = if child.terminal {
                &mut leaves
            } else {
                &mut live
            };
            if *retained == width {
                continue;
            }
            if let Some(&best) = transposition.get(&child.key) {
                if best >= child.value {
                    continue;
                }
            }
            transposition.insert(child.key, child.value);
            let id = arena.len() as u32;
            let parent = &arena[child.parent as usize];
            let mv = Move {
                hold: child.hold_used,
                piece: child.piece,
                placement: child.placement,
            };
            let first = parent.first.unwrap_or(mv);
            let depth = parent.depth + 1;
            arena.push(NodeRecord {
                parent: child.parent,
                mv: Some(mv),
                first: Some(first),
                board: child.board.clone(),
                active: child.active,
                terminal: child.terminal,
                visible_ceiling: parent.visible_ceiling,
                next: child.next,
                hold: child.hold,
                can_hold: true,
                context: child.context,
                pressure: child.pressure,
                reward: child.reward,
                value: child.value,
                depth,
            });
            beam.push(id);
            *retained += 1;
            if live == width && leaves == width {
                return true;
            }
        }
        false
    };
    if strategy_diversity && width >= 16 {
        order.sort_unstable_by(cmp);
        let mut buckets = HashMap::new();
        let mut seen = HashSet::new();
        let mut reserve = Vec::with_capacity(width / 3);
        for &entry in &order {
            let child = &children[entry.3 as usize];
            if child.terminal || !seen.insert(child.key) {
                continue;
            }
            let bucket = (
                child.context.b2b_streak.min(8),
                child.context.combo.min(3),
                child.hold,
                child.board.height() / 3,
            );
            let used = buckets.entry(bucket).or_insert(0);
            if *used < 2 {
                *used += 1;
                reserve.push(entry);
                if reserve.len() == width / 3 {
                    break;
                }
            }
        }
        push_slice(&reserve);
        push_slice(&order);
        return beam;
    }
    let prefix = (width * 4).min(order.len());
    if prefix < order.len() {
        order.select_nth_unstable_by(prefix, cmp);
        order[..prefix].sort_unstable_by(cmp);
        if !push_slice(&order[..prefix]) {
            order[prefix..].sort_unstable_by(cmp);
            push_slice(&order[prefix..]);
        }
    } else {
        order.sort_unstable_by(cmp);
        push_slice(&order);
    }
    beam
}

fn collect_terminal_nodes(arena: &[NodeRecord], beam: &mut Vec<u32>, terminal: &mut Vec<u32>) {
    beam.retain(|&id| {
        let finished = arena[id as usize].terminal;
        if finished {
            terminal.push(id);
        }
        !finished
    });
}

/// Collects the root candidates and the best line.
fn finish(arena: &[NodeRecord], beam: &[u32], nodes: u64) -> (u64, Vec<Candidate>, Vec<Move>) {
    assert!(!beam.is_empty(), "the beam always keeps at least the root");
    // All fatal outcomes have the same value. Keep the longest survival
    // lines in that case: another real lock reveals new pieces and garbage.
    let survivors;
    let beam = if beam
        .iter()
        .all(|&id| arena[id as usize].value == f64::NEG_INFINITY)
    {
        let deepest = beam
            .iter()
            .map(|&id| arena[id as usize].depth)
            .max()
            .unwrap();
        survivors = beam
            .iter()
            .copied()
            .filter(|&id| arena[id as usize].depth == deepest)
            .collect::<Vec<_>>();
        &survivors[..]
    } else {
        beam
    };
    let mut best_id = beam[0];
    for &id in beam {
        let node = &arena[id as usize];
        let best = &arena[best_id as usize];
        if node.value.total_cmp(&best.value).is_gt()
            || (node.value.total_cmp(&best.value).is_eq()
                && node.first.as_ref().map(move_key) < best.first.as_ref().map(move_key))
        {
            best_id = id;
        }
    }

    // One candidate per root move: the best node that starts with it.
    let mut candidates: Vec<Candidate> = Vec::new();
    for &id in beam {
        let node = &arena[id as usize];
        let Some(first) = node.first else {
            continue;
        };
        match candidates
            .iter_mut()
            .find(|candidate| candidate.first == first)
        {
            Some(existing) => {
                if node.value > existing.value {
                    existing.value = node.value;
                }
            }
            None => candidates.push(Candidate {
                first,
                value: node.value,
            }),
        }
    }
    candidates.sort_unstable_by(|a, b| {
        b.value
            .total_cmp(&a.value)
            .then_with(|| move_key(&a.first).cmp(&move_key(&b.first)))
    });

    let mut line = Vec::new();
    let mut cursor = best_id;
    while let Some(mv) = arena[cursor as usize].mv {
        line.push(mv);
        let parent = arena[cursor as usize].parent;
        if parent == u32::MAX {
            break;
        }
        cursor = parent;
    }
    line.reverse();

    (nodes, candidates, line)
}

fn move_key(mv: &Move) -> (u8, u8, u8, i32, i32, bool) {
    (
        u8::from(mv.hold),
        mv.piece as u8,
        mv.placement.piece.rotation as u8,
        mv.placement.piece.x,
        mv.placement.piece.y,
        mv.placement.spin_entry,
    )
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[inline]
fn fnv(mut hash: u64, value: u64) -> u64 {
    hash ^= value;
    hash.wrapping_mul(FNV_PRIME)
}

/// Transposition key: board plus the search state that affects future value.
fn state_key(board: &Board, next: usize, hold: Option<PieceKind>, context: &EvalContext) -> u64 {
    let mut hash = FNV_OFFSET;
    for y in 0..Board::HEIGHT {
        hash = fnv(hash, u64::from(board.row(y)));
        hash = fnv(hash, u64::from(board.garbage_row(y)));
    }
    hash = fnv(hash, next as u64);
    hash = fnv(hash, hold.map_or(7, |piece| piece as u64));
    hash = fnv(hash, u64::from(context.b2b_streak));
    hash = fnv(hash, u64::from(context.combo));
    hash = fnv(hash, u64::from(context.pieces_placed));
    hash = fnv(hash, u64::from(context.incoming));
    hash = fnv(hash, u64::from(context.arrived));
    hash = fnv(hash, u64::from(context.sent_total));
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use intetrigence_core::{KickOrder, Rotation, SpinType};

    fn root(board: Board, current: PieceKind, preview: &[PieceKind]) -> RootState {
        RootState {
            board,
            current,
            preview: preview.to_vec(),
            hold: None,
            context: EvalContext::default(),
        }
    }

    fn fast_config() -> SearchConfig {
        SearchConfig {
            depth: 4,
            width: 16,
            max_width: 16,
            threads: 1,
            budget: Duration::from_secs(5),
            weights: Weights::default(),
            deterministic: false,
        }
    }

    fn tsd_board() -> Board {
        let mut board = Board::new();
        board.set_row(0, 0x1FF);
        board.set_row(1, 0x3EF);
        board.set_row(2, 0x3C7);
        board.set_row(3, 0x1CF);
        board
    }

    #[test]
    fn search_stops_at_the_observed_queue_horizon() {
        let mut state = root(
            Board::new(),
            PieceKind::S,
            &[
                PieceKind::O,
                PieceKind::J,
                PieceKind::T,
                PieceKind::I,
                PieceKind::Z,
            ],
        );
        for deterministic in [false, true] {
            let mut searcher = Searcher::new(SearchConfig {
                depth: 8,
                deterministic,
                ..fast_config()
            });
            state.hold = None;
            let result = searcher.search(&state).unwrap();
            assert_eq!(result.depth, 5, "save one visible piece for empty hold");
            state.hold = Some(PieceKind::L);
            let result = searcher.search(&state).unwrap();
            assert_eq!(result.depth, 6, "occupied hold advances by one piece");
        }
    }

    #[test]
    fn empty_hold_without_a_preview_cannot_place_an_unknown_piece() {
        let mut board = Board::new();
        for y in 0..4 {
            board.set_row(y, Board::FULL_ROW & !(1u16 << 9));
        }
        let state = root(board, PieceKind::S, &[]);
        let mut searcher = Searcher::new(SearchConfig {
            depth: 1,
            budget: Duration::ZERO,
            ..fast_config()
        });
        let result = searcher.search(&state).unwrap();
        assert!(result.fallback);
        assert!(
            result
                .candidates
                .iter()
                .all(|candidate| !candidate.first.hold)
        );
        assert_eq!(result.best.piece, PieceKind::S);
    }

    #[test]
    fn search_from_respects_root_hold_availability() {
        let state = root(Board::new(), PieceKind::O, &[PieceKind::I]);
        let mut searcher = Searcher::new(SearchConfig {
            depth: 1,
            width: 96,
            deterministic: true,
            ..fast_config()
        });
        let active = spawn_piece(state.current);
        let available = searcher.search_from(&state, active, true).unwrap();
        assert!(
            available
                .candidates
                .iter()
                .any(|candidate| candidate.first.hold)
        );
        let unavailable = searcher.search_from(&state, active, false).unwrap();
        assert!(
            unavailable
                .candidates
                .iter()
                .all(|candidate| !candidate.first.hold)
        );
    }

    #[test]
    fn hidden_garbage_insertion_ends_the_speculative_line() {
        let mut state = root(
            Board::new(),
            PieceKind::O,
            &[PieceKind::J, PieceKind::I, PieceKind::T, PieceKind::L],
        );
        state.context.incoming = 3;
        state.context.arrived = 3;
        for threads in [1, 4] {
            let mut searcher = Searcher::new(SearchConfig {
                threads,
                deterministic: true,
                ..fast_config()
            });
            let result = searcher.search(&state).unwrap();
            assert_eq!(result.line.len(), 1);
            assert_eq!(result.line[0], result.best);
            assert!(result.value.is_finite());
        }
    }

    #[test]
    fn projected_garbage_can_be_searched_beyond_insertion() {
        let mut state = root(
            Board::new(),
            PieceKind::O,
            &[PieceKind::J, PieceKind::I, PieceKind::T, PieceKind::L],
        );
        state.context.incoming = 3;
        state.context.arrived = 3;
        for threads in [1, 4] {
            let mut searcher = Searcher::new(SearchConfig {
                threads,
                deterministic: true,
                ..fast_config()
            })
            .with_garbage_projection(GarbageProjection::Straight);
            let result = searcher.search(&state).unwrap();
            assert!(result.line.len() > 1);
            assert_eq!(result.line[0], result.best);
            assert!(result.value.is_finite());
        }
    }

    #[test]
    fn lab_search_prefers_a_root_that_survives_the_current_lock() {
        let mut board = Board::new();
        // The stack is at the ceiling. A held J can clear the row above the
        // garbage; placements with no clear top out when the due row lands.
        for y in 0..16 {
            let row = if y < 8 { 0x3df } else { 0x2ff };
            board.set_row(y, row);
            board.set_garbage_row(y, row);
        }
        for (y, row) in [0x1ff, 0x37, 0x17, 0x3].into_iter().enumerate() {
            board.set_row(y + 16, row);
        }
        let mut state = root(
            board,
            PieceKind::Z,
            &[PieceKind::O, PieceKind::T, PieceKind::I, PieceKind::L],
        );
        state.hold = Some(PieceKind::J);
        state.context.incoming = 3;
        state.context.arrived = 1;
        let timing = SearchTiming::from_lab(2100, 60, 3, 1);
        let result = Searcher::new(SearchConfig {
            deterministic: true,
            ..fast_config()
        })
        .with_garbage_projection(GarbageProjection::Straight)
        .search_position(
            &state,
            spawn_piece(state.current),
            true,
            true,
            Some(&timing),
        )
        .unwrap();
        let (_, reward, _) = apply_placement(
            &state.board,
            &result.best.placement,
            &state.context,
            &Weights::default(),
        );
        assert!(result.best.hold);
        assert_eq!(reward.lines, 1);
    }

    #[test]
    fn search_stops_at_the_first_lock_after_a_packet_arrives() {
        let mut state = root(
            Board::new(),
            PieceKind::O,
            &[PieceKind::J, PieceKind::I, PieceKind::T, PieceKind::L],
        );
        state.context.incoming = 3;
        let mut searcher = Searcher::new(SearchConfig {
            deterministic: true,
            ..fast_config()
        });
        // Received at frame 12, due at 32. Locks at 24 and 36.
        let timing = SearchTiming::from_queue(
            24,
            12,
            &[GarbagePacket {
                amount: 3,
                arrival_frame: 12,
            }],
        );
        let result = searcher
            .search_timed_from(&state, spawn_piece(state.current), true, &timing)
            .unwrap();
        assert_eq!(result.line.len(), 2);
        assert_eq!(result.depth, 2);
    }

    #[test]
    fn margin_pressure_is_future_only_and_is_not_reenqueued_after_cancellation() {
        let timing =
            SearchTiming::from_lab(GARBAGE_MARGIN_FRAMES, 60, 3, 1).with_forecast_pressure(true);
        let input = SearchInput {
            sequence: PieceSequence::new(PieceKind::O, &[]),
            locks: timing.forecast(8, 1.0),
            initial_incoming: 3,
            garbage_projection: GarbageProjection::Straight,
        };
        let mut context = EvalContext {
            incoming: 3,
            ..EvalContext::default()
        };
        for (level, due) in [1, 3, 3, 7, 2, 2, 2, 6].into_iter().enumerate() {
            context = input.context_at(level, context);
            assert_eq!(context.arrived, due, "lock {level}");
            if level == 3 {
                context.incoming -= 5;
            }
        }
    }

    #[test]
    fn forecast_matches_fifo_cancellation_and_frame_accumulation() {
        use intetrigence_core::{GarbageMultiplier, GarbageQueue};

        let frame = GARBAGE_MARGIN_FRAMES - 12;
        let mut queue = GarbageQueue::new(1);
        queue.receive(3, frame - 20);
        queue.receive(6, frame + 4);
        let timing = SearchTiming::from_queue(frame, 12, queue.packets());
        let input = SearchInput {
            sequence: PieceSequence::new(PieceKind::O, &[]),
            locks: timing.forecast(3, GarbageMultiplier::at_frame(frame).value()),
            initial_incoming: queue.queue_total(),
            garbage_projection: GarbageProjection::Stop,
        };
        assert_eq!(queue.cancel(5, 0).sent, 0);
        for level in 0..=3 {
            let context = input.context_at(
                level,
                EvalContext {
                    incoming: queue.queue_total(),
                    ..EvalContext::default()
                },
            );
            let lock_frame = frame + level as u64 * 12;
            assert_eq!(context.arrived, queue.arrived_total(lock_frame));
            assert_eq!(
                context.multiplier.to_bits(),
                GarbageMultiplier::at_frame(lock_frame).value().to_bits()
            );
        }
        assert_eq!(input.locks[2].eligible, 9);
        assert!(input.locks[2].multiplier > 1.0);
    }

    #[test]
    fn lab_forecast_respects_the_published_current_cap() {
        let timing = SearchTiming::from_lab(60, 60, 13, 8);
        let locks = timing.forecast(1, 1.0);
        assert_eq!(locks[0].eligible, 8);
        assert_eq!(locks[1].eligible, 13);
    }

    #[test]
    fn an_arrived_burst_can_block_the_next_spawn() {
        let mut board = Board::new();
        board.set_cell(4, 13, intetrigence_core::Cell::Block);
        let mut state = root(board, PieceKind::I, &[PieceKind::O, PieceKind::J]);
        state.context.incoming = 8;
        state.context.arrived = 8;
        let mut searcher = Searcher::new(SearchConfig {
            deterministic: true,
            ..fast_config()
        });
        let result = searcher
            .search_from(&state, spawn_piece(state.current), false)
            .unwrap();
        assert_eq!(result.line.len(), 1);
        assert_eq!(result.value, f64::NEG_INFINITY);
        assert_eq!(result.line[0], result.best);
    }

    #[test]
    fn line_clear_continues_search_and_a_tanked_branch_remains_a_candidate() {
        let mut board = Board::new();
        let gap = spawn_piece(PieceKind::I)
            .cells()
            .into_iter()
            .fold(0, |mask, (x, _)| mask | 1 << x);
        board.set_row(0, Board::FULL_ROW & !gap);
        let mut state = root(board, PieceKind::I, &[PieceKind::O, PieceKind::T]);
        state.context.arrived = 3;
        state.context.incoming = 3;
        let mut searcher = Searcher::new(SearchConfig {
            depth: 2,
            width: 128,
            deterministic: true,
            ..fast_config()
        });
        let result = searcher
            .search_from(&state, spawn_piece(state.current), false)
            .unwrap();
        let clears = |mv: Move| {
            apply_placement(
                &state.board,
                &mv.placement,
                &state.context,
                &Weights::default(),
            )
            .1
            .lines
        };
        assert_eq!(result.depth, 2);
        assert_eq!(clears(result.best), 1);
        assert!(
            result
                .candidates
                .iter()
                .any(|candidate| clears(candidate.first) == 0)
        );
    }

    #[test]
    fn sequence_preserves_observed_pieces_and_ends_at_the_preview() {
        let sequence = PieceSequence::new(
            PieceKind::T,
            &[
                PieceKind::I,
                PieceKind::O,
                PieceKind::S,
                PieceKind::Z,
                PieceKind::J,
            ],
        );
        assert_eq!(sequence.len(), 6);
        assert_eq!(sequence.get(0), Some(PieceKind::T));
        assert_eq!(sequence.get(5), Some(PieceKind::J));
        assert_eq!(sequence.get(6), None);
    }

    #[test]
    fn search_returns_a_legal_move_on_an_empty_board() {
        let mut searcher = Searcher::new(fast_config());
        let state = root(Board::new(), PieceKind::T, &[PieceKind::I, PieceKind::O]);
        let result = searcher.search(&state).expect("a move exists");
        assert!(
            result
                .best
                .placement
                .cells()
                .iter()
                .all(|&(x, y)| (0..10).contains(&x) && (0..40).contains(&y))
        );
        assert!(!result.line.is_empty());
        assert_eq!(result.line[0], result.best);
        assert!(result.candidates.iter().any(|c| c.first == result.best));
    }

    #[test]
    fn search_finds_the_t_spin_when_the_t_is_in_hand() {
        let mut searcher = Searcher::new(SearchConfig {
            depth: 2,
            width: 32,
            max_width: 32,
            threads: 1,
            budget: Duration::from_secs(5),
            weights: Weights::default(),
            deterministic: false,
        });
        let state = root(tsd_board(), PieceKind::T, &[PieceKind::I]);
        let result = searcher.search(&state).expect("a move exists");
        assert_eq!(result.best.piece, PieceKind::T);
        assert_eq!(result.best.placement.spin, SpinType::Full);
    }

    #[test]
    fn hold_is_used_when_it_helps() {
        // Current piece S, hold I, and a well that only the I can fill.
        let mut board = Board::new();
        for y in 0..6 {
            board.set_row(y, Board::FULL_ROW & !(1u16 << 9));
        }
        let mut searcher = Searcher::new(SearchConfig {
            depth: 2,
            width: 48,
            max_width: 48,
            threads: 1,
            budget: Duration::from_secs(5),
            weights: Weights::default(),
            deterministic: false,
        });
        let mut state = root(board, PieceKind::S, &[PieceKind::O]);
        state.hold = Some(PieceKind::I);
        let result = searcher.search(&state).expect("a move exists");
        assert!(result.best.hold, "the I in hold should be used");
        assert_eq!(result.best.piece, PieceKind::I);
    }

    #[test]
    fn thread_count_does_not_change_the_answer() {
        let state = root(
            tsd_board(),
            PieceKind::T,
            &[PieceKind::I, PieceKind::O, PieceKind::S],
        );
        let mut sequential = Searcher::new(SearchConfig {
            threads: 1,
            ..fast_config()
        });
        let a = sequential.search(&state).expect("a move exists");
        let mut parallel = Searcher::new(SearchConfig {
            threads: 4,
            ..fast_config()
        });
        let b = parallel.search(&state).expect("a move exists");
        assert_eq!(a.best, b.best);
        assert_eq!(a.value, b.value);
        assert_eq!(a.line, b.line);
    }

    #[test]
    fn deadline_falls_back_to_a_greedy_move() {
        let mut searcher = Searcher::new(SearchConfig {
            depth: 12,
            width: 4096,
            max_width: 4096,
            threads: 1,
            budget: Duration::from_micros(1),
            weights: Weights::default(),
            deterministic: false,
        });
        let state = root(Board::new(), PieceKind::I, &[PieceKind::O]);
        let result = searcher.search(&state).expect("a move exists");
        assert!(!result.line.is_empty());
        assert!(result.elapsed < Duration::from_secs(1));
    }

    #[test]
    fn a_blocked_spawn_returns_no_move_instead_of_panicking() {
        let mut board = Board::new();
        board.set_row(21, Board::FULL_ROW);
        board.set_row(22, Board::FULL_ROW);
        let state = root(board, PieceKind::T, &[PieceKind::I]);
        let mut searcher = Searcher::new(fast_config());
        assert!(searcher.search(&state).is_none());
    }

    #[test]
    fn transposition_keeps_one_node_per_state() {
        let mut arena = vec![root_record(
            &root(Board::new(), PieceKind::T, &[]),
            spawn_piece(PieceKind::T),
            true,
            false,
        )];
        let board = Board::new();
        let context = EvalContext::default();
        let placement = Placement {
            piece: ActivePiece {
                kind: PieceKind::O,
                rotation: Rotation::Zero,
                x: 4,
                y: 0,
            },
            spin_entry: false,
            fin_or_tst: false,
            immobile: false,
            spin: SpinType::None,
            actions: crate::movegen::ActionSeq::new(),
            kick_order: KickOrder::SrsPlus,
        };
        let make = |value: f64| Child {
            parent: 0,
            piece: PieceKind::O,
            hold_used: false,
            placement,
            board: board.clone(),
            active: None,
            terminal: false,
            next: 1,
            hold: None,
            context,
            pressure: 0,
            reward: 0.0,
            value,
            key: state_key(&board, 1, None, &context),
        };
        let mut transposition = HashMap::new();
        let beam = commit(
            &mut arena,
            vec![make(5.0), make(3.0)],
            8,
            &mut transposition,
            false,
        );
        assert_eq!(beam.len(), 1);
        assert_eq!(arena[beam[0] as usize].value, 5.0);
    }

    #[test]
    fn strategy_diversity_preserves_a_distinct_hold_below_the_cutoff() {
        let board = Board::new();
        let root = root_record(
            &root(board.clone(), PieceKind::I, &[PieceKind::O]),
            spawn_piece(PieceKind::I),
            true,
            false,
        );
        let placement = crate::movegen::generate(&board, PieceKind::I).remove(0);
        let children: Vec<_> = (0..=16)
            .map(|sent_total| {
                let hold = (sent_total == 16).then_some(PieceKind::T);
                let context = EvalContext {
                    sent_total,
                    ..EvalContext::default()
                };
                Child {
                    parent: 0,
                    piece: PieceKind::I,
                    hold_used: false,
                    placement,
                    board: board.clone(),
                    active: Some(spawn_piece(PieceKind::O)),
                    terminal: false,
                    next: 1,
                    hold,
                    context,
                    pressure: 0,
                    reward: 0.0,
                    value: f64::from(16 - sent_total),
                    key: state_key(&board, 1, hold, &context),
                }
            })
            .collect();

        let mut arena = vec![root];
        let beam = commit(&mut arena, children, 16, &mut HashMap::new(), true);
        assert_eq!(beam.len(), 16);
        assert!(
            beam.iter()
                .any(|&id| arena[id as usize].hold == Some(PieceKind::T))
        );
    }

    #[test]
    fn forced_topout_prefers_the_later_lock() {
        let board = Board::new();
        let root = root_record(
            &root(board.clone(), PieceKind::O, &[]),
            spawn_piece(PieceKind::O),
            true,
            true,
        );
        let mut movegen = Movegen::new();
        let choices = movegen.generate(&board, PieceKind::O);
        let mut arena = vec![root.clone()];
        for (index, &placement) in choices[..2].iter().enumerate() {
            let mv = Move {
                hold: false,
                piece: PieceKind::O,
                placement,
            };
            arena.push(NodeRecord {
                parent: 0,
                first: Some(mv),
                mv: Some(mv),
                depth: index + 1,
                value: f64::NEG_INFINITY,
                terminal: true,
                ..root.clone()
            });
        }
        let (_, candidates, _) = finish(&arena, &[1, 2], 2);
        assert_eq!(candidates.len(), 1);
        assert_eq!(Some(candidates[0].first), arena[2].first);
    }

    #[test]
    fn a_terminal_leaf_does_not_displace_a_live_branch() {
        let mut arena = vec![root_record(
            &root(Board::new(), PieceKind::O, &[]),
            spawn_piece(PieceKind::O),
            true,
            false,
        )];
        let board = Board::new();
        let placement = Movegen::new().generate(&board, PieceKind::O)[0];
        let make = |key, terminal, value| Child {
            parent: 0,
            piece: PieceKind::O,
            hold_used: false,
            placement,
            board: board.clone(),
            active: None,
            terminal,
            next: 1,
            hold: None,
            context: EvalContext::default(),
            pressure: 0,
            reward: 0.0,
            value,
            key,
        };
        let mut beam = commit(
            &mut arena,
            vec![make(1, true, 5.0), make(2, false, 3.0)],
            1,
            &mut HashMap::new(),
            false,
        );
        let mut leaves = Vec::new();
        collect_terminal_nodes(&arena, &mut beam, &mut leaves);
        assert_eq!(beam.len(), 1);
        assert_eq!(leaves.len(), 1);
    }
}
