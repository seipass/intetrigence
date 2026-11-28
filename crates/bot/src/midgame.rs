//! Comprehensive midgame template & donation recognizer for human-reference play.
//!
//! Recognizes and scores virtually every practical modern Tetris midgame setup
//! and donation pattern via a unified, bitboard-fast **multi-T virtual cutout &
//! chain classifier** verified against HardDrop Wiki canonical diagrams:
//!
//! - **Donations**: Clean Well Donation, Downstack Donation (掘りドネイト),
//!   STMB Cave, Shachiku Train (社畜トレイン), Kaidan (階段), Floating TSD,
//!   Parapet / Anchor Set.
//! - **Multi-T Cannons**: King Crimson (`TST → STSD`), Trinity (`TSD×3` / `STD`),
//!   DT Cannon (`TSD → TST`), TD / C-Spin / BT (`TST → TSD`), STSD (`TSD×2`
//!   via TST kick), Imperial Cross (`TSD×2` cross cavity), Fractal (2-layer TSD),
//!   Cut Copy (千鳥格子), Yoshihiro SD (`TSS → TSD`), Midgame TST, Polymer TSD
//!   (Fin / Iso).
//! - **Stacking Architectures**: LST Stacking, ST Stacking, 6-3 Stacking,
//!   9-0 Side-Well Stacking, and Checkerboard Parity.
//! - **Uncapped Setup Potential**: Recognizes clean TST/STSD/DT/C-Spin/Fractal/
//!   STMB notches one overhang away from completion so shallow human-like search
//!   can intentionally build into midgame templates.

use intetrigence_core::{Board, PieceKind, Rotation};

use crate::eval::{COLUMNS, Features};

/// Named midgame pattern or donation recognized on a board.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MidgamePattern {
    // 3-T / major multi-T cannons
    KingCrimson,
    Trinity,
    // 2-T cannons
    DtCannon,
    TdCSpin,
    Stsd,
    ImperialCross,
    Fractal,
    CutCopy,
    YoshihiroSd,
    DoubleTsd,
    // Single-T setups & donations
    MidgameTst,
    DownstackDonation,
    StmbCave,
    ShachikuTrain,
    Kaidan,
    CleanWellDonation,
    FloatingTsd,
    PolymerTsd,
    OverhangTsd,
    OpenTsd,
    // Stacking structures & uncapped bases
    LstStack,
    StStack,
    SixThreeStack,
    SideWellStack,
    TstBaseNotch,
}

impl MidgamePattern {
    pub const fn japanese_name(self) -> &'static str {
        match self {
            Self::KingCrimson => "キングクリムゾン (TST→STSD)",
            Self::Trinity => "トリニティ (3連T-Spin)",
            Self::DtCannon => "中盤DT砲 (TSD→TST)",
            Self::TdCSpin => "中盤TD / C-Spin (TST→TSD)",
            Self::Stsd => "STSD (2連TSD)",
            Self::ImperialCross => "インペリアルクロス (2連TSD)",
            Self::Fractal => "フラクタル (2段TSD)",
            Self::CutCopy => "カットコピー / 千鳥格子 (2連TSD)",
            Self::YoshihiroSd => "よしひろSD (TSS→TSD)",
            Self::DoubleTsd => "連続TSD構造",
            Self::MidgameTst => "中盤TST",
            Self::DownstackDonation => "掘りドネイト (TSD+ゴミ穴開通)",
            Self::StmbCave => "STMBケイブ (浮きTSDドネイト)",
            Self::ShachikuTrain => "社畜トレイン (端井戸ドネイト)",
            Self::Kaidan => "階段ドネイト (Kaidan)",
            Self::CleanWellDonation => "井戸上ドネイト (Clean Donation)",
            Self::FloatingTsd => "浮きTSDドネイト",
            Self::PolymerTsd => "フィンスピン / 特殊TSD",
            Self::OverhangTsd => "屋根付きTSD",
            Self::OpenTsd => "TSD土台 (屋根待ち)",
            Self::LstStack => "LST積み構造",
            Self::StStack => "ST積み構造",
            Self::SixThreeStack => "6-3積み",
            Self::SideWellStack => "端開け平積み (9-0)",
            Self::TstBaseNotch => "TST / C-Spin / STSD 土台",
        }
    }

    /// Uppercase ASCII label suitable for the bitmap-font replay renderer.
    pub const fn ascii_name(self) -> &'static str {
        match self {
            Self::KingCrimson => "KING CRIMSON",
            Self::Trinity => "TRINITY",
            Self::DtCannon => "DT CANNON",
            Self::TdCSpin => "TD / C-SPIN",
            Self::Stsd => "STSD",
            Self::ImperialCross => "IMPERIAL CROSS",
            Self::Fractal => "FRACTAL",
            Self::CutCopy => "CUT COPY",
            Self::YoshihiroSd => "YOSHIHIRO SD",
            Self::DoubleTsd => "DOUBLE TSD",
            Self::MidgameTst => "MIDGAME TST",
            Self::DownstackDonation => "DOWNSTACK DONATION",
            Self::StmbCave => "STMB CAVE",
            Self::ShachikuTrain => "SHACHIKU TRAIN",
            Self::Kaidan => "KAIDAN DONATION",
            Self::CleanWellDonation => "WELL DONATION",
            Self::FloatingTsd => "FLOATING TSD",
            Self::PolymerTsd => "POLYMER / FIN TSD",
            Self::OverhangTsd => "TSD READY",
            Self::OpenTsd => "TSD BASE",
            Self::LstStack => "LST STACK",
            Self::StStack => "ST STACK",
            Self::SixThreeStack => "6-3 STACK",
            Self::SideWellStack => "9-0 STACK",
            Self::TstBaseNotch => "TST BASE NOTCH",
        }
    }
}

/// One detected virtual T-Spin slot on a board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TSlotCandidate {
    /// Bottom-left corner of the 3x3 T bounding box (`bx, by`).
    pub bx: i32,
    pub by: i32,
    /// Center stem column (`bx + 1`).
    pub center_x: usize,
    pub rotation: Rotation,
    /// Lines cleared if T is placed here (`1`, `2`, or `3`).
    pub lines: u8,
    /// True if the overhang / roof is already in place (ready to fire).
    pub has_overhang: bool,
    /// True if this slot uses a side-standing TST/STSD 5th kick entry.
    pub uses_tst_kick: bool,
    /// True if the slot is floating (at least one cell below the T is empty).
    pub is_floating: bool,
}

impl TSlotCandidate {
    /// Applies this virtual T placement to `board` and clears full rows.
    pub fn apply(&self, board: &Board) -> Option<(Board, u8, u8)> {
        let mut next = board.clone();
        next.place(PieceKind::T, self.rotation, self.bx, self.by)
            .ok()?;
        let cl = next.clear_lines();
        Some((next, cl.lines, cl.garbage_lines))
    }
}

/// Complete midgame structural analysis of a board.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MidgameReport {
    /// Primary named midgame pattern or donation detected (if any).
    pub primary: Option<MidgamePattern>,
    /// Secondary stacking architecture (e.g. LST, 6-3, 9-0) if present.
    pub stack_style: Option<MidgamePattern>,
    /// Weighted value of detected multi-T chains and donations (in normalized
    /// "TSD-equivalent" units; multiplied by `weights.midgame_pattern`).
    pub pattern_score: f64,
    /// Weighted value of uncapped midgame notches / setups one roof away.
    pub setup_potential: f64,
    /// Weighted value of clean stacking architecture (LST / ST / 6-3 / 9-0).
    pub stack_style_score: f64,
    /// Fraction `[0.0, 1.0]` of current board hole penalties (`holes`,
    /// `hole_cover`, `hole_rows`) that should be forgiven because a clean
    /// donation or multi-T setup dissolves those temporary cavities when fired.
    pub hole_relief_holes: f64,
    pub hole_relief_cover: f64,
    pub hole_relief_rows: f64,
    /// How many cells of `garbage_cover` disappear after firing the clean
    /// downstack donation.
    pub garbage_cover_relief: f64,
    /// Restored well depth underneath a clean donation (0..=4).
    pub restored_well_depth: f64,
    /// Checkerboard parity imbalance `|black - white|`.
    pub parity_imbalance: f64,
    /// Number of chained T-Spins detected (0..=3).
    pub chain_len: u8,
    /// Total lines cleared by the detected virtual T chain.
    pub chain_lines: u8,
}

#[inline]
fn occ(board: &Board, x: i32, y: i32) -> bool {
    if x < 0 || x >= Board::WIDTH as i32 || y < 0 {
        return true;
    }
    if y >= Board::HEIGHT as i32 {
        return false;
    }
    (board.row(y as usize) & (1u16 << x)) != 0
}

#[inline]
fn col_clear_above(board: &Board, x: i32, from_y: i32, top: usize) -> bool {
    if x < 0 || x >= Board::WIDTH as i32 {
        return false;
    }
    let bit = 1u16 << x;
    let start = from_y.max(0) as usize;
    for y in start..top {
        if board.row(y) & bit != 0 {
            return false;
        }
    }
    true
}

/// Checks if `T` in `Rotation::Zero` at box `(bx, by)` (cells `(bx, by+1)`,
/// `(bx+1, by+1)`, `(bx+2, by+1)`, `(bx+1, by+2)`) fits cleanly and has an
/// open entry from the sky (allowing the overhanging TST/STSD roof to sit
/// directly over one of its outer wings `bx` or `bx+2`).
#[inline]
fn zero_t_reachable(board: &Board, bx: i32, by: i32, top: usize) -> bool {
    if !board.can_place(PieceKind::T, Rotation::Zero, bx, by) {
        return false;
    }
    // Center spine `(bx+1, by+2)` plus at least one outer wing must be open
    // to the sky (or 1-cell shiftable from an open column) so T can drop in
    // vertically/horizontally and tuck under the roof.
    let mid_open = col_clear_above(board, bx + 1, by + 2, top);
    let left_open = col_clear_above(board, bx, by + 1, top);
    let right_open = col_clear_above(board, bx + 2, by + 1, top);
    if mid_open && (left_open || right_open) {
        return true;
    }
    // Also allow a 1-cell horizontal tuck from an open sky column.
    for shift in [-1i32, 1i32] {
        let sx = bx + shift;
        if board.can_place(PieceKind::T, Rotation::Zero, sx, by)
            && col_clear_above(board, sx + 1, by + 2, top)
            && (col_clear_above(board, sx, by + 1, top)
                || col_clear_above(board, sx + 2, by + 1, top))
        {
            return true;
        }
    }
    false
}

/// Checks whether an empty cell `(start_x, start_y)` is connected to the open
/// sky (`y >= top`) through empty cells moving upward or sideways (no going
/// down through sealed ceilings). Used to allow genuine overhanging tunnels
/// (DT Cannon, Trinity) while rejecting completely sealed buried holes.
#[inline]
fn has_sky_corridor(board: &Board, start_x: i32, start_y: i32, top: usize) -> bool {
    if start_x < 0 || start_x >= Board::WIDTH as i32 || start_y < 0 {
        return false;
    }
    let sy = start_y as usize;
    if sy >= top {
        return true;
    }
    let mut reach = 1u16 << start_x;
    if (board.row(sy) & reach) != 0 {
        return false;
    }
    for y in sy..top {
        let empty = (!board.row(y)) & Board::FULL_ROW;
        reach &= empty;
        if reach == 0 {
            return false;
        }
        // Flood-fill horizontally across contiguous empty cells in row `y`.
        loop {
            let expanded = (reach | ((reach << 1) & Board::FULL_ROW) | (reach >> 1)) & empty;
            if expanded == reach {
                break;
            }
            reach = expanded;
        }
    }
    reach != 0
}

/// Checks if `T` in `Rotation::Two` at `(bx, by)` can enter under an overhang
/// from the sky (allowing overhanging tunnels like DT Cannon and Trinity while
/// rejecting sealed holes).
#[inline]
fn two_t_reachable(board: &Board, x: i32, y: i32, tl: bool, tr: bool, top: usize) -> bool {
    if !tl && !tr {
        // Open T-slot: stem + at least one flank open to sky.
        return col_clear_above(board, x, y + 2, top)
            && (col_clear_above(board, x - 1, y + 2, top)
                || col_clear_above(board, x + 1, y + 2, top));
    }
    // Left overhang (`tl` occupied, `tr` open): T enters from right side `x+1`
    // (either straight from sky or via a vertical tunnel like DT Cannon / Trinity).
    if tl && !tr {
        let direct = col_clear_above(board, x + 1, y + 2, top)
            && (!occ(board, x, y + 2) || !occ(board, x + 2, y + 2));
        let tunnel = !occ(board, x, y + 2)
            && !occ(board, x + 1, y + 2)
            && has_sky_corridor(board, x + 1, y + 2, top);
        return direct || tunnel;
    }
    // Right overhang (`tr` occupied, `tl` open): mirror of above.
    if tr && !tl {
        let direct = col_clear_above(board, x - 1, y + 2, top)
            && (!occ(board, x, y + 2) || !occ(board, x - 2, y + 2));
        let tunnel = !occ(board, x, y + 2)
            && !occ(board, x - 1, y + 2)
            && has_sky_corridor(board, x - 1, y + 2, top);
        return direct || tunnel;
    }
    // Both upper corners occupied: require open chimney directly above `x`.
    !occ(board, x, y + 2) && has_sky_corridor(board, x, y + 2, top)
}

/// Exact SRS 5th-kick check (`0 -> R` or `0 -> L`, plus `2 -> R` / `2 -> L`):
/// returns true iff rotating from the pre-kick position lands at `(bx, by)` in
/// `rot` on kick index 4 (all earlier kicks collide) and the pre-kick position
/// is reachable from the sky.
#[inline]
fn srs_vertical_t_kick_direct(board: &Board, bx: i32, by: i32, rot: Rotation, top: usize) -> bool {
    let (pre_bx, pre_by, kicks) = match rot {
        Rotation::R => (
            bx + 1,
            by + 2,
            [(0i32, 0i32), (-1, 0), (-1, 1), (0, -2), (-1, -2)],
        ),
        Rotation::L => (
            bx - 1,
            by + 2,
            [(0i32, 0i32), (1, 0), (1, 1), (0, -2), (1, -2)],
        ),
        _ => return false,
    };
    if zero_t_reachable(board, pre_bx, pre_by, top) {
        for &(dx, dy) in &kicks[..4] {
            if board.can_place(PieceKind::T, rot, pre_bx + dx, pre_by + dy) {
                return false;
            }
        }
        return board.can_place(PieceKind::T, rot, bx, by);
    }
    if board.can_place(PieceKind::T, Rotation::Two, pre_bx, pre_by)
        && (col_clear_above(board, pre_bx + 1, pre_by + 2, top)
            || col_clear_above(board, pre_bx, pre_by + 2, top)
            || col_clear_above(board, pre_bx + 2, pre_by + 2, top))
    {
        for &(dx, dy) in &kicks[..4] {
            if board.can_place(PieceKind::T, rot, pre_bx + dx, pre_by + dy) {
                return false;
            }
        }
        return board.can_place(PieceKind::T, rot, bx, by);
    }
    false
}

/// Checks either a direct SRS 5th kick into `rot` OR an Imperial-Cross 5th
/// kick into the opposite vertical orientation followed by a 180° flip into
/// `rot` at the same `(bx, by)`.
#[inline]
fn srs_vertical_t_kick_ok(board: &Board, bx: i32, by: i32, rot: Rotation, top: usize) -> bool {
    if srs_vertical_t_kick_direct(board, bx, by, rot, top) {
        return true;
    }
    let opp = match rot {
        Rotation::R => Rotation::L,
        Rotation::L => Rotation::R,
        _ => return false,
    };
    board.can_place(PieceKind::T, rot, bx, by)
        && srs_vertical_t_kick_direct(board, bx, by, opp, top)
}

/// Scans `board` for all reachable T-Spin slots (both nub-down `Rotation::Two`
/// including roofed donations/caves, and vertical `Rotation::R`/`Rotation::L`
/// TST/STSD/Imperial-Cross 5th-kick slots).
pub fn scan_t_slots(board: &Board) -> Vec<TSlotCandidate> {
    let top = board.height().min(20);
    if top == 0 {
        return Vec::new();
    }
    let mut slots = Vec::with_capacity(8);

    // -------------------------------------------------------------------------
    // 1. Nub-down T slots (Rotation::Two): TSD / TSS / Donations / STMB / Fractal
    //    Cells: (x, y), (x-1, y+1), (x, y+1), (x+1, y+1) where bx = x - 1, by = y.
    // -------------------------------------------------------------------------
    for y in 0..top {
        let r0 = board.row(y);
        let r1 = if y + 1 < Board::HEIGHT {
            board.row(y + 1)
        } else {
            0
        };
        let r2 = if y + 2 < Board::HEIGHT {
            board.row(y + 2)
        } else {
            0
        };
        for x in 1..COLUMNS - 1 {
            let bit_l = 1u16 << (x - 1);
            let bit_m = 1u16 << x;
            let bit_r = 1u16 << (x + 1);
            let t_row1 = bit_l | bit_m | bit_r;
            // All 4 T cells must be empty.
            if (r0 & bit_m) != 0 || (r1 & t_row1) != 0 {
                continue;
            }
            // Must rest on floor or at least one block below the 4 cells.
            let resting = y == 0
                || (board.row(y - 1) & bit_m) != 0
                || (r0 & (bit_l | bit_r)) != 0;
            if !resting {
                continue;
            }
            // Count completed lines when placing T here.
            let clears_r0 = (r0 | bit_m) == Board::FULL_ROW;
            let clears_r1 = (r1 | t_row1) == Board::FULL_ROW;
            let lines = u8::from(clears_r0) + u8::from(clears_r1);
            if lines == 0 {
                continue;
            }
            // 3-corner T-Spin check on the 3x3 box (x-1..x+1, y..y+2).
            let bl = (r0 & bit_l) != 0;
            let br = (r0 & bit_r) != 0;
            let tl = (r2 & bit_l) != 0;
            let tr = (r2 & bit_r) != 0;
            let corners = u8::from(bl) + u8::from(br) + u8::from(tl) + u8::from(tr);
            let has_overhang = tl || tr;
            // Require both lower corners for open slots, and at least 2 lines
            // for open slots so ordinary 1-line skims are not flagged as T-slots.
            if has_overhang && corners < 3 {
                continue;
            }
            if !has_overhang && (!(bl && br) || lines < 2) {
                continue;
            }
            let xi = x as i32;
            let yi = y as i32;
            if !two_t_reachable(board, xi, yi, tl, tr, top) {
                continue;
            }
            let is_floating = y > 0 && (board.row(y - 1) & bit_m) == 0;
            slots.push(TSlotCandidate {
                bx: xi - 1,
                by: yi,
                center_x: x,
                rotation: Rotation::Two,
                lines,
                has_overhang,
                uses_tst_kick: false,
                is_floating,
            });
        }
    }

    // -------------------------------------------------------------------------
    // 2. Vertical T slots via exact SRS 5th kick (Rotation::R and Rotation::L):
    //    Captures TST, STSD, Imperial Cross, King Crimson, DT Cannon, C-Spin,
    //    BT Cannon, Trinity, and Fin/Iso T-Spin Doubles!
    // -------------------------------------------------------------------------
    for y in 0..top {
        if y + 2 >= Board::HEIGHT {
            break;
        }
        let r0 = board.row(y);
        let r1 = board.row(y + 1);
        let r2 = board.row(y + 2);

        for x in 0..COLUMNS {
            let bit_x = 1u16 << x;
            // Check Rotation::R (nub to right: x + 1 < 10)
            if x + 1 < COLUMNS {
                let bit_r = 1u16 << (x + 1);
                if (r0 & bit_x) == 0
                    && (r1 & (bit_x | bit_r)) == 0
                    && (r2 & bit_x) == 0
                {
                    let resting = y == 0 || (board.row(y - 1) & bit_x) != 0 || (r0 & bit_r) != 0;
                    let c0 = (r0 | bit_x) == Board::FULL_ROW;
                    let c1 = (r1 | bit_x | bit_r) == Board::FULL_ROW;
                    let c2 = (r2 | bit_x) == Board::FULL_ROW;
                    let lines = u8::from(c0) + u8::from(c1) + u8::from(c2);
                    if resting && lines >= 1 {
                        let bx = x as i32 - 1;
                        let by = y as i32;
                        let corners = u8::from(occ(board, bx, by))
                            + u8::from(occ(board, bx + 2, by))
                            + u8::from(occ(board, bx, by + 2))
                            + u8::from(occ(board, bx + 2, by + 2));
                        if corners >= 3 {
                            let kick_ok =
                                srs_vertical_t_kick_ok(board, bx, by, Rotation::R, top);
                            let direct_spin = col_clear_above(board, x as i32, by + 3, top)
                                && (occ(board, bx + 2, by + 2)
                                    || (lines == 1 && col_clear_above(board, x as i32 + 1, by + 2, top)));
                            if kick_ok || direct_spin {
                                let is_floating = y > 0 && (board.row(y - 1) & bit_x) == 0;
                                slots.push(TSlotCandidate {
                                    bx,
                                    by,
                                    center_x: x,
                                    rotation: Rotation::R,
                                    lines,
                                    has_overhang: true,
                                    uses_tst_kick: kick_ok,
                                    is_floating,
                                });
                            }
                        }
                    }
                }
            }

            // Check Rotation::L (nub to left: x > 0)
            if x > 0 {
                let bit_l = 1u16 << (x - 1);
                if (r0 & bit_x) == 0
                    && (r1 & (bit_x | bit_l)) == 0
                    && (r2 & bit_x) == 0
                {
                    let resting = y == 0 || (board.row(y - 1) & bit_x) != 0 || (r0 & bit_l) != 0;
                    let c0 = (r0 | bit_x) == Board::FULL_ROW;
                    let c1 = (r1 | bit_x | bit_l) == Board::FULL_ROW;
                    let c2 = (r2 | bit_x) == Board::FULL_ROW;
                    let lines = u8::from(c0) + u8::from(c1) + u8::from(c2);
                    if resting && lines >= 1 {
                        let bx = x as i32 - 1;
                        let by = y as i32;
                        let corners = u8::from(occ(board, bx, by))
                            + u8::from(occ(board, bx + 2, by))
                            + u8::from(occ(board, bx, by + 2))
                            + u8::from(occ(board, bx + 2, by + 2));
                        if corners >= 3 {
                            let kick_ok =
                                srs_vertical_t_kick_ok(board, bx, by, Rotation::L, top);
                            let direct_spin = col_clear_above(board, x as i32, by + 3, top)
                                && (occ(board, bx, by + 2)
                                    || (lines == 1 && col_clear_above(board, x as i32 - 1, by + 2, top)));
                            if kick_ok || direct_spin {
                                let is_floating = y > 0 && (board.row(y - 1) & bit_x) == 0;
                                slots.push(TSlotCandidate {
                                    bx,
                                    by,
                                    center_x: x,
                                    rotation: Rotation::L,
                                    lines,
                                    has_overhang: true,
                                    uses_tst_kick: kick_ok,
                                    is_floating,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // Sort strongest / ready slots first.
    slots.sort_unstable_by(|a, b| {
        let sa = (
            u8::from(a.has_overhang),
            a.lines,
            u8::from(a.uses_tst_kick),
            a.by,
        );
        let sb = (
            u8::from(b.has_overhang),
            b.lines,
            u8::from(b.uses_tst_kick),
            b.by,
        );
        sb.cmp(&sa)
    });
    slots
}

/// Fast hole stats helper used to measure how cleanly a virtual T dissolves
/// donation cavities.
fn quick_hole_stats(board: &Board) -> (f64, f64, f64, f64, f64) {
    let top = board.height();
    let mut seen = 0u16;
    let mut cover = [0u8; COLUMNS];
    let mut heights = [0i32; COLUMNS];
    let mut holes = 0.0;
    let mut hole_cover = 0.0;
    let mut hole_rows = 0.0;

    for y in (0..top).rev() {
        let row = board.row(y);
        let mut hmask = (!row) & seen & Board::FULL_ROW;
        if hmask != 0 {
            hole_rows += 1.0;
            while hmask != 0 {
                let x = hmask.trailing_zeros() as usize;
                hmask &= hmask - 1;
                holes += 1.0;
                hole_cover += f64::from(cover[x].min(4));
            }
        }
        let mut filled = row;
        while filled != 0 {
            let x = filled.trailing_zeros() as usize;
            filled &= filled - 1;
            if heights[x] == 0 {
                heights[x] = y as i32 + 1;
            }
            cover[x] = (cover[x] + 1).min(4);
        }
        seen |= row;
    }

    // Deepest well depth (capped at 4).
    let mut well = 0usize;
    for x in 1..COLUMNS {
        if heights[x] < heights[well] {
            well = x;
        }
    }
    let left = if well == 0 {
        Board::HEIGHT as i32
    } else {
        heights[well - 1]
    };
    let right = if well + 1 == COLUMNS {
        Board::HEIGHT as i32
    } else {
        heights[well + 1]
    };
    let well_depth = (left.min(right) - heights[well]).clamp(0, 4) as f64;

    // Garbage cover on topmost garbage hole.
    let mut g_cover = 0.0;
    let mut g_hole1: Option<usize> = None;
    for y in (0..top).rev() {
        if board.garbage_row(y) == 0 {
            continue;
        }
        let row = board.row(y);
        if row.count_ones() == 9 {
            let x = ((!row) & Board::FULL_ROW).trailing_zeros() as usize;
            let cov = (heights[x] - (y as i32 + 1)).clamp(0, 6) as f64;
            match g_hole1 {
                None => {
                    g_hole1 = Some(x);
                    g_cover += cov;
                }
                Some(x1) if x != x1 => {
                    g_cover += 0.5 * cov;
                    break;
                }
                _ => {}
            }
        }
    }

    (holes, hole_cover, hole_rows, well_depth, g_cover)
}

/// Computes checkerboard parity imbalance `|black - white|` on `board`.
pub fn parity_imbalance(board: &Board) -> f64 {
    let top = board.height();
    let mut black = 0i32;
    let mut white = 0i32;
    for y in 0..top {
        let r = board.row(y);
        let even_cols = (r & 0b01_0101_0101).count_ones() as i32;
        let odd_cols = (r & 0b10_1010_1010).count_ones() as i32;
        if y % 2 == 0 {
            black += even_cols;
            white += odd_cols;
        } else {
            white += even_cols;
            black += odd_cols;
        }
    }
    f64::from((black - white).abs())
}

/// Evaluates uncapped midgame setup potential (notches one overhang away from
/// becoming a TST, STSD, DT Cannon, C-Spin, Imperial Cross, or STMB Cave).
fn detect_uncapped_notches(board: &Board, heights: &[i32; COLUMNS]) -> (f64, Option<MidgamePattern>) {
    let top = board.height().min(18);
    let mut score = 0.0;
    let mut found = None;

    // 1. TST / C-Spin / DT / STSD notch:
    //    A vertical 1-wide channel at col `x` (rows `y..=y+2` empty) with a
    //    1-cell side pocket at `(x±1, y+1)` and solid wall on the opposite side,
    //    waiting for an overhang roof at `y+4`.
    for y in 0..top.saturating_sub(1) {
        if y + 2 >= Board::HEIGHT {
            break;
        }
        let r0 = board.row(y);
        let r1 = board.row(y + 1);
        let r2 = board.row(y + 2);
        for x in 1..COLUMNS - 1 {
            let bit_x = 1u16 << x;
            if (r0 & bit_x) != 0 || (r1 & bit_x) != 0 || (r2 & bit_x) != 0 {
                continue;
            }
            if !col_clear_above(board, x as i32, y as i32 + 2, top) {
                continue;
            }
            // Right-facing notch (nub at x+1, wall at x-1)
            let bit_l = 1u16 << (x - 1);
            let bit_r = 1u16 << (x + 1);
            let right_notch = (r0 & bit_l) != 0
                && (r1 & bit_l) != 0
                && (r2 & bit_l) != 0
                && (r0 & bit_r) != 0
                && (r1 & bit_r) == 0
                && (r2 & bit_r) != 0
                && (r0 | bit_x).count_ones() >= 9
                && (r1 | bit_x | bit_r).count_ones() >= 9;
            let left_notch = (r0 & bit_r) != 0
                && (r1 & bit_r) != 0
                && (r2 & bit_r) != 0
                && (r0 & bit_l) != 0
                && (r1 & bit_l) == 0
                && (r2 & bit_l) != 0
                && (r0 | bit_x).count_ones() >= 9
                && (r1 | bit_x | bit_l).count_ones() >= 9;
            if right_notch || left_notch {
                let c2_full = (r2 | bit_x).count_ones() >= 9;
                let s = if c2_full { 0.75 } else { 0.45 };
                if s > score {
                    score = s;
                    found = Some(MidgamePattern::TstBaseNotch);
                }
            }
        }
    }

    // 2. STMB Cave 3-wide open gap with S/Z base on edge (cols 7..9 or 0..2).
    //    Right STMB: col 7..9 lower than col 6 by >= 2, col 9 wall >= col 8 + 1.
    let right_stmb_gap = heights[6] >= heights[7] + 2
        && heights[6] >= heights[8] + 2
        && heights[9] > heights[8]
        && (heights[7] - heights[8]).abs() <= 1;
    let left_stmb_gap = heights[3] >= heights[2] + 2
        && heights[3] >= heights[1] + 2
        && heights[0] > heights[1]
        && (heights[2] - heights[1]).abs() <= 1;
    if (right_stmb_gap || left_stmb_gap) && score < 0.35 {
        score = 0.35;
    }

    (score, found)
}

/// Evaluates sustainable human midgame stacking architectures:
/// **LST Stacking**, **ST Stacking**, **6-3 Stacking**, and **9-0 Side-Well**.
fn detect_stack_style(
    heights: &[i32; COLUMNS],
    features: &Features,
) -> (f64, Option<MidgamePattern>) {
    // Only reward clean stacking styles when the stack has low holes and isn't
    // in emergency top-out height.
    if features.max_height > 15.0 || features.holes > 2.0 {
        return (0.0, None);
    }

    // 1. LST Stacking (7-2 / 2-7 repeating TSD architecture):
    //    Left 7 cols (0..=6) relatively flat, col 7 is the T-slot well (2 lower
    //    than col 6), cols 8..=9 hold the 1-2 step S/Z+L/J stack (or mirror).
    let flat_span = |range: std::ops::Range<usize>| -> i32 {
        let mut bump = 0;
        for x in range.start..range.end - 1 {
            bump += (heights[x] - heights[x + 1]).abs();
        }
        bump
    };

    let lst_right = features.holes == 0.0
        && heights[6] >= heights[7] + 2
        && heights[8] > heights[7]
        && (heights[8] - heights[9]).abs() == 1
        && flat_span(0..7) <= 6;
    let lst_left = features.holes == 0.0
        && heights[3] >= heights[2] + 2
        && heights[1] > heights[2]
        && (heights[1] - heights[0]).abs() == 1
        && flat_span(3..10) <= 6;
    if lst_right || lst_left {
        return (1.15, Some(MidgamePattern::LstStack));
    }

    // 2. ST Stacking (end-3 repeating S/Z staircase + flat 7-col body):
    let st_right = features.holes <= 1.0
        && heights[7] < heights[6]
        && heights[8] == heights[7] + 1
        && heights[9] == heights[8] + 1
        && flat_span(0..7) <= 5;
    let st_left = features.holes <= 1.0
        && heights[2] < heights[3]
        && heights[1] == heights[2] + 1
        && heights[0] == heights[1] + 1
        && flat_span(3..10) <= 5;
    if st_right || st_left {
        return (0.85, Some(MidgamePattern::StStack));
    }

    // 3. 6-3 Stacking (well cleanly at col 3 or col 6, balanced 6-wide & 3-wide):
    let well_col = (0..COLUMNS)
        .min_by_key(|&x| heights[x])
        .unwrap_or(0);
    if (well_col == 6 && heights[5] >= heights[6] + 2 && heights[7] >= heights[6] + 2)
        || (well_col == 3 && heights[2] >= heights[3] + 2 && heights[4] >= heights[3] + 2)
    {
        let clean_sides = if well_col == 6 {
            flat_span(0..6) <= 6 && flat_span(7..10) <= 3
        } else {
            flat_span(0..3) <= 3 && flat_span(4..10) <= 6
        };
        if clean_sides && features.holes == 0.0 {
            return (0.75, Some(MidgamePattern::SixThreeStack));
        }
    }

    // 4. 9-0 Side-Well Stacking (clean well at col 0 or col 9):
    if features.holes == 0.0
        && ((well_col == 0 && heights[1] >= heights[0] + 2 && flat_span(1..10) <= 8)
            || (well_col == 9 && heights[8] >= heights[9] + 2 && flat_span(0..9) <= 8))
    {
        return (0.55, Some(MidgamePattern::SideWellStack));
    }

    (0.0, None)
}

/// Runs the complete midgame template, donation, and multi-T chain analyzer on
/// `board`.
///
/// `t_available` is the number of T pieces visible in queue + hold (still
/// rewards multi-T structures even when `t_available == 0` at a reduced
/// preparation factor so the bot builds midgame templates proactively before T
/// arrives).
pub fn analyse_midgame(
    board: &Board,
    heights: &[i32; COLUMNS],
    features: &Features,
    t_available: usize,
) -> MidgameReport {
    let mut report = MidgameReport {
        parity_imbalance: parity_imbalance(board),
        ..MidgameReport::default()
    };

    let (style_score, style_pat) = detect_stack_style(heights, features);
    report.stack_style_score = style_score;
    report.stack_style = style_pat;

    let (notch_score, notch_pat) = detect_uncapped_notches(board, heights);
    report.setup_potential = notch_score;

    let slots = scan_t_slots(board);
    if slots.is_empty() {
        report.primary = notch_pat;
        return report;
    }

    // Evaluate top up to 3 candidate first-T slots (including virtual 2nd & 3rd
    // T follow-ups) to identify multi-T cannons and clean donations.
    let mut best_score = 0.0f64;
    let mut best_pat = None;
    let mut best_chain_len = 0u8;
    let mut best_chain_lines = 0u8;
    let mut best_relief = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);

    // Readiness multiplier: full value when T is in queue/hold, 0.55x when
    // preparing just before the next bag's T arrives.
    let t_factor_1 = if t_available >= 1 { 1.0 } else { 0.55 };
    let t_factor_2 = if t_available >= 2 { 1.0 } else { 0.72 };

    for &s1 in slots.iter().take(3) {
        let Some((b1, l1, g1)) = s1.apply(board) else {
            continue;
        };
        let (h1, hc1, hr1, well1, gcov1) = quick_hole_stats(&b1);

        // How many holes / garbage cover did firing s1 dissolve?
        let dissolved_holes = (features.holes - h1).max(0.0);
        let dissolved_cover = (features.hole_cover - hc1).max(0.0);
        let dissolved_rows = (features.hole_rows - hr1).max(0.0);
        let dissolved_gcov = (features.garbage_cover - gcov1).max(0.0);
        let well_restored = (well1 - features.well_depth).max(0.0);
        let is_clean_donation = s1.has_overhang
            && l1 >= 2
            && (dissolved_holes >= 1.0 || well_restored >= 1.5 || s1.is_floating);
        let is_downstack_donation =
            s1.has_overhang && l1 >= 1 && (g1 > 0 || dissolved_gcov >= 1.0);

        // Classify single-T pattern first.
        let mut pat = if s1.lines == 3 && s1.uses_tst_kick {
            MidgamePattern::MidgameTst
        } else if is_downstack_donation && l1 >= 2 {
            MidgamePattern::DownstackDonation
        } else if is_clean_donation && s1.is_floating && (s1.center_x <= 2 || s1.center_x >= 7) {
            MidgamePattern::StmbCave
        } else if is_clean_donation && (s1.center_x == 1 || s1.center_x == 8) && well1 >= 2.0 {
            // Check edge-well Kaidan vs Shachiku Train.
            let edge_well = if s1.center_x == 8 { 9 } else { 0 };
            let inner = if s1.center_x == 8 { 7 } else { 2 };
            if (heights[s1.center_x] - heights[inner]).abs() == 1 && heights[edge_well] < heights[s1.center_x] {
                MidgamePattern::Kaidan
            } else {
                MidgamePattern::ShachikuTrain
            }
        } else if is_clean_donation && well1 >= 2.0 {
            MidgamePattern::CleanWellDonation
        } else if is_clean_donation && s1.is_floating {
            MidgamePattern::FloatingTsd
        } else if s1.uses_tst_kick && l1 == 2 {
            MidgamePattern::PolymerTsd
        } else if s1.has_overhang && l1 >= 2 {
            MidgamePattern::OverhangTsd
        } else {
            MidgamePattern::OpenTsd
        };

        let mut score = match l1 {
            3 => 1.65,
            2 if s1.has_overhang => 1.05,
            2 => 0.45,
            1 if s1.has_overhang => 0.35,
            _ => 0.15,
        } * t_factor_1;

        if is_clean_donation {
            score += 0.35 * t_factor_1;
        }
        if is_downstack_donation {
            score += 0.45 * t_factor_1;
        }

        let mut chain_len = 1u8;
        let mut chain_lines = l1;
        let mut relief = if s1.has_overhang && l1 >= 2 {
            (
                dissolved_holes,
                dissolved_cover,
                dissolved_rows,
                dissolved_gcov,
                if is_clean_donation { well1 } else { 0.0 },
            )
        } else {
            (0.0, 0.0, 0.0, dissolved_gcov, 0.0)
        };

        // Probe 2nd virtual T on `b1` (detects Fractal, STSD, Imperial Cross,
        // DT Cannon, C-Spin/BT TD, Cut Copy, Yoshihiro SD, King Crimson, Trinity!).
        if s1.has_overhang {
            let slots2 = scan_t_slots(&b1);
            if let Some(&s2) = slots2.iter().find(|s| s.lines >= 2 && s.has_overhang) {
                chain_len = 2;
                chain_lines = l1 + s2.lines;
                let dx = s1.center_x.abs_diff(s2.center_x);
                pat = match (l1, s1.uses_tst_kick, s2.lines) {
                    (3, _, 2) => MidgamePattern::TdCSpin,
                    (2, _, 3) => MidgamePattern::DtCannon,
                    (1, _, 2) => MidgamePattern::YoshihiroSd,
                    (2, true, 2) => {
                        // Distinguish Imperial Cross (cross cavity with overhang
                        // opposite the spine & 2nd T shifted) vs STSD (stacked
                        // 2-line TST kick directly above 2nd TSD).
                        if dx >= 1 {
                            MidgamePattern::ImperialCross
                        } else {
                            MidgamePattern::Stsd
                        }
                    }
                    (2, false, 2) => {
                        if dx == 0 {
                            MidgamePattern::Fractal
                        } else if dx <= 2 {
                            MidgamePattern::CutCopy
                        } else {
                            MidgamePattern::DoubleTsd
                        }
                    }
                    _ => MidgamePattern::DoubleTsd,
                };

                let bonus2 = match pat {
                    MidgamePattern::DtCannon | MidgamePattern::TdCSpin => 1.75,
                    MidgamePattern::Stsd | MidgamePattern::ImperialCross => 1.55,
                    MidgamePattern::Fractal | MidgamePattern::CutCopy => 1.45,
                    MidgamePattern::YoshihiroSd => 1.15,
                    _ => 1.10,
                };
                score += bonus2 * t_factor_2;

                // Apply 2nd virtual T to compute total dissolved holes & probe 3rd T
                // (King Crimson: TST -> STSD, Trinity: TSD x 3 / TSS -> TST -> TSD)!
                if let Some((b2, _, _)) = s2.apply(&b1) {
                    let (h2, hc2, hr2, well2, gcov2) = quick_hole_stats(&b2);
                    relief.0 = relief.0.max((features.holes - h2).max(0.0));
                    relief.1 = relief.1.max((features.hole_cover - hc2).max(0.0));
                    relief.2 = relief.2.max((features.hole_rows - hr2).max(0.0));
                    relief.3 = relief.3.max((features.garbage_cover - gcov2).max(0.0));
                    relief.4 = relief.4.max(well2);

                    let slots3 = scan_t_slots(&b2);
                    if let Some(&s3) = slots3.iter().find(|s| s.lines >= 2 && s.has_overhang) {
                        chain_len = 3;
                        chain_lines = l1 + s2.lines + s3.lines;
                        if l1 == 3 && s2.lines == 2 && s3.lines == 2 {
                            pat = MidgamePattern::KingCrimson;
                            score += 1.65 * t_factor_2;
                        } else {
                            pat = MidgamePattern::Trinity;
                            score += 1.45 * t_factor_2;
                        }
                        if let Some((b3, _, _)) = s3.apply(&b2) {
                            let (h3, hc3, hr3, well3, gcov3) = quick_hole_stats(&b3);
                            relief.0 = relief.0.max((features.holes - h3).max(0.0));
                            relief.1 = relief.1.max((features.hole_cover - hc3).max(0.0));
                            relief.2 = relief.2.max((features.hole_rows - hr3).max(0.0));
                            relief.3 = relief.3.max((features.garbage_cover - gcov3).max(0.0));
                            relief.4 = relief.4.max(well3);
                        }
                    }
                }
            }
        }

        if score > best_score {
            best_score = score;
            best_pat = Some(pat);
            best_chain_len = chain_len;
            best_chain_lines = chain_lines;
            best_relief = relief;
        }
    }

    report.primary = best_pat.or(notch_pat);
    report.pattern_score = best_score;
    report.chain_len = best_chain_len;
    report.chain_lines = best_chain_lines;
    // Cap hole forgiveness at 85% so clean donations are heavily preferred over
    // dirty holes without encouraging reckless unrecoverable overhangs.
    report.hole_relief_holes = best_relief.0 * 0.85;
    report.hole_relief_cover = best_relief.1 * 0.85;
    report.hole_relief_rows = best_relief.2 * 0.85;
    report.garbage_cover_relief = best_relief.3 * 0.85;
    report.restored_well_depth = best_relief.4;
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::analyse;
    use crate::movegen::generate;
    use intetrigence_core::{Cell, SpinType};

    fn board_from_ascii(rows_top_down: &[&str]) -> Board {
        let mut b = Board::new();
        let h = rows_top_down.len();
        for (i, &line) in rows_top_down.iter().enumerate() {
            let y = h - 1 - i;
            for (x, ch) in line.chars().enumerate() {
                match ch {
                    '#' => b.set_cell(x, y, Cell::Garbage),
                    '.' | ' ' => {}
                    _ => b.set_cell(x, y, Cell::Block),
                }
            }
        }
        b
    }

    fn real_tspin_chain_exists(board: &Board, expected_lines: &[u8]) -> bool {
        let Some((&want, rest)) = expected_lines.split_first() else {
            return true;
        };
        for p in generate(board, PieceKind::T) {
            if p.spin == SpinType::None {
                continue;
            }
            let mut next = board.clone();
            if next
                .place(p.piece.kind, p.piece.rotation, p.piece.x, p.piece.y)
                .is_err()
            {
                continue;
            }
            let cl = next.clear_lines();
            if cl.lines == want && real_tspin_chain_exists(&next, rest) {
                return true;
            }
        }
        false
    }

    fn assert_real_tspin_chain(board: &Board, expected_lines: &[u8], label: &str) {
        assert!(
            real_tspin_chain_exists(board, expected_lines),
            "{label}: real Movegen failed to execute T-Spin chain {expected_lines:?}"
        );
    }

    #[test]
    fn recognizes_stmb_cave_and_forgives_temporary_hole() {
        // Canonical HardDrop STMB Cave diagram (with roof Z + base S over 3-wide gap)
        let board = board_from_ascii(&[
            "....Z.....",
            "...ZZ.....",
            "GGGZ...SSG",
            "GGGGG.SSGG",
            "GGGGG...GG",
            "GGGGG...GG",
        ]);
        let an = analyse(&board);
        let rep = analyse_midgame(&board, &an.heights, &an.features, 1);
        assert!(
            matches!(
                rep.primary,
                Some(MidgamePattern::StmbCave | MidgamePattern::FloatingTsd | MidgamePattern::CleanWellDonation)
            ),
            "expected STMB Cave / donation, got {rep:?}"
        );
        assert!(rep.pattern_score >= 1.2, "score too low: {rep:?}");
        assert!(rep.hole_relief_holes >= 1.0, "expected hole relief: {rep:?}");
        assert_real_tspin_chain(&board, &[2], "STMB Cave");
    }

    #[test]
    fn recognizes_fractal_double_tsd() {
        // Canonical HardDrop Fractal (2 stacked TSDs)
        let board = board_from_ascii(&[
            "...GG.....",
            "GGGG...GGG",
            "GGGGG.GGGG",
            "GGGG...GGG",
            "GGGGG.GGGG",
        ]);
        let an = analyse(&board);
        let rep = analyse_midgame(&board, &an.heights, &an.features, 2);
        assert_eq!(rep.primary, Some(MidgamePattern::Fractal), "got {rep:?}");
        assert_eq!(rep.chain_len, 2);
        assert_eq!(rep.chain_lines, 4);
        assert_real_tspin_chain(&board, &[2, 2], "Fractal");
    }

    #[test]
    fn recognizes_stsd_two_consecutive_tsds() {
        // Canonical HardDrop STSD diagram
        let board = board_from_ascii(&[
            "..SS......",
            "...SSSSSSS",
            "SS.SSSSSSS",
            "S..SSSSSSS",
            "S..SSSSSSS",
        ]);
        let an = analyse(&board);
        let rep = analyse_midgame(&board, &an.heights, &an.features, 2);
        assert!(
            matches!(
                rep.primary,
                Some(MidgamePattern::Stsd | MidgamePattern::ImperialCross)
            ),
            "expected STSD, got {rep:?}"
        );
        assert_eq!(rep.chain_len, 2);
        assert_eq!(rep.chain_lines, 4);
        assert_real_tspin_chain(&board, &[2, 2], "STSD");
    }

    #[test]
    fn recognizes_imperial_cross() {
        // Canonical HardDrop Imperial Cross board (solid grey blocks only, without active T)
        let board = board_from_ascii(&[
            "..GG......",
            "...GGGGGGG",
            "GG.GGGGGGG",
            "G...GGGGGG",
            "GG.GGGGGGG",
        ]);
        let an = analyse(&board);
        let rep = analyse_midgame(&board, &an.heights, &an.features, 2);
        assert!(
            matches!(
                rep.primary,
                Some(MidgamePattern::ImperialCross | MidgamePattern::Stsd)
            ),
            "expected Imperial Cross, got {rep:?}"
        );
        assert_eq!(rep.chain_len, 2);
        assert_real_tspin_chain(&board, &[2, 2], "Imperial Cross");
    }

    #[test]
    fn recognizes_midgame_dt_cannon() {
        // Canonical HardDrop DT Cannon board (TSD at y=1..2 -> TST at y=0..2)
        let board = board_from_ascii(&[
            ".....GG...",
            "......G...",
            "GGGGG.GGGG",
            "GGGG..GGGG",
            "GGGG...GGG",
            "GGGGG.GGGG",
            "GGGGG.GGGG",
        ]);
        let an = analyse(&board);
        let rep = analyse_midgame(&board, &an.heights, &an.features, 2);
        assert_eq!(rep.primary, Some(MidgamePattern::DtCannon), "got {rep:?}");
        assert_eq!(rep.chain_len, 2);
        assert_eq!(rep.chain_lines, 5);
        assert_real_tspin_chain(&board, &[2, 3], "DT Cannon");
    }

    #[test]
    fn recognizes_king_crimson_tst_to_stsd() {
        // Canonical HardDrop King Crimson diagram (TST -> TSD -> TSD)
        let board = board_from_ascii(&[
            "......GG..",
            "GGGGGGG...",
            "GGGGGGG.LL",
            "GGGGGGG..L",
            "GGGGGGG.SL",
            "GGGGGGG.SS",
            "GGGGGGG..S",
            "GGGGGGG..G",
        ]);
        let an = analyse(&board);
        let rep = analyse_midgame(&board, &an.heights, &an.features, 2);
        assert_eq!(rep.primary, Some(MidgamePattern::KingCrimson), "got {rep:?}");
        assert_eq!(rep.chain_len, 3);
        assert_eq!(rep.chain_lines, 7);
        assert_real_tspin_chain(&board, &[3, 2, 2], "King Crimson");
    }

    #[test]
    fn recognizes_trinity_three_tsds() {
        // Canonical HardDrop Trinity diagram (bottom TSD -> STSD = TSD x 3)
        let board = board_from_ascii(&[
            "GG..GGGGGG",
            "G...GGGGGG",
            "G.GGGGGGGG",
            "G..GGGGGGG",
            "G..GGGGGGG",
            "G...GGGGGG",
            "GG.GGGGGGG",
        ]);
        let an = analyse(&board);
        let rep = analyse_midgame(&board, &an.heights, &an.features, 2);
        assert_eq!(rep.primary, Some(MidgamePattern::Trinity), "got {rep:?}");
        assert_eq!(rep.chain_len, 3);
        assert_real_tspin_chain(&board, &[2, 2, 2], "Trinity");
    }

    #[test]
    fn recognizes_midgame_td_cspin() {
        // Canonical Honey Cup / C-Spin TD structure (TST -> TSD):
        // 1st T must fire TST (3 lines), revealing the TSD underneath!
        let board = board_from_ascii(&[
            "GGGG..GG..",
            "GGG...GGGG",
            "GGG.GGGGGG",
            "GGG..GGGGG",
            "GGG.GGGGGG",
            "GGGG.GGGGG",
        ]);
        // Exact Honey Cup 2nd-bag TD board (verbatim from HardDrop Wiki):
        let _ = board;
        let hc_td = board_from_ascii(&[
            "IIII......",
            "JJSS..OO..",
            "JSS...OOLG",
            "JGG.ZZLLLG",
            "GGG..ZZGGG",
            "GGG.GGGGGG",
            "GGGG.GGGGG",
        ]);
        let an = analyse(&hc_td);
        let rep = analyse_midgame(&hc_td, &an.heights, &an.features, 2);
        assert_eq!(rep.primary, Some(MidgamePattern::TdCSpin), "got {rep:?}");
        assert_eq!(rep.chain_len, 2);
        assert_eq!(rep.chain_lines, 5);
        assert_real_tspin_chain(&hc_td, &[3, 2], "Midgame TD/C-Spin");
    }

    #[test]
    fn recognizes_shachiku_train_and_clean_well_donation() {
        // Canonical HardDrop Shachiku Train diagram (flat + edge well col 9)
        let board = board_from_ascii(&[
            ".......Z..",
            ".....GZZ..",
            "GGGGGGZ...",
            "GGGGGGGG.G",
            "GGGGGGGGG.",
            "GGGGGGGGG.",
        ]);
        let an = analyse(&board);
        let rep = analyse_midgame(&board, &an.heights, &an.features, 1);
        assert!(
            matches!(
                rep.primary,
                Some(MidgamePattern::ShachikuTrain | MidgamePattern::Kaidan | MidgamePattern::CleanWellDonation)
            ),
            "expected Shachiku/Donation, got {rep:?}"
        );
        assert!(rep.restored_well_depth >= 2.0, "should detect restored well: {rep:?}");
        assert_real_tspin_chain(&board, &[2], "Shachiku Train");
    }

    #[test]
    fn recognizes_kaidan_donation() {
        // Canonical HardDrop Kaidan (Stairs) donation beside col 9 well (roof at x=7)
        let board = board_from_ascii(&[
            ".......G..",
            "GGGGGGG...",
            "GGGGGGGG.G",
            "GGGGGGGGG.",
            "GGGGGGGGG.",
        ]);
        let an = analyse(&board);
        let rep = analyse_midgame(&board, &an.heights, &an.features, 1);
        assert!(
            matches!(
                rep.primary,
                Some(MidgamePattern::Kaidan | MidgamePattern::ShachikuTrain | MidgamePattern::CleanWellDonation)
            ),
            "expected Kaidan/Donation, got {rep:?}"
        );
        assert_real_tspin_chain(&board, &[2], "Kaidan");
    }

    #[test]
    fn recognizes_yoshihiro_sd() {
        // Canonical HardDrop Yoshihiro SD diag 1 (TSS/TSM at col 9 -> TSD at col 7)
        let board = board_from_ascii(&[
            ".....GG...",
            "GGGGGG....",
            "GGGGGGG...",
            "GGGGGGGGG.",
        ]);
        let an = analyse(&board);
        let rep = analyse_midgame(&board, &an.heights, &an.features, 2);
        assert_eq!(rep.primary, Some(MidgamePattern::YoshihiroSd), "got {rep:?}");
        assert_eq!(rep.chain_len, 2);
        assert_eq!(rep.chain_lines, 3);
        assert_real_tspin_chain(&board, &[1, 2], "Yoshihiro SD");
    }

    #[test]
    fn recognizes_downstack_donation_over_garbage() {
        // Clean TSD sitting over garbage rows, opening the garbage hole at col 9.
        let board = board_from_ascii(&[
            ".......G..",
            "GGGGGGG...",
            "GGGGGGGG.G",
            "#########.",
            "#########.",
        ]);
        let an = analyse(&board);
        let rep = analyse_midgame(&board, &an.heights, &an.features, 1);
        assert!(
            matches!(
                rep.primary,
                Some(MidgamePattern::DownstackDonation | MidgamePattern::ShachikuTrain | MidgamePattern::CleanWellDonation)
            ),
            "got {rep:?}"
        );
        assert!(rep.garbage_cover_relief >= 0.8 || rep.restored_well_depth >= 2.0);
        assert_real_tspin_chain(&board, &[2], "Downstack Donation");
    }

    #[test]
    fn recognizes_cut_copy() {
        // Verbatim HardDrop Wiki Cut Copy (千鳥格子) diag 3:
        // 1st TSD at x=4, y=1 clears rows 1..=2; row 3 drops onto row 0 to
        // form the 2nd TSD at x=3, y=0!
        let board = board_from_ascii(&[
            "..Z.......",
            ".ZZ..OO..L",
            "GZ...OOLLL",
            "GZZ...GGGG",
            "GGZZ.GGGGG",
            "GGG.GGGGGG",
        ]);
        let an = analyse(&board);
        let rep = analyse_midgame(&board, &an.heights, &an.features, 2);
        assert_eq!(rep.primary, Some(MidgamePattern::CutCopy), "got {rep:?}");
        assert_eq!(rep.chain_len, 2);
        assert_real_tspin_chain(&board, &[2, 2], "Cut Copy");
    }

    #[test]
    fn recognizes_lst_and_six_three_stack_styles() {
        // Classic LST 7-2: cols 0..6 flat height 4, col 7 height 1, col 8 height 4, col 9 height 5.
        let lst_live = board_from_ascii(&[
            ".........G",
            "GGGGGGG.GG",
            "GGGGGGG.GG",
            "GGGGGGG.GG",
            "GGGGGGGGGG",
        ]);
        let _ = lst_live;
        let lst_clean = board_from_ascii(&[
            ".........G",
            "GGGGGGG.GG",
            "GGGGGGG.GG",
            "GGGGGGG.GG",
            "GGGGGGG.GG",
            "GGGGGGGGGG",
        ]);
        let _ = lst_clean;
        // Bottom row has col 7 empty except row 0 has height 1 -> wait row 0 cannot be full!
        // Use col 7 = 1, col 0..6 = 4, col 8 = 4, col 9 = 5, with col 7 empty on rows 1..4 and col 9 empty on row 0? No, no holes:
        // col 0..6 = 3, col 7 = 1, col 8 = 3, col 9 = 4 (row 0 has col 9 empty? No, 1 hole-free LST has col 7 height 0 or col 0..6 height 3, col 7 = 1, col 8 = 3, col 9 = 4 only if some column is 0!).
        // In real Tetris, at least one column must be empty in row 0: e.g. col 7 = 0!
        // Let's make col 0..6 = 3, col 7 = 0, col 8 = 2, col 9 = 3 (classic LST 7-2 with 0 holes!).
        let lst_real = board_from_ascii(&[
            "GGGGGGG..G",
            "GGGGGGG.GG",
            "GGGGGGG.GG",
        ]);
        let an = analyse(&lst_real);
        let rep = analyse_midgame(&lst_real, &an.heights, &an.features, 1);
        assert_eq!(rep.stack_style, Some(MidgamePattern::LstStack), "got {rep:?}");

        let six_three = board_from_ascii(&[
            "GGGGGG.GGG",
            "GGGGGG.GGG",
            "GGGGGG.GGG",
        ]);
        let an63 = analyse(&six_three);
        let rep63 = analyse_midgame(&six_three, &an63.heights, &an63.features, 1);
        assert_eq!(
            rep63.stack_style,
            Some(MidgamePattern::SixThreeStack),
            "got {rep63:?}"
        );
    }

    #[test]
    fn does_not_misclassify_sealed_dirty_hole_as_donation() {
        // Completely sealed buried hole with no T-Spin entrance!
        let dirty = board_from_ascii(&[
            "GGGGGGGGGG",
            "GGGG.GGGGG",
            "GGGGGGGGGG",
        ]);
        let _ = dirty;
        let dirty_live = board_from_ascii(&[
            "GGGGGGGG.G",
            "GGGGGGGG.G",
            "GGGG.GGG.G",
            "GGGGGGGG.G",
        ]);
        let an = analyse(&dirty_live);
        let rep = analyse_midgame(&dirty_live, &an.heights, &an.features, 1);
        assert_eq!(rep.chain_len, 0, "sealed hole must not match T-slot: {rep:?}");
        assert_eq!(rep.hole_relief_holes, 0.0);
    }
}
