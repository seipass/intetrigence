//! DPC (Double Perfect Clear / 6-line PC after an 8-line PC) setup catalog for
//! all 7 leftover piece kinds (`O`, `I`, `S`, `Z`, `J`, `L`, `T`).
//!
//! After an 8-line Perfect Clear (20 pieces = 2 bags + 6 pieces), 1 leftover
//! piece remains from the 3rd bag. Combined with the next 2 bags (14 pieces),
//! 15 pieces = 60 cells form a 6-line Perfect Clear that returns cleanly to an
//! empty board with 0 leftover pieces (ready to loop back into Honey Cup or
//! Stray Cannon).
//!
//! All 11 base setups (22 with mirrors) are taken verbatim from the HardDrop
//! Wiki `DPC Setups` page and verified against `intetrigence-core` + `Movegen`
//! + `pc_solver` in unit tests.

use std::sync::OnceLock;

use intetrigence_core::{ActivePiece, Board, PieceKind};

use crate::template::{PieceGoal, StagePlan, TemplatePhase, TemplateStage, plan_stage};

/// High-level DPC setup family for human-readable annotations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DpcFamily {
    KurumaO,
    TsdO,
    KurumaSZ,
    LimeSZ,
    FakeButterI,
    PelicanI,
    BadTkiI,
    MkoSpcJL,
    TsmSpcJL,
    OszBallT,
}

impl DpcFamily {
    pub const fn japanese_name(self) -> &'static str {
        match self {
            Self::KurumaO => "O残し くるまDPC (Quad 82.8%)",
            Self::TsdO => "O残し TSD-DPC (TSD 63.9%)",
            Self::KurumaSZ => "S/Z残し くるまDPC (Quad 82.8%)",
            Self::LimeSZ => "S/Z残し ライムDPC (TSD 33.3%)",
            Self::FakeButterI => "I残し フェイクバターDPC (Quad 66.7%)",
            Self::PelicanI => "I残し ペリカンDPC (Quad/TSD)",
            Self::BadTkiI => "I残し 補完TKI-DPC",
            Self::MkoSpcJL => "J/L残し MKO-SPC (TSD 55.2%)",
            Self::TsmSpcJL => "J/L残し TSM-SPC (T-Spin 67.8%)",
            Self::OszBallT => "T残し OSZボールDPC (Quad 71.7%)",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DpcEntry {
    pub family: DpcFamily,
    pub extra: PieceKind,
    pub stage: TemplateStage,
}

fn pg(kind: PieceKind, cells: [(i32, i32); 4]) -> PieceGoal {
    PieceGoal::new(kind, cells)
}

fn pg_tsd(cells: [(i32, i32); 4]) -> PieceGoal {
    PieceGoal::new(PieceKind::T, cells).with_full_spin(2)
}

fn pg_tspin1(cells: [(i32, i32); 4]) -> PieceGoal {
    PieceGoal::new(PieceKind::T, cells).with_any_spin(1)
}

fn push_with_mirror(
    entries: &mut Vec<DpcEntry>,
    family: DpcFamily,
    extra: PieceKind,
    stage: TemplateStage,
    mirrored_name: &'static str,
) {
    let mir = stage.mirrored_clone(mirrored_name);
    let mir_extra = mir.required_extra.unwrap_or(extra);
    entries.push(DpcEntry {
        family,
        extra,
        stage,
    });
    entries.push(DpcEntry {
        family,
        extra: mir_extra,
        stage: mir,
    });
}

fn build_dpc_entries() -> Vec<DpcEntry> {
    use PieceKind::*;
    let mut entries = Vec::new();

    // =========================================================================
    // O EXTRA (100% PC): TSD DPC (L/J->O, 63.85% TSD) & Kuruma DPC (O->L/J, 82.78% Quad)
    // =========================================================================
    push_with_mirror(
        &mut entries,
        DpcFamily::TsdO,
        O,
        TemplateStage {
            name: "DPC [O残し] TSD-DPC",
            mirrored: false,
            priority: 210,
            base_board: Board::new(),
            phases: vec![TemplatePhase::new(vec![
                pg(O, [(8, 0), (8, 1), (9, 0), (9, 1)]),
                pg(I, [(0, 0), (0, 1), (0, 2), (0, 3)]),
                pg(J, [(4, 0), (4, 1), (4, 2), (5, 2)]),
                pg(L, [(1, 0), (1, 1), (1, 2), (2, 0)]),
                pg(O, [(2, 1), (2, 2), (3, 1), (3, 2)]),
                pg(S, [(8, 3), (8, 4), (9, 2), (9, 3)]),
                pg(Z, [(5, 1), (6, 0), (6, 1), (7, 0)]),
                pg_tsd([(6, 2), (7, 1), (7, 2), (8, 2)]),
            ])],
            required_extra: Some(O),
        },
        "DPC [O残し] TSD-DPC (反転)",
    );

    push_with_mirror(
        &mut entries,
        DpcFamily::KurumaO,
        O,
        TemplateStage {
            name: "DPC [O残し] くるまDPC",
            mirrored: false,
            priority: 205,
            base_board: Board::new(),
            phases: vec![TemplatePhase::new(vec![
                pg(O, [(7, 0), (7, 1), (8, 0), (8, 1)]),
                pg(I, [(9, 0), (9, 1), (9, 2), (9, 3)]),
                pg(J, [(3, 0), (3, 1), (3, 2), (4, 2)]),
                pg(L, [(0, 1), (0, 2), (1, 2), (2, 2)]),
                pg(O, [(1, 0), (1, 1), (2, 0), (2, 1)]),
                pg(S, [(7, 3), (7, 4), (8, 2), (8, 3)]),
                pg(Z, [(4, 1), (5, 0), (5, 1), (6, 0)]),
                pg_tsd([(5, 2), (6, 1), (6, 2), (7, 2)]),
            ])],
            required_extra: Some(O),
        },
        "DPC [O残し] くるまDPC (反転)",
    );

    // =========================================================================
    // S / Z EXTRA (100% PC): Kuruma DPC (O->S/Z) & Lime DPC (S/Z->O) + mirror
    // =========================================================================
    push_with_mirror(
        &mut entries,
        DpcFamily::KurumaSZ,
        S,
        TemplateStage {
            name: "DPC [S残し] くるまDPC",
            mirrored: false,
            priority: 205,
            base_board: Board::new(),
            phases: vec![TemplatePhase::new(vec![
                pg(S, [(0, 1), (0, 2), (1, 0), (1, 1)]),
                pg(I, [(9, 0), (9, 1), (9, 2), (9, 3)]),
                pg(J, [(3, 0), (3, 1), (3, 2), (4, 2)]),
                pg(L, [(1, 2), (2, 0), (2, 1), (2, 2)]),
                pg(O, [(7, 0), (7, 1), (8, 0), (8, 1)]),
                pg(S, [(7, 3), (7, 4), (8, 2), (8, 3)]),
                pg(Z, [(4, 1), (5, 0), (5, 1), (6, 0)]),
                pg_tsd([(5, 2), (6, 1), (6, 2), (7, 2)]),
            ])],
            required_extra: Some(S),
        },
        "DPC [Z残し] くるまDPC",
    );

    push_with_mirror(
        &mut entries,
        DpcFamily::LimeSZ,
        S,
        TemplateStage {
            name: "DPC [S残し] ライムDPC",
            mirrored: false,
            priority: 175,
            base_board: Board::new(),
            phases: vec![TemplatePhase::new(vec![
                pg(S, [(4, 0), (5, 0), (5, 1), (6, 1)]),
                pg(I, [(0, 0), (0, 1), (0, 2), (0, 3)]),
                pg(J, [(1, 0), (1, 1), (2, 0), (3, 0)]),
                pg(L, [(8, 2), (9, 0), (9, 1), (9, 2)]),
                pg(O, [(3, 3), (3, 4), (4, 3), (4, 4)]),
                pg(S, [(3, 1), (4, 1), (4, 2), (5, 2)]),
                pg(Z, [(6, 2), (7, 1), (7, 2), (8, 1)]),
                pg_tsd([(1, 2), (2, 1), (2, 2), (3, 2)]),
            ])],
            required_extra: Some(S),
        },
        "DPC [Z残し] ライムDPC",
    );

    // =========================================================================
    // I EXTRA (100% PC): Fake Butter, Pelican, Bad TKI (+ mirrors)
    // =========================================================================
    push_with_mirror(
        &mut entries,
        DpcFamily::FakeButterI,
        I,
        TemplateStage {
            name: "DPC [I残し] フェイクバターDPC",
            mirrored: false,
            priority: 200,
            base_board: Board::new(),
            phases: vec![TemplatePhase::new(vec![
                pg(I, [(4, 0), (5, 0), (6, 0), (7, 0)]),
                pg(I, [(6, 2), (7, 2), (8, 2), (9, 2)]),
                pg(J, [(5, 1), (5, 2), (6, 1), (7, 1)]),
                pg(L, [(3, 3), (4, 3), (5, 3), (5, 4)]),
                pg(O, [(8, 0), (8, 1), (9, 0), (9, 1)]),
                pg(S, [(0, 1), (0, 2), (1, 0), (1, 1)]),
                pg(Z, [(3, 0), (3, 1), (4, 1), (4, 2)]),
                pg_tsd([(1, 2), (2, 1), (2, 2), (3, 2)]),
            ])],
            required_extra: Some(I),
        },
        "DPC [I残し] フェイクバターDPC (反転)",
    );

    push_with_mirror(
        &mut entries,
        DpcFamily::PelicanI,
        I,
        TemplateStage {
            name: "DPC [I残し] ペリカンDPC",
            mirrored: false,
            priority: 195,
            base_board: Board::new(),
            phases: vec![TemplatePhase::new(vec![
                pg(I, [(6, 0), (7, 0), (8, 0), (9, 0)]),
                pg(I, [(9, 1), (9, 2), (9, 3), (9, 4)]),
                pg(J, [(6, 2), (7, 2), (8, 1), (8, 2)]),
                pg(L, [(5, 0), (5, 1), (6, 1), (7, 1)]),
                pg(O, [(5, 3), (5, 4), (6, 3), (6, 4)]),
                pg(S, [(0, 1), (0, 2), (1, 0), (1, 1)]),
                pg(Z, [(1, 2), (2, 1), (2, 2), (3, 1)]),
                pg_tsd([(3, 2), (4, 1), (4, 2), (5, 2)]),
            ])],
            required_extra: Some(I),
        },
        "DPC [I残し] ペリカンDPC (反転)",
    );

    push_with_mirror(
        &mut entries,
        DpcFamily::BadTkiI,
        I,
        TemplateStage {
            name: "DPC [I残し] 補完TKI-DPC",
            mirrored: false,
            priority: 165,
            base_board: Board::new(),
            phases: vec![TemplatePhase::new(vec![
                pg(I, [(0, 0), (1, 0), (2, 0), (3, 0)]),
                pg(I, [(5, 0), (6, 0), (7, 0), (8, 0)]),
                pg(J, [(1, 1), (2, 1), (2, 2), (2, 3)]),
                pg(L, [(5, 2), (5, 3), (6, 3), (7, 3)]),
                pg(O, [(6, 1), (6, 2), (7, 1), (7, 2)]),
                pg(S, [(8, 1), (8, 2), (9, 0), (9, 1)]),
                pg(Z, [(0, 1), (0, 2), (1, 2), (1, 3)]),
                pg_tsd([(3, 1), (4, 0), (4, 1), (5, 1)]),
            ])],
            required_extra: Some(I),
        },
        "DPC [I残し] 補完TKI-DPC (反転)",
    );

    // =========================================================================
    // J / L EXTRA (100% PC): TSM J SPC (S-first / O-first) & MKO SPC (+ mirrors)
    // =========================================================================
    push_with_mirror(
        &mut entries,
        DpcFamily::TsmSpcJL,
        J,
        TemplateStage {
            name: "DPC [J残し] TSM-SPC (O先)",
            mirrored: false,
            priority: 195,
            base_board: Board::new(),
            phases: vec![TemplatePhase::new(vec![
                pg(J, [(3, 0), (4, 0), (4, 1), (4, 2)]),
                pg(I, [(9, 0), (9, 1), (9, 2), (9, 3)]),
                pg(J, [(4, 3), (4, 4), (5, 3), (6, 3)]),
                pg(L, [(6, 0), (7, 0), (8, 0), (8, 1)]),
                pg(O, [(0, 0), (0, 1), (1, 0), (1, 1)]),
                pg(S, [(1, 2), (2, 2), (2, 3), (3, 3)]),
                pg(Z, [(2, 0), (2, 1), (3, 1), (3, 2)]),
                pg_tspin1([(5, 0), (5, 1), (5, 2), (6, 1)]),
            ])],
            required_extra: Some(J),
        },
        "DPC [L残し] TSM-SPC (O先)",
    );

    push_with_mirror(
        &mut entries,
        DpcFamily::TsmSpcJL,
        J,
        TemplateStage {
            name: "DPC [J残し] TSM-SPC (S先)",
            mirrored: false,
            priority: 194,
            base_board: Board::new(),
            phases: vec![TemplatePhase::new(vec![
                pg(J, [(3, 0), (4, 0), (4, 1), (4, 2)]),
                pg(I, [(9, 0), (9, 1), (9, 2), (9, 3)]),
                pg(J, [(4, 3), (4, 4), (5, 3), (6, 3)]),
                pg(L, [(6, 0), (7, 0), (8, 0), (8, 1)]),
                pg(O, [(2, 2), (2, 3), (3, 2), (3, 3)]),
                pg(S, [(1, 0), (2, 0), (2, 1), (3, 1)]),
                pg(Z, [(0, 0), (0, 1), (1, 1), (1, 2)]),
                pg_tspin1([(5, 0), (5, 1), (5, 2), (6, 1)]),
            ])],
            required_extra: Some(J),
        },
        "DPC [L残し] TSM-SPC (S先)",
    );

    // MKO SPC has an intermediate 1-line clear at y = 1 before placing T.
    push_with_mirror(
        &mut entries,
        DpcFamily::MkoSpcJL,
        J,
        TemplateStage {
            name: "DPC [J残し] MKO-SPC",
            mirrored: false,
            priority: 190,
            base_board: Board::new(),
            phases: vec![
                TemplatePhase::new(vec![
                    pg(J, [(6, 0), (6, 1), (7, 0), (8, 0)]),
                    pg(I, [(9, 0), (9, 1), (9, 2), (9, 3)]),
                    pg(J, [(4, 0), (5, 0), (5, 1), (5, 2)]),
                    pg(L, [(0, 0), (0, 1), (1, 1), (2, 1)]),
                    pg(O, [(7, 1), (7, 2), (8, 1), (8, 2)]),
                    pg(S, [(2, 0), (3, 0), (3, 1), (4, 1)]),
                    pg(Z, [(2, 3), (3, 2), (3, 3), (4, 2)]),
                ]),
                TemplatePhase::new(vec![pg_tspin1([(1, 0), (1, 1), (1, 2), (2, 1)])]),
            ],
            required_extra: Some(J),
        },
        "DPC [L残し] MKO-SPC",
    );

    // =========================================================================
    // T EXTRA (100% PC): OSZ Ball DPC (single universal setup, 71.67% Quad)
    // Phase 0 clears row y = 1; Phase 1 places the 2nd T for a T-Spin Single.
    // =========================================================================
    push_with_mirror(
        &mut entries,
        DpcFamily::OszBallT,
        T,
        TemplateStage {
            name: "DPC [T残し] OSZボールDPC",
            mirrored: false,
            priority: 195,
            base_board: Board::new(),
            phases: vec![
                TemplatePhase::new(vec![
                    pg(I, [(0, 1), (0, 2), (0, 3), (0, 4)]),
                    pg(J, [(2, 1), (3, 1), (4, 0), (4, 1)]),
                    pg(L, [(7, 0), (7, 1), (7, 2), (8, 0)]),
                    pg(O, [(5, 0), (5, 1), (6, 0), (6, 1)]),
                    pg(T, [(0, 0), (1, 0), (1, 1), (2, 0)]),
                    pg(S, [(8, 1), (8, 2), (9, 0), (9, 1)]),
                    pg(Z, [(1, 2), (1, 3), (2, 3), (2, 4)]),
                ]),
                TemplatePhase::new(vec![pg_tspin1([(2, 1), (3, 0), (3, 1), (4, 1)])]),
            ],
            required_extra: Some(T),
        },
        "DPC [T残し] OSZボールDPC (反転)",
    );

    entries
}

/// Static catalog of all 7-piece DPC setups (22 entries including mirrors).
pub fn dpc_catalog() -> &'static [DpcEntry] {
    static CATALOG: OnceLock<Vec<DpcEntry>> = OnceLock::new();
    CATALOG.get_or_init(build_dpc_entries)
}

#[derive(Clone, Debug)]
pub struct DpcDecision {
    pub family: DpcFamily,
    pub extra: PieceKind,
    pub plan: StagePlan,
}

/// Infers whether the current empty board has 1 leftover piece from the
/// previous 7-bag (the exact DPC entry condition: `pieces_placed > 0` and
/// `pieces_placed % 7 == 6`, meaning 20 pieces = 8-line PC or 6 pieces etc.,
/// leaving 1 piece in hold or at queue head before the fresh 7-bag).
pub fn detect_dpc_extra(
    pieces_placed: u32,
    current: PieceKind,
    preview: &[PieceKind],
    hold: Option<PieceKind>,
) -> Option<PieceKind> {
    if pieces_placed == 0 {
        return None;
    }
    // After 8-line PC (20 pieces): pieces_placed % 7 == 6 -> 1 leftover piece!
    // (Also after 10-piece 4-line PC? No, 10 % 7 == 3 leaves 4 pieces.
    // Specifically `(pieces_placed % 7) == 6` is the exact 1-extra-piece DPC state!)
    if pieces_placed % 7 != 6 {
        return None;
    }
    if let Some(h) = hold {
        return Some(h);
    }
    // If hold is empty, the very first piece (`current`) is the 1 leftover
    // piece from the previous bag, followed by a fresh 7-bag in `preview`.
    if !preview.is_empty() {
        return Some(current);
    }
    None
}

/// Selects the highest-priority legal DPC setup move for the current state.
///
/// Works both on an empty board (when `expected_extra` is known from
/// [`detect_dpc_extra`]) and mid-setup (stateless partial board matching).
pub fn select_dpc_move(
    board: &Board,
    active: ActivePiece,
    preview: &[PieceKind],
    hold: Option<PieceKind>,
    can_hold: bool,
    expected_extra: Option<PieceKind>,
) -> Option<DpcDecision> {
    select_dpc_move_with_pref(board, active, preview, hold, can_hold, expected_extra, false)
}

/// Like [`select_dpc_move`], with an optional preference for mirrored setups.
pub fn select_dpc_move_with_pref(
    board: &Board,
    active: ActivePiece,
    preview: &[PieceKind],
    hold: Option<PieceKind>,
    can_hold: bool,
    expected_extra: Option<PieceKind>,
    prefer_mirror: bool,
) -> Option<DpcDecision> {
    if board.height() > 7 {
        return None;
    }
    if board.is_empty() && expected_extra.is_none() {
        return None;
    }
    // On an empty board, cap visible pieces to the exact 8 DPC Bag-1 pieces
    // (1 leftover + 7 fresh bag pieces) so Bag-2 PC pieces are never consumed.
    let capped_preview = if board.is_empty() {
        let cap = 7usize.saturating_sub(usize::from(hold.is_some()));
        &preview[..preview.len().min(cap)]
    } else {
        preview
    };
    let mut best: Option<(DpcDecision, i32)> = None;

    for entry in dpc_catalog() {
        if let Some(ex) = expected_extra
            && entry.extra != ex
        {
            continue;
        }
        // On an empty board, require at least 5 goals (full visibility for
        // NEXT 5) or full completion when 8 pieces are visible.
        let visible_total = 1 + capped_preview.len() + usize::from(hold.is_some());
        let allow_partial = !board.is_empty() || visible_total < 8;
        let Some(plan) = plan_stage(
            &entry.stage,
            board,
            active,
            capped_preview,
            hold,
            can_hold,
            None,
            allow_partial,
        ) else {
            continue;
        };
        // On an empty board with short preview, require placing at least 4
        // pieces cleanly so we don't commit to an unbuildable DPC.
        if board.is_empty() && !plan.completes_stage && plan.goals_placed < 4 {
            continue;
        }
        let eff_priority = if prefer_mirror && entry.stage.mirrored {
            plan.priority + 3
        } else {
            plan.priority
        };
        let candidate = DpcDecision {
            family: entry.family,
            extra: entry.extra,
            plan,
        };
        let better = match &best {
            None => true,
            Some((prev, prev_priority)) => (
                candidate.plan.completes_stage,
                eff_priority,
                candidate.plan.goals_placed,
            ) > (
                prev.plan.completes_stage,
                *prev_priority,
                prev.plan.goals_placed,
            ),
        };
        if better {
            best = Some((candidate, eff_priority));
        }
    }
    best.map(|(dec, _)| dec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::movegen::spawn_piece;
    use crate::pc_solver::{PcSolverConfig, solve_pc};
    use intetrigence_core::{ALL_PIECES, Bag};

    #[test]
    fn every_dpc_setup_is_reachable_and_leaves_clean_12_cell_pc_board() {
        for entry in dpc_catalog() {
            // Build a valid piece ordering for phase 0 (bottom-up, T last)
            // followed by phase 1 (if any).
            let mut order: Vec<PieceKind> = Vec::new();
            for (p_idx, phase) in entry.stage.phases.iter().enumerate() {
                let mut indexed: Vec<(i32, bool, PieceKind)> = phase
                    .goals
                    .iter()
                    .map(|g| {
                        let min_y = g.cells.iter().map(|&(_, y)| y).min().unwrap_or(0);
                        let is_t_finisher = g.min_spin.is_some();
                        (min_y, is_t_finisher, g.kind)
                    })
                    .collect();
                indexed.sort_by_key(|&(min_y, is_t, _)| (is_t, min_y));
                let _ = p_idx;
                for (_, _, k) in indexed {
                    order.push(k);
                }
            }
            assert_eq!(
                order.len(),
                8,
                "DPC `{}` should use 8 pieces",
                entry.stage.name
            );
            let plan = plan_stage(
                &entry.stage,
                &Board::new(),
                spawn_piece(order[0]),
                &order[1..],
                None,
                true,
                None,
                false,
            );
            assert!(
                plan.is_some(),
                "DPC `{}` failed Movegen verification!",
                entry.stage.name
            );
            let plan = plan.unwrap();
            assert!(
                plan.completes_stage,
                "DPC `{}` did not complete",
                entry.stage.name
            );
            // Replay and verify residual board has exactly 12 cells (2 lines cleared -> 4L PC left)
            // and at least 1 T-Spin executed!
            let mut board = Board::new();
            let mut total_lines = 0u32;
            let mut saw_tspin = false;
            for mv in &plan.line {
                board
                    .place(
                        mv.piece,
                        mv.placement.piece.rotation,
                        mv.placement.piece.x,
                        mv.placement.piece.y,
                    )
                    .expect("DPC move must be legal");
                let cl = board.clear_lines();
                total_lines += u32::from(cl.lines);
                if mv.piece == PieceKind::T
                    && mv.placement.spin != intetrigence_core::SpinType::None
                    && cl.lines >= 1
                {
                    saw_tspin = true;
                }
            }
            let residual_cells: u32 = (0..Board::HEIGHT)
                .map(|y| board.row(y).count_ones())
                .sum();
            assert!(saw_tspin, "DPC `{}` did not execute T-Spin", entry.stage.name);
            assert!(
                total_lines == 1 || total_lines == 2,
                "DPC/SPC `{}` should clear 1 or 2 lines in Bag 1, cleared {total_lines}",
                entry.stage.name
            );
            let remaining_pc_lines = 6 - total_lines;
            assert_eq!(
                residual_cells + 28,
                remaining_pc_lines * 10,
                "DPC/SPC `{}` should leave a 6-line PC residual (lines={total_lines}, residual={residual_cells})",
                entry.stage.name
            );
            // Also verify `pc_solver` solves the 6-line PC completion from this residual board!
            let pc = solve_pc(
                &board,
                spawn_piece(ALL_PIECES[0]),
                &ALL_PIECES[1..],
                None,
                true,
                PcSolverConfig::default(),
            );
            assert!(
                pc.is_some(),
                "DPC `{}` residual board was not solved by pc_solver!",
                entry.stage.name
            );
            assert_eq!(
                pc.unwrap().lines_cleared + total_lines,
                6,
                "DPC `{}` should total 6 lines",
                entry.stage.name
            );
        }
    }

    #[test]
    fn dpc_covers_all_7_extra_pieces_with_random_bags() {
        for &extra in &ALL_PIECES {
            let mut successes = 0usize;
            for seed in 1u64..=20 {
                let mut bag = Bag::new(seed * 31 + extra.index() as u64 + 7);
                let bag1: Vec<PieceKind> = (0..7).map(|_| bag.next_piece()).collect();
                let dec = select_dpc_move(
                    &Board::new(),
                    spawn_piece(bag1[0]),
                    &bag1[1..],
                    Some(extra),
                    true,
                    Some(extra),
                );
                if let Some(d) = dec
                    && d.plan.completes_stage
                {
                    successes += 1;
                }
            }
            assert!(
                successes >= 18,
                "expected near-100% DPC Bag-1 coverage for extra {extra:?}, got {successes}/20"
            );
        }
    }
}
