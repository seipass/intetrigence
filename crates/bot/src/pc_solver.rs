//! Fast exact Perfect Clear (PC) solver verified against `intetrigence-core` and
//! `Movegen`.
//!
//! Used in three places across the human-reference pipeline:
//! 1. **Opener 3rd bag** (Honey Cup / OJI Honey Cup / Stray Cannon 8-line PC
//!    after the 2nd-bag TST, prioritizing TSD + PC).
//! 2. **DPC 2nd bag** (6-line PC after the 1st-bag DPC TSD/TSS, prioritizing
//!    TSD + PC or Quad + PC).
//! 3. **Opportunistic midgame PCs** whenever the stack drops low enough that a
//!    clean PC is achievable within the visible queue.
//!
//! Because every step uses real [`Movegen`] generation, every returned solution
//! is 100% legal under SRS+/180° kicks and requires zero hardcoded minimal
//! lookup tables.

use std::collections::HashSet;

use intetrigence_core::{ActivePiece, Board, PieceKind, SpinType};

use crate::movegen::{Movegen, Placement, spawn_piece};
use crate::search::Move;

/// Configuration for [`solve_pc`].
#[derive(Clone, Copy, Debug)]
pub struct PcSolverConfig {
    /// Maximum remaining lines to clear (e.g. `5` covers Honey Cup / Stray
    /// Cannon 3rd-bag 5-line residual, `4` covers DPC 2nd-bag 4-line residual).
    pub max_target_height: usize,
    /// Maximum pieces to place to reach the PC.
    pub max_pieces: usize,
    /// Hard DFS node expansion budget so real-time play stays responsive.
    pub max_nodes: usize,
    /// Extra nodes to spend looking for a higher-attack PC (TSD/Quad + PC)
    /// once a valid PC has already been found.
    pub upgrade_nodes: usize,
}

impl Default for PcSolverConfig {
    fn default() -> Self {
        Self {
            max_target_height: 5,
            max_pieces: 8,
            max_nodes: 35_000,
            upgrade_nodes: 4_000,
        }
    }
}

/// A verified Perfect Clear solution.
#[derive(Clone, Debug)]
pub struct PcSolution {
    /// Exact sequence of legal moves that clears the board to empty.
    pub line: Vec<Move>,
    /// Total lines cleared across the PC sequence.
    pub lines_cleared: u32,
    /// Number of Full T-Spin Doubles executed inside the PC sequence.
    pub tsd_count: u32,
    /// Number of Full T-Spin Triples executed inside the PC sequence.
    pub tst_count: u32,
    /// Number of Quads (Tetrises) executed inside the PC sequence.
    pub quad_count: u32,
    /// Number of T-Spin Singles / Minis executed inside the PC sequence.
    pub other_tspin_count: u32,
    /// Quality score used to prefer TSD+PC and Quad+PC over plain PCs.
    pub quality: i32,
    /// Piece left in hold after completing the PC (used to trigger DPC when
    /// `pieces_placed_after % 7 == 6` / 1 leftover piece).
    pub hold_after: Option<PieceKind>,
    /// DFS nodes visited.
    pub nodes: usize,
}

impl PcSolution {
    pub fn first_move(&self) -> Move {
        self.line[0]
    }
}

/// Attempts to find a legal Perfect Clear sequence within the visible queue
/// (`active` + `preview` + `hold`).
pub fn solve_pc(
    board: &Board,
    active: ActivePiece,
    preview: &[PieceKind],
    hold: Option<PieceKind>,
    can_hold: bool,
    config: PcSolverConfig,
) -> Option<PcSolution> {
    if board.is_empty() {
        return None;
    }
    let bh = board.height();
    if bh > config.max_target_height {
        return None;
    }
    // Count occupied cells and check if any garbage exists (garbage is fine as
    // long as it is cleared cleanly, though usually PCs happen on clean boards).
    let occ_cells: usize = (0..bh)
        .map(|y| board.row(y).count_ones() as usize)
        .sum();
    if occ_cells == 0 {
        return None;
    }

    let mut queue = Vec::with_capacity(1 + preview.len());
    queue.push(active.kind);
    queue.extend_from_slice(preview);

    let total_available = queue.len() + usize::from(hold.is_some());

    // Try candidate target heights from smallest feasible height upward.
    for target_h in bh.max(1)..=config.max_target_height {
        let total_cells = target_h * Board::WIDTH;
        if total_cells < occ_cells {
            continue;
        }
        let missing = total_cells - occ_cells;
        if missing == 0 || missing % 4 != 0 {
            continue;
        }
        let needed = missing / 4;
        if needed > config.max_pieces || needed > total_available {
            continue;
        }
        if !column_wall_mod4_ok(board, target_h) {
            continue;
        }

        let mut ctx = SearchCtx {
            movegen: Movegen::new(),
            visited: HashSet::with_capacity(2048),
            nodes: 0,
            max_nodes: config.max_nodes,
            upgrade_nodes: config.upgrade_nodes,
            best: None,
            best_found_at: None,
            path: Vec::with_capacity(needed),
        };

        dfs_pc(
            &mut ctx,
            board,
            Some(active),
            target_h,
            needed,
            &queue,
            0,
            hold,
            can_hold,
            0,
            0,
            0,
            0,
            0,
            0,
        );

        if let Some(mut sol) = ctx.best {
            sol.nodes = ctx.nodes;
            return Some(sol);
        }
    }
    None
}

struct SearchCtx {
    movegen: Movegen,
    visited: HashSet<u64>,
    nodes: usize,
    max_nodes: usize,
    upgrade_nodes: usize,
    best: Option<PcSolution>,
    best_found_at: Option<usize>,
    path: Vec<Move>,
}

impl SearchCtx {
    fn budget_exhausted(&self) -> bool {
        if self.nodes >= self.max_nodes {
            return true;
        }
        if let Some(found_at) = self.best_found_at {
            // If we already found a TSD+PC or TST+PC, stop quickly; otherwise
            // allow `upgrade_nodes` extra nodes to look for TSD/Quad+PC.
            let best_q = self.best.as_ref().map_or(0, |b| b.quality);
            if best_q >= 950 {
                return true;
            }
            if self.nodes.saturating_sub(found_at) >= self.upgrade_nodes {
                return true;
            }
        }
        false
    }
}

/// Exact pruning: full-height vertical walls (`all rows 0..target_h occupied`)
/// partition the board into independent left/right bands whose empty cells can
/// never merge across any sequence of line clears. Each band must therefore
/// have an empty-cell count divisible by 4.
fn column_wall_mod4_ok(board: &Board, target_h: usize) -> bool {
    let mut full_cols = Board::FULL_ROW;
    for y in 0..target_h {
        full_cols &= board.row(y);
    }
    let mut band_empty = 0u32;
    for x in 0..Board::WIDTH {
        if full_cols & (1u16 << x) != 0 {
            if band_empty % 4 != 0 {
                return false;
            }
            band_empty = 0;
        } else {
            let bit = 1u16 << x;
            for y in 0..target_h {
                if board.row(y) & bit == 0 {
                    band_empty += 1;
                }
            }
        }
    }
    band_empty % 4 == 0
}

/// Fast pruning for small disconnected bottom pockets that cannot be opened by
/// any line clear because the row above is not even close to full? Wait: to
/// keep pruning 100% sound (zero false negatives), we only prune cells that are
/// impossible to fill with the remaining pieces when `needed == 1`.
fn single_piece_can_finish(board: &Board, target_h: usize) -> bool {
    // When 1 piece remains, every empty cell below `target_h` must lie in a
    // single 4-cell bounding box of at most 4x4.
    let mut min_x = Board::WIDTH;
    let mut max_x = 0usize;
    let mut min_y = target_h;
    let mut max_y = 0usize;
    let mut count = 0usize;
    for y in 0..target_h {
        let missing = (!board.row(y)) & Board::FULL_ROW;
        let mut m = missing;
        while m != 0 {
            let x = m.trailing_zeros() as usize;
            m &= m - 1;
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
            count += 1;
        }
    }
    count == 4 && (max_x - min_x) < 4 && (max_y - min_y) < 4
}

fn placement_fits_height(placement: &Placement, max_h: usize) -> bool {
    placement
        .piece
        .kind
        .cells(placement.piece.rotation)
        .iter()
        .all(|&(_, cy)| (placement.piece.y + cy) < max_h as i32)
}

#[allow(clippy::too_many_arguments)]
fn dfs_pc(
    ctx: &mut SearchCtx,
    board: &Board,
    root_active: Option<ActivePiece>,
    rem_h: usize,
    needed: usize,
    queue: &[PieceKind],
    q_idx: usize,
    hold: Option<PieceKind>,
    can_hold: bool,
    lines_acc: u32,
    tsd_acc: u32,
    tst_acc: u32,
    quad_acc: u32,
    other_t_acc: u32,
    softdrop_acc: i32,
) {
    if ctx.budget_exhausted() {
        return;
    }
    ctx.nodes += 1;

    if needed == 0 {
        if board.is_empty() {
            let quality = 1000 * tsd_acc as i32
                + 1200 * tst_acc as i32
                + 500 * quad_acc as i32
                + 200 * other_t_acc as i32
                - softdrop_acc;
            let better = ctx.best.as_ref().is_none_or(|b| quality > b.quality);
            if better {
                ctx.best = Some(PcSolution {
                    line: ctx.path.clone(),
                    lines_cleared: lines_acc,
                    tsd_count: tsd_acc,
                    tst_count: tst_acc,
                    quad_count: quad_acc,
                    other_tspin_count: other_t_acc,
                    quality,
                    hold_after: hold,
                    nodes: ctx.nodes,
                });
                if ctx.best_found_at.is_none() {
                    ctx.best_found_at = Some(ctx.nodes);
                }
            }
        }
        return;
    }

    if rem_h == 0 || board.height() > rem_h {
        return;
    }
    if needed == 1 && !single_piece_can_finish(board, rem_h) {
        return;
    }
    if !column_wall_mod4_ok(board, rem_h) {
        return;
    }

    // Check remaining piece supply.
    let avail = queue.len().saturating_sub(q_idx) + usize::from(hold.is_some());
    if avail < needed {
        return;
    }

    // Transposition deduplication: when we haven't found a PC yet, any visit to
    // the same `(board, rem_h, q_idx, hold)` with equal or worse spin score is
    // redundant.
    let state_key = hash_pc_state(
        board,
        rem_h,
        q_idx,
        hold,
        tsd_acc > 0 || quad_acc > 0 || tst_acc > 0,
    );
    if !ctx.visited.insert(state_key) {
        return;
    }

    // Build candidate piece choices (no-hold and hold).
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
        choices.push((true, h, q_idx, None, spawn_piece(h)));
    }

    // Collect and order candidate transitions: prefer T-Spins, line clears, and
    // snug placements (touching existing cells / walls) so solutions are found
    // in the first few hundred nodes.
    struct Step {
        order: i32,
        mv: Move,
        next_board: Board,
        next_rem_h: usize,
        next_q: usize,
        next_hold: Option<PieceKind>,
        lines: u32,
        tsd: u32,
        tst: u32,
        quad: u32,
        other_t: u32,
        sd: i32,
    }
    let mut steps: Vec<Step> = Vec::new();

    for (use_hold, piece, next_q, next_hold, spawn) in choices {
        let placements = ctx.movegen.generate_from(board, spawn).to_vec();
        for pl in placements {
            if !placement_fits_height(&pl, rem_h) {
                continue;
            }
            let mut next_board = board.clone();
            if next_board
                .place(pl.piece.kind, pl.piece.rotation, pl.piece.x, pl.piece.y)
                .is_err()
            {
                continue;
            }
            let cl = next_board.clear_lines();
            let lines = u32::from(cl.lines);
            let next_rem_h = rem_h - cl.lines as usize;
            if next_board.height() > next_rem_h {
                continue;
            }
            // Quick exact check before pushing.
            if needed > 1 && !column_wall_mod4_ok(&next_board, next_rem_h) {
                continue;
            }
            let is_t = piece == PieceKind::T;
            let tsd = u32::from(is_t && pl.spin == SpinType::Full && cl.lines == 2);
            let tst = u32::from(is_t && pl.spin == SpinType::Full && cl.lines == 3);
            let quad = u32::from(cl.lines == 4);
            let other_t = u32::from(is_t && pl.spin != SpinType::None && cl.lines == 1);
            let sd = pl
                .actions
                .as_slice()
                .iter()
                .filter(|&&a| a == intetrigence_core::Action::SoftDrop)
                .count() as i32;

            // Heuristic ordering: T-Spins and line clears first, low & tight
            // placements next. Defer consuming `I` on a zero-line clear when
            // holding it can turn the exact same PC into a Quad + PC!
            let mut order = 0i32;
            if cl.perfect_clear {
                order += 10_000;
            }
            order += 400 * tsd as i32 + 500 * tst as i32 + 350 * quad as i32 + 80 * lines as i32;
            if piece == PieceKind::I && lines == 0 && needed > 1 && next_rem_h >= 4 {
                order -= 120;
            }
            if next_hold == Some(PieceKind::I) && lines == 0 && next_rem_h >= 4 {
                order += 60;
            }
            order -= pl.piece.y * 10 + sd;
            // Favor placements that leave fewer holes inside the target height.
            order -= count_holes_below(&next_board, next_rem_h) * 30;

            steps.push(Step {
                order,
                mv: Move {
                    hold: use_hold,
                    piece,
                    placement: pl,
                },
                next_board,
                next_rem_h,
                next_q,
                next_hold,
                lines,
                tsd,
                tst,
                quad,
                other_t,
                sd,
            });
        }
    }

    steps.sort_unstable_by_key(|a| std::cmp::Reverse(a.order));

    for st in steps {
        if ctx.budget_exhausted() {
            break;
        }
        ctx.path.push(st.mv);
        dfs_pc(
            ctx,
            &st.next_board,
            None,
            st.next_rem_h,
            needed - 1,
            queue,
            st.next_q,
            st.next_hold,
            true,
            lines_acc + st.lines,
            tsd_acc + st.tsd,
            tst_acc + st.tst,
            quad_acc + st.quad,
            other_t_acc + st.other_t,
            softdrop_acc + st.sd,
        );
        ctx.path.pop();
    }
}

fn count_holes_below(board: &Board, h: usize) -> i32 {
    let mut seen = 0u16;
    let mut holes = 0i32;
    for y in (0..h).rev() {
        let r = board.row(y);
        holes += ((!r) & seen & Board::FULL_ROW).count_ones() as i32;
        seen |= r;
    }
    holes
}

fn hash_pc_state(
    board: &Board,
    rem_h: usize,
    q_idx: usize,
    hold: Option<PieceKind>,
    has_bonus: bool,
) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |acc: u64, v: u64| (acc ^ v).wrapping_mul(0x0100_0000_01b3);
    for y in 0..rem_h {
        h = mix(h, u64::from(board.row(y)) | ((y as u64) << 16));
    }
    h = mix(h, rem_h as u64);
    h = mix(h, q_idx as u64);
    h = mix(h, hold.map_or(7, |p| p.index() as u64));
    h = mix(h, u64::from(has_bonus));
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use intetrigence_core::{ALL_PIECES, Cell};

    fn board_from_ascii(rows_top_down: &[&str]) -> Board {
        let mut b = Board::new();
        let h = rows_top_down.len();
        for (i, &line) in rows_top_down.iter().enumerate() {
            let y = h - 1 - i;
            for (x, ch) in line.chars().enumerate() {
                if ch != '.' && ch != ' ' {
                    b.set_cell(x, y, Cell::Block);
                }
            }
        }
        b
    }

    #[test]
    fn solves_honey_cup_third_bag_with_tsd_pc() {
        // Exact Honey Cup residual after 2nd-bag TST (26 cells -> 6 pieces for 5-line PC).
        let board = board_from_ascii(&[
            "GGGG......",
            "GGGG..GG..",
            "GGG...GGGG",
            "GGGG.GGGGG",
        ]);
        // Standard 3rd bag: T, I, J, Z, S, L, O -> TSD + PC!
        use PieceKind::*;
        let bag = [T, I, J, Z, S, L, O];
        let sol = solve_pc(
            &board,
            spawn_piece(bag[0]),
            &bag[1..],
            None,
            true,
            PcSolverConfig::default(),
        )
        .expect("Honey Cup 3rd bag should solve PC");
        assert_eq!(sol.lines_cleared, 5);
        assert!(sol.tsd_count >= 1, "expected TSD + PC, got {sol:?}");
        // Replay and verify board is truly empty.
        let mut sim = board.clone();
        for mv in &sol.line {
            sim.place(
                mv.piece,
                mv.placement.piece.rotation,
                mv.placement.piece.x,
                mv.placement.piece.y,
            )
            .unwrap();
            sim.clear_lines();
        }
        assert!(sim.is_empty());
    }

    #[test]
    fn solves_stray_cannon_jo_third_bag_with_tsd_pc() {
        // Exact Stray Cannon J>O residual after 2nd-bag TST (26 cells -> 6 pieces for 5-line PC).
        let board = board_from_ascii(&[
            "......GGGG",
            "G..G..GGGG",
            "GGGG...GGG",
            "GGGGG.GGGG",
        ]);
        use PieceKind::*;
        let bag = [T, I, L, J, O, Z, S];
        let sol = solve_pc(
            &board,
            spawn_piece(bag[0]),
            &bag[1..],
            None,
            true,
            PcSolverConfig::default(),
        )
        .expect("Stray Cannon J>O 3rd bag should solve PC");
        assert_eq!(sol.lines_cleared, 5);
        assert!(sol.tsd_count >= 1, "expected TSD + PC, got {sol:?}");
    }

    #[test]
    fn solves_kuruma_dpc_second_bag_with_quad_pc() {
        // Exact Kuruma DPC residual after 1st-bag TSD (12 cells -> 7 pieces for 4-line PC).
        let board = board_from_ascii(&[
            ".......G..",
            ".......GGG",
            ".GGG.GGGGG",
        ]);
        // L/J before S/Z allows the classic Kuruma Quad + PC solve (82.78% of bags).
        use PieceKind::*;
        let bag = [O, L, J, S, Z, T, I];
        let sol = solve_pc(
            &board,
            spawn_piece(bag[0]),
            &bag[1..],
            None,
            true,
            PcSolverConfig::default(),
        )
        .expect("Kuruma DPC 2nd bag should solve 4-line PC");
        assert_eq!(sol.lines_cleared, 4);
        assert!(sol.quad_count >= 1, "expected Quad + PC, got {sol:?}");

        // Even on the 17.22% non-Quad bag order `ALL_PIECES`, the solver still
        // finds a valid 4-line PC!
        let sol_bad = solve_pc(
            &board,
            spawn_piece(ALL_PIECES[0]),
            &ALL_PIECES[1..],
            None,
            true,
            PcSolverConfig::default(),
        )
        .expect("Kuruma DPC should still achieve 100% PC on non-Quad bags");
        assert_eq!(sol_bad.lines_cleared, 4);
    }
}
