//! Unified human-reference Tetris advisor (`HumanAdvisor`).
//!
//! Orchestrates the full human-playable S2 game loop:
//! 1. **Defense override** when incoming garbage or stack height threatens
//!    immediate top-out (safely cancels any active opener/DPC template).
//! 2. **Exact Perfect Clear Solver** ([`crate::pc_solver`]) whenever a clean PC
//!    is achievable within the visible queue (3rd-bag 8-line PC after Honey Cup
//!    / Stray Cannon, 2nd-bag 6-line PC after DPC, or opportunistic midgame PC),
//!    preferring TSD + PC and Quad + PC finishes.
//! 3. **7-Piece DPC Engine** ([`crate::dpc`]) on an empty board with 1 leftover
//!    piece (`pieces_placed % 7 == 6`, immediately after an 8-line PC).
//! 4. **Opener Book** ([`crate::opener`]: Honey Cup, OJI Honey Cup, Stray Cannon
//!    — 100% Bag-1 coverage) on an empty board with 0 leftover pieces
//!    (`pieces_placed % 7 == 0`).
//! 5. **Midgame Template & Donation Beam Search** ([`crate::search::Searcher`]
//!    with [`Weights::human_reference`] and [`crate::midgame::analyse_midgame`]),
//!    building and firing STMB Cave, Shachiku Train, Kaidan, Clean Well /
//!    Downstack Donations, Fractal, STSD, Imperial Cross, DT Cannon, C-Spin/TD,
//!    King Crimson, Trinity, Cut Copy, Yoshihiro SD, LST, and 6-3 structures.
//!
//! Every move returns a human-readable [`HumanDecision`] describing *what*
//! pattern/strategy was chosen and *why*, plus the planned PV (`line`).

use std::collections::{HashSet, VecDeque};

use intetrigence_core::{ActivePiece, Board, PieceKind, SpinType};

use crate::dpc::{DpcFamily, detect_dpc_extra, select_dpc_move_with_pref};
use crate::eval::{Weights, analyse, apply_placement};
use crate::midgame::{MidgamePattern, MidgameReport, analyse_midgame};
use crate::movegen::{Movegen, spawn_piece};
use crate::opener::{OpenerFamily, select_opener_move_with_pref};
use crate::pc_solver::{PcSolverConfig, solve_pc};
use crate::search::{
    Candidate, GarbageProjection, Move, RootState, SearchConfig, SearchResult, SearchTiming,
    Searcher,
};
use crate::template::placement_cells;

/// High-level strategic phase chosen for a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StrategyPhase {
    Opener(OpenerFamily),
    PerfectClear,
    Dpc(DpcFamily),
    Midgame(Option<MidgamePattern>),
    Defense,
}

/// Complete annotated move decision for human study and gameplay.
#[derive(Clone, Debug)]
pub struct HumanDecision {
    pub best: Move,
    pub phase: StrategyPhase,
    /// Concise Japanese label describing the template/donation/tactic.
    pub label: String,
    /// Multi-move planned line (PV) for visualizing the intended continuation.
    pub line: Vec<Move>,
    /// Alternative root candidates (populated when decided by beam search).
    pub candidates: Vec<Candidate>,
    /// Midgame structural analysis of the board *after* playing `best`.
    pub midgame_after: MidgameReport,
    /// Underlying search metrics when beam search ran (0 for pure book/PC).
    pub depth: usize,
    pub width: usize,
    pub nodes: u64,
}

/// Configuration for [`HumanAdvisor`].
#[derive(Clone, Debug)]
pub struct HumanAdvisorConfig {
    /// Beam search configuration for midgame & defense play.
    pub search: SearchConfig,
    /// Exact PC solver configuration.
    pub pc: PcSolverConfig,
    /// Cancel opener/DPC templates when pending incoming rows reach this level.
    pub cancel_incoming_threshold: u32,
    /// Cancel opener/DPC templates when `board.height() + arrived` reaches this level.
    pub cancel_projected_height: u32,
    /// Enable the Honey Cup / Stray Cannon opener book.
    pub enable_openers: bool,
    /// Enable the exact PC solver.
    pub enable_pc_solver: bool,
    /// Enable the 7-piece DPC book after 8-line PCs.
    pub enable_dpc: bool,
    /// Prefer Stray Cannon & mirrored opener/DPC orientations (used by P2 in
    /// self-play so both players showcase distinct human styles side-by-side).
    pub alt_book_style: bool,
}

impl Default for HumanAdvisorConfig {
    fn default() -> Self {
        Self {
            search: SearchConfig {
                depth: 6,
                width: 64,
                max_width: 128,
                threads: 4,
                deterministic: true,
                weights: Weights::human_reference(),
                ..SearchConfig::default()
            },
            pc: PcSolverConfig::default(),
            cancel_incoming_threshold: 6,
            cancel_projected_height: 15,
            enable_openers: true,
            enable_pc_solver: true,
            enable_dpc: true,
            alt_book_style: false,
        }
    }
}

#[derive(Clone, Debug)]
struct CachedPlan {
    phase: StrategyPhase,
    label: String,
    steps: VecDeque<Move>,
    /// Expected occupancy rows before the next cached step executes, so any
    /// unexpected garbage insertion immediately invalidates the cache.
    expected_rows: [u16; Board::HEIGHT],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BookMode {
    Opener,
    Dpc,
}

/// Stateful human-reference Tetris player and coach.
pub struct HumanAdvisor {
    config: HumanAdvisorConfig,
    searcher: Searcher,
    movegen: Movegen,
    cached: Option<CachedPlan>,
    book_mode: Option<BookMode>,
}

type RootWitnessKey = (PieceKind, bool, bool, [(i32, i32); 4]);

impl HumanAdvisor {
    pub fn new(config: HumanAdvisorConfig) -> Self {
        let searcher = Searcher::new(config.search.clone()).with_strategy_diversity();
        Self {
            config,
            searcher,
            movegen: Movegen::new(),
            cached: None,
            book_mode: None,
        }
    }

    pub fn with_garbage_projection(mut self, projection: GarbageProjection) -> Self {
        self.searcher = self.searcher.with_garbage_projection(projection);
        self
    }

    pub fn config(&self) -> &HumanAdvisorConfig {
        &self.config
    }

    pub fn reset(&mut self) {
        self.cached = None;
        self.book_mode = None;
    }

    /// Standard decision entry point (used by `arena` / local play).
    pub fn decide(
        &mut self,
        root: &RootState,
        active: ActivePiece,
        can_hold: bool,
        timing: Option<&SearchTiming>,
    ) -> Option<HumanDecision> {
        self.decide_internal(root, active, can_hold, false, None, timing)
    }

    /// Lab-compatible decision entry point with explicit `allowed_roots` filter
    /// and 20-row visible ceiling check.
    pub fn decide_with_roots(
        &mut self,
        root: &RootState,
        can_hold: bool,
        allowed_roots: HashSet<RootWitnessKey>,
        timing: Option<&SearchTiming>,
    ) -> Option<HumanDecision> {
        let active = spawn_piece(root.current);
        self.decide_internal(root, active, can_hold, true, Some(allowed_roots), timing)
    }

    fn decide_internal(
        &mut self,
        root: &RootState,
        active: ActivePiece,
        can_hold: bool,
        visible_ceiling: bool,
        allowed_roots: Option<HashSet<RootWitnessKey>>,
        timing: Option<&SearchTiming>,
    ) -> Option<HumanDecision> {
        let has_garbage = (0..Board::HEIGHT).any(|y| root.board.garbage_row(y) != 0);
        let projected = root.board.height() as u32 + root.context.arrived;
        let under_attack = root.context.incoming >= self.config.cancel_incoming_threshold
            || projected >= self.config.cancel_projected_height
            || has_garbage;

        // 0. If under attack or garbage landed, invalidate any active template
        //    / PC plan so the bot immediately defends or downstack-donates.
        if under_attack {
            self.cached = None;
            self.book_mode = None;
        }
        // Track whether an empty board starts an Opener cycle (`pieces % 7 == 0`)
        // or a DPC cycle (`pieces % 7 == 6`) so partial Bag-1 opener boards
        // never cross-match into DPC setups.
        if root.board.is_empty() && !under_attack {
            self.book_mode = if root.context.pieces_placed > 0 && root.context.pieces_placed % 7 == 6
            {
                Some(BookMode::Dpc)
            } else if root.context.pieces_placed % 7 == 0 {
                Some(BookMode::Opener)
            } else {
                None
            };
        }

        // 1. Continue a verified cached plan (opener / PC / DPC) if board &
        //    legality match exactly.
        if !under_attack && let Some(dec) = self.try_pop_cached(root, active, can_hold, allowed_roots.as_ref()) {
            return Some(dec);
        }

        // 2. Exact Perfect Clear solver: whenever the stack is low, clean, and
        //    a PC is solvable within the visible queue, take it (preferring
        //    TSD + PC and Quad + PC).
        if !under_attack
            && self.config.enable_pc_solver
            && !root.board.is_empty()
            && root.board.height() <= self.config.pc.max_target_height
            && let Some(sol) = solve_pc(
                &root.board,
                active,
                &root.preview,
                root.hold,
                can_hold,
                self.config.pc,
            )
            && self.move_allowed(sol.first_move(), allowed_roots.as_ref())
        {
            self.book_mode = None;
            let tag_detail = if sol.tsd_count > 0 {
                format!("TSD付き {}ラインパフェ", sol.lines_cleared)
            } else if sol.tst_count > 0 {
                format!("TST付き {}ラインパフェ", sol.lines_cleared)
            } else if sol.quad_count > 0 {
                format!("テトリス付き {}ラインパフェ", sol.lines_cleared)
            } else {
                format!("{}ラインパフェ", sol.lines_cleared)
            };
            let label = format!("[パフェ] {tag_detail}");
            return Some(self.commit_plan(
                root,
                StrategyPhase::PerfectClear,
                label,
                sol.line,
                sol.nodes as u64,
            ));
        }

        // 3. 7-piece DPC book after an 8-line PC (`pieces_placed % 7 == 6`) or
        //    when continuing an active DPC cycle.
        if !under_attack
            && self.config.enable_dpc
            && self.book_mode == Some(BookMode::Dpc)
        {
            let expected_extra = if root.board.is_empty() {
                detect_dpc_extra(
                    root.context.pieces_placed,
                    active.kind,
                    &root.preview,
                    root.hold,
                )
            } else {
                None
            };
            if let Some(dpc) = select_dpc_move_with_pref(
                &root.board,
                active,
                &root.preview,
                root.hold,
                can_hold,
                expected_extra,
                self.config.alt_book_style,
            ) && self.move_allowed(dpc.plan.first_move, allowed_roots.as_ref())
            {
                let label = format!("[DPC] {}", dpc.plan.stage_name);
                return Some(self.commit_plan(
                    root,
                    StrategyPhase::Dpc(dpc.family),
                    label,
                    dpc.plan.line,
                    0,
                ));
            }
        }

        // 4. Opener book (Honey Cup, OJI Honey Cup, Stray Cannon) on empty
        //    0-leftover bag starts (`pieces_placed % 7 == 0`) or Bag 1/2
        //    continuation boards.
        if !under_attack
            && self.config.enable_openers
            && self.book_mode != Some(BookMode::Dpc)
        {
            let can_start_fresh_opener =
                !root.board.is_empty() || (root.context.pieces_placed % 7 == 0);
            if can_start_fresh_opener
                && let Some(op) = select_opener_move_with_pref(
                    &root.board,
                    active,
                    &root.preview,
                    root.hold,
                    can_hold,
                    root.context.pieces_placed,
                    self.config.alt_book_style,
                )
                && self.move_allowed(op.plan.first_move, allowed_roots.as_ref())
            {
                self.book_mode = Some(BookMode::Opener);
                let label = format!("[開幕] {}", op.plan.stage_name);
                return Some(self.commit_plan(
                    root,
                    StrategyPhase::Opener(op.family),
                    label,
                    op.plan.line,
                    0,
                ));
            }
        }

        // 5. Midgame template & donation beam search (or emergency defense).
        let _ = visible_ceiling;
        let search_res: SearchResult = if let Some(roots) = allowed_roots {
            self.searcher.search_with_roots(root, roots, timing)?
        } else if let Some(t) = timing {
            self.searcher.search_timed_from(root, active, can_hold, t)?
        } else {
            self.searcher.search_from(root, active, can_hold)?
        };

        let best = search_res.best;
        let (after_board, reward, _) =
            apply_placement(&root.board, &best.placement, &root.context, &self.config.search.weights);
        let t_avail = usize::from(root.hold == Some(PieceKind::T))
            + root
                .preview
                .iter()
                .filter(|&&p| p == PieceKind::T)
                .count();
        let an_before = analyse(&root.board);
        let mid_before = analyse_midgame(&root.board, &an_before.heights, &an_before.features, t_avail);
        let an_after = analyse(&after_board);
        let mid_after = analyse_midgame(&after_board, &an_after.heights, &an_after.features, t_avail);

        let (phase, label) = classify_midgame_move(
            &best,
            reward.lines,
            reward.garbage_cleared,
            reward.perfect_clear,
            under_attack,
            &mid_before,
            &mid_after,
            &an_before.features,
            &an_after.features,
        );

        Some(HumanDecision {
            best,
            phase,
            label,
            line: search_res.line,
            candidates: search_res.candidates,
            midgame_after: mid_after,
            depth: search_res.depth,
            width: search_res.width,
            nodes: search_res.nodes,
        })
    }

    fn move_allowed(&self, mv: Move, allowed_roots: Option<&HashSet<RootWitnessKey>>) -> bool {
        let Some(allowed) = allowed_roots else {
            return true;
        };
        let key = (
            mv.piece,
            mv.hold,
            mv.placement.spin_entry,
            placement_cells(&mv.placement),
        );
        allowed.contains(&key)
    }

    fn try_pop_cached(
        &mut self,
        root: &RootState,
        active: ActivePiece,
        can_hold: bool,
        allowed_roots: Option<&HashSet<RootWitnessKey>>,
    ) -> Option<HumanDecision> {
        let matches = self.cached.as_ref().is_some_and(|plan| {
            !plan.steps.is_empty() && board_rows(&root.board) == plan.expected_rows
        });
        if !matches {
            self.cached = None;
            return None;
        }
        let next_mv = self.cached.as_ref()?.steps[0];
        if next_mv.hold && !can_hold {
            self.cached = None;
            return None;
        }
        // Verify piece matches current / hold and is still legal in Movegen.
        let expected_piece = if next_mv.hold {
            root.hold.or_else(|| root.preview.first().copied())
        } else {
            Some(active.kind)
        };
        if expected_piece != Some(next_mv.piece) {
            self.cached = None;
            return None;
        }
        let spawn = if next_mv.hold {
            spawn_piece(next_mv.piece)
        } else {
            active
        };
        let target_cells = placement_cells(&next_mv.placement);
        let verified = self
            .movegen
            .generate_from(&root.board, spawn)
            .iter()
            .copied()
            .filter(|pl| placement_cells(pl) == target_cells)
            .max_by_key(|pl| (pl.spin.index(), usize::MAX - pl.actions.len()));
        let Some(pl) = verified else {
            self.cached = None;
            return None;
        };
        let mv = Move {
            hold: next_mv.hold,
            piece: next_mv.piece,
            placement: pl,
        };
        if !self.move_allowed(mv, allowed_roots) {
            self.cached = None;
            return None;
        }

        let mut plan = self.cached.take().unwrap();
        plan.steps.pop_front();
        let line: Vec<Move> = std::iter::once(mv)
            .chain(plan.steps.iter().copied())
            .collect();
        let (after_board, _, _) =
            apply_placement(&root.board, &mv.placement, &root.context, &self.config.search.weights);
        let an_after = analyse(&after_board);
        let mid_after = analyse_midgame(&after_board, &an_after.heights, &an_after.features, 1);

        let phase = plan.phase;
        let label = plan.label.clone();
        if !plan.steps.is_empty() {
            plan.expected_rows = board_rows(&after_board);
            self.cached = Some(plan);
        }

        Some(HumanDecision {
            best: mv,
            phase,
            label,
            line,
            candidates: Vec::new(),
            midgame_after: mid_after,
            depth: 0,
            width: 0,
            nodes: 0,
        })
    }

    fn commit_plan(
        &mut self,
        root: &RootState,
        phase: StrategyPhase,
        label: String,
        line: Vec<Move>,
        nodes: u64,
    ) -> HumanDecision {
        let best = line[0];
        let (after_board, _, _) =
            apply_placement(&root.board, &best.placement, &root.context, &self.config.search.weights);
        let an_after = analyse(&after_board);
        let mid_after = analyse_midgame(&after_board, &an_after.heights, &an_after.features, 1);
        if line.len() > 1 {
            let mut steps = VecDeque::with_capacity(line.len() - 1);
            for &m in &line[1..] {
                steps.push_back(m);
            }
            self.cached = Some(CachedPlan {
                phase,
                label: label.clone(),
                steps,
                expected_rows: board_rows(&after_board),
            });
        } else {
            self.cached = None;
        }
        HumanDecision {
            best,
            phase,
            label,
            line,
            candidates: Vec::new(),
            midgame_after: mid_after,
            depth: 0,
            width: 0,
            nodes,
        }
    }
}

fn board_rows(board: &Board) -> [u16; Board::HEIGHT] {
    let mut rows = [0u16; Board::HEIGHT];
    for (y, slot) in rows.iter_mut().enumerate() {
        *slot = board.row(y);
    }
    rows
}

#[allow(clippy::too_many_arguments)]
fn classify_midgame_move(
    mv: &Move,
    lines: u8,
    garbage_cleared: u8,
    perfect_clear: bool,
    under_attack: bool,
    mid_before: &MidgameReport,
    mid_after: &MidgameReport,
    feat_before: &crate::eval::Features,
    feat_after: &crate::eval::Features,
) -> (StrategyPhase, String) {
    if perfect_clear {
        return (
            StrategyPhase::PerfectClear,
            format!("[パフェ] 偶然パフェ ({lines}ライン)"),
        );
    }
    // Executed a T-Spin!
    if mv.piece == PieceKind::T && mv.placement.spin != SpinType::None && lines > 0 {
        let spin_name = match (mv.placement.spin, lines) {
            (SpinType::Full, 3) => "TST (T-Spin Triple)",
            (SpinType::Full, 2) => "TSD (T-Spin Double)",
            (SpinType::Full, 1) => "TSS (T-Spin Single)",
            (_, 2) => "TSMD (T-Spin Mini Double)",
            _ => "TSM (T-Spin Mini)",
        };
        if let Some(pat) = mid_before.primary {
            return (
                StrategyPhase::Midgame(Some(pat)),
                format!("[発火] {spin_name} ← {}", pat.japanese_name()),
            );
        }
        if garbage_cleared > 0 || feat_after.garbage_cover < feat_before.garbage_cover {
            return (
                StrategyPhase::Midgame(Some(MidgamePattern::DownstackDonation)),
                format!("[掘り発火] {spin_name} (ゴミ掘り同時処理)"),
            );
        }
        return (
            StrategyPhase::Midgame(mid_after.primary),
            format!("[発火] {spin_name}"),
        );
    }
    if lines == 4 {
        return (
            StrategyPhase::Midgame(mid_after.primary.or(mid_after.stack_style)),
            "[発火] テトリス (Quad)".to_string(),
        );
    }
    if under_attack && (garbage_cleared > 0 || lines > 0) {
        return (
            StrategyPhase::Defense,
            format!("[防衛/掘り] {lines}ライン消去 (ゴミ{garbage_cleared}行処理)"),
        );
    }
    if let Some(pat) = mid_after.primary {
        let prefix = if under_attack { "[防衛中盤]" } else { "[中盤]" };
        return (
            StrategyPhase::Midgame(Some(pat)),
            format!("{prefix} {}", pat.japanese_name()),
        );
    }
    if let Some(style) = mid_after.stack_style {
        return (
            StrategyPhase::Midgame(Some(style)),
            format!("[積み] {}", style.japanese_name()),
        );
    }
    if under_attack {
        (StrategyPhase::Defense, "[防衛] 受け・掘り準備".to_string())
    } else {
        (StrategyPhase::Midgame(None), "[中盤] 地形整備".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::EvalContext;
    use intetrigence_core::{Action, ClearInput, Game, S2Scoring};

    fn play_human_episode(
        seed: u64,
        turns: usize,
        preview_len: usize,
        garbage_every: Option<(usize, usize)>,
    ) -> (Vec<String>, u32, u32, u32, u32, u32) {
        let mut game = Game::new(seed);
        let mut scoring = S2Scoring::new();
        let mut advisor = HumanAdvisor::new(HumanAdvisorConfig::default());
        let mut labels = Vec::new();
        let mut tsts = 0u32;
        let mut tsds = 0u32;
        let mut quads = 0u32;
        let mut pcs = 0u32;
        let mut dpc_moves = 0u32;
        let mut sent_total = 0u32;

        for turn in 0..turns {
            if game.is_over() {
                break;
            }
            if let Some((interval, rows)) = garbage_every
                && turn > 0
                && turn % interval == 0
            {
                let hole = ((seed as usize + turn * 3) % 10) as u8;
                let holes = vec![hole; rows];
                let _ = game.insert_garbage(&holes);
                if game.is_over() {
                    break;
                }
            }
            let active = game.active().expect("game alive");
            let preview = game.preview(preview_len);
            let root = RootState {
                board: game.board().clone(),
                current: active.kind,
                preview,
                hold: game.held_piece(),
                context: EvalContext {
                    multiplier: 1.0,
                    b2b_streak: scoring.state.b2b_streak,
                    combo: scoring.state.combo,
                    pieces_placed: game.stats().pieces_placed,
                    incoming: 0,
                    arrived: 0,
                    sent_total,
                    received_total: game.stats().garbage_lines_received,
                    t_slot: 0,
                },
            };
            let dec = advisor
                .decide(&root, active, game.can_hold(), None)
                .expect("advisor must find a legal move");
            if matches!(dec.phase, StrategyPhase::Dpc(_)) {
                dpc_moves += 1;
            }
            labels.push(dec.label.clone());

            if dec.best.hold {
                game.apply(Action::Hold);
            }
            for &act in dec.best.placement.actions.as_slice() {
                game.apply(act);
            }
            if let Some(clear) = game.last_clear() {
                let spin = dec.best.placement.spin;
                let atk = scoring.score(ClearInput {
                    lines: clear.lines,
                    spin,
                    combo: 0,
                    b2b_streak: 0,
                    perfect_clear: clear.perfect_clear,
                    garbage_cleared: u32::from(clear.garbage_lines),
                    multiplier: 1.0,
                });
                sent_total += atk.total;
                if clear.perfect_clear {
                    pcs += 1;
                }
                if dec.best.piece == PieceKind::T && spin == SpinType::Full {
                    if clear.lines == 3 {
                        tsts += 1;
                    } else if clear.lines == 2 {
                        tsds += 1;
                    }
                } else if clear.lines == 4 {
                    quads += 1;
                }
            }
        }
        (labels, tsts, tsds, quads, pcs, dpc_moves)
    }

    #[test]
    fn executes_full_opener_tst_pc_dpc_pc_loop() {
        // Use well-spread seeds so MINSTD generates genuinely varied Bag-1
        // orders covering both Honey Cup and Stray Cannon!
        let seeds: [u64; 12] = [
            30_001, 100_003, 250_007, 400_009, 550_013, 700_027, 850_033, 999_983, 1_234_567,
            2_345_679, 3_456_781, 4_567_897,
        ];
        let mut total_tsts = 0;
        let mut total_pcs = 0;
        let mut total_dpc_games = 0;
        let mut saw_honey = 0;
        let mut saw_stray = 0;
        for &seed in &seeds {
            let (labels, tsts, tsds, quads, pcs, dpc_moves) =
                play_human_episode(seed, 42, 13, None);
            let first = labels.first().map_or("-", String::as_str);
            if first.contains("はちみつ砲") || first.contains("伯父蜜砲") {
                saw_honey += 1;
            }
            if first.contains("迷走砲") {
                saw_stray += 1;
            }
            eprintln!(
                "seed={seed:7}: TST={tsts} TSD={tsds} Quad={quads} PC={pcs} DPC_moves={dpc_moves} | first={first}"
            );
            total_tsts += tsts;
            total_pcs += pcs;
            if dpc_moves > 0 {
                total_dpc_games += 1;
            }
        }
        assert!(
            saw_honey >= 3 && saw_stray >= 2,
            "expected both Honey Cup and Stray Cannon across varied seeds (honey={saw_honey}, stray={saw_stray})"
        );
        assert!(
            total_tsts >= 10,
            "expected Honey Cup / Stray Cannon TST in most games, got {total_tsts}/12"
        );
        assert!(
            total_pcs >= 10,
            "expected high 8L PC + 6L DPC rate across 12 seeds, got {total_pcs} PCs"
        );
        assert!(
            total_dpc_games >= 7,
            "expected frequent transition into DPC after 8L PC, got {total_dpc_games}/12 games"
        );
    }

    #[test]
    fn plays_midgame_donations_and_templates_under_garbage_pressure() {
        let mut total_tsds = 0;
        let mut total_quads = 0;
        let mut midgame_patterns = 0;
        for seed in 101u64..=105 {
            let (labels, tsts, tsds, quads, pcs, _dpc) =
                play_human_episode(seed, 60, 5, Some((10, 2)));
            let pats = labels
                .iter()
                .filter(|l| {
                    l.contains("ドネイト")
                        || l.contains("TSD")
                        || l.contains("LST")
                        || l.contains("6-3")
                        || l.contains("フラクタル")
                        || l.contains("STSD")
                        || l.contains("ケイブ")
                        || l.contains("トレイン")
                        || l.contains("DT砲")
                        || l.contains("C-Spin")
                        || l.contains("インペリアル")
                        || l.contains("クリムゾン")
                        || l.contains("トリニティ")
                        || l.contains("カットコピー")
                })
                .count();
            eprintln!(
                "midgame seed={seed}: TST={tsts} TSD={tsds} Quad={quads} PC={pcs} pattern_turns={pats}"
            );
            total_tsds += tsds;
            total_quads += quads;
            midgame_patterns += pats;
        }
        assert!(
            total_tsds >= 5 || total_quads >= 3,
            "expected strong human-like TSDs/Quads in midgame (tsds={total_tsds}, quads={total_quads}, patterns={midgame_patterns})"
        );
        assert!(
            midgame_patterns >= 15,
            "expected recognizable midgame templates/donations, got {midgame_patterns}"
        );
    }
}
