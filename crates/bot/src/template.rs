//! Declarative Tetris template representation and exact `Movegen`-verified planner.
//!
//! Every template piece is specified by its exact board cells `(x, y)` (row 0 at
//! the bottom). Rather than assuming a piece can be placed from a hand-coded
//! dependency table, [`plan_stage`] searches over the real [`Movegen`] output so
//! every returned move is guaranteed reachable under SRS+/180° kicks and passes
//! the core engine's exact spin and line-clear checks.

use std::collections::HashSet;

use intetrigence_core::{ActivePiece, Board, PieceKind, SpinType};

use crate::movegen::{Movegen, Placement, spawn_piece};
use crate::search::Move;

/// Canonical 4-cell footprint of a placed tetromino (sorted `(x, y)` pairs).
pub type CellSet = [(i32, i32); 4];

/// Normalizes a 4-cell coordinate array into ascending `(x, y)` order.
pub const fn sorted_cells(mut cells: CellSet) -> CellSet {
    let mut i = 0;
    while i < 4 {
        let mut j = i + 1;
        while j < 4 {
            let (ax, ay) = cells[i];
            let (bx, by) = cells[j];
            if bx < ax || (bx == ax && by < ay) {
                cells.swap(i, j);
            }
            j += 1;
        }
        i += 1;
    }
    cells
}

/// Mirrors a piece kind horizontally (`L <-> J`, `S <-> Z`).
pub const fn mirror_piece(kind: PieceKind) -> PieceKind {
    match kind {
        PieceKind::L => PieceKind::J,
        PieceKind::J => PieceKind::L,
        PieceKind::S => PieceKind::Z,
        PieceKind::Z => PieceKind::S,
        other => other,
    }
}

/// Mirrors a 4-cell footprint across the 10-column board (`x -> 9 - x`).
pub const fn mirror_cells(cells: CellSet) -> CellSet {
    sorted_cells([
        (9 - cells[0].0, cells[0].1),
        (9 - cells[1].0, cells[1].1),
        (9 - cells[2].0, cells[2].1),
        (9 - cells[3].0, cells[3].1),
    ])
}

/// Mirrors a board horizontally (ignoring garbage bits, which are symmetric in
/// templates).
pub fn mirror_board(board: &Board) -> Board {
    let mut out = Board::new();
    for y in 0..Board::HEIGHT {
        let row = board.row(y);
        if row == 0 {
            continue;
        }
        let mut mirrored = 0u16;
        for x in 0..Board::WIDTH {
            if row & (1u16 << x) != 0 {
                mirrored |= 1u16 << (Board::WIDTH - 1 - x);
            }
        }
        out.set_row(y, mirrored);
    }
    out
}

/// Returns the sorted board cells occupied by `placement`.
pub fn placement_cells(placement: &Placement) -> CellSet {
    let mut out = [(0i32, 0i32); 4];
    for (slot, &(cx, cy)) in out
        .iter_mut()
        .zip(placement.piece.kind.cells(placement.piece.rotation).iter())
    {
        *slot = (placement.piece.x + cx, placement.piece.y + cy);
    }
    sorted_cells(out)
}

/// Converts a slice of `(x, y)` coordinates into a `Board`.
pub fn board_from_cells(cells: &[(i32, i32)]) -> Board {
    let mut board = Board::new();
    for &(x, y) in cells {
        if (0..Board::WIDTH as i32).contains(&x) && (0..Board::HEIGHT as i32).contains(&y) {
            board.set_cell(x as usize, y as usize, intetrigence_core::Cell::Block);
        }
    }
    board
}

/// One target piece placement inside a template stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PieceGoal {
    pub kind: PieceKind,
    pub cells: CellSet,
    /// When `Some`, the placement must produce at least this spin level
    /// (`Mini` accepts `Mini` or `Full`; `Full` requires `Full`).
    pub min_spin: Option<SpinType>,
    /// Minimum lines cleared by this placement (e.g. `3` for TST, `2` for TSD).
    pub min_lines: u8,
    /// Optional exact line clear count required when placing this piece.
    pub exact_lines: Option<u8>,
}

impl PieceGoal {
    pub const fn new(kind: PieceKind, cells: CellSet) -> Self {
        Self {
            kind,
            cells: sorted_cells(cells),
            min_spin: None,
            min_lines: 0,
            exact_lines: None,
        }
    }

    pub const fn with_full_spin(mut self, min_lines: u8) -> Self {
        self.min_spin = Some(SpinType::Full);
        self.min_lines = min_lines;
        self
    }

    pub const fn with_any_spin(mut self, min_lines: u8) -> Self {
        self.min_spin = Some(SpinType::Mini);
        self.min_lines = min_lines;
        self
    }

    pub const fn with_exact_lines(mut self, lines: u8) -> Self {
        self.exact_lines = Some(lines);
        self
    }

    pub const fn mirrored(self) -> Self {
        Self {
            kind: mirror_piece(self.kind),
            cells: mirror_cells(self.cells),
            min_spin: self.min_spin,
            min_lines: self.min_lines,
            exact_lines: self.exact_lines,
        }
    }

    /// Shifts this goal down when full rows `cleared_mask` (bit `y` = row `y`
    /// was cleared) disappear from the board. Returns `None` if any cell of
    /// this goal lay inside a cleared row.
    pub fn shift_after_clear(self, cleared_mask: u64) -> Option<Self> {
        if cleared_mask == 0 {
            return Some(self);
        }
        let mut shifted = [(0i32, 0i32); 4];
        for (slot, &(x, y)) in shifted.iter_mut().zip(self.cells.iter()) {
            if (0..64).contains(&y) && (cleared_mask & (1u64 << y)) != 0 {
                return None;
            }
            let below = if y <= 0 {
                0
            } else {
                (cleared_mask & ((1u64 << y) - 1)).count_ones() as i32
            };
            *slot = (x, y - below);
        }
        Some(Self {
            cells: sorted_cells(shifted),
            ..self
        })
    }

    /// Checks whether `placement` satisfies this goal's cells, spin, and line
    /// requirements on `board`, returning the resulting board and cleared-row
    /// bitmask if satisfied.
    pub fn match_placement(
        &self,
        board: &Board,
        placement: &Placement,
    ) -> Option<(Board, u64, u8)> {
        if placement.piece.kind != self.kind {
            return None;
        }
        if placement_cells(placement) != self.cells {
            return None;
        }
        if let Some(min_spin) = self.min_spin {
            let ok = match min_spin {
                SpinType::None => true,
                SpinType::Mini => placement.spin != SpinType::None,
                SpinType::Full => placement.spin == SpinType::Full,
            };
            if !ok {
                return None;
            }
        }
        let mut next = board.clone();
        next.place(
            placement.piece.kind,
            placement.piece.rotation,
            placement.piece.x,
            placement.piece.y,
        )
        .ok()?;
        let mut cleared_mask = 0u64;
        for y in 0..Board::HEIGHT.min(64) {
            if next.row(y) == Board::FULL_ROW {
                cleared_mask |= 1u64 << y;
            }
        }
        let clear = next.clear_lines();
        if clear.lines < self.min_lines {
            return None;
        }
        if let Some(exact) = self.exact_lines
            && clear.lines != exact
        {
            return None;
        }
        Some((next, cleared_mask, clear.lines))
    }
}

/// One sequential phase inside a [`TemplateStage`].
///
/// Most setups have a single phase where pieces can be placed in any legal
/// order. Setups with an intermediate line clear before a final T-Spin (such as
/// MKO SPC or OSZ Ball DPC) split cleanly into two phases: phase 0 places the
/// body (triggering the intermediate clear) and phase 1 places the follow-up T.
#[derive(Clone, Debug)]
pub struct TemplatePhase {
    pub goals: Vec<PieceGoal>,
    /// If set, this piece must remain unplaced (kept in hold) when the phase
    /// finishes (e.g. Stray Cannon Bag 1 holds `Z` or `S`).
    pub keep_in_hold: Option<PieceKind>,
}

impl TemplatePhase {
    pub fn new(goals: Vec<PieceGoal>) -> Self {
        Self {
            goals,
            keep_in_hold: None,
        }
    }

    pub fn with_hold(mut self, piece: PieceKind) -> Self {
        self.keep_in_hold = Some(piece);
        self
    }

    pub fn mirrored(&self) -> Self {
        Self {
            goals: self.goals.iter().map(|g| g.mirrored()).collect(),
            keep_in_hold: self.keep_in_hold.map(mirror_piece),
        }
    }
}

/// Complete declarative definition of an opener or DPC stage.
#[derive(Clone, Debug)]
pub struct TemplateStage {
    pub name: &'static str,
    pub mirrored: bool,
    /// Priority score (higher is preferred when multiple stages are buildable,
    /// e.g. ranked by PC% or T-Spin%).
    pub priority: i32,
    /// Expected board state before phase 0 starts (empty for Bag 1 / DPC).
    pub base_board: Board,
    /// Ordered phases that compose this stage.
    pub phases: Vec<TemplatePhase>,
    /// Optional required extra piece already in hold or bag (for DPC setups).
    pub required_extra: Option<PieceKind>,
}

impl TemplateStage {
    pub fn mirrored_clone(&self, mirrored_name: &'static str) -> Self {
        Self {
            name: mirrored_name,
            mirrored: !self.mirrored,
            priority: self.priority,
            base_board: mirror_board(&self.base_board),
            phases: self.phases.iter().map(TemplatePhase::mirrored).collect(),
            required_extra: self.required_extra.map(mirror_piece),
        }
    }

    /// Computes the remaining goals if `board` is a valid partial state of this
    /// stage. Returns `(phase_index, remaining_goals_in_current_phase)`.
    ///
    /// This stateless matcher lets the planner resume cleanly on any turn of a
    /// template without relying on fragile turn counters.
    pub fn match_partial(&self, board: &Board) -> Option<(usize, Vec<PieceGoal>)> {
        if has_any_garbage(board) {
            return None;
        }
        // Phase 0 check (and direct match when there is no intermediate clear yet).
        if let Some(rem) = match_board_against_goals(board, &self.base_board, &self.phases[0].goals)
        {
            if !rem.is_empty() {
                return Some((0, rem));
            }
            // Phase 0 finished without clearing, or moved directly into phase 1.
            if self.phases.len() > 1 {
                return Some((1, self.phases[1].goals.clone()));
            }
            return None;
        }
        // If phase 0 causes an intermediate line clear, compute the board after
        // phase 0 completes and check if `board` matches a partial state of
        // phase 1 (or a mid-phase-0 state after the intermediate clear).
        if self.phases.len() > 1
            && let Some(after_p0) = self.board_after_phase0()
            && let Some(rem1) = match_board_against_goals(board, &after_p0, &self.phases[1].goals)
            && !rem1.is_empty()
        {
            return Some((1, rem1));
        }
        // Also handle the case where phase 0 had a single intermediate line
        // clear before all phase-0 goals were placed (e.g. MKO SPC / OSZ Ball
        // where `Z` sits above the cleared row `y = 1` and may be placed after
        // the clear).
        if let Some((phase_idx, rem)) = self.match_after_intermediate_clear(board) {
            return Some((phase_idx, rem));
        }
        None
    }

    /// Computes the board obtained by placing all phase-0 goals onto
    /// `base_board` and clearing full rows.
    pub fn board_after_phase0(&self) -> Option<Board> {
        let mut board = self.base_board.clone();
        for g in &self.phases[0].goals {
            for &(x, y) in &g.cells {
                if board.occupied_at(x as usize, y as usize) {
                    return None;
                }
                board.set_cell(x as usize, y as usize, intetrigence_core::Cell::Block);
            }
        }
        board.clear_lines();
        Some(board)
    }

    /// Handles templates where a subset of phase-0 goals completes a row before
    /// the remaining upper goals (like `Z` above row 1) are placed.
    fn match_after_intermediate_clear(&self, board: &Board) -> Option<(usize, Vec<PieceGoal>)> {
        // Compute what rows would be full if all phase-0 goals were placed.
        let mut full_probe = self.base_board.clone();
        for g in &self.phases[0].goals {
            for &(x, y) in &g.cells {
                full_probe.set_cell(x as usize, y as usize, intetrigence_core::Cell::Block);
            }
        }
        let mut cleared_mask = 0u64;
        for y in 0..Board::HEIGHT.min(64) {
            if full_probe.row(y) == Board::FULL_ROW {
                cleared_mask |= 1u64 << y;
            }
        }
        if cleared_mask == 0 {
            return None;
        }
        // Split phase-0 goals into those touching cleared rows vs those strictly
        // above them.
        let mut lower_board = self.base_board.clone();
        let mut upper_goals = Vec::new();
        for &g in &self.phases[0].goals {
            let touches_clear = g
                .cells
                .iter()
                .any(|&(_, y)| (0..64).contains(&y) && (cleared_mask & (1u64 << y)) != 0);
            if touches_clear {
                for &(x, y) in &g.cells {
                    lower_board.set_cell(x as usize, y as usize, intetrigence_core::Cell::Block);
                }
            } else if let Some(shifted) = g.shift_after_clear(cleared_mask) {
                upper_goals.push(shifted);
            }
        }
        if upper_goals.is_empty() {
            return None;
        }
        let clear = lower_board.clear_lines();
        if clear.lines == 0 {
            return None;
        }
        let rem = match_board_against_goals(board, &lower_board, &upper_goals)?;
        if !rem.is_empty() {
            return Some((0, rem));
        }
        None
    }
}

/// Checks if `board` equals `base` plus some subset of `goals` (no foreign
/// blocks), returning the unplaced goals.
fn match_board_against_goals(
    board: &Board,
    base: &Board,
    goals: &[PieceGoal],
) -> Option<Vec<PieceGoal>> {
    // 1. Every cell in `base` must be present in `board`.
    let mut diff_rows = [0u16; Board::HEIGHT];
    let mut total_diff = 0u32;
    for (y, diff) in diff_rows.iter_mut().enumerate() {
        let b = base.row(y);
        let cur = board.row(y);
        if (cur & b) != b {
            return None;
        }
        let d = cur & !b;
        *diff = d;
        total_diff += d.count_ones();
    }
    if total_diff == 0 {
        return Some(goals.to_vec());
    }
    if total_diff % 4 != 0 {
        return None;
    }
    // 2. Partition `diff_rows` into a subset of `goals`.
    // Because goals inside a single phase have disjoint footprints (except
    // after clears, which are handled by phases), check exact inclusion of each
    // goal's 4 cells inside `diff_rows`.
    let mut matched = vec![false; goals.len()];
    let mut covered = [0u16; Board::HEIGHT];
    for (idx, g) in goals.iter().enumerate() {
        let all_in_diff = g
            .cells
            .iter()
            .all(|&(x, y)| diff_rows[y as usize] & (1u16 << x) != 0);
        if all_in_diff {
            // Ensure no overlap with an already matched goal.
            let overlaps = g
                .cells
                .iter()
                .any(|&(x, y)| covered[y as usize] & (1u16 << x) != 0);
            if !overlaps {
                matched[idx] = true;
                for &(x, y) in &g.cells {
                    covered[y as usize] |= 1u16 << x;
                }
            }
        }
    }
    if covered != diff_rows {
        return None;
    }
    let remaining: Vec<PieceGoal> = goals
        .iter()
        .enumerate()
        .filter_map(|(i, &g)| (!matched[i]).then_some(g))
        .collect();
    Some(remaining)
}

fn has_any_garbage(board: &Board) -> bool {
    (0..Board::HEIGHT).any(|y| board.garbage_row(y) != 0)
}

/// Output of [`plan_stage`]: the verified first move plus progress metadata.
#[derive(Clone, Debug)]
pub struct StagePlan {
    pub stage_name: &'static str,
    pub mirrored: bool,
    pub priority: i32,
    /// Verified first move (guaranteed legal in `Movegen`).
    pub first_move: Move,
    /// Full planned move sequence found within the visible queue.
    pub line: Vec<Move>,
    /// True if all remaining goals of the stage were completed in the plan.
    pub completes_stage: bool,
    /// Number of template goals placed by `line`.
    pub goals_placed: usize,
}

/// Infers the 7th piece of an opening bag when 6 distinct pieces are visible at
/// bag start (a standard human deduction in 7-bag Tetris).
pub fn infer_missing_bag_piece(
    pieces_placed: u32,
    current: PieceKind,
    preview: &[PieceKind],
    hold: Option<PieceKind>,
) -> Option<PieceKind> {
    if pieces_placed != 0 || hold.is_some() || preview.len() != 5 {
        return None;
    }
    let mut seen = [false; 7];
    seen[current.index()] = true;
    for &p in preview {
        if seen[p.index()] {
            return None;
        }
        seen[p.index()] = true;
    }
    seen.iter()
        .position(|&s| !s)
        .and_then(|i| PieceKind::from_u8(i as u8))
}

/// Plans a verified sequence of moves for `stage` from the current game state.
///
/// Uses real [`Movegen`] generation at every step, so wall kicks, spins, and
/// intermediate line clears match `intetrigence-core` exactly.
#[allow(clippy::too_many_arguments)]
pub fn plan_stage(
    stage: &TemplateStage,
    board: &Board,
    active: ActivePiece,
    preview: &[PieceKind],
    hold: Option<PieceKind>,
    can_hold: bool,
    inferred_tail: Option<PieceKind>,
    allow_partial: bool,
) -> Option<StagePlan> {
    let (phase_idx, remaining_phase) = stage.match_partial(board)?;
    let mut queue = Vec::with_capacity(1 + preview.len() + usize::from(inferred_tail.is_some()));
    queue.push(active.kind);
    queue.extend_from_slice(preview);
    if let Some(tail) = inferred_tail {
        queue.push(tail);
    }

    let mut movegen = Movegen::new();
    let mut visited: HashSet<u64> = HashSet::new();
    let mut best_partial: Option<Vec<Move>> = None;
    let mut node_budget = 4_000usize;

    let mut phases_remaining: Vec<TemplatePhase> = Vec::new();
    phases_remaining.push(TemplatePhase {
        goals: remaining_phase,
        keep_in_hold: stage.phases[phase_idx].keep_in_hold,
    });
    for p in &stage.phases[phase_idx + 1..] {
        phases_remaining.push(p.clone());
    }

    let mut path = Vec::new();
    let solved = dfs_plan(
        &mut movegen,
        board,
        Some(active),
        &queue,
        0,
        hold,
        can_hold,
        &phases_remaining,
        0,
        &mut path,
        &mut best_partial,
        &mut visited,
        &mut node_budget,
    );

    let (line, completes_stage) = if solved && !path.is_empty() {
        (path, true)
    } else if allow_partial {
        let partial = best_partial?;
        if partial.is_empty() {
            return None;
        }
        (partial, false)
    } else {
        return None;
    };

    Some(StagePlan {
        stage_name: stage.name,
        mirrored: stage.mirrored,
        priority: stage.priority,
        first_move: line[0],
        goals_placed: line.len(),
        line,
        completes_stage,
    })
}

#[allow(clippy::too_many_arguments)]
fn dfs_plan(
    movegen: &mut Movegen,
    board: &Board,
    root_active: Option<ActivePiece>,
    queue: &[PieceKind],
    q_idx: usize,
    hold: Option<PieceKind>,
    can_hold: bool,
    phases: &[TemplatePhase],
    phase_idx: usize,
    path: &mut Vec<Move>,
    best_partial: &mut Option<Vec<Move>>,
    visited: &mut HashSet<u64>,
    budget: &mut usize,
) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;

    if phase_idx >= phases.len() {
        return true;
    }
    let phase = &phases[phase_idx];
    if phase.goals.is_empty() {
        // Verify hold_end if required.
        if let Some(req_hold) = phase.keep_in_hold {
            let hold_ok = hold == Some(req_hold)
                || (hold.is_none() && q_idx < queue.len() && queue[q_idx] == req_hold);
            if !hold_ok {
                return false;
            }
        }
        return dfs_plan(
            movegen,
            board,
            None,
            queue,
            q_idx,
            hold,
            can_hold,
            phases,
            phase_idx + 1,
            path,
            best_partial,
            visited,
            budget,
        );
    }

    if best_partial
        .as_ref()
        .is_none_or(|best| path.len() > best.len())
        && !path.is_empty()
    {
        *best_partial = Some(path.clone());
    }

    let state_hash = hash_plan_state(board, q_idx, hold, phase_idx, &phase.goals);
    if !visited.insert(state_hash) {
        return false;
    }

    // Build candidate piece choices: (use_hold, piece_to_place, next_q_idx, next_hold, spawn).
    let mut choices: Vec<(bool, PieceKind, usize, Option<PieceKind>, ActivePiece)> =
        Vec::with_capacity(2);

    if q_idx < queue.len() {
        let cur = queue[q_idx];
        let spawn = root_active.unwrap_or_else(|| spawn_piece(cur));
        choices.push((false, cur, q_idx + 1, hold, spawn));
        if can_hold {
            match hold {
                Some(h) if h != cur => {
                    choices.push((true, h, q_idx + 1, Some(cur), spawn_piece(h)));
                }
                None if q_idx + 1 < queue.len() => {
                    let next_p = queue[q_idx + 1];
                    choices.push((true, next_p, q_idx + 2, Some(cur), spawn_piece(next_p)));
                }
                _ => {}
            }
        }
    } else if can_hold && let Some(h) = hold {
        // End of queue: allow placing the held piece only if it isn't reserved.
        if phase.keep_in_hold != Some(h) {
            choices.push((true, h, q_idx, None, spawn_piece(h)));
        }
    }

    for (use_hold, piece, next_q, next_hold, spawn) in choices {
        // Fast filter: does any goal in the current phase need `piece`?
        let matching_indices: Vec<usize> = phase
            .goals
            .iter()
            .enumerate()
            .filter_map(|(i, g)| (g.kind == piece).then_some(i))
            .collect();
        if matching_indices.is_empty() {
            continue;
        }
        let placements = movegen.generate_from(board, spawn).to_vec();
        for &goal_idx in &matching_indices {
            let goal = phase.goals[goal_idx];
            // Prefer the placement with the strongest spin / shortest actions
            // that matches `goal`.
            let mut matched_placement: Option<(Placement, Board, u64)> = None;
            for &pl in &placements {
                if let Some((next_board, cleared_mask, _)) = goal.match_placement(board, &pl) {
                    let better = match matched_placement {
                        None => true,
                        Some((prev, _, _)) => {
                            (pl.spin.index(), usize::MAX - pl.actions.len())
                                > (prev.spin.index(), usize::MAX - prev.actions.len())
                        }
                    };
                    if better {
                        matched_placement = Some((pl, next_board, cleared_mask));
                    }
                }
            }
            let Some((pl, next_board, cleared_mask)) = matched_placement else {
                continue;
            };
            // Build remaining goals for this phase, shifting any remaining
            // goals down if an intermediate clear happened.
            let mut next_goals = Vec::with_capacity(phase.goals.len() - 1);
            let mut shift_ok = true;
            for (i, &g) in phase.goals.iter().enumerate() {
                if i == goal_idx {
                    continue;
                }
                match g.shift_after_clear(cleared_mask) {
                    Some(shifted) => next_goals.push(shifted),
                    None => {
                        shift_ok = false;
                        break;
                    }
                }
            }
            if !shift_ok {
                continue;
            }
            let mut next_phases = phases.to_vec();
            next_phases[phase_idx].goals = next_goals;

            path.push(Move {
                hold: use_hold,
                piece,
                placement: pl,
            });
            if dfs_plan(
                movegen,
                &next_board,
                None,
                queue,
                next_q,
                next_hold,
                true,
                &next_phases,
                phase_idx,
                path,
                best_partial,
                visited,
                budget,
            ) {
                return true;
            }
            path.pop();
        }
    }
    false
}

fn hash_plan_state(
    board: &Board,
    q_idx: usize,
    hold: Option<PieceKind>,
    phase_idx: usize,
    goals: &[PieceGoal],
) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |acc: u64, v: u64| (acc ^ v).wrapping_mul(0x0100_0000_01b3);
    for y in 0..board.height() {
        h = mix(h, u64::from(board.row(y)) | ((y as u64) << 16));
    }
    h = mix(h, q_idx as u64);
    h = mix(h, hold.map_or(7, |p| p.index() as u64));
    h = mix(h, phase_idx as u64);
    h = mix(h, goals.len() as u64);
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_is_involution() {
        let g = PieceGoal::new(PieceKind::L, [(0, 1), (1, 1), (2, 1), (2, 2)]);
        assert_eq!(g.mirrored().mirrored(), g);
        assert_eq!(g.mirrored().kind, PieceKind::J);
    }

    #[test]
    fn shift_after_clear_moves_upper_goal_down() {
        let z = PieceGoal::new(PieceKind::Z, [(2, 3), (3, 2), (3, 3), (4, 2)]);
        let shifted = z.shift_after_clear(1u64 << 1).unwrap();
        assert_eq!(shifted.cells, sorted_cells([(2, 2), (3, 1), (3, 2), (4, 1)]));
    }
}
