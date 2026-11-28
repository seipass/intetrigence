//! Opening template book: **Honey Cup (はちみつ砲)**, **OJI Honey Cup (伯父蜜砲)**,
//! and **Stray Cannon (迷走砲)**.
//!
//! All coordinates are extracted verbatim from the HardDrop Wiki primary setup
//! diagrams (`Honey_Cup`, `OJI_Honey_Cup`, `Stray_Cannon`) and verified in unit
//! tests against `intetrigence-core` + `Movegen` for SRS+/180° reachability,
//! exact TST (`SpinType::Full`, 3 lines) execution, and 5,040/5,040 (100.00%)
//! Bag-1 coverage.

use std::sync::OnceLock;

use intetrigence_core::{ActivePiece, Board, PieceKind};

use crate::template::{
    PieceGoal, StagePlan, TemplatePhase, TemplateStage, infer_missing_bag_piece, plan_stage,
};

/// High-level opener family tag for human-readable annotations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpenerFamily {
    HoneyCup,
    OjiHoneyCup,
    StrayCannon,
}

impl OpenerFamily {
    pub const fn japanese_name(self) -> &'static str {
        match self {
            Self::HoneyCup => "はちみつ砲",
            Self::OjiHoneyCup => "伯父蜜砲 (OJIはちみつ砲)",
            Self::StrayCannon => "迷走砲",
        }
    }
}

/// One opener stage together with its family metadata and bag number (1 or 2).
#[derive(Clone, Debug)]
pub struct OpenerEntry {
    pub family: OpenerFamily,
    pub bag: u8,
    pub stage: TemplateStage,
}

fn pg(kind: PieceKind, cells: [(i32, i32); 4]) -> PieceGoal {
    PieceGoal::new(kind, cells)
}

fn pg_tst(cells: [(i32, i32); 4]) -> PieceGoal {
    PieceGoal::new(PieceKind::T, cells).with_full_spin(3)
}

fn build_board(goals: &[PieceGoal]) -> Board {
    let mut b = Board::new();
    for g in goals {
        for &(x, y) in &g.cells {
            b.set_cell(x as usize, y as usize, intetrigence_core::Cell::Block);
        }
    }
    b
}

fn honey_cup_bag1_goals() -> Vec<PieceGoal> {
    use PieceKind::*;
    vec![
        pg(I, [(0, 0), (1, 0), (2, 0), (3, 0)]),
        pg(L, [(0, 1), (1, 1), (2, 1), (2, 2)]),
        pg(S, [(0, 2), (1, 2), (1, 3), (2, 3)]),
        pg(Z, [(4, 1), (5, 0), (5, 1), (6, 0)]),
        pg(T, [(6, 1), (7, 0), (7, 1), (7, 2)]),
        pg(O, [(8, 0), (8, 1), (9, 0), (9, 1)]),
        pg(J, [(8, 2), (9, 2), (9, 3), (9, 4)]),
    ]
}

fn oji_honey_cup_bag1_goals() -> Vec<PieceGoal> {
    use PieceKind::*;
    vec![
        pg(O, [(0, 0), (0, 1), (1, 0), (1, 1)]),
        pg(J, [(0, 2), (1, 2), (1, 3), (1, 4)]),
        pg(I, [(2, 0), (3, 0), (4, 0), (5, 0)]),
        pg(L, [(2, 1), (3, 1), (4, 1), (4, 2)]),
        pg(S, [(2, 2), (3, 2), (3, 3), (4, 3)]),
        pg(Z, [(6, 1), (7, 0), (7, 1), (8, 0)]),
        pg(T, [(8, 1), (9, 0), (9, 1), (9, 2)]),
    ]
}

fn stray_cannon_bag1_goals() -> Vec<PieceGoal> {
    use PieceKind::*;
    // Left version: Z is kept in hold.
    vec![
        pg(I, [(0, 0), (0, 1), (0, 2), (0, 3)]),
        pg(L, [(1, 0), (1, 1), (1, 2), (2, 0)]),
        pg(S, [(2, 1), (2, 2), (3, 0), (3, 1)]),
        pg(T, [(4, 0), (4, 1), (4, 2), (5, 1)]),
        pg(J, [(6, 0), (7, 0), (7, 1), (7, 2)]),
        pg(O, [(8, 0), (8, 1), (9, 0), (9, 1)]),
    ]
}

fn push_with_mirror(
    entries: &mut Vec<OpenerEntry>,
    family: OpenerFamily,
    bag: u8,
    stage: TemplateStage,
    mirrored_name: &'static str,
) {
    let mir = stage.mirrored_clone(mirrored_name);
    entries.push(OpenerEntry { family, bag, stage });
    entries.push(OpenerEntry {
        family,
        bag,
        stage: mir,
    });
}

fn build_opener_entries() -> Vec<OpenerEntry> {
    use PieceKind::*;
    let mut entries = Vec::new();

    // =========================================================================
    // BAG 1 OPENERS (Honey Cup, Stray Cannon, OJI Honey Cup; 100% 5040-bag cover)
    // =========================================================================
    let hc1_goals = honey_cup_bag1_goals();
    let hc1_board = build_board(&hc1_goals);
    push_with_mirror(
        &mut entries,
        OpenerFamily::HoneyCup,
        1,
        TemplateStage {
            name: "はちみつ砲 (1巡目)",
            mirrored: false,
            priority: 100, // 96-100% 3rd-bag PC from ideal 2nd bag
            base_board: Board::new(),
            phases: vec![TemplatePhase::new(hc1_goals)],
            required_extra: None,
        },
        "はちみつ砲 (1巡目・反転)",
    );

    let sc1_goals = stray_cannon_bag1_goals();
    let sc1_board = build_board(&sc1_goals);
    push_with_mirror(
        &mut entries,
        OpenerFamily::StrayCannon,
        1,
        TemplateStage {
            name: "迷走砲 (1巡目・Zホールド)",
            mirrored: false,
            priority: 95, // 97.94% PC on J>O ideal route, 90% mirror cover
            base_board: Board::new(),
            phases: vec![TemplatePhase::new(sc1_goals).with_hold(Z)],
            required_extra: None,
        },
        "迷走砲 (1巡目・Sホールド・反転)",
    );

    let oji1_goals = oji_honey_cup_bag1_goals();
    let oji1_board = build_board(&oji1_goals);
    push_with_mirror(
        &mut entries,
        OpenerFamily::OjiHoneyCup,
        1,
        TemplateStage {
            name: "伯父蜜砲 (1巡目)",
            mirrored: false,
            priority: 90,
            base_board: Board::new(),
            phases: vec![TemplatePhase::new(oji1_goals)],
            required_extra: None,
        },
        "伯父蜜砲 (1巡目・反転)",
    );

    // =========================================================================
    // BAG 2: HONEY CUP (All 10 HardDrop Wiki 2nd-bag routes -> TST -> 8L PC)
    // =========================================================================
    let hc_tst = [(3, 1), (3, 2), (3, 3), (4, 2)];
    let hc_z = [(4, 3), (5, 2), (5, 3), (6, 2)];
    let hc_bag2_defs: &[(&'static str, &'static str, i32, Vec<PieceGoal>)] = &[
        // Ideal 3 stacks (identical 96-100% PC residual board)
        (
            "はちみつ砲 2巡目 理想A (SZO)",
            "はちみつ砲 2巡目 理想A (反転)",
            200,
            vec![
                pg(I, [(0, 6), (1, 6), (2, 6), (3, 6)]),
                pg(J, [(0, 3), (0, 4), (0, 5), (1, 5)]),
                pg(L, [(6, 3), (7, 3), (8, 3), (8, 4)]),
                pg(O, [(6, 4), (6, 5), (7, 4), (7, 5)]),
                pg(S, [(1, 4), (2, 4), (2, 5), (3, 5)]),
                pg(Z, hc_z),
                pg_tst(hc_tst),
            ],
        ),
        (
            "はちみつ砲 2巡目 理想B (J屋根)",
            "はちみつ砲 2巡目 理想B (反転)",
            198,
            vec![
                pg(I, [(0, 3), (0, 4), (0, 5), (0, 6)]),
                pg(J, [(1, 6), (2, 6), (3, 5), (3, 6)]),
                pg(L, [(6, 3), (6, 4), (6, 5), (7, 3)]),
                pg(O, [(1, 4), (1, 5), (2, 4), (2, 5)]),
                pg(S, [(7, 4), (7, 5), (8, 3), (8, 4)]),
                pg(Z, hc_z),
                pg_tst(hc_tst),
            ],
        ),
        (
            "はちみつ砲 2巡目 理想C (IL先)",
            "はちみつ砲 2巡目 理想C (反転)",
            196,
            vec![
                pg(I, [(0, 3), (0, 4), (0, 5), (0, 6)]),
                pg(J, [(6, 3), (6, 4), (6, 5), (7, 5)]),
                pg(L, [(1, 5), (1, 6), (2, 6), (3, 6)]),
                pg(O, [(7, 3), (7, 4), (8, 3), (8, 4)]),
                pg(S, [(1, 4), (2, 4), (2, 5), (3, 5)]),
                pg(Z, hc_z),
                pg_tst(hc_tst),
            ],
        ),
        // 7 secondary PC-capable stacks from HardDrop Wiki
        (
            "はちみつ砲 2巡目 準理想1 (IL縦)",
            "はちみつ砲 2巡目 準理想1 (反転)",
            170,
            vec![
                pg(I, [(0, 3), (0, 4), (0, 5), (0, 6)]),
                pg(J, [(6, 3), (6, 4), (6, 5), (7, 5)]),
                pg(L, [(0, 7), (1, 5), (1, 6), (1, 7)]),
                pg(O, [(7, 3), (7, 4), (8, 3), (8, 4)]),
                pg(S, [(1, 4), (2, 4), (2, 5), (3, 5)]),
                pg(Z, hc_z),
                pg_tst(hc_tst),
            ],
        ),
        (
            "はちみつ砲 2巡目 準理想2 (右J縦)",
            "はちみつ砲 2巡目 準理想2 (反転)",
            168,
            vec![
                pg(I, [(0, 3), (0, 4), (0, 5), (0, 6)]),
                pg(J, [(8, 5), (9, 5), (9, 6), (9, 7)]),
                pg(L, [(6, 3), (7, 3), (8, 3), (8, 4)]),
                pg(O, [(6, 4), (6, 5), (7, 4), (7, 5)]),
                pg(S, [(1, 4), (2, 4), (2, 5), (3, 5)]),
                pg(Z, hc_z),
                pg_tst(hc_tst),
            ],
        ),
        (
            "はちみつ砲 2巡目 準理想3 (左LI)",
            "はちみつ砲 2巡目 準理想3 (反転)",
            166,
            vec![
                pg(I, [(0, 5), (1, 5), (2, 5), (3, 5)]),
                pg(J, [(6, 3), (6, 4), (6, 5), (7, 5)]),
                pg(L, [(0, 3), (0, 4), (1, 4), (2, 4)]),
                pg(O, [(7, 3), (7, 4), (8, 3), (8, 4)]),
                pg(S, [(7, 6), (7, 7), (8, 5), (8, 6)]),
                pg(Z, hc_z),
                pg_tst(hc_tst),
            ],
        ),
        (
            "はちみつ砲 2巡目 準理想4 (左O右I)",
            "はちみつ砲 2巡目 準理想4 (反転)",
            164,
            vec![
                pg(I, [(8, 3), (8, 4), (8, 5), (8, 6)]),
                pg(J, [(0, 3), (0, 4), (0, 5), (1, 5)]),
                pg(L, [(6, 3), (6, 4), (6, 5), (7, 3)]),
                pg(O, [(0, 6), (0, 7), (1, 6), (1, 7)]),
                pg(S, [(1, 4), (2, 4), (2, 5), (3, 5)]),
                pg(Z, hc_z),
                pg_tst(hc_tst),
            ],
        ),
        (
            "はちみつ砲 2巡目 準理想5 (右JO)",
            "はちみつ砲 2巡目 準理想5 (反転)",
            162,
            vec![
                pg(I, [(0, 3), (0, 4), (0, 5), (0, 6)]),
                pg(J, [(8, 3), (8, 4), (8, 5), (9, 5)]),
                pg(L, [(6, 3), (6, 4), (6, 5), (7, 3)]),
                pg(O, [(8, 6), (8, 7), (9, 6), (9, 7)]),
                pg(S, [(1, 4), (2, 4), (2, 5), (3, 5)]),
                pg(Z, hc_z),
                pg_tst(hc_tst),
            ],
        ),
        (
            "はちみつ砲 2巡目 準理想6 (中I右L)",
            "はちみつ砲 2巡目 準理想6 (反転)",
            160,
            vec![
                pg(I, [(6, 3), (6, 4), (6, 5), (6, 6)]),
                pg(J, [(0, 3), (0, 4), (0, 5), (1, 5)]),
                pg(L, [(7, 5), (8, 5), (9, 5), (9, 6)]),
                pg(O, [(7, 3), (7, 4), (8, 3), (8, 4)]),
                pg(S, [(1, 4), (2, 4), (2, 5), (3, 5)]),
                pg(Z, hc_z),
                pg_tst(hc_tst),
            ],
        ),
        (
            "はちみつ砲 2巡目 準理想7 (左LI右OS)",
            "はちみつ砲 2巡目 準理想7 (反転)",
            158,
            vec![
                pg(I, [(0, 5), (1, 5), (2, 5), (3, 5)]),
                pg(J, [(6, 3), (6, 4), (7, 3), (8, 3)]),
                pg(L, [(0, 3), (0, 4), (1, 4), (2, 4)]),
                pg(O, [(6, 5), (6, 6), (7, 5), (7, 6)]),
                pg(S, [(7, 4), (8, 4), (8, 5), (9, 5)]),
                pg(Z, hc_z),
                pg_tst(hc_tst),
            ],
        ),
    ];

    for (name, mir_name, priority, goals) in hc_bag2_defs {
        push_with_mirror(
            &mut entries,
            OpenerFamily::HoneyCup,
            2,
            TemplateStage {
                name,
                mirrored: false,
                priority: *priority,
                base_board: hc1_board.clone(),
                phases: vec![TemplatePhase::new(goals.clone())],
                required_extra: None,
            },
            mir_name,
        );
    }

    // =========================================================================
    // BAG 2: OJI HONEY CUP (A: O>J, B: J>O -> 100% TST -> 8L PC)
    // =========================================================================
    let oji_tst = [(5, 1), (5, 2), (5, 3), (6, 2)];
    let oji_z = [(6, 3), (7, 2), (7, 3), (8, 2)];
    let oji_s = [(3, 4), (4, 4), (4, 5), (5, 5)];
    let oji_bag2_defs: &[(&'static str, &'static str, i32, Vec<PieceGoal>)] = &[
        (
            "伯父蜜砲 2巡目 A (O>J)",
            "伯父蜜砲 2巡目 A (反転)",
            195,
            vec![
                pg(I, [(0, 3), (0, 4), (0, 5), (0, 6)]),
                pg(J, [(8, 5), (9, 5), (9, 6), (9, 7)]),
                pg(L, [(1, 5), (2, 3), (2, 4), (2, 5)]),
                pg(O, [(8, 3), (8, 4), (9, 3), (9, 4)]),
                pg(S, oji_s),
                pg(Z, oji_z),
                pg_tst(oji_tst),
            ],
        ),
        (
            "伯父蜜砲 2巡目 B (J>O)",
            "伯父蜜砲 2巡目 B (反転)",
            190,
            vec![
                pg(I, [(2, 3), (2, 4), (2, 5), (2, 6)]),
                pg(J, [(0, 3), (0, 4), (0, 5), (1, 5)]),
                pg(L, [(8, 3), (8, 4), (8, 5), (9, 3)]),
                pg(O, [(0, 6), (0, 7), (1, 6), (1, 7)]),
                pg(S, oji_s),
                pg(Z, oji_z),
                pg_tst(oji_tst),
            ],
        ),
    ];
    for (name, mir_name, priority, goals) in oji_bag2_defs {
        push_with_mirror(
            &mut entries,
            OpenerFamily::OjiHoneyCup,
            2,
            TemplateStage {
                name,
                mirrored: false,
                priority: *priority,
                base_board: oji1_board.clone(),
                phases: vec![TemplatePhase::new(goals.clone())],
                required_extra: None,
            },
            mir_name,
        );
    }

    // =========================================================================
    // BAG 2: STRAY CANNON (All 8 HardDrop Wiki 2nd-bag routes -> TST -> 8L PC)
    // =========================================================================
    let sc_tst = [(5, 2), (6, 1), (6, 2), (6, 3)];
    let sc_l = [(3, 2), (3, 3), (4, 3), (5, 3)];
    let sc_lz_right = [(7, 3), (8, 2), (8, 3), (9, 2)];
    let sc_bag2_defs: &[(&'static str, &'static str, i32, Vec<PieceGoal>)] = &[
        // 1. J>O (97.94% PC, Standard Ideal)
        (
            "迷走砲 2巡目 理想 (J>O 97.9%PC)",
            "迷走砲 2巡目 理想 (反転 97.9%PC)",
            210,
            vec![
                pg(I, [(9, 3), (9, 4), (9, 5), (9, 6)]),
                pg(J, [(7, 4), (8, 4), (8, 5), (8, 6)]),
                pg(L, sc_l),
                pg(Z, sc_lz_right),
                pg(O, [(6, 5), (6, 6), (7, 5), (7, 6)]),
                pg(S, [(0, 4), (0, 5), (1, 3), (1, 4)]),
                pg(Z, [(2, 3), (2, 4), (3, 4), (3, 5)]),
                pg_tst(sc_tst),
            ],
        ),
        // 2. S>O IZ>J (85.28% PC, Extra)
        (
            "迷走砲 2巡目 (S>O IZ>J 85.3%PC)",
            "迷走砲 2巡目 (S>O IZ>J 反転)",
            195,
            vec![
                pg(I, [(9, 3), (9, 4), (9, 5), (9, 6)]),
                pg(J, [(8, 5), (8, 6), (8, 7), (9, 7)]),
                pg(L, sc_l),
                pg(Z, sc_lz_right),
                pg(O, [(1, 3), (1, 4), (2, 3), (2, 4)]),
                pg(S, [(2, 5), (2, 6), (3, 4), (3, 5)]),
                pg(Z, [(6, 5), (7, 4), (7, 5), (8, 4)]),
                pg_tst(sc_tst),
            ],
        ),
        // 3. S>J (84.25% PC, Standard)
        (
            "迷走砲 2巡目 標準 (S>J 84.3%PC)",
            "迷走砲 2巡目 標準 (S>J 反転)",
            192,
            vec![
                pg(I, [(9, 2), (9, 3), (9, 4), (9, 5)]),
                pg(J, [(6, 5), (7, 5), (8, 4), (8, 5)]),
                pg(L, sc_l),
                pg(Z, [(0, 4), (1, 3), (1, 4), (2, 3)]),
                pg(O, [(2, 4), (2, 5), (3, 4), (3, 5)]),
                pg(S, [(7, 3), (7, 4), (8, 2), (8, 3)]),
                pg(Z, [(1, 5), (1, 6), (2, 6), (2, 7)]),
                pg_tst(sc_tst),
            ],
        ),
        // 4. O>SJ (70.63% PC, Standard)
        (
            "迷走砲 2巡目 標準 (O>SJ 70.6%PC)",
            "迷走砲 2巡目 標準 (O>SJ 反転)",
            180,
            vec![
                pg(I, [(9, 3), (9, 4), (9, 5), (9, 6)]),
                pg(J, [(1, 5), (1, 6), (1, 7), (2, 7)]),
                pg(L, sc_l),
                pg(Z, sc_lz_right),
                pg(O, [(1, 3), (1, 4), (2, 3), (2, 4)]),
                pg(S, [(2, 5), (2, 6), (3, 4), (3, 5)]),
                pg(Z, [(6, 5), (7, 4), (7, 5), (8, 4)]),
                pg_tst(sc_tst),
            ],
        ),
        // 5-8. J>I (53.41% PC, 4 left-side variations)
        (
            "迷走砲 2巡目 補完A (J>I 53.4%PC)",
            "迷走砲 2巡目 補完A (J>I 反転)",
            165,
            vec![
                pg(I, [(6, 5), (7, 5), (8, 5), (9, 5)]),
                pg(J, [(7, 4), (8, 4), (9, 3), (9, 4)]),
                pg(L, sc_l),
                pg(Z, sc_lz_right),
                pg(O, [(1, 5), (1, 6), (2, 5), (2, 6)]),
                pg(S, [(0, 4), (0, 5), (1, 3), (1, 4)]),
                pg(Z, [(2, 3), (2, 4), (3, 4), (3, 5)]),
                pg_tst(sc_tst),
            ],
        ),
        (
            "迷走砲 2巡目 補完B (J>I 53.4%PC)",
            "迷走砲 2巡目 補完B (J>I 反転)",
            164,
            vec![
                pg(I, [(6, 5), (7, 5), (8, 5), (9, 5)]),
                pg(J, [(7, 4), (8, 4), (9, 3), (9, 4)]),
                pg(L, sc_l),
                pg(Z, sc_lz_right),
                pg(O, [(2, 4), (2, 5), (3, 4), (3, 5)]),
                pg(S, [(0, 5), (1, 5), (1, 6), (2, 6)]),
                pg(Z, [(0, 4), (1, 3), (1, 4), (2, 3)]),
                pg_tst(sc_tst),
            ],
        ),
        (
            "迷走砲 2巡目 補完C (J>I 53.4%PC)",
            "迷走砲 2巡目 補完C (J>I 反転)",
            163,
            vec![
                pg(I, [(6, 5), (7, 5), (8, 5), (9, 5)]),
                pg(J, [(7, 4), (8, 4), (9, 3), (9, 4)]),
                pg(L, sc_l),
                pg(Z, sc_lz_right),
                pg(O, [(1, 3), (1, 4), (2, 3), (2, 4)]),
                pg(S, [(2, 5), (2, 6), (3, 4), (3, 5)]),
                pg(Z, [(0, 4), (0, 5), (1, 5), (1, 6)]),
                pg_tst(sc_tst),
            ],
        ),
        (
            "迷走砲 2巡目 補完D (J>I 53.4%PC)",
            "迷走砲 2巡目 補完D (J>I 反転)",
            162,
            vec![
                pg(I, [(6, 5), (7, 5), (8, 5), (9, 5)]),
                pg(J, [(7, 4), (8, 4), (9, 3), (9, 4)]),
                pg(L, sc_l),
                pg(Z, sc_lz_right),
                pg(O, [(0, 4), (0, 5), (1, 4), (1, 5)]),
                pg(S, [(1, 3), (2, 3), (2, 4), (3, 4)]),
                pg(Z, [(1, 6), (2, 5), (2, 6), (3, 5)]),
                pg_tst(sc_tst),
            ],
        ),
    ];

    for (name, mir_name, priority, goals) in sc_bag2_defs {
        push_with_mirror(
            &mut entries,
            OpenerFamily::StrayCannon,
            2,
            TemplateStage {
                name,
                mirrored: false,
                priority: *priority,
                base_board: sc1_board.clone(),
                phases: vec![TemplatePhase::new(goals.clone())],
                required_extra: None,
            },
            mir_name,
        );
    }

    entries
}

/// Returns the static catalog of all Honey Cup, OJI Honey Cup, and Stray Cannon
/// Bag-1 and Bag-2 stages (including mirrored orientations).
pub fn opener_catalog() -> &'static [OpenerEntry] {
    static CATALOG: OnceLock<Vec<OpenerEntry>> = OnceLock::new();
    CATALOG.get_or_init(build_opener_entries)
}

/// Planned move from the opening book, annotated with the opener family and
/// stage name.
#[derive(Clone, Debug)]
pub struct OpenerDecision {
    pub family: OpenerFamily,
    pub bag: u8,
    pub plan: StagePlan,
}

/// Attempts to plan the next legal move using the Honey Cup / OJI Honey Cup /
/// Stray Cannon opening book.
///
/// Prefers stages that can be *completed* within the visible queue (plus the
/// deduced 7th Bag-1 piece when `pieces_placed == 0` and 5 preview pieces are
/// visible), ranked by stage priority (PC% / ideal route), and falls back to
/// partial progress on already-started stages when the preview is shorter than
/// the remaining pieces of the bag.
pub fn select_opener_move(
    board: &Board,
    active: ActivePiece,
    preview: &[PieceKind],
    hold: Option<PieceKind>,
    can_hold: bool,
    pieces_placed: u32,
) -> Option<OpenerDecision> {
    select_opener_move_with_pref(board, active, preview, hold, can_hold, pieces_placed, false)
}

/// Like [`select_opener_move`], with an optional preference for Stray Cannon
/// and mirrored orientations (useful in self-play so both players play
/// authentic, distinct human styles instead of identical deterministic mirrors).
pub fn select_opener_move_with_pref(
    board: &Board,
    active: ActivePiece,
    preview: &[PieceKind],
    hold: Option<PieceKind>,
    can_hold: bool,
    pieces_placed: u32,
    prefer_alt: bool,
) -> Option<OpenerDecision> {
    // Only invoke the opener book on empty-board bag starts or partial opener
    // boards without garbage.
    if board.height() > 9 {
        return None;
    }
    let inferred = infer_missing_bag_piece(pieces_placed, active.kind, preview, hold);
    // On an empty board (Bag 1 start), cap the visible queue to the first bag
    // (7 pieces total) so Bag-1 planning never consumes pieces from Bag 2.
    let bag1_preview = if board.is_empty() {
        let cap = 6usize.saturating_sub(usize::from(hold.is_some()));
        &preview[..preview.len().min(cap)]
    } else {
        preview
    };
    let mut best: Option<(OpenerDecision, i32)> = None;

    for entry in opener_catalog() {
        // When the board is empty, only consider Bag 1 openers.
        if board.is_empty() && entry.bag != 1 {
            continue;
        }
        let use_preview = if entry.bag == 1 && board.is_empty() {
            bag1_preview
        } else {
            preview
        };
        // When the board is non-empty, allow partial progress if preview < 7
        // (e.g. NEXT 5 during Bag 2).
        let allow_partial = !board.is_empty();
        let Some(plan) = plan_stage(
            &entry.stage,
            board,
            active,
            use_preview,
            hold,
            can_hold,
            inferred,
            allow_partial,
        ) else {
            continue;
        };
        let eff_priority = if prefer_alt {
            plan.priority
                + if entry.bag == 1 && entry.family == OpenerFamily::StrayCannon {
                    20
                } else {
                    0
                }
                + if entry.stage.mirrored { 3 } else { 0 }
        } else {
            plan.priority
        };
        let candidate = OpenerDecision {
            family: entry.family,
            bag: entry.bag,
            plan,
        };
        let better = match &best {
            None => true,
            Some((prev, prev_priority)) => {
                // Prioritize:
                // 1. Bag 2 over Bag 1 when already at Bag-1 completion board.
                // 2. Completing the stage over partial progress.
                // 3. Higher effective priority (higher PC% route / style preference).
                // 4. More goals placed within the visible queue.
                (
                    candidate.bag,
                    candidate.plan.completes_stage,
                    eff_priority,
                    candidate.plan.goals_placed,
                ) > (
                    prev.bag,
                    prev.plan.completes_stage,
                    *prev_priority,
                    prev.plan.goals_placed,
                )
            }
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
    use intetrigence_core::ALL_PIECES;

    fn next_permutation(a: &mut [PieceKind]) -> bool {
        let mut i = a.len() - 1;
        while i > 0 && a[i - 1] >= a[i] {
            i -= 1;
        }
        if i == 0 {
            return false;
        }
        let mut j = a.len() - 1;
        while a[j] <= a[i - 1] {
            j -= 1;
        }
        a.swap(i - 1, j);
        a[i..].reverse();
        true
    }

    #[test]
    fn every_opener_stage_is_reachable_and_executes_exact_tst() {
        // Construct a bag containing every piece needed by the stage in a valid
        // build order, verifying that `plan_stage` actually completes every
        // single Bag-1 and Bag-2 stage (including mirrors!) using real Movegen.
        for entry in opener_catalog() {
            // Sort non-T pieces bottom-up by minimum y so gravity supports work,
            // and place T (the TST finisher in Bag 2) last!
            let mut indexed: Vec<(i32, bool, PieceKind)> = entry.stage.phases[0]
                .goals
                .iter()
                .map(|g| {
                    let min_y = g.cells.iter().map(|&(_, y)| y).min().unwrap_or(0);
                    let is_tst = g.min_lines >= 3;
                    (min_y, is_tst, g.kind)
                })
                .collect();
            indexed.sort_by_key(|&(min_y, is_tst, _)| (is_tst, min_y));
            let mut needed: Vec<PieceKind> = indexed.into_iter().map(|(_, _, k)| k).collect();
            if let Some(hold_p) = entry.stage.phases[0].keep_in_hold {
                needed.push(hold_p);
            }
            let current = needed[0];
            let preview = &needed[1..];
            let plan = plan_stage(
                &entry.stage,
                &entry.stage.base_board,
                spawn_piece(current),
                preview,
                None,
                true,
                None,
                false,
            );
            assert!(
                plan.is_some(),
                "stage `{}` (bag {}) failed Movegen verification!",
                entry.stage.name,
                entry.bag
            );
            let plan = plan.unwrap();
            assert!(
                plan.completes_stage,
                "stage `{}` did not complete",
                entry.stage.name
            );
            if entry.bag == 2 {
                // Verify that the planned line includes a Full T-Spin Triple!
                let mut board = entry.stage.base_board.clone();
                let mut saw_tst = false;
                for mv in &plan.line {
                    board
                        .place(
                            mv.piece,
                            mv.placement.piece.rotation,
                            mv.placement.piece.x,
                            mv.placement.piece.y,
                        )
                        .expect("planned move must be legal");
                    let cl = board.clear_lines();
                    if mv.piece == PieceKind::T
                        && mv.placement.spin == intetrigence_core::SpinType::Full
                        && cl.lines == 3
                    {
                        saw_tst = true;
                    }
                }
                assert!(
                    saw_tst,
                    "Bag-2 stage `{}` did not execute a Full TST!",
                    entry.stage.name
                );
            }
        }
    }

    #[test]
    fn honey_cup_and_stray_cannon_cover_all_5040_bag1_permutations() {
        let mut bag = ALL_PIECES;
        let mut total = 0usize;
        let mut covered = 0usize;
        let mut by_family = [0usize; 3];
        loop {
            total += 1;
            let decision = select_opener_move(
                &Board::new(),
                spawn_piece(bag[0]),
                &bag[1..],
                None,
                true,
                0,
            );
            if let Some(dec) = decision {
                assert!(dec.plan.completes_stage);
                covered += 1;
                match dec.family {
                    OpenerFamily::HoneyCup => by_family[0] += 1,
                    OpenerFamily::OjiHoneyCup => by_family[1] += 1,
                    OpenerFamily::StrayCannon => by_family[2] += 1,
                }
            }
            if !next_permutation(&mut bag) {
                break;
            }
        }
        assert_eq!(total, 5040);
        assert_eq!(
            covered, 5040,
            "expected 100% Bag-1 coverage across Honey Cup + Stray Cannon, got {covered}/5040 (by family: {by_family:?})"
        );
    }

    #[test]
    fn next5_with_deduced_7th_piece_still_covers_all_5040_bag1_permutations() {
        // Real TETR.IO visibility: only current + 5 preview pieces (6 total).
        let mut bag = ALL_PIECES;
        let mut covered = 0usize;
        loop {
            let decision = select_opener_move(
                &Board::new(),
                spawn_piece(bag[0]),
                &bag[1..6],
                None,
                true,
                0,
            );
            if let Some(dec) = decision {
                if dec.plan.completes_stage {
                    covered += 1;
                }
            }
            if !next_permutation(&mut bag) {
                break;
            }
        }
        assert_eq!(covered, 5040);
    }
}
